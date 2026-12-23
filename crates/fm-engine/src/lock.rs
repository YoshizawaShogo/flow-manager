//! ジョブごとのロック(`.fm/locks/<ジョブ>.lock`)。
//!
//! 複数の端末から同時に実行しても、同じジョブを 2 つの実行が同時に動かさないようにする。
//! `flock` を使うので、ロックを持ったプロセスが落ちれば OS が外す(古いロックが残らない)。
//! ファイルの中身は、持っている実行の説明(表示用)。

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

use crate::workspace::Workspace;

/// 持っている間、そのジョブを他の実行が動かせない。手放すと(drop)外れる。
#[derive(Debug)]
pub struct JobLock {
    file: File,
}

#[derive(Debug)]
pub enum TryLock {
    Acquired(JobLock),
    /// 他の実行が持っている(その説明)。
    Held(String),
}

pub fn locks_dir(ws: &Workspace) -> PathBuf {
    ws.state_dir().join("locks")
}

impl JobLock {
    /// 待たずに取る。`holder` は、他の実行に見せる自分の説明。
    pub fn try_acquire(ws: &Workspace, name: &str, holder: &str) -> anyhow::Result<TryLock> {
        let dir = locks_dir(ws);
        fs::create_dir_all(&dir)?;
        let mut file = open(&dir.join(format!("{name}.lock")))?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                file.set_len(0)?;
                file.rewind()?;
                file.write_all(holder.as_bytes())?;
                Ok(TryLock::Acquired(Self { file }))
            }
            Err(Errno::WOULDBLOCK) => {
                let mut s = String::new();
                let _ = file.read_to_string(&mut s);
                Ok(TryLock::Held(s.trim().to_string()))
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// プール `pool` の空いている枠を 1 つ取る(`size` 個まで)。空きがなければ `None`。
/// 枠ごとにロックのファイルを使うので、別の実行とも数を分け合える。
pub fn pool_slot(
    ws: &Workspace,
    pool: &str,
    size: usize,
    holder: &str,
) -> anyhow::Result<Option<JobLock>> {
    // ジョブの名前に `-` は使えないので、ジョブのロックとは重ならない。
    for i in 0..size {
        if let TryLock::Acquired(l) = JobLock::try_acquire(ws, &format!("pool-{pool}-{i}"), holder)?
        {
            return Ok(Some(l));
        }
    }
    Ok(None)
}

impl Drop for JobLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        unlock(&self.file);
    }
}

/// 閉じるのに任せず、はっきり外す。別のジョブを起動している最中は、その子が exec するまで同じファイルを
/// 持っているので、閉じただけではロックが少しの間残る。
fn unlock(file: &File) {
    let _ = flock(file, FlockOperation::Unlock);
}

/// `.fm/state.jsonl` を使っている間の共有ロック。書き直し(compaction)は、ほかに誰も
/// 使っていないとき(排他にできたとき)だけ行う。
#[derive(Debug)]
pub struct StateLock {
    file: File,
}

impl Drop for StateLock {
    fn drop(&mut self) {
        unlock(&self.file);
    }
}

impl StateLock {
    pub fn shared(state_dir: &Path) -> anyhow::Result<Self> {
        let dir = state_dir.join("locks");
        fs::create_dir_all(&dir)?;
        let file = open(&dir.join("state.lock"))?;
        flock(&file, FlockOperation::LockShared)?;
        Ok(Self { file })
    }

    /// 自分だけが使っているなら、`f` を実行する(排他にしてから共有に戻す)。
    pub fn if_alone(&self, f: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
        match flock(&self.file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                let r = f();
                flock(&self.file, FlockOperation::LockShared)?;
                r
            }
            Err(Errno::WOULDBLOCK) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_lock_is_held_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace {
            root: dir.path().to_path_buf(),
            variant: None,
        };
        let TryLock::Acquired(lock) = JobLock::try_acquire(&ws, "chip.alu", "run A").unwrap()
        else {
            panic!("first lock should succeed");
        };
        // 別のファイル記述子からは取れず、持ち主の説明が読める(別プロセスと同じ扱い)。
        match JobLock::try_acquire(&ws, "chip.alu", "run B").unwrap() {
            TryLock::Held(h) => assert_eq!(h, "run A"),
            TryLock::Acquired(_) => panic!("the lock is held"),
        }
        // 別のジョブは関係ない。
        assert!(matches!(
            JobLock::try_acquire(&ws, "chip.fpu", "run B").unwrap(),
            TryLock::Acquired(_)
        ));
        drop(lock);
        assert!(matches!(
            JobLock::try_acquire(&ws, "chip.alu", "run B").unwrap(),
            TryLock::Acquired(_)
        ));
    }

    #[test]
    fn a_child_being_started_does_not_keep_a_released_lock() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace {
            root: dir.path().to_path_buf(),
            variant: None,
        };
        let take = || match JobLock::try_acquire(&ws, "a", "run").unwrap() {
            TryLock::Acquired(l) => l,
            TryLock::Held(by) => panic!("still held by '{by}'"),
        };
        let lock = take();
        // fork した子は、exec するまで同じファイルを持っている。
        let in_child = lock.file.try_clone().unwrap();
        drop(lock);
        take();
        drop(in_child);
    }

    #[test]
    fn state_is_rewritten_only_when_alone() {
        let dir = tempfile::tempdir().unwrap();
        let a = StateLock::shared(dir.path()).unwrap();
        let mut ran = false;
        a.if_alone(|| {
            ran = true;
            Ok(())
        })
        .unwrap();
        assert!(ran);
        let b = StateLock::shared(dir.path()).unwrap();
        let mut ran = false;
        a.if_alone(|| {
            ran = true;
            Ok(())
        })
        .unwrap();
        assert!(!ran, "another user holds the state");
        drop(b);
    }
}
