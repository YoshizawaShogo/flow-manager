//! 実行中の TUI。
//!
//! ```text
//!  fm run 20261120-153012   [37/120]  02:14   ● 3 running  ✘ 1 failed
//! ─────────────────────────────────────────────────────────────────
//!  ▸ ✔ rtl            12/12
//!  ▾ ● cpu
//!      ✔ alu          0:08
//!      ● fpu          running 1:03
//!      ○ sta
//! ─ chip.cpu.fpu ── running ────────────────────────────────────────
//!  Optimizing netlist (pass 3/5)
//! ─────────────────────────────────────────────────────────────────
//!  ↑↓ move  ⏎ fold  f follow  s stop job  q stop all
//! ```
//!
//! ターゲットの階層をインデントしたツリーで表示し、配下が全部終わった階層は折りたたむ。
//! 並び順はトポロジカル順(同順位は記述順)。下半分には選んだ(または最後に始まった)
//! ジョブの出力を流す。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use fm_engine::events::{Event, JobStatus, TargetInfo};
use fm_engine::{RunHandle, Workspace, tree};
use ratatui::crossterm::event::{self, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};

/// ジョブごとに覚えておく出力の行数。
const KEEP_LINES: usize = 500;
const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];

#[derive(Default)]
struct App {
    run_id: String,
    started: Option<Instant>,
    infos: Vec<TargetInfo>,
    nodes: Vec<tree::TreeNode>,
    status: HashMap<String, JobStatus>,
    started_at: HashMap<String, Instant>,
    took: HashMap<String, u64>,
    reasons: HashMap<String, String>,
    waiting_input: HashSet<String>,
    output: HashMap<String, VecDeque<String>>,
    message: Option<(String, String)>,
    total: usize,
    done: usize,
    finished: Option<bool>,
    stop_requested: bool,
    quit: bool,
    /// 手で開閉したノード(true = 開く)。
    folds: HashMap<String, bool>,
    selected: usize,
    follow: bool,
    last_started: Option<String>,
    suspend: Option<bool>,
    tick: usize,
}

impl App {
    fn rebuild_tree(&mut self) {
        self.nodes = tree::build(&tree::display_order(&self.infos));
    }

    fn apply(&mut self, e: Event) {
        match e {
            Event::RunStarted {
                run_id, targets, ..
            } => {
                self.run_id = run_id;
                self.started = Some(Instant::now());
                self.infos = targets;
                self.rebuild_tree();
            }
            Event::TargetsAdded { targets, .. } => {
                self.total += targets.iter().filter(|t| t.has_run).count();
                self.infos.extend(targets);
                self.rebuild_tree();
            }
            Event::JobStarted { name, .. } => {
                self.status.insert(name.clone(), JobStatus::Running);
                self.started_at.insert(name.clone(), Instant::now());
                self.last_started = Some(name);
            }
            Event::JobOutput { name, line } => {
                let buf = self.output.entry(name).or_default();
                buf.push_back(line);
                if buf.len() > KEEP_LINES {
                    buf.pop_front();
                }
            }
            Event::JobFinished {
                name,
                status,
                duration_ms,
                reason,
                ..
            } => {
                if matches!(
                    status,
                    JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
                ) {
                    self.done += 1;
                }
                self.status.insert(name.clone(), status);
                self.took.insert(name.clone(), duration_ms);
                self.waiting_input.remove(&name);
                if let Some(r) = reason {
                    self.reasons.insert(name, r);
                }
            }
            Event::InputWait { name, waiting, .. } => {
                if waiting {
                    self.waiting_input.insert(name);
                } else {
                    self.waiting_input.remove(&name);
                }
            }
            Event::Message { level, text } => {
                if level != "debug" {
                    self.message = Some((level, text));
                }
            }
            Event::InteractiveStarted { .. } => self.suspend = Some(true),
            Event::InteractiveFinished { .. } => self.suspend = Some(false),
            Event::RunFinished { ok, .. } => self.finished = Some(ok),
        }
    }

    fn status_of(&self, name: &str) -> JobStatus {
        self.status.get(name).copied().unwrap_or(JobStatus::Waiting)
    }

    /// ノード配下のターゲットの状態をまとめる: (完了数, 総数, 代表の状態)。
    fn summary(&self, node: &tree::TreeNode) -> (usize, usize, JobStatus) {
        let targets = node.targets();
        let mut done = 0;
        let mut any_running = false;
        let mut any_failed = false;
        let mut any_skipped = false;
        let mut all_up_to_date = true;
        for t in &targets {
            let s = self.status_of(t);
            if s.is_done() {
                done += 1;
            }
            any_running |= s == JobStatus::Running;
            any_failed |= matches!(s, JobStatus::Failed | JobStatus::Cancelled);
            any_skipped |= s == JobStatus::Skipped;
            all_up_to_date &= s == JobStatus::UpToDate;
        }
        let rep = if any_failed {
            JobStatus::Failed
        } else if any_running {
            JobStatus::Running
        } else if done == targets.len() && all_up_to_date {
            JobStatus::UpToDate
        } else if done == targets.len() && any_skipped {
            JobStatus::Skipped
        } else if done == targets.len() {
            JobStatus::Ok
        } else {
            JobStatus::Waiting
        };
        (done, targets.len(), rep)
    }

    fn expanded(&self, node: &tree::TreeNode) -> bool {
        if let Some(open) = self.folds.get(&node.path) {
            return *open;
        }
        // 自動: 配下が全部成功して終わったら畳む。
        let (done, total, rep) = self.summary(node);
        !(done == total && matches!(rep, JobStatus::Ok | JobStatus::UpToDate))
    }

    fn rows(&self) -> Vec<(usize, &tree::TreeNode)> {
        tree::flatten(&self.nodes, &|n| self.expanded(n))
    }

    fn key(&mut self, code: KeyCode, mods: KeyModifiers, handle: &RunHandle) {
        let n = self.rows().len();
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => self.request_stop(handle),
            KeyCode::Char('q') | KeyCode::Esc => self.request_stop(handle),
            KeyCode::Up | KeyCode::Char('k') => {
                self.follow = false;
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.follow = false;
                self.selected = (self.selected + 1).min(n.saturating_sub(1));
            }
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(n.saturating_sub(1)),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = n.saturating_sub(1),
            KeyCode::Enter | KeyCode::Char(' ') => {
                let rows = self.rows();
                if let Some((_, node)) = rows.get(self.selected)
                    && !node.children.is_empty()
                {
                    let path = node.path.clone();
                    let open = self.expanded(node);
                    self.folds.insert(path, !open);
                }
            }
            KeyCode::Char('f') => self.follow = !self.follow,
            KeyCode::Char('s') => {
                if let Some(name) = self.selected_target()
                    && self.status_of(&name) == JobStatus::Running
                {
                    handle.stop_job(&name);
                    self.message = Some(("warning".into(), format!("stopping {name}")));
                }
            }
            _ => {}
        }
    }

    fn request_stop(&mut self, handle: &RunHandle) {
        if self.finished.is_some() || self.stop_requested {
            self.quit = true;
            return;
        }
        self.stop_requested = true;
        handle.stop();
        self.message = Some((
            "warning".into(),
            "stopping all jobs… (press q again to leave)".into(),
        ));
    }

    fn selected_target(&self) -> Option<String> {
        self.rows()
            .get(self.selected)
            .filter(|(_, n)| n.is_target)
            .map(|(_, n)| n.path.clone())
    }

    /// 出力を表示するジョブ: 追従中なら最後に始まった実行中のジョブ、そうでなければ選択中のもの。
    fn log_target(&self) -> Option<String> {
        if self.follow {
            let running: Vec<&String> = self
                .status
                .iter()
                .filter(|(_, s)| **s == JobStatus::Running)
                .map(|(n, _)| n)
                .collect();
            if let Some(last) = &self.last_started
                && running.contains(&last)
            {
                return Some(last.clone());
            }
            if let Some(r) = running.first() {
                return Some((*r).clone());
            }
            return self.last_started.clone();
        }
        self.selected_target()
    }

    fn render(&mut self, f: &mut Frame<'_>) {
        self.tick += 1;
        let area = f.area();
        let log_height = (area.height / 3).max(6);
        let [header, body, logs, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(log_height),
            Constraint::Length(1),
        ])
        .areas(area);

        let elapsed = self.started.map_or(0, |s| s.elapsed().as_secs());
        let running = self
            .status
            .values()
            .filter(|s| **s == JobStatus::Running)
            .count();
        let failed = self
            .status
            .values()
            .filter(|s| matches!(s, JobStatus::Failed | JobStatus::Cancelled))
            .count();
        let mut head = vec![
            Span::styled(
                format!(" fm run {} ", self.run_id),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "  [{}/{}]  {:02}:{:02}",
                self.done,
                self.total.max(self.done),
                elapsed / 60,
                elapsed % 60
            )),
        ];
        if running > 0 {
            head.push(Span::styled(
                format!("   ● {running} running"),
                Style::new().fg(Color::Blue),
            ));
        }
        if failed > 0 {
            head.push(Span::styled(
                format!("   ✘ {failed} failed"),
                Style::new().fg(Color::Red),
            ));
        }
        match self.finished {
            Some(true) => head.push(Span::styled("   finished", Style::new().fg(Color::Green))),
            Some(false) => head.push(Span::styled(
                "   finished with errors",
                Style::new().fg(Color::Red),
            )),
            None => {}
        }
        f.render_widget(Paragraph::new(Line::from(head)), header);

        let row_count = self.rows().len();
        if self.selected >= row_count {
            self.selected = row_count.saturating_sub(1);
        }
        let rows = self.rows();
        let spin = SPINNER[self.tick / 2 % SPINNER.len()];
        let items: Vec<ListItem<'_>> = rows
            .iter()
            .map(|(depth, node)| ListItem::new(self.row_line(*depth, node, spin)))
            .collect();
        let mut state = ListState::default().with_selected(Some(self.selected));
        let list = List::new(items)
            .block(Block::new().borders(Borders::TOP | Borders::BOTTOM))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(list, body, &mut state);

        let target = self.log_target();
        let title = match &target {
            Some(t) => {
                let s = self.status_of(t);
                let mut title = format!(" {t} ── {} ", crate::commands::util::status_word(s));
                if self.follow {
                    title.push_str("(following) ");
                }
                if let Some(r) = self.reasons.get(t)
                    && s != JobStatus::Ok
                {
                    title.push_str(&format!("── {r} "));
                }
                title
            }
            None => " output ".into(),
        };
        let inner_height = logs.height.saturating_sub(1) as usize;
        let lines: Vec<Line<'_>> = target
            .as_ref()
            .and_then(|t| self.output.get(t))
            .map(|buf| {
                let skip = buf.len().saturating_sub(inner_height);
                buf.iter()
                    .skip(skip)
                    .map(|l| Line::raw(l.clone()))
                    .collect()
            })
            .unwrap_or_default();
        f.render_widget(
            Paragraph::new(lines).block(Block::new().borders(Borders::TOP).title(title)),
            logs,
        );

        let foot = match &self.message {
            Some((level, text)) => {
                let color = if level == "error" {
                    Color::Red
                } else {
                    Color::Yellow
                };
                Line::from(Span::styled(format!(" {text}"), Style::new().fg(color)))
            }
            None if self.finished.is_some() => Line::from(Span::styled(
                " ↑↓ browse  ⏎ fold  q leave",
                Style::new().fg(Color::DarkGray),
            )),
            None => Line::from(Span::styled(
                " ↑↓ move  ⏎ fold  f follow  s stop job  q stop all",
                Style::new().fg(Color::DarkGray),
            )),
        };
        f.render_widget(Paragraph::new(foot), footer);
    }

    fn row_line(&self, depth: usize, node: &tree::TreeNode, spin: &str) -> Line<'static> {
        let indent = "  ".repeat(depth);
        let has_children = !node.children.is_empty();
        let fold = if !has_children {
            "  "
        } else if self.expanded(node) {
            "▾ "
        } else {
            "▸ "
        };
        let (status, detail) = if node.is_target && !has_children {
            let s = self.status_of(&node.path);
            let detail = match s {
                JobStatus::Running => {
                    let secs = self
                        .started_at
                        .get(&node.path)
                        .map_or(0, |t| t.elapsed().as_secs());
                    if self.waiting_input.contains(&node.path) {
                        format!("waiting for input? {}:{:02}", secs / 60, secs % 60)
                    } else {
                        format!("running {}:{:02}", secs / 60, secs % 60)
                    }
                }
                JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled => {
                    crate::commands::util::duration(self.took.get(&node.path).copied().unwrap_or(0))
                }
                JobStatus::UpToDate => "up to date".into(),
                JobStatus::Skipped => self
                    .reasons
                    .get(&node.path)
                    .cloned()
                    .unwrap_or_else(|| "skipped".into()),
                JobStatus::Waiting => String::new(),
            };
            (s, detail)
        } else {
            let (done, total, rep) = self.summary(node);
            (rep, format!("{done}/{total}"))
        };
        let (mark, color) = match status {
            JobStatus::Ok => ("✔".to_string(), Color::Green),
            JobStatus::UpToDate => ("·".to_string(), Color::DarkGray),
            JobStatus::Failed => ("✘".to_string(), Color::Red),
            JobStatus::Cancelled => ("■".to_string(), Color::Red),
            JobStatus::Skipped => ("⊘".to_string(), Color::Yellow),
            JobStatus::Running => (spin.to_string(), Color::Blue),
            JobStatus::Waiting => ("○".to_string(), Color::DarkGray),
        };
        Line::from(vec![
            Span::raw(format!(" {indent}{fold}")),
            Span::styled(format!("{mark} "), Style::new().fg(color)),
            Span::styled(
                format!("{:<24}", node.label),
                if has_children {
                    Style::new().add_modifier(Modifier::BOLD)
                } else {
                    Style::new()
                },
            ),
            Span::styled(format!(" {detail}"), Style::new().fg(Color::DarkGray)),
        ])
    }
}

/// TUI を動かす。実行が終わり、失敗がなければ自動で閉じる。失敗があれば q で閉じる。
pub fn run(
    _ws: &Workspace,
    rx: Receiver<Event>,
    handle: RunHandle,
    total: usize,
) -> anyhow::Result<()> {
    let mut app = App {
        total,
        follow: true,
        ..App::default()
    };
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &rx, &handle);
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    rx: &Receiver<Event>,
    handle: &RunHandle,
) -> anyhow::Result<()> {
    let mut disconnected = false;
    loop {
        loop {
            match rx.try_recv() {
                Ok(e) => app.apply(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        match app.suspend.take() {
            // 対話ジョブには端末をそのまま渡す。
            Some(true) => ratatui::restore(),
            Some(false) => *terminal = ratatui::init(),
            None => {}
        }
        let interactive = app
            .infos
            .iter()
            .any(|i| i.interactive && app.status_of(&i.name) == JobStatus::Running);
        if !interactive {
            terminal.draw(|f| app.render(f))?;
        }
        if app.quit || app.finished == Some(true) || (disconnected && app.finished.is_none()) {
            return Ok(());
        }
        if interactive {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if event::poll(Duration::from_millis(100))?
            && let TermEvent::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            app.key(k.code, k.modifiers, handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn info(name: &str, order: usize, deps: &[&str]) -> TargetInfo {
        TargetInfo {
            name: name.into(),
            parent: None,
            deps: deps.iter().map(|s| s.to_string()).collect(),
            order,
            managed: false,
            has_run: true,
            interactive: false,
        }
    }

    #[test]
    fn renders_tree_and_folds_finished_groups() {
        let mut app = App {
            total: 3,
            follow: true,
            ..App::default()
        };
        app.apply(Event::RunStarted {
            run_id: "r1".into(),
            targets: vec![
                info("rtl.a", 0, &[]),
                info("rtl.b", 1, &[]),
                info("cpu.alu", 2, &["rtl.a"]),
            ],
            planned: vec![],
            jobs: 2,
            at_ms: 0,
        });
        for n in ["rtl.a", "rtl.b"] {
            app.apply(Event::JobFinished {
                name: n.into(),
                status: JobStatus::Ok,
                at_ms: 0,
                duration_ms: 1200,
                exit_code: Some(0),
                reason: None,
            });
        }
        app.apply(Event::JobStarted {
            name: "cpu.alu".into(),
            at_ms: 0,
        });
        app.apply(Event::JobOutput {
            name: "cpu.alu".into(),
            line: "mapping cells".into(),
        });
        let mut terminal = Terminal::new(TestBackend::new(70, 16)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("fm run r1"), "{text}");
        // rtl は全部終わったので畳まれ、2/2 と表示される。
        assert!(text.contains("2/2"), "{text}");
        assert!(!text.contains(" a "), "{text}");
        assert!(text.contains("alu"), "{text}");
        assert!(text.contains("running"), "{text}");
        assert!(text.contains("mapping cells"), "{text}");
    }

    use ratatui::Terminal;
}
