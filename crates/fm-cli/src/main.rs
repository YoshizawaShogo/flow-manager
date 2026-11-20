//! フロー管理ツール `fm` のエントリポイント。

mod cli;
mod commands;
mod output;

use std::process::ExitCode;

use clap::Parser as _;

use crate::cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    output::init(output::Config::new(
        cli.global.quiet,
        cli.global.verbose,
        cli.global.color,
    ));
    debug!("command: {:?}", cli.command);
    match commands::dispatch(&cli) {
        Ok(code) => code,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}
