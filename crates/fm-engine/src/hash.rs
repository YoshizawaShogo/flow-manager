//! ファイルの状態(mtime・サイズ・内容ハッシュ)と、その計算を省くキャッシュ。
//!
//! 判定は 2 段階: まず mtime とサイズを前回と比べ、同じならハッシュは計算しない。
//! 違えば内容をハッシュし、内容が同じなら「変化なし」とする(touch や git checkout
//! では再実行しない)。
//!
//! racy timestamp 対策: ハッシュを計算した直後に、同じ mtime の刻みの中で書き換えられると
//! mtime もサイズも変わらない。計算時点で mtime が十分古くなかった記録は信用せず再計算する
//! (Git と同じ考え方)。

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// mtime の粒度が粗いファイルシステム(FAT は 2 秒)でも安全な猶予。
const RACY_NS: i64 = 2_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSig {
    pub mtime_ns: i64,
    pub size: u64,
    /// BLAKE3(16 進)。ディレクトリは mtime から作る。
    pub hash: String,
    /// ハッシュを計算した時刻。
    pub checked_ns: i64,
}

impl FileSig {
    fn settled(&self) -> bool {
        self.mtime_ns.saturating_add(RACY_NS) < self.checked_ns
    }
}

pub fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// (mtime ナノ秒, サイズ, ディレクトリか)。なければ `None`。
pub fn stat(path: &Path) -> io::Result<Option<(i64, u64, bool)>> {
    match fs::metadata(path) {
        Ok(meta) => {
            let ns = match meta.modified()?.duration_since(UNIX_EPOCH) {
                Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
                Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
            };
            Ok(Some((ns, meta.len(), meta.is_dir())))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(fs::File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// スレッド間で共有するキャッシュ。キーは絶対パス。
#[derive(Debug, Default)]
pub struct HashCache {
    map: Mutex<HashMap<String, FileSig>>,
}

impl HashCache {
    pub fn new(known: impl IntoIterator<Item = (String, FileSig)>) -> Self {
        Self {
            map: Mutex::new(known.into_iter().collect()),
        }
    }

    pub fn sig(&self, path: &Path) -> io::Result<Option<FileSig>> {
        let key = path.to_string_lossy().into_owned();
        let Some((mtime_ns, size, is_dir)) = stat(path)? else {
            return Ok(None);
        };
        if let Some(c) = self.lock().get(&key)
            && c.mtime_ns == mtime_ns
            && c.size == size
            && c.settled()
        {
            return Ok(Some(c.clone()));
        }
        let checked_ns = now_ns();
        let hash = if is_dir {
            blake3::hash(format!("dir:{mtime_ns}").as_bytes())
                .to_hex()
                .to_string()
        } else {
            hash_file(path)?
        };
        let sig = FileSig {
            mtime_ns,
            size,
            hash,
            checked_ns,
        };
        self.lock().insert(key, sig.clone());
        Ok(Some(sig))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, FileSig>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_same_tick_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, "a").unwrap();
        let cache = HashCache::default();
        let a = cache.sig(&p).unwrap().unwrap();
        fs::write(&p, "b").unwrap();
        let b = cache.sig(&p).unwrap().unwrap();
        assert_ne!(a.hash, b.hash);
        assert!(cache.sig(&dir.path().join("missing")).unwrap().is_none());
    }
}
