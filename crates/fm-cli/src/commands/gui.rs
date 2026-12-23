//! `fm gui`: GUI(別バイナリの fm-gui)を起動する。
//!
//! GUI の描画まわりの依存を fm 本体に持ち込まないため、GUI は別の実行ファイルにしてある。

use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;

use fm_engine::Workspace;

use super::Ctx;
use crate::{error, info};

pub fn run(ctx: &Ctx<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    match open(&ws, None) {
        Ok(_) => {
            info!("opened the GUI (log: .fm/gui.log)");
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            error!("{e:#}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// GUI を開く(端末の Ctrl-C などが届かないように、別のプロセスグループで)。
/// 起動直後に落ちた場合(画面がないなど)は、その理由を返す。
///
/// `link` なら、標準入出力で `fm_engine::link` のやり取りをする。中身は、最初に見せるブランチ。
pub fn open(ws: &Workspace, link: Option<&str>) -> anyhow::Result<Child> {
    let exe = fm_sandbox::current_exe()?;
    let gui = exe.with_file_name("fm-gui");
    anyhow::ensure!(
        gui.exists(),
        "fm-gui was not found next to {}; install it with `cargo install --locked --path crates/fm-gui`",
        exe.display()
    );
    std::fs::create_dir_all(ws.fm_dir())?;
    let log_path = ws.fm_dir().join("gui.log");
    let log = std::fs::File::create(&log_path)?;
    let mut cmd = Command::new(&gui);
    cmd.arg("-C").arg(&ws.root);
    if let Some(v) = &ws.variant {
        cmd.arg("--variant").arg(v);
    }
    let pipe = || {
        if link.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    if let Some(show) = link {
        cmd.args(["--linked", "--show", show]);
    }
    let mut child = cmd
        .stdin(pipe())
        .stdout(pipe())
        .stderr(log)
        .process_group(0)
        .spawn()?;
    std::thread::sleep(Duration::from_millis(1500));
    if let Some(status) = child.try_wait()?
        && !status.success()
    {
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        anyhow::bail!("fm-gui exited: {}", text.trim());
    }
    Ok(child)
}
