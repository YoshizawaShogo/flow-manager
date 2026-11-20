//! `fm gui`: GUI(別バイナリの fm-gui)を起動する。
//!
//! GUI の描画まわりの依存を fm 本体に持ち込まないため、GUI は別の実行ファイルにしてある。

use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use super::Ctx;
use crate::{error, info};

pub fn run(ctx: &Ctx<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let exe = std::env::current_exe()?;
    let gui = exe.with_file_name("fm-gui");
    if !gui.exists() {
        error!(
            "fm-gui was not found next to {}\nbuild it with `cargo build --release -p fm-gui`",
            exe.display()
        );
        return Ok(ExitCode::FAILURE);
    }
    std::fs::create_dir_all(ws.fm_dir())?;
    let log_path = ws.fm_dir().join("gui.log");
    let log = std::fs::File::create(&log_path)?;
    let mut cmd = Command::new(&gui);
    cmd.arg("-C").arg(&ws.root);
    if let Some(v) = &ws.variant {
        cmd.arg("--variant").arg(v);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()?;
    // 起動直後に落ちた場合(画面がないなど)だけ、理由を表示する。
    std::thread::sleep(Duration::from_millis(1500));
    if let Some(status) = child.try_wait()?
        && !status.success()
    {
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        error!("fm-gui exited: {}", text.trim());
        return Ok(ExitCode::FAILURE);
    }
    info!("opened the GUI (log: .fm/gui.log)");
    Ok(ExitCode::SUCCESS)
}
