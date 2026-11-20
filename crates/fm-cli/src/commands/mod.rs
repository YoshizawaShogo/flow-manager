//! サブコマンドの実装。

mod build;

use std::process::ExitCode;

use fm_engine::Workspace;

use crate::cli::{Cli, Command};
use crate::error;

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
        Workspace::find(&start, None)
    }
}

pub fn dispatch(cli: &Cli) -> anyhow::Result<ExitCode> {
    let ctx = Ctx { cli };
    match &cli.command {
        Command::Build => build::run(&ctx),
        other => {
            let name = format!("{other:?}").to_lowercase();
            let name = name
                .split([' ', '(', '{'])
                .next()
                .unwrap_or_default()
                .to_string();
            error!("'fm {name}' is not implemented yet");
            Ok(ExitCode::FAILURE)
        }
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
