//! ジョブのプロセスを起動し、出力をログと通知に流す。
//!
//! - Run ブロックは 1 つのスクリプトとして `bash -euo pipefail -c` で実行する(途中の行の失敗・
//!   未定義の変数・パイプの途中の失敗で止まる)
//! - 標準出力と標準エラーは 1 本のパイプにまとめて出力順を保つ(ログに制御文字が混ざらない)
//! - 標準入力は fm が握る疑似端末で、ジョブの制御端末にもなる。`/dev/tty` を直接読む
//!   プログラム(ssh のパスワード入力など)もここを読むので、入力待ちを検出でき、
//!   fm(TUI)から入力を送れる
//!
//! 入力待ちは文字列からは推測しない。ジョブのプロセスが、この疑似端末に対する `read` で
//! 止まっていることを `/proc` で確かめたときだけ「入力待ち」とする。

use std::fs::File;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::run::Msg;

/// Run ブロックを実行するシェル。`set -euo pipefail` を最初から有効にして動かす。
pub const SHELL: &str = "/bin/bash";

/// 疑似端末の既定の大きさ。
const PTY_ROWS: u16 = 24;
const PTY_COLS: u16 = 120;

/// 起動するジョブ。
pub struct JobSpec<'a> {
    pub name: &'a str,
    pub script: String,
    pub root: &'a Path,
    pub env: Vec<(String, String)>,
    pub log_path: PathBuf,
    /// サンドボックスで実行するときの起動方法。`None` なら直接実行。
    pub wrapper: Option<Wrapper>,
    /// セッションと制御端末を用意する補助プログラム(`fm` 自身。`fm __pty -- …` で呼ぶ)。
    /// `None` なら疑似端末は標準入力にだけつなぐ(`/dev/tty` は使えない)。
    pub pty_helper: Option<PathBuf>,
}

/// サンドボックスなどの起動用ラッパー(`program args… -- bash -euo pipefail -c script`)。
#[derive(Debug, Clone)]
pub struct Wrapper {
    pub program: PathBuf,
    pub args: Vec<String>,
}

pub struct Spawned {
    pub pid: u32,
    /// プロセスグループ(= セッション)。停止するときに子孫ごと止める。
    pub pgid: i32,
    /// 疑似端末の親側(ここに書くとジョブの入力になる)。
    pub input: File,
    /// 疑似端末の子側のデバイス番号(入力待ちの検出に使う)。
    pub tty_rdev: u64,
}

pub fn spawn(spec: JobSpec<'_>, tx: Sender<Msg>) -> std::io::Result<Spawned> {
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    if let Some(helper) = &spec.pty_helper {
        // fm __pty: 新しいセッションを作り、標準入力の疑似端末を制御端末にしてから実行する。
        argv.extend([helper.clone().into(), "__pty".into(), "--".into()]);
    }
    if let Some(w) = &spec.wrapper {
        argv.push(w.program.clone().into());
        argv.extend(w.args.iter().map(Into::into));
        argv.push("--".into());
    }
    argv.extend([
        SHELL.into(),
        "-euo".into(),
        "pipefail".into(),
        "-c".into(),
        spec.script.clone().into(),
    ]);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if spec.pty_helper.is_none() {
        // 補助プログラムがセッションを作らない場合も、子孫ごと止められるようにする。
        cmd.process_group(0);
    }
    cmd.current_dir(spec.root);
    cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));

    let winsize = nix::pty::Winsize {
        ws_row: PTY_ROWS,
        ws_col: PTY_COLS,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(&winsize, None).map_err(std::io::Error::from)?;
    let master = File::from(pty.master);
    let slave = File::from(pty.slave);
    let tty_rdev = slave.metadata()?.rdev();

    let log = Arc::new(Mutex::new(File::create(&spec.log_path)?));
    let (reader, writer) = std::io::pipe()?;
    cmd.stdin(Stdio::from(slave))
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = cmd.spawn()?;
    // 子側の端末とパイプの書き込み側を親が持ったままだと EOF にならないので、Command ごと手放す。
    drop(cmd);
    let pid = child.id();
    let name = spec.name.to_string();

    // ターミナルに直接書かれた出力(パスワードのプロンプトや、入力のエコーなど)。
    let tty_reader = master.try_clone()?;
    {
        let (tx, log, name) = (tx.clone(), Arc::clone(&log), name.clone());
        std::thread::spawn(move || pump(tty_reader, &tx, &log, &name));
    }
    std::thread::spawn(move || {
        pump(reader, &tx, &log, &name);
        let status = child.wait();
        let _ = tx.send(exited(name, status));
    });
    Ok(Spawned {
        pid,
        pgid: i32::try_from(pid).unwrap_or(0),
        input: master,
        tty_rdev,
    })
}

/// 読めるだけ読み、ログに書き、行ごとに通知する。改行のない末尾も変化として知らせる。
fn pump(mut reader: impl std::io::Read, tx: &Sender<Msg>, log: &Mutex<File>, name: &str) {
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        // 疑似端末は、子が全員終わると EIO を返す。
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if let Ok(mut f) = log.lock() {
            let _ = f.write_all(&buf[..n]);
        }
        pending.extend_from_slice(&buf[..n]);
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1])
                .trim_end_matches('\r')
                .to_string();
            let _ = tx.send(Msg::Output {
                name: name.to_string(),
                line: text,
            });
        }
        if !pending.is_empty() {
            let _ = tx.send(Msg::Partial {
                name: name.to_string(),
                text: String::from_utf8_lossy(&pending).into_owned(),
            });
        }
    }
    if !pending.is_empty() {
        let _ = tx.send(Msg::Output {
            name: name.to_string(),
            line: String::from_utf8_lossy(&pending).into_owned(),
        });
    }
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

/// ジョブを止める。セッション(プロセスグループ)ごと止める。
pub fn kill(sp: &Spawned, force: bool) {
    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;
    let sig = if force {
        Signal::SIGKILL
    } else {
        Signal::SIGTERM
    };
    if killpg(Pid::from_raw(sp.pgid), sig).is_err()
        && let Ok(p) = i32::try_from(sp.pid)
    {
        // セッションを作る前(起動直後)ならプロセスだけ止める。
        let _ = kill(Pid::from_raw(p), sig);
    }
}

/// ジョブのどれかのプロセスが、疑似端末からの読み込みで止まっていれば、その説明を返す。
pub fn waiting_for_input(sp: &Spawned) -> Option<String> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Some(stat) = proc_stat(pid) else {
            continue;
        };
        if stat.pgrp != sp.pgid {
            continue;
        }
        let Some(fd) = blocked_read_fd(pid) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(format!("/proc/{pid}/fd/{fd}")) else {
            continue;
        };
        let rdev = meta.rdev();
        // `/dev/tty` から開いた fd は、そのプロセスの制御端末を指す。
        let ours = rdev == sp.tty_rdev
            || (dev_parts(rdev) == (DEV_TTY_MAJOR, DEV_TTY_MINOR)
                && tty_nr_parts(stat.tty_nr) == dev_parts(sp.tty_rdev));
        if ours {
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            return Some(format!(
                "{} (pid {pid}) is reading from the terminal",
                comm.trim()
            ));
        }
    }
    None
}

struct ProcStat {
    pgrp: i32,
    /// 制御端末(`/proc/<pid>/stat` の符号化のまま)。
    tty_nr: u64,
}

/// `/proc/<pid>/stat` の必要な欄。
fn proc_stat(pid: i32) -> Option<ProcStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm は括弧の中に空白を含みうるので、最後の ')' の後ろから数える。
    // 残りは state ppid pgrp session tty_nr …
    let rest: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    Some(ProcStat {
        pgrp: rest.get(2)?.parse().ok()?,
        tty_nr: rest.get(4)?.parse().ok()?,
    })
}

/// `/dev/tty` のデバイス番号。
const DEV_TTY_MAJOR: u64 = 5;
const DEV_TTY_MINOR: u64 = 0;

/// Linux の dev_t を (major, minor) に分ける。
fn dev_parts(dev: u64) -> (u64, u64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major, minor)
}

/// `/proc/<pid>/stat` の tty_nr を (major, minor) に分ける。
fn tty_nr_parts(tty: u64) -> (u64, u64) {
    ((tty >> 8) & 0xfff, (tty & 0xff) | ((tty >> 12) & 0xfff00))
}

/// 読み込み系のシステムコールで止まっていれば、その対象の fd。
fn blocked_read_fd(pid: i32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/syscall")).ok()?;
    let mut fields = text.split_whitespace();
    let nr: u64 = fields.next()?.parse().ok()?;
    let arg0 = fields.next()?;
    if !READ_SYSCALLS.contains(&nr) {
        return None;
    }
    u64::from_str_radix(arg0.trim_start_matches("0x"), 16).ok()
}

/// read・pread64・readv(x86_64)。ほかのアーキテクチャでは検出しない。
#[cfg(target_arch = "x86_64")]
const READ_SYSCALLS: [u64; 3] = [0, 17, 19];
#[cfg(not(target_arch = "x86_64"))]
const READ_SYSCALLS: [u64; 0] = [];

/// ジョブに入力を送る。
pub fn send_input(sp: &mut Spawned, data: &[u8]) -> std::io::Result<()> {
    sp.input.write_all(data)?;
    sp.input.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_process_group_of_self() {
        let me = i32::try_from(std::process::id()).unwrap();
        let pg = nix::unistd::getpgrp().as_raw();
        assert_eq!(proc_stat(me).map(|s| s.pgrp), Some(pg));
    }

    #[test]
    fn device_numbers() {
        // /dev/pts/3 は (136, 3)。
        let rdev = (136u64 << 8) | 3;
        assert_eq!(dev_parts(rdev), (136, 3));
        assert_eq!(tty_nr_parts((136 << 8) | 3), (136, 3));
        assert_eq!(tty_nr_parts((136 << 8) | (2 << 20) | 5), (136, 0x205));
    }
}
