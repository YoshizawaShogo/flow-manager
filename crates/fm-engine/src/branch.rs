//! ブランチ: フローの一部(スコープ)を、本体から切り出して別のディレクトリで開発する。
//!
//! ```text
//! <本体>/.fm/branches/<名前>/            ブランチの中身(本体と同じ並びの、必要なファイルだけ)
//! <本体>/.fm/branches/<名前>/.fm/branch.json   スコープ・作ったときの本体のハッシュなど
//! ```
//!
//! 作るときに、スコープが必要とする入力をすべて「固める」(その時点の中身でコピーする)。
//! 規則は 1 つ: **スコープの中だけが使うファイルは編集でき、スコープの外が作るファイルと、
//! 外とも共有しているファイルは読み取り専用**。まだ作られていない入力があれば、作る側の
//! ターゲットもスコープに入れるよう伝えて失敗する。ブランチの中では、スコープの
//! ターゲットだけが動き、外のものは固めた結果をそのまま使う。
//!
//! 書き込めるかどうかは Linux の権限そのもの(ブランチのディレクトリは作った人だけが書ける)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use fm_graph::Graph;
use serde::{Deserialize, Serialize};

use crate::hash::{HashCache, now_ms};
use crate::state::StateDb;
use crate::workspace::Workspace;

/// ブランチの説明(`<ブランチ>/.fm/branch.json`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMeta {
    pub name: String,
    /// 作るときに指定したスコープ(ターゲット名・namespace 名・glob)。
    pub scope: Vec<String>,
    /// スコープに入るターゲット。
    pub targets: BTreeSet<String>,
    pub created_ms: u64,
    pub owner_uid: u32,
    /// コピーしたファイルの、作ったときの本体での中身のハッシュ(衝突を見つけるため)。
    pub base: BTreeMap<String, String>,
    /// 読み取り専用で固めたファイル。
    pub frozen: BTreeSet<String>,
}

/// ブランチを作る前の計画。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchPlan {
    pub targets: BTreeSet<String>,
    /// スコープの中だけが使うソースと、Flowfile などの記述(編集できる)。
    pub editable: BTreeSet<String>,
    /// スコープの外が作るファイルと、外とも共有しているファイル(読み取り専用)。
    pub frozen: BTreeSet<String>,
    /// スコープの出力(あればコピーする。最新の状態から始められるように)。
    pub outputs: BTreeSet<String>,
}

pub fn branches_dir(ws: &Workspace) -> PathBuf {
    main_root(ws).join(".fm").join("branches")
}

/// 本体のワークディレクトリが見える場所。本体ではそのまま、ブランチの中では `.fm/main`
/// (ブランチに入るときに本体をそこに見せる)。
pub fn main_root(ws: &Workspace) -> PathBuf {
    if current(ws).is_some() {
        ws.fm_dir().join("main")
    } else {
        ws.root.clone()
    }
}

pub fn branch_dir(ws: &Workspace, name: &str) -> PathBuf {
    branches_dir(ws).join(name)
}

fn meta_path(root: &Path) -> PathBuf {
    root.join(".fm").join("branch.json")
}

/// このワークディレクトリがブランチの中なら、その説明。
pub fn current(ws: &Workspace) -> Option<BranchMeta> {
    read_meta(&ws.root)
}

pub fn read_meta(root: &Path) -> Option<BranchMeta> {
    let text = fs::read_to_string(meta_path(root)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 実行の対象。ブランチの中で何も指定しなければ、ブランチのスコープ全体。
pub fn default_targets(ws: &Workspace, targets: &[String]) -> Vec<String> {
    match current(ws) {
        Some(b) if targets.is_empty() => b.targets.into_iter().collect(),
        _ => targets.to_vec(),
    }
}

/// 本体のブランチの一覧(名前順)。
pub fn list(ws: &Workspace) -> Vec<BranchMeta> {
    let Ok(entries) = fs::read_dir(branches_dir(ws)) else {
        return Vec::new();
    };
    let mut out: Vec<BranchMeta> = entries
        .flatten()
        .filter_map(|e| read_meta(&e.path()))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// スコープ(ターゲット名・namespace 名・glob)に入るターゲット。namespace や親を指定すると、
/// その配下も全部入る。
pub fn scope_targets(graph: &Graph, scope: &[String]) -> anyhow::Result<BTreeSet<String>> {
    anyhow::ensure!(
        !scope.is_empty(),
        "name the targets or namespaces the branch works on"
    );
    let mut out = BTreeSet::new();
    for p in scope {
        let mut found: BTreeSet<String> = graph.select(std::slice::from_ref(p)).unwrap_or_default();
        found.extend(
            graph
                .targets
                .iter()
                .filter(|t| found.iter().any(|f| t.name.starts_with(&format!("{f}."))))
                .map(|t| t.name.clone())
                .collect::<Vec<_>>(),
        );
        found.extend(
            graph
                .targets
                .iter()
                .filter(|t| t.name.starts_with(&format!("{p}.")))
                .map(|t| t.name.clone()),
        );
        anyhow::ensure!(!found.is_empty(), "no target or namespace matches '{p}'");
        out.extend(found);
    }
    Ok(out)
}

/// ターゲットが読むファイル: 宣言した入力と、前回の監視で見つけた入力。
fn reads(graph: &Graph, state: &StateDb, name: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(t) = graph.target(name) {
        out.extend(t.inputs.iter().map(|(_, p)| p.clone()));
    }
    if let Some(r) = state.get(name) {
        out.extend(r.discovered.iter().cloned());
    }
    out
}

/// どのファイルを固め、どれを編集できるようにするかを決める。足りない入力があれば、
/// 作る側のターゲットを挙げて失敗する。
pub fn plan(
    ws: &Workspace,
    graph: &Graph,
    state: &StateDb,
    scope: &[String],
) -> anyhow::Result<BranchPlan> {
    let targets = scope_targets(graph, scope)?;
    let mut producer: HashMap<&str, &str> = HashMap::new();
    for t in &graph.targets {
        for (_, o) in &t.outputs {
            producer.insert(o.as_str(), t.name.as_str());
        }
    }
    // ファイルごとの、読むターゲット(共有されているかを見る)。
    let mut readers: HashMap<String, BTreeSet<String>> = HashMap::new();
    for t in &graph.targets {
        for p in reads(graph, state, &t.name) {
            readers.entry(p).or_default().insert(t.name.clone());
        }
    }
    let mut p = BranchPlan {
        targets: targets.clone(),
        ..BranchPlan::default()
    };
    let mut not_built: BTreeMap<String, String> = BTreeMap::new();
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for name in &targets {
        for path in reads(graph, state, name) {
            if path.starts_with('/') {
                // ワークディレクトリの外(ツールなど)はそのまま見える。
                continue;
            }
            match producer.get(path.as_str()) {
                Some(by) if targets.contains(*by) => {}
                Some(by) => {
                    if ws.view(&path).exists() {
                        p.frozen.insert(path);
                    } else {
                        not_built.insert(path, (*by).to_string());
                    }
                }
                None => {
                    if !ws.view(&path).exists() {
                        missing.insert(path);
                    } else if readers
                        .get(&path)
                        .is_some_and(|r| r.iter().all(|t| targets.contains(t)))
                    {
                        p.editable.insert(path);
                    } else {
                        p.frozen.insert(path);
                    }
                }
            }
        }
        if let Some(t) = graph.target(name) {
            p.outputs.extend(t.outputs.iter().map(|(_, o)| o.clone()));
        }
    }
    for s in &graph.sources {
        p.editable.insert(s.path.clone());
    }
    if !not_built.is_empty() || !missing.is_empty() {
        let mut msg = String::from("cannot freeze the inputs of the branch:");
        let mut add: BTreeSet<&str> = BTreeSet::new();
        for (path, by) in &not_built {
            msg.push_str(&format!("\n  {path} is not built yet (made by {by})"));
            add.insert(by);
        }
        for path in &missing {
            msg.push_str(&format!("\n  {path} does not exist and no target makes it"));
        }
        if !add.is_empty() {
            msg.push_str(&format!(
                "\nadd {} to the scope, or build {} first",
                add.iter().copied().collect::<Vec<_>>().join(", "),
                if add.len() == 1 { "it" } else { "them" }
            ));
        }
        anyhow::bail!(msg);
    }
    Ok(p)
}

/// ブランチを作る。本体の必要なファイルを `.fm/branches/<名前>/` にコピーし、固めるものは
/// 読み取り専用にする。スコープのターゲットの記録も引き継ぐので、最新の状態から始まる。
pub fn create(
    ws: &Workspace,
    graph: &Graph,
    state: &StateDb,
    name: &str,
    scope: &[String],
) -> anyhow::Result<BranchMeta> {
    anyhow::ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'),
        "a branch name uses only a-z, 0-9, _ and -"
    );
    anyhow::ensure!(
        current(ws).is_none(),
        "make branches from the main work directory"
    );
    let plan = plan(ws, graph, state, scope)?;
    let dir = branch_dir(ws, name);
    anyhow::ensure!(!dir.exists(), "branch {name} already exists");
    // 作った人だけが書ける(ほかの人は読めるので、マージの確認はできる)。
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir.join(".fm").join("main"))
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let cache = HashCache::new(state.known_sigs(&ws.root));
    let mut base = BTreeMap::new();
    let copy = |rel: &str, read_only: bool, base: &mut BTreeMap<String, String>| {
        let src = ws.view(rel);
        let Ok(Some(sig)) = cache.sig(&src) else {
            return Ok::<(), anyhow::Error>(());
        };
        copy_path(&src, &dir.join(rel), read_only)
            .with_context(|| format!("cannot copy {rel} into the branch"))?;
        base.insert(rel.to_string(), sig.hash);
        Ok(())
    };
    for f in &plan.editable {
        copy(f, false, &mut base)?;
    }
    for f in &plan.outputs {
        copy(f, false, &mut base)?;
    }
    for f in &plan.frozen {
        copy(f, true, &mut base)?;
    }
    // スコープのターゲットの記録を引き継ぐ。
    let mut bstate = StateDb::open(&dir.join(".fm"))?;
    for t in &plan.targets {
        if let Some(r) = state.get(t) {
            bstate.put(t, r.clone())?;
        }
    }
    let meta = BranchMeta {
        name: name.to_string(),
        scope: scope.to_vec(),
        targets: plan.targets,
        created_ms: now_ms(),
        owner_uid: rustix::process::getuid().as_raw(),
        base,
        frozen: plan.frozen,
    };
    fs::write(meta_path(&dir), serde_json::to_string_pretty(&meta)?)?;
    Ok(meta)
}

/// ファイル(かディレクトリ)を、権限と更新時刻を保ったままコピーする。ファイルシステムが
/// 対応していれば、中身を複製しない高速コピー(reflink)を使う。
pub fn copy_path(src: &Path, dst: &Path, read_only: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        let _ = fs::remove_file(dst);
        return std::os::unix::fs::symlink(target, dst);
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_path(&e.path(), &dst.join(e.file_name()), read_only)?;
        }
        return Ok(());
    }
    let from = File::open(src)?;
    if dst.exists() {
        // 読み取り専用で置いたものを上書きできるように。
        let mut p = fs::metadata(dst)?.permissions();
        p.set_mode(p.mode() | 0o200);
        fs::set_permissions(dst, p)?;
    }
    let to = File::create(dst)?;
    if rustix::fs::ioctl_ficlone(&to, &from).is_err() {
        io::copy(&mut &from, &mut &to)?;
    }
    to.set_modified(meta.modified()?)?;
    let mut mode = meta.permissions().mode() & 0o7777;
    if read_only {
        mode &= !0o222;
    }
    fs::set_permissions(dst, fs::Permissions::from_mode(mode))?;
    Ok(())
}
