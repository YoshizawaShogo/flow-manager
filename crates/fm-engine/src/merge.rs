//! マージ: ブランチの変更を、本体やほかのブランチに取り込む。
//!
//! 取り込めるのは、相手を読めて、取り込む側に書ける人(Linux の権限のとおり)。依頼は、作った人と本体の人が
//! 連絡を取り合うためのもので、なくても取り込める。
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
//! ジョブの出力が両方で変わっているのは衝突にしない。取り込む側のものを残し、入力が変わっていれば
//! 作り直す(`--overwrite` なら、入力とそろえて相手のものを採る)。
//!
//! 同じ比べ方で、ブランチの中へも取り込める(`pull`)。本体から取り込むと、そのファイルの「作ったときの
//! 状態」を今の本体に合わせる(後で本体に戻すときに、本体から来た変更を送り返さないように)。別の
//! ブランチから取り込んだものは、このブランチでの変更として扱い、スコープも合わせる。
//!
//! スコープのジョブが宣言していないファイルの変更には「スコープの外」と印を付ける(取り込むかは
//! 本体の側が決める)。取り込むときは、ブランチでの実行の履歴(ログ)と、スコープのジョブの記録も
//! 運ぶ。記録は、その入出力が取り込んだ後の本体と全部一致するものだけ(本体で作り直さずに最新に
//! なる)。一致しなければ、本体で作り直す。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use fm_graph::Graph;
use serde::{Deserialize, Serialize};

use crate::branch::{self, BranchMeta};
use crate::hash::{HashCache, now_ms};
use crate::lock::{JobLock, TryLock};
use crate::state::{Record, StateDb};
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
    /// 両方で作り直されたジョブの出力(衝突ではない。取り込む側のものを残して、必要なら作り直す)。
    pub rebuilt: bool,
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

/// ブランチの名前が変わったので、本体の判断の記録も合わせる。
pub(crate) fn rename_decision(ws: &Workspace, from: &str, to: &str) {
    let (old, new) = (decision_path(ws, from), decision_path(ws, to));
    // 前に同じ名前だった、別のブランチの判断を引き継がない。
    let _ = fs::remove_file(&new);
    let _ = fs::rename(old, new);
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

/// `dir` の中のファイル(`.fm` を除く)。
fn files_in(dir: &Path) -> BTreeSet<String> {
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

/// 中間表現(ブランチの中でも、隠さずに全部)。
fn full_graph(root: &Path) -> Option<Graph> {
    let text = fs::read_to_string(root.join(".fm").join("graph")).ok()?;
    Graph::from_text(&text).ok()
}

fn stat(p: &Path) -> Option<(i64, u64)> {
    match crate::hash::stat(p) {
        Ok(Some((m, sz, false))) => Some((m, sz)),
        _ => None,
    }
}

/// `src` で `base` から変わったファイルのうち、`dst` と中身が違うもの。
fn diff(
    src: &Path,
    dst: &Path,
    base: &BTreeMap<String, (i64, u64)>,
    graph: Option<&Graph>,
    scope: &BTreeSet<String>,
) -> Vec<Change> {
    let targets = || graph.iter().flat_map(|g| g.targets.iter());
    let scope_files: BTreeSet<&str> = targets()
        .filter(|t| scope.contains(&t.name))
        .flat_map(|t| t.input_paths().chain(t.output_paths()))
        .collect();
    let outputs: BTreeSet<&str> = targets().flat_map(|t| t.output_paths()).collect();
    // 相手は他人のものかもしれないので、読むだけにする(ロックも作らない)。
    let cache = HashCache::new(Vec::new());
    let same_content = |a: &Path, b: &Path| match (cache.sig(a), cache.sig(b)) {
        (Ok(Some(x)), Ok(Some(y))) => x.hash == y.hash,
        (Ok(None), Ok(None)) => true,
        _ => false,
    };
    let mut paths = files_in(src);
    paths.extend(base.keys().cloned());
    let mut out = Vec::new();
    for path in paths {
        let was = base.get(&path).copied();
        let (theirs, ours) = (src.join(&path), dst.join(&path));
        let now = stat(&theirs);
        if now == was || same_content(&theirs, &ours) {
            continue;
        }
        let both = stat(&ours) != was;
        let output = outputs.contains(path.as_str());
        out.push(Change {
            conflict: both && !output,
            rebuilt: both && output,
            outside_scope: !scope_files.contains(path.as_str()),
            kind: match (was, now) {
                (None, _) => ChangeKind::Added,
                (Some(_), None) => ChangeKind::Deleted,
                (Some(_), Some(_)) => ChangeKind::Modified,
            },
            path,
        });
    }
    out
}

/// ブランチの変更(本体と比べて)。
pub fn changes(ws: &Workspace, name: &str) -> anyhow::Result<Vec<Change>> {
    let dir = branch::branch_dir(ws, name);
    let Some(meta) = branch::read_meta(&dir) else {
        anyhow::bail!("no branch named {name}");
    };
    let graph = full_graph(&dir).or_else(|| full_graph(&ws.root));
    Ok(diff(
        &dir,
        &ws.root,
        &meta.base,
        graph.as_ref(),
        &meta.targets,
    ))
}

/// 最後に取り込んだときの印。開いているほかの画面が、古くなったことを知るために見る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub at_ms: u64,
    pub from: String,
    /// 取り込んだ人。
    pub by: String,
}

pub fn read_mark(ws: &Workspace) -> Option<Mark> {
    let text = fs::read_to_string(ws.fm_dir().join("merged.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// 印を付ける(付けられなくても取り込みは済んでいるので、失敗は無視する)。
fn leave_mark(ws: &Workspace, from: &str) {
    let m = Mark {
        at_ms: now_ms(),
        from: from.to_string(),
        by: crate::who::user_name(rustix::process::getuid().as_raw()),
    };
    if let Ok(text) = serde_json::to_string(&m) {
        let _ = fs::write(ws.fm_dir().join("merged.json"), text);
    }
}

/// 両方で変わったファイルをどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnConflict {
    /// 何もせずに失敗する。
    #[default]
    Refuse,
    /// 相手のものを採る。
    Theirs,
    /// 自分のものを残す(ほかは取り込む)。
    Mine,
}

/// 取り込んだ結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Merged {
    pub files: usize,
    /// 記録を引き継いだ(作り直さずに最新になる)ジョブ。
    pub kept: Vec<String>,
    /// 衝突したが、自分のものを残したファイル。
    pub mine: Vec<String>,
    /// 新しくスコープに入ったターゲット(別のブランチから取り込んだとき)。
    pub added_scope: Vec<String>,
    /// 取り込んだ後の `fm build` が失敗したなら、その理由。
    pub build_error: Option<String>,
}

/// 変更をファイルに反映し、記録を運び、`fm build` をやり直す。
fn apply(
    ws: &Workspace,
    src: &Path,
    list: &[Change],
    jobs: &BTreeSet<String>,
    on: OnConflict,
) -> anyhow::Result<Merged> {
    let conflicts: Vec<String> = list
        .iter()
        .filter(|c| c.conflict)
        .map(|c| c.path.clone())
        .collect();
    let take = |c: &&Change| on == OnConflict::Theirs || !(c.conflict || c.rebuilt);
    let taken: Vec<&Change> = list.iter().filter(take).collect();
    // 書き換えるファイルを使うジョブが動いている間は、取り込まない。
    let touched: BTreeSet<&str> = taken.iter().map(|c| c.path.as_str()).collect();
    let mut locks = Vec::new();
    for t in full_graph(&ws.root).iter().flat_map(|g| g.targets.iter()) {
        if t.input_paths()
            .chain(t.output_paths())
            .any(|p| touched.contains(p))
        {
            match JobLock::try_acquire(ws, &t.name, "fm merge")? {
                TryLock::Acquired(l) => locks.push(l),
                TryLock::Held(by) => {
                    anyhow::bail!(
                        "{} uses files this merge changes and is running in {by}; try again when it is done",
                        t.name
                    )
                }
            }
        }
    }
    for c in &taken {
        let dst = ws.root.join(&c.path);
        match c.kind {
            ChangeKind::Deleted => {
                let _ = fs::remove_file(&dst);
            }
            ChangeKind::Added | ChangeKind::Modified => {
                branch::copy_path(&src.join(&c.path), &dst)?;
            }
        }
    }
    // ジョブの記録を、取り込んだ後の中身と一致するものだけ引き継ぐ。
    let records = crate::state::read_records(&src.join(".fm"));
    let mut state = StateDb::open(&ws.state_dir())?;
    let cache = HashCache::new(Vec::new());
    let matches = |rec: &Record| {
        rec.inputs.iter().chain(&rec.outputs).all(|(p, sig)| {
            cache
                .sig(&ws.abs(p))
                .ok()
                .flatten()
                .is_some_and(|s| s.hash == sig.hash)
        })
    };
    let mut kept = Vec::new();
    for t in jobs {
        if let Some(rec) = records.get(t)
            && matches(rec)
            && state.get(t) != Some(rec)
        {
            state.put(t, rec.clone())?;
            kept.push(t.clone());
        }
    }
    drop(locks);
    // Flowfile や、glob に当たるファイルが変わったかもしれない。
    let build_error = crate::workspace::compile(ws).err().map(|d| {
        d.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    });
    Ok(Merged {
        files: taken.len(),
        kept,
        mine: if on == OnConflict::Mine {
            conflicts
        } else {
            Vec::new()
        },
        added_scope: Vec::new(),
        build_error,
    })
}

/// 本体の、マージでの呼び名。
pub const MAIN: &str = "main";

/// 本体かブランチの場所。
pub fn place(main: &Workspace, name: &str) -> Workspace {
    Workspace {
        root: if name == MAIN {
            main.root.clone()
        } else {
            branch::branch_dir(main, name)
        },
        variant: None,
    }
}

/// `from` を `into` に取り込むと変わるもの。どちらも、ブランチの名前か `main`。
pub fn preview_between(main: &Workspace, into: &str, from: &str) -> anyhow::Result<Vec<Change>> {
    if into == MAIN {
        changes(main, from)
    } else {
        incoming(&place(main, into), Some(&main.root), from, &[])
    }
}

/// `from` を `into` に取り込む。
pub fn merge_between(
    main: &Workspace,
    into: &str,
    from: &str,
    on: OnConflict,
) -> anyhow::Result<Merged> {
    if into != MAIN {
        return pull(&place(main, into), Some(&main.root), from, &[], on);
    }
    accept(main, from, on == OnConflict::Theirs)
}

impl Merged {
    /// 1 行の説明(CLI・TUI・GUI で使う)。
    pub fn summary(&self, from: &str) -> String {
        let mut s = format!("merged {} file(s) from {from}", self.files);
        if !self.kept.is_empty() {
            s.push_str(&format!(
                "; {} job(s) keep the results made there",
                self.kept.len()
            ));
        }
        if !self.mine.is_empty() {
            s.push_str(&format!("; kept this side's {}", self.mine.join(", ")));
        }
        if !self.added_scope.is_empty() {
            s.push_str(&format!(
                "; {} can now run here",
                self.added_scope.join(", ")
            ));
        }
        s
    }
}

fn refuse_conflicts(list: &[Change], on: OnConflict, how: &str) -> anyhow::Result<()> {
    let c: Vec<&str> = list
        .iter()
        .filter(|c| c.conflict)
        .map(|c| c.path.as_str())
        .collect();
    anyhow::ensure!(
        c.is_empty() || on != OnConflict::Refuse,
        "both sides changed: {}\n{how}",
        c.join(", ")
    );
    Ok(())
}

/// 本体で、ブランチの変更を取り込む。衝突があれば、`overwrite` でないかぎり何もせずに失敗する。
pub fn accept(ws: &Workspace, name: &str, overwrite: bool) -> anyhow::Result<Merged> {
    anyhow::ensure!(
        branch::current(ws).is_none(),
        "accept merges in the main work directory"
    );
    let dir = branch::branch_dir(ws, name);
    let Some(meta) = branch::read_meta(&dir) else {
        anyhow::bail!("no branch named {name}; see `fm branch`");
    };
    let list = changes(ws, name)?;
    let on = if overwrite {
        OnConflict::Theirs
    } else {
        OnConflict::Refuse
    };
    refuse_conflicts(
        &list,
        on,
        "look at them, then accept with --overwrite to take the branch's version",
    )?;
    let merged = apply(ws, &dir, &list, &meta.targets, on)?;
    import_runs(ws, &dir, &meta.name)?;
    leave_mark(ws, name);
    // 依頼が来ていたなら、済んだことを伝える。
    if let Some(req) = read_request(ws, name) {
        decide(ws, name, &req, true)?;
    }
    Ok(merged)
}

/// ブランチの中へ取り込む相手。
struct Source {
    root: PathBuf,
    /// 別のブランチなら、その説明(`None` は本体)。
    branch: Option<BranchMeta>,
}

/// `main` は本体の場所(`None` なら、ブランチの中から見える `.fm/main`)。
fn source(ws: &Workspace, main: Option<&Path>, from: &str) -> anyhow::Result<(BranchMeta, Source)> {
    let main = main.map_or_else(|| branch::main_root(ws), Path::to_path_buf);
    let Some(me) = branch::current(ws) else {
        anyhow::bail!(
            "merge into a branch from inside it (`fm switch NAME`); in the main work directory, use `fm merge accept`"
        );
    };
    anyhow::ensure!(from != me.name, "this is branch {from} itself");
    let src = if from == "main" {
        Source {
            root: main,
            branch: None,
        }
    } else {
        let root = main.join(".fm").join("branches").join(from);
        let Some(b) = branch::read_meta(&root) else {
            anyhow::bail!("no branch named {from}; see `fm branch`");
        };
        Source {
            root,
            branch: Some(b),
        }
    };
    // 本体が見えていないと、全部が「消えた」ように見えてしまう。
    anyhow::ensure!(
        src.root.join(crate::workspace::FLOWFILE).is_file(),
        "cannot see {from} from here; enter the branch again with `fm switch {}`",
        me.name
    );
    Ok((me, src))
}

/// `only`(ジョブ・namespace・パス)で選んだファイル。何も指定しなければ `None`(全部)。
fn selection(
    src: &Path,
    graph: Option<&Graph>,
    base: &BTreeMap<String, (i64, u64)>,
    only: &[String],
) -> anyhow::Result<Option<BTreeSet<String>>> {
    if only.is_empty() {
        return Ok(None);
    }
    let at = Workspace {
        root: src.to_path_buf(),
        variant: None,
    };
    let mut all = files_in(src);
    all.extend(base.keys().cloned());
    let mut wanted = BTreeSet::new();
    for o in only {
        let before = wanted.len();
        let mut known = false;
        if let Some(g) = graph
            && let Ok(ts) = branch::scope_targets(g, std::slice::from_ref(o))
        {
            known = true;
            for t in ts.iter().filter_map(|n| g.target(n)) {
                wanted.extend(crate::state::input_files(&at, t));
                wanted.extend(t.output_paths().map(String::from));
            }
        }
        let dir = o.trim_end_matches('/');
        wanted.extend(
            all.iter()
                .filter(|p| *p == dir || p.starts_with(&format!("{dir}/")))
                .cloned(),
        );
        anyhow::ensure!(
            known || wanted.len() > before,
            "'{o}' is not a job, a namespace or a path here"
        );
    }
    Ok(Some(wanted))
}

/// ブランチの中で、`from`(`main` か別のブランチ)から取り込むと変わるファイル。
pub fn incoming(
    ws: &Workspace,
    main: Option<&Path>,
    from: &str,
    only: &[String],
) -> anyhow::Result<Vec<Change>> {
    let (me, src) = source(ws, main, from)?;
    let base = src.branch.as_ref().map_or(&me.base, |b| &b.base);
    let graph = full_graph(&src.root).or_else(|| full_graph(&ws.root));
    let wanted = selection(&src.root, graph.as_ref(), base, only)?;
    let scope = src.branch.as_ref().map_or(&me.targets, |b| &b.targets);
    let mut list = diff(&src.root, &ws.root, base, graph.as_ref(), scope);
    list.retain(|c| wanted.as_ref().is_none_or(|w| w.contains(&c.path)));
    Ok(list)
}

/// ブランチの中へ、`from`(`main` か別のブランチ)の変更を取り込む。
pub fn pull(
    ws: &Workspace,
    main: Option<&Path>,
    from: &str,
    only: &[String],
    on: OnConflict,
) -> anyhow::Result<Merged> {
    let (mut me, src) = source(ws, main, from)?;
    let list = incoming(ws, main, from, only)?;
    refuse_conflicts(
        &list,
        on,
        "look at them, then use --overwrite to take the other version or --keep-mine to keep this branch's",
    )?;
    let graph = full_graph(&src.root).or_else(|| full_graph(&ws.root));
    let jobs: BTreeSet<String> = match &src.branch {
        Some(b) => b.targets.clone(),
        None => graph
            .iter()
            .flat_map(|g| g.targets.iter())
            .map(|t| t.name.clone())
            .collect(),
    };
    let mut merged = apply(ws, &src.root, &list, &jobs, on)?;
    match &src.branch {
        None => {
            // 見終わった本体のファイルを、これからの比べる元にする。
            let wanted = selection(&src.root, graph.as_ref(), &me.base, only)?;
            let listed: BTreeSet<&str> = list.iter().map(|c| c.path.as_str()).collect();
            let mut paths = files_in(&src.root);
            paths.extend(me.base.keys().cloned());
            for p in paths
                .into_iter()
                .filter(|p| wanted.as_ref().is_none_or(|w| w.contains(p)))
            {
                let now = stat(&src.root.join(&p));
                if now == me.base.get(&p).copied() {
                    continue;
                }
                match now {
                    Some(sig) => {
                        // 中身が同じだったものは、時刻も本体にそろえる(変更に見えないように)。
                        if !listed.contains(p.as_str()) {
                            branch::copy_path(&src.root.join(&p), &ws.root.join(&p))?;
                        }
                        me.base.insert(p, sig);
                    }
                    None => {
                        me.base.remove(&p);
                    }
                }
            }
        }
        Some(b) => {
            merged.added_scope = b.targets.difference(&me.targets).cloned().collect();
            me.targets.extend(b.targets.iter().cloned());
            for s in &b.scope {
                if !me.scope.contains(s) {
                    me.scope.push(s.clone());
                }
            }
            import_runs(ws, &src.root, &b.name)?;
        }
    }
    branch::write_meta(&ws.root, &me)?;
    leave_mark(ws, from);
    Ok(merged)
}

/// ブランチで行った実行の履歴(ジョブの結果とログ)を、取り込む側の履歴に運ぶ
/// (`<実行の ID>-<ブランチ>` という名前で。運び済みのものは飛ばす)。
fn import_runs(ws: &Workspace, dir: &Path, name: &str) -> anyhow::Result<()> {
    let main_runs = ws.runs_dir();
    fs::create_dir_all(&main_runs)?;
    for (id, path) in crate::history::runs_in(&dir.join(".fm").join("runs")) {
        let dst = main_runs.join(format!("{id}-{name}"));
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
