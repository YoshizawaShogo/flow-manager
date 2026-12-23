//! TUI の描画とレイアウト。
//!
//! ```text
//! ┌ jobs ──────────────────┐┌ log: chip.cpu.fpu ───────────────────┐
//! │ ▾ ● chip         3/5   ││ synthesizing fpu                     │
//! │     ✔ alu  10:02  0:08 ││ Password: █                          │
//! │     ⌨ fpu  10:02  1:12 ││                                      │
//! ├ notices ───────────────┤│                                      │
//! │ ⌨ chip.fpu is waiting  ││                                      │
//! └────────────────────────┘└──────────────────────────────────────┘
//!  idle  Run (r)  Run all (a)  Force rerun (F)  Rerun failed (f)  Stop job (s)  Stop all (S)  Quit (q)
//! ```
//!
//! マウスの当たり判定も、描画と同じ [`areas`] で求める(画面上の位置を覚えておかない)。

use fm_engine::JobStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use fm_engine::managed::Undecided;
use fm_engine::tree::TreeNode;

use super::app::{App, Focus, Left, Level, Naming, Open, Pick, Right, Shown};

pub const MIN_LEFT: u16 = 24;
pub const MIN_RIGHT: u16 = 20;
/// ボタンの列の左端にある状態表示の幅。
const BAR_STATE_WIDTH: u16 = 11;
const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];

/// コマンド(右ペインのタブとは別)。よく使うものは下の列に並べ、残りは More のメニューに入れる。
/// キーはどれも、メニューを開かずに直接使える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Run,
    RunAll,
    ForceRerun,
    RerunFailed,
    StopJob,
    StopAll,
    Quit,
    Reload,
    MarkChanged,
    Accept,
    MakeBranch,
    Gui,
    More,
}

impl Button {
    /// すべてのコマンド(キーを探すとき)。
    pub const ALL: [Button; 13] = [
        Button::Run,
        Button::RunAll,
        Button::ForceRerun,
        Button::RerunFailed,
        Button::StopJob,
        Button::StopAll,
        Button::Quit,
        Button::Reload,
        Button::MarkChanged,
        Button::Accept,
        Button::MakeBranch,
        Button::Gui,
        Button::More,
    ];
    /// 下の列に出すもの。
    pub const BAR: [Button; 6] = [
        Button::Run,
        Button::Reload,
        Button::StopJob,
        Button::StopAll,
        Button::Quit,
        Button::More,
    ];
    /// More のメニュー: 系統の見出しと、そのコマンド(下の列のものも含めて、全部)。
    pub const MENU: [(&'static str, &'static [Button]); 5] = [
        (
            "run",
            &[
                Button::Run,
                Button::RunAll,
                Button::RerunFailed,
                Button::ForceRerun,
            ],
        ),
        ("stop", &[Button::StopJob, Button::StopAll]),
        (
            "decide what the next run does (nothing runs now)",
            &[Button::Reload, Button::MarkChanged, Button::Accept],
        ),
        (
            "branch (first select the jobs or groups it works on)",
            &[Button::MakeBranch],
        ),
        ("screen", &[Button::Gui, Button::Quit]),
    ];

    pub fn key(self) -> char {
        match self {
            Button::Run => 'r',
            Button::RunAll => 'a',
            Button::ForceRerun => 'F',
            Button::RerunFailed => 'f',
            Button::StopJob => 's',
            Button::StopAll => 'S',
            Button::Quit => 'q',
            Button::Reload => 'R',
            Button::MarkChanged => 'C',
            Button::Accept => 'A',
            Button::MakeBranch => 'B',
            Button::Gui => 'g',
            Button::More => 'm',
        }
    }

    /// メニューに出す説明。
    fn help(self) -> &'static str {
        match self {
            Button::Run => "run the selection (skips what is up to date)",
            Button::RunAll => "run everything (skips what is up to date)",
            Button::ForceRerun => "rerun the selection even if it is up to date",
            Button::RerunFailed => "run the jobs that failed last time",
            Button::StopJob => "stop the selected job",
            Button::StopAll => "stop the whole run",
            Button::Quit => "quit (stop the run first if one is in progress)",
            Button::Reload => "re-read files and the Flowfile; mark what changed (↻)",
            Button::MakeBranch => "make a branch that works on the selection",
            Button::MarkChanged => "make the selection run next time, whatever changed or not",
            Button::Accept => "treat the selection as up to date (undoes Mark changed)",
            Button::Gui => "open the graph and the timeline in a window",
            Button::More => "",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Button::Run => "Run",
            Button::RunAll => "Run all",
            Button::ForceRerun => "Force rerun",
            Button::RerunFailed => "Rerun failed",
            Button::StopJob => "Stop job",
            Button::StopAll => "Stop all",
            Button::Quit => "Quit",
            Button::Reload => "Reload",
            Button::MakeBranch => "Make a branch",
            Button::MarkChanged => "Mark changed",
            Button::Accept => "Accept",
            Button::Gui => "Open GUI",
            Button::More => "More…",
        }
    }
}

/// 右ペインのタブ。ジョブのもの(Console など)は、左が Jobs のときだけ。
pub fn tabs(app: &App) -> &'static [Right] {
    match app.left {
        Left::Jobs => &[
            Right::Console,
            Right::Target,
            Right::Params,
            Right::Shell,
            Right::Help,
        ],
        Left::Branches => &[Right::Branch, Right::Shell, Right::Help],
    }
}

/// 左の一覧のタブ: (文, どちらか)。今出ていない方に、切り替えるキーを添える。
/// Branch の方には、今開いているブランチの名前をいつも出しておく。
fn left_tabs(app: &App) -> [(String, Left); 2] {
    let key = |l| if app.left == l { "" } else { " (b)" };
    let jobs = format!(" Jobs{} ", key(Left::Jobs));
    let rest = format!(" Branch: {} ", key(Left::Branches));
    let room = usize::from(app.left_width())
        .saturating_sub(jobs.chars().count() + rest.chars().count() + 2)
        .max(4);
    let mut here = app.here().to_string();
    if here.chars().count() > room {
        here = fit_head(&here, room);
    }
    let branch = format!(" Branch: {here}{} ", key(Left::Branches));
    [(jobs, Left::Jobs), (branch, Left::Branches)]
}

/// 左のタブの列の、`x` の位置にあるもの。
pub fn left_tab_at(app: &App, x: u16) -> Option<Left> {
    let mut pos = areas(app).left_tabs.x + 1;
    for (text, l) in left_tabs(app) {
        let w = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
        if x >= pos && x < pos + w {
            return Some(l);
        }
        pos += w + 1;
    }
    None
}

pub fn tab_key(t: Right) -> char {
    match t {
        Right::Console => 'c',
        // 左に何を出していても、`d` は選んだものの詳細。
        Right::Target | Right::Branch => 'd',
        Right::Params => 'p',
        Right::Shell => 't',
        Right::Help => 'h',
    }
}

fn tab_label(t: Right) -> &'static str {
    match t {
        Right::Console => "Console",
        Right::Target => "Job detail",
        Right::Params => "Params",
        Right::Help => "Help",
        Right::Branch => "Branch detail",
        Right::Shell => "Shell",
    }
}

fn tab_width(t: Right) -> u16 {
    u16::try_from(tab_label(t).chars().count() + 6).unwrap_or(u16::MAX)
}

/// タブの列の、`x` の位置にあるタブ。
pub fn tab_at(app: &App, x: u16) -> Option<Right> {
    let a = areas(app);
    let mut pos = a.tabs.x + 1;
    for t in tabs(app) {
        let w = tab_width(*t);
        if x >= pos && x < pos + w {
            return Some(*t);
        }
        pos += w + 1;
    }
    None
}

/// 画面の区画。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    /// 左の一覧のタブ(Jobs / Branches)の列。
    pub left_tabs: Rect,
    pub tree: Rect,
    pub notices: Rect,
    /// 右ペインのタブの列。
    pub tabs: Rect,
    pub right: Rect,
    pub bar: Rect,
    /// 左右の境界の列(ドラッグで幅を変える)。
    pub divider: u16,
}

pub fn areas(app: &App) -> Areas {
    let area = Rect::new(0, 0, app.size.0, app.size.1);
    let [main, bar] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
    let left_w = app.left_width().clamp(
        MIN_LEFT.min(main.width),
        main.width
            .saturating_sub(MIN_RIGHT)
            .max(MIN_LEFT.min(main.width)),
    );
    let [left, right_col] =
        Layout::horizontal([Constraint::Length(left_w), Constraint::Min(1)]).areas(main);
    let [tabs, right] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(right_col);
    let inner_w = usize::from(left.width.saturating_sub(2));
    let wanted = u16::try_from(notice_rows(app, inner_w).len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let notices_h = wanted.clamp(3, (left.height / 3).max(3));
    let [left_tabs, tree, notices] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(notices_h),
    ])
    .areas(left);
    Areas {
        left_tabs,
        tree,
        // 広げたときは、下の列を除いた全体に重ねる。
        notices: if app.notices_big { main } else { notices },
        tabs,
        right,
        bar,
        divider: left.x + left.width.saturating_sub(1),
    }
}

/// ボタンの列の、`x` の位置にあるボタン。
pub fn button_at(app: &App, x: u16) -> Option<Button> {
    let mut pos = BAR_STATE_WIDTH;
    for b in Button::BAR {
        let w = button_width(b);
        if x >= pos && x < pos + w {
            return Some(b);
        }
        pos += w + 1;
        let _ = app;
    }
    None
}

fn button_width(b: Button) -> u16 {
    u16::try_from(b.label().chars().count() + 6).unwrap_or(u16::MAX)
}

fn status_style(s: JobStatus) -> Style {
    let c = match s {
        JobStatus::Ok | JobStatus::UpToDate => Color::Green,
        JobStatus::Waiting => Color::DarkGray,
        JobStatus::Queued | JobStatus::Skipped => Color::Yellow,
        JobStatus::Failed | JobStatus::Cancelled => Color::Red,
        JobStatus::Running => Color::Blue,
    };
    Style::new().fg(c)
}

/// 状態ごとの行(名前)の見た目。記号だけでなく、明るさ・太さ・色でも区別する。
fn row_style(s: Shown) -> Style {
    match s {
        Shown::Input => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        Shown::Unknown
        | Shown::Undecided
        | Shown::Status(JobStatus::Waiting | JobStatus::Skipped | JobStatus::Cancelled) => {
            Style::new().fg(Color::DarkGray)
        }
        Shown::Status(JobStatus::Running) => Style::new().add_modifier(Modifier::BOLD),
        Shown::Status(JobStatus::Failed) => Style::new().fg(Color::Red),
        Shown::Changed | Shown::Status(JobStatus::Queued | JobStatus::Ok | JobStatus::UpToDate) => {
            Style::new()
        }
    }
}

/// 状態の記号と色。
fn mark(app: &App, s: Shown) -> (String, Style) {
    match s {
        Shown::Input => {
            // 入力待ちは点滅させる。
            let on = (app.tick / 2).is_multiple_of(2);
            let style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
            (if on { "⌨".into() } else { " ".into() }, style)
        }
        Shown::Changed => ("↻".into(), Style::new().fg(Color::Magenta)),
        Shown::Undecided => ("?".into(), Style::new().fg(Color::Magenta)),
        Shown::Unknown => ("·".into(), Style::new().fg(Color::DarkGray)),
        Shown::Status(s) => {
            let m = match s {
                JobStatus::Ok | JobStatus::UpToDate => "✔",
                JobStatus::Failed => "✘",
                JobStatus::Cancelled => "■",
                JobStatus::Skipped => "⊘",
                JobStatus::Running => SPINNER[usize::try_from(app.tick % 4).unwrap_or(0)],
                JobStatus::Waiting => "○",
                JobStatus::Queued => "◌",
            };
            (m.into(), status_style(s))
        }
    }
}

/// Help タブ: 状態の記号の凡例と、キー操作。
pub(super) fn help_lines() -> Vec<Line<'static>> {
    let head = |s: &str| {
        Line::styled(
            s.to_string(),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )
    };
    let state = |m: &str, style: Style, row: Style, text: &str, meaning: &str| {
        Line::from(vec![
            Span::styled(format!("  {m} "), style),
            Span::styled(format!("{text:<12}"), row),
            Span::styled(meaning.to_string(), Style::new().fg(Color::Gray)),
        ])
    };
    let dim = Style::new().fg(Color::DarkGray);
    let key = |k: &str, text: &str| {
        Line::from(vec![
            Span::styled(
                format!("  {k:<14}"),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(text.to_string(), Style::new().fg(Color::Gray)),
        ])
    };
    vec![
        head("Job states"),
        state("·", dim, dim, "not in run", "no result yet in this run"),
        state(
            "○",
            status_style(JobStatus::Waiting),
            dim,
            "waiting",
            "waiting for its dependencies",
        ),
        state(
            "◌",
            status_style(JobStatus::Queued),
            Style::new(),
            "queued",
            "ready; waiting for a free slot (-j / pool)",
        ),
        state(
            "◐",
            status_style(JobStatus::Running),
            Style::new().add_modifier(Modifier::BOLD),
            "running",
            "running now",
        ),
        state(
            "⌨",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            "input",
            "waiting for input (blinks); type it in Console",
        ),
        state(
            "✔",
            status_style(JobStatus::Ok),
            Style::new(),
            "done",
            "succeeded, and nothing changed since (the time is when it last ran)",
        ),
        state(
            "✘",
            status_style(JobStatus::Failed),
            Style::new().fg(Color::Red),
            "failed",
            "exited with a non-zero code",
        ),
        state(
            "⊘",
            status_style(JobStatus::Skipped),
            dim,
            "skipped",
            "not run because something upstream failed",
        ),
        state(
            "?",
            Style::new().fg(Color::Magenta),
            dim,
            "undecided",
            "a generated job; its ManagedTarget may not make it again",
        ),
        state(
            "↻",
            Style::new().fg(Color::Magenta),
            Style::new(),
            "changed",
            "changed since its last result (or upstream will run); R to recheck",
        ),
        state(
            "■",
            status_style(JobStatus::Cancelled),
            dim,
            "stopped",
            "stopped by you",
        ),
        state(
            "✔",
            status_style(JobStatus::Ok),
            dim,
            "fixed",
            "outside this branch's scope: keeps main's result, never runs here",
        ),
        Line::raw(""),
        head("Commands (bottom bar)"),
        key(
            "r / a",
            "run the selection / everything (skips what is up to date)",
        ),
        key("F", "rerun the selection even if it is up to date"),
        key("m", "more commands (run all, force rerun, rerun failed, …)"),
        key(
            "b",
            "switch the left side between jobs and branches (open, merge, …)",
        ),
        key(
            "B",
            "make a branch that works on the selected jobs and groups",
        ),
        key("+ / -", "before a run: jobs at a time (-j)"),
        key(
            "e",
            "edit the selected job's definition in $VISUAL / $EDITOR (rebuilds after)",
        ),
        key(
            "",
            "Job detail: click an input to edit it, an output to read it in $PAGER",
        ),
        key("f", "rerun what failed"),
        key("s / S", "stop the selected job / the whole run"),
        key(
            "C / A",
            "make the selection run next time / treat it as up to date",
        ),
        key("q", "quit (stop the run first if one is in progress)"),
        Line::raw(""),
        head("Tabs (right pane)"),
        key(
            "c Console",
            "output of the selected job; click or i to type into it",
        ),
        key(
            "d Job detail",
            "what the job runs, its inputs, outputs and dependencies",
        ),
        key(
            "p Params",
            "values the flow uses; Enter to edit, a to show all",
        ),
        key("Ctrl+Z / Y", "undo / redo a value changed in Params"),
        key("t Shell", "a normal shell (you can run fm commands here)"),
        key("h Help", "this page"),
        Line::raw(""),
        head("Moving around"),
        key("↑ ↓  j k", "select a job"),
        key(
            "Shift+↑ ↓  □",
            "pick several (or Ctrl+click); commands then work on all of them",
        ),
        key("Esc", "clear what is picked"),
        key("← → Enter", "fold / unfold a group"),
        key("Tab", "switch between jobs and notices"),
        key(
            "n",
            "show the notices on the whole screen (or click their title)",
        ),
        key("[ ]  wheel", "scroll the right pane"),
        key("drag", "the line between the panes changes their width"),
        key("Ctrl-O", "leave the right pane (stop typing / editing)"),
    ]
}

fn block(title: String, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(style)
        .title(Span::styled(
            title,
            Style::new().add_modifier(Modifier::BOLD),
        ))
}

/// UTC のミリ秒を、ローカルの時刻(時:分:秒)にする。
/// 開始時刻を `ls -l` のように短く出す(8 文字以内)。24 時間以内なら時刻(`13:22:45`)、
/// 半年以内なら月日(`Nov 20`)、それより前なら月と年(`Nov 2025`)。
fn when(ms: u64, now_ms: u64, tz_offset: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = i64::try_from(ms / 1000).unwrap_or(0) + tz_offset;
    let age = now_ms.saturating_sub(ms) / 1000;
    if age < 86_400 {
        let s = secs.rem_euclid(86_400);
        return format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60);
    }
    let (y, m, d) = civil_date(secs.div_euclid(86_400));
    let month = MONTHS[usize::try_from(m - 1).unwrap_or(0)];
    if age < 182 * 86_400 {
        format!("{month} {d:>2}")
    } else {
        format!("{month} {y}")
    }
}

/// 1970-01-01 からの日数を (年, 月, 日) にする(Howard Hinnant の days_from_civil の逆)。
fn civil_date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn short(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn draw(f: &mut Frame<'_>, app: &App) {
    let a = areas(app);
    draw_left_tabs(f, app, a.left_tabs);
    match app.left {
        Left::Jobs => draw_tree(f, app, a.tree),
        Left::Branches => draw_branches(f, app, a.tree),
    }
    draw_tabs(f, app, a.tabs);
    draw_right(f, app, a.right);
    if app.notices_big {
        f.render_widget(Clear, a.notices);
    }
    draw_notices(f, app, a.notices);
    draw_bar(f, app, a.bar);
    if app.menu {
        draw_menu(f, app);
    }
    draw_confirm(f, app);
    draw_merge(f, app);
    draw_copy(f, app);
    draw_reload(f, app);
}

/// More のメニューの位置(下の列の More ボタンの上)。描画とクリックの判定で共有する。
/// メニューの行(見出しは `Err`)。描くときも、クリックの位置を調べるときも、これを使う。
pub fn menu_rows() -> Vec<Result<Button, &'static str>> {
    Button::MENU
        .iter()
        .flat_map(|(title, items)| {
            [Err(*title)]
                .into_iter()
                .chain(items.iter().map(|b| Ok(*b)))
        })
        .collect()
}

/// メニューに出す説明。ブランチを作るものだけは、今の選択でどうなるかを書く。
pub fn menu_help(app: &App, b: Button) -> String {
    if b != Button::MakeBranch {
        return b.help().to_string();
    }
    if app.branch.is_some() {
        return "works on the selected jobs, but only in main: b, choose main, Enter".into();
    }
    let scope = app.branch_scope();
    let what = match &scope[..] {
        [] => return "nothing is selected yet: □ or Ctrl+click picks several".into(),
        [a, b, c, rest @ ..] if !rest.is_empty() => {
            format!("{a}, {b}, {c} and {} more", rest.len())
        }
        s => s.join(", "),
    };
    format!("it will work on what is selected now: {what}")
}

pub fn menu_area(app: &App) -> Rect {
    let a = areas(app);
    let widest = |f: &dyn Fn(Button) -> String| {
        menu_rows()
            .into_iter()
            .flatten()
            .map(|b| f(b).chars().count())
            .max()
            .unwrap_or(0)
    };
    // 枠 2・キーの欄 5・名前の後ろの空白 2。
    let w = widest(&|b| b.label().into()) + widest(&|b| menu_help(app, b)) + 9;
    let w = u16::try_from(w).unwrap_or(u16::MAX).min(a.bar.width);
    let h = u16::try_from(menu_rows().len() + 2)
        .unwrap_or(u16::MAX)
        .min(a.bar.y);
    let mut x = BAR_STATE_WIDTH;
    for b in Button::BAR {
        if b == Button::More {
            break;
        }
        x += button_width(b) + 1;
    }
    let x = x.min(a.bar.width.saturating_sub(w));
    Rect::new(x, a.bar.y - h, w, h)
}

/// メニューの `y` の行にあるコマンド。
pub fn menu_item_at(app: &App, y: u16) -> Option<Button> {
    let r = menu_area(app);
    let row = usize::from(y.checked_sub(r.y + 1)?);
    menu_rows().get(row).copied()?.ok()
}

fn draw_menu(f: &mut Frame<'_>, app: &App) {
    let r = menu_area(app);
    f.render_widget(Clear, r);
    let blk = block(" commands ── key or click · Esc closes ".into(), true);
    let inner = blk.inner(r);
    f.render_widget(blk, r);
    let label_w = menu_rows()
        .into_iter()
        .flatten()
        .map(|b| b.label().chars().count())
        .max()
        .unwrap_or(0);
    let dim = Style::new().fg(Color::DarkGray);
    let lines: Vec<Line<'_>> = menu_rows()
        .into_iter()
        .map(|row| match row {
            Err(title) => {
                let rule = usize::from(inner.width).saturating_sub(title.chars().count() + 5);
                Line::from(vec![
                    Span::styled("── ", dim),
                    Span::styled(title, Style::new().fg(Color::Cyan)),
                    Span::styled(format!(" {}", "─".repeat(rule)), dim),
                ])
            }
            Ok(b) => Line::from(vec![
                Span::styled(
                    format!("  {} ", b.key()),
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(" {:<label_w$}  ", b.label())),
                Span::styled(menu_help(app, b), Style::new().fg(Color::Gray)),
            ]),
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// ジョブの表の見出しの行数(見出しと罫線)。クリックの位置の計算でも使う。
pub const TREE_HEADER: u16 = 2;
/// ジョブの表の、開始時刻と所要時間の列の幅。
const STARTED_W: usize = 8;
const TOOK_W: usize = 10;

/// ジョブの表の左端の、複数選択の印の幅。
pub const PICK_W: u16 = 2;

fn draw_tree(f: &mut Frame<'_>, app: &App, area: Rect) {
    let running = app
        .status
        .values()
        .filter(|s| **s == JobStatus::Running)
        .count();
    let failed = app
        .status
        .values()
        .filter(|s| matches!(s, JobStatus::Failed | JobStatus::Cancelled))
        .count();
    let mut title = String::from(" jobs ");
    if let Some(id) = &app.run_id {
        title.push_str(&format!("· run {id} "));
    }
    if running > 0 {
        title.push_str(&format!("· ● {running} "));
    }
    if failed > 0 {
        title.push_str(&format!("· ✘ {failed} "));
    }
    if !app.picked.is_empty() {
        title.push_str(&format!("· {} picked ", app.picked.len()));
    }
    let blk = block(title, app.focus == Focus::Tree);
    let inner = blk.inner(area);
    f.render_widget(blk, area);
    let now = fm_engine::hash::now_ms();
    let rows = app.rows();
    let height = usize::from(inner.height.saturating_sub(TREE_HEADER));
    // 最後の列は、グループの `group (12/12)` が入る幅にする。
    let count = |n: &TreeNode| {
        let (done, total, _) = app.summary(n);
        if n.is_target {
            // 自分も動き、子も持つジョブ(ManagedTarget)。
            format!("{done}/{total}")
        } else {
            format!("group ({done}/{total})")
        }
    };
    let groups = rows.iter().filter(|(_, n)| !n.children.is_empty());
    let took_w = groups.map(|(_, n)| count(n).len()).fold(TOOK_W, usize::max);
    // 名前・開始時刻・所要時間の 3 列を " │ " で区切る。
    let name_w = usize::from(inner.width)
        .saturating_sub(STARTED_W + took_w + 6)
        .max(8);
    let rule = Style::new().fg(Color::DarkGray);
    let sep = Span::styled(" │ ", rule);
    let head_style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'_>> = vec![
        Line::from(vec![
            Span::styled(format!("{:<name_w$}", "  job"), head_style),
            sep.clone(),
            Span::styled(format!("{:>STARTED_W$}", "started"), head_style),
            sep.clone(),
            Span::styled(format!("{:>took_w$}", "took"), head_style),
        ]),
        Line::styled(
            format!(
                "{}┼{}┼{}",
                "─".repeat(name_w + 1),
                "─".repeat(STARTED_W + 2),
                "─".repeat(took_w + 1)
            ),
            rule,
        ),
    ];
    lines.extend(
        rows.iter()
            .skip(app.tree_scroll)
            .take(height)
            .map(|(depth, node)| {
                let group = !node.children.is_empty();
                let fold = if !group {
                    "  "
                } else if app.expanded(node) {
                    "▾ "
                } else {
                    "▸ "
                };
                let (shown, started, took) = if node.is_target && !group {
                    let shown = app.shown(&node.path);
                    // 開始時刻と所要時間は、常に「最後に実際に動いたとき」。
                    let ran = app.ran(&node.path);
                    let started = ran.map(|(t, _)| when(t, now, app.tz_offset));
                    let took = match shown {
                        Shown::Input | Shown::Status(JobStatus::Running) => {
                            ran.map(|(t, _)| short(now.saturating_sub(t)))
                        }
                        Shown::Status(JobStatus::Skipped) => Some("skipped".into()),
                        Shown::Changed => Some("changed".into()),
                        Shown::Undecided => Some("undecided".into()),
                        _ if app.is_fixed(&node.path) => Some("fixed".into()),
                        _ => ran.and_then(|(_, d)| d).map(short),
                    };
                    (shown, started.unwrap_or_default(), took.unwrap_or_default())
                } else {
                    let (_, _, rep) = app.summary(node);
                    // グループの開始時刻は、中でいちばん新しいもの(最後にいつ動いたか)。
                    let last = node
                        .targets()
                        .iter()
                        .filter_map(|t| app.ran(t))
                        .map(|(t, _)| t)
                        .max();
                    let started = last.map(|t| when(t, now, app.tz_offset));
                    (rep, started.unwrap_or_default(), count(node))
                };
                let (m, mstyle) = mark(app, shown);
                let indent = "  ".repeat(*depth);
                let label_w = name_w.saturating_sub(usize::from(PICK_W) + indent.len() + 4);
                let label: String = if node.label.chars().count() > label_w {
                    let mut s: String =
                        node.label.chars().take(label_w.saturating_sub(1)).collect();
                    s.push('…');
                    s
                } else {
                    node.label.clone()
                };
                let mut style = if group {
                    Style::new().add_modifier(Modifier::BOLD)
                } else {
                    row_style(shown)
                };
                // ブランチの範囲外で動かないものは、薄くする。
                let targets = node.targets();
                if !targets.is_empty() && targets.iter().all(|t| app.is_fixed(t)) {
                    style = Style::new().fg(Color::DarkGray);
                }
                // 反転は「操作の対象」。印はこれだけにする。
                let cursor = app.selected.as_deref() == Some(node.path.as_str());
                let state = app.pick_state(node);
                if state == Pick::All || (cursor && app.picked.is_empty()) {
                    // 状態で文字の色が違っても、反転した背景は同じ白にする(状態は左の記号で分かる)。
                    style = style.fg(Color::Reset).add_modifier(Modifier::REVERSED);
                }
                let dim = Style::new().fg(Color::DarkGray);
                let pick = match state {
                    Pick::All => Span::styled("▣ ", Style::new().fg(Color::Yellow)),
                    Pick::Some => Span::styled("◧ ", Style::new().fg(Color::Yellow)),
                    Pick::None => Span::styled("□ ", dim),
                };
                Line::from(vec![
                    pick,
                    Span::raw(format!("{indent}{fold}")),
                    Span::styled(format!("{m} "), mstyle),
                    Span::styled(format!("{label:<label_w$}"), style),
                    sep.clone(),
                    Span::styled(format!("{started:>STARTED_W$}"), dim),
                    sep.clone(),
                    Span::styled(format!("{took:>took_w$}"), dim),
                ])
            }),
    );
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_notices(f: &mut Frame<'_>, app: &App, area: Rect) {
    let n = app.notices.len();
    let title = if app.notices_big {
        format!(" notices ({n}) ── Enter or click: go to the job · c: clear · Esc: back ")
    } else {
        format!(" notices ({n}) ── n: enlarge ")
    };
    let blk = block(title, app.focus == Focus::Notices);
    let inner = blk.inner(area);
    f.render_widget(blk, area);
    let rows = notice_rows(app, usize::from(inner.width));
    let lines: Vec<Line<'_>> = rows
        .into_iter()
        .skip(notice_top(app))
        .take(usize::from(inner.height))
        .map(|(_, l)| l)
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// お知らせの、見えている先頭の行。
pub fn notice_top(app: &App) -> usize {
    let a = areas(app).notices;
    let rows = notice_rows(app, usize::from(a.width.saturating_sub(2))).len();
    let height = usize::from(a.height.saturating_sub(2));
    app.notice_scroll.min(rows.saturating_sub(height))
}

/// お知らせの行(何番目のお知らせか、も添える)。切らずに、幅で折り返す。
pub fn notice_rows(app: &App, width: usize) -> Vec<(usize, Line<'static>)> {
    let mut out = Vec::new();
    for (i, n) in app.notices.iter().enumerate() {
        let (m, color) = match n.level {
            Level::Error => ("✘", Color::Red),
            Level::Warning if n.input_wait => ("⌨", Color::Yellow),
            Level::Warning => ("!", Color::Yellow),
            Level::Info => ("·", Color::Blue),
        };
        let mut style = Style::new();
        if app.focus == Focus::Notices && i == app.notice_selected {
            style = style.add_modifier(Modifier::REVERSED);
        }
        // 広いときは、出した時刻も添える。
        let time = if app.notices_big {
            format!(
                "{}  ",
                when(n.at_ms, fm_engine::hash::now_ms(), app.tz_offset)
            )
        } else {
            String::new()
        };
        let room = width.saturating_sub(2 + time.len()).max(1);
        for (k, text) in wrap_words(&n.text, room).into_iter().enumerate() {
            let head = if k == 0 { format!("{m} ") } else { "  ".into() };
            let time = if k == 0 {
                time.clone()
            } else {
                " ".repeat(time.len())
            };
            let line = Line::from(vec![
                Span::styled(time, Style::new().fg(Color::DarkGray)),
                Span::styled(head, Style::new().fg(color)),
                Span::styled(text, style),
            ]);
            out.push((i, line));
        }
    }
    out
}

/// 空白の所で折り返す。1 語が幅より長ければ、語の途中でも切る。
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() {
            if cur.width() + 1 + word.width() <= width {
                cur.push(' ');
            } else {
                out.push(std::mem::take(&mut cur));
            }
        }
        for c in word.chars() {
            if !cur.is_empty() && cur.width() + c.width().unwrap_or(0) > width {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn draw_right(f: &mut Frame<'_>, app: &App, area: Rect) {
    let focused = app.focus == Focus::Terminal;
    match app.right {
        Right::Shell => {
            let blk = block(" shell (Ctrl-O to leave) ".into(), focused);
            let inner = blk.inner(area);
            f.render_widget(blk, area);
            if let Some(sh) = &app.shell {
                draw_screen(f, sh.parser.screen(), inner, focused);
            }
        }
        Right::Help => draw_page(f, app, area, " help ".into()),
        Right::Branch => {
            let at = app.branch_names()[app.branch_row()];
            draw_page(f, app, area, format!(" branch: {at} "));
        }
        Right::Params => {
            let shown = app.visible_params().len();
            let scope = match (&app.selected, app.params_all) {
                (Some(s), false) => format!("{s} ({shown} of {})", app.params.len()),
                _ => format!("all ({})", app.params.len()),
            };
            let toggle = if app.params_all {
                "a: related only"
            } else {
                "a: show all"
            };
            let blk = block(
                format!(" params: {scope} ── Enter edit · {toggle} "),
                focused,
            );
            let inner = blk.inner(area);
            f.render_widget(blk, area);
            draw_params(f, app, inner, focused);
        }
        Right::Target => {
            let name = app.selected.clone().unwrap_or_default();
            draw_page(f, app, area, format!(" job detail: {name} "));
        }
        Right::Console => {
            let target = app.log_target();
            let mut title = match &target {
                Some(t) => format!(" console: {t} "),
                None => " console ".into(),
            };
            if let Some(t) = &target {
                if let Some(r) = app.reasons.get(t)
                    && app.status_of(t) != JobStatus::Ok
                {
                    title.push_str(&format!("── {r} "));
                }
                if focused {
                    title.push_str("── typing; Ctrl-O to stop ");
                }
            }
            let blk = block(title, focused);
            let inner = blk.inner(area);
            f.render_widget(blk, area);
            let Some(t) = target else {
                return;
            };
            if let Some(jobs) = app.group_jobs(&t) {
                f.render_widget(
                    Paragraph::new(group_console(&t, &jobs)).wrap(Wrap { trim: false }),
                    inner,
                );
                return;
            }
            let lines = app.log_lines(&t);
            let height = usize::from(inner.height);
            let end = lines.len().saturating_sub(app.log_scroll);
            let start = end.saturating_sub(height);
            let shown: Vec<Line<'_>> = lines[start..end]
                .iter()
                .map(|l| Line::raw(l.clone()))
                .collect();
            let n = shown.len();
            f.render_widget(Paragraph::new(shown), inner);
            if focused && app.log_scroll == 0 {
                // カーソルを最後の行の末尾に置く(打った文字はジョブの端末がエコーする)。
                let last = lines.last().map_or(0, |l| l.chars().count());
                let row = u16::try_from(n.saturating_sub(1)).unwrap_or(0);
                let col = u16::try_from(last)
                    .unwrap_or(0)
                    .min(inner.width.saturating_sub(1));
                f.set_cursor_position((inner.x + col, inner.y + row));
            }
        }
    }
}

/// グループを選んでいるときの Console: 出力がない理由と、出力を見られるジョブ。
fn group_console(name: &str, jobs: &[String]) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut out = vec![
        Line::raw(format!(
            "{name} is a group of {} job(s), not a job, so it has no output of its own.",
            jobs.len()
        )),
        Line::styled("Each job in it has its own; select one to see it:", dim),
    ];
    out.extend(jobs.iter().map(|j| Line::styled(format!("  {j}"), dim)));
    out
}

/// vt100 の画面を描く。
fn draw_screen(f: &mut Frame<'_>, screen: &vt100::Screen, area: Rect, focused: bool) {
    let buf = f.buffer_mut();
    for row in 0..area.height {
        for col in 0..area.width {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = Style::new()
                .fg(color(cell.fgcolor()))
                .bg(color(cell.bgcolor()));
            if cell.bold() {
                style = style.add_modifier(Modifier::BOLD);
            }
            if cell.italic() {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            if cell.inverse() {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            if let Some(c) = buf.cell_mut((area.x + col, area.y + row)) {
                c.set_symbol(text).set_style(style);
            }
        }
    }
    if focused && screen.scrollback() == 0 && !screen.hide_cursor() {
        let (r, c) = screen.cursor_position();
        f.set_cursor_position((
            area.x + c.min(area.width.saturating_sub(1)),
            area.y + r.min(area.height.saturating_sub(1)),
        ));
    }
}

fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// 今開いているタブの見た目と、ほかのタブの見た目。
fn tab_style(on: bool) -> Style {
    if on {
        Style::new()
            .fg(Color::Black)
            .bg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::Gray)
    }
}

fn draw_left_tabs(f: &mut Frame<'_>, app: &App, area: Rect) {
    let mut spans = vec![Span::raw(" ")];
    for (text, l) in left_tabs(app) {
        let mut style = tab_style(app.left == l);
        // 本体でないときは、気づけるように色を変える。
        if l == Left::Branches && app.left != l && app.branch.is_some() {
            style = press(Color::Yellow);
        }
        spans.push(Span::styled(text, style));
        spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_tabs(f: &mut Frame<'_>, app: &App, area: Rect) {
    let mut spans = vec![Span::raw(" ")];
    for &t in tabs(app) {
        spans.push(Span::styled(
            format!(" {} ({}) ", tab_label(t), tab_key(t)),
            tab_style(t == app.right),
        ));
        spans.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 左の Branches で、本体とその下の線を除いて、ブランチに使える行数。
fn branch_height(app: &App) -> usize {
    let h = areas(app).tree.height.saturating_sub(2 + TREE_HEADER + 2);
    usize::from(h).max(1)
}

/// 見えている先頭のブランチ(本体を除いた番号)。
fn branch_top(app: &App) -> usize {
    app.branch_row().saturating_sub(branch_height(app))
}

/// 左の Branches の、見出しの下の `line` 行目にあるもの(`branch_names` の番号)。
pub fn branch_at_line(app: &App, line: usize) -> Option<usize> {
    match line {
        0 => Some(0),
        // 本体と、並べ替えるブランチとを分ける線。
        1 => None,
        n if n - 2 < branch_height(app) => {
            let row = n - 2 + branch_top(app) + 1;
            (row < app.branch_names().len()).then_some(row)
        }
        _ => None,
    }
}

/// 左の Branches: 名前・更新したとき・書き込める人・本体へのマージの状態。
fn draw_branches(f: &mut Frame<'_>, app: &App, area: Rect) {
    const MERGE_W: usize = 9;
    const TIME_W: usize = 9;
    let blk = block(" branches ".into(), app.focus == Focus::Tree);
    let inner = blk.inner(area);
    f.render_widget(blk, area);
    let who = |name: &str| {
        let b = app.branches.iter().find(|b| b.name == name);
        b.map_or(&app.main_writers, |b| &b.writers).short()
    };
    let names = app.branch_names();
    let widest = names.iter().map(|n| who(n).chars().count()).max();
    let who_w = widest.unwrap_or(0).clamp(9, 20);
    let name_w = usize::from(inner.width)
        .saturating_sub(TIME_W + who_w + MERGE_W + 9)
        .max(8);
    let rule = Style::new().fg(Color::DarkGray);
    let sep = Span::styled(" │ ", rule);
    let head = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let line = Line::styled(
        format!(
            "{}┼{}┼{}┼{}",
            "─".repeat(name_w + 1),
            "─".repeat(TIME_W + 2),
            "─".repeat(who_w + 2),
            "─".repeat(MERGE_W + 1)
        ),
        rule,
    );
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("{:<name_w$}", "    branch"), head),
            sep.clone(),
            // ▼ は、これの新しい順に並べていること。
            Span::styled(format!("{:<TIME_W$}", "updated ▼"), head),
            sep.clone(),
            Span::styled(format!("{:<who_w$}", "can write"), head),
            sep.clone(),
            Span::styled("merge", head),
        ]),
        line.clone(),
    ];
    let on = app.branch_row();
    let now = fm_engine::hash::now_ms();
    for k in 0..usize::from(inner.height.saturating_sub(TREE_HEADER)) {
        // 本体は並べ替えないので、線で分けて、いつも一番上に置く。
        if k == 1 && names.len() > 1 {
            lines.push(line.clone());
        }
        let Some(i) = branch_at_line(app, k) else {
            continue;
        };
        let name = &names[i];
        let b = app.branches.iter().find(|b| b.name == *name);
        let (merge, color) = match b {
            Some(b) => merge_word(b.status),
            None => ("", Color::Gray),
        };
        let mut style = Style::new();
        if i == on {
            style = style.add_modifier(Modifier::REVERSED);
        }
        // ● は、今開いているもの。次の記号は今の状態(ジョブと同じ記号)。
        let here = if *name == app.here() { "● " } else { "  " };
        let (mark, mark_style) = match app.health.get(*name) {
            Some(h) => health_mark(h),
            None => (" ", Style::new()),
        };
        let updated = match b {
            Some(b) => Some(app.updated_ms(b)),
            None => app.health.get(*name).map(|h| h.updated_ms(0)),
        };
        let updated = updated
            .filter(|t| *t > 0)
            .map_or(String::new(), |t| crate::commands::util::ago(t, now));
        lines.push(Line::from(vec![
            Span::styled(here, Style::new().fg(Color::Green)),
            Span::styled(format!("{mark} "), mark_style),
            Span::styled(fit_head(name, name_w - 4), style),
            sep.clone(),
            Span::raw(format!("{updated:<TIME_W$}")),
            sep.clone(),
            Span::raw(fit_head(&who(name), who_w)),
            sep.clone(),
            Span::styled(merge, Style::new().fg(color)),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// 本体やブランチの状態の記号(ジョブの記号と同じ意味)。
fn health_mark(h: &fm_engine::health::Health) -> (&'static str, Style) {
    if !h.failed.is_empty() {
        ("✘", status_style(JobStatus::Failed))
    } else if !h.to_run.is_empty() {
        ("↻", Style::new().fg(Color::Magenta))
    } else {
        ("✔", status_style(JobStatus::Ok))
    }
}

/// 本体へのマージの状態を、一言で。
fn merge_word(s: fm_engine::merge::Status) -> (&'static str, Color) {
    use fm_engine::merge::Status;
    match s {
        Status::None => ("-", Color::Gray),
        Status::Pending => ("requested", Color::Yellow),
        Status::Accepted => ("merged", Color::Green),
        Status::Rejected => ("declined", Color::Red),
    }
}

/// Target タブの中身: 種類・位置・依存・入出力・環境変数・展開済みの Run。
/// 画面の 1 行と、クリックしたときに開くもの。
pub(super) type Row = (Line<'static>, Option<super::app::Effect>);

/// 上から読むペイン(Job detail・Help)の行。幅に合わせて自分で折り返すので、
/// 画面の行とクリックの位置がそのまま対応する。
pub(super) fn page_rows(app: &App) -> Vec<Row> {
    let lines: Vec<Row> = match app.right {
        Right::Help => help_lines().into_iter().map(|l| (l, None)).collect(),
        Right::Branch => branch_lines(app),
        _ => target_lines(app, app.selected.as_deref().unwrap_or("")),
    };
    let width = usize::from(areas(app).right.width.saturating_sub(2)).max(10);
    lines
        .into_iter()
        .flat_map(|(line, open)| {
            wrap(line, width)
                .into_iter()
                .map(move |l| (l, open.clone()))
        })
        .collect()
}

/// 表示の幅(全角は 2)で折り返す。続きの行は 4 文字下げる。
fn wrap(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthChar;
    if line.width() <= width {
        return vec![line];
    }
    let indent = "    ";
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in line.spans {
        let mut text = String::new();
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width {
                if !text.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                out.push(Line::from(std::mem::take(&mut cur)).style(line.style));
                cur.push(Span::raw(indent));
                used = indent.len();
            }
            text.push(c);
            used += w;
        }
        if !text.is_empty() {
            cur.push(Span::styled(text, span.style));
        }
    }
    if !cur.is_empty() {
        out.push(Line::from(cur).style(line.style));
    }
    out
}

/// 上から読む文章(Job detail・Help)。入りきらなければ、題に位置とスクロールの方法を出す。
fn draw_page(f: &mut Frame<'_>, app: &App, area: Rect, title: String) {
    let rows = page_rows(app);
    let total = rows.len();
    let skip = app.page_scroll.min(total.saturating_sub(1));
    let height = usize::from(area.height.saturating_sub(2));
    let title = if total > height || skip > 0 {
        let last = (skip + height).min(total);
        format!(
            "{title}── lines {}-{last} of {total} · [ ] or wheel ",
            skip + 1
        )
    } else {
        title
    };
    let blk = block(title, false);
    let inner = blk.inner(area);
    f.render_widget(blk, area);
    let lines: Vec<Line<'_>> = rows.into_iter().skip(skip).map(|(l, _)| l).collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Job detail の「最後に動いたとき」の行。薄い ✔(最新)が何を意味するかもここで言葉にする。
fn last_run_line(app: &App, name: &str) -> Line<'static> {
    let at = |t: u64| {
        let secs = i64::try_from(t / 1000).unwrap_or(0) + app.tz_offset;
        let (y, m, d) = civil_date(secs.div_euclid(86_400));
        let s = secs.rem_euclid(86_400);
        format!(
            "{y}-{m:02}-{d:02} {:02}:{:02}:{:02}",
            s / 3600,
            s % 3600 / 60,
            s % 60
        )
    };
    let ran = app.ran(name);
    let when = ran.map_or_else(String::new, |(t, d)| {
        let took = d
            .map(|d| format!(", took {}", short(d)))
            .unwrap_or_default();
        format!("{}{took}", at(t))
    });
    if app.is_fixed(name) {
        let text = format!("fixed: {} (last ran {when})", fm_engine::FIXED);
        return Line::styled(text, Style::new().fg(Color::Gray));
    }
    let text = match app.shown(name) {
        Shown::Unknown => "never run".to_string(),
        Shown::Status(JobStatus::Ok | JobStatus::UpToDate) => {
            format!("done: last ran {when}; nothing changed since")
        }
        Shown::Changed => format!("last ran {when}; changed since (↻)"),
        Shown::Undecided => match app.undecided(name) {
            Some(Undecided::NotMade(p)) => {
                format!("{p} did not make it the last time; this is from before (ran {when})")
            }
            Some(Undecided::Next(p)) => {
                format!("may not be made again: {p} decides when it runs (last ran {when})")
            }
            None => format!("last ran {when}"),
        },
        Shown::Status(JobStatus::Failed) => format!("failed {when}"),
        Shown::Status(JobStatus::Cancelled) => format!("stopped {when}"),
        Shown::Status(JobStatus::Skipped) => "skipped: something upstream failed".to_string(),
        Shown::Input | Shown::Status(JobStatus::Running) => format!("running since {when}"),
        Shown::Status(JobStatus::Queued) => "queued".to_string(),
        Shown::Status(JobStatus::Waiting) => "waiting for its dependencies".to_string(),
    };
    Line::styled(text, Style::new().fg(Color::Gray))
}

/// 押せるものの見た目: `[ ]` で囲み、文字の色で示す(背景を塗ると文字が読みにくいため)。
fn press(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// 選んだブランチの詳細。`[ ]` の行は、クリックするとその操作をする。
fn branch_lines(app: &App) -> Vec<Row> {
    use super::app::Effect;
    use fm_engine::merge::{ChangeKind, MAIN, Status};
    let ago = |t| crate::commands::util::ago(t, fm_engine::hash::now_ms());
    let head = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let field = |label: &str, value: String, color: Color| -> Row {
        let line = Line::from(vec![
            Span::styled(format!("{label:<11}"), Style::new().fg(Color::Cyan)),
            Span::styled(value, Style::new().fg(color)),
        ]);
        (line, None)
    };
    let button = |s: String, color: Color, fx: Effect| -> Row {
        (Line::styled(format!("[{s}]"), press(color)), Some(fx))
    };
    let blank = || -> Row { (Line::raw(""), None) };
    let here = app.here().to_string();
    let name = app.branch_names()[app.branch_row()].to_string();
    let name_style = Style::new().add_modifier(Modifier::BOLD);
    let mut out: Vec<Row> = vec![(
        Line::from(vec![
            Span::styled(format!("{:<11}", "Branch"), Style::new().fg(Color::Cyan)),
            Span::styled(name.clone(), name_style),
            Span::styled(
                if name == here {
                    "   ● You are here"
                } else {
                    ""
                },
                Style::new().fg(Color::Green),
            ),
        ]),
        None,
    )];
    // 今いるブランチへ、選んでいるものの変更を取り込む。
    let take = |from: &str| {
        button(
            format!("Take what changed in {from} into {here}…"),
            Color::Green,
            Effect::PreviewMerge {
                into: here.clone(),
                from: from.into(),
            },
        )
    };
    // 今の状態と、最後に編集したとき。
    let health: Vec<Row> = match app.health.get(&name) {
        None => vec![field("State", "looking…".into(), Color::Gray)],
        Some(h) => {
            let some = |v: &[String]| match v {
                [a, b, c, rest @ ..] if !rest.is_empty() => {
                    format!("{a}, {b}, {c} and {} more", rest.len())
                }
                v => v.join(", "),
            };
            let (mark, style) = health_mark(h);
            let text = if h.jobs == 0 {
                "no jobs".to_string()
            } else if h.is_clean() {
                format!("clean: all {} job(s) passed, no change since", h.jobs)
            } else if h.failed.is_empty() {
                format!("{} job(s) to run: {}", h.to_run.len(), some(&h.to_run))
            } else if h.to_run.is_empty() {
                format!("failed: {}", some(&h.failed))
            } else {
                let (bad, n) = (some(&h.failed), h.to_run.len());
                format!("failed: {bad}; {n} more to run")
            };
            let edited = match &h.edited {
                Some((t, f)) => format!("{} ({f})", ago(*t)),
                None => "not since it was made".into(),
            };
            vec![
                field(
                    "State",
                    format!("{mark} {text}"),
                    style.fg.unwrap_or(Color::Reset),
                ),
                field("Edited", edited, Color::Reset),
            ]
        }
    };
    let copy = button(
        "Copy it to try something…".into(),
        Color::Cyan,
        Effect::AskCopy(name.clone()),
    );
    let run = button(
        "Run everything in it (r)".into(),
        Color::Green,
        app.run_all_of(&name),
    );
    let Some(b) = app.branches.iter().find(|b| b.name == name) else {
        out.push(field(
            "",
            "the main work directory; branches are copies of it".into(),
            Color::Reset,
        ));
        out.push(field("Can write", app.main_writers.long(), Color::Reset));
        out.push(field(
            "",
            "They can accept merges. To change who: chmod / chgrp this work directory and .fm in it."
                .into(),
            Color::Gray,
        ));
        out.extend(health);
        out.push(blank());
        if here != MAIN {
            out.push(button(
                "Go to main (Enter)".into(),
                Color::Cyan,
                Effect::SwitchBranch(MAIN.into()),
            ));
            out.push(take(MAIN));
        } else if app.branches.is_empty() {
            let how =
                "No branches yet. Make one for a part of the flow, or copy main to try something.";
            out.push((Line::raw(how), None));
        } else {
            let how = "Select a branch on the left to see it, open it or merge it.";
            out.push((Line::raw(how), None));
        }
        if here == MAIN {
            out.push(blank());
            out.push(button(
                "Make a branch for a part of the flow…".into(),
                Color::Cyan,
                Effect::ChooseScope,
            ));
        }
        out.push(run);
        out.push(copy);
        return out;
    };
    out.push(field("Made by", b.owner.clone(), Color::Reset));
    out.push(field("Can write", b.writers.long(), Color::Reset));
    // 権限は fm では変えない。どこを変えればよいかだけを示す。
    out.push(field(
        "",
        format!("To change who: chmod / chgrp -R .fm/branches/{name}"),
        Color::Gray,
    ));
    out.push(field(
        "Scope",
        format!("{}   (the jobs that run in it)", b.scope),
        Color::Reset,
    ));
    let copied = b.copied_from.as_ref();
    let copied = copied.map_or(String::new(), |f| format!(", as a copy of {f}"));
    let created = format!("{}{copied}", ago(b.created_ms));
    out.push(field("Created", created, Color::Reset));
    out.extend(health);
    out.push(blank());
    let (word, color) = merge_word(b.status);
    let merge = match (b.status, b.asked_ms) {
        (Status::None, _) => "not requested yet".to_string(),
        (_, Some(t)) => format!("{word} (asked {})", ago(t)),
        _ => word.to_string(),
    };
    out.push(field("Merge", merge, color));
    if b.status != Status::None && !b.message.is_empty() {
        out.push(field("Message", b.message.clone(), Color::Reset));
    }
    out.push(blank());
    if b.changes.is_empty() {
        out.push((Line::raw("Nothing in it differs from main."), None));
    } else {
        let title = format!("Changed files ({})", b.changes.len());
        let how = "  click one to see the difference from main";
        let line = Line::from(vec![
            Span::styled(title, head),
            Span::styled(how, Style::new().fg(Color::Gray)),
        ]);
        out.push((line, None));
    }
    for c in &b.changes {
        let kind = match c.kind {
            ChangeKind::Added => "added  ",
            ChangeKind::Modified => "changed",
            ChangeKind::Deleted => "deleted",
        };
        let mut spans = vec![
            Span::raw(format!("  {kind}  ")),
            Span::styled(
                c.path.clone(),
                Style::new().add_modifier(Modifier::UNDERLINED),
            ),
        ];
        if c.conflict {
            let note = "  (main changed it too)";
            spans.push(Span::styled(note, Style::new().fg(Color::Red)));
        }
        if c.outside_scope {
            let note = "  (outside the scope)";
            spans.push(Span::styled(note, Style::new().fg(Color::Yellow)));
        }
        let diff = Open::Diff {
            branch: name.clone(),
            file: c.path.clone(),
        };
        out.push((Line::from(spans), Some(Effect::Open(diff))));
    }
    out.push(blank());
    let merge_into_main = |text: &str| {
        button(
            text.into(),
            Color::Green,
            Effect::PreviewMerge {
                into: MAIN.into(),
                from: name.clone(),
            },
        )
    };
    let rename = button(
        "Rename it…".into(),
        Color::Cyan,
        Effect::AskRename(name.clone()),
    );
    let differs = !b.changes.is_empty();
    if name == here {
        out.push(run);
        if differs && app.main_writable {
            out.push(merge_into_main("Merge it into main…"));
        }
        if differs && b.status != Status::Pending {
            out.push(button(
                "Ask main to merge this branch".into(),
                Color::Green,
                Effect::MergeRequest,
            ));
        }
        out.push(copy);
        out.push(rename);
        return out;
    }
    out.push(button(
        "Open this branch (Enter)".into(),
        Color::Cyan,
        Effect::SwitchBranch(name.clone()),
    ));
    out.push(run);
    out.push(copy);
    out.push(rename);
    if here != MAIN {
        out.push(take(&name));
        return out;
    }
    // 依頼は連絡のためのもので、なくても取り込める。
    if differs {
        out.push(merge_into_main(if b.status == Status::Pending {
            "Accept: merge it into main…"
        } else {
            "Merge it into main…"
        }));
    }
    if b.status == Status::Pending {
        out.push(button(
            "Reject the request".into(),
            Color::Red,
            Effect::MergeReject(name.clone()),
        ));
    }
    out
}

pub(super) fn target_lines(app: &App, name: &str) -> Vec<Row> {
    let head = |s: &str| {
        Line::styled(
            s.to_string(),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )
    };
    let dim = |s: String| Line::styled(s, Style::new().fg(Color::DarkGray));
    let Some(t) = app.targets.get(name) else {
        return namespace_lines(app, name)
            .into_iter()
            .map(|l| (l, None))
            .collect();
    };
    let link = Style::new().add_modifier(Modifier::UNDERLINED);
    let mut out: Vec<Row> = Vec::new();
    let kind = match (t.kind == fm_graph::Kind::Managed, &t.template) {
        (true, _) => "ManagedTarget".to_string(),
        (false, Some(tp)) => format!("Target (instance of Template {tp})"),
        (false, None) => "Target".to_string(),
    };
    out.push((Line::raw(kind), None));
    out.push((last_run_line(app, name), None));
    if let Some(r) = app.outdated_reason(name) {
        out.push((
            Line::styled(
                format!("will run next time: {r}"),
                Style::new().fg(Color::Magenta),
            ),
            None,
        ));
    }
    if let Some(l) = &t.location {
        out.push((
            Line::from(vec![
                Span::styled("defined at ", Style::new().fg(Color::DarkGray)),
                Span::styled(l.to_string(), link),
                Span::styled("  (e: edit)", Style::new().fg(Color::DarkGray)),
            ]),
            app.definition().map(super::app::Effect::Open),
        ));
    }
    if t.priority != 0 || t.pool.is_some() {
        out.push((
            dim(format!(
                "priority {}{}",
                t.priority,
                t.pool
                    .as_ref()
                    .map(|p| format!(", pool {p}"))
                    .unwrap_or_default()
            )),
            None,
        ));
    }
    let mut section = |title: &str, items: Vec<Row>| {
        if !items.is_empty() {
            out.push((Line::raw(""), None));
            out.push((head(title), None));
            out.extend(items);
        }
    };
    let plain = |items: &[String]| -> Vec<Row> {
        items
            .iter()
            .map(|i| (Line::raw(format!("  {i}")), None))
            .collect()
    };
    // ファイルの行: 名前と、下線つきのパス。クリックで開く。
    let files = |items: &[(String, String)], open: fn(String) -> Open| -> Vec<Row> {
        items
            .iter()
            .map(|(n, p)| {
                (
                    Line::from(vec![
                        Span::raw(format!("  {n} = ")),
                        Span::styled(p.clone(), link),
                    ]),
                    Some(super::app::Effect::Open(open(p.clone()))),
                )
            })
            .collect()
    };
    section("Depends on", plain(&t.deps));
    let edit = |file| Open::Edit { file, line: None };
    let view = |file| Open::View { file };
    section("Input (click: $EDITOR)", files(&t.inputs, edit));
    section("Output (click: $PAGER)", files(&t.outputs, view));
    section(
        "Env",
        plain(
            &t.env
                .iter()
                .map(|(k, v)| format!("{k} = {v}"))
                .collect::<Vec<_>>(),
        ),
    );
    section("Run", plain(&t.run));
    if !t.candidates.is_empty() {
        section("Candidates", plain(&t.candidates));
    }
    out
}

/// 名前に共通する先頭の階層(`chip.`)。各名前の最後の段は残す。
fn common_prefix(names: &[&str]) -> String {
    let split: Vec<Vec<&str>> = names.iter().map(|n| n.split('.').collect()).collect();
    let Some(first) = split.first() else {
        return String::new();
    };
    let mut n = 0;
    'outer: while n + 1 < first.len() {
        for s in &split {
            if s.len() <= n + 1 || s[n] != first[n] {
                break 'outer;
            }
        }
        n += 1;
    }
    if n == 0 {
        String::new()
    } else {
        format!("{}.", first[..n].join("."))
    }
}

/// 幅に収まらなければ先頭側を「…」で省く(名前は末尾ほど具体的なので末尾を残す)。
fn fit_tail(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n > w {
        let tail: String = s.chars().skip(n + 1 - w.max(1)).collect();
        format!("…{tail}")
    } else {
        format!("{s:<w$}")
    }
}

/// 幅に収まらなければ末尾側を「…」で省く。
fn fit_head(s: &str, w: usize) -> String {
    if s.chars().count() > w {
        let mut t: String = s.chars().take(w.saturating_sub(1)).collect();
        t.push('…');
        t
    } else {
        format!("{s:<w$}")
    }
}

/// Params タブ: 罫線つきの表(種類・名前・値・定義の場所)。
///
/// 名前に共通する先頭の階層は見出しにまとめ、入りきらない名前は先頭側を省く。
/// 表の下には、選んでいる行を省略せずに出す。編集中の値は入力欄になる。
fn draw_params(f: &mut Frame<'_>, app: &App, area: Rect, focused: bool) {
    use fm_lang::params::ParamKind;
    let visible = app.visible_params();
    if visible.is_empty() {
        let text = if app.params.is_empty() {
            "no values to edit"
        } else {
            "nothing here is used by the selected job (a: show all)"
        };
        f.render_widget(
            Paragraph::new(Line::styled(text, Style::new().fg(Color::DarkGray))),
            area,
        );
        return;
    }
    let labels: Vec<&str> = visible
        .iter()
        .map(|&i| app.params[i].label.as_str())
        .collect();
    let prefix = common_prefix(&labels);
    let short = |l: &str| l.strip_prefix(prefix.as_str()).unwrap_or(l).to_string();
    let width = usize::from(area.width);
    let kind_w = 7;
    // 値の型(書ける値の範囲)。定義の場所は出さない(この表で編集できるので)。
    let loc = |p: &fm_lang::params::Param| p.ty.to_string();
    let name_head = if prefix.is_empty() {
        "name".to_string()
    } else {
        format!("name ({prefix}…)")
    };
    // 型と名前は(上限まで)省略せずに出し、値の列に残りを使う。
    let loc_w = visible
        .iter()
        .map(|&i| loc(&app.params[i]).chars().count())
        .max()
        .unwrap_or(10)
        .max(10)
        .min(width / 4);
    let name_w = labels
        .iter()
        .map(|l| short(l).chars().count())
        .chain(std::iter::once(name_head.chars().count()))
        .max()
        .unwrap_or(4)
        .min(width / 3);
    // 先頭の空白 1 と区切り " │ " 3 つぶんを除いた残り。
    let value_w = width.saturating_sub(kind_w + name_w + loc_w + 10).max(5);
    let sep = Span::styled(" │ ", Style::new().fg(Color::DarkGray));
    let head_style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!(" {}", fit_head("kind", kind_w)), head_style),
            sep.clone(),
            Span::styled(fit_head(&name_head, name_w), head_style),
            sep.clone(),
            Span::styled(fit_head("value", value_w), head_style),
            sep.clone(),
            Span::styled(fit_head("type", loc_w), head_style),
        ]),
        Line::styled(
            format!(
                "{}┼{}┼{}┼{}",
                "─".repeat(kind_w + 2),
                "─".repeat(name_w + 2),
                "─".repeat(value_w + 2),
                "─".repeat(loc_w + 1)
            ),
            Style::new().fg(Color::DarkGray),
        ),
    ];
    let mut cursor = None;
    // 見出し 2 行と、下の 1 行(選んでいる行の全文)を除いた行数。
    let rows = usize::from(area.height).saturating_sub(3);
    for (pos, &i) in visible.iter().enumerate().skip(app.param_scroll).take(rows) {
        let p = &app.params[i];
        let (tag, color) = match p.kind {
            ParamKind::Variable => ("var", Color::Blue),
            ParamKind::Default => ("default", Color::Magenta),
            ParamKind::Argument => ("arg", Color::Green),
        };
        let selected = pos == app.param_selected;
        let editing = selected && app.editing.is_some();
        let mut row_style = Style::new();
        if selected && focused && !editing {
            row_style = row_style.add_modifier(Modifier::REVERSED);
        }
        let value_cell = if editing {
            // 編集中は、入りきらなければ末尾(カーソル側)を見せる。
            let v = app.editing.clone().unwrap_or_default();
            let shown = fit_tail(&v, value_w.saturating_sub(1));
            let col = 1 + kind_w + 3 + name_w + 3 + shown.trim_end().chars().count();
            cursor = Some((
                area.x
                    + u16::try_from(col)
                        .unwrap_or(0)
                        .min(area.width.saturating_sub(1)),
                area.y + u16::try_from(2 + pos - app.param_scroll).unwrap_or(0),
            ));
            Span::styled(
                format!("{shown:<value_w$}"),
                Style::new().fg(Color::Black).bg(Color::White),
            )
        } else {
            match app.missing_for(&p.label) {
                Some(_) => Span::styled(
                    fit_head(&format!("! {}", p.value), value_w),
                    row_style.fg(Color::Yellow),
                ),
                None => Span::styled(fit_head(&p.value, value_w), row_style),
            }
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {}", fit_head(tag, kind_w)),
                Style::new().fg(color),
            ),
            sep.clone(),
            Span::styled(fit_tail(&short(&p.label), name_w), row_style),
            sep.clone(),
            value_cell,
            sep.clone(),
            Span::styled(fit_head(&loc(p), loc_w), Style::new().fg(Color::DarkGray)),
        ]));
    }
    f.render_widget(Paragraph::new(lines), area);
    // 選んでいる行を省略せずに出す。
    if let Some(p) = visible.get(app.param_selected).map(|&i| &app.params[i])
        && area.height > 3
    {
        let dim = Style::new().fg(Color::DarkGray);
        let full = match (&app.editing, p.ty.choices()) {
            // enum の編集中は、候補を出す(Tab で切り替える)。
            (Some(buf), Some(choices)) => {
                let mut spans = vec![Span::styled(" Tab:", dim)];
                for c in choices {
                    let style = if c == buf {
                        Style::new().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::new()
                    };
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(c.clone(), style));
                }
                spans.push(Span::styled("   Enter to set, Esc to cancel", dim));
                Line::from(spans)
            }
            (Some(_), None) => Line::styled(
                format!(" {}: {}   Enter to set, Esc to cancel", p.label, p.ty),
                dim,
            ),
            (None, _) => Line::from(vec![
                Span::styled(
                    format!(" {}", p.label),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(": {}", p.ty), dim),
                Span::raw(format!(" = {}", p.value)),
                match app.missing_for(&p.label) {
                    Some(path) => Span::styled(
                        format!("   ! {path} does not exist, and no job makes it"),
                        Style::new().fg(Color::Yellow),
                    ),
                    None => Span::styled("   click or Enter to edit", dim),
                },
            ]),
        };
        let r = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
        f.render_widget(Paragraph::new(full).wrap(Wrap { trim: false }), r);
    }
    if let Some(pos) = cursor {
        f.set_cursor_position(pos);
    }
}

/// namespace を選んだとき: その中の変数と、配下のジョブ。
fn namespace_lines(app: &App, name: &str) -> Vec<Line<'static>> {
    let head = |s: &str| {
        Line::styled(
            s.to_string(),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )
    };
    let dim = |s: String| Line::styled(s, Style::new().fg(Color::DarkGray));
    if name.is_empty() {
        return vec![dim("select a job".into())];
    }
    let prefix = format!("{name}.");
    let mut out = vec![Line::raw(format!("Namespace {name}"))];
    let vars: Vec<String> = app
        .vars
        .iter()
        .filter_map(|(n, v)| {
            let rest = n.strip_prefix(&prefix)?;
            (!rest.contains('.')).then(|| format!("{rest} = {v}"))
        })
        .collect();
    if !vars.is_empty() {
        out.push(Line::raw(""));
        out.push(head("Variables"));
        out.extend(vars.into_iter().map(|v| Line::raw(format!("  {v}"))));
    }
    let jobs: Vec<String> = app
        .infos
        .iter()
        .filter(|i| i.name.starts_with(&prefix) && i.has_run)
        .map(|i| {
            let s = app.status_of(&i.name);
            format!(
                "{:<12} {}",
                super::super::commands::util::status_word(s),
                &i.name[prefix.len()..]
            )
        })
        .collect();
    if !jobs.is_empty() {
        out.push(Line::raw(""));
        out.push(head("Jobs"));
        out.extend(jobs.into_iter().map(|j| Line::raw(format!("  {j}"))));
    }
    out
}

fn draw_bar(f: &mut Frame<'_>, app: &App, area: Rect) {
    let state = if app.running {
        Span::styled(" ● running ", Style::new().fg(Color::Blue))
    } else if app.live {
        Span::styled(" ● session ", Style::new().fg(Color::Blue))
    } else {
        Span::styled(" idle      ", Style::new().fg(Color::DarkGray))
    };
    let mut spans = vec![state];
    for b in Button::BAR {
        let style = Style::new().bg(Color::DarkGray).fg(Color::White);
        spans.push(Span::styled(
            format!(" {} ({}) ", b.label(), b.key()),
            style,
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        format!(" {}", app.message.shown()),
        Style::new().fg(Color::Gray),
    ));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 実行の確認の窓: 何が動くか(報告)・設定・押すところの 3 つに分ける。
/// 描画とクリックの判定で同じものを使う。
pub struct ConfirmLayout {
    pub area: Rect,
    pub lines: Vec<Line<'static>>,
    pub title: String,
    pub minus: Rect,
    pub plus: Rect,
    pub run: Rect,
    pub cancel: Rect,
}

/// 窓に出すまとまりの数の上限(超えた分は「… ほか」にまとめる)。
const CONFIRM_GROUPS: usize = 6;
const CONFIRM_REASONS: usize = 3;

/// 動くジョブを namespace ごとにまとめた行(`chip  4 of 6: alu, fpu, …`)。
fn confirm_groups(app: &App, c: &super::app::Confirm, width: usize) -> Vec<String> {
    let ns_of = |n: &str| {
        n.rsplit_once('.')
            .map_or(String::new(), |(p, _)| p.to_string())
    };
    let mut groups: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for n in c.changed.keys() {
        let leaf = n
            .rsplit_once('.')
            .map_or(n.as_str(), |(_, l)| l)
            .to_string();
        groups.entry(ns_of(n)).or_default().push(leaf);
    }
    let total = |ns: &str| {
        app.infos
            .iter()
            .filter(|i| i.has_run && ns_of(&i.name) == ns)
            .count()
    };
    let name_w = groups
        .keys()
        .map(|k| k.chars().count().max(5))
        .max()
        .unwrap_or(5);
    let mut out: Vec<String> = groups
        .iter()
        .take(CONFIRM_GROUPS)
        .map(|(ns, jobs)| {
            let label = if ns.is_empty() { "(top)" } else { ns.as_str() };
            let all = total(ns);
            let count = if jobs.len() >= all {
                format!("all {}", jobs.len())
            } else {
                format!("{} of {all}", jobs.len())
            };
            let line = format!("  {label:<name_w$}  {count}: {}", jobs.join(", "));
            fit_head(&line, width).trim_end().to_string()
        })
        .collect();
    if groups.len() > CONFIRM_GROUPS {
        let rest: usize = groups.values().skip(CONFIRM_GROUPS).map(Vec::len).sum();
        out.push(format!(
            "  … {} more namespace(s), {rest} job(s)",
            groups.len() - CONFIRM_GROUPS
        ));
    }
    out
}

pub fn confirm_layout(app: &App) -> Option<ConfirmLayout> {
    let c = app.confirm.as_ref()?;
    let screen = Rect::new(0, 0, app.size.0, app.size.1);
    let w = 74.min(screen.width);
    // 枠と、左右 1 文字の余白を除いた幅。
    let inner_w = usize::from(w.saturating_sub(4));
    let head =
        |s: String| Line::styled(s, Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines: Vec<Line<'static>> = Vec::new();

    // 1. 何が動くか(報告)
    let mut summary = format!("Will run {} job(s)", c.will_run);
    if c.up_to_date > 0 {
        summary.push_str(&format!(" · {} up to date (skipped)", c.up_to_date));
    }
    if c.estimate_ms > 0 {
        summary.push_str(&format!(
            " · about {}",
            crate::commands::util::duration(c.estimate_ms)
        ));
    }
    lines.push(head(summary));
    if let Some(b) = &c.branch {
        let text = format!(
            "! This is another branch: you are in {}. {b} opens and runs there.",
            app.here()
        );
        for t in wrap_words(&text, inner_w) {
            lines.push(Line::styled(t, Style::new().fg(Color::Yellow)));
        }
    }
    // 頼んだものだけでなく、依存元もまとめて確かめて動かす。
    if !c.request.targets.is_empty() {
        lines.push(Line::styled("  including everything they depend on", dim));
    }
    for g in confirm_groups(app, c, inner_w) {
        lines.push(Line::raw(g));
    }
    // 動く元になった変更(上流が動くから、というものは除く)。
    let causes: Vec<String> = c
        .changed
        .iter()
        .filter(|(_, r)| !r.starts_with("dependency "))
        .map(|(n, r)| format!("  {n}: {r}"))
        .collect();
    if !causes.is_empty() {
        lines.push(Line::raw(""));
        lines.push(head("Because".into()));
        for cause in causes.iter().take(CONFIRM_REASONS) {
            lines.push(Line::styled(
                fit_head(cause, inner_w).trim_end().to_string(),
                dim,
            ));
        }
        if causes.len() > CONFIRM_REASONS {
            lines.push(Line::styled(
                format!("  … and {} more", causes.len() - CONFIRM_REASONS),
                dim,
            ));
        }
    }

    // 2. 設定
    lines.push(Line::raw(""));
    lines.push(head("Setting".into()));
    let label = "  Jobs at a time  ";
    let button = press(Color::White);
    let value = format!(" {:>3} ", app.run_jobs);
    let setting_row = lines.len();
    lines.push(Line::from(vec![
        Span::raw(label),
        Span::styled("[-]", button),
        Span::styled(value.clone(), Style::new().add_modifier(Modifier::BOLD)),
        Span::styled("[+]", button),
        Span::styled("   -j; kept until you close the TUI", dim),
    ]));
    // `-j` は 1 つの実行の中の上限なので、ほかにも動かしていれば合計を書く。
    let here = fm_engine::Workspace {
        root: app.root.clone(),
        variant: None,
    };
    let mine = app.run_jobs.min(c.will_run);
    if let Some(t) = fm_engine::load::together(&here, &c.others, mine) {
        let mut text = format!(
            "With your other runs, up to {} at a time: {mine} here, {}.",
            t.total, t.others
        );
        let mut style = Style::new().fg(Color::Gray);
        if t.over {
            text = format!(
                "! {text} This machine has {} CPUs.",
                fm_engine::load::cpus()
            );
            style = Style::new().fg(Color::Yellow);
        }
        for t in wrap_words(&text, inner_w.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {t}"), style));
        }
    }

    // 3. 押すところ
    lines.push(Line::raw(""));
    let run_label = if c.request.force {
        "[Force rerun (y)]"
    } else {
        "[Run (y)]"
    };
    let cancel_label = "[Cancel (Esc)]";
    let buttons_row = lines.len();
    let run_w = run_label.chars().count();
    let cancel_w = cancel_label.chars().count();
    let gap = 3;
    let pad = inner_w.saturating_sub(run_w + gap + cancel_w) / 2;
    lines.push(Line::from(vec![
        Span::raw(" ".repeat(pad)),
        Span::styled(run_label, press(Color::Green)),
        Span::raw(" ".repeat(gap)),
        Span::styled(cancel_label, button),
    ]));

    let h = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(screen.height);
    let area = Rect::new(
        screen.x + (screen.width - w) / 2,
        screen.y + (screen.height - h) / 2,
        w,
        h,
    );
    let at = |row: usize, col: usize, width: usize| {
        Rect::new(
            area.x + 2 + u16::try_from(col).unwrap_or(0),
            area.y + 1 + u16::try_from(row).unwrap_or(0),
            u16::try_from(width).unwrap_or(0),
            1,
        )
    };
    let lw = label.chars().count();
    let target = if c.request.targets.is_empty() {
        "all targets".to_string()
    } else {
        let t = &c.request.targets;
        let all = t.join(", ");
        // 題に入りきらなければ、先頭のいくつかと数にする。
        if t.len() == 1 || all.chars().count() + 20 <= inner_w {
            all
        } else {
            format!("{} and {} more", t[0], t.len() - 1)
        }
    };
    let verb = if c.request.force {
        "Force rerun"
    } else {
        "Run"
    };
    Some(ConfirmLayout {
        area,
        title: match (&c.branch, app.branch_names().len() > 1) {
            // ブランチがあるときは、どこで動かすのかをいつも書く。
            (Some(b), _) => format!(" {verb} {target} in {b}? "),
            (None, true) => format!(" {verb} {target} in {}? ", app.here()),
            (None, false) => format!(" {verb} {target}? "),
        },
        minus: at(setting_row, lw, 3),
        plus: at(setting_row, lw + 3 + value.chars().count(), 3),
        run: at(buttons_row, pad, run_w),
        cancel: at(buttons_row, pad + run_w + gap, cancel_w),
        lines,
    })
}

/// 読み直すとジョブが一覧から消えるときの、確認の窓。描画とクリックの判定で同じものを使う。
pub struct ReloadLayout {
    pub area: Rect,
    pub lines: Vec<Line<'static>>,
    pub yes: Rect,
    pub cancel: Rect,
}

const RELOAD_YES: &str = "[Reload (y)]";

pub fn reload_layout(app: &App) -> Option<ReloadLayout> {
    const LIST: usize = 8;
    let r = app.reload.as_ref()?;
    let w = 74.min(app.size.0);
    let inner = usize::from(w.saturating_sub(4)).max(1);
    let gray = Style::new().fg(Color::Gray);
    let mut lines = vec![
        Line::styled(
            format!(
                "{} job(s) will leave the list, with their history:",
                r.gone.len()
            ),
            press(Color::Yellow),
        ),
        Line::raw(""),
    ];
    for g in r.gone.iter().take(LIST) {
        let when = app.ran(g).map_or(String::new(), |(t, _)| {
            let now = fm_engine::hash::now_ms();
            format!("   last ran {}", crate::commands::util::ago(t, now))
        });
        lines.push(Line::raw(
            fit_head(&format!("  {g}{when}"), inner)
                .trim_end()
                .to_string(),
        ));
    }
    if r.gone.len() > LIST {
        lines.push(Line::raw(format!("  … and {} more", r.gone.len() - LIST)));
    }
    lines.push(Line::raw(""));
    let first = r.gone.first().map_or("JOB", String::as_str);
    let why = format!(
        "The Flowfile no longer has them. Nothing is deleted: `fm log {first}` still shows the log."
    );
    for t in wrap_words(&why, inner) {
        lines.push(Line::styled(t, gray));
    }
    lines.push(Line::raw(""));
    let h = u16::try_from(lines.len() + 3)
        .unwrap_or(u16::MAX)
        .min(app.size.1);
    let area = Rect::new((app.size.0 - w) / 2, (app.size.1 - h) / 2, w, h);
    let len = |s: &str| u16::try_from(s.len()).unwrap_or(0);
    let y = area.y + h.saturating_sub(2);
    let yes = Rect::new(area.x + 2, y, len(RELOAD_YES), 1);
    let cancel = Rect::new(yes.x + yes.width + 2, y, len(COPY_CANCEL), 1);
    lines.push(Line::from(vec![
        Span::styled(RELOAD_YES, press(Color::Green)),
        Span::raw("  "),
        Span::styled(COPY_CANCEL, press(Color::White)),
    ]));
    Some(ReloadLayout {
        area,
        lines,
        yes,
        cancel,
    })
}

fn draw_reload(f: &mut Frame<'_>, app: &App) {
    let Some(l) = reload_layout(app) else {
        return;
    };
    f.render_widget(Clear, l.area);
    let blk = block(" Reload? ".into(), true).padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(Paragraph::new(l.lines).block(blk), l.area);
}

/// 複製の名前を聞く窓。描画とクリックの判定で同じものを使う。
pub struct CopyLayout {
    pub area: Rect,
    pub yes: Rect,
    pub cancel: Rect,
}

const COPY_CANCEL: &str = "[Cancel (Esc)]";

fn copy_yes(what: &Naming) -> &'static str {
    match what {
        Naming::Rename => "[Rename (Enter)]",
        _ => "[Make (Enter)]",
    }
}

pub fn copy_layout(app: &App) -> Option<CopyLayout> {
    let c = app.copy.as_ref()?;
    // 範囲を決めて作るときは、選び直し方の 1 行が増える。
    let create = matches!(c.what, Naming::Create(_));
    let lines = if create { 8 } else { 7 };
    let (w, h) = (60.min(app.size.0), lines.min(app.size.1));
    let area = Rect::new((app.size.0 - w) / 2, (app.size.1 - h) / 2, w, h);
    let len = |s: &str| u16::try_from(s.len()).unwrap_or(0);
    let y = area.y + h.saturating_sub(2);
    let yes = Rect::new(area.x + 2, y, len(copy_yes(&c.what)), 1);
    let cancel = Rect::new(yes.x + yes.width + 2, y, len(COPY_CANCEL), 1);
    Some(CopyLayout { area, yes, cancel })
}

fn draw_copy(f: &mut Frame<'_>, app: &App) {
    let (Some(c), Some(l)) = (&app.copy, copy_layout(app)) else {
        return;
    };
    let dim = Style::new().fg(Color::Gray);
    let (title, about) = match &c.what {
        Naming::Create(s) => (
            " Make a branch ".to_string(),
            format!("Works on: {}", s.join(", ")),
        ),
        Naming::Rename => (
            format!(" Rename {} ", c.from),
            "Its files, results and merge request stay as they are.".into(),
        ),
        Naming::Copy => (
            format!(" Copy {} ", c.from),
            format!("{} stays as it is.", c.from),
        ),
    };
    let width = usize::from(l.area.width.saturating_sub(4));
    let mut lines = vec![
        Line::from(vec![
            Span::raw("Name  "),
            Span::styled(format!("{}▏", c.name), press(Color::Yellow)),
        ]),
        Line::styled("      a-z, 0-9, _ and - only", dim),
        Line::styled(fit_head(&about, width).trim_end().to_string(), dim),
    ];
    if matches!(c.what, Naming::Create(_)) {
        let how = "To change that: Esc, select other jobs, then B again";
        lines.push(Line::styled(how, dim));
    }
    lines.extend([
        Line::raw(""),
        Line::from(vec![
            Span::styled(copy_yes(&c.what), press(Color::Green)),
            Span::raw("  "),
            Span::styled(COPY_CANCEL, press(Color::White)),
        ]),
    ]);
    f.render_widget(Clear, l.area);
    let blk = block(title, true).padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(Paragraph::new(lines).block(blk), l.area);
}

/// マージの確認の窓。描画とクリックの判定で同じものを使う。
pub struct MergeLayout {
    pub area: Rect,
    pub lines: Vec<Line<'static>>,
    pub title: String,
    pub choices: Vec<(Rect, fm_engine::merge::OnConflict)>,
    pub cancel: Rect,
}

pub fn merge_layout(app: &App) -> Option<MergeLayout> {
    use fm_engine::merge::ChangeKind;
    let m = app.merge.as_ref()?;
    let (into, from) = (&m.into, &m.from);
    let screen = Rect::new(0, 0, app.size.0, app.size.1);
    let w = 74.min(screen.width);
    let inner_w = usize::from(w.saturating_sub(4));
    let fit = |s: String| fit_head(&s, inner_w).trim_end().to_string();
    let bad = Style::new().fg(Color::Red);
    let mut lines = vec![
        Line::styled(
            fit(format!("{into} will change. {from} stays as it is.")),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
    ];
    let conflicts = m.conflicts();
    // 枠・見出し・押すところなどを除いて、入るだけ並べる。両方で変わったものを先に。
    let room = usize::from(screen.height).saturating_sub(if conflicts > 0 { 11 } else { 7 });
    let mut changes: Vec<_> = m.changes.iter().collect();
    changes.sort_by_key(|c| !c.conflict);
    let shown = if changes.len() > room {
        room.saturating_sub(1)
    } else {
        changes.len()
    };
    for c in &changes[..shown] {
        let sign = match c.kind {
            ChangeKind::Added => "+ new    ",
            ChangeKind::Modified => "~ changed",
            ChangeKind::Deleted => "- deleted",
        };
        let note = if c.conflict {
            "  (edited on both sides)".to_string()
        } else if c.rebuilt {
            format!("  ({into} keeps its own)")
        } else if c.outside_scope {
            "  (not declared by its jobs)".into()
        } else {
            String::new()
        };
        let text = fit(format!("  {sign}  {}{note}", c.path));
        lines.push(if c.conflict {
            Line::styled(text, bad)
        } else {
            Line::raw(text)
        });
    }
    if shown < changes.len() {
        lines.push(Line::raw(format!("  … and {} more", changes.len() - shown)));
    }
    if conflicts > 0 {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            fit(format!(
                "{conflicts} file(s) were edited on both sides. For those:"
            )),
            bad,
        ));
        lines.push(Line::raw(fit(format!("  theirs = {from}'s version"))));
        if m.choices().len() > 1 {
            lines.push(Line::raw(fit(format!("  its own = {into}'s version"))));
        }
    }
    lines.push(Line::raw(""));
    let h = u16::try_from(lines.len() + 3)
        .unwrap_or(u16::MAX)
        .min(screen.height);
    let area = Rect::new((screen.width - w) / 2, (screen.height - h) / 2, w, h);
    let y = area.y + u16::try_from(lines.len()).unwrap_or(0) + 1;
    let cancel = "[Cancel (Esc)]";
    let len = |s: &str| u16::try_from(s.chars().count()).unwrap_or(0);
    let gap = 2;
    let all: u16 = m.choices().iter().map(|c| len(c.0) + gap).sum::<u16>() + len(cancel);
    let mut x = area.x + 2 + w.saturating_sub(4).saturating_sub(all) / 2;
    let mut spans = vec![Span::raw(" ".repeat(usize::from(x - area.x - 2)))];
    let mut choices = Vec::new();
    let go = press(Color::Green);
    for (label, _, on) in m.choices() {
        choices.push((Rect::new(x, y, len(label), 1), on));
        spans.push(Span::styled(label, go));
        spans.push(Span::raw(" ".repeat(usize::from(gap))));
        x += len(label) + gap;
    }
    spans.push(Span::styled(cancel, press(Color::White)));
    lines.push(Line::from(spans));
    Some(MergeLayout {
        area,
        title: format!(" Merge {from} into {into}? "),
        choices,
        cancel: Rect::new(x, y, len(cancel), 1),
        lines,
    })
}

fn draw_merge(f: &mut Frame<'_>, app: &App) {
    let Some(l) = merge_layout(app) else {
        return;
    };
    f.render_widget(Clear, l.area);
    let blk = block(l.title, true).padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(Paragraph::new(l.lines).block(blk), l.area);
}

fn draw_confirm(f: &mut Frame<'_>, app: &App) {
    let Some(l) = confirm_layout(app) else {
        return;
    };
    f.render_widget(Clear, l.area);
    let blk = block(l.title, true).padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(Paragraph::new(l.lines).block(blk), l.area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_engine::TargetInfo;
    use fm_engine::session::RunRequest;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn start_times_are_shown_like_ls() {
        // 2026-11-21 13:22:45 UTC
        let t: u64 = 1_795_267_365_000;
        let hour = 3_600_000;
        let day = 24 * hour;
        assert_eq!(when(t, t + hour, 0), "13:22:45");
        // 日本時間(+9 時間)
        assert_eq!(when(t, t + hour, 9 * 3600), "22:22:45");
        assert_eq!(when(t, t + 2 * day, 0), "Nov 21");
        assert_eq!(when(t, t + 200 * day, 0), "Nov 2026");
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(11_016), (2000, 2, 29));
    }

    #[test]
    fn wrapping_counts_wide_characters() {
        let rows = wrap(Line::raw("echo 合成が終わりました done"), 12);
        let texts: Vec<String> = rows.iter().map(ToString::to_string).collect();
        assert!(rows.iter().all(|l| l.width() <= 12), "{texts:?}");
        assert_eq!(
            texts.concat().replace("    ", ""),
            "echo 合成が終わりました done"
        );
        assert!(texts[1].starts_with("    "), "{texts:?}");
    }

    #[test]
    fn notices_are_wrapped_at_spaces_and_never_cut() {
        let text = "the flow changed since the last `fm build` (Flowfile was modified)";
        let rows = wrap_words(text, 20);
        assert_eq!(rows.join(" "), text);
        assert!(rows.iter().all(|r| r.chars().count() <= 20), "{rows:?}");
        // 幅より長い語と、全角の文字。
        assert_eq!(
            wrap_words("a build/lib/x.a", 6),
            ["a", "build/", "lib/x.", "a"]
        );
        assert_eq!(wrap_words("合成終了", 5), ["合成", "終了"]);
        // 枠は中身に合わせて高くなる。
        let mut app = App::new(vec![], 0);
        app.size = (100, 30);
        assert_eq!(areas(&app).notices.height, 3);
        app.notify(Level::Warning, None, text.into());
        assert_eq!(areas(&app).notices.height, 4);
    }

    #[test]
    fn long_names_keep_their_tail() {
        assert_eq!(
            common_prefix(&["chip.cpu.freq", "chip.cpu.alu.module"]),
            "chip.cpu."
        );
        assert_eq!(common_prefix(&["chip.freq", "lib.x"]), "");
        // 最後の段は必ず残す。
        assert_eq!(common_prefix(&["chip.freq"]), "chip.");
        assert_eq!(fit_tail("tools.synth.effort", 10), "…th.effort");
        assert_eq!(fit_tail("abc", 5), "abc  ");
        assert_eq!(fit_head("abcdef", 4), "abc…");
    }

    #[test]
    fn a_group_says_so_and_shows_its_latest_start() {
        let info = |name: &str, order| TargetInfo {
            name: name.into(),
            parent: None,
            deps: Vec::new(),
            order,
            managed: false,
            has_run: true,
        };
        let mut app = App::new(vec![info("g.a", 0), info("g.b", 1), info("alone", 2)], 0);
        app.size = (100, 20);
        // 2 か月前と、3 年ほど前。
        let now = fm_engine::hash::now_ms();
        let day = 86_400_000;
        app.start_ms.insert("g.a".into(), now - 60 * day);
        app.start_ms.insert("g.b".into(), now - 1000 * day);
        app.status.insert("g.a".into(), JobStatus::Ok);
        let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        let row = |k: u16| -> String {
            let y = areas(&app).tree.y + 1 + TREE_HEADER + k;
            let w = areas(&app).tree.width;
            (0..w)
                .map(|x| t.backend().buffer()[(x, y)].symbol())
                .collect()
        };
        assert!(row(0).contains("group (1/2)"), "{}", row(0));
        assert!(row(0).contains(&when(now - 60 * day, now, 0)), "{}", row(0));
        assert!(!row(3).contains("group"), "{}", row(3));
    }

    #[test]
    fn everything_commands_work_on_is_reversed() {
        let info = |name: &str, order| TargetInfo {
            name: name.into(),
            parent: None,
            deps: Vec::new(),
            order,
            managed: false,
            has_run: true,
        };
        let mut app = App::new(vec![info("aaa", 0), info("bbb", 1), info("ccc", 2)], 0);
        app.size = (100, 20);
        app.selected = Some("ccc".into());
        app.status.insert("aaa".into(), JobStatus::Cancelled);
        let look = |app: &App| {
            let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
            t.draw(|f| draw(f, app)).unwrap();
            let buf = t.backend().buffer();
            // 名前の最初の文字: 枠・□・字下げ・状態の記号の右。
            let x = 1 + PICK_W + 4;
            let y = areas(app).tree.y + 1 + TREE_HEADER;
            [0, 1, 2].map(|k| {
                let cell = &buf[(x, y + k)];
                let on = cell.modifier.contains(Modifier::REVERSED);
                assert!(!on || cell.fg == Color::Reset);
                on
            })
        };
        assert_eq!(look(&app), [false, false, true]);
        app.picked = ["aaa".to_string(), "bbb".to_string()].into();
        assert_eq!(look(&app), [true, true, false]);
    }

    #[test]
    fn confirm_shows_run_settings() {
        let mut app = App::new(vec![], 0);
        app.size = (100, 20);
        app.run_jobs = 6;
        app.confirm = Some(super::super::app::Confirm {
            request: RunRequest::default(),
            will_run: 3,
            up_to_date: 2,
            estimate_ms: 1100,
            changed: [
                ("chip.alu", "input src/alu.v changed"),
                ("chip.top", "dependency chip.alu will run"),
                ("stats", "no previous result"),
            ]
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
            ..Default::default()
        });
        let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        let buf = t.backend().buffer();
        let rows: Vec<String> = (0..20)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let text = rows.join("\n");
        for want in [
            "Will run 3 job(s)",
            "Setting",
            "Jobs at a time",
            "Run (y)",
            "Cancel (Esc)",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        assert!(
            rows.iter()
                .any(|r| r.contains("[-]") && r.contains("   6 ")),
            "{text}"
        );
        // ボタンの当たり判定は、描画した文字の位置と一致する。
        let l = confirm_layout(&app).unwrap();
        let at = |r: Rect| -> String {
            (r.x..r.x + r.width)
                .map(|x| buf[(x, r.y)].symbol())
                .collect()
        };
        assert_eq!(at(l.minus), "[-]");
        assert_eq!(at(l.plus), "[+]");
        assert_eq!(at(l.run), "[Run (y)]");
        assert_eq!(at(l.cancel), "[Cancel (Esc)]");
    }

    #[test]
    fn renders_panes_and_buttons() {
        let infos = vec![
            TargetInfo {
                name: "chip.alu".into(),
                parent: None,
                deps: vec![],
                order: 0,
                managed: false,
                has_run: true,
            },
            TargetInfo {
                name: "chip.fpu".into(),
                parent: None,
                deps: vec![],
                order: 1,
                managed: false,
                has_run: true,
            },
        ];
        let mut app = App::new(infos, 0);
        app.size = (130, 20);
        app.status.insert("chip.fpu".into(), JobStatus::Running);
        app.waiting_input.insert("chip.fpu".into());
        app.selected = Some("chip.fpu".into());
        app.output
            .insert("chip.fpu".into(), ["synthesizing".to_string()].into());
        app.partial.insert("chip.fpu".into(), "Password: ".into());
        app.notify(
            Level::Warning,
            Some("chip.fpu".into()),
            "chip.fpu is waiting".into(),
        );
        let mut t = Terminal::new(TestBackend::new(130, 20)).unwrap();
        t.draw(|f| draw(f, &app)).unwrap();
        let text: String = t
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        for want in [
            "jobs",
            "notices (1)",
            "console: chip.fpu",
            "synthesizing",
            "Password:",
            "Run (r)",
            "Quit (q)",
            "Console (c)",
            "⌨",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        // namespace を選ぶと、変数と配下のジョブが出る。
        app.vars.push(("chip.freq".into(), "500".into()));
        let lines: Vec<String> = namespace_lines(&app, "chip")
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.to_string()).collect())
            .collect();
        assert!(lines.contains(&"  freq = 500".to_string()), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("running") && l.ends_with("fpu")),
            "{lines:?}"
        );
        // ボタンの当たり判定は描画と一致する。
        let mut x = 0;
        while x < 130 && button_at(&app, x) != Some(Button::Quit) {
            x += 1;
        }
        let row: String = (0..130)
            .map(|c| {
                t.backend().buffer()[(c, areas(&app).bar.y)]
                    .symbol()
                    .to_string()
            })
            .collect();
        let start = row.char_indices().nth(usize::from(x)).map_or(0, |(i, _)| i);
        assert!(row[start..].starts_with(" Quit (q)"), "{row}");
    }
}
