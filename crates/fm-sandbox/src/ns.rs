//! 名前空間とマウントの準備。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};
use nix::unistd::{getgid, getuid};

/// サンドボックスに入る。成功すると、このプロセス(とその子)からは書き込み可能な場所が
/// ワークディレクトリ・ジョブ専用の /tmp・/dev/shm だけになる。
pub fn enter(opts: &crate::Options) -> anyhow::Result<()> {
    let cwd = std::env::current_dir().ok();
    let uid = getuid();
    let gid = getgid();
    unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS).context(
        "cannot create a user and mount namespace (unprivileged user namespaces may be disabled)",
    )?;
    // 自分の uid/gid だけを同じ番号に対応づける(ジョブが作るファイルの所有者は変わらない)。
    let _ = fs::write("/proc/self/setgroups", "deny");
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).context("cannot write uid_map")?;
    fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).context("cannot write gid_map")?;
    // ここでの変更を元の名前空間に伝えない。
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .context("cannot make mounts private")?;

    let root = &opts.root;
    if let Some((upper, work)) = &opts.overlay {
        fs::create_dir_all(upper)?;
        fs::create_dir_all(work)?;
        // overlay を重ねると元の .fm が隠れるので、先に開いておき、後でその実体を重ね直す。
        let fm = root.join(".fm");
        let fm_dir = fs::File::open(&fm).ok();
        let data = format!(
            "lowerdir={},upperdir={},workdir={}",
            escape(root),
            escape(upper),
            escape(work)
        );
        mount(
            Some("overlay"),
            root,
            Some("overlay"),
            MsFlags::empty(),
            Some(data.as_str()),
        )
        .context("cannot mount the variant overlay")?;
        // fm の状態(Enable の要求など)は上位層ではなく元の .fm に書く。
        if let Some(dir) = fm_dir {
            use std::os::fd::AsRawFd as _;
            let src = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            bind(&src, &fm)?;
        }
    }

    let mut writable: Vec<PathBuf> = vec![root.clone()];
    bind(root, root)?;
    if let Some(tmp) = &opts.tmp {
        fs::create_dir_all(tmp)?;
        // ワークディレクトリが /tmp の下にあると、/tmp を差し替えると隠れてしまう。
        // 先に開いておき、新しい /tmp の中の同じ場所に重ね直す。
        let keep = if root.starts_with("/tmp") {
            Some(fs::File::open(root)?)
        } else {
            None
        };
        bind(tmp, Path::new("/tmp"))?;
        if let Some(dir) = keep {
            use std::os::fd::AsRawFd as _;
            fs::create_dir_all(root)?;
            bind(
                &PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())),
                root,
            )?;
        }
        writable.push(PathBuf::from("/tmp"));
    }
    let shm = Path::new("/dev/shm");
    if shm.is_dir() && bind(shm, shm).is_ok() {
        writable.push(shm.to_path_buf());
    }

    for mp in mount_points()? {
        let keep = writable.iter().any(|w| mp.starts_with(w))
            || ["/proc", "/sys", "/dev/pts"]
                .iter()
                .any(|p| mp.starts_with(p));
        if !keep {
            // ロックされたマウントなどは読み取り専用にできないことがあるが、続ける。
            let _ = remount_readonly(&mp);
        }
    }
    // カレントディレクトリは重ねる前のマウント(読み取り専用になった側)を指したままなので、入り直す。
    if let Some(d) = cwd {
        std::env::set_current_dir(&d).with_context(|| format!("cannot enter {}", d.display()))?;
    }
    Ok(())
}

/// ブランチに入る: 自分だけのマウント名前空間で、ブランチのディレクトリを本体と同じパスに見せる
/// (root 権限は要らない)。`branch` が `None` なら本体を見せる。
///
/// ブランチの中では、本体を `<ワークディレクトリ>/.fm/main` にも見せておく。すでにブランチの中に
/// いるときは、そこから見える本体を元に重ね直す(前のマウントは外さず、上に重ねる。外すには
/// 特権が要るため)。新しい名前空間はこのプロセスだけのものなので、元のブランチで動いている
/// ジョブには影響しない。切り替えるたびに名前空間が 1 段深くなる(Linux の上限は 32 段)。
pub fn enter_branch(root: &Path, branch: Option<&Path>) -> anyhow::Result<()> {
    let cwd = std::env::current_dir().ok();
    let inside = root.join(".fm").join("branch.json").exists();
    // 本体の見えている場所(ブランチの中なら .fm/main)。
    let main_src = if inside {
        root.join(".fm").join("main")
    } else {
        root.to_path_buf()
    };
    let uid = getuid();
    let gid = getgid();
    unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS).context(
        "cannot create a user and mount namespace (unprivileged user namespaces may be disabled)",
    )?;
    let _ = fs::write("/proc/self/setgroups", "deny");
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).context("cannot write uid_map")?;
    fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).context("cannot write gid_map")?;
    make_private()?;
    // 重ねると隠れるので、本体を先に開いておく。
    // 中を一覧できないフォルダでも通れるように、場所だけを指すものとして開く。
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut as_place = fs::OpenOptions::new();
    as_place
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_PATH.bits());
    let main = as_place.open(&main_src).with_context(|| {
        format!(
            "cannot open the main work directory at {}",
            main_src.display()
        )
    })?;
    use std::os::fd::AsRawFd as _;
    let main_fd = PathBuf::from(format!("/proc/self/fd/{}", main.as_raw_fd()));
    match branch {
        Some(dir) => {
            let _ = fs::create_dir_all(dir.join(".fm").join("main"));
            bind(dir, root)?;
            let mp = root.join(".fm").join("main");
            if mp.is_dir() {
                bind_one(&main_fd, &mp)?;
            }
        }
        None => bind_one(&main_fd, root)?,
    }
    // カレントディレクトリは重ねる前のものを指したままなので、入り直す
    // (その場所がなければ、ワークディレクトリの先頭に)。
    let target = match cwd {
        Some(d) if d.starts_with(root) && d.is_dir() => d,
        Some(d) if !d.starts_with(root) => d,
        _ => root.to_path_buf(),
    };
    std::env::set_current_dir(&target)
        .or_else(|_| std::env::set_current_dir(root))
        .with_context(|| format!("cannot enter {}", target.display()))?;
    Ok(())
}

/// 再帰しない bind(その場所に重なっているマウントは含めない。本体の上に重ねたブランチ自身を
/// 連れてこないように)。
fn bind_one(src: &Path, dst: &Path) -> anyhow::Result<()> {
    mount(Some(src), dst, None::<&str>, MsFlags::MS_BIND, None::<&str>)
        .with_context(|| format!("cannot bind {} to {}", src.display(), dst.display()))
}

fn make_private() -> anyhow::Result<()> {
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .context("cannot make mounts private")
}

fn bind(src: &Path, dst: &Path) -> anyhow::Result<()> {
    mount(
        Some(src),
        dst,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .with_context(|| format!("cannot bind {} to {}", src.display(), dst.display()))
}

fn remount_readonly(mp: &Path) -> nix::Result<()> {
    // nix の方は、musl で使える値が足りない(ST_RELATIME がない)。
    use rustix::fs::StatVfsMountFlags as Have;
    let st = rustix::fs::statvfs(mp).map_err(|e| nix::Error::from_raw(e.raw_os_error()))?;
    let f = st.f_flag;
    let mut flags = MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY;
    // ユーザー名前空間では、既存のフラグを外すような再マウントは拒否されるので引き継ぐ。
    for (fs_flag, ms_flag) in [
        (Have::NOSUID, MsFlags::MS_NOSUID),
        (Have::NODEV, MsFlags::MS_NODEV),
        (Have::NOEXEC, MsFlags::MS_NOEXEC),
        (Have::NOATIME, MsFlags::MS_NOATIME),
        (Have::NODIRATIME, MsFlags::MS_NODIRATIME),
        (Have::RELATIME, MsFlags::MS_RELATIME),
    ] {
        if f.contains(fs_flag) {
            flags |= ms_flag;
        }
    }
    mount(None::<&str>, mp, None::<&str>, flags, None::<&str>)
}

/// 現在のマウントポイントの一覧(/proc/self/mountinfo の 5 列目)。
fn mount_points() -> anyhow::Result<Vec<PathBuf>> {
    let text = fs::read_to_string("/proc/self/mountinfo")?;
    let mut out: Vec<PathBuf> = text
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|p| PathBuf::from(unescape(p)))
        .collect();
    out.dedup();
    Ok(out)
}

/// mountinfo の `\040` などの 8 進エスケープを戻す。
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// overlayfs のオプション中で特別な意味を持つ文字をエスケープする。
fn escape(p: &Path) -> String {
    p.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace(',', "\\,")
        .replace(':', "\\:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_mountinfo() {
        assert_eq!(unescape("/mnt/my\\040disk"), "/mnt/my disk");
        assert_eq!(unescape("/plain"), "/plain");
    }
}
