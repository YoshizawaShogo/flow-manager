//! fm のサンドボックスと、実行時のシステムコール監視。
//!
//! fm はジョブを `fm __sandbox [options] -- bash -euo pipefail -c script` として起動する。
//! この補助プロセスは:
//!
//! 1. ユーザー名前空間とマウント名前空間を作る(root 権限は不要)
//! 2. 条件(バリアント)があれば、ワークディレクトリに overlayfs を重ねる
//! 3. ワークディレクトリ・ジョブ専用の /tmp・/dev/shm だけを書き込み可能にし、
//!    それ以外のマウントをすべて読み取り専用にする
//! 4. 監視するなら ptrace でジョブのプロセスツリーのファイル操作を記録し、
//!    しないならジョブに置き換わる(exec)
//!
//! 外部コマンド(bwrap など)には頼らない。

pub mod ns;
pub mod trace;

use std::path::PathBuf;

pub use trace::TraceResult;

/// 補助プロセスの設定。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// ワークディレクトリ(書き込み可能)。
    pub root: PathBuf,
    /// ジョブ専用の /tmp にするディレクトリ。
    pub tmp: Option<PathBuf>,
    /// 監視結果の書き込み先。`None` なら監視しない。
    pub trace: Option<PathBuf>,
    /// 条件(バリアント)の overlayfs の上位層と作業用ディレクトリ。
    pub overlay: Option<(PathBuf, PathBuf)>,
    /// 名前空間を作れるかだけを確かめる。
    pub probe: bool,
    pub command: Vec<String>,
}

/// 動いている `fm` の実行ファイル。
///
/// 開いたままの TUI やセッションがあるときに `fm` を入れ替える(インストールし直す)と、Linux は元の
/// ファイルを `…/fm (deleted)` と報告する。その場合は、同じ場所に入った新しいものを使う。
pub fn current_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(replaced)
}

fn replaced(exe: PathBuf) -> PathBuf {
    if !exe.exists()
        && let Some(p) = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)"))
    {
        return PathBuf::from(p);
    }
    exe
}

impl Options {
    /// `fm __sandbox` に渡す引数(`--` とコマンドは含まない)。
    pub fn to_args(&self) -> Vec<String> {
        let mut a = vec!["--root".to_string(), self.root.display().to_string()];
        if let Some(t) = &self.tmp {
            a.push("--tmp".into());
            a.push(t.display().to_string());
        }
        if let Some(t) = &self.trace {
            a.push("--trace".into());
            a.push(t.display().to_string());
        }
        if let Some((u, w)) = &self.overlay {
            a.push("--upper".into());
            a.push(u.display().to_string());
            a.push("--overlay-work".into());
            a.push(w.display().to_string());
        }
        if self.probe {
            a.push("--probe".into());
        }
        a
    }

    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut o = Options::default();
        let mut upper = None;
        let mut work = None;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut value = || {
                it.next()
                    .cloned()
                    .ok_or_else(|| format!("{a} needs a value"))
            };
            match a.as_str() {
                "--root" => o.root = PathBuf::from(value()?),
                "--tmp" => o.tmp = Some(PathBuf::from(value()?)),
                "--trace" => o.trace = Some(PathBuf::from(value()?)),
                "--upper" => upper = Some(PathBuf::from(value()?)),
                "--overlay-work" => work = Some(PathBuf::from(value()?)),
                "--probe" => o.probe = true,
                "--" => {
                    o.command = it.cloned().collect();
                    break;
                }
                other => return Err(format!("unknown option {other}")),
            }
        }
        if let (Some(u), Some(w)) = (upper, work) {
            o.overlay = Some((u, w));
        }
        if o.root.as_os_str().is_empty() {
            return Err("--root is required".into());
        }
        if !o.probe && o.command.is_empty() {
            return Err("missing command after --".into());
        }
        Ok(o)
    }
}

/// `fm __sandbox` の本体。戻り値は終了コード。
///
/// 名前空間はプロセスがシングルスレッドのうちに作る必要があるので、起動直後に呼ぶこと。
pub fn helper_main(args: &[String]) -> i32 {
    let opts = match Options::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fm sandbox: {e}");
            return 125;
        }
    };
    if let Err(e) = ns::enter(&opts) {
        if opts.probe {
            eprintln!("{e:#}");
            return 1;
        }
        // 隔離できない環境でも、ジョブ自体は実行する(fm run が事前に確かめて警告する)。
        eprintln!("fm sandbox: running without isolation: {e:#}");
    }
    if opts.probe {
        return 0;
    }
    match &opts.trace {
        Some(out) if trace::supported() => trace::run_traced(&opts.command, out),
        _ => exec(&opts.command),
    }
}

/// `fm __enter ROOT BRANCH_DIR NAME -- COMMAND...` の本体: ブランチに入ってからコマンドに置き換わる。
/// `BRANCH_DIR` が `-` なら本体に戻る。中では `FM_BRANCH` にブランチの名前が入る
/// (シェルのプロンプトなどに使える。本体では消す)。
pub fn enter_main(args: &[String]) -> i32 {
    let Some(sep) = args.iter().position(|a| a == "--") else {
        eprintln!("fm enter: usage: __enter ROOT BRANCH_DIR NAME -- COMMAND...");
        return 125;
    };
    let [root, dir, name] = &args[..sep] else {
        eprintln!("fm enter: usage: __enter ROOT BRANCH_DIR NAME -- COMMAND...");
        return 125;
    };
    let branch = (dir != "-").then(|| std::path::Path::new(dir.as_str()));
    if let Err(e) = ns::enter_branch(std::path::Path::new(root), branch) {
        eprintln!("fm: cannot enter the branch: {e:#}");
        return 125;
    }
    let mut cmd = args[sep + 1..].to_vec();
    if cmd.is_empty() {
        cmd.push(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()));
    }
    use std::os::unix::process::CommandExt as _;
    let (prog, rest) = cmd.split_first().expect("command");
    let mut c = std::process::Command::new(prog);
    c.args(rest);
    match branch {
        Some(_) => c.env("FM_BRANCH", name),
        None => c.env_remove("FM_BRANCH"),
    };
    let err = c.exec();
    eprintln!("fm: cannot run {prog}: {err}");
    127
}

/// `fm __pty` の本体: 新しいセッションを作り、標準入力の疑似端末を制御端末にしてから
/// コマンドに置き換わる。ジョブが `/dev/tty` を開くと、この疑似端末になる。
pub fn pty_main(args: &[String]) -> i32 {
    let command: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None => args.to_vec(),
    };
    if let Err(e) = nix::unistd::setsid() {
        eprintln!("fm: cannot create a session: {e}");
        return 125;
    }
    if let Err(e) = rustix::process::ioctl_tiocsctty(std::io::stdin()) {
        eprintln!("fm: cannot attach the terminal: {e}");
        return 125;
    }
    exec(&command)
}

/// `fm __tracee` の本体: 監視される準備をしてからコマンドに置き換わる。
pub fn tracee_main(args: &[String]) -> i32 {
    let command: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => args[i + 1..].to_vec(),
        None => args.to_vec(),
    };
    trace::become_tracee();
    exec(&command)
}

fn exec(command: &[String]) -> i32 {
    use std::os::unix::process::CommandExt as _;
    let Some((prog, rest)) = command.split_first() else {
        return 125;
    };
    let err = std::process::Command::new(prog).args(rest).exec();
    eprintln!("fm sandbox: cannot run {prog}: {err}");
    127
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_binary_is_found_at_its_path() {
        assert_eq!(replaced("/x/fm (deleted)".into()), PathBuf::from("/x/fm"));
        let me = std::env::current_exe().unwrap();
        assert_eq!(replaced(me.clone()), me);
    }

    #[test]
    fn args_roundtrip() {
        let o = Options {
            root: "/w".into(),
            tmp: Some("/w/.fm/tmp/a".into()),
            trace: Some("/w/.fm/t.json".into()),
            overlay: Some(("/u".into(), "/x".into())),
            probe: false,
            command: vec!["/bin/sh".into(), "-c".into(), "echo".into()],
        };
        let mut args = o.to_args();
        args.push("--".into());
        args.extend(o.command.clone());
        assert_eq!(Options::parse(&args).unwrap(), o);
        assert!(Options::parse(&["--root".into()]).is_err());
        assert!(Options::parse(&["--root".into(), "/w".into()]).is_err());
    }
}
