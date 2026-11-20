//! サブコマンドの実装。

mod build;
mod complete;
mod gui;
mod lint;
mod log;
mod mcp;
mod run;
mod stats;
mod status;
pub mod ui;
pub mod util;
mod variants;

use std::process::ExitCode;

use fm_engine::Workspace;

use crate::cli::{Cli, Command, RunArgs};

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

    pub fn run_options(&self, args: &RunArgs) -> anyhow::Result<fm_engine::RunOptions> {
        let mut opts = fm_engine::RunOptions {
            keep_going: args.keep_going,
            always: args.always,
            ..fm_engine::RunOptions::default()
        };
        if let Some(j) = args.jobs {
            opts.jobs = j.max(1);
        }
        opts.pty_helper = std::env::current_exe().ok();
        let ws = self.workspace()?;
        if ws.variant.is_some() && args.no_sandbox {
            anyhow::bail!(
                "variants need the sandbox (they run on an overlay of the work directory)"
            );
        }
        if !args.no_sandbox {
            match fm_engine::sandbox::probe(&ws) {
                Ok(()) => {
                    let settings = fm_engine::sandbox::Settings {
                        trace: !args.no_trace,
                        overlay: ws.variant_dirs(),
                    };
                    fm_engine::sandbox::configure(&ws, &mut opts, &settings)?;
                }
                Err(e) if ws.variant.is_some() => {
                    anyhow::bail!("variants need the sandbox, which is unavailable here: {e}")
                }
                Err(e) => crate::warning!(
                    "sandbox is unavailable ({e}); running jobs without isolation or tracing"
                ),
            }
        }
        Ok(opts)
    }
}

pub fn dispatch(cli: &Cli) -> anyhow::Result<ExitCode> {
    let ctx = Ctx { cli };
    match &cli.command {
        Command::Build => build::run(&ctx),
        Command::Run(args) => run::run(&ctx, args),
        Command::Status { targets } => status::run(&ctx, targets),
        Command::Log { target, run } => log::run(&ctx, target, run.as_deref()),
        Command::Stats { runs, all } => stats::run(&ctx, *runs, *all),
        Command::Complete { yes, dry_run } => complete::run(&ctx, *yes, *dry_run),
        Command::Gui => gui::run(&ctx),
        Command::Variants => variants::run(&ctx),
        Command::Mcp => mcp::run(&ctx),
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
