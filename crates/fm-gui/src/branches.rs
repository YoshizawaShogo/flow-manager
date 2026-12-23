//! Branches タブ: 本体とブランチを図で見て、「何を・どこへ取り込むか」を選ぶ。
//!
//! マージは向きを間違えやすいので、次の順に 1 つずつ決める。
//! 1. 変えたい方(取り込む側)を図でクリックする
//! 2. 何を取り込むかを、図か一覧から選ぶ(取り込める件数を添える)
//! 3. 矢印と「A が変わり、B はそのまま」の文、変わるファイルを見てから、TUI に渡す
//!
//! 実際に取り込むのは TUI(確認の窓に答えてから)。ここでは何も書き換えない。

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::epaint::CubicBezierShape;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2,
};
use fm_engine::Workspace;
use fm_engine::branch::{self, BranchMeta};
use fm_engine::merge::{self, Change, ChangeKind, MAIN, Status};

/// なぜここで完結しないのか(押したのに変わらない、と思われる所で伝える)。
pub const VIEW_ONLY: &str = "This window is view only: it never changes anything. \
     Runs and merges are all confirmed in one place, the TUI.";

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
    /// TUI に渡し、答えを待っている。
    Asked(String, String),
    /// 複製か名前の変更を TUI に頼んだ: (元, そのときにあったブランチ)。
    Copying(String, Vec<String>),
    Done {
        into: String,
        from: String,
        result: Result<String, String>,
    },
}

type Preview = Result<Vec<Change>, String>;

/// 調べ終わった (取り込む側, 相手, 変わるもの)。
type Reply = (String, String, Preview);

/// TUI への頼み。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Merge {
        into: String,
        from: String,
    },
    Copy {
        from: String,
    },
    Rename {
        from: String,
    },
    /// 開く(TUI があれば、TUI も移る)。
    Open {
        branch: String,
    },
}

pub struct Branches {
    /// 本体(ブランチの中で開いたときは、`.fm/main` に見えているもの)。
    main: Workspace,
    /// 今開いているのはどれか。
    pub here: String,
    rows: Vec<BranchMeta>,
    /// 開いている場所と、書き込める人(本体と各ブランチ)。
    ws: Workspace,
    who: std::collections::BTreeMap<String, fm_engine::who::Writers>,
    step: Step,
    previews: HashMap<(String, String), Preview>,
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

/// 本体(ブランチの中で開いたときは、`.fm/main` に見えているもの)。
pub fn main_of(ws: &Workspace) -> Workspace {
    Workspace {
        root: branch::main_root(ws),
        variant: None,
    }
}

impl Branches {
    /// ブランチがあるか(なければ、どれを見ているかを書くまでもない)。
    pub fn any(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn new(ws: &Workspace) -> Self {
        let main = main_of(ws);
        let (tx, rx) = channel();
        let mut b = Self {
            here: branch::current(ws).map_or(MAIN.into(), |b| b.name),
            rows: branch::list(&main),
            who: fm_engine::who::all(ws),
            ws: ws.clone(),
            main,
            step: Step::Look,
            previews: HashMap::new(),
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
        self.who = fm_engine::who::all(&self.ws);
        self.previews.clear();
        // 頼んだ複製ができたら、それを選ぶ。
        if let Step::Copying(_, before) = &self.step
            && let Some(new) = self.names().into_iter().find(|n| !before.contains(n))
        {
            self.step = Step::Into(new);
        }
    }

    fn row(&self, name: &str) -> Option<&BranchMeta> {
        self.rows.iter().find(|b| b.name == name)
    }

    /// 書き込める人。
    fn who(&self, name: &str) -> String {
        self.who.get(name).map(|w| w.short()).unwrap_or_default()
    }

    /// 自分が書けるか。
    fn mine(&self, name: &str) -> bool {
        fm_engine::who::can_write(&merge::place(&self.main, name).root)
    }

    /// `into` に取り込める相手か。だめなら、その理由。
    fn can_take(&self, into: &str, from: &str) -> Result<(), String> {
        if into == from {
            return Err("this is the one being changed".into());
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
            let r = merge::preview_between(&main, &into, &from).map_err(|e| format!("{e:#}"));
            let _ = tx.send((into, from, r));
            ctx.request_repaint();
        });
    }

    /// TUI からの結果。
    pub fn answered(&mut self, into: String, from: String, result: Result<String, String>) {
        self.reload();
        self.step = Step::Done { into, from, result };
    }

    /// TUI が閉じたので、答えはもう来ない。
    pub fn unlinked(&mut self) {
        if let Step::Copying(from, _) = &self.step {
            self.step = Step::Into(from.clone());
        }
        if let Step::Asked(into, from) = self.step.clone() {
            self.answered(into, from, Err("the TUI was closed".into()));
        }
    }

    /// 描いて、操作を受け付ける。`linked` は、頼める TUI があるか。取り込みたいものが決まったら返す。
    pub fn show(&mut self, ui: &mut egui::Ui, linked: bool) -> Option<Ask> {
        while let Ok((into, from, p)) = self.rx.try_recv() {
            self.previews.insert((into, from), p);
        }
        let mut ask = None;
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
            ask = self.panel(ui, linked);
        });
        match &ask {
            Some(Ask::Merge { into, from }) => {
                self.step = Step::Asked(into.clone(), from.clone());
            }
            Some(Ask::Open { .. }) | None => {}
            Some(Ask::Copy { from } | Ask::Rename { from }) => {
                self.step = Step::Copying(from.clone(), self.names())
            }
        }
        ask
    }

    fn click(&mut self, name: &str) {
        self.step = match &self.step {
            Step::Asked(..) => return,
            Step::Copying(..) => Step::Into(name.into()),
            Step::What(into) if self.worth_taking(into, name) => {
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
            Step::Into(a) | Step::Copying(a, _) => {
                ui.heading(RichText::new(a).color(INTO));
            }
            Step::What(a) => {
                ui.heading("What do you want to merge into");
                ui.heading(RichText::new(a).color(INTO));
                ui.heading("?");
            }
            Step::Check(a, b)
            | Step::Asked(a, b)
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
            None => (
                format!("the main work directory · {}", self.who(name)),
                String::new(),
                LINE,
            ),
            Some(b) => {
                let note = match merge::status(&self.main, name) {
                    Status::Pending => "asks to be merged into main",
                    Status::Accepted => "merged into main",
                    Status::Rejected => "merge declined",
                    Status::None => "",
                };
                (
                    format!("{} · {}", b.scope_text(), self.who(name)),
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
            Step::Into(a) | Step::What(a) | Step::Copying(a, _) => (Some(a.as_str()), None),
            Step::Check(a, b)
            | Step::Asked(a, b)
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

    fn panel(&mut self, ui: &mut egui::Ui, linked: bool) -> Option<Ask> {
        match self.step.clone() {
            Step::Look => {
                if self.rows.is_empty() {
                    ui.label("Make one with: fm branch create NAME TARGET...");
                }
            }
            Step::Copying(a, _) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let text = format!("Now answer in the TUI: it asks for the new name ({a}).");
                    ui.label(RichText::new(text).size(15.0));
                    if ui.button("Back").clicked() {
                        self.step = Step::Into(a.clone());
                    }
                });
                ui.weak(VIEW_ONLY);
            }
            Step::Into(a) => {
                let mut copy = None;
                if a != self.here {
                    ui.horizontal(|ui| {
                        let (text, about) = if linked {
                            (format!("Open {a}"), "The TUI goes there too.")
                        } else {
                            (
                                format!("Show the graph of {a}"),
                                "This only changes what you see here.",
                            )
                        };
                        if big_button(ui, &text, Color32::from_rgb(102, 187, 106)).clicked() {
                            copy = Some(Ask::Open { branch: a.clone() });
                        }
                        ui.label(about);
                    });
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(linked, |ui| {
                        if big_button(ui, &format!("Send to the TUI: copy {a}"), FROM).clicked() {
                            copy = Some(Ask::Copy { from: a.clone() });
                        }
                        if a != MAIN && ui.button("Send to the TUI: rename it").clicked() {
                            copy = Some(Ask::Rename { from: a.clone() });
                        }
                    });
                    ui.label(if linked {
                        format!("A copy is for trying things: {a} stays as it is.")
                    } else {
                        "To copy it, open this window from `fm tui` (press g).".into()
                    });
                });
                ui.add_space(6.0);
                if copy.is_some() {
                    return copy;
                }
                if !self.mine(&a) {
                    ui.label(format!(
                        "You cannot write to {a}, so you cannot change it. You can still merge it into yours: click yours first."
                    ));
                    return None;
                }
                ui.horizontal(|ui| {
                    if big_button(ui, &format!("Choose what to merge into {a}…"), INTO).clicked()
                    {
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
            Step::Check(a, b) => return self.check(ui, linked, &a, &b),
            Step::Asked(a, b) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!(
                            "Now answer in the TUI: it asks whether to merge {b} into {a}."
                        ))
                        .size(15.0),
                    );
                });
                ui.weak(VIEW_ONLY);
            }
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
        None
    }

    fn check(&mut self, ui: &mut egui::Ui, linked: bool, a: &str, b: &str) -> Option<Ask> {
        let mut ask = None;
        let back = |me: &mut Self| me.step = Step::What(a.into());
        let changes = match self.previews.get(&(a.to_string(), b.to_string())) {
            Some(Ok(c)) => c.clone(),
            Some(Err(e)) if !e.is_empty() => {
                ui.colored_label(BAD, e);
                if ui.button("Back").clicked() {
                    back(self);
                }
                return None;
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking at what would change…");
                });
                return None;
            }
        };
        if changes.is_empty() {
            ui.label(format!("{a} already has everything from {b}."));
            if ui.button("Back").clicked() {
                back(self);
            }
            return None;
        }
        let conflicts = changes.iter().filter(|c| c.conflict).count();
        ui.label(RichText::new(format!("{a} will change. {b} stays as it is.")).size(15.0));
        ui.add_space(4.0);
        if conflicts > 0 {
            ui.colored_label(
                BAD,
                format!("{conflicts} file(s) were edited on both sides; the TUI asks which version to use."),
            );
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(linked, |ui| {
                let text = format!("Send to the TUI: merge {b} into {a}");
                if big_button(ui, &text, INTO).clicked() {
                    ask = Some(Ask::Merge {
                        into: a.into(),
                        from: b.into(),
                    });
                }
            });
            if ui.button("Back").clicked() {
                back(self);
            }
        });
        if !linked {
            ui.label(VIEW_ONLY);
            ui.label("To merge, open this window from `fm tui` (press g), or use the TUI itself.");
        }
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
        ask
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

#[cfg(test)]
mod tests {
    use super::*;
    use fm_engine::merge::{OnConflict, merge_between, preview_between};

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
        let c = preview_between(&b.main, "x", "y").unwrap();
        assert_eq!(
            c.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["b.src"]
        );
        merge_between(&b.main, "x", "y", OnConflict::Refuse).unwrap();
        b.answered("x".into(), "y".into(), Ok("merged".into()));
        assert!(matches!(&b.step, Step::Done { into, .. } if into == "x"));
        // 答えを待っている間に TUI が閉じたら、待ち続けない。
        b.step = Step::Asked("x".into(), "y".into());
        b.unlinked();
        assert!(matches!(&b.step, Step::Done { result: Err(_), .. }));
        // 頼んだ複製ができたら、それを選んだ状態になる。
        b.step = Step::Copying("x".into(), b.names());
        b.reload();
        assert!(matches!(b.step, Step::Copying(..)));
        branch::copy(&ws, "x", "x-2").unwrap();
        b.reload();
        assert_eq!(b.step, Step::Into("x-2".into()));
        // 変わるのは取り込む側だけ。
        let read = |r: &std::path::Path| std::fs::read_to_string(r.join("b.src")).unwrap();
        assert_eq!(read(&x), "edited in y\n");
        assert_eq!(read(&y), "edited in y\n");
        assert_eq!(read(&root), "v1\n");
        // 本体へは、依頼がなくても取り込める。
        merge_between(&b.main, "main", "x", OnConflict::Refuse).unwrap();
        assert_eq!(read(&root), "edited in y\n");
        assert_eq!(merge::status(&ws, "x"), Status::None);
    }
}
