//! 「今実行したら何が動くか」を確かめ、それをほかの画面にも知らせる。
//!
//! 入力ファイルを監視することはしない。TUI か GUI が確かめ直したときに `.fm/checked` を更新し、
//! 開いているほかの画面(GUI)はそれと fm 自身の記録だけを見て、変わっていれば読み直す。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::SystemTime;

use fm_graph::Graph;

use crate::{RunOptions, StateDb, Workspace};

/// 状態を確かめた結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// 今実行したら動くジョブと理由。
    pub outdated: BTreeMap<String, String>,
    /// 各ジョブが最後に実際に実行して成功したとき: (開始時刻, 所要時間)。`.fm/state.jsonl` の記録から。
    pub last_ran: HashMap<String, (u64, u64)>,
    /// 存在せず、どのジョブも作らない入力。
    pub missing: Vec<Missing>,
}

/// 存在せず、どのジョブも作らない入力(パスの書き間違いか、まだ置いていないファイル)。
///
/// 今ないだけのもの(どれかのジョブの Output にあるもの)は含めない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub path: String,
    /// それを Input に書いているジョブ。
    pub jobs: Vec<String>,
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no such file: {} (input of {}; no job makes it)",
            self.path,
            self.jobs.join(", ")
        )
    }
}

pub fn missing_inputs(ws: &Workspace, graph: &Graph) -> Vec<Missing> {
    let made: HashSet<&str> = graph
        .targets
        .iter()
        .flat_map(|t| t.outputs.iter().map(|(_, o)| o.as_str()))
        .collect();
    let branch = crate::branch::current(ws);
    let mut out: Vec<Missing> = Vec::new();
    for t in &graph.targets {
        // ブランチのスコープの外は動かさないので、問わない。
        if branch
            .as_ref()
            .is_some_and(|b| !b.targets.contains(&t.name))
        {
            continue;
        }
        for (_, path) in &t.inputs {
            if made.contains(path.as_str()) || ws.view(path).exists() {
                continue;
            }
            match out.iter_mut().find(|m| &m.path == path) {
                Some(m) if m.jobs.contains(&t.name) => {}
                Some(m) => m.jobs.push(t.name.clone()),
                None => out.push(Missing {
                    path: path.clone(),
                    jobs: vec![t.name.clone()],
                }),
            }
        }
    }
    out
}

/// 今の中間表現で確かめる(`fm build` はしない)。
pub fn check(ws: &Workspace) -> anyhow::Result<Checked> {
    // 見るだけなので、書き込めない人でも調べられるように。
    let state = StateDb::read_only(&ws.state_dir());
    let last_ran = state
        .records()
        .map(|(n, r)| {
            let start = r.finished_ms.saturating_sub(r.duration_ms);
            (n.to_string(), (start, r.duration_ms))
        })
        .collect();
    let Some(graph) = crate::load_graph(ws)? else {
        return Ok(Checked {
            last_ran,
            ..Checked::default()
        });
    };
    let p = crate::plan(ws, &graph, &state, &[], &RunOptions::default())?;
    Ok(Checked {
        outdated: p.will_run,
        last_ran,
        missing: missing_inputs(ws, &graph),
    })
}

/// 確かめ直したことを、開いているほかの画面に知らせる(知らせられなくても困らないので、失敗は無視する)。
pub fn announce(ws: &Workspace) {
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let _ = std::fs::write(ws.state_dir().join("checked"), format!("{at}\n"));
}

/// fm 自身の記録(中間表現・状態・履歴・ブランチ・`announce`)が最後に動いたとき。違えば読み直す。
pub fn stamp(ws: &Workspace) -> Vec<Option<SystemTime>> {
    let dir = ws.state_dir();
    [
        ws.graph_path(),
        dir.join("state.jsonl"),
        ws.runs_dir(),
        ws.fm_dir().join("branches"),
        dir.join("checked"),
    ]
    .iter()
    .map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_nobody_makes_are_missing() {
        let dir = tempfile::tempdir().unwrap();
        let flow = "Target make\n    Input\n        s = here.txt\n    Output\n        o = out/x\n    Run\n        cp ${s} ${o}\n\
Target a\n    Input\n        i = out/x\n        j = typo.txt\n    Run\n        cat ${i} ${j}\n\
Target b\n    Input\n        j = typo.txt\n    Run\n        cat ${j}\n";
        std::fs::write(dir.path().join("Flowfile"), flow).unwrap();
        std::fs::write(dir.path().join("here.txt"), "").unwrap();
        let ws = Workspace::find(dir.path(), None).unwrap();
        crate::compile(&ws).unwrap_or_else(|e| panic!("{e:?}"));
        // out/x は今なくても make が作るので、問題にしない。
        let missing = check(&ws).unwrap().missing;
        assert_eq!(missing.len(), 1);
        assert_eq!(
            missing[0].to_string(),
            "no such file: typo.txt (input of a, b; no job makes it)"
        );
        std::fs::write(dir.path().join("typo.txt"), "").unwrap();
        assert!(check(&ws).unwrap().missing.is_empty());
    }

    #[test]
    fn announcing_moves_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".fm")).unwrap();
        let ws = Workspace {
            root: dir.path().to_path_buf(),
            variant: None,
        };
        let before = stamp(&ws);
        assert_eq!(before, stamp(&ws));
        announce(&ws);
        assert_ne!(before, stamp(&ws));
    }
}
