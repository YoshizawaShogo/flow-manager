//! TUI の右ペインで動く普通のシェル。
//!
//! 疑似端末で `$SHELL` を動かす。`fm __pty` が新しいセッションを作って疑似端末を制御端末に
//! するので、ジョブ制御(Ctrl-C・Ctrl-Z)も普通の端末と同じに働く(unsafe は使わない)。
//! 出力は vt100 で解釈して、画面の内容として描く。

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;

use super::AppEvent;

/// スクロールで遡れる行数。
const SCROLLBACK: usize = 10_000;

pub struct Shell {
    pub parser: vt100::Parser,
    writer: File,
    child: Child,
}

impl Shell {
    pub fn spawn(dir: &Path, rows: u16, cols: u16, tx: Sender<AppEvent>) -> std::io::Result<Self> {
        let (rows, cols) = (rows.max(2), cols.max(2));
        let winsize = nix::pty::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(&winsize, None).map_err(std::io::Error::from)?;
        let master = File::from(pty.master);
        let slave = File::from(pty.slave);
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let exe = fm_sandbox::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.arg("__pty")
            .arg("--")
            .arg(&shell)
            .current_dir(dir)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        let child = cmd.spawn()?;
        drop(cmd);
        let mut reader = master.try_clone()?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    // 疑似端末は、子が全員終わると EIO を返す。
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(AppEvent::Shell(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(AppEvent::ShellExited);
        });
        let size = |n: u16| std::num::NonZeroU16::new(n).unwrap_or(std::num::NonZeroU16::MIN);
        Ok(Self {
            parser: vt100::Parser::new(size(rows), size(cols), SCROLLBACK),
            writer: master,
            child,
        })
    }

    pub fn write(&mut self, data: &[u8]) {
        let _ = self.writer.write_all(data);
        let _ = self.writer.flush();
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(2), cols.max(2));
        let size = |n: u16| std::num::NonZeroU16::new(n).unwrap_or(std::num::NonZeroU16::MIN);
        self.parser.set_size(size(rows), size(cols));
        let _ = rustix::termios::tcsetwinsize(
            &self.writer,
            rustix::termios::Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        );
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
