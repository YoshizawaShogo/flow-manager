//! 画面: 左に階層、中央に依存グラフ/タイムライン、下に選んだジョブの詳細とログ。

use std::collections::HashMap;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Vec2, epaint::CubicBezierShape,
};
use fm_engine::JobStatus;

use crate::branches::Branches;
use crate::model::Model;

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
    note: Option<String>,
    /// 動作確認用: `FM_GUI_SCREENSHOT=path.ppm` なら数フレーム描いてから画面を保存して終了する。
    screenshot: Option<String>,
    frames: usize,
    /// 表示範囲をグラフに合わせたときのノード数(変わったら合わせ直す)。
    fitted_for: usize,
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
            note: None,
            screenshot: std::env::var("FM_GUI_SCREENSHOT").ok(),
            selected: std::env::var("FM_GUI_SELECT").ok(),
            frames: 0,
            fitted_for: usize::MAX,
        }
    }
}

/// 窓の内側の端をつかんでも、大きさを変えられるようにする。
///
/// 枠を環境の側が細く描く場合(WSLg など)、枠だけではつかみにくいため。上の端は題の帯があるので除く。
fn resize_from_inside(ctx: &egui::Context) {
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

/// 端は 6、角は 18 ピクセルまでをつかめる範囲にする。
fn resize_zone(r: Rect, p: Pos2) -> Option<(egui::ResizeDirection, egui::CursorIcon)> {
    use egui::{CursorIcon as C, ResizeDirection as D};
    if !r.contains(p) {
        return None;
    }
    let (left, right, bottom) = (p.x - r.left(), r.right() - p.x, r.bottom() - p.y);
    let corner = |side: f32| side <= 18.0 && bottom <= 18.0;
    if corner(right) {
        Some((D::SouthEast, C::ResizeSouthEast))
    } else if corner(left) {
        Some((D::SouthWest, C::ResizeSouthWest))
    } else if right <= 6.0 {
        Some((D::East, C::ResizeEast))
    } else if left <= 6.0 {
        Some((D::West, C::ResizeWest))
    } else if bottom <= 6.0 {
        Some((D::South, C::ResizeSouth))
    } else {
        None
    }
}

/// 窓を最大化する。最大化していれば元に戻す。
fn toggle_maximized(ctx: &egui::Context) {
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
}

fn color(s: JobStatus) -> Color32 {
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
fn fill(s: JobStatus) -> Color32 {
    let c = color(s);
    let mix = |a: u8| (f32::from(a) * 0.3 + 32.0 * 0.7) as u8;
    Color32::from_rgb(mix(c.r()), mix(c.g()), mix(c.b()))
}

fn mark(s: JobStatus) -> &'static str {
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
        self.model.poll();
        if let Some(path) = self.screenshot.clone() {
            self.frames += 1;
            // 動作確認用: 最大化してから撮る。
            if self.frames == 5 && std::env::var_os("FM_GUI_MAXIMIZE").is_some() {
                toggle_maximized(ui.ctx());
            }
            if self.frames == 40 {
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

        resize_from_inside(ui.ctx());
        // 窓の枠からの最大化は、環境によって効かないことがあるので、自前でも用意する。
        if ui.input(|i| i.key_pressed(egui::Key::F11)) {
            toggle_maximized(ui.ctx());
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("fm");
                ui.separator();
                if ui.button("⟳ Reload").clicked() {
                    self.model.reload();
                    self.branches.reload();
                    self.fitted_for = usize::MAX;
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let max = ui.input(|i| i.viewport().maximized.unwrap_or(false));
                    let label = if max { "Restore" } else { "Maximize" };
                    if ui.button(label).on_hover_text("F11").clicked() {
                        toggle_maximized(ui.ctx());
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(self.model.ws.root.display().to_string())
                        .weak()
                        .small(),
                );
                if let Some(n) = &self.note {
                    ui.separator();
                    ui.label(RichText::new(n).weak().small());
                }
            });
        });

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
        let failed = targets.iter().any(|t| {
            matches!(
                self.model.status_of(t),
                JobStatus::Failed | JobStatus::Cancelled
            )
        });
        let running = targets
            .iter()
            .any(|t| self.model.status_of(t) == JobStatus::Running);
        let statuses: Vec<JobStatus> = targets.iter().map(|t| self.model.status_of(t)).collect();
        let all = |f: fn(JobStatus) -> bool| !statuses.is_empty() && statuses.iter().all(|s| f(*s));
        let s = if failed {
            JobStatus::Failed
        } else if running {
            JobStatus::Running
        } else if n.is_target && n.children.is_empty() {
            self.model.status_of(&n.path)
        } else if all(|s| s == JobStatus::UpToDate) {
            JobStatus::UpToDate
        } else if all(JobStatus::is_success) {
            JobStatus::Ok
        } else {
            JobStatus::Waiting
        };
        let label = RichText::new(format!("{} {}", mark(s), n.label)).color(color(s));
        if n.children.is_empty() {
            let selected = self.selected.as_deref() == Some(n.path.as_str());
            if ui.selectable_label(selected, label).clicked() {
                self.selected = Some(n.path.clone());
            }
        } else {
            let id = ui.make_persistent_id(&n.path);
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
                .show_header(ui, |ui| {
                    if ui
                        .selectable_label(self.selected.as_deref() == Some(n.path.as_str()), label)
                        .clicked()
                        && n.is_target
                    {
                        self.selected = Some(n.path.clone());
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
        let pos_of =
            |p: &crate::layout::Pos| Pos2::new(p.layer as f32 * LAYER_GAP, p.row * ROW_GAP);
        let rects: HashMap<String, Rect> = self
            .model
            .positions
            .iter()
            .map(|(n, p)| {
                (
                    n.clone(),
                    Rect::from_min_size(pos_of(p), Vec2::new(NODE_W, NODE_H)),
                )
            })
            .collect();
        let edges = crate::layout::edges(&self.model.infos);
        if self.fitted_for != rects.len() {
            // 全体が見えるように表示範囲を合わせる。
            let bbox = rects.values().fold(Rect::NOTHING, |a, r| a.union(*r));
            self.scene_rect = bbox.expand(40.0);
            self.fitted_for = rects.len();
        }
        let mut clicked = None;
        let scene = egui::Scene::new().zoom_range(0.1..=2.0);
        scene.show(ui, &mut self.scene_rect, |ui| {
            let painter = ui.painter().clone();
            // namespace ごとの枠(同じ親を持つターゲットを囲む)。
            let mut groups: HashMap<String, Rect> = HashMap::new();
            for (n, r) in &rects {
                if let Some((ns, _)) = n.rsplit_once('.') {
                    groups
                        .entry(ns.to_string())
                        .and_modify(|g| *g = g.union(*r))
                        .or_insert(*r);
                }
            }
            for (ns, r) in &groups {
                let r = r.expand(10.0);
                painter.rect_stroke(
                    r,
                    CornerRadius::same(6),
                    Stroke::new(1.0, Color32::from_gray(70)),
                    StrokeKind::Outside,
                );
                painter.text(
                    r.left_top() + Vec2::new(4.0, -2.0),
                    Align2::LEFT_BOTTOM,
                    ns,
                    FontId::proportional(11.0),
                    Color32::from_gray(140),
                );
            }
            for (a, b) in &edges {
                let (Some(ra), Some(rb)) = (rects.get(a), rects.get(b)) else {
                    continue;
                };
                let p0 = ra.right_center();
                let p3 = rb.left_center();
                let dx = (p3.x - p0.x).abs().max(40.0) * 0.5;
                let active = self.model.status_of(b) == JobStatus::Running;
                let stroke = Stroke::new(
                    if active { 2.0 } else { 1.2 },
                    if active {
                        color(JobStatus::Running)
                    } else {
                        Color32::from_gray(110)
                    },
                );
                painter.add(CubicBezierShape::from_points_stroke(
                    [p0, p0 + Vec2::new(dx, 0.0), p3 - Vec2::new(dx, 0.0), p3],
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                ));
            }
            for info in &self.model.infos {
                let Some(r) = rects.get(&info.name) else {
                    continue;
                };
                let s = self.model.status_of(&info.name);
                let selected = self.selected.as_deref() == Some(info.name.as_str());
                painter.rect_filled(*r, CornerRadius::same(5), fill(s));
                painter.rect_stroke(
                    *r,
                    CornerRadius::same(5),
                    Stroke::new(if selected { 3.0 } else { 1.5 }, color(s)),
                    StrokeKind::Inside,
                );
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
                resp.on_hover_text(&info.name);
            }
        });
        if clicked.is_some() {
            self.selected = clicked;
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
        let s = self.model.status_of(&name);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&name).strong());
            ui.label(RichText::new(format!("{} {s:?}", mark(s))).color(color(s)));
            if let (Some(a), Some(b)) =
                (self.model.start_ms.get(&name), self.model.end_ms.get(&name))
            {
                ui.label(duration(b.saturating_sub(*a)));
            }
            if let Some(r) = self.model.reasons.get(&name) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inner_edge_can_be_grabbed_to_resize() {
        let r = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let dir = |x, y| resize_zone(r, Pos2::new(x, y)).map(|(d, _)| d);
        assert_eq!(dir(785.0, 585.0), Some(egui::ResizeDirection::SouthEast));
        assert_eq!(dir(10.0, 590.0), Some(egui::ResizeDirection::SouthWest));
        assert_eq!(dir(797.0, 300.0), Some(egui::ResizeDirection::East));
        assert_eq!(dir(400.0, 596.0), Some(egui::ResizeDirection::South));
        // 中身と、題の帯に接する上の端はそのまま。
        assert_eq!(dir(400.0, 300.0), None);
        assert_eq!(dir(400.0, 2.0), None);
    }
}
