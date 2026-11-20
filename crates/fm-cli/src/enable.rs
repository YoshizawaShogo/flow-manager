//! ManagedTarget の Run の中でだけ使える `Enable` コマンド。
//!
//! fm は ManagedTarget を実行するとき、自分自身へのリンクを `Enable` という名前で PATH に置く。
//! `Enable fix module=alu As alu` の要求を検査して、実行エンジンが読むファイルに書き足す。
//! ManagedTarget の外ではこのコマンドは存在しない。

use std::io::Write as _;
use std::process::ExitCode;

pub fn invoked_as_enable() -> bool {
    std::env::args_os()
        .next()
        .and_then(|a| std::path::Path::new(&a).file_name().map(|n| n == "Enable"))
        .unwrap_or(false)
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(file) = std::env::var_os("FM_ENABLE_FILE") else {
        eprintln!("Enable: can only be used in the Run block of a managed target");
        return ExitCode::from(2);
    };
    if let Err(e) = fm_lang::parse_enable_args(&args) {
        eprintln!("Enable: {e}");
        return ExitCode::from(2);
    }
    let line = args.join("\t") + "\n";
    let result = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = result {
        eprintln!("Enable: cannot record the request: {e}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}
