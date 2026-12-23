//! 同じ利用者が、このマシンで今どれだけ動かしているか。
//!
//! `-j` は 1 つの実行の中の上限なので、実行を重ねると合計はそれを超える。取り合うのはフォルダでもブランチでも
//! なく CPU なので、利用者ごと・マシンごとに数える。実行は、動いている間だけ札(ファイル)を置く。止めたり
//! 待たせたりはせず、始める前に知らせるためだけに使う。
//!
//! 札はロックしておく。落ちた実行のロックは OS が外すので、残った札は数えない。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read as _, Seek as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

use crate::Workspace;

/// 動いている実行 1 つ分。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    /// ワークディレクトリ。
    pub root: PathBuf,
    /// ブランチの名前(本体なら `main`)。
    pub branch: String,
    /// 同時に動かしうるジョブの数(`-j` と、残りのジョブの数の小さい方)。
    pub jobs: usize,
}

impl Load {
    /// どこの実行か。同じフローなら、ブランチの名前だけにする。
    pub fn place(&self, ws: &Workspace) -> String {
        if self.root == ws.root {
            return self.branch.clone();
        }
        let dir = self.root.file_name().unwrap_or_default().to_string_lossy();
        format!("{dir}/{}", self.branch)
    }
}

/// 札の置き場所。ほかの人には見せず、自分のものだけを使う。
fn dir() -> Option<PathBuf> {
    let me = rustix::process::getuid().as_raw();
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_dir());
    let dir = match base {
        Some(b) => b.join("fm-load"),
        None => std::env::temp_dir().join(format!("fm-load-{me}")),
    };
    let _ = DirBuilder::new().mode(0o700).create(&dir);
    // /tmp に、ほかの人が同じ名前で用意したものは使わない。
    let m = fs::symlink_metadata(&dir).ok()?;
    (m.is_dir() && m.uid() == me).then_some(dir)
}

/// 動いている間、持っておく札。手放すと消える。
#[derive(Debug)]
pub struct Ticket {
    path: PathBuf,
    file: File,
    load: Load,
}

impl Ticket {
    /// 札を置く。置けなくても実行には困らないので、`None` を返すだけ。
    pub fn put(ws: &Workspace, jobs: usize) -> Option<Self> {
        Self::put_in(&dir()?, ws, jobs)
    }

    fn put_in(dir: &Path, ws: &Workspace, jobs: usize) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{}-{n}-{}", std::process::id(), crate::hash::now_ms());
        let path = dir.join(name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()?;
        flock(&file, FlockOperation::LockExclusive).ok()?;
        let branch = crate::branch::current(ws).map_or(crate::merge::MAIN.into(), |b| b.name);
        let mut t = Self {
            path,
            file,
            load: Load {
                root: ws.root.clone(),
                branch,
                jobs,
            },
        };
        t.write();
        Some(t)
    }

    /// 残りが減ったときなどに、数を直す。
    pub fn set(&mut self, jobs: usize) {
        if self.load.jobs != jobs {
            self.load.jobs = jobs;
            self.write();
        }
    }

    fn write(&mut self) {
        let text = serde_json::to_string(&self.load).unwrap_or_default();
        let _ = self.file.rewind();
        let _ = self.file.write_all(text.as_bytes());
        let _ = self.file.set_len(text.len() as u64);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // 起動中の子が同じファイルを持っていても外れるように、はっきり外す(`lock` を参照)。
        let _ = flock(&self.file, FlockOperation::Unlock);
    }
}

/// 今動いている、自分の実行の全部。
pub fn running() -> Vec<Load> {
    dir().map(|d| running_in(&d)).unwrap_or_default()
}

fn running_in(dir: &Path) -> Vec<Load> {
    let mut out: Vec<Load> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let mut f = File::open(e.path()).ok()?;
            if flock(&f, FlockOperation::NonBlockingLockShared).is_ok() {
                // 持ち主がいない: 落ちた実行の残り。置いた直後(ロックの前)のものは消さない。
                let old = e.metadata().and_then(|m| m.modified()).ok()?;
                if old.elapsed().is_ok_and(|t| t.as_secs() > 60) {
                    let _ = fs::remove_file(e.path());
                }
                return None;
            }
            let mut s = String::new();
            f.read_to_string(&mut s).ok()?;
            serde_json::from_str(&s).ok()
        })
        .collect();
    out.sort_by(|a, b| (&a.root, &a.branch).cmp(&(&b.root, &b.branch)));
    out
}

/// このマシンの CPU の数。
pub fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// これから `jobs` 個まで動かすと、ほかの実行と合わせて最大いくつになるか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Together {
    pub total: usize,
    pub over: bool,
    /// ほかの実行の内訳(`8 in add_range, 2 in other/main`)。
    pub others: String,
}

/// ほかに動いているものがなければ `None`。
pub fn together(ws: &Workspace, others: &[Load], jobs: usize) -> Option<Together> {
    let sum: usize = others.iter().map(|l| l.jobs).sum();
    if sum == 0 {
        return None;
    }
    let mut by: Vec<(String, usize)> = Vec::new();
    for l in others.iter().filter(|l| l.jobs > 0) {
        let place = l.place(ws);
        match by.iter_mut().find(|(p, _)| *p == place) {
            Some((_, n)) => *n += l.jobs,
            None => by.push((place, l.jobs)),
        }
    }
    // 多い順に 3 つまで書き、残りはまとめる。
    by.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let rest: usize = by.iter().skip(3).map(|(_, n)| n).sum();
    let mut by: Vec<String> = by
        .iter()
        .take(3)
        .map(|(p, n)| format!("{n} in {p}"))
        .collect();
    if rest > 0 {
        by.push(format!("{rest} elsewhere"));
    }
    Some(Together {
        total: sum + jobs,
        over: sum + jobs > cpus(),
        others: by.join(", "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_the_runs_that_are_alive() {
        let dir = tempfile::tempdir().unwrap();
        let ws = |p: &str| Workspace {
            root: p.into(),
            variant: None,
        };
        let here = ws("/proj/a");
        assert_eq!(together(&here, &running_in(dir.path()), 8), None);
        let mut a = Ticket::put_in(dir.path(), &here, 8).unwrap();
        let b = Ticket::put_in(dir.path(), &ws("/proj/b"), 2).unwrap();
        // 落ちた実行の残り(だれもロックしていない)は数えない。
        fs::write(dir.path().join("dead"), fs::read(&a.path).unwrap()).unwrap();
        let t = together(&here, &running_in(dir.path()), 8).unwrap();
        assert_eq!((t.total, t.others.as_str()), (18, "8 in main, 2 in b/main"));
        assert_eq!(t.over, 18 > cpus());
        let more: Vec<Load> = (1..=5)
            .map(|k| Load {
                root: format!("/p/d{k}").into(),
                branch: "main".into(),
                jobs: k,
            })
            .collect();
        let t = together(&here, &more, 1).unwrap();
        assert_eq!(
            t.others,
            "5 in d5/main, 4 in d4/main, 3 in d3/main, 3 elsewhere"
        );
        a.set(1);
        assert_eq!(running_in(dir.path())[0].jobs, 1);
        drop(b);
        drop(a);
        assert!(running_in(dir.path()).is_empty());
    }
}
