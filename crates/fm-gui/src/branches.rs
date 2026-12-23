//! Branches タブ: 本体とブランチを図で見て、「何を・どこへ取り込むか」を選ぶ。
//!
//! マージは向きを間違えやすいので、次の順に 1 つずつ決める。
//! 1. 変えたい方(取り込む側)を図でクリックする
//! 2. 何を取り込むかを、図か一覧から選ぶ(取り込める件数を添える)
//! 3. 矢印と「A が変わり、B はそのまま」の文、変わるファイルを見てから実行する

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::epaint::CubicBezierShape;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2,
};
use fm_engine::Workspace;
use fm_engine::branch::{self, BranchMeta};
use fm_engine::merge::{self, Change, ChangeKind, OnConflict, Status};

const MAIN: &str = "main";
const LANE_H: f32 = 84.0;
const CARD: Vec2 = Vec2::new(290.0, 64.0);

const INTO: Color32 = Color32::from_rgb(66, 165, 245);
const FROM: Color32 = Color32::from_rgb(255, 183, 77);
const LINE: Color32 = Color32::from_rgb(120, 130, 140);
const BAD: Color32 = Color32::from_rgb(239, 83, 80);

/// どこまで決めたか。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Look,
    /// 取り込む側を選んだ。
    Into(String),
    /// 何を取り込むかを選んでいる。
    What(String),
    /// (取り込む側, 相手) を決め、中身を確かめている。
    Check(String, String),
    Done {
        into: String,
        from: String,
        result: Result<String, String>,
    },
}

type Preview = Result<Vec<Change>, String>;

enum Reply {
    Preview(String, String, Preview),
    Merged(String, String, Result<String, String>),
}

pub struct Branches {
    /// 本体(ブランチの中で開いたときは、`.fm/main` に見えているもの)。
    main: Workspace,
    /// 今開いているのはどれか。
    here: String,
    rows: Vec<BranchMeta>,
    step: Step,
    previews: HashMap<(String, String), Preview>,
    on: OnConflict,
    working: bool,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
}

/// カードに出す内容。
struct Card {
    name: String,
    detail: String,
    note: String,
    note_color: Color32,
}

impl Branches {
    pub fn new(ws: &Workspace) -> Self {
        let main = Workspace {
            root: branch::main_root(ws),
            variant: None,
        };
        let (tx, rx) = channel();
        let mut b = Self {
            here: branch::current(ws).map_or(MAIN.into(), |b| b.name),
            rows: branch::list(&main),
            main,
            step: Step::Look,
            previews: HashMap::new(),
            on: OnConflict::Refuse,
            working: false,
            tx,
            rx,
        };
        // 動作確認用: `A`・`A<`・`A<B` で、その段階から始める。
        if let Ok(s) = std::env::var("FM_GUI_BRANCHES") {
            b.step = match s.split_once('<') {
                None if s.is_empty() => Step::Look,
                None => Step::Into(s),
                Some((a, "")) => Step::What(a.into()),
                Some((a, f)) => Step::Check(a.into(), f.into()),
            };
        }
        b
    }

    pub fn reload(&mut self) {
        self.rows = branch::list(&self.main);
        self.previews.clear();
    }

    fn row(&self, name: &str) -> Option<&BranchMeta> {
        self.rows.iter().find(|b| b.name == name)
    }

    fn mine(&self, name: &str) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let me = std::fs::metadata("/proc/self").map(|m| m.uid());
        match self.row(name) {
            Some(b) => me.is_ok_and(|u| u == b.owner_uid),
            None => true,
        }
    }

    /// `into` に取り込める相手か。だめなら、その理由。
    fn can_take(&self, into: &str, from: &str) -> Result<(), String> {
        if into == from {
            return Err("this is the one being changed".into());
        }
        if into == MAIN && !self.mine(from) && merge::status(&self.main, from) != Status::Pending {
            return Err("its owner has not asked for a merge yet".into());
        }
        Ok(())
    }

    /// 選べる相手で、取り込むものがある(調べている途中のものも含む)。
    fn worth_taking(&self, into: &str, from: &str) -> bool {
        self.can_take(into, from).is_ok()
            && !matches!(
                self.previews.get(&(into.to_string(), from.to_string())),
                Some(Ok(c)) if c.is_empty()
            )
    }

    fn names(&self) -> Vec<String> {
        std::iter::once(MAIN.to_string())
            .chain(self.rows.iter().map(|b| b.name.clone()))
            .collect()
    }

    fn want_preview(&mut self, into: &str, from: &str, ctx: &egui::Context) {
        let key = (into.to_string(), from.to_string());
        if self.previews.contains_key(&key) || self.can_take(into, from).is_err() {
            return;
        }
        // 調べ終わるまでは「空」ではなく、まだ分からないことを示す。
        self.previews.insert(key, Err(String::new()));
        let (main, tx, ctx) = (self.main.clone(), self.tx.clone(), ctx.clone());
        let (into, from) = (into.to_string(), from.to_string());
        std::thread::spawn(move || {
            let r = preview(&main, &into, &from).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Reply::Preview(into, from, r));
            ctx.request_repaint();
        });
    }

    fn start_merge(&mut self, into: &str, from: &str, ctx: &egui::Context) {
        self.working = true;
        let (main, tx, ctx, on) = (self.main.clone(), self.tx.clone(), ctx.clone(), self.on);
        let (into, from) = (into.to_string(), from.to_string());
        std::thread::spawn(move || {
            let r = perform(&main, &into, &from, on).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Reply::Merged(into, from, r));
            ctx.request_repaint();
        });
    }

    /// 裏で調べた結果を受け取る。何かを取り込んだら true(ほかのタブも読み直す)。
    fn poll(&mut self) -> bool {
        let mut merged = false;
        while let Ok(r) = self.rx.try_recv() {
            match r {
                Reply::Preview(into, from, p) => {
                    self.previews.insert((into, from), p);
                }
                Reply::Merged(into, from, result) => {
                    self.working = false;
                    self.on = OnConflict::Refuse;
                    merged |= result.is_ok();
                    self.reload();
                    self.step = Step::Done { into, from, result };
                }
            }
        }
        merged
    }

    /// 描いて、操作を受け付ける。何かを取り込んだら true。
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        let merged = self.poll();
        let ctx = ui.ctx().clone();
        match self.step.clone() {
            Step::What(into) => {
                for n in self.names() {
                    self.want_preview(&into, &n, &ctx);
                }
            }
            Step::Check(into, from) => self.want_preview(&into, &from, &ctx),
            _ => {}
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.headline(ui);
            ui.add_space(6.0);
            if let Some(clicked) = self.picture(ui) {
                self.click(&clicked);
            }
            ui.add_space(8.0);
            self.panel(ui, &ctx);
        });
        merged
    }

    fn click(&mut self, name: &str) {
        if self.working {
            return;
        }
        self.step = match &self.step {
            Step::What(into) if self.worth_taking(into, name) => {
                self.on = OnConflict::Refuse;
                Step::Check(into.clone(), name.into())
            }
            Step::What(into) => Step::What(into.clone()),
            _ => Step::Into(name.into()),
        };
    }

    fn headline(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| match &self.step {
            Step::Look => {
                ui.heading(if self.rows.is_empty() {
                    "No branches yet"
                } else {
                    "Click the one you want to change"
                });
            }
            Step::Into(a) => {
                ui.heading(RichText::new(a).color(INTO));
            }
            Step::What(a) => {
                ui.heading("What do you want to merge into");
                ui.heading(RichText::new(a).color(INTO));
                ui.heading("?");
            }
            Step::Check(a, b)
            | Step::Done {
                into: a, from: b, ..
            } => {
                ui.heading(RichText::new(b).color(FROM));
                ui.heading("→");
                ui.heading(RichText::new(a).color(INTO));
            }
        });
    }

    fn card(&self, name: &str) -> Card {
        let (detail, mut note, mut color) = match self.row(name) {
            None => ("the main work directory".to_string(), String::new(), LINE),
            Some(b) => {
                let note = match merge::status(&self.main, name) {
                    Status::Pending => "asks to be merged into main",
                    Status::Accepted => "merged into main",
                    Status::Rejected => "merge declined",
                    Status::None => "",
                };
                (
                    format!("{} · {}", b.scope.join(" "), branch::user_name(b.owner_uid)),
                    note.to_string(),
                    if note.starts_with("asks") { FROM } else { LINE },
                )
            }
        };
        if let Step::What(into) = &self.step {
            (note, color) = match self.can_take(into, name) {
                Err(e) => (e, LINE),
                Ok(()) => match self.previews.get(&(into.clone(), name.into())) {
                    Some(Ok(c)) if c.is_empty() => ("nothing new".into(), LINE),
                    Some(Ok(c)) => (count(c), FROM),
                    Some(Err(e)) if !e.is_empty() => (e.clone(), BAD),
                    _ => ("looking…".into(), LINE),
                },
            };
        }
        Card {
            name: name.into(),
            detail,
            note,
            note_color: color,
        }
    }

    /// 本体の線から、作った順にブランチが分かれる図。クリックされた名前を返す。
    fn picture(&self, ui: &mut egui::Ui) -> Option<String> {
        let mut names = self.names();
        // 新しいものほど本体の近くに置く(分かれる線が交わらないように)。
        names[1..].sort_by_key(|n| std::cmp::Reverse(self.row(n).map(|b| b.created_ms)));
        let n = names.len();
        let width = ui.available_width().max(620.0);
        let (resp, painter) =
            ui.allocate_painter(Vec2::new(width, LANE_H * n as f32 + 8.0), Sense::hover());
        let o = resp.rect.min;
        let lane = |k: usize| o.y + LANE_H * (k as f32 + 0.5);
        let card_x = o.x + width - CARD.x - 110.0;
        let left = o.x + 24.0;
        // 分かれる位置は、古いブランチほど左。
        let gap = ((card_x - left - 120.0) / n as f32).clamp(24.0, 150.0);

        painter.line_segment(
            [Pos2::new(left, lane(0)), Pos2::new(card_x, lane(0))],
            Stroke::new(4.0, LINE),
        );
        painter.circle_filled(Pos2::new(left, lane(0)), 6.0, LINE);
        for k in 1..n {
            let x = left + gap * (n - k) as f32;
            let (a, b) = (Pos2::new(x, lane(0)), Pos2::new(x + 70.0, lane(k)));
            painter.add(CubicBezierShape::from_points_stroke(
                [
                    a,
                    Pos2::new(x + 36.0, lane(0)),
                    Pos2::new(x + 8.0, lane(k)),
                    b,
                ],
                false,
                Color32::TRANSPARENT,
                Stroke::new(3.0, LINE),
            ));
            painter.line_segment([b, Pos2::new(card_x, lane(k))], Stroke::new(3.0, LINE));
            painter.circle_filled(a, 5.0, LINE);
        }

        let (into, from) = match &self.step {
            Step::Look => (None, None),
            Step::Into(a) | Step::What(a) => (Some(a.as_str()), None),
            Step::Check(a, b)
            | Step::Done {
                into: a, from: b, ..
            } => (Some(a.as_str()), Some(b.as_str())),
        };
        let mut clicked = None;
        let mut hovered = None;
        for (k, name) in names.iter().enumerate() {
            let c = self.card(name);
            let r = Rect::from_min_size(Pos2::new(card_x, lane(k) - CARD.y / 2.0), CARD);
            let choosable = matches!(&self.step, Step::What(i) if self.worth_taking(i, name));
            let dimmed = matches!(self.step, Step::What(_)) && !choosable && into != Some(name);
            let resp = ui.interact(r, ui.scope_id().with(("branch", name)), Sense::click());
            if resp.hovered() && choosable {
                hovered = Some(k);
            }
            let (edge, w) = if into == Some(name) {
                (INTO, 3.0)
            } else if from == Some(name) || (choosable && resp.hovered()) {
                (FROM, 3.0)
            } else if choosable {
                (FROM.gamma_multiply(0.6), 1.5)
            } else if resp.hovered() {
                (Color32::WHITE, 1.5)
            } else {
                (LINE, 1.0)
            };
            let fade = |c: Color32| if dimmed { c.gamma_multiply(0.4) } else { c };
            painter.rect(
                r,
                CornerRadius::same(8),
                Color32::from_rgb(38, 42, 48),
                Stroke::new(w, fade(edge)),
                StrokeKind::Inside,
            );
            let text = |y: f32, s: &str, size: f32, color: Color32| {
                painter.with_clip_rect(r.shrink(4.0)).text(
                    r.min + Vec2::new(12.0, y),
                    Align2::LEFT_TOP,
                    s,
                    FontId::proportional(size),
                    fade(color),
                );
            };
            let here = if *name == self.here {
                "  (open here)"
            } else {
                ""
            };
            text(5.0, &format!("{}{here}", c.name), 16.0, Color32::WHITE);
            text(26.0, &c.detail, 12.5, Color32::from_gray(170));
            text(43.0, &c.note, 12.5, c.note_color);
            if resp.clicked() {
                clicked = Some(name.clone());
            }
        }
        // 相手から取り込む側への矢印(選ぶ前でも、指しているものから出して向きを見せる)。
        let pos = |n: Option<&str>| names.iter().position(|x| Some(x.as_str()) == n);
        if let (Some(a), Some(b)) = (pos(into), pos(from).or(hovered)) {
            let x = card_x + CARD.x;
            let (s, e) = (Pos2::new(x + 2.0, lane(b)), Pos2::new(x + 12.0, lane(a)));
            let bend = 90.0;
            let stroke = Stroke::new(4.0, FROM);
            painter.add(CubicBezierShape::from_points_stroke(
                [s, s + Vec2::new(bend, 0.0), e + Vec2::new(bend, 0.0), e],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    e - Vec2::new(10.0, 0.0),
                    e + Vec2::new(6.0, -8.0),
                    e + Vec2::new(6.0, 8.0),
                ],
                FROM,
                Stroke::NONE,
            ));
        }
        clicked
    }

    fn panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self.step.clone() {
            Step::Look => {
                if self.rows.is_empty() {
                    ui.label("Make one with: fm branch create NAME TARGET...");
                }
            }
            Step::Into(a) => {
                if !self.mine(&a) {
                    ui.label(format!(
                        "{a} belongs to someone else, so you cannot change it. You can still merge it into yours: click yours first."
                    ));
                    return;
                }
                ui.horizontal(|ui| {
                    if big_button(ui, &format!("Merge something into {a}…"), INTO).clicked() {
                        self.step = Step::What(a.clone());
                    }
                    ui.label(format!(
                        "{a} will change; the one you merge stays as it is."
                    ));
                });
            }
            Step::What(a) => {
                ui.horizontal(|ui| {
                    ui.label("Click it in the picture.");
                    if ui.button("Cancel").clicked() {
                        self.step = Step::Into(a.clone());
                    }
                });
            }
            Step::Check(a, b) => self.check(ui, ctx, &a, &b),
            Step::Done { into, from, result } => {
                match result {
                    Ok(s) => {
                        ui.colored_label(Color32::from_rgb(102, 187, 106), format!("✔ {s}"));
                        ui.label(format!("{from} was not changed."));
                    }
                    Err(e) => {
                        ui.colored_label(BAD, format!("Nothing was merged into {into}: {e}"));
                    }
                }
                if ui.button("OK").clicked() {
                    self.step = Step::Look;
                }
            }
        }
    }

    fn check(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, a: &str, b: &str) {
        let back = |me: &mut Self| me.step = Step::What(a.into());
        let changes = match self.previews.get(&(a.to_string(), b.to_string())) {
            Some(Ok(c)) => c.clone(),
            Some(Err(e)) if !e.is_empty() => {
                ui.colored_label(BAD, e);
                if ui.button("Back").clicked() {
                    back(self);
                }
                return;
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking at what would change…");
                });
                return;
            }
        };
        if changes.is_empty() {
            ui.label(format!("{a} already has everything from {b}."));
            if ui.button("Back").clicked() {
                back(self);
            }
            return;
        }
        let conflicts = changes.iter().filter(|c| c.conflict).count();
        ui.label(RichText::new(format!("{a} will change. {b} stays as it is.")).size(15.0));
        ui.add_space(4.0);
        if conflicts > 0 {
            ui.colored_label(
                BAD,
                format!("{conflicts} file(s) were edited on both sides. For those:"),
            );
            ui.radio_value(
                &mut self.on,
                OnConflict::Theirs,
                format!("use {b}'s version"),
            );
            // 本体へは、取り込む側のものを残して続ける形はない(断るか、直してから頼む)。
            if a != MAIN {
                ui.radio_value(
                    &mut self.on,
                    OnConflict::Mine,
                    format!("keep {a}'s version"),
                );
            }
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            let ready = !self.working && (conflicts == 0 || self.on != OnConflict::Refuse);
            ui.add_enabled_ui(ready, |ui| {
                if big_button(ui, &format!("Merge {b} into {a}"), INTO).clicked() {
                    self.start_merge(a, b, ctx);
                }
            });
            if self.working {
                ui.spinner();
            } else if ui.button("Back").clicked() {
                back(self);
            }
        });
        ui.add_space(6.0);
        ui.label(format!("What changes in {a}:"));
        for c in &changes {
            ui.horizontal(|ui| {
                let (sign, color) = match c.kind {
                    ChangeKind::Added => ("+ new", Color32::from_rgb(102, 187, 106)),
                    ChangeKind::Modified => ("~ changed", FROM),
                    ChangeKind::Deleted => ("- deleted", BAD),
                };
                ui.add_sized(
                    [80.0, 16.0],
                    egui::Label::new(RichText::new(sign).color(color).small()),
                );
                ui.monospace(&c.path);
                if c.conflict {
                    ui.colored_label(BAD, "edited on both sides");
                } else if c.rebuilt {
                    ui.weak(format!("{a} keeps its own and rebuilds it if needed"));
                } else if c.outside_scope {
                    ui.weak("not declared by the branch's jobs");
                }
            });
        }
    }
}

fn big_button(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(text)
                .size(15.0)
                .strong()
                .color(Color32::BLACK),
        )
        .fill(color)
        .min_size(Vec2::new(0.0, 32.0)),
    )
}

fn count(c: &[Change]) -> String {
    let n = c.len();
    let both = c.iter().filter(|c| c.conflict).count();
    let s = format!("{n} file{} to take", if n == 1 { "" } else { "s" });
    if both > 0 {
        format!("{s}, {both} edited on both sides")
    } else {
        s
    }
}

fn at(main: &Workspace, name: &str) -> Workspace {
    Workspace {
        root: branch::branch_dir(main, name),
        variant: None,
    }
}

fn preview(main: &Workspace, into: &str, from: &str) -> anyhow::Result<Vec<Change>> {
    if into == MAIN {
        merge::changes(main, from)
    } else {
        merge::incoming(&at(main, into), Some(&main.root), from, &[])
    }
}

fn perform(main: &Workspace, into: &str, from: &str, on: OnConflict) -> anyhow::Result<String> {
    let m = if into == MAIN {
        // 自分のブランチなら、依頼と承認を続けて行う(他人のものは、依頼が来ているときだけ選べる)。
        if merge::status(main, from) != Status::Pending {
            merge::request(&at(main, from), "")?;
        }
        merge::accept(main, from, on == OnConflict::Theirs)?
    } else {
        merge::pull(&at(main, into), Some(&main.root), from, &[], on)?
    };
    let mut s = m.summary(from);
    if let Some(e) = &m.build_error {
        s.push_str(&format!("\nbut `fm build` failed there: {e}"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &std::path::Path, p: &str, s: &str) {
        std::fs::write(root.join(p), s).unwrap();
    }

    #[test]
    fn merges_in_the_direction_that_was_picked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root,
            "Flowfile",
            "Target a\n    Input\n        s = a.src\n    Run\n        cat ${s}\nTarget b\n    Input\n        s = b.src\n    Run\n        cat ${s}\n",
        );
        write(&root, "a.src", "v1\n");
        write(&root, "b.src", "v1\n");
        let ws = Workspace::find(&root, None).unwrap();
        let graph = fm_engine::compile(&ws)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .graph;
        let state = fm_engine::StateDb::open(&ws.state_dir()).unwrap();
        for (n, scope) in [("x", "a"), ("y", "b")] {
            branch::create(&ws, &graph, &state, n, &[scope.into()]).unwrap();
        }
        drop(state);
        let (x, y) = (branch::branch_dir(&ws, "x"), branch::branch_dir(&ws, "y"));
        write(&y, "b.src", "edited in y\n");

        let mut b = Branches::new(&ws);
        assert_eq!(b.names(), ["main", "x", "y"]);
        // 取り込む側 → 何を、の順に選ぶ。自分自身は選べない。
        b.click("x");
        assert_eq!(b.step, Step::Into("x".into()));
        b.step = Step::What("x".into());
        b.click("x");
        assert_eq!(b.step, Step::What("x".into()));
        b.click("y");
        assert_eq!(b.step, Step::Check("x".into(), "y".into()));
        let c = preview(&b.main, "x", "y").unwrap();
        assert_eq!(
            c.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["b.src"]
        );
        perform(&b.main, "x", "y", OnConflict::Refuse).unwrap();
        // 変わるのは取り込む側だけ。
        let read = |r: &std::path::Path| std::fs::read_to_string(r.join("b.src")).unwrap();
        assert_eq!(read(&x), "edited in y\n");
        assert_eq!(read(&y), "edited in y\n");
        assert_eq!(read(&root), "v1\n");
        // 本体へは、自分のブランチなら依頼も兼ねる。
        perform(&b.main, "main", "x", OnConflict::Refuse).unwrap();
        assert_eq!(read(&root), "edited in y\n");
        assert_eq!(merge::status(&ws, "x"), Status::Accepted);
    }
}
