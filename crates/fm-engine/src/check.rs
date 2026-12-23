//! 「今実行したら何が動くか」を確かめ、それをほかの画面にも知らせる。
//!
//! 入力ファイルを監視することはしない。TUI か GUI が確かめ直したときに `.fm/checked` を更新し、
//! 開いているほかの画面(GUI)はそれと fm 自身の記録だけを見て、変わっていれば読み直す。

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use crate::{RunOptions, StateDb, Workspace};

/// 状態を確かめた結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// 今実行したら動くジョブと理由。
    pub outdated: BTreeMap<String, String>,
    /// 各ジョブが最後に実際に実行して成功したとき: (開始時刻, 所要時間)。`.fm/state.jsonl` の記録から。
    pub last_ran: HashMap<String, (u64, u64)>,
}

/// 今の中間表現で確かめる(`fm build` はしない)。
pub fn check(ws: &Workspace) -> anyhow::Result<Checked> {
    let state = StateDb::open(&ws.state_dir())?;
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
