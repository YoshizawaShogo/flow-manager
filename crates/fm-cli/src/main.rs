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
    // サンドボックスの補助プロセス。名前空間はシングルスレッドのうちに作るので、何より先に処理する。
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("__sandbox") => std::process::exit(fm_sandbox::helper_main(&args[2..])),
        Some("__tracee") => std::process::exit(fm_sandbox::tracee_main(&args[2..])),
        Some("__pty") => std::process::exit(fm_sandbox::pty_main(&args[2..])),
        Some("--license") => {
            // 途中で閉じられても(`| head` など)、失敗にしない。
            use std::io::Write as _;
            let text = fm_engine::license::text("fm");
            let _ = std::io::stdout().write_all(text.as_bytes());
            return ExitCode::SUCCESS;
        }
        Some("__enter") => std::process::exit(fm_sandbox::enter_main(&args[2..])),
        _ => {}
    }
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
