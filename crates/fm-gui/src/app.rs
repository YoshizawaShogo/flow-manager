//! 画面: 左に階層、中央に依存グラフ/タイムライン、下に選んだジョブの詳細とログ。

use std::collections::HashMap;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2, epaint::CubicBezierShape,
};
use fm_engine::JobStatus;

use crate::branches::Branches;
use crate::model::{Model, Shown};

const NODE_W: f32 = 170.0;
const NODE_H: f32 = 32.0;
const LAYER_GAP: f32 = 230.0;
const ROW_GAP: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Graph,
    Timeline,
    Branches,
}

pub struct GuiApp {
    model: Model,
    branches: Branches,
    tab: Tab,
    selected: Option<String>,
    scene_rect: Rect,
    /// 動作確認用: `FM_GUI_SCREENSHOT=path.ppm` なら数フレーム描いてから画面を保存して終了する。
    screenshot: Option<String>,
    frames: usize,
    /// 表示範囲をグラフに合わせたときのノード数(変わったら合わせ直す)。
    fitted_for: usize,
    /// 選んだものが見えていなければ、次に描くときに見える所まで動かす。
    reveal: bool,
}

impl GuiApp {
    pub fn new(cc: &eframe::CreationContext<'_>, ws: fm_engine::Workspace) -> Self {
        Self {
            branches: Branches::new(&ws),
            model: Model::new(ws, &cc.egui_ctx),
            tab: match std::env::var("FM_GUI_TAB").as_deref() {
                Ok("timeline") => Tab::Timeline,
                Ok("branches") => Tab::Branches,
                _ => Tab::Graph,
            },
            scene_rect: Rect::ZERO,
            screenshot: std::env::var("FM_GUI_SCREENSHOT").ok(),
            selected: std::env::var("FM_GUI_SELECT").ok(),
            frames: 0,
            fitted_for: usize::MAX,
            reveal: false,
        }
    }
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

/// ノードの塗り(状態の色を暗い背景に混ぜた不透明な色。辺が透けないように)。
fn fill(s: Shown) -> Color32 {
    let c = color(s);
    let mix = |a: u8| (f32::from(a) * 0.3 + 32.0 * 0.7) as u8;
    Color32::from_rgb(mix(c.r()), mix(c.g()), mix(c.b()))
}

fn mark(s: Shown) -> &'static str {
    let s = match s {
        Shown::Changed => return "⟳",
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
        Shown::Status(JobStatus::Ok | JobStatus::UpToDate) => "done",
        Shown::Status(JobStatus::Failed) => "failed",
        Shown::Status(JobStatus::Cancelled) => "stopped",
        Shown::Status(JobStatus::Skipped) => "skipped",
        Shown::Status(JobStatus::Running) => "running",
        Shown::Status(JobStatus::Waiting) => "not run yet",
        Shown::Status(JobStatus::Queued) => "queued",
    }
}

/// `name` が、選んでいるもの(ジョブか、グループとその中身)に当たるか。
fn within(name: &str, selected: &str) -> bool {
    name.strip_prefix(selected)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// 1 つの辺に寄せずに、`n` 本のうち `k` 本目が出入りする高さ(中央からのずれ)。
fn port(k: usize, n: usize) -> f32 {
    let step = (NODE_H * 0.6 / n as f32).min(7.0);
    (k as f32 - (n as f32 - 1.0) / 2.0) * step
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

        egui::Panel::top("toolbar").show(ui, |ui| {
            title_bar(ui, &format!("fm — {}", self.model.ws.root.display()));
            ui.horizontal(|ui| {
                let hint = "rebuild from the Flowfile and recheck every job";
                if ui.button("⟳ Reload").on_hover_text(hint).clicked() {
                    self.model.rebuild();
                }
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Graph, "Graph");
                ui.selectable_value(&mut self.tab, Tab::Timeline, "Timeline");
                ui.selectable_value(&mut self.tab, Tab::Branches, "Branches");
                if self.tab == Tab::Graph && ui.button("Fit").clicked() {
                    self.fitted_for = usize::MAX;
                }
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
            Tab::Branches => {
                if self.branches.show(ui) {
                    self.model.reload();
                }
            }
        });
    }
}

impl GuiApp {
    fn tree_node(&mut self, ui: &mut egui::Ui, n: &fm_engine::tree::TreeNode) {
        let targets = n.targets();
        let s = self.model.shown_all(targets);
        let label = RichText::new(format!("{} {}", mark(s), n.label)).color(color(s));
        if n.children.is_empty() {
            let selected = self.selected.as_deref() == Some(n.path.as_str());
            if ui.selectable_label(selected, label).clicked() {
                self.selected = Some(n.path.clone());
                self.reveal = true;
            }
        } else {
            let id = ui.make_persistent_id(&n.path);
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
                .show_header(ui, |ui| {
                    if ui
                        .selectable_label(self.selected.as_deref() == Some(n.path.as_str()), label)
                        .clicked()
                    {
                        self.selected = Some(n.path.clone());
                        self.reveal = true;
                    }
                })
                .body(|ui| {
                    for c in &n.children {
                        self.tree_node(ui, c);
                    }
                });
        }
    }

    fn graph(&mut self, ui: &mut egui::Ui) {
        if self.model.infos.is_empty() {
            ui.label("No graph yet. Press Build or run `fm build`.");
            return;
        }
        let layout = self.model.layout.clone();
        let rects: HashMap<&str, Rect> = layout
            .nodes
            .iter()
            .map(|(n, p)| {
                let at = Pos2::new(p.layer as f32 * LAYER_GAP, p.row * ROW_GAP);
                (
                    n.as_str(),
                    Rect::from_min_size(at, Vec2::new(NODE_W, NODE_H)),
                )
            })
            .collect();
        let group_rect = |g: &crate::layout::Group| {
            let pad = 8.0 + 6.0 * g.height.min(3) as f32;
            Rect::from_min_max(
                Pos2::new(g.layers.0 as f32 * LAYER_GAP - pad, g.top * ROW_GAP),
                Pos2::new(
                    g.layers.1 as f32 * LAYER_GAP + NODE_W + pad,
                    g.bottom * ROW_GAP - 8.0,
                ),
            )
        };
        let edges = crate::layout::edges(&self.model.infos);
        if self.fitted_for != rects.len() {
            // 全体が見えるように表示範囲を合わせる。
            let all = rects.values().copied();
            let bbox = all
                .chain(layout.groups.iter().map(group_rect))
                .fold(Rect::NOTHING, |a, r| a.union(r));
            self.scene_rect = bbox.expand(40.0);
            self.fitted_for = rects.len();
        }
        let selected = self.selected.clone();
        let is_selected = |n: &str| selected.as_deref().is_some_and(|s| within(n, s));
        if std::mem::take(&mut self.reveal) {
            let target = rects
                .iter()
                .filter(|(n, _)| is_selected(n))
                .fold(Rect::NOTHING, |a, (_, r)| a.union(*r));
            if target.is_positive() && !self.scene_rect.contains_rect(target) {
                let fits = target.width() <= self.scene_rect.width()
                    && target.height() <= self.scene_rect.height();
                self.scene_rect = if fits {
                    Rect::from_center_size(target.center(), self.scene_rect.size())
                } else {
                    target.expand(40.0)
                };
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
        let scene = egui::Scene::new().zoom_range(0.1..=2.0);
        scene.show(ui, &mut self.scene_rect, |ui| {
            let painter = ui.painter().clone();
            // 状態の色と紛れないよう、選んだものは白で示す。
            let picked = Stroke::new(3.0, Color32::WHITE);
            for g in &layout.groups {
                let r = group_rect(g);
                let on = selected.as_deref() == Some(g.name.as_str());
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
                if ui.interact(head, id, Sense::click()).clicked() {
                    clicked = Some(g.name.clone());
                }
            }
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
                let stroke = if self.model.status_of(b) == JobStatus::Running {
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
            for info in &self.model.infos {
                let Some(r) = rects.get(info.name.as_str()) else {
                    continue;
                };
                let s = self.model.shown(&info.name);
                painter.rect_filled(*r, CornerRadius::same(5), fill(s));
                painter.rect_stroke(
                    *r,
                    CornerRadius::same(5),
                    Stroke::new(1.5, color(s)),
                    StrokeKind::Inside,
                );
                if selected.as_deref() == Some(info.name.as_str()) {
                    painter.rect_stroke(
                        r.expand(2.0),
                        CornerRadius::same(7),
                        picked,
                        StrokeKind::Outside,
                    );
                }
                let label = info.name.rsplit('.').next().unwrap_or(&info.name);
                let kind = if info.managed { "◆ " } else { "" };
                painter.text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    format!("{kind}{} {label}", mark(s)),
                    FontId::proportional(13.0),
                    Color32::WHITE,
                );
                let resp = ui.interact(*r, ui.scope_id().with(&info.name), Sense::click());
                if resp.clicked() {
                    clicked = Some(info.name.clone());
                }
                resp.on_hover_text(format!("{}: {}", info.name, word(s)));
            }
        });
        // もう一度クリックしたら、選ぶのをやめる。
        if clicked.is_some() {
            self.selected = clicked.filter(|c| selected.as_ref() != Some(c));
        }
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        let spans = self.model.spans();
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
                if r.clicked() {
                    self.selected = Some(name.clone());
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
                    self.selected = Some(j.clone());
                    self.reveal = true;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
