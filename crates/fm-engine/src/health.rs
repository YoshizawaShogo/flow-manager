//! 本体やブランチが今どうなっているか: 全部通っているか、実行が要るか、失敗しているか。いつ編集したか。
//!
//! 他人のブランチも見るので、読むだけにする(ロックも作らない)。

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use crate::{JobStatus, RunOptions, StateDb, Workspace, branch, gitignore, history};

/// さかのぼる実行の数。
const DEPTH: usize = 30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// 対象のジョブの数(ブランチなら、スコープのもの)。
    pub jobs: usize,
    /// 最後の実行で失敗し、そのあと入力も変わっていないジョブ。
    pub failed: Vec<String>,
    /// 今実行したら動くジョブ(失敗したものは除く)。
    pub to_run: Vec<String>,
    /// 最後に編集した時刻とファイル。ブランチなら、作ったあとに変わったファイルだけを見る。
    pub edited: Option<(u64, String)>,
}

impl Health {
    /// 全部通っていて、そのあと何も変わっていない。
    pub fn is_clean(&self) -> bool {
        self.failed.is_empty() && self.to_run.is_empty()
    }

    /// 一覧に出す更新時刻: 最後に編集したときか、まだなら作ったとき。取り込んだファイルの更新時刻は
    /// 元のままなので、作ったときより前にはしない。
    pub fn updated_ms(&self, created_ms: u64) -> u64 {
        self.edited.as_ref().map_or(0, |(t, _)| *t).max(created_ms)
    }

    /// 一言で。
    pub fn word(&self) -> String {
        match (self.failed.len(), self.to_run.len()) {
            (0, 0) => "clean".into(),
            (0, n) => format!("{n} to run"),
            (n, _) => format!("{n} failed"),
        }
    }
}

pub fn health(ws: &Workspace) -> anyhow::Result<Health> {
    let Some(graph) = crate::load_graph(ws)? else {
        return Ok(Health::default());
    };
    let me = branch::current(ws);
    let state = StateDb::read_only(&ws.state_dir());
    let plan = crate::plan(ws, &graph, &state, &[], &RunOptions::default())?;
    let jobs: Vec<_> = graph
        .targets
        .iter()
        .filter(|t| !t.run.is_empty() && me.as_ref().is_none_or(|b| b.targets.contains(&t.name)))
        .collect();
    let mut seen = HashSet::new();
    let mut failed = HashSet::new();
    for (_, run) in history::runs_in(&ws.runs_dir()).into_iter().take(DEPTH) {
        for j in history::read_jobs(&run) {
            // 上流の失敗で飛ばされたものは、そのジョブの結果ではない。
            if j.status == JobStatus::Skipped || !seen.insert(j.name.clone()) {
                continue;
            }
            if j.status == JobStatus::Failed {
                failed.insert((j.name, j.start_ms));
            }
        }
    }
    let changed_since = |name: &str, t: u64| {
        graph.target(name).is_none_or(|j| {
            let flow = j.location.iter().map(|l| l.file.clone());
            crate::state::input_files(ws, j)
                .into_iter()
                .chain(flow)
                .any(|p| touched_ms(&ws.root.join(p)).is_some_and(|m| m > t))
        })
    };
    let mut h = Health {
        jobs: jobs.len(),
        ..Health::default()
    };
    for t in jobs {
        let bad = failed.iter().find(|(n, _)| *n == t.name);
        if bad.is_some_and(|(n, at)| !changed_since(n, *at)) {
            h.failed.push(t.name.clone());
        } else if plan.will_run.contains_key(&t.name) {
            h.to_run.push(t.name.clone());
        }
    }
    let sources = gitignore::sources(ws, &graph);
    h.edited = sources
        .into_iter()
        .filter_map(|p| {
            let (mtime, size, dir) = crate::hash::stat(&ws.root.join(&p)).ok().flatten()?;
            let as_made = me.as_ref().and_then(|b| b.base.get(&p));
            (!dir && as_made != Some(&(mtime, size)))
                .then(|| (u64::try_from(mtime / 1_000_000).unwrap_or(0), p))
        })
        .max();
    Ok(h)
}

/// 中身か置き場所が変わった時刻(取り込んだファイルは、更新時刻が元のままなので ctime で見る)。
fn touched_ms(p: &Path) -> Option<u64> {
    let m = std::fs::metadata(p).ok()?;
    u64::try_from(m.ctime() * 1000 + m.ctime_nsec() / 1_000_000).ok()
}
