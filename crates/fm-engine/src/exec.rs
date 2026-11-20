//! ジョブのプロセスを起動し、出力をログと通知に流す。
//!
//! Run ブロックは 1 つのスクリプトとして `/bin/sh -e -c` で実行する(途中の行が失敗したら止まる)。
//! 標準出力と標準エラーは 1 本のパイプにまとめて出力順を保つ。標準入力は既定で `/dev/null`
//! なので、入力を読もうとしても待たずに EOF になる。

use std::io::{Read as _, Write as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

use crate::run::Msg;

pub const SHELL: &str = "/bin/sh";

/// 起動するジョブ。
pub struct JobSpec<'a> {
    pub name: &'a str,
    pub script: String,
    pub root: &'a Path,
    pub env: Vec<(String, String)>,
    pub log_path: PathBuf,
    /// 端末を占有して実行する(出力はログに残らない)。
    pub interactive: bool,
    /// サンドボックスで実行するときの起動方法。`None` なら直接実行。
    pub wrapper: Option<Wrapper>,
}

/// サンドボックスなどの起動用ラッパー(`program args… -- /bin/sh -e -c script`)。
#[derive(Debug, Clone)]
pub struct Wrapper {
    pub program: PathBuf,
    pub args: Vec<String>,
}

pub struct Spawned {
    pub pid: u32,
    /// プロセスグループ(停止するときに子孫ごと止める)。対話ジョブは端末の前面に置くので `None`。
    pub pgid: Option<i32>,
}

pub fn spawn(spec: JobSpec<'_>, tx: Sender<Msg>) -> std::io::Result<Spawned> {
    let mut cmd = match &spec.wrapper {
        Some(w) => {
            let mut c = Command::new(&w.program);
            c.args(&w.args)
                .arg("--")
                .arg(SHELL)
                .arg("-e")
                .arg("-c")
                .arg(&spec.script);
            c
        }
        None => {
            let mut c = Command::new(SHELL);
            c.arg("-e").arg("-c").arg(&spec.script);
            c
        }
    };
    cmd.current_dir(spec.root);
    cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
    let name = spec.name.to_string();

    if spec.interactive {
        let mut child = cmd.spawn()?;
        let pid = child.id();
        std::thread::spawn(move || {
            let status = child.wait();
            let _ = tx.send(exited(name, status));
        });
        return Ok(Spawned { pid, pgid: None });
    }

    let mut log = std::fs::File::create(&spec.log_path)?;
    let (mut reader, writer) = std::io::pipe()?;
    cmd.stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    let mut child = cmd.spawn()?;
    // 書き込み側を親が持ったままだと EOF にならないので、Command ごと手放す。
    drop(cmd);
    let pid = child.id();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let _ = log.write_all(&buf[..n]);
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=pos).collect();
                        let text = String::from_utf8_lossy(&line[..line.len() - 1])
                            .trim_end_matches('\r')
                            .to_string();
                        let _ = tx.send(Msg::Output {
                            name: name.clone(),
                            line: text,
                        });
                    }
                    if !pending.is_empty() {
                        // 改行のない行(プロンプトなど)も、入力待ちの検出のために知らせる。
                        let _ = tx.send(Msg::Partial {
                            name: name.clone(),
                            text: String::from_utf8_lossy(&pending).into_owned(),
                        });
                    }
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(Msg::Output {
                name: name.clone(),
                line: String::from_utf8_lossy(&pending).into_owned(),
            });
        }
        let status = child.wait();
        let _ = tx.send(exited(name, status));
    });
    Ok(Spawned {
        pid,
        pgid: i32::try_from(pid).ok(),
    })
}

fn exited(name: String, status: std::io::Result<std::process::ExitStatus>) -> Msg {
    match status {
        Ok(s) => Msg::Exited {
            name,
            code: s.code(),
            signal: s.signal(),
            error: None,
        },
        Err(e) => Msg::Exited {
            name,
            code: None,
            signal: None,
            error: Some(e.to_string()),
        },
    }
}

/// ジョブを止める。プロセスグループがあれば子孫ごと止める。
pub fn kill(sp: &Spawned, force: bool) {
    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;
    let sig = if force {
        Signal::SIGKILL
    } else {
        Signal::SIGTERM
    };
    match sp.pgid {
        Some(g) => {
            let _ = killpg(Pid::from_raw(g), sig);
        }
        None => {
            if let Ok(p) = i32::try_from(sp.pid) {
                let _ = kill(Pid::from_raw(p), sig);
            }
        }
    }
}

/// 出力の最後の行が、入力を求めるプロンプトに見えるか。
pub fn looks_like_prompt(line: &str) -> bool {
    let t = line.trim_end();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    let ends = t.ends_with(':') || t.ends_with('?') || t.ends_with('>') || t.ends_with(']');
    let words = [
        "password",
        "passphrase",
        "[y/n]",
        "(y/n)",
        "[yes/no]",
        "(yes/no)",
        "continue",
        "press enter",
        "username",
        "login",
    ];
    ends && (words.iter().any(|w| lower.contains(w))
        || lower.ends_with("[y/n]")
        || lower.ends_with("?"))
}

#[cfg(test)]
mod tests {
    use super::looks_like_prompt;

    #[test]
    fn prompts() {
        assert!(looks_like_prompt("user@host's password:"));
        assert!(looks_like_prompt("Overwrite existing file? [y/N]"));
        assert!(looks_like_prompt("Are you sure?"));
        assert!(!looks_like_prompt("Optimizing netlist (pass 3/5)"));
        assert!(!looks_like_prompt("done"));
    }
}
