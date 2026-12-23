//! `fm tui`: ジョブの管理と制御の画面。
//!
//! - 左上: ジョブの階層(状態・開始時刻・所要時間)。配下が全部成功した階層は畳む
//! - 左下: お知らせ(失敗・入力待ち・長い沈黙・子の生成など)。選ぶとそのジョブへ飛ぶ
//! - 右: 選んだジョブの出力 / ジョブへの入力 / 普通のシェル
//! - 下: ボタン(マウスでもキーでも押せる)
//!
//! 実行はセッション(裏で動くエンジン)が行い、TUI はその様子を映して依頼を送るだけ。
//! 実行中は `q` で終了しない(先に止める)。端末が閉じたり SSH が切れたりしても、ジョブは続き、
//! 開き直せば続きから見られる。
//!
//! 構成: すべての入力(キー・マウス・セッションの知らせ・シェルの出力・時刻)を 1 本の
//! 流れにまとめ、`App::update` が状態を変えて Effect を返し、ここで実行してから描く。

mod app;
mod gui;
mod keys;
mod saved;
mod shell;
mod status;
mod view;

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use fm_engine::events::{JobStatus, TargetInfo};
use fm_engine::session::{self, Envelope};
use fm_engine::{RunOptions, StateDb, Workspace, history};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;

use self::app::{About, App, Confirm, Effect, Level, Open};
use self::gui::{Gui, Host};
use crate::commands::{Ctx, report_diags};

const TICK: Duration = Duration::from_millis(250);
/// 知らせを書いている間に描き直す間隔。
const TYPING: Duration = Duration::from_millis(24);
/// ほかの画面での取り込みに気づくために、印のファイル(1 つだけ)を見る間隔。
const LOOK: Duration = Duration::from_secs(2);
/// 起動時に結果を読む過去の実行の数。
const HISTORY_DEPTH: usize = 30;
/// イベントをまとめて処理する上限の時間(出力が大量に流れても描画と操作を止めない)。
const DRAIN_BUDGET: Duration = Duration::from_millis(8);

pub enum AppEvent {
    Term(event::Event),
    Notice(Envelope),
    Connected,
    Disconnected,
    Shell(Vec<u8>),
    ShellExited,
    Planned(Result<Confirm, String>),
    LogLoaded {
        target: String,
        lines: Vec<String>,
    },
    DetailsLoaded(Vec<fm_graph::Target>),
    Message(String),
    /// 裏で行ったことの失敗(お知らせに残す)。
    Problem(String),
    /// 今実行したら動くジョブと理由。
    Checked(Result<app::Checked, String>),
    /// GUI が開いて、つながった。
    GuiOpened(Sender<fm_engine::link::Message>),
    GuiClosed,
    Gui(fm_engine::link::Message),
    MergePreview {
        into: String,
        from: String,
        result: Result<Vec<fm_engine::merge::Change>, String>,
    },
    /// ブランチを複製し終えた。
    Copied {
        name: String,
        result: Result<(), String>,
    },
    /// 本体と各ブランチの今の状態。
    Health(std::collections::BTreeMap<String, fm_engine::health::Health>),
    /// 前に閉じたときのブランチを開く。
    Restore(String),
    Tick,
}

/// 起動のしかた。
pub struct Start<'a> {
    /// ほかの TUI から開かれたとき: 別のブランチに移るなら、ここに名前を書いて終わる。
    pub next: Option<&'a Path>,
    /// 前に閉じたときのブランチには移らない(開くものを指定されたとき)。
    pub stay: bool,
    /// ブランチの一覧を出して始める(一覧から移ってきたとき)。
    pub list: bool,
    /// 開いてすぐに全部動かすなら、同時に動かす数。
    pub run: Option<usize>,
    /// GUI を持っている TUI への接続口。
    pub gui: Option<&'a Path>,
    /// 開いてすぐに知らせること。
    pub note: Option<&'a str>,
}

/// 次に開くブランチと、開いて全部動かすなら同時に動かす数。TUI の間で、1 行ずつの文字で渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Goto {
    name: String,
    run: Option<usize>,
    /// 移った先で、ブランチの一覧を出す(そうでなければ、そこで前に見ていた画面)。
    list: bool,
}

impl Goto {
    fn to_text(&self) -> String {
        let run = self.run.map_or(String::new(), |n| n.to_string());
        let list = if self.list { "list" } else { "" };
        format!("{}\n{run}\n{list}\n", self.name)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let name = lines.next().filter(|n| !n.is_empty())?.to_string();
        Some(Self {
            name,
            run: lines.next().and_then(|n| n.parse().ok()),
            list: lines.next() == Some("list"),
        })
    }
}

/// ほかのブランチの TUI から戻ってきた理由。
enum Ended {
    /// そこ(名前)で終了した。
    Quit(String),
    /// ここに戻ってきた。`Some` なら、全部動かす。
    Back(Option<usize>),
}

/// コマンドで名前を変えたときも、覚えている画面を合わせる。
pub fn renamed(ws: &Workspace, from: &str, to: &str) {
    saved::rename(ws, from, to);
}

/// 本体が読めないとき: 読めるブランチを開く(前に見ていたものを先に)。なければ、理由を出して終わる。
fn open_another(
    ctx: &Ctx<'_>,
    ws: &Workspace,
    last: Option<&str>,
    why: &std::io::Error,
) -> anyhow::Result<ExitCode> {
    use fm_engine::branch;
    let mut names: Vec<String> = branch::list(ws).into_iter().map(|b| b.name).collect();
    names.sort_by_key(|n| Some(n.as_str()) != last);
    let ok = |n: &String| saved::readable(&branch::branch_dir(ws, n)).is_ok();
    if let Some(n) = names.iter().find(|n| ok(n)) {
        let note = format!("main cannot be read ({why}); opened {n} instead");
        return crate::commands::open_tui_in(ctx, n, note);
    }
    let owner = {
        use std::os::unix::fs::MetadataExt as _;
        let dir = std::fs::metadata(&ws.root);
        dir.map_or("its owner".into(), |m| fm_engine::who::user_name(m.uid()))
    };
    crate::error!("cannot read the flow in {}: {why}", ws.root.display());
    let others = match names.len() {
        0 => String::new(),
        n => format!("none of its {n} branch(es) can be read either; "),
    };
    crate::info!("{others}ask {owner} for the permission");
    Ok(ExitCode::FAILURE)
}

pub fn run(ctx: &Ctx<'_>, start: &Start<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let saved = saved::load(&ws);
    let in_main = fm_engine::branch::current(&ws).is_none();
    if in_main && let Err(e) = saved::readable(&ws.root) {
        return open_another(ctx, &ws, saved.last(), &e);
    }
    // 前に閉じたときのブランチから始める。もう開けなければ、本体のまま、そのことを知らせる。
    let mut reopen = None;
    let mut note = start.note.map(String::from);
    if in_main
        && start.next.is_none()
        && !start.stay
        && let Some(name) = saved.last()
    {
        let dir = fm_engine::branch::branch_dir(&ws, name);
        match saved::readable(&dir) {
            Ok(()) => reopen = Some(name.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                note = Some(format!("branch {name} is gone; opened main instead"));
            }
            Err(e) => {
                note = Some(format!(
                    "branch {name} cannot be read ({e}); opened main instead"
                ));
            }
        }
    }
    let graph = match fm_engine::load_or_compile(&ws) {
        Ok((g, _)) => g,
        Err(diags) => {
            report_diags(&diags);
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut app = App::new(Vec::new(), tz_offset());
    apply_graph(&mut app, &ws, &graph);
    load_history(&ws, &mut app);
    app.branch = fm_engine::branch::current(&ws).map(|b| b.name);
    app.branches = load_branches(&ws);
    app.main_writable = fm_engine::who::can_write(&main_of(&ws).root);
    app.main_writers = fm_engine::who::all(&ws)
        .remove(fm_engine::merge::MAIN)
        .unwrap_or_default();
    app.branch_at = app.here().to_string();
    app.root.clone_from(&ws.root);
    if let Some(n) = note {
        app.notify(Level::Warning, None, n);
    }
    app.seen_merge = fm_engine::merge::read_mark(&ws);
    let stale = fm_engine::stale_reasons(&ws, &graph);
    if !stale.is_empty() {
        let text = format!("{}; press R to reload it", stale.join(", "));
        app.set_findings(About::Flowfile, vec![(Level::Warning, None, text)]);
    }

    let (tx, rx) = mpsc::channel::<AppEvent>();
    // 外のプログラム(エディタ・ページャ)に端末を渡している間は、キー入力を読まない。
    let paused = Arc::new(AtomicBool::new(false));
    spawn_input(tx.clone(), Arc::clone(&paused));
    spawn_subscriber(&ws, tx.clone());
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            while tx.send(AppEvent::Tick).is_ok() {
                std::thread::sleep(TICK);
            }
        });
    }

    refresh_branches(&mut app, &ws, &tx);
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
    let size = terminal.size()?;
    app.size = (size.width, size.height);
    saved.restore(&mut app);
    if start.list {
        app.show_left(app::Left::Branches, &mut Vec::new());
    }
    let result = event_loop(
        &mut terminal,
        &mut app,
        &rx,
        &tx,
        &ws,
        &paused,
        start,
        reopen,
    );
    let _ = execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    ratatui::restore();
    let _ = std::io::stdout().flush();
    result?;
    if app.running {
        crate::info!("the run continues in the background; `fm tui` shows it again");
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_arguments)]
fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    rx: &Receiver<AppEvent>,
    tx: &Sender<AppEvent>,
    ws: &Workspace,
    paused: &AtomicBool,
    how: &Start<'_>,
    mut reopen: Option<String>,
) -> anyhow::Result<()> {
    // 動作確認用: FM_TUI_DUMP=path なら、終了時に最後の画面を文字で書き出す。
    let dump = std::env::var_os("FM_TUI_DUMP");
    let mut last_screen = String::new();
    let mut draw = |terminal: &mut ratatui::DefaultTerminal, app: &App| -> anyhow::Result<()> {
        let frame = terminal.draw(|f| view::draw(f, app))?;
        if dump.is_some() {
            let area = frame.buffer.area;
            last_screen.clear();
            for y in 0..area.height {
                for x in 0..area.width {
                    last_screen.push_str(frame.buffer[(x, y)].symbol());
                }
                last_screen.push('\n');
            }
        }
        Ok(())
    };
    draw(terminal, app)?;
    // セッションへの依頼は 1 本の接続で送る(キー入力の順番を保つため)。
    let mut link: Option<std::os::unix::net::UnixStream> = None;
    {
        let mut first = Vec::new();
        app.check_outdated(&mut first);
        if app.jobs_tab() == app::Right::Params {
            first.push(Effect::LoadParams);
        }
        for e in first {
            execute_effect(e, app, tx, ws, &mut link);
        }
        if let Some(jobs) = how.run {
            run_everything(app, tx, ws, &mut link, jobs);
        }
    }
    // 開いた TUI が GUI を持っていれば、そこを通す。
    let through = how.gui.and_then(|p| gui::through(p, tx.clone()));
    let gui = through.unwrap_or_else(|| Gui::Own(Host::new(ws, tx.clone())));
    let opened_as = app.branch.clone();
    let mut looked = Instant::now();
    if let Some(name) = &reopen {
        let _ = tx.send(AppEvent::Restore(name.clone()));
    }
    loop {
        if looked.elapsed() > LOOK {
            looked = Instant::now();
            app.notice_merge(fm_engine::merge::read_mark(ws));
        }
        // 知らせを書いている間は、何も起きなくても描き進める。
        let typing = app.message.is_typing();
        draw(terminal, app)?;
        let first = match rx.recv_timeout(if typing { TYPING } else { TICK * 4 }) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let start = Instant::now();
        let mut effects = app.update(first);
        while start.elapsed() < DRAIN_BUDGET {
            match rx.try_recv() {
                Ok(e) => effects.extend(app.update(e)),
                Err(_) => break,
            }
        }
        let mut done = app.quit;
        let mut closed_in = None;
        for e in effects {
            if e == Effect::OpenGui {
                gui.open(app.here());
                continue;
            }
            let goto = match &e {
                Effect::SwitchBranch(name) => Some((name, None)),
                Effect::RunIn { branch, jobs } => Some((branch, Some(*jobs))),
                _ => None,
            };
            if let Some((name, run)) = goto {
                // 一覧から移ったなら一覧のまま、前の続きを開くなら、そこで見ていた画面にする。
                let goto = Goto {
                    name: name.clone(),
                    run,
                    list: reopen.take().is_none() && app.left == app::Left::Branches,
                };
                if let Some(file) = how.next {
                    // 開いた側の TUI に任せる(ここから開くと、移るたびに 1 段ずつ深くなるため)。
                    match std::fs::write(file, goto.to_text()) {
                        Ok(()) => done = true,
                        Err(e) => app.message.set(format!("cannot switch: {e}")),
                    }
                    continue;
                }
                let mut run = None;
                match switch_branch(terminal, paused, app, ws, &gui, goto) {
                    Ended::Quit(last) => {
                        // 離れていた間に実行が終わっているかもしれないので、届いているものを先に反映する。
                        while let Ok(e) = rx.try_recv() {
                            app.update(e);
                        }
                        if !app.running {
                            closed_in = Some(last);
                            done = true;
                            continue;
                        }
                        let why = "main is still running: stop it first (S), or leave it open";
                        app.message.set(why.into());
                    }
                    Ended::Back(r) => run = r,
                }
                for e in [Effect::Reload, Effect::LoadBranches] {
                    execute_effect(e, app, tx, ws, &mut link);
                }
                if let Some(jobs) = run {
                    run_everything(app, tx, ws, &mut link, jobs);
                }
                continue;
            }
            if let Effect::Open(o) = e {
                open_external(terminal, paused, app, ws, &o);
                // 編集したなら、すぐに確かめ直す。
                let mut more = Vec::new();
                app.check_outdated(&mut more);
                for e in more {
                    execute_effect(e, app, tx, ws, &mut link);
                }
                continue;
            }
            if execute_effect(e, app, tx, ws, &mut link) {
                done = true;
            }
        }
        if done {
            // 次に始めるブランチは、最初に起動したものだけが覚える。
            let last = closed_in.as_deref().unwrap_or(app.here());
            saved::save(app, ws, how.next.is_none().then_some(last));
            // 開いた側は前の名前しか知らないので、変わっていれば伝わるように書き残す。
            if let (Some(file), Some(was)) = (how.next, &opened_as)
                && was != app.here()
                && std::fs::metadata(file).is_ok_and(|m| m.len() == 0)
            {
                let _ = std::fs::write(file, format!("\n{}", app.here()));
            }
            if let Some(path) = &dump {
                let _ = std::fs::write(path, &last_screen);
            }
            return Ok(());
        }
    }
}

/// Effect を実行する。終了するなら true。
fn execute_effect(
    e: Effect,
    app: &mut App,
    tx: &Sender<AppEvent>,
    ws: &Workspace,
    link: &mut Option<std::os::unix::net::UnixStream>,
) -> bool {
    match e {
        Effect::Quit => return true,
        // 端末を渡す必要があるので、event_loop で扱う。
        Effect::Open(_) | Effect::SwitchBranch(_) | Effect::RunIn { .. } => {}
        Effect::LoadBranches => refresh_branches(app, ws, tx),
        // GUI の持ち主が要るので、event_loop で扱う。
        Effect::OpenGui => {}
        Effect::AskCopy(from) => app.ask_copy(from),
        Effect::AskRename(from) => app.ask_rename(from),
        Effect::RenameBranch { from, to } => {
            match fm_engine::branch::rename(&main_of(ws), &from, &to) {
                Ok(()) => {
                    saved::rename(ws, &from, &to);
                    app.renamed(&from, &to);
                }
                Err(e) => {
                    app.message.set("not renamed; see notices".into());
                    app.notify(Level::Error, None, format!("{e:#}"));
                }
            }
            refresh_branches(app, ws, tx);
        }
        Effect::CopyBranch { from, name } => {
            let (main, tx) = (main_of(ws), tx.clone());
            std::thread::spawn(move || {
                let result = fm_engine::branch::copy(&main, &from, &name);
                let result = result.map(|_| ()).map_err(|e| format!("{e:#}"));
                let _ = tx.send(AppEvent::Copied { name, result });
            });
        }
        Effect::CreateBranch { name, scope } => {
            let (main, tx) = (main_of(ws), tx.clone());
            std::thread::spawn(move || {
                let make = || {
                    let Some(graph) = fm_engine::load_graph(&main)? else {
                        anyhow::bail!("the flow has not been built yet");
                    };
                    let state = StateDb::read_only(&main.state_dir());
                    fm_engine::branch::create(&main, &graph, &state, &name, &scope).map(|_| ())
                };
                let result = make().map_err(|e| format!("{e:#}"));
                let _ = tx.send(AppEvent::Copied { name, result });
            });
        }
        Effect::ChooseScope => {
            app.show_left(app::Left::Jobs, &mut Vec::new());
            app.message
                .set("pick the jobs or groups it works on (□ or Ctrl+click), then press B".into());
        }
        Effect::PreviewMerge { into, from } => {
            let (main, tx) = (main_of(ws), tx.clone());
            std::thread::spawn(move || {
                let result = fm_engine::merge::preview_between(&main, &into, &from)
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(AppEvent::MergePreview { into, from, result });
            });
        }
        Effect::Merge { into, from, on } => {
            let result = fm_engine::merge::merge_between(&main_of(ws), &into, &from, on);
            let here = app.branch.as_deref().unwrap_or(fm_engine::merge::MAIN);
            if result.is_ok() && here == into {
                execute_effect(Effect::Reload, app, tx, ws, link);
            }
            refresh_branches(app, ws, tx);
            let result = result.map_err(|e| format!("{e:#}")).map(|m| {
                let mut s = m.summary(&from);
                if let Some(e) = &m.build_error {
                    s.push_str(&format!("; but `fm build` failed there: {e}"));
                }
                s
            });
            app.merge_done(into, from, result);
        }
        Effect::Accept(_) | Effect::MarkChanged(_) => {
            let (Effect::Accept(names) | Effect::MarkChanged(names)) = &e else {
                return false;
            };
            let accept = matches!(e, Effect::Accept(_));
            let result = fm_engine::load_or_compile(ws)
                .map_err(|d| {
                    let d: Vec<String> = d.iter().map(ToString::to_string).collect();
                    anyhow::anyhow!("{}", d.join("; "))
                })
                .and_then(|(g, _)| {
                    if accept {
                        fm_engine::accept(ws, &g, names)
                    } else {
                        fm_engine::mark_changed(ws, &g, names)
                    }
                });
            match result {
                Ok(r) => {
                    let all = r.done.len() + r.skipped.len();
                    app.message.set(if r.done.is_empty() {
                        "nothing was done; see notices".into()
                    } else if !r.skipped.is_empty() {
                        let did = if accept { "accepted" } else { "marked" };
                        format!("{did} {} of {all} job(s); see notices", r.done.len())
                    } else if accept {
                        crate::commands::accepted(&r.done)
                    } else {
                        crate::commands::marked(&r.done)
                    });
                    // 同じ理由のものは、まとめて 1 つの知らせにする。
                    let mut why: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
                    for (n, w) in &r.skipped {
                        why.entry(w).or_default().push(n);
                    }
                    let what = if accept { "not accepted" } else { "not marked" };
                    for (w, names) in why {
                        app.notify(
                            Level::Warning,
                            Some(names[0].to_string()),
                            format!("{what}: {} ({w})", names.join(", ")),
                        );
                    }
                    let mut more = Vec::new();
                    app.check_outdated(&mut more);
                    for e in more {
                        execute_effect(e, app, tx, ws, link);
                    }
                }
                Err(e) => {
                    let what = if accept { "accept" } else { "mark" };
                    app.notify(
                        Level::Error,
                        None,
                        format!("cannot {what} {}: {e:#}", names.join(", ")),
                    );
                }
            }
        }
        Effect::MergeRequest => {
            match fm_engine::merge::request(ws, "") {
                Ok(b) => {
                    app.message.set(format!(
                        "asked the main work directory to merge branch {}",
                        b.name
                    ));
                }
                Err(e) => app.notify(Level::Error, None, format!("{e:#}")),
            }
            refresh_branches(app, ws, tx);
        }
        Effect::MergeReject(name) => {
            match fm_engine::merge::reject(ws, &name) {
                Ok(()) => app
                    .message
                    .set(format!("declined the merge request of {name}")),
                Err(e) => app.notify(Level::Error, None, format!("{e:#}")),
            }
            refresh_branches(app, ws, tx);
        }
        Effect::AskReload => {
            // 誤りがあるなら、読み直しがそれを知らせる(そのときは何も消えない)。
            let gone = fm_lang::build(&ws.root, ws.variant.as_deref()).map(|mut out| {
                fm_engine::branch::preview(ws, &mut out.graph);
                let names = out.graph.targets.iter().map(|t| t.name.as_str());
                app.gone_with(&names.collect())
            });
            match gone {
                Ok(gone) if !gone.is_empty() => app.reload = Some(app::ReloadAsk { gone }),
                _ => return execute_effect(Effect::Reload, app, tx, ws, link),
            }
        }
        Effect::Reload => {
            // Flowfile が変わっているかもしれないので、`fm build` からやり直す。
            if !rebuild(app, ws, "reload") {
                return false;
            }
            app.message.set("reloaded".into());
            refresh_branches(app, ws, tx);
            if let Ok(ps) = fm_lang::params::collect(&ws.root) {
                app.params = ps;
            }
            let mut more = Vec::new();
            app.check_outdated(&mut more);
            for e in more {
                execute_effect(e, app, tx, ws, link);
            }
        }
        Effect::CheckOutdated => {
            let (ws, tx) = (ws.clone(), tx.clone());
            std::thread::spawn(move || {
                let result = fm_engine::check::check(&ws).map_err(|e| format!("{e:#}"));
                // 開いている GUI にも映す。
                fm_engine::check::announce(&ws);
                let _ = tx.send(AppEvent::Checked(result));
            });
        }
        Effect::PlanIn(name) => {
            let (at, tx) = (fm_engine::merge::place(&main_of(ws), &name), tx.clone());
            std::thread::spawn(move || {
                let planned = plan(&at, fm_engine::session::RunRequest::default());
                let planned = planned.map(|c| Confirm {
                    branch: Some(name),
                    ..c
                });
                let _ = tx.send(AppEvent::Planned(planned));
            });
        }
        Effect::Plan(req) => {
            let (ws, tx) = (ws.clone(), tx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(AppEvent::Planned(plan(&ws, req)));
            });
        }
        Effect::Submit(req) => {
            let (ws, tx) = (ws.clone(), tx.clone());
            std::thread::spawn(move || {
                let result = fm_sandbox::current_exe()
                    .map_err(anyhow::Error::from)
                    .and_then(|exe| session::submit(&ws, &exe, &req));
                if let Err(e) = result {
                    let _ = tx.send(AppEvent::Message(format!("cannot start the run: {e:#}")));
                }
                // 実行の様子は、購読している接続から届く。
            });
        }
        Effect::Session(req) => {
            // 前の接続が切れていたら(セッションが入れ替わったら)つなぎ直す。
            let sent = link
                .as_mut()
                .is_some_and(|s| session::send(s, &req).is_ok());
            if !sent {
                *link = session::connect(ws);
                match link.as_mut() {
                    Some(s) => {
                        if let Err(e) = session::send(s, &req) {
                            app.message.set(format!("cannot reach the session: {e}"));
                            *link = None;
                        }
                    }
                    None => app.message.set("no run is in progress".into()),
                }
            }
        }
        Effect::SpawnShell { rows, cols } => {
            match shell::Shell::spawn(&ws.root, rows, cols, tx.clone()) {
                Ok(s) => app.shell = Some(s),
                Err(e) => app.message.set(format!("cannot start a shell: {e}")),
            }
        }
        Effect::ShellWrite(data) => {
            if let Some(s) = app.shell.as_mut() {
                s.write(&data);
            }
        }
        Effect::ShellResize { rows, cols } => {
            if let Some(s) = app.shell.as_mut() {
                s.resize(rows, cols);
            }
        }
        Effect::LoadLog(target) => {
            let lines = read_log(ws, &target);
            let _ = tx.send(AppEvent::LogLoaded { target, lines });
        }
        Effect::LoadParams => match fm_lang::params::collect(&ws.root) {
            Ok(ps) => {
                app.params = ps;
                app.param_selected = app.param_selected.min(app.params.len().saturating_sub(1));
            }
            Err(d) => app.message.set(format!("cannot read the Flowfile: {d}")),
        },
        Effect::SetParam { param, value, step } => {
            if let Err(e) = fm_lang::params::set(&ws.root, &param, &value) {
                app.message.set(e);
                return false;
            }
            let label = param.label.clone();
            if let Ok(ps) = fm_lang::params::collect(&ws.root) {
                app.param_written(param, ps, step);
            }
            // 値を変えたら、そのまま中間表現も作り直す(利用者が明示的に変えたので)。
            if rebuild(app, ws, &format!("setting {label}")) {
                let how = match step {
                    app::Step::Edit => "rebuilt (Ctrl+Z to undo)",
                    app::Step::Undo => "undone (Ctrl+Y to redo)",
                    app::Step::Redo => "redone (Ctrl+Z to undo)",
                };
                app.message.set(format!("{label} = {value}; {how}"));
            }
            let mut more = Vec::new();
            app.check_outdated(&mut more);
            for e in more {
                execute_effect(e, app, tx, ws, link);
            }
        }
        Effect::LoadChildren { run_id } => {
            let targets = history::read_managed_children(&ws.runs_dir().join(run_id));
            let _ = tx.send(AppEvent::DetailsLoaded(targets));
        }
    }
    false
}

fn plan(ws: &Workspace, req: fm_engine::session::RunRequest) -> Result<Confirm, String> {
    let graph = match fm_engine::load_or_compile(ws) {
        Ok((g, _)) => g,
        Err(d) => {
            return Err(d
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "));
        }
    };
    let state = StateDb::open(&ws.state_dir()).map_err(|e| format!("{e:#}"))?;
    let mut opts = RunOptions::default();
    if req.force {
        opts.force = graph
            .select(&req.targets)
            .map_err(|n| format!("unknown target '{n}'"))?;
    }
    let p =
        fm_engine::plan(ws, &graph, &state, &req.targets, &opts).map_err(|e| format!("{e:#}"))?;
    if let Some((t, path)) = p.missing.first() {
        return Err(format!(
            "{t}: input {path} does not exist and no target produces it"
        ));
    }
    Ok(Confirm {
        request: req,
        branch: None,
        others: fm_engine::load::running(),
        will_run: p.will_run.len(),
        up_to_date: p.up_to_date.len(),
        estimate_ms: p.estimate_ms,
        checked: p.order,
        changed: p.will_run,
    })
}

/// 中間表現の内容(ターゲット・変数)を画面に反映する。
fn apply_graph(app: &mut App, ws: &Workspace, graph: &fm_graph::Graph) {
    let mut infos: Vec<TargetInfo> = graph.targets.iter().map(TargetInfo::from_target).collect();
    // 実行時に生成された子は中間表現にないので、残しておく。
    for i in &app.infos {
        // 親もなくなったものは、一緒に消す。
        let parent = i.parent.as_ref();
        let parent = parent.is_some_and(|p| infos.iter().any(|x| &x.name == p));
        if parent && !infos.iter().any(|x| x.name == i.name) {
            infos.push(i.clone());
        }
    }
    for t in &graph.targets {
        app.targets.insert(t.name.clone(), t.clone());
    }
    app.scope = fm_engine::branch::current(ws).map(|b| b.targets);
    app.vars = graph
        .symbols
        .iter()
        .filter(|s| s.owner.is_none())
        .map(|s| (s.name.clone(), s.value.clone()))
        .collect();
    app.set_infos(infos);
}

/// 履歴からジョブのログを読む(新しい実行から順に探す)。
///
/// そのジョブが最後に実際に動いたときのログを、履歴を全部さかのぼって探す。ブランチの中で
/// 見つからなければ、本体の履歴も探す(ブランチは記録だけを引き継いで始まるため)。先頭の
/// 1 行で、どの実行のログか(何も出力しなかった、まだ動いていない、も)を示す。
fn read_log(ws: &Workspace, target: &str) -> Vec<String> {
    let mut places = vec![(String::new(), ws.runs_dir())];
    if fm_engine::branch::current(ws).is_some() {
        let main = fm_engine::branch::main_root(ws);
        places.push((
            "the main work directory's ".into(),
            main.join(".fm").join("runs"),
        ));
    }
    for (whose, dir) in places {
        for (id, path) in history::runs_in(&dir) {
            let Ok(text) = std::fs::read_to_string(path.join("logs").join(format!("{target}.log")))
            else {
                continue;
            };
            if text.trim().is_empty() {
                return vec![format!("── {whose}run {id}: the job printed nothing ──")];
            }
            let mut lines = vec![format!("── output from {whose}run {id} ──")];
            lines.extend(text.lines().map(app::strip_ansi));
            return lines;
        }
    }
    vec!["── no log: this job has not run here yet ──".into()]
}

/// 最新の実行の結果を読み込む。生成された子(中間表現にないもの)も親の下に足す。
/// 過去の実行の結果を読み込む。ジョブごとに、いちばん新しい実行での結果を使う
/// (最新の実行に含まれていなかったジョブも、前の結果で表示する)。
fn load_history(ws: &Workspace, app: &mut App) {
    let runs: Vec<_> = history::runs(ws).into_iter().take(HISTORY_DEPTH).collect();
    let Some((id, _)) = runs.first() else {
        return;
    };
    app.run_id = Some(id.clone());
    let mut seen = std::collections::HashSet::new();
    let mut jobs = Vec::new();
    for (_, path) in &runs {
        for t in history::read_managed_children(path) {
            app.targets.entry(t.name.clone()).or_insert(t);
        }
        for j in history::read_jobs(path) {
            if seen.insert(j.name.clone()) {
                jobs.push(j);
            }
        }
    }
    let mut infos = app.infos.clone();
    for j in &jobs {
        if infos.iter().any(|i| i.name == j.name) {
            continue;
        }
        let parent = j
            .name
            .rsplit_once('.')
            .map(|(p, _)| p.to_string())
            .filter(|p| infos.iter().any(|i| &i.name == p));
        if parent.is_some() {
            let order = infos.iter().map(|i| i.order).max().unwrap_or(0) + 1;
            infos.push(TargetInfo {
                name: j.name.clone(),
                parent,
                deps: Vec::new(),
                order,
                managed: false,
                has_run: true,
            });
        }
    }
    app.made = fm_engine::managed::last_made(&runs, &infos);
    app.set_infos(infos);
    for j in jobs {
        app.status.insert(j.name.clone(), j.status);
        if matches!(
            j.status,
            JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
        ) {
            app.start_ms.insert(j.name.clone(), j.start_ms);
            app.took_ms.insert(j.name.clone(), j.duration_ms);
        }
        if let Some(r) = j.reason {
            app.reasons.insert(j.name, r);
        }
    }
}

fn spawn_input(tx: Sender<AppEvent>, paused: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        loop {
            if paused.load(Ordering::SeqCst) {
                std::thread::sleep(INPUT_POLL);
                continue;
            }
            match event::poll(INPUT_POLL) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) => return,
            }
            let Ok(e) = event::read() else { return };
            if tx.send(AppEvent::Term(e)).is_err() {
                return;
            }
        }
    });
}

/// 入力を待つ間隔。外のプログラムに端末を渡すとき、この間に読み取りが止まる。
const INPUT_POLL: Duration = Duration::from_millis(50);

/// 端末をいったん外のプログラムに渡してファイルを開き、戻ったら画面を描き直す。
///
/// 編集は `$VISUAL`、`$EDITOR`、`vi` の順、読むのは `$PAGER`、`less` の順に使う。
/// 定義を編集したら、`fm build` をやり直す。
/// 本体(ブランチの中で開いていても)。
fn main_of(ws: &Workspace) -> Workspace {
    Workspace {
        root: fm_engine::branch::main_root(ws),
        variant: None,
    }
}

/// ブランチの一覧を読み直し、それぞれの今の状態を裏で調べる(入力の中身を見るので、時間がかかりうる)。
fn refresh_branches(app: &mut App, ws: &Workspace, tx: &Sender<AppEvent>) {
    app.branches = load_branches(ws);
    let names: Vec<String> = app.branch_names().iter().map(ToString::to_string).collect();
    let (main, tx) = (main_of(ws), tx.clone());
    std::thread::spawn(move || {
        let all = names.into_iter().filter_map(|n| {
            let h = fm_engine::health::health(&fm_engine::merge::place(&main, &n));
            h.ok().map(|h| (n, h))
        });
        let _ = tx.send(AppEvent::Health(all.collect()));
    });
}

/// Branches の一覧に出すブランチ。どこで開いていても、本体から見たものを出す。
fn load_branches(ws: &Workspace) -> Vec<app::BranchRow> {
    use fm_engine::{branch, merge};
    let main = main_of(ws);
    let mut who = fm_engine::who::all(ws);
    branch::list(&main)
        .into_iter()
        .map(|b| {
            let req = merge::read_request(&main, &b.name);
            app::BranchRow {
                owner: crate::commands::branch_owner(b.owner_uid),
                scope: b.scope_text(),
                copied_from: b.copied_from,
                writers: who.remove(&b.name).unwrap_or_default(),
                created_ms: b.created_ms,
                status: merge::status(&main, &b.name),
                message: req.as_ref().map(|r| r.message.clone()).unwrap_or_default(),
                asked_ms: req.map(|r| r.created_ms),
                changes: merge::changes(&main, &b.name).unwrap_or_default(),
                name: b.name,
            }
        })
        .collect()
}

/// 端末を外のプログラムに渡し、終わったら TUI に戻す(その間はキー入力を読まない)。
fn hand_over(
    terminal: &mut ratatui::DefaultTerminal,
    paused: &AtomicBool,
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    paused.store(true, Ordering::SeqCst);
    std::thread::sleep(INPUT_POLL * 2);
    let mut out = std::io::stdout();
    let _ = execute!(out, DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    let status = cmd.status();
    let _ = ratatui::crossterm::terminal::enable_raw_mode();
    let _ = execute!(
        out,
        ratatui::crossterm::terminal::EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    );
    let _ = terminal.clear();
    paused.store(false, Ordering::SeqCst);
    status
}

/// 端末を、別のブランチ(か本体)の TUI に渡す。そこからさらに別のブランチへ移るときも、いつもここから
/// 開き直す。そこで終了したら、その名前を返す(全体を終える)。ここに戻ってきたら `None`。
fn switch_branch(
    terminal: &mut ratatui::DefaultTerminal,
    paused: &AtomicBool,
    app: &mut App,
    ws: &Workspace,
    gui: &Gui,
    mut goto: Goto,
) -> Ended {
    // 幅などは、保存したものを通して移った先に引き継ぐ。
    saved::save(app, ws, None);
    loop {
        match open_branch(terminal, paused, ws, gui, &mut goto) {
            Ok(None) => return Ended::Quit(goto.name),
            Ok(Some(next)) if next.name == app.here() => {
                app.message.set(format!("back in {}", next.name));
                saved::load(ws).restore_widths(app);
                app.branch_at = next.name;
                if next.list {
                    app.show_left(app::Left::Branches, &mut Vec::new());
                }
                app.show_in_gui();
                return Ended::Back(next.run);
            }
            Ok(Some(next)) => {
                goto = next;
            }
            Err(e) => {
                let name = &goto.name;
                app.notify(Level::Error, None, format!("cannot open {name}: {e:#}"));
                return Ended::Back(None);
            }
        }
    }
}

/// 開いたばかりのここを、全部動かす(確認は、開く前に済んでいる)。Flowfile は今のもので作り直す。
fn run_everything(
    app: &mut App,
    tx: &Sender<AppEvent>,
    ws: &Workspace,
    link: &mut Option<std::os::unix::net::UnixStream>,
    jobs: usize,
) {
    app.show_left(app::Left::Jobs, &mut Vec::new());
    if !rebuild(app, ws, "opening it to run") {
        return;
    }
    app.message
        .set(format!("running everything in {}", app.here()));
    let request = fm_engine::session::RunRequest {
        jobs: Some(jobs),
        ..Default::default()
    };
    execute_effect(Effect::Submit(request), app, tx, ws, link);
}

/// `name` の TUI を開き、終わるまで待つ。次に開くものを言い残していれば、それを返す。
fn open_branch(
    terminal: &mut ratatui::DefaultTerminal,
    paused: &AtomicBool,
    ws: &Workspace,
    gui: &Gui,
    goto: &mut Goto,
) -> anyhow::Result<Option<Goto>> {
    let exe = fm_sandbox::current_exe()?;
    let id = format!(
        "fm-next-{}-{}",
        std::process::id(),
        fm_engine::hash::now_ms()
    );
    let file = std::env::temp_dir().join(id);
    // 自分で新しく作れたときだけ使う(ほかの人が置いたものを読まないように)。
    std::fs::File::create_new(&file)?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["tui", "--branch", &goto.name, "--next"])
        .arg(&file);
    if let Some(n) = goto.run {
        cmd.args(["--run", &n.to_string()]);
    } else if goto.list {
        cmd.arg("--list");
    }
    // 動いている間、GUI との間を中継する。
    let relay = match gui {
        Gui::Own(h) => h.relay(),
        Gui::Through(_) => None,
    };
    if let Some(r) = &relay {
        cmd.arg("--gui").arg(&r.path);
    }
    // `-C` で外から開いたときも、同じワークディレクトリを見つけられるように。
    if !std::env::current_dir().is_ok_and(|d| d.starts_with(&ws.root)) {
        cmd.current_dir(&ws.root);
    }
    let status = hand_over(terminal, paused, &mut cmd);
    let next = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    let status = status?;
    if let Some(next) = Goto::parse(&next) {
        return Ok(Some(next));
    }
    anyhow::ensure!(status.success(), "it ended with {status}");
    // 空の 1 行目に続くのは、そこで終了したことと、変わったあとの名前。
    if let Some(name) = next.strip_prefix('\n') {
        goto.name = name.to_string();
    }
    Ok(None)
}

fn open_external(
    terminal: &mut ratatui::DefaultTerminal,
    paused: &AtomicBool,
    app: &mut App,
    ws: &Workspace,
    open: &Open,
) {
    if let Open::Diff { branch, file } = open {
        return open_diff(terminal, paused, app, ws, branch, file);
    }
    let env = |names: &[&str], fallback: &str| {
        names
            .iter()
            .filter_map(std::env::var_os)
            .map(|v| v.to_string_lossy().into_owned())
            .find(|v| !v.trim().is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let (program, file, line) = match open {
        Open::Edit { file, line } => (env(&["VISUAL", "EDITOR"], "vi"), file, *line),
        Open::View { file } | Open::Diff { file, .. } => (env(&["PAGER"], "less"), file, None),
    };
    if matches!(open, Open::View { .. }) && !ws.root.join(file).exists() {
        app.message.set(format!("{file} has not been made yet"));
        return;
    }
    // 変数には引数を含めてよい(`code -w` など)ので、シェルに分けてもらう。
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c")
        .arg(format!("{program} \"$@\""))
        .arg("fm")
        .current_dir(&ws.root);
    if let Some(n) = line {
        cmd.arg(format!("+{n}"));
    }
    cmd.arg(file);
    match hand_over(terminal, paused, &mut cmd) {
        Ok(s) if s.success() => {}
        Ok(s) => app.message.set(format!("{program} exited with {s}")),
        Err(e) => {
            app.message.set(format!("cannot run {program}: {e}"));
            return;
        }
    }
    if line.is_some() {
        rebuild(app, ws, "editing the definition");
    }
}

/// 本体とブランチの差分を、ページャで見せる(`-` が本体、`+` がブランチ)。
fn open_diff(
    terminal: &mut ratatui::DefaultTerminal,
    paused: &AtomicBool,
    app: &mut App,
    ws: &Workspace,
    branch: &str,
    file: &str,
) {
    use fm_engine::merge::{MAIN, place};
    let main = main_of(ws);
    // 古い diff は色を付けられないので、試してから使う。`-N` で、片方にないファイルは空とみなす。
    let script = r#"
c=; diff --color=always /dev/null /dev/null 2>/dev/null && c=--color=always
{ diff $c -uN --label "main: $3" --label "$4: $3" "$1" "$2"; } 2>&1 | ${PAGER:-less}
"#;
    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", script, "fm"])
        .arg(main.root.join(file))
        .arg(place(&main, branch).root.join(file))
        .args([file, branch])
        .current_dir(&ws.root);
    if std::env::var_os("LESS").is_none() {
        cmd.env("LESS", "-R");
    }
    debug_assert_ne!(branch, MAIN);
    if let Err(e) = hand_over(terminal, paused, &mut cmd) {
        app.message.set(format!("cannot show the difference: {e}"));
    }
}

/// `fm build` をやり直し、結果を画面に反映する。誤りと指摘(`fm lint` と同じ)はお知らせに出す。
///
/// 存在しない入力は、このあと必ず行う `check_outdated` で分かる。
fn rebuild(app: &mut App, ws: &Workspace, after: &str) -> bool {
    app.seen_merge = fm_engine::merge::read_mark(ws);
    app.notice_merge(app.seen_merge.clone());
    match fm_engine::compile(ws) {
        Ok(c) => {
            let names = c.graph.targets.iter().map(|t| t.name.as_str());
            let gone = app.gone_with(&names.collect());
            apply_graph(app, ws, &c.graph);
            if let Some(first) = gone.first() {
                let text = format!(
                    "no longer in the flow: {}; the logs are kept (fm log {first})",
                    gone.join(", ")
                );
                app.notify(Level::Info, None, text);
            }
            let found = c.warnings.iter().chain(&c.lints);
            let found = found.map(|d| (Level::Warning, None, d.to_string().replace('\n', "; ")));
            app.set_findings(About::Flowfile, found.collect());
            true
        }
        Err(diags) => {
            let text: Vec<String> = diags.iter().map(ToString::to_string).collect();
            let text = format!("fm build failed after {after}: {}", text.join("; "));
            app.set_findings(About::Flowfile, vec![(Level::Error, None, text)]);
            app.message
                .set("the Flowfile has errors; see notices".into());
            false
        }
    }
}

/// 動いているセッションがあれば購読する。終わったら待ち直す(次の実行で立ち上がる)。
fn spawn_subscriber(ws: &Workspace, tx: Sender<AppEvent>) {
    let ws = ws.clone();
    std::thread::spawn(move || {
        loop {
            if let Some(mut stream) = session::connect(&ws)
                && session::send(&mut stream, &session::Request::Subscribe).is_ok()
            {
                if tx.send(AppEvent::Connected).is_err() {
                    return;
                }
                for env in session::notices(stream) {
                    if tx.send(AppEvent::Notice(env)).is_err() {
                        return;
                    }
                }
                if tx.send(AppEvent::Disconnected).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}

/// ローカル時刻の UTC からのずれ(秒)。`date +%z` で調べる(分からなければ 0)。
fn tz_offset() -> i64 {
    let out = std::process::Command::new("date").arg("+%z").output();
    let Ok(out) = out else { return 0 };
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (sign, digits) = match s.split_at_checked(1) {
        Some(("-", d)) => (-1, d),
        Some(("+", d)) => (1, d),
        _ => return 0,
    };
    let h: i64 = digits.get(..2).and_then(|x| x.parse().ok()).unwrap_or(0);
    let m: i64 = digits.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
    sign * (h * 3600 + m * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_to_go_next_survives_the_trip() {
        for run in [None, Some(8)] {
            let g = Goto {
                name: "dev".into(),
                run,
                list: run.is_none(),
            };
            assert_eq!(Goto::parse(&g.to_text()), Some(g));
        }
        assert_eq!(Goto::parse(""), None);
    }

    #[test]
    fn the_console_shows_the_last_real_log_from_any_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Flowfile"), "").unwrap();
        let ws = Workspace::find(dir.path(), None).unwrap();
        let log = |run: &str, job: &str, text: &str| {
            let d = ws.runs_dir().join(run).join("logs");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{job}.log")), text).unwrap();
        };
        // a は古い実行でだけ動いた(新しい実行では最新だったのでログがない)。
        log("20260101-000000", "a", "built a\n");
        for i in 0..40 {
            std::fs::create_dir_all(ws.runs_dir().join(format!("20260201-0000{i:02}"))).unwrap();
        }
        log("20260301-000000", "quiet", "");
        assert_eq!(
            read_log(&ws, "a"),
            ["── output from run 20260101-000000 ──", "built a"]
        );
        assert_eq!(
            read_log(&ws, "quiet"),
            ["── run 20260301-000000: the job printed nothing ──"]
        );
        assert_eq!(
            read_log(&ws, "never"),
            ["── no log: this job has not run here yet ──"]
        );
    }
}
