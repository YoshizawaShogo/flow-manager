//! fm の GUI(`fm gui` から起動する)。
//!
//! TUI は依存順の直列表示になるが、実際のジョブは並列に動く。GUI はその構造を見せる:
//! 依存グラフ(namespace で囲んだ DAG)と、時間軸のタイムライン(同時実行数の推移つき)。
//! 実行中ならセッションにつながって、状態の変化をそのまま映す。
//!
//! GUI は見ることと選ぶことだけを行い、何も書き換えない。変える操作(実行・停止・マージなど)は TUI で行う。

mod app;
mod branches;
mod layout;
mod link;
mod model;
mod view;

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut dir = std::env::current_dir().unwrap_or_default();
    let mut variant = None;
    let mut linked = false;
    let mut show = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-C" | "--directory" => match args.next() {
                Some(d) => dir = d.into(),
                None => {
                    eprintln!("fm-gui: -C needs a directory");
                    return ExitCode::FAILURE;
                }
            },
            "--variant" => variant = args.next(),
            // TUI が開くときに付ける: 標準入出力で TUI とやり取りする。
            "--linked" => linked = true,
            // 最初に見せるブランチ(か main)。
            "--show" => show = args.next(),
            "-h" | "--help" => {
                println!("usage: fm-gui [-C DIR] [--variant NAME] | --version | --license");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("fm-gui {}", fm_engine::license::VERSION_TEXT);
                return ExitCode::SUCCESS;
            }
            "--license" => {
                use std::io::Write as _;
                let text = fm_engine::license::text("fm-gui");
                let _ = std::io::stdout().write_all(text.as_bytes());
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("fm-gui: unknown argument {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let ws = match fm_engine::Workspace::find(&dir, variant) {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("fm-gui: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let title = match &ws.variant {
        Some(v) => format!("fm — {} (variant {v})", ws.root.display()),
        None => format!("fm — {}", ws.root.display()),
    };
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([480.0, 320.0])
            // 題の帯は自前で描く。Wayland で付く簡易的な枠は、ボタンが見えず、端もつかみにくいため。
            .with_decorations(false)
            .with_title(title),
        ..Default::default()
    };
    let result = eframe::run_native(
        "fm",
        options,
        Box::new(move |cc| Ok(Box::new(app::GuiApp::new(&cc.egui_ctx, ws, linked, show)))),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fm-gui: {e}");
            eprintln!("hint: the GUI needs a display (X11/Wayland); over SSH use `ssh -X` or VNC");
            ExitCode::FAILURE
        }
    }
}
