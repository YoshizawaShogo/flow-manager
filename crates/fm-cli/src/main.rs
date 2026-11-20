//! フロー管理ツール `fm` のエントリポイント。

mod cli;
mod commands;
mod enable;
mod output;
mod tui;

use std::process::ExitCode;

use clap::Parser as _;

use crate::cli::Cli;

fn main() -> ExitCode {
    // ManagedTarget の Run の中では、fm が `Enable` という名前で置かれている。
    if enable::invoked_as_enable() {
        return enable::main();
    }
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
