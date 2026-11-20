//! ptrace による、ジョブのプロセスツリーのファイル操作の記録。
//!
//! ジョブを `fm __tracee` 経由で起動し、子孫(fork・vfork・clone)も含めてすべての
//! システムコールの入口と出口で止める。入口で引数(パス・フラグ)を読み、出口で成否を
//! 確かめて記録する。ツールを改造したり、ラッパーを書いたりする必要はない。
//!
//! 監視するのはファイルの読み書きに関わるもの:
//! `open` `openat` `openat2` `creat` `execve` `execveat` `rename*` `unlink*` `mkdir*`
//! `link*` `symlink*` `truncate`。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 監視の結果(絶対パス)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceResult {
    /// 読んだ通常ファイル。
    pub reads: BTreeSet<String>,
    /// 書いた(作った・切り詰めた・名前を変えた先の)ファイル。
    pub writes: BTreeSet<String>,
    /// 消した(名前を変えた元の)ファイル。
    pub removed: BTreeSet<String>,
    /// 実行したプログラム。
    pub execs: BTreeSet<String>,
}

pub fn supported() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

/// 監視される側の準備: 親(監視する側)に止めてもらう。
pub fn become_tracee() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let _ = nix::sys::ptrace::traceme();
        let _ = nix::sys::signal::raise(nix::sys::signal::Signal::SIGSTOP);
    }
}

/// `command` を監視しながら実行し、結果を `out` に書く。戻り値は終了コード。
pub fn run_traced(command: &[String], out: &Path) -> i32 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        match imp::run(command) {
            Ok((code, result)) => {
                if let Ok(text) = serde_json::to_string_pretty(&result) {
                    let _ = std::fs::write(out, text + "\n");
                }
                code
            }
            Err(e) => {
                eprintln!("fm sandbox: tracing failed ({e:#}); running without it");
                crate::exec(command)
            }
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = out;
        crate::exec(command)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Read,
    Write,
    Remove,
    Exec,
}

/// 字句的な正規化(`a/./b/../c` → `a/c`)。
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod imp {
    use std::fs::File;
    use std::os::unix::fs::FileExt as _;

    use anyhow::Context as _;
    use nix::sys::ptrace::{self, Options};
    use nix::sys::signal::Signal;
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    use super::*;

    // x86_64 のシステムコール番号。
    const SYS_OPEN: u64 = 2;
    const SYS_TRUNCATE: u64 = 76;
    const SYS_RENAME: u64 = 82;
    const SYS_MKDIR: u64 = 83;
    const SYS_CREAT: u64 = 85;
    const SYS_LINK: u64 = 86;
    const SYS_UNLINK: u64 = 87;
    const SYS_SYMLINK: u64 = 88;
    const SYS_EXECVE: u64 = 59;
    const SYS_OPENAT: u64 = 257;
    const SYS_MKDIRAT: u64 = 258;
    const SYS_UNLINKAT: u64 = 263;
    const SYS_RENAMEAT: u64 = 264;
    const SYS_LINKAT: u64 = 265;
    const SYS_SYMLINKAT: u64 = 266;
    const SYS_RENAMEAT2: u64 = 316;
    const SYS_EXECVEAT: u64 = 322;
    const SYS_OPENAT2: u64 = 437;

    const AT_FDCWD: i32 = -100;
    const O_ACCMODE: u64 = 0o3;
    const O_CREAT: u64 = 0o100;
    const O_TRUNC: u64 = 0o1000;
    const O_DIRECTORY: u64 = 0o200000;

    /// 入口で読んだ、出口で確定させる操作。
    type Pending = Vec<(Op, PathBuf)>;

    pub fn run(command: &[String]) -> anyhow::Result<(i32, TraceResult)> {
        let exe = std::env::current_exe().context("cannot locate fm")?;
        let child = std::process::Command::new(exe)
            .arg("__tracee")
            .arg("--")
            .args(command)
            .spawn()
            .context("cannot start the job")?;
        let root = Pid::from_raw(i32::try_from(child.id())?);
        // 監視される側は自分で SIGSTOP して待っている。
        match waitpid(root, None)? {
            WaitStatus::Stopped(_, Signal::SIGSTOP) => {}
            other => anyhow::bail!("unexpected first stop: {other:?}"),
        }
        ptrace::setoptions(
            root,
            Options::PTRACE_O_TRACESYSGOOD
                | Options::PTRACE_O_TRACEFORK
                | Options::PTRACE_O_TRACEVFORK
                | Options::PTRACE_O_TRACECLONE
                | Options::PTRACE_O_TRACEEXEC
                | Options::PTRACE_O_EXITKILL,
        )?;
        ptrace::syscall(root, None)?;

        let mut result = TraceResult::default();
        let mut in_syscall: HashMap<Pid, Option<Pending>> = HashMap::new();
        in_syscall.insert(root, None);
        let mut exit_code = 1;
        loop {
            let status = match waitpid(None, Some(WaitPidFlag::__WALL)) {
                Ok(s) => s,
                Err(nix::errno::Errno::ECHILD) => break,
                Err(nix::errno::Errno::EINTR) => continue,
                Err(e) => return Err(e.into()),
            };
            match status {
                WaitStatus::PtraceSyscall(pid) => {
                    let slot = in_syscall.entry(pid).or_insert(None);
                    match slot.take() {
                        None => {
                            // 入口: 引数を読む。
                            *slot = Some(entry(pid).unwrap_or_default());
                        }
                        Some(pending) => {
                            // 出口: 成功したものだけ記録する。
                            if let Ok(regs) = ptrace::getregs(pid)
                                && (regs.rax as i64) >= 0
                            {
                                record(&mut result, pending);
                            }
                        }
                    }
                    let _ = ptrace::syscall(pid, None);
                }
                WaitStatus::PtraceEvent(pid, _, _) => {
                    let _ = ptrace::syscall(pid, None);
                }
                WaitStatus::Stopped(pid, sig) => {
                    if let std::collections::hash_map::Entry::Vacant(e) = in_syscall.entry(pid) {
                        // 新しく生まれた子の最初の停止。シグナルは渡さない。
                        e.insert(None);
                        let _ = ptrace::syscall(pid, None);
                    } else {
                        let _ = ptrace::syscall(pid, Some(sig));
                    }
                }
                WaitStatus::Exited(pid, code) => {
                    in_syscall.remove(&pid);
                    if pid == root {
                        exit_code = code;
                    }
                }
                WaitStatus::Signaled(pid, sig, _) => {
                    in_syscall.remove(&pid);
                    if pid == root {
                        exit_code = 128 + sig as i32;
                    }
                }
                _ => {}
            }
        }
        drop(child);
        Ok((exit_code, result))
    }

    fn entry(pid: Pid) -> anyhow::Result<Pending> {
        let regs = ptrace::getregs(pid)?;
        let (a0, a1, a2, a3) = (regs.rdi, regs.rsi, regs.rdx, regs.r10);
        let path = |dirfd: Option<u64>, addr: u64| -> Option<PathBuf> {
            let s = read_string(pid, addr)?;
            resolve(pid, dirfd.map(|d| d as i32).unwrap_or(AT_FDCWD), &s)
        };
        let open_op = |flags: u64| {
            if flags & (O_CREAT | O_TRUNC) != 0 || flags & O_ACCMODE != 0 {
                Some(Op::Write)
            } else if flags & O_DIRECTORY != 0 {
                None
            } else {
                Some(Op::Read)
            }
        };
        let mut out = Vec::new();
        let mut push = |op: Option<Op>, p: Option<PathBuf>| {
            if let (Some(op), Some(p)) = (op, p) {
                out.push((op, p));
            }
        };
        match regs.orig_rax {
            SYS_OPEN => push(open_op(a1), path(None, a0)),
            SYS_OPENAT => push(open_op(a2), path(Some(a0), a1)),
            SYS_OPENAT2 => {
                let flags = read_u64(pid, a2).unwrap_or(0);
                push(open_op(flags), path(Some(a0), a1));
            }
            SYS_CREAT | SYS_TRUNCATE | SYS_MKDIR => push(Some(Op::Write), path(None, a0)),
            SYS_MKDIRAT => push(Some(Op::Write), path(Some(a0), a1)),
            SYS_UNLINK => push(Some(Op::Remove), path(None, a0)),
            SYS_UNLINKAT => push(Some(Op::Remove), path(Some(a0), a1)),
            SYS_RENAME => {
                push(Some(Op::Remove), path(None, a0));
                push(Some(Op::Write), path(None, a1));
            }
            SYS_RENAMEAT | SYS_RENAMEAT2 => {
                push(Some(Op::Remove), path(Some(a0), a1));
                push(Some(Op::Write), path(Some(a2), a3));
            }
            SYS_LINK | SYS_SYMLINK => push(Some(Op::Write), path(None, a1)),
            SYS_LINKAT => push(Some(Op::Write), path(Some(a2), a3)),
            SYS_SYMLINKAT => push(Some(Op::Write), path(Some(a1), a2)),
            SYS_EXECVE => push(Some(Op::Exec), path(None, a0)),
            SYS_EXECVEAT => push(Some(Op::Exec), path(Some(a0), a1)),
            _ => {}
        }
        Ok(out)
    }

    fn record(result: &mut TraceResult, pending: Pending) {
        for (op, p) in pending {
            let s = p.to_string_lossy().into_owned();
            match op {
                Op::Read => {
                    if p.is_file() {
                        result.reads.insert(s);
                    }
                }
                Op::Write => {
                    result.removed.remove(&s);
                    result.writes.insert(s);
                }
                Op::Remove => {
                    result.writes.remove(&s);
                    result.removed.insert(s);
                }
                Op::Exec => {
                    result.execs.insert(s);
                }
            }
        }
    }

    /// 相対パスを、プロセスのカレントディレクトリか dirfd の指す場所を基準に絶対パスにする。
    fn resolve(pid: Pid, dirfd: i32, path: &str) -> Option<PathBuf> {
        let p = Path::new(path);
        if p.is_absolute() {
            return Some(normalize(p));
        }
        let base = if dirfd == AT_FDCWD {
            std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?
        } else {
            std::fs::read_link(format!("/proc/{pid}/fd/{dirfd}")).ok()?
        };
        Some(normalize(&base.join(p)))
    }

    fn read_string(pid: Pid, addr: u64) -> Option<String> {
        if addr == 0 {
            return None;
        }
        let mem = File::open(format!("/proc/{pid}/mem")).ok()?;
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        let mut off = addr;
        while out.len() < 4096 {
            let n = mem.read_at(&mut buf, off).ok()?;
            if n == 0 {
                break;
            }
            if let Some(end) = buf[..n].iter().position(|&b| b == 0) {
                out.extend_from_slice(&buf[..end]);
                return Some(String::from_utf8_lossy(&out).into_owned());
            }
            out.extend_from_slice(&buf[..n]);
            off += n as u64;
        }
        None
    }

    fn read_u64(pid: Pid, addr: u64) -> Option<u64> {
        let mem = File::open(format!("/proc/{pid}/mem")).ok()?;
        let mut buf = [0u8; 8];
        mem.read_exact_at(&mut buf, addr).ok()?;
        Some(u64::from_ne_bytes(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    }
}
