//! フロー管理ツール `fm` のエントリポイント。

mod cli;
mod output;

use std::process::ExitCode;

use clap::Parser as _;

use crate::cli::{Cli, Command};

fn main() -> ExitCode {
    let cli = Cli::parse();
    output::init(output::Config::new(
        cli.global.quiet,
        cli.global.verbose,
        cli.global.color,
    ));
    debug!("command: {:?}", cli.command);

    let name = match &cli.command {
        Command::Run(_) => "run",
        Command::Build => "build",
        Command::Status { .. } => "status",
        Command::Log { .. } => "log",
        Command::Stats => "stats",
        Command::Complete => "complete",
        Command::Lint => "lint",
        Command::Fmt => "fmt",
        Command::Gui => "gui",
    };
    error!("'fm {name}' is not implemented yet");
    ExitCode::FAILURE
}
