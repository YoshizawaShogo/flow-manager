//! サブコマンドの実装。

mod branch;
mod build;
mod complete;
mod gitignore;
pub mod gui;
mod lint;
mod log;
mod mcp;
mod merge;
mod run;
mod stats;
mod status;
pub mod ui;
pub mod util;
mod variants;

use std::process::ExitCode;

use fm_engine::Workspace;

use crate::cli::{Cli, Command};

/// コマンドが共通で使う情報。
pub struct Ctx<'a> {
    pub cli: &'a Cli,
}

impl Ctx<'_> {
    pub fn workspace(&self) -> anyhow::Result<Workspace> {
        let start = match &self.cli.global.directory {
            Some(d) => d.clone(),
            None => std::env::current_dir()?,
        };
        Workspace::find(&start, self.cli.global.variant.clone())
    }
}

/// セッションの中で、実行の依頼から設定を作る(サンドボックスの準備を含む)。
pub fn session_options(
    ws: &Workspace,
    req: &fm_engine::session::RunRequest,
    warn: &dyn Fn(String),
) -> anyhow::Result<fm_engine::RunOptions> {
    let mut opts = fm_engine::RunOptions::default();
    if let Some(j) = req.jobs {
        opts.jobs = j.max(1);
    }
    opts.pty_helper = fm_sandbox::current_exe().ok();
    if ws.variant.is_some() && req.no_sandbox {
        anyhow::bail!("variants need the sandbox (they run on an overlay of the work directory)");
    }
    if !req.no_sandbox {
        match fm_engine::sandbox::probe(ws) {
            Ok(()) => {
                let settings = fm_engine::sandbox::Settings {
                    trace: !req.no_trace,
                    overlay: ws.variant_dirs(),
                };
                fm_engine::sandbox::configure(ws, &mut opts, &settings)?;
            }
            Err(e) if ws.variant.is_some() => {
                anyhow::bail!("variants need the sandbox, which is unavailable here: {e}")
            }
            Err(e) => warn(format!(
                "sandbox is unavailable ({e}); running jobs without isolation or tracing"
            )),
        }
    }
    Ok(opts)
}

/// `name` の TUI に置き換わる(本体が読めないとき)。`note` は、開いた画面で知らせる。
pub fn open_tui_in(ctx: &Ctx<'_>, name: &str, note: String) -> anyhow::Result<ExitCode> {
    let args = ["tui".into(), "--stay".into(), "--note".into(), note];
    branch::switch(ctx, name, &args, true)
}

/// `fm accept`: 今のファイルの状態を、ジョブの前回の結果として記録し直す。
fn accept(ctx: &Ctx<'_>, targets: &[String]) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let graph = match fm_engine::load_or_compile(&ws) {
        Ok((g, _)) => g,
        Err(diags) => {
            report_diags(&diags);
            return Ok(ExitCode::FAILURE);
        }
    };
    let r = fm_engine::accept(&ws, &graph, targets)?;
    Ok(tell(&accepted(&r.done), &r))
}

/// `fm mark-changed`: 次の実行で動くように、ジョブに印を付ける。
fn mark_changed(ctx: &Ctx<'_>, targets: &[String]) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let graph = match fm_engine::load_or_compile(&ws) {
        Ok((g, _)) => g,
        Err(diags) => {
            report_diags(&diags);
            return Ok(ExitCode::FAILURE);
        }
    };
    let r = fm_engine::mark_changed(&ws, &graph, targets)?;
    Ok(tell(&marked(&r.done), &r))
}

/// できたことと、できなかったものの理由を出す。1 つもできなければ失敗とする。
fn tell(did: &str, r: &fm_engine::Applied) -> ExitCode {
    if !r.done.is_empty() {
        crate::info!("{did}");
    }
    for (n, why) in &r.skipped {
        crate::warning!("{n}: {why}");
    }
    if r.done.is_empty() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// 結果の説明(CLI と TUI で使う)。
pub fn accepted(done: &[String]) -> String {
    format!(
        "accepted {} job(s) as up to date without running: {}",
        done.len(),
        done.join(", ")
    )
}

pub fn marked(done: &[String]) -> String {
    format!(
        "marked {} job(s) as changed; the next run runs them: {}",
        done.len(),
        done.join(", ")
    )
}

/// ブランチの持ち主の名前。
pub fn branch_owner(uid: u32) -> String {
    fm_engine::who::user_name(uid)
}

pub fn dispatch(cli: &Cli) -> anyhow::Result<ExitCode> {
    let ctx = Ctx { cli };
    match &cli.command {
        Command::Build => build::run(&ctx),
        Command::Accept { targets } => accept(&ctx, targets),
        Command::MarkChanged { targets } => mark_changed(&ctx, targets),
        Command::Run(args) => run::run(&ctx, args),
        Command::Status { targets } => status::run(&ctx, targets),
        Command::Log { target, run } => log::run(&ctx, target, run.as_deref()),
        Command::Stats { runs, all } => stats::run(&ctx, *runs, *all),
        Command::Complete { yes, dry_run } => complete::run(&ctx, *yes, *dry_run),
        Command::Tui {
            branch: None,
            next,
            stay,
            list,
            run,
            gui,
            note,
        } => crate::tui::run(
            &ctx,
            &crate::tui::Start {
                next: next.as_deref(),
                stay: *stay,
                list: *list,
                run: *run,
                gui: gui.as_deref(),
                note: note.as_deref(),
            },
        ),
        Command::Tui {
            branch: Some(b),
            next,
            stay: _,
            list,
            run,
            gui,
            note,
        } => {
            let mut args = vec!["tui".to_string(), "--stay".into()];
            if let Some(n) = next {
                args.extend(["--next".into(), n.to_string_lossy().into_owned()]);
            }
            if let Some(n) = note {
                args.extend(["--note".into(), n.clone()]);
            }
            if let Some(p) = gui {
                args.extend(["--gui".into(), p.to_string_lossy().into_owned()]);
            }
            if let Some(n) = run {
                args.extend(["--run".into(), n.to_string()]);
            }
            if *list {
                args.push("--list".into());
            }
            branch::switch(&ctx, b, &args, true)
        }
        Command::Branch { action } => branch::run(&ctx, action.as_ref()),
        Command::Merge { action } => merge::run(&ctx, action.as_ref()),
        Command::Switch { name, command } => branch::switch(&ctx, name, command, false),
        Command::Gui => gui::run(&ctx),
        Command::Variants => variants::run(&ctx),
        Command::Mcp => mcp::run(&ctx),
        Command::Session => {
            let ws = ctx.workspace()?;
            fm_engine::session::serve(&ws, &session_options)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Gitignore { write } => gitignore::run(&ctx, *write),
        Command::Lint { strict } => lint::lint(&ctx, *strict),
        Command::Fmt { check } => lint::fmt(&ctx, *check),
    }
}

/// 診断メッセージを表示し、エラーが 1 つでもあれば true。
pub fn report_diags(diags: &[fm_lang::Diag]) -> bool {
    let mut failed = false;
    for d in diags {
        match d.severity {
            fm_lang::Severity::Error => {
                failed = true;
                crate::error!("{d}");
            }
            fm_lang::Severity::Warning => crate::warning!("{d}"),
        }
    }
    failed
}
