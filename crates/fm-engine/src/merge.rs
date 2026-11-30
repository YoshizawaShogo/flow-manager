//! マージ依頼: ブランチの変更を本体に取り込むかを、本体の側で決める(Git のプルリクエストのように)。
//!
//! ```text
//! <ブランチ>/.fm/request.json        依頼(ブランチの持ち主が書く)
//! <本体>/.fm/merges/<ブランチ>.json  本体の判断(取り込んだ・断った。本体の持ち主が書く)
//! ```
//!
//! 変更は、その場で 3 つを比べて決める: 作ったときの状態(base)・ブランチ・今の本体。
//! - ブランチで (mtime, サイズ) が base から変わっていなければ → 何もしない
//! - ブランチと今の本体の中身が同じ → 何もしない
//! - 今の本体が base のまま → ブランチの変更を取り込める
//! - それ以外(両方が別々に変えた) → 衝突
//!
//! スコープのジョブが宣言していないファイルの変更には「スコープの外」と印を付ける(取り込むかは
//! 本体の側が決める)。取り込むときは、ブランチでの実行の履歴(ログ)と、スコープのジョブの記録も
//! 運ぶ。記録は、その入出力が取り込んだ後の本体と全部一致するものだけ(本体で作り直さずに最新に
//! なる)。一致しなければ、本体で作り直す。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::branch::{self, BranchMeta};
use crate::hash::{HashCache, now_ms};
use crate::state::StateDb;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub created_ms: u64,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub at_ms: u64,
    pub accepted: bool,
    /// どの依頼への判断か。
    pub request_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// 1 つのファイルの変更。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    /// 本体でも、作ったときから別の中身に変わっている。
    pub conflict: bool,
    /// スコープのジョブが宣言していないファイル(取り込むかは慎重に)。
    pub outside_scope: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// 依頼がない。
    None,
    /// 依頼があり、まだ決めていない。
    Pending,
    Accepted,
    Rejected,
}

fn request_path(branch_root: &Path) -> PathBuf {
    branch_root.join(".fm").join("request.json")
}

fn decision_path(ws: &Workspace, name: &str) -> PathBuf {
    ws.fm_dir().join("merges").join(format!("{name}.json"))
}

/// ブランチの中から、マージを依頼する。
pub fn request(ws: &Workspace, message: &str) -> anyhow::Result<BranchMeta> {
    let Some(meta) = branch::current(ws) else {
        anyhow::bail!("ask for a merge from inside a branch (`fm switch NAME`)");
    };
    let r = Request {
        created_ms: now_ms(),
        message: message.to_string(),
    };
    fs::write(request_path(&ws.root), serde_json::to_string_pretty(&r)?)?;
    Ok(meta)
}

pub fn read_request(ws: &Workspace, name: &str) -> Option<Request> {
    let text = fs::read_to_string(request_path(&branch::branch_dir(ws, name))).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn read_decision(ws: &Workspace, name: &str) -> Option<Decision> {
    let text = fs::read_to_string(decision_path(ws, name)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn status(ws: &Workspace, name: &str) -> Status {
    let Some(r) = read_request(ws, name) else {
        return Status::None;
    };
    match read_decision(ws, name) {
        Some(d) if d.request_ms == r.created_ms && d.accepted => Status::Accepted,
        Some(d) if d.request_ms == r.created_ms => Status::Rejected,
        _ => Status::Pending,
    }
}

/// ブランチの中のファイル(`.fm` を除く)。
fn branch_files(dir: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            if rel == Path::new(".fm") {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(rel.to_string_lossy().into_owned());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

/// ブランチの変更(本体と比べて)。
pub fn changes(ws: &Workspace, name: &str) -> anyhow::Result<Vec<Change>> {
    let dir = branch::branch_dir(ws, name);
    let Some(meta) = branch::read_meta(&dir) else {
        anyhow::bail!("no branch named {name}");
    };
    // スコープのジョブが宣言している入出力(ブランチの中間表現から。なければ本体の)。
    let graph = std::fs::read_to_string(dir.join(".fm").join("graph"))
        .ok()
        .and_then(|t| fm_graph::Graph::from_text(&t).ok())
        .or_else(|| crate::workspace::load_graph(ws).ok().flatten());
    let scope_files: BTreeSet<String> = graph
        .iter()
        .flat_map(|g| g.targets.iter())
        .filter(|t| meta.targets.contains(&t.name))
        .flat_map(|t| t.inputs.iter().chain(&t.outputs).map(|(_, p)| p.clone()))
        .collect();
    // ブランチは他人のものかもしれないので、読むだけにする(ロックも作らない)。
    let cache = HashCache::new(Vec::new());
    let stat = |p: &Path| match crate::hash::stat(p) {
        Ok(Some((m, sz, false))) => Some((m, sz)),
        _ => None,
    };
    let same_content = |a: &Path, b: &Path| match (cache.sig(a), cache.sig(b)) {
        (Ok(Some(x)), Ok(Some(y))) => x.hash == y.hash,
        (Ok(None), Ok(None)) => true,
        _ => false,
    };
    let mut paths = branch_files(&dir);
    paths.extend(meta.base.keys().cloned());
    let mut out = Vec::new();
    for path in paths {
        let base = meta.base.get(&path).copied();
        let (theirs_path, ours_path) = (dir.join(&path), ws.root.join(&path));
        let theirs = stat(&theirs_path);
        if theirs == base {
            // ブランチでは変えていない。
            continue;
        }
        if same_content(&theirs_path, &ours_path) {
            // 本体がすでに同じ中身。
            continue;
        }
        let kind = match (&base, &theirs) {
            (None, _) => ChangeKind::Added,
            (Some(_), None) => ChangeKind::Deleted,
            (Some(_), Some(_)) => ChangeKind::Modified,
        };
        out.push(Change {
            conflict: stat(&ours_path) != base,
            outside_scope: !scope_files.contains(&path),
            path,
            kind,
        });
    }
    Ok(out)
}

/// 取り込んだ結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Merged {
    pub files: usize,
    /// 記録を引き継いだ(本体で作り直さずに最新になる)ジョブ。
    pub kept: Vec<String>,
}

/// 取り込む。衝突があれば、`overwrite` でないかぎり何もせずに失敗する。
pub fn accept(ws: &Workspace, name: &str, overwrite: bool) -> anyhow::Result<Merged> {
    anyhow::ensure!(
        branch::current(ws).is_none(),
        "accept merges in the main work directory"
    );
    let Some(req) = read_request(ws, name) else {
        anyhow::bail!("branch {name} has not asked for a merge");
    };
    let dir = branch::branch_dir(ws, name);
    let meta = branch::read_meta(&dir).expect("checked by read_request");
    let list = changes(ws, name)?;
    let conflicts: Vec<&str> = list
        .iter()
        .filter(|c| c.conflict)
        .map(|c| c.path.as_str())
        .collect();
    anyhow::ensure!(
        conflicts.is_empty() || overwrite,
        "these files also changed in the main work directory: {}\n\
         look at them, then accept with --overwrite to take the branch's version",
        conflicts.join(", ")
    );
    for c in &list {
        let dst = ws.root.join(&c.path);
        match c.kind {
            ChangeKind::Deleted => {
                let _ = fs::remove_file(&dst);
            }
            ChangeKind::Added | ChangeKind::Modified => {
                branch::copy_path(&dir.join(&c.path), &dst)?;
            }
        }
    }
    // スコープのジョブの記録を、本体の中身と一致するものだけ引き継ぐ。
    let branch_records = crate::state::read_records(&dir.join(".fm"));
    let mut main_state = StateDb::open(&ws.state_dir())?;
    let cache = HashCache::new(Vec::new());
    let mut kept = Vec::new();
    for t in &meta.targets {
        let Some(rec) = branch_records.get(t) else {
            continue;
        };
        let matches = rec.inputs.iter().chain(&rec.outputs).all(|(p, sig)| {
            cache
                .sig(&ws.abs(p))
                .ok()
                .flatten()
                .is_some_and(|s| s.hash == sig.hash)
        });
        if matches {
            main_state.put(t, rec.clone())?;
            kept.push(t.clone());
        }
    }
    import_runs(ws, &dir, &meta)?;
    decide(ws, name, &req, true)?;
    Ok(Merged {
        files: list.len(),
        kept,
    })
}

/// ブランチで行った実行の履歴(ジョブの結果とログ)を、本体の履歴に運ぶ
/// (`<実行の ID>-<ブランチ>` という名前で。運び済みのものは飛ばす)。
fn import_runs(ws: &Workspace, dir: &Path, meta: &BranchMeta) -> anyhow::Result<()> {
    let main_runs = ws.runs_dir();
    fs::create_dir_all(&main_runs)?;
    for (id, path) in crate::history::runs_in(&dir.join(".fm").join("runs")) {
        let dst = main_runs.join(format!("{id}-{}", meta.name));
        if !dst.exists() {
            branch::copy_path(&path, &dst)?;
        }
    }
    Ok(())
}

pub fn reject(ws: &Workspace, name: &str) -> anyhow::Result<()> {
    let Some(req) = read_request(ws, name) else {
        anyhow::bail!("branch {name} has not asked for a merge");
    };
    decide(ws, name, &req, false)
}

fn decide(ws: &Workspace, name: &str, req: &Request, accepted: bool) -> anyhow::Result<()> {
    let path = decision_path(ws, name);
    fs::create_dir_all(path.parent().expect("parent"))?;
    let d = Decision {
        at_ms: now_ms(),
        accepted,
        request_ms: req.created_ms,
    };
    fs::write(path, serde_json::to_string_pretty(&d)?)?;
    Ok(())
}
