//! ワークディレクトリ(Flowfile のあるディレクトリ)と、その中の `.fm/`。
//!
//! ```text
//! <root>/Flowfile
//! <root>/.fm/graph            中間表現(fm build が書く)
//! <root>/.fm/state.jsonl      各ターゲットの前回成功時の記録
//! <root>/.fm/runs/<id>/       実行ごとの履歴(jobs.jsonl・ログ・生成した子)
//! <root>/.fm/suggestions.jsonl 実行時の監視で見つけた、宣言されていない入出力
//! <root>/.fm/run-<uid>.sock   実行中の fm run への接続口(利用者ごと。本人だけがつなげる)
//! <root>/.fm/variants/<v>/    条件(バリアント)ごとの graph・state・runs
//! ```

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use fm_graph::Graph;

pub const FLOWFILE: &str = "Flowfile";

#[derive(Debug, Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub variant: Option<String>,
}

impl Workspace {
    /// `start` から親へ向かって Flowfile を探す。
    pub fn find(start: &Path, variant: Option<String>) -> anyhow::Result<Self> {
        let start = start
            .canonicalize()
            .with_context(|| format!("cannot access {}", start.display()))?;
        let mut dir = Some(start.as_path());
        while let Some(d) = dir {
            if d.join(FLOWFILE).is_file() {
                return Ok(Self {
                    root: d.to_path_buf(),
                    variant,
                });
            }
            dir = d.parent();
        }
        anyhow::bail!(
            "no {FLOWFILE} found in {} or any parent directory",
            start.display()
        )
    }

    /// `.fm/`(全バリアント共通)。
    pub fn fm_dir(&self) -> PathBuf {
        self.root.join(".fm")
    }

    /// このバリアントの状態を置くディレクトリ。
    pub fn state_dir(&self) -> PathBuf {
        match &self.variant {
            Some(v) => self.fm_dir().join("variants").join(v),
            None => self.fm_dir(),
        }
    }

    pub fn graph_path(&self) -> PathBuf {
        self.state_dir().join("graph")
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.state_dir().join("runs")
    }

    /// ブランチを外(`<本体>/.fm/branches/<名前>`)から見ているなら、中に入ったときのパス(本体と同じ)。
    fn seen_from_inside(&self) -> Workspace {
        let mut root = self.root.as_path();
        if let Some(main) = root
            .parent()
            .filter(|p| p.ends_with(".fm/branches"))
            .and_then(|p| p.parent()?.parent())
        {
            root = main;
        }
        // ブランチの中から見た本体。
        if root.ends_with(".fm/main")
            && let Some(r) = root.parent().and_then(Path::parent)
        {
            root = r;
        }
        Workspace {
            root: root.to_path_buf(),
            variant: self.variant.clone(),
        }
    }

    /// 実行中の fm run への接続口。セッションは起動した人の権限でジョブを動かすので、利用者ごとに分ける。
    /// Unix ドメインソケットのパス長の上限(約 108 バイト)を超える場合は、自分だけが使える場所
    /// (`who::private_dir`)に、ワークディレクトリごとの名前で置く。
    pub fn socket_path(&self) -> PathBuf {
        let me = rustix::process::getuid().as_raw();
        let name = format!("run-{me}.sock");
        let preferred = self.state_dir().join(&name);
        // 中から見ても外から見ても同じ場所になるように、中から見たパスで決める。
        let inside = self.seen_from_inside().state_dir();
        if inside.join(&name).as_os_str().len() < 100 {
            return preferred;
        }
        // 安全な場所がなければ、長いままのパスを返す(接続口を作れず、理由つきで失敗する)。
        let Some(dir) = crate::who::private_dir() else {
            return preferred;
        };
        // ブランチの中は本体と同じパスに見えるので、ブランチの名前も混ぜる。
        let mut key = inside.as_os_str().as_encoded_bytes().to_vec();
        if let Some(b) = crate::branch::current(self) {
            key.extend_from_slice(format!("\0branch {}", b.name).as_bytes());
        }
        let id = fm_lang::hash_hex(&key);
        dir.join(format!("fm-{}.sock", &id[..16]))
    }

    pub fn suggestions_path(&self) -> PathBuf {
        self.state_dir().join("suggestions.jsonl")
    }

    /// 条件(バリアント)の overlayfs の上位層と作業用ディレクトリ。
    ///
    /// overlayfs は層が重なることを許さないので、ワークディレクトリの外
    /// (`$XDG_DATA_HOME/fm/variants/<ワークディレクトリごとの ID>/<条件>/`)に置く。
    pub fn variant_dirs(&self) -> Option<(PathBuf, PathBuf)> {
        let v = self.variant.as_ref()?;
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .unwrap_or_else(|| self.fm_dir().join("data"));
        let id = fm_lang::hash_hex(self.root.as_os_str().as_encoded_bytes());
        let dir = base.join("fm").join("variants").join(&id[..16]).join(v);
        Some((dir.join("upper"), dir.join("work")))
    }

    /// ジョブから見えるパス。条件の実行では、上位層にあればそちらを指す
    /// (削除の印が付いていれば、存在しないパスを返す)。
    pub fn view(&self, rel: &str) -> PathBuf {
        let base = self.abs(rel);
        if let Some((upper, _)) = self.variant_dirs()
            && let Ok(r) = base.strip_prefix(&self.root)
        {
            let u = upper.join(r);
            if let Ok(m) = std::fs::symlink_metadata(&u) {
                use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
                if m.file_type().is_char_device() && m.rdev() == 0 {
                    return PathBuf::from("/nonexistent/fm-whiteout");
                }
                return u;
            }
        }
        base
    }

    /// ジョブが書き込む先として用意するパス(条件の実行では上位層)。
    pub fn write_target(&self, rel: &str) -> PathBuf {
        let base = self.abs(rel);
        if let Some((upper, _)) = self.variant_dirs()
            && let Ok(r) = base.strip_prefix(&self.root)
        {
            return upper.join(r);
        }
        base
    }

    /// ワークディレクトリからの相対パスを絶対パスにする。
    pub fn abs(&self, rel: &str) -> PathBuf {
        if rel.starts_with('/') {
            PathBuf::from(rel)
        } else {
            self.root.join(rel)
        }
    }
}

/// `fm build` の結果。
pub struct Compiled {
    pub graph: Graph,
    pub warnings: Vec<fm_lang::Diag>,
    pub lints: Vec<fm_lang::Diag>,
}

/// Flowfile を評価して中間表現を書き出す。
pub fn compile(ws: &Workspace) -> Result<Compiled, Vec<fm_lang::Diag>> {
    let out = fm_lang::build(&ws.root, ws.variant.as_deref())?;
    let mut graph = out.graph;
    if let Some(v) = &ws.variant {
        graph.variant = Some(v.clone());
    }
    if let Err(e) = write_graph(ws, &graph) {
        return Err(vec![fm_lang::Diag::error(None, format!("{e:#}"))]);
    }
    if let Err(e) = crate::branch::widen(ws, &graph) {
        return Err(vec![fm_lang::Diag::error(None, format!("{e:#}"))]);
    }
    crate::branch::restrict(ws, &mut graph);
    Ok(Compiled {
        graph,
        warnings: out.warnings,
        lints: out.lints,
    })
}

pub fn write_graph(ws: &Workspace, graph: &Graph) -> anyhow::Result<()> {
    let path = ws.graph_path();
    std::fs::create_dir_all(ws.state_dir())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, graph.to_text())?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// 中間表現を読む。まだなければ `None`。
pub fn load_graph(ws: &Workspace) -> anyhow::Result<Option<Graph>> {
    let path = ws.graph_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let mut g =
                Graph::from_text(&text).with_context(|| format!("in {}", path.display()))?;
            crate::branch::restrict(ws, &mut g);
            Ok(Some(g))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// 前回の `fm build` 以降に変わった記述ファイルとグロブ。空なら最新。
pub fn stale_reasons(ws: &Workspace, graph: &Graph) -> Vec<String> {
    let mut out = Vec::new();
    for src in &graph.sources {
        match std::fs::read(ws.root.join(&src.path)) {
            Ok(bytes) if fm_lang::hash_hex(&bytes) == src.hash => {}
            Ok(_) => out.push(format!("{} was modified", src.path)),
            Err(_) => out.push(format!("{} was removed", src.path)),
        }
    }
    for e in &graph.environ {
        let now = std::env::var(&e.name).map(|v| fm_lang::hash_hex(v.as_bytes()));
        match now {
            Ok(h) if h == e.hash => {}
            Ok(_) => out.push(format!("environment variable {} changed", e.name)),
            Err(_) => out.push(format!("environment variable {} is no longer set", e.name)),
        }
    }
    for g in &graph.globs {
        if fm_lang::glob_hash(&ws.root, &g.pattern) != g.hash {
            out.push(format!("files matching '{}' changed", g.pattern));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_has_one_socket_from_inside_and_outside() {
        let at = |root: String| Workspace {
            root: root.into(),
            variant: None,
        };
        let name = |w: &Workspace| w.socket_path().file_name().unwrap().to_owned();
        for main in ["/p/x".to_string(), format!("/{}", "long/".repeat(30))] {
            let main = main.trim_end_matches('/').to_string();
            let inside = at(main.clone());
            for seen in [
                format!("{main}/.fm/branches/dev"),
                format!("{main}/.fm/main/.fm/branches/dev"),
                format!("{main}/.fm/main"),
            ] {
                let outside = at(seen);
                assert_eq!(outside.seen_from_inside().root, inside.root);
                assert_eq!(name(&outside), name(&inside));
            }
        }
    }

    #[test]
    fn finds_compiles_and_detects_staleness() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FLOWFILE),
            "Target t\n    Run\n        echo hi\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let ws = Workspace::find(&dir.path().join("sub"), None).unwrap();
        assert_eq!(ws.root, dir.path().canonicalize().unwrap());
        assert!(load_graph(&ws).unwrap().is_none());

        let c = compile(&ws).unwrap_or_else(|e| panic!("{e:?}"));
        let g = load_graph(&ws).unwrap().unwrap();
        assert_eq!(g, c.graph);
        assert!(stale_reasons(&ws, &g).is_empty());

        std::fs::write(
            dir.path().join(FLOWFILE),
            "Target t\n    Run\n        echo bye\n",
        )
        .unwrap();
        assert_eq!(stale_reasons(&ws, &g), vec!["Flowfile was modified"]);
    }
}
