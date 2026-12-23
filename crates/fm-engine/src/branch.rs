//! ブランチ: フローの一部(スコープ)を、本体から切り出して別のディレクトリで開発する。
//!
//! ```text
//! <本体>/.fm/branches/<名前>/                  ブランチの中身(本体のワークディレクトリの丸ごとのコピー)
//! <本体>/.fm/branches/<名前>/.fm/branch.json   スコープ・作ったときの各ファイルの状態など
//! ```
//!
//! 作るときは、ワークディレクトリを丸ごとコピーする(対応していれば中身を複製しない reflink)。
//! どのファイルが要るかを入出力の宣言から求めることはしない(試行錯誤で変わるため)。代わりに
//! 各ファイルの (mtime, サイズ) を「作ったときの状態」として覚えておき、取り込むときに、
//! ブランチで実際に変わったファイルを運ぶ(`merge` を参照)。ワークディレクトリの外は、
//! 本体とブランチが同じものを読むので、コピーも取り込みもしない。
//!
//! ブランチの中では、スコープのターゲットだけが動き、外のものは今の結果をそのまま使う。
//! 書き込めるかどうかは Linux の権限そのもの(ブランチのディレクトリは作った人だけが書ける)。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use fm_graph::Graph;
use serde::{Deserialize, Serialize};

use crate::hash::now_ms;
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
    /// 作ったときの、各ファイルの (mtime ナノ秒, サイズ)。取り込むときに、どちらで変わったかを
    /// これと比べて見つける。
    pub base: BTreeMap<String, (i64, u64)>,
    /// 指定したスコープの上流で、作るときにまだ結果がなかったので、スコープに足したターゲット。
    #[serde(default)]
    pub added: BTreeSet<String>,
    /// 別のブランチを複製したものなら、その名前。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
}

/// 全部のジョブ(本体を複製したブランチのスコープ)。あとで足したジョブも入る。
const EVERYTHING: &str = "**";

impl BranchMeta {
    /// 画面に出すスコープ。
    pub fn scope_text(&self) -> String {
        if self.scope.iter().any(|s| s == EVERYTHING) {
            "everything".into()
        } else {
            self.scope.join(" ")
        }
    }
}

/// `scope`(ブランチの範囲)の外で、動かないジョブか。作られた子は、親と同じ。
pub fn is_fixed(scope: &BTreeSet<String>, infos: &[crate::TargetInfo], name: &str) -> bool {
    let mut n = name;
    loop {
        if scope.contains(n) {
            return false;
        }
        let up = infos.iter().find(|i| i.name == n);
        match up.and_then(|i| i.parent.as_deref()) {
            Some(p) => n = p,
            None => return true,
        }
    }
}

/// ブランチの中では、スコープとその上流(スコープが入力に使うものを作るターゲット)だけを見せる。
/// 下流や関係のないターゲットは隠す(意図せず実行しないように)。上流は動かさず、今の結果を使う。
pub fn restrict(ws: &Workspace, graph: &mut Graph) {
    if let Some(b) = current(ws) {
        restrict_to(&b, graph);
    }
}

fn restrict_to(b: &BranchMeta, graph: &mut Graph) {
    let names: Vec<String> = b
        .targets
        .iter()
        .filter(|t| graph.target(t).is_some())
        .cloned()
        .collect();
    let keep = if names.is_empty() {
        BTreeSet::new()
    } else {
        graph.closure(&names).unwrap_or_default()
    };
    graph.targets.retain(|t| keep.contains(&t.name));
}

/// ブランチの中で足したジョブも、作るときに指定したスコープ(`stats` など)に入るなら動かせるようにする。
pub fn widen(ws: &Workspace, graph: &Graph) -> anyhow::Result<()> {
    let Some(b) = current(ws) else {
        return Ok(());
    };
    let wide = widened(&b, graph);
    if wide != b {
        write_meta(&ws.root, &wide)?;
    }
    Ok(())
}

fn widened(b: &BranchMeta, graph: &Graph) -> BranchMeta {
    let mut b = b.clone();
    for p in &b.scope {
        // 名前を変えたり消したりして、もう何も当たらないものは飛ばす。
        b.targets
            .extend(scope_targets(graph, std::slice::from_ref(p)).unwrap_or_default());
    }
    b
}

/// 今 `fm build` をしたら見えるジョブだけにする(何も書かない)。
pub fn preview(ws: &Workspace, graph: &mut Graph) {
    if let Some(b) = current(ws) {
        restrict_to(&widened(&b, graph), graph);
    }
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

/// ブランチの説明を書く(途中で落ちても壊れないように、書き終えてから差し替える)。
pub fn write_meta(root: &Path, meta: &BranchMeta) -> anyhow::Result<()> {
    let path = meta_path(root);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_string_pretty(meta)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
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

/// ブランチを作る。ワークディレクトリを `.fm/branches/<名前>/` に丸ごとコピーし、ジョブの記録も
/// 引き継ぐ(最新の状態から始まる)。
pub fn create(
    ws: &Workspace,
    graph: &Graph,
    state: &StateDb,
    name: &str,
    scope: &[String],
) -> anyhow::Result<BranchMeta> {
    check_name(ws, name)?;
    anyhow::ensure!(
        current(ws).is_none(),
        "make branches from the main work directory"
    );
    let mut targets = scope_targets(graph, scope)?;
    // 上流でまだ結果がない(作られていない・出力がない)ものは、ブランチで作れるようにスコープに足す。
    let names: Vec<String> = targets.iter().cloned().collect();
    let mut added = BTreeSet::new();
    for up in graph.closure(&names).unwrap_or_default() {
        let Some(t) = graph.target(&up) else { continue };
        if targets.contains(&up) || t.run.is_empty() {
            continue;
        }
        let built = state.get(&up).is_some() && t.outputs.iter().all(|(_, o)| ws.view(o).exists());
        if !built {
            added.insert(up);
        }
    }
    targets.extend(added.iter().cloned());
    let dir = branch_dir(ws, name);
    make_dir(&dir)?;
    let mut base = BTreeMap::new();
    copy_tree(&ws.root, &dir, Path::new(""), &mut base)
        .with_context(|| format!("cannot copy the work directory into branch {name}"))?;
    // 中間表現も引き継ぐ(すぐに使えるように。ブランチで Flowfile を変えれば作り直す)。
    let _ = fs::copy(ws.graph_path(), dir.join(".fm").join("graph"));
    let mut bstate = StateDb::open(&dir.join(".fm"))?;
    for (t, r) in state.records() {
        bstate.put(t, r.clone())?;
    }
    let meta = BranchMeta {
        name: name.to_string(),
        scope: scope.to_vec(),
        targets,
        created_ms: now_ms(),
        owner_uid: rustix::process::getuid().as_raw(),
        base,
        added,
        copied_from: None,
    };
    write_meta(&dir, &meta)?;
    Ok(meta)
}

/// 使える名前で、まだないか。
pub fn check_name(ws: &Workspace, name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'),
        "a branch name uses only a-z, 0-9, _ and -"
    );
    anyhow::ensure!(
        name != crate::merge::MAIN,
        "main is the main work directory"
    );
    anyhow::ensure!(
        !branch_dir(ws, name).exists(),
        "branch {name} already exists"
    );
    Ok(())
}

/// 作った人だけが書ける(ほかの人は読めるので、マージの確認はできる)。
fn make_dir(dir: &Path) -> anyhow::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir.join(".fm").join("main"))
        .with_context(|| format!("cannot create {}", dir.display()))
}

/// ブランチの名前を変える。`ws` は本体。中のジョブが動いている間は断る。
///
/// 本体の側のマージの判断と、ほかのブランチの「どれの複製か」も、新しい名前にする。
pub fn rename(ws: &Workspace, from: &str, to: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        from != crate::merge::MAIN,
        "main is the main work directory; it has no other name"
    );
    let src = branch_dir(ws, from);
    let Some(mut meta) = read_meta(&src) else {
        anyhow::bail!("no branch named {from}; see `fm branch`");
    };
    check_name(ws, to)?;
    let at = Workspace {
        root: src.clone(),
        variant: None,
    };
    // 終わるまで持っておき、途中で動き始めないようにする。
    let mut locks = Vec::new();
    for t in &meta.targets {
        match crate::lock::JobLock::try_acquire(&at, t, "fm branch rename")? {
            crate::lock::TryLock::Acquired(l) => locks.push(l),
            crate::lock::TryLock::Held(_) => {
                anyhow::bail!("{t} is running in {from}; rename it when the run is done")
            }
        }
    }
    let dst = branch_dir(ws, to);
    fs::rename(&src, &dst).with_context(|| format!("cannot rename branch {from}"))?;
    meta.name = to.to_string();
    if let Err(e) = write_meta(&dst, &meta) {
        // 名前の食い違ったものを残さない。
        let _ = fs::rename(&dst, &src);
        return Err(e.context(format!("cannot rename branch {from}")));
    }
    drop(locks);
    // ここからは表示のためのもので、できなくても名前の変更は済んでいる。
    crate::merge::rename_decision(ws, from, to);
    for mut b in list(ws) {
        if b.copied_from.as_deref() == Some(from) {
            b.copied_from = Some(to.to_string());
            let _ = write_meta(&branch_dir(ws, &b.name), &b);
        }
    }
    Ok(())
}

/// ブランチを複製する(試しに取り込んで動かしてみるときなど)。`ws` は本体。
///
/// 中身・ジョブの記録・履歴を引き継ぎ、自分のものになる。比べる元(`base`)も元のブランチと同じなので、
/// 本体へは、元のブランチと同じように取り込める。マージの依頼は引き継がない。
///
/// 本体(`main`)を複製すると、全部のジョブを動かせるブランチになる。
pub fn copy(ws: &Workspace, from: &str, name: &str) -> anyhow::Result<BranchMeta> {
    check_name(ws, name)?;
    if from == crate::merge::MAIN {
        let Some(graph) = crate::load_graph(ws)? else {
            anyhow::bail!("the flow has not been built yet; run `fm build`");
        };
        let state = StateDb::read_only(&ws.state_dir());
        let mut meta = create(ws, &graph, &state, name, &[EVERYTHING.to_string()])?;
        meta.copied_from = Some(from.to_string());
        write_meta(&branch_dir(ws, name), &meta)?;
        return Ok(meta);
    }
    let src = branch_dir(ws, from);
    let Some(meta) = read_meta(&src) else {
        anyhow::bail!("no branch named {from}; see `fm branch`");
    };
    let dir = branch_dir(ws, name);
    make_dir(&dir)?;
    copy_tree(&src, &dir, Path::new(""), &mut BTreeMap::new())
        .with_context(|| format!("cannot copy branch {from}"))?;
    for f in ["graph", "runs"] {
        let f = Path::new(".fm").join(f);
        if src.join(&f).exists() {
            copy_path(&src.join(&f), &dir.join(&f))
                .with_context(|| format!("cannot copy {} of branch {from}", f.display()))?;
        }
    }
    let mut state = StateDb::open(&dir.join(".fm"))?;
    for (t, r) in crate::state::read_records(&src.join(".fm")) {
        state.put(&t, r)?;
    }
    let meta = BranchMeta {
        name: name.to_string(),
        created_ms: now_ms(),
        owner_uid: rustix::process::getuid().as_raw(),
        copied_from: Some(from.to_string()),
        ..meta
    };
    write_meta(&dir, &meta)?;
    Ok(meta)
}

/// `src/rel` の中身を `dst/rel` にコピーし、各ファイルの (mtime, サイズ) を `base` に入れる。
/// 先頭の `.fm`(fm の状態とブランチ自身)は飛ばす。
fn copy_tree(
    src: &Path,
    dst: &Path,
    rel: &Path,
    base: &mut BTreeMap<String, (i64, u64)>,
) -> io::Result<()> {
    for e in fs::read_dir(src.join(rel))? {
        let e = e?;
        let r = rel.join(e.file_name());
        if r == Path::new(".fm") {
            continue;
        }
        let ft = e.file_type()?;
        if ft.is_dir() {
            fs::create_dir_all(dst.join(&r))?;
            copy_tree(src, dst, &r, base)?;
        } else if ft.is_file() || ft.is_symlink() {
            copy_path(&src.join(&r), &dst.join(&r))?;
            if let Some((mtime, size, false)) = crate::hash::stat(&src.join(&r))? {
                base.insert(r.to_string_lossy().into_owned(), (mtime, size));
            }
        }
    }
    Ok(())
}

/// ファイル(かディレクトリ)を、権限と更新時刻を保ったままコピーする。ファイルシステムが
/// 対応していれば、中身を複製しない高速コピー(reflink)を使う。
pub fn copy_path(src: &Path, dst: &Path) -> io::Result<()> {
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
            copy_path(&e.path(), &dst.join(e.file_name()))?;
        }
        return Ok(());
    }
    let from = File::open(src)?;
    if dst.exists() {
        // 読み取り専用のものも上書きできるように。
        let mut p = fs::metadata(dst)?.permissions();
        p.set_mode(p.mode() | 0o200);
        fs::set_permissions(dst, p)?;
    }
    let to = File::create(dst)?;
    if rustix::fs::ioctl_ficlone(&to, &from).is_err() {
        io::copy(&mut &from, &mut &to)?;
    }
    to.set_modified(meta.modified()?)?;
    let mode = meta.permissions().mode() & 0o7777;
    fs::set_permissions(dst, fs::Permissions::from_mode(mode))?;
    Ok(())
}
