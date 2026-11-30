//! 実行ごとの履歴(`.fm/runs/<id>/`)。すべてテキストで、直接開いても読める。
//!
//! ```text
//! runs/20261120-153012/jobs.jsonl     ジョブごとの開始・終了・所要時間・結果
//! runs/20261120-153012/summary.json   実行全体の結果
//! runs/20261120-153012/logs/<name>.log
//! runs/20261120-153012/managed/<name>.flow   ManagedTarget が生成した子
//! runs/latest                          最新の実行 ID
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::events::{Counts, JobStatus};
use crate::workspace::Workspace;

/// 残しておく実行履歴の数。
const KEEP_RUNS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub name: String,
    pub status: JobStatus,
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub targets: Vec<String>,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub ok: bool,
    pub counts: Counts,
}

#[derive(Debug)]
pub struct RunDir {
    pub id: String,
    pub path: PathBuf,
    jobs: Mutex<File>,
}

impl RunDir {
    pub fn create(ws: &Workspace, now_ms: u64) -> anyhow::Result<Self> {
        let runs = ws.runs_dir();
        fs::create_dir_all(&runs)?;
        let base = utc_id(now_ms);
        let mut id = base.clone();
        let mut n = 1;
        while runs.join(&id).exists() {
            n += 1;
            id = format!("{base}-{n}");
        }
        let path = runs.join(&id);
        fs::create_dir_all(path.join("logs"))?;
        fs::create_dir_all(path.join("managed"))?;
        fs::write(runs.join("latest"), format!("{id}\n"))?;
        let jobs = File::create(path.join("jobs.jsonl"))?;
        prune(&runs, KEEP_RUNS);
        Ok(Self {
            id,
            path,
            jobs: Mutex::new(jobs),
        })
    }

    pub fn log_path(&self, target: &str) -> PathBuf {
        self.path.join("logs").join(format!("{target}.log"))
    }

    pub fn managed_path(&self, target: &str) -> PathBuf {
        self.path.join("managed").join(format!("{target}.flow"))
    }

    /// ManagedTarget が生成した子の中身(中間表現と同じテキスト形式)。
    pub fn managed_graph_path(&self, target: &str) -> PathBuf {
        managed_graph_path(&self.path, target)
    }

    /// ManagedTarget の Enable 要求を書き込むファイル。
    pub fn enable_path(&self, target: &str) -> PathBuf {
        self.path.join("managed").join(format!("{target}.enable"))
    }

    pub fn record(&self, job: &JobRecord) {
        if let Ok(line) = serde_json::to_string(job) {
            let mut f = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn finish(&self, summary: &Summary) -> anyhow::Result<()> {
        fs::write(
            self.path.join("summary.json"),
            serde_json::to_string_pretty(summary)? + "\n",
        )?;
        Ok(())
    }
}

/// 実行 `run` で ManagedTarget `target` が生成した子の中身のファイル。
pub fn managed_graph_path(run: &Path, target: &str) -> PathBuf {
    run.join("managed").join(format!("{target}.graph"))
}

/// 実行 `run` で生成された子の中身を、すべて読む。
pub fn read_managed_children(run: &Path) -> Vec<fm_graph::Target> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(run.join("managed"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "graph")
            && let Ok(text) = std::fs::read_to_string(&p)
            && let Ok(g) = fm_graph::Graph::from_text(&text)
        {
            out.extend(g.targets);
        }
    }
    out
}

/// 実行 ID(UTC の日時)。
pub fn utc_id(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// 1970-01-01 からの日数を年月日にする(Howard Hinnant のアルゴリズム)。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn prune(runs: &Path, keep: usize) {
    let mut ids = list_ids(runs);
    if ids.len() <= keep {
        return;
    }
    ids.truncate(ids.len() - keep);
    for id in ids {
        let _ = fs::remove_dir_all(runs.join(id));
    }
}

/// 実行 ID を古い順に返す。
fn list_ids(runs: &Path) -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(runs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    ids.sort();
    ids
}

/// 実行履歴を新しい順に返す。
pub fn runs(ws: &Workspace) -> Vec<(String, PathBuf)> {
    runs_in(&ws.runs_dir())
}

/// `dir`(`.fm/runs`)の中の実行。新しい順。
pub fn runs_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let dir = dir.to_path_buf();
    let mut ids = list_ids(&dir);
    ids.reverse();
    ids.into_iter()
        .map(|id| {
            let p = dir.join(&id);
            (id, p)
        })
        .collect()
}

pub fn read_jobs(run: &Path) -> Vec<JobRecord> {
    let Ok(f) = File::open(run.join("jobs.jsonl")) else {
        return Vec::new();
    };
    BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect()
}

pub fn read_summary(run: &Path) -> Option<Summary> {
    serde_json::from_str(&fs::read_to_string(run.join("summary.json")).ok()?).ok()
}

/// 追記用にファイルを開く(なければ作る)。
pub fn append_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_ids() {
        assert_eq!(utc_id(0), "19700101-000000");
        // 2026-11-20 15:30:12 UTC
        assert_eq!(utc_id(1_795_188_612_000), "20261120-153012");
        assert_eq!(utc_id(951_782_400_000), "20000229-000000");
    }
}
