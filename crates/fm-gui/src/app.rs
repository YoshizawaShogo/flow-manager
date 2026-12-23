//! 画面: 左に階層、中央に依存グラフ/タイムライン、下に選んだジョブの詳細とログ。

use std::collections::{BTreeSet, HashMap};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2, epaint::CubicBezierShape,
};
use fm_engine::JobStatus;
use fm_engine::link::{Message, Selection};
use fm_engine::tree::{self, Pick};

use crate::branches::{Ask, Branches, main_of};
use crate::link::Link;
use crate::model::{Model, Shown};
use crate::view::{self, Folds, Node, View, within};

const NODE_W: f32 = 170.0;
const NODE_H: f32 = 32.0;
const LAYER_GAP: f32 = 230.0;
const ROW_GAP: f32 = 48.0;
const ZOOM: std::ops::RangeInclusive<f32> = 0.1..=2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Graph,
    Timeline,
    Branches,
}

pub struct GuiApp {
    model: Model,
    branches: Branches,
    ctx: egui::Context,
    main: fm_engine::Workspace,
    tab: Tab,
    selected: Option<String>,
    /// 複数選択したジョブ(Ctrl+クリック)。TUI の □ と同じもの。
    picked: BTreeSet<String>,
    /// この GUI を開いた TUI。単独で開いたなら、ない。
    link: Option<Link>,
    scene_rect: Rect,
    /// 動作確認用: `FM_GUI_SCREENSHOT=path.ppm` なら数フレーム描いてから画面を保存して終了する。
    screenshot: Option<String>,
    frames: usize,
    /// 次に描くとき、図の全体が見えるように合わせる。
    fit: bool,
    folds: Folds,
    view: View,
    /// `view` を作ったときのもの(違えば作り直す)。
    view_of: Option<(u64, Folds)>,
    /// 開け閉めしたグループと、押したボタンの場所。作り直した図でも、ボタンが同じ所に見えるようにする
    /// (続けて押せば元に戻り、縮んだ箱を見失わない)。
    keep_at: Option<(String, Pos2)>,
    /// 選んだものが見えていなければ、次に描くときに見える所まで動かす。
    reveal: bool,
}

impl GuiApp {
    pub fn new(
        ctx: &egui::Context,
        ws: fm_engine::Workspace,
        linked: bool,
        show: Option<String>,
    ) -> Self {
        let mut app = Self {
            branches: Branches::new(&ws),
            ctx: ctx.clone(),
            main: main_of(&ws),
            model: Model::new(ws, ctx),
            tab: match std::env::var("FM_GUI_TAB").as_deref() {
                Ok("timeline") => Tab::Timeline,
                Ok("branches") => Tab::Branches,
                _ => Tab::Graph,
            },
            picked: BTreeSet::new(),
            link: linked.then(|| Link::stdio(ctx)),
            scene_rect: Rect::ZERO,
            screenshot: std::env::var("FM_GUI_SCREENSHOT").ok(),
            selected: std::env::var("FM_GUI_SELECT").ok(),
            frames: 0,
            fit: true,
            folds: folds_from_env(),
            view: View::default(),
            view_of: None,
            keep_at: None,
            reveal: false,
        };
        if let Some(b) = show {
            app.show(&b);
        }
        app
    }
}

/// 動作確認用: `FM_GUI_FOCUS=名前` なら、その中だけを見て始める。
fn folds_from_env() -> Folds {
    let mut f = Folds::default();
    f.look_at(std::env::var("FM_GUI_FOCUS").ok());
    f
}

/// グループの見せ方の操作。
enum Look {
    Toggle(String),
    At(Option<String>),
}

/// 箱の右上のボタンの絵。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Plus,
    Minus,
    /// 四隅の角(この中だけを見る)。
    Focus,
}

fn glyph_button(ui: &egui::Ui, r: Rect, key: (&str, &str), g: Glyph, hint: &str) -> bool {
    let resp = ui
        .interact(r, ui.scope_id().with(key), Sense::click())
        .on_hover_text(hint);
    #[cfg(test)]
    {
        let ctx = ui.ctx();
        let to = ctx.layer_transform_to_global(ui.layer_id());
        let at = to.unwrap_or_default() * r.center();
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(key), at));
    }
    let p = ui.painter();
    let back = if resp.hovered() { 110 } else { 62 };
    p.rect_filled(r, CornerRadius::same(4), Color32::from_gray(back));
    let line = Stroke::new(1.6, Color32::WHITE);
    let c = Rect::from_center_size(r.center(), Vec2::splat(r.height() * 0.5));
    if g == Glyph::Focus {
        let k = c.width() * 0.32;
        for (corner, x, y) in [
            (c.left_top(), k, k),
            (c.right_top(), -k, k),
            (c.left_bottom(), k, -k),
            (c.right_bottom(), -k, -k),
        ] {
            p.line_segment([corner, corner + Vec2::new(x, 0.0)], line);
            p.line_segment([corner, corner + Vec2::new(0.0, y)], line);
        }
    } else {
        p.line_segment([c.left_center(), c.right_center()], line);
        if g == Glyph::Plus {
            p.line_segment([c.center_top(), c.center_bottom()], line);
        }
    }
    resp.clicked()
}

/// 窓の端をつかんで大きさを変える(枠を自前で描いているので、これも自前で行う)。
fn resize_from_edges(ctx: &egui::Context) {
    let (rect, pos, pressed, fixed) = ctx.input(|i| {
        let v = i.viewport();
        (
            i.content_rect(),
            i.pointer.latest_pos(),
            i.pointer.primary_pressed(),
            v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false),
        )
    });
    let Some((dir, cursor)) = pos.filter(|_| !fixed).and_then(|p| resize_zone(rect, p)) else {
        return;
    };
    ctx.set_cursor_icon(cursor);
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

/// 端は 6、角は 18 ピクセルまでをつかめる範囲にする。上の角だけは、× を押せるように 6 まで。
fn resize_zone(r: Rect, p: Pos2) -> Option<(egui::ResizeDirection, egui::CursorIcon)> {
    use egui::{CursorIcon as C, ResizeDirection as D};
    if !r.contains(p) {
        return None;
    }
    let (left, right) = (p.x - r.left(), r.right() - p.x);
    let (top, bottom) = (p.y - r.top(), r.bottom() - p.y);
    let corner = |side: f32| side <= 18.0 && bottom <= 18.0;
    let top_corner = |side: f32| side <= 6.0 && top <= 6.0;
    Some(if corner(right) {
        (D::SouthEast, C::ResizeSouthEast)
    } else if corner(left) {
        (D::SouthWest, C::ResizeSouthWest)
    } else if top_corner(right) {
        (D::NorthEast, C::ResizeNorthEast)
    } else if top_corner(left) {
        (D::NorthWest, C::ResizeNorthWest)
    } else if right <= 6.0 {
        (D::East, C::ResizeEast)
    } else if left <= 6.0 {
        (D::West, C::ResizeWest)
    } else if bottom <= 6.0 {
        (D::South, C::ResizeSouth)
    } else if top <= 6.0 {
        (D::North, C::ResizeNorth)
    } else {
        return None;
    })
}

/// 題の帯のボタン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowButton {
    Minimize,
    Maximize,
    Close,
}

/// 題の帯: つかんで動かす、ダブルクリックで最大化、右に最小化・最大化・閉じる。
fn title_bar(ui: &mut egui::Ui, title: &str) {
    let size = Vec2::new(ui.available_width(), 28.0);
    let (bar, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let ctx = ui.ctx().clone();
    ui.painter().with_clip_rect(bar).text(
        bar.left_center() + Vec2::new(4.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(14.0),
        Color32::from_gray(210),
    );
    if resp.double_clicked() {
        toggle_maximized(&ctx);
    } else if resp.drag_started_by(egui::PointerButton::Primary) {
        // 端をつかんだときは、大きさを変える方だけにする。
        let from = ctx.input(|i| i.pointer.press_origin());
        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if max || from.is_none_or(|p| resize_zone(ctx.content_rect(), p).is_none()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }
    let mut right = bar.right();
    for (b, hint) in [
        (WindowButton::Close, "Close"),
        (WindowButton::Maximize, "Maximize / restore (F11)"),
        (WindowButton::Minimize, "Minimize"),
    ] {
        let r = Rect::from_min_max(
            Pos2::new(right - 40.0, bar.top() + 2.0),
            Pos2::new(right, bar.bottom() - 2.0),
        );
        right -= 44.0;
        let resp = ui
            .interact(r, ui.scope_id().with(hint), Sense::click())
            .on_hover_text(hint);
        let hot = resp.hovered();
        // 閉じるは、いつでも見つけられるように赤くしておく。
        let back = match (b, hot) {
            (WindowButton::Close, false) => Color32::from_rgb(198, 40, 40),
            (WindowButton::Close, true) => Color32::from_rgb(244, 67, 54),
            (_, false) => Color32::from_gray(55),
            (_, true) => Color32::from_gray(90),
        };
        let p = ui.painter();
        p.rect_filled(r, CornerRadius::same(4), back);
        let line = Stroke::new(1.8, Color32::WHITE);
        let c = Rect::from_center_size(r.center(), Vec2::splat(10.0));
        match b {
            WindowButton::Close => {
                p.line_segment([c.left_top(), c.right_bottom()], line);
                p.line_segment([c.right_top(), c.left_bottom()], line);
            }
            WindowButton::Maximize => {
                p.rect_stroke(c, CornerRadius::ZERO, line, StrokeKind::Middle);
            }
            WindowButton::Minimize => {
                p.line_segment([c.left_center(), c.right_center()], line);
            }
        }
        if resp.clicked() {
            match b {
                WindowButton::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                WindowButton::Maximize => toggle_maximized(&ctx),
                WindowButton::Minimize => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            }
        }
    }
}

/// 窓を最大化する。最大化していれば元に戻す。
fn toggle_maximized(ctx: &egui::Context) {
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
}

fn color(s: impl Into<Shown>) -> Color32 {
    let s = match s.into() {
        Shown::Changed => return Color32::from_rgb(186, 104, 200),
        Shown::Undecided => return Color32::from_rgb(126, 100, 134),
        Shown::Status(s) => s,
    };
    match s {
        JobStatus::Ok | JobStatus::UpToDate => Color32::from_rgb(76, 175, 80),
        JobStatus::Failed => Color32::from_rgb(229, 57, 53),
        JobStatus::Cancelled => Color32::from_rgb(183, 28, 28),
        JobStatus::Skipped => Color32::from_rgb(255, 179, 0),
        JobStatus::Running => Color32::from_rgb(30, 136, 229),
        JobStatus::Waiting => Color32::from_rgb(97, 97, 97),
        JobStatus::Queued => Color32::from_rgb(253, 216, 53),
    }
}

/// 複数選択に足すクリックか(Ctrl を押している)。
fn adding(ui: &egui::Ui) -> bool {
    ui.input(|i| i.modifiers.command)
}

/// ノードの塗り(状態の色を暗い背景に混ぜた不透明な色。辺が透けないように)。
fn fill(s: Shown) -> Color32 {
    let c = color(s);
    let mix = |a: u8| (f32::from(a) * 0.3 + 32.0 * 0.7) as u8;
    Color32::from_rgb(mix(c.r()), mix(c.g()), mix(c.b()))
}

/// 右上がりの斜線で網掛けにする。
fn hatch(ui: &egui::Ui, r: Rect, c: Color32) {
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    let mut x = r.left() - r.height();
    while x < r.right() {
        let from = Pos2::new(x, r.bottom());
        let to = Pos2::new(x + r.height(), r.top());
        p.line_segment([from, to], Stroke::new(2.0, c));
        x += 9.0;
    }
}

fn mark(s: Shown) -> &'static str {
    let s = match s {
        Shown::Changed => return "⟳",
        Shown::Undecided => return "?",
        Shown::Status(s) => s,
    };
    match s {
        JobStatus::Ok | JobStatus::UpToDate => "✔",
        JobStatus::Failed => "✘",
        JobStatus::Cancelled => "■",
        JobStatus::Skipped => "⊘",
        JobStatus::Running => "●",
        JobStatus::Waiting => "○",
        JobStatus::Queued => "◌",
    }
}

impl From<JobStatus> for Shown {
    fn from(s: JobStatus) -> Self {
        Shown::Status(s)
    }
}

/// 状態の言葉。
fn word(s: Shown) -> &'static str {
    match s {
        Shown::Changed => "changed since its last run",
        Shown::Undecided => "undecided: its ManagedTarget may not make it again",
        Shown::Status(JobStatus::Ok | JobStatus::UpToDate) => "done",
        Shown::Status(JobStatus::Failed) => "failed",
        Shown::Status(JobStatus::Cancelled) => "stopped",
        Shown::Status(JobStatus::Skipped) => "skipped",
        Shown::Status(JobStatus::Running) => "running",
        Shown::Status(JobStatus::Waiting) => "not run yet",
        Shown::Status(JobStatus::Queued) => "queued",
    }
}

/// 1 つの辺に寄せずに、`n` 本のうち `k` 本目が出入りする高さ(中央からのずれ)。
fn port(k: usize, n: usize) -> f32 {
    let step = (NODE_H * 0.6 / n as f32).min(7.0);
    (k as f32 - (n as f32 - 1.0) / 2.0) * step
}

/// 箱の右上の、開け閉めのボタンの場所(開いた枠でも畳んだ箱でも同じ)。
fn fold_button(r: Rect) -> Rect {
    let at = Pos2::new(r.right() - 14.0, r.top() + 13.0);
    Rect::from_center_size(at, Vec2::splat(18.0))
}

/// `target` が全部見えるように `view` を動かす。動かす量は最小にし、入りきらないときだけ広げる。
fn bring_into(view: Rect, target: Rect) -> Rect {
    let size = view.size().max(target.size());
    let view = Rect::from_center_size(view.center(), size);
    let shift = |lo: f32, hi: f32, a: f32, b: f32| (a - lo).min(0.0) + (b - hi).max(0.0);
    view.translate(Vec2::new(
        shift(view.left(), view.right(), target.left(), target.right()),
        shift(view.top(), view.bottom(), target.top(), target.bottom()),
    ))
}

fn node_rect(p: &crate::layout::Pos) -> Rect {
    let at = Pos2::new(p.layer as f32 * LAYER_GAP, p.row * ROW_GAP);
    Rect::from_min_size(at, Vec2::new(NODE_W, NODE_H))
}

fn group_rect(g: &crate::layout::Group) -> Rect {
    let pad = 8.0 + 6.0 * g.height.min(3) as f32;
    Rect::from_min_max(
        Pos2::new(g.layers.0 as f32 * LAYER_GAP - pad, g.top * ROW_GAP),
        Pos2::new(
            g.layers.1 as f32 * LAYER_GAP + NODE_W + pad,
            g.bottom * ROW_GAP - 8.0,
        ),
    )
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m {:02}s", ms / 60_000, ms % 60_000 / 1000)
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}

impl GuiApp {
    fn draw(&mut self, ui: &mut egui::Ui) {
        self.hear(ui.ctx());
        self.paint(ui);
        self.tell();
    }

    fn paint(&mut self, ui: &mut egui::Ui) {
        if self.model.poll() {
            self.branches.reload();
        }
        if let Some(path) = self.screenshot.clone() {
            self.frames += 1;
            // 動作確認用: 最大化してから撮る。
            if self.frames == 5 && std::env::var_os("FM_GUI_MAXIMIZE").is_some() {
                toggle_maximized(ui.ctx());
            }
            // 開いている間の変化を確かめたいときは、FM_GUI_SCREENSHOT_AFTER=秒 で待つ。
            let after = std::env::var("FM_GUI_SCREENSHOT_AFTER").ok();
            let after = after.and_then(|s| s.parse().ok()).unwrap_or(0.0);
            if self.frames >= 40 && ui.input(|i| i.time) >= after {
                self.screenshot = None;
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::ScreenshotCallback::new(move |img| {
                            let [w, h] = img.size;
                            let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
                            for p in &img.pixels {
                                data.extend_from_slice(&[p.r(), p.g(), p.b()]);
                            }
                            let _ = std::fs::write(&path, data);
                            std::process::exit(0);
                        }),
                    ));
            }
            ui.ctx().request_repaint();
        }
        if self.model.live {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        }

        resize_from_edges(ui.ctx());
        if ui.input(|i| i.key_pressed(egui::Key::F11)) {
            toggle_maximized(ui.ctx());
        }

        // Esc は、まず複数選択を外す(なければ、範囲を絞るのをやめる)。
        if !self.picked.is_empty()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.picked.clear();
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            title_bar(ui, &format!("fm — {}", self.main.root.display()));
            ui.horizontal(|ui| {
                // 図がどのブランチのものかを、いつも書いておく。
                if self.branches.any() {
                    let here = self.branches.here.clone();
                    let other = here != fm_engine::merge::MAIN;
                    let c = if other { Color32::from_rgb(253, 216, 53) } else { Color32::LIGHT_GRAY };
                    let label = RichText::new(format!("Branch: {here}")).color(c).strong();
                    let hint = "what this window shows; click to choose another";
                    if ui.link(label).on_hover_text(hint).clicked() {
                        self.tab = Tab::Branches;
                    }
                    ui.separator();
                }
                ui.selectable_value(&mut self.tab, Tab::Graph, "Graph");
                ui.selectable_value(&mut self.tab, Tab::Timeline, "Timeline");
                ui.selectable_value(&mut self.tab, Tab::Branches, "Branches");
                ui.separator();
                let state = match (self.model.live, self.model.finished) {
                    (true, None) => RichText::new("● running").color(color(JobStatus::Running)),
                    (_, Some(true)) => RichText::new("finished").color(color(JobStatus::Ok)),
                    (_, Some(false)) => {
                        RichText::new("finished with errors").color(color(JobStatus::Failed))
                    }
                    (false, None) => RichText::new("idle").weak(),
                };
                if let Some(id) = &self.model.run_id {
                    ui.label(format!("run {id}"));
                }
                ui.label(state);
                ui.separator();
                ui.weak("view only").on_hover_text(if self.link.is_some() {
                    format!(
                        "{}\nWhat you select here is selected in the TUI too: press r there to run it.",
                        crate::branches::VIEW_ONLY
                    )
                } else {
                    format!(
                        "{}\nOpen this window from `fm tui` (press g) to share the selection with it.",
                        crate::branches::VIEW_ONLY
                    )
                });
                if !self.model.stale.is_empty() {
                    ui.separator();
                    let text = RichText::new("the Flowfile changed: Reload (R) in the TUI");
                    ui.label(text.color(color(JobStatus::Skipped)))
                        .on_hover_text(self.model.stale.join("\n"));
                }
                if !self.picked.is_empty() {
                    ui.separator();
                    let hint = if self.link.is_some() {
                        "they are selected in the TUI too: r there runs them, B makes a branch for them"
                    } else {
                        "open this window from `fm tui` (press g) to run what you select"
                    };
                    ui.label(format!("{} selected", self.picked.len()))
                        .on_hover_text(hint);
                    if ui.button("Clear").on_hover_text("Esc").clicked() {
                        self.picked.clear();
                    }
                }
            });
            ui.add_space(2.0);
        });
        // 影が付かないので、背景の窓との境が分かるように縁を引く。
        ui.ctx()
            .layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("edge"),
            ))
            .rect_stroke(
                ui.ctx().content_rect(),
                CornerRadius::ZERO,
                Stroke::new(1.0, Color32::from_gray(110)),
                StrokeKind::Inside,
            );

        egui::Panel::left("tree")
            .resizable(true)
            .default_size(260.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let nodes = self.model.tree.clone();
                    for n in &nodes {
                        self.tree_node(ui, n);
                    }
                });
            });

        // ブランチの図には、ジョブの詳細は要らない(その分を広く使う)。
        if self.tab != Tab::Branches {
            egui::Panel::bottom("details")
                .resizable(true)
                .default_size(240.0)
                .min_size(140.0)
                .show(ui, |ui| {
                    self.details(ui);
                });
        }

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Graph => self.graph(ui),
            Tab::Timeline => self.timeline(ui),
            Tab::Branches => match (self.branches.show(ui, self.link.is_some()), &self.link) {
                (Some(Ask::Open { branch }), None) => {
                    self.show(&branch);
                    self.tab = Tab::Graph;
                }
                (Some(a), Some(link)) => {
                    if matches!(a, Ask::Open { .. }) {
                        self.tab = Tab::Graph;
                    }
                    link.send(match a {
                        Ask::Merge { into, from } => Message::Merge { into, from },
                        Ask::Copy { from } => Message::Copy { from },
                        Ask::Rename { from } => Message::Rename { from },
                        Ask::Open { branch } => Message::Open { branch },
                    });
                }
                _ => {}
            },
        });
    }
}

impl GuiApp {
    /// 図などを、別のブランチ(か本体)のものに替える。
    fn show(&mut self, branch: &str) {
        if self.branches.here == branch {
            return;
        }
        let at = fm_engine::merge::place(&self.main, branch);
        self.model = Model::new(at, &self.ctx);
        self.branches.here = branch.to_string();
        // ジョブが違うので、前のブランチでの選択や見せ方は持ち越さない。
        self.selected = None;
        self.picked.clear();
        self.folds = Folds::default();
        self.view_of = None;
        self.keep_at = None;
        self.fit = true;
        if let Some(link) = &mut self.link {
            // 空にした選択を、TUI に送り返さない(続けて TUI の選択が届く)。
            link.shared = Selection::default();
        }
    }

    /// TUI から届いたものを反映する。
    fn hear(&mut self, ctx: &egui::Context) {
        // 窓に戻ってきたら読み直す(ほかの窓で入力ファイルを直したかもしれない)。
        let back = |e: &egui::Event| matches!(e, egui::Event::WindowFocused(true));
        if ctx.input(|i| i.events.iter().any(back)) {
            self.model.reread();
        }
        let Some(link) = &mut self.link else { return };
        let (messages, open) = link.receive();
        if !open {
            self.link = None;
        }
        for m in messages {
            match m {
                Message::Select(s) => {
                    if let Some(link) = &mut self.link {
                        link.shared = s.clone();
                    }
                    // 絞った範囲の外のものなら、見ている所は変えない(利用者が GUI で決めた範囲なので)。
                    self.reveal |= s.current != self.selected
                        && s.current.as_ref().is_some_and(|n| self.folds.shows(n));
                    self.selected = s.current;
                    self.picked = s.picked;
                }
                Message::Merged { into, from, result } => {
                    self.branches.answered(into, from, result);
                    self.model.reread();
                }
                Message::Raise => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Message::Show { branch } => self.show(&branch),
                // GUI から送るもの、TUI どうしのもの。
                _ => {}
            }
        }
        if !open {
            self.branches.unlinked();
        }
    }

    /// ここで選んだものを TUI に伝える。
    fn tell(&mut self) {
        let Some(link) = &mut self.link else { return };
        let now = Selection {
            current: self.selected.clone(),
            picked: self.picked.clone(),
        };
        if link.shared != now {
            link.shared = now.clone();
            link.send(Message::Select(now));
        }
    }

    /// Ctrl+クリック: 今選んでいるものに足すか、選んであれば外す。
    fn add(&mut self, name: &str) {
        let nodes = &self.model.tree;
        let infos = &self.model.infos;
        if self.picked.is_empty()
            && let Some(n) = self.selected.as_ref().and_then(|s| tree::find(nodes, s))
        {
            self.picked.extend(tree::jobs_under(infos, n));
        }
        if let Some(n) = tree::find(nodes, name) {
            tree::toggle_pick(infos, n, &mut self.picked);
        }
        // 詳細に出すのは、一覧で一番下のもの(TUI と同じ決まり)。
        self.selected = tree::last_picked(nodes, &self.picked);
    }

    /// 選んだ見た目にするか。複数選んでいれば、その全部。
    fn is_on(&self, name: &str) -> bool {
        if self.picked.is_empty() {
            self.selected.as_deref() == Some(name)
        } else {
            self.pick_of(name) == Pick::All
        }
    }

    fn pick_of(&self, name: &str) -> Pick {
        if self.picked.is_empty() {
            return Pick::None;
        }
        tree::find(&self.model.tree, name).map_or(Pick::None, |n| {
            tree::pick_state(&self.model.infos, n, &self.picked)
        })
    }

    fn tree_node(&mut self, ui: &mut egui::Ui, n: &fm_engine::tree::TreeNode) {
        let s = self.model.shown_all(n.targets());
        let fixed = n.targets().iter().all(|t| self.model.is_fixed(t));
        let c = if fixed {
            color(s).gamma_multiply(0.65)
        } else {
            color(s)
        };
        let label = RichText::new(format!("{} {}", mark(s), n.label)).color(c);
        let on = self.is_on(&n.path);
        if n.children.is_empty() {
            let resp = ui.selectable_label(on, label);
            self.tree_click(ui, &resp, &n.path);
            return;
        }
        let id = ui.make_persistent_id(&n.path);
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
            .show_header(ui, |ui| {
                let resp = ui.selectable_label(on, label);
                self.tree_click(ui, &resp, &n.path);
                let look = self.group_menu(&resp, &n.path);
                self.look(look);
            })
            .body(|ui| {
                for c in &n.children {
                    self.tree_node(ui, c);
                }
            });
    }

    fn tree_click(&mut self, ui: &egui::Ui, resp: &egui::Response, name: &str) {
        if resp.clicked() {
            if adding(ui) {
                self.add(name);
            } else {
                self.select(name);
            }
        }
    }

    /// 一覧から選ぶ。見る範囲の外のものなら、範囲を絞るのをやめて、図でも見えるようにする。
    fn select(&mut self, name: &str) {
        self.picked.clear();
        self.selected = Some(name.to_string());
        self.reveal = true;
        if !self.folds.shows(name) {
            self.look(Some(Look::At(None)));
        }
    }

    /// グループの右クリックのメニュー。
    fn group_menu(&self, resp: &egui::Response, name: &str) -> Option<Look> {
        let mut out = None;
        resp.context_menu(|ui| {
            if ui.button("Show only this group").clicked() {
                out = Some(Look::At(Some(name.to_string())));
                ui.close();
            }
            let open = self.folds.is_open(&self.model.infos, name);
            if ui.button(if open { "Fold" } else { "Unfold" }).clicked() {
                out = Some(Look::Toggle(name.to_string()));
                ui.close();
            }
        });
        out
    }

    fn look(&mut self, look: Option<Look>) {
        match look {
            Some(Look::Toggle(g)) => {
                self.keep_at = self
                    .box_rect(&g)
                    .map(|r| (g.clone(), fold_button(r).center()));
                self.folds.toggle(&self.model.infos, &g);
            }
            Some(Look::At(g)) => {
                self.folds.look_at(g);
                self.fit = true;
            }
            None => {}
        }
    }

    /// 図の中の、箱か枠の場所。
    fn box_rect(&self, name: &str) -> Option<Rect> {
        let l = &self.view.layout;
        let group = l.groups.iter().find(|g| g.name == name).map(group_rect);
        group.or_else(|| l.nodes.get(name).map(node_rect))
    }

    /// 図の上の 1 行: 見ている範囲と、拡大縮小・開け閉め。
    fn view_bar(&mut self, ui: &mut egui::Ui) {
        let mut look = None;
        ui.horizontal(|ui| {
            let trail = self.folds.trail();
            if trail.is_empty() {
                ui.label("All");
            } else {
                if ui.button("All").on_hover_text("Esc").clicked() {
                    look = Some(Look::At(None));
                }
                for (k, g) in trail.iter().enumerate() {
                    ui.label("›");
                    let label = g.rsplit('.').next().unwrap_or(g);
                    if k + 1 == trail.len() {
                        ui.label(RichText::new(label).strong());
                        ui.weak("(only this group is shown)");
                    } else if ui.button(label).clicked() {
                        look = Some(Look::At(Some(g.clone())));
                    }
                }
            }
            if self.tab != Tab::Graph {
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Fit").on_hover_text("0").clicked() {
                    self.fit = true;
                }
                if ui.button(" + ").on_hover_text("+, or the wheel").clicked() {
                    self.zoom(1.25);
                }
                if ui.button(" − ").on_hover_text("-, or the wheel").clicked() {
                    self.zoom(0.8);
                }
                if view::has_groups(&self.model.infos) {
                    ui.separator();
                    for (label, open) in [("Unfold all", true), ("Fold all", false)] {
                        if ui.button(label).clicked() {
                            self.folds.set_all(&self.model.infos, open);
                            self.fit = true;
                        }
                    }
                }
            });
        });
        if self.folds.focus.is_some() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            look = Some(Look::At(None));
        }
        self.look(look);
    }

    /// 今見えている所の中央を中心に拡大する。
    fn zoom(&mut self, by: f32) {
        let r = self.scene_rect;
        self.scene_rect = Rect::from_center_size(r.center(), r.size() / by);
    }

    fn graph(&mut self, ui: &mut egui::Ui) {
        if self.model.infos.is_empty() {
            ui.label("No graph yet. Run `fm build`.");
            return;
        }
        self.view_bar(ui);
        ui.input(|i| {
            use egui::Key;
            if i.modifiers.command {
                return;
            }
            if i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals) {
                self.zoom(1.25);
            } else if i.key_pressed(Key::Minus) {
                self.zoom(0.8);
            } else if i.key_pressed(Key::Num0) {
                self.fit = true;
            }
        });
        let key = (self.model.generation, self.folds.clone());
        if self.view_of.as_ref() != Some(&key) {
            let jobs = self.view.nodes.iter().map(|n| n.jobs.len()).sum::<usize>();
            self.view = self.folds.view(&self.model.infos);
            // ジョブの数が変わったら、合わせ直す(開け閉めでは、見ている所を動かさない)。
            let now = self.view.nodes.iter().map(|n| n.jobs.len()).sum::<usize>();
            self.fit |= now != jobs;
            self.view_of = Some(key);
            if let Some((name, before)) = self.keep_at.take()
                && let Some(after) = self.box_rect(&name)
            {
                self.scene_rect = self
                    .scene_rect
                    .translate(fold_button(after).center() - before);
                // 開いて画面からはみ出したら、全部見える所まで動かす。
                self.scene_rect = bring_into(self.scene_rect, after);
            }
        }
        let view = self.view.clone();
        let layout = &view.layout;
        let edges = &view.edges;
        let rects: HashMap<&str, Rect> = layout
            .nodes
            .iter()
            .map(|(n, p)| (n.as_str(), node_rect(p)))
            .collect();
        if std::mem::take(&mut self.fit) {
            // 全体が見えるように表示範囲を合わせる。小さい図は、見やすい大きさで止める。
            let bbox = rects
                .values()
                .copied()
                .chain(layout.groups.iter().map(group_rect))
                .fold(Rect::NOTHING, |a, r| a.union(r))
                .expand(40.0);
            let least = ui.available_size() / 1.3;
            self.scene_rect = Rect::from_center_size(bbox.center(), bbox.size().max(least));
        }
        let selected = self.selected.clone();
        // 畳んだ箱は、中のジョブを選んだときも光らせる。
        let folded = |n: &str| view.nodes.iter().any(|x| x.name == n && x.folded);
        let lit: std::collections::HashSet<&str> = view
            .nodes
            .iter()
            .map(|n| n.name.as_str())
            .filter(|n| {
                if self.picked.is_empty() {
                    let on = |s: &str| within(n, s) || (within(s, n) && folded(n));
                    return selected.as_deref().is_some_and(on);
                }
                match self.pick_of(n) {
                    Pick::All => true,
                    Pick::Some => folded(n),
                    Pick::None => false,
                }
            })
            .collect();
        let is_selected = |n: &str| lit.contains(n);
        if std::mem::take(&mut self.reveal) {
            let target = rects
                .iter()
                .filter(|(n, _)| is_selected(n))
                .fold(Rect::NOTHING, |a, (_, r)| a.union(*r));
            if target.is_positive() {
                self.scene_rect = bring_into(self.scene_rect, target.expand(20.0));
            }
        }
        // 線の出入り口を、相手の高さの順に少しずつずらす(同じ点に集まると見分けられないため)。
        let y = |n: &str| rects.get(n).map_or(0.0, |r| r.top());
        let mut ports: HashMap<(usize, bool), f32> = HashMap::new();
        for incoming in [true, false] {
            let mut by_node: HashMap<&str, Vec<(f32, usize)>> = HashMap::new();
            for (k, (a, b)) in edges.iter().enumerate() {
                let (me, other) = if incoming { (b, a) } else { (a, b) };
                by_node.entry(me).or_default().push((y(other), k));
            }
            for mut v in by_node.into_values() {
                v.sort_by(|a, b| a.0.total_cmp(&b.0));
                for (i, (_, k)) in v.iter().enumerate() {
                    ports.insert((*k, incoming), port(i, v.len()));
                }
            }
        }
        let mut clicked = None;
        let mut look = None;
        // ホイールで、カーソルの位置を中心に拡大縮小する。移動はドラッグ。
        let scene = egui::Scene::new().zoom_range(ZOOM).scroll_zooms(true);
        let mut scene_rect = self.scene_rect;
        scene.show(ui, &mut scene_rect, |ui| {
            let painter = ui.painter().clone();
            // 状態の色と紛れないよう、選んだものは白で示す。
            let picked = Stroke::new(3.0, Color32::WHITE);
            for g in &layout.groups {
                let r = group_rect(g);
                let on = self.is_on(&g.name);
                painter.rect(
                    r,
                    CornerRadius::same(6),
                    Color32::from_white_alpha(if on { 14 } else { 5 }),
                    if on {
                        picked
                    } else {
                        Stroke::new(1.0, Color32::from_gray(75))
                    },
                    StrokeKind::Inside,
                );
                let head = Rect::from_min_size(r.min, Vec2::new(r.width(), ROW_GAP / 2.0));
                painter.text(
                    head.left_center() + Vec2::new(10.0, 1.0),
                    Align2::LEFT_CENTER,
                    g.name.rsplit('.').next().unwrap_or(&g.name),
                    FontId::proportional(12.0),
                    Color32::from_gray(if on { 255 } else { 165 }),
                );
                let id = ui.scope_id().with(("group", &g.name));
                let resp = ui.interact(head, id, Sense::click());
                if resp.clicked() {
                    clicked = Some(g.name.clone());
                }
                look = self.group_menu(&resp, &g.name).or(look.take());
                let r = fold_button(r);
                let n = g.name.as_str();
                if glyph_button(ui, r, ("fold", n), Glyph::Minus, "fold into one box") {
                    look = Some(Look::Toggle(g.name.clone()));
                }
                let r = r.translate(Vec2::new(-22.0, 0.0));
                if glyph_button(ui, r, ("focus", n), Glyph::Focus, "show only this group") {
                    look = Some(Look::At(Some(g.name.clone())));
                }
            }
            let running: std::collections::HashSet<&str> = view
                .nodes
                .iter()
                .filter(|n| {
                    let on = |j: &String| self.model.status_of(j) == JobStatus::Running;
                    n.jobs.iter().any(on)
                })
                .map(|n| n.name.as_str())
                .collect();
            // 選んだものにつながる線を最後に(上に)描く。
            let mut order: Vec<(bool, usize)> = edges
                .iter()
                .enumerate()
                .map(|(k, (a, b))| (is_selected(a) || is_selected(b), k))
                .collect();
            order.sort_unstable();
            for (lit, k) in order {
                let (a, b) = &edges[k];
                let (Some(ra), Some(rb)) = (rects.get(a.as_str()), rects.get(b.as_str())) else {
                    continue;
                };
                let at =
                    |incoming| Vec2::new(0.0, ports.get(&(k, incoming)).copied().unwrap_or(0.0));
                let p0 = ra.right_center() + at(false);
                let p3 = rb.left_center() + at(true);
                let dx = (p3.x - p0.x).abs().max(40.0) * 0.5;
                let stroke = if running.contains(b.as_str()) {
                    Stroke::new(2.0, color(JobStatus::Running))
                } else if lit {
                    Stroke::new(2.2, Color32::from_gray(230))
                } else if selected.is_some() {
                    Stroke::new(1.0, Color32::from_gray(70))
                } else {
                    Stroke::new(1.2, Color32::from_gray(120))
                };
                painter.add(CubicBezierShape::from_points_stroke(
                    [p0, p0 + Vec2::new(dx, 0.0), p3 - Vec2::new(dx, 0.0), p3],
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                ));
            }
            for n in &view.nodes {
                let Some(r) = rects.get(n.name.as_str()) else {
                    continue;
                };
                let resp = self.node(ui, n, *r, is_selected(&n.name));
                if resp.clicked() {
                    clicked = Some(n.name.clone());
                }
                if n.folded {
                    look = self.group_menu(&resp, &n.name).or(look.take());
                    let r = fold_button(*r);
                    let name = n.name.as_str();
                    if glyph_button(ui, r, ("fold", name), Glyph::Plus, "unfold") {
                        look = Some(Look::Toggle(n.name.clone()));
                    }
                    let r = r.translate(Vec2::new(-22.0, 0.0));
                    if glyph_button(ui, r, ("focus", name), Glyph::Focus, "show only this group") {
                        look = Some(Look::At(Some(n.name.clone())));
                    }
                }
            }
        });
        self.scene_rect = scene_rect;
        self.look(look);
        if let Some(name) = clicked.take_if(|_| adding(ui)) {
            self.add(&name);
        }
        // もう一度クリックしたら、選ぶのをやめる。
        if clicked.is_some() {
            self.picked.clear();
            self.selected = clicked.filter(|c| selected.as_ref() != Some(c));
        }
    }

    /// 箱を 1 つ描く。畳んだグループは、重ねた紙のように見せて、ジョブの数を添える。
    fn node(&self, ui: &egui::Ui, n: &Node, r: Rect, selected: bool) -> egui::Response {
        let painter = ui.painter();
        let s = self.model.shown_all(n.jobs.iter().map(String::as_str));
        // ブランチの範囲外で動かないものは、状態の色(済みなら緑)のまま網掛けにする。結果はあるが、
        // ここでは動かない、ということ。
        let fixed = n.jobs.iter().all(|j| self.model.is_fixed(j));
        let paper = |r: Rect| {
            painter.rect(
                r,
                CornerRadius::same(5),
                fill(s),
                Stroke::new(1.5, color(s)),
                StrokeKind::Inside,
            );
            if fixed {
                hatch(ui, r.shrink(1.5), color(s).gamma_multiply(0.45));
            }
        };
        if n.folded {
            paper(r.translate(Vec2::splat(5.0)));
        }
        paper(r);
        if selected {
            painter.rect_stroke(
                r.expand(2.0),
                CornerRadius::same(7),
                Stroke::new(3.0, Color32::WHITE),
                StrokeKind::Outside,
            );
        }
        let label = n.name.rsplit('.').next().unwrap_or(&n.name);
        let kind = if n.managed { "◆ " } else { "" };
        let mut text = format!("{kind}{} {label}", mark(s));
        let mut hint = format!("{}: {}", n.name, word(s));
        if n.folded {
            text.push_str(&format!("  ({})", n.jobs.len()));
            hint = format!("{}: {} jobs", n.name, n.jobs.len());
            for w in self.tally(&n.jobs) {
                hint.push_str(&format!("\n{w}"));
            }
        }
        if fixed {
            text.push_str("  · fixed");
            hint.push_str(&format!("\n{}", fm_engine::FIXED));
        }
        painter.with_clip_rect(r.intersect(ui.clip_rect())).text(
            r.center() - Vec2::new(if n.folded { 20.0 } else { 0.0 }, 0.0),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(13.0),
            Color32::WHITE,
        );
        ui.interact(r, ui.scope_id().with(&n.name), Sense::click())
            .on_hover_text(hint)
    }

    /// 状態ごとの数(`3 done` など)。
    fn tally(&self, jobs: &[String]) -> Vec<String> {
        let mut out: Vec<(&str, usize)> = Vec::new();
        for j in jobs {
            let w = word(self.model.shown(j));
            match out.iter_mut().find(|(x, _)| *x == w) {
                Some((_, k)) => *k += 1,
                None => out.push((w, 1)),
            }
        }
        out.iter().map(|(w, k)| format!("{k} {w}")).collect()
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        let mut spans = self.model.spans();
        if self.folds.focus.is_some() {
            self.view_bar(ui);
            spans.retain(|s| self.folds.shows(&s.0));
        }
        if spans.is_empty() {
            ui.label("No jobs have run yet.");
            return;
        }
        let t0 = spans.iter().map(|s| s.1).min().unwrap_or(0);
        let t1 = spans
            .iter()
            .map(|s| s.2)
            .max()
            .unwrap_or(t0 + 1)
            .max(t0 + 1);
        let span = (t1 - t0) as f32;
        egui::ScrollArea::both().show(ui, |ui| {
            let width = ui.available_width().max(400.0);
            let label_w = 200.0;
            let row_h = 20.0;
            let chart_h = 60.0;
            let height = chart_h + 24.0 + spans.len() as f32 * row_h + 10.0;
            let (resp, painter) = ui.allocate_painter(Vec2::new(width, height), Sense::hover());
            let origin = resp.rect.min;
            let x_of =
                |t: u64| origin.x + label_w + (t - t0) as f32 / span * (width - label_w - 10.0);

            // 同時実行数の推移(並列度が落ちている区間が分かる)。
            let mut events: Vec<(u64, i32)> = Vec::new();
            for (_, s, e) in &spans {
                events.push((*s, 1));
                events.push((*e, -1));
            }
            events.sort();
            let max_c = {
                let mut c = 0;
                let mut m = 1;
                for (_, d) in &events {
                    c += d;
                    m = m.max(c);
                }
                m
            };
            let mut c = 0;
            let mut last = (t0, 0);
            let base = origin.y + chart_h;
            for (t, d) in &events {
                let h = last.1 as f32 / max_c as f32 * (chart_h - 10.0);
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(x_of(last.0), base - h),
                        Pos2::new(x_of(*t).max(x_of(last.0) + 0.5), base),
                    ),
                    CornerRadius::ZERO,
                    color(JobStatus::Running).gamma_multiply(0.5),
                );
                c += d;
                last = (*t, c);
            }
            painter.text(
                origin + Vec2::new(4.0, 4.0),
                Align2::LEFT_TOP,
                format!("parallel jobs (max {max_c})"),
                FontId::proportional(11.0),
                Color32::from_gray(160),
            );
            // 時間の目盛り。
            let ticks = 8;
            for k in 0..=ticks {
                let t = t0 + (t1 - t0) * k / ticks;
                let x = x_of(t);
                painter.line_segment(
                    [Pos2::new(x, base), Pos2::new(x, origin.y + height)],
                    Stroke::new(0.5, Color32::from_gray(60)),
                );
                painter.text(
                    Pos2::new(x, base + 2.0),
                    Align2::CENTER_TOP,
                    duration(t - t0),
                    FontId::proportional(10.0),
                    Color32::from_gray(150),
                );
            }
            let top = base + 20.0;
            for (k, (name, s, e)) in spans.iter().enumerate() {
                let y = top + k as f32 * row_h;
                let st = self.model.status_of(name);
                painter.text(
                    Pos2::new(origin.x + 4.0, y + row_h / 2.0),
                    Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(12.0),
                    Color32::from_gray(210),
                );
                let bar = Rect::from_min_max(
                    Pos2::new(x_of(*s), y + 3.0),
                    Pos2::new(x_of(*e).max(x_of(*s) + 2.0), y + row_h - 3.0),
                );
                painter.rect_filled(bar, CornerRadius::same(3), color(st));
                let r = ui.interact(bar, ui.scope_id().with(("bar", name)), Sense::click());
                if self.is_on(name) {
                    let line = Stroke::new(2.0, Color32::WHITE);
                    painter.rect_stroke(bar, CornerRadius::same(3), line, StrokeKind::Outside);
                }
                if r.clicked() {
                    if adding(ui) {
                        self.add(name);
                    } else {
                        self.picked.clear();
                        self.selected = Some(name.clone());
                    }
                }
                r.on_hover_text(format!("{name}: {}", duration(e - s)));
            }
        });
    }

    fn details(&mut self, ui: &mut egui::Ui) {
        let Some(name) = self.selected.clone() else {
            ui.label(RichText::new("Select a target to see its details and log.").weak());
            for (level, text) in self.model.messages.iter().rev().take(5) {
                let c = if level == "error" {
                    color(JobStatus::Failed)
                } else {
                    color(JobStatus::Skipped)
                };
                ui.label(RichText::new(text).color(c));
            }
            return;
        };
        if let Some(jobs) = self.model.group_jobs(&name) {
            self.group_details(ui, &name, &jobs);
            return;
        }
        let s = self.model.shown(&name);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&name).strong());
            ui.label(RichText::new(format!("{} {}", mark(s), word(s))).color(color(s)));
            if let (Some(a), Some(b)) =
                (self.model.start_ms.get(&name), self.model.end_ms.get(&name))
            {
                ui.label(duration(b.saturating_sub(*a)));
            }
            let changed = self
                .model
                .changed
                .get(&name)
                .filter(|_| s == Shown::Changed);
            if let Some(r) = changed.or_else(|| self.model.reasons.get(&name)) {
                ui.label(RichText::new(r).weak());
            }
        });
        if let Some(info) = self.model.infos.iter().find(|i| i.name == name)
            && !info.deps.is_empty()
        {
            ui.label(RichText::new(format!("depends on: {}", info.deps.join(", "))).weak());
        }
        ui.separator();
        let lines = self.model.log_of(&name);
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for l in lines {
                    ui.label(RichText::new(l).monospace());
                }
            });
    }

    /// グループには自分の出力がないので、そのことと、中のジョブを出す。
    fn group_details(&mut self, ui: &mut egui::Ui, name: &str, jobs: &[String]) {
        ui.label(RichText::new(name).strong());
        ui.label(format!(
            "{name} is a group of {} job(s), not a job, so it has no output of its own.",
            jobs.len()
        ));
        ui.label(RichText::new("Each job in it has its own; click one to see it:").weak());
        let area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        area.show(ui, |ui| {
            for j in jobs {
                let s = self.model.shown(j);
                let text = RichText::new(format!("{} {j}  ({})", mark(s), word(s)));
                if ui.selectable_label(false, text.color(color(s))).clicked() {
                    self.select(j);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 窓を開かずに画面を動かす。`events` を 1 コマずつ渡し、最後の出力(窓への依頼)を返す。
    fn drive(
        ctx: &egui::Context,
        app: &mut GuiApp,
        events: &[Vec<egui::Event>],
    ) -> Vec<egui::ViewportCommand> {
        let mut out = Vec::new();
        for (k, e) in events.iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 820.0))),
                time: Some(app.frames as f64 + k as f64 * 0.05),
                events: e.clone(),
                ..Default::default()
            };
            let full = ctx.run_ui(input, |ui| app.draw(ui));
            for v in full.viewport_output.values() {
                out.extend(v.commands.clone());
            }
            full.drop_without_applying_deltas();
        }
        app.frames += events.len();
        out
    }

    fn click(at: Pos2) -> Vec<Vec<egui::Event>> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![
            vec![egui::Event::PointerMoved(at)],
            vec![],
            vec![button(true)],
            vec![button(false)],
            vec![],
        ]
    }

    /// 箱のボタンが、画面のどこにあるか。
    fn on_screen(ctx: &egui::Context, key: (&str, &str)) -> Pos2 {
        ctx.data(|d| d.get_temp::<Pos2>(egui::Id::unique(key)))
            .unwrap_or_else(|| panic!("{key:?} is not drawn"))
    }

    fn app_with(infos: Vec<fm_engine::TargetInfo>) -> (tempfile::TempDir, egui::Context, GuiApp) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Flowfile"), "").unwrap();
        let ws = fm_engine::Workspace::find(dir.path(), None).unwrap();
        let ctx = egui::Context::default();
        let mut app = GuiApp::new(&ctx, ws, false, None);
        app.model.tree = tree::build(&tree::display_order(&infos));
        app.model.infos = infos;
        app.model.generation += 1;
        drive(&ctx, &mut app, &[vec![], vec![], vec![]]);
        (dir, ctx, app)
    }

    #[test]
    fn the_buttons_on_a_group_fold_unfold_and_focus_it() {
        let (_dir, ctx, mut app) = app_with(crate::view::tests::sample());
        assert_eq!(app.view.nodes.len(), 6);
        let at = on_screen(&ctx, ("fold", "stats"));
        drive(&ctx, &mut app, &click(at));
        assert_eq!(app.view.nodes.len(), 4);
        // ボタンを押しただけで、選んだことにはしない。
        assert_eq!(app.selected, None);
        // 畳んだ箱からも、中だけを見られる。
        let at = on_screen(&ctx, ("focus", "stats"));
        drive(&ctx, &mut app, &click(at));
        assert_eq!(app.view.nodes.len(), 3);
        app.look(Some(Look::At(None)));
        drive(&ctx, &mut app, &[vec![], vec![]]);
        assert_eq!(app.view.nodes.len(), 4);
        let at = on_screen(&ctx, ("fold", "stats"));
        drive(&ctx, &mut app, &click(at));
        assert_eq!(app.view.nodes.len(), 6);
        let at = on_screen(&ctx, ("focus", "stats"));
        drive(&ctx, &mut app, &click(at));
        assert_eq!(app.folds.focus.as_deref(), Some("stats"));
        assert_eq!(app.view.nodes.len(), 3);
        // 範囲の外のものを一覧から選んだら、全体に戻る。
        app.select("report");
        drive(&ctx, &mut app, &[vec![], vec![]]);
        assert_eq!(app.view.nodes.len(), 6);
    }

    #[test]
    fn folding_keeps_the_button_under_the_pointer() {
        let (_dir, ctx, mut app) = app_with(crate::view::tests::sample());
        for g in ["common", "stats"] {
            let before = app.scene_rect;
            let at = on_screen(&ctx, ("fold", g));
            drive(&ctx, &mut app, &click(at));
            assert!(app.view.nodes.iter().any(|n| n.folded));
            let folded = on_screen(&ctx, ("fold", g));
            assert!(folded.distance(at) < 0.5, "{g}: {at} -> {folded}");
            // 同じ所をもう一度押せば、見え方も元のまま。
            drive(&ctx, &mut app, &click(at));
            assert!(!app.view.nodes.iter().any(|n| n.folded));
            let moved = (app.scene_rect.min - before.min).length();
            assert!(moved < 0.5, "{g}: {before} -> {}", app.scene_rect);
        }
    }

    #[test]
    fn bringing_something_into_view_moves_as_little_as_needed() {
        let r = |x0, y0, x1, y1| Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
        let view = r(0.0, 0.0, 100.0, 100.0);
        assert_eq!(bring_into(view, r(10.0, 10.0, 50.0, 50.0)), view);
        let moved = bring_into(view, r(90.0, 10.0, 130.0, 50.0));
        assert_eq!(moved, r(30.0, 0.0, 130.0, 100.0));
        let wide = bring_into(view, r(0.0, 0.0, 300.0, 50.0));
        assert!(wide.contains_rect(r(0.0, 0.0, 300.0, 50.0)));
    }

    #[test]
    fn the_wheel_zooms_around_the_pointer() {
        let (_dir, ctx, mut app) = app_with(crate::view::tests::sample());
        let at = on_screen(&ctx, ("fold", "common"));
        let before = app.scene_rect;
        let wheel = |y: f32| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Wheel,
            delta: Vec2::new(0.0, y),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        let mut frames = vec![
            vec![egui::Event::PointerMoved(at)],
            vec![],
            vec![wheel(60.0)],
        ];
        frames.extend(vec![vec![]; 20]);
        drive(&ctx, &mut app, &frames);
        assert!(
            app.scene_rect.width() < before.width() * 0.95,
            "{before} {}",
            app.scene_rect
        );
        let moved = on_screen(&ctx, ("fold", "common")).distance(at);
        assert!(moved < 3.0, "the point under the pointer moved by {moved}");
    }

    #[test]
    fn what_is_picked_here_and_in_the_tui_is_the_same() {
        use std::sync::mpsc::channel;
        let (_dir, ctx, mut app) = app_with(crate::view::tests::sample());
        let (to, sent) = channel();
        let (tui, from) = channel();
        app.link = Some(Link::new(to, from));
        let select = |current: Option<&str>, picked: &[&str]| {
            Message::Select(Selection {
                current: current.map(Into::into),
                picked: picked.iter().map(ToString::to_string).collect(),
            })
        };
        let sent = || sent.try_iter().collect::<Vec<_>>();
        // 枠の見出しをクリックする(右上のボタンより左)。
        let head = |ctx: &egui::Context, g| on_screen(ctx, ("fold", g)) - Vec2::new(70.0, 0.0);
        let at = head(&ctx, "common");
        drive(&ctx, &mut app, &click(at));
        assert_eq!(sent(), [select(Some("common"), &[])]);
        // Ctrl+クリックは、今選んでいるものに足す。
        let ctrl_click = |at| {
            let hold = |m| vec![egui::Event::ModifiersChanged(m)];
            let mut frames = click(at);
            frames.insert(0, hold(egui::Modifiers::COMMAND));
            frames.push(hold(egui::Modifiers::NONE));
            frames
        };
        let stats = head(&ctx, "stats");
        drive(&ctx, &mut app, &ctrl_click(stats));
        let all = [
            "common.lib",
            "common.text",
            "stats.bin",
            "stats.deep.x",
            "stats.main",
        ];
        assert_eq!(sent(), [select(Some("stats.deep.x"), &all)]);
        assert!(app.is_on("common") && app.is_on("stats.main") && !app.is_on("report"));
        // もう一度なら外れ、残ったものを選んだままにする。
        drive(&ctx, &mut app, &ctrl_click(stats));
        assert_eq!(
            sent(),
            [select(Some("common.lib"), &["common.lib", "common.text"])]
        );
        assert!(app.is_on("common") && !app.is_on("stats"));
        // ただのクリックは、それだけを選び直す。
        let at = head(&ctx, "stats");
        drive(&ctx, &mut app, &click(at));
        assert_eq!(sent(), [select(Some("stats"), &[])]);
        // TUI で選ばれたものを映し、送り返さない。
        tui.send(select(Some("report"), &["stats.main"])).unwrap();
        drive(&ctx, &mut app, &[vec![], vec![]]);
        assert_eq!(app.selected.as_deref(), Some("report"));
        assert!(app.is_on("stats.main") && !app.is_on("stats") && !app.is_on("report"));
        assert_eq!(sent(), []);
        // 絞って見ている範囲は、TUI のカーソルが外へ出ても変えない。
        app.look(Some(Look::At(Some("stats".into()))));
        tui.send(select(Some("common.lib"), &["stats.main"]))
            .unwrap();
        drive(&ctx, &mut app, &[vec![], vec![]]);
        assert_eq!(app.folds.focus.as_deref(), Some("stats"));
        // Esc は、先に複数選択を外す。
        let esc = || egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        drive(&ctx, &mut app, &[vec![esc()], vec![]]);
        assert_eq!(sent(), [select(Some("common.lib"), &[])]);
        assert!(app.folds.focus.is_some());
        drive(&ctx, &mut app, &[vec![esc()], vec![]]);
        assert!(app.folds.focus.is_none());
        // TUI が閉じても、GUI は見るだけの画面として残る。
        drop(tui);
        drive(&ctx, &mut app, &[vec![], vec![]]);
        assert!(app.link.is_none());
    }

    #[test]
    fn showing_a_branch_changes_the_graph_and_tells_what_is_fixed() {
        use fm_engine::{StateDb, branch};
        let dir = tempfile::tempdir().unwrap();
        let flow = "Target up\n    Output\n        o = up.txt\n    Run\n        echo hi > ${o}\nTarget mine\n    Input\n        u = ${up.o}\n    Run\n        cat ${u}\nTarget other\n    Run\n        true\n";
        std::fs::write(dir.path().join("Flowfile"), flow).unwrap();
        std::fs::write(dir.path().join("up.txt"), "hi\n").unwrap();
        let ws = fm_engine::Workspace::find(dir.path(), None).unwrap();
        let graph = fm_engine::compile(&ws)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .graph;
        fm_engine::accept(&ws, &graph, &["up".into()]).unwrap();
        let state = StateDb::open(&ws.state_dir()).unwrap();
        branch::create(&ws, &graph, &state, "dev", &["mine".into()]).unwrap();
        drop(state);
        let ctx = egui::Context::default();
        let mut app = GuiApp::new(&ctx, ws, false, None);
        let names = |a: &GuiApp| {
            let mut n: Vec<_> = a.model.infos.iter().map(|i| i.name.clone()).collect();
            n.sort();
            n
        };
        assert_eq!(names(&app), ["mine", "other", "up"]);
        assert!(!app.model.is_fixed("up"));
        app.selected = Some("other".into());
        // ブランチの図には、範囲とそれが使うものだけが出る。使うだけのものは固定。
        app.show("dev");
        drive(&ctx, &mut app, &[vec![], vec![], vec![]]);
        assert_eq!(names(&app), ["mine", "up"]);
        assert!(app.model.is_fixed("up") && !app.model.is_fixed("mine"));
        assert_eq!(
            (app.branches.here.as_str(), app.selected.clone()),
            ("dev", None)
        );
        app.show("main");
        assert_eq!(names(&app).len(), 3);
    }

    #[test]
    fn the_red_button_closes_the_window() {
        let (_dir, ctx, mut app) = app_with(Vec::new());
        let at = Pos2::new(1280.0 - 28.0, 16.0);
        let out = drive(&ctx, &mut app, &click(at));
        assert!(out.contains(&egui::ViewportCommand::Close), "{out:?}");
    }

    #[test]
    fn the_edges_can_be_grabbed_to_resize() {
        let r = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let dir = |x, y| resize_zone(r, Pos2::new(x, y)).map(|(d, _)| d);
        assert_eq!(dir(785.0, 585.0), Some(egui::ResizeDirection::SouthEast));
        assert_eq!(dir(10.0, 590.0), Some(egui::ResizeDirection::SouthWest));
        assert_eq!(dir(797.0, 300.0), Some(egui::ResizeDirection::East));
        assert_eq!(dir(400.0, 596.0), Some(egui::ResizeDirection::South));
        assert_eq!(dir(400.0, 2.0), Some(egui::ResizeDirection::North));
        // 中身と、右上の × はそのまま。
        assert_eq!(dir(400.0, 300.0), None);
        assert_eq!(dir(785.0, 15.0), None);
    }
}
