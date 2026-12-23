//! ジョブをサンドボックスで実行し、監視の結果を判定と提案に使う。
//!
//! - 宣言されていない入力(ワークディレクトリ内で実際に読んだファイル)は、すぐに再実行の
//!   判定に使う(記述を直さなくても、変われば再実行される)
//! - 宣言されていない入出力は `.fm/suggestions.jsonl` に貯め、`fm complete` が記述への追加を提案する

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fm_graph::Target;
use serde::{Deserialize, Serialize};

use crate::exec::Wrapper;
use crate::history::RunDir;
use crate::run::RunOptions;
use crate::workspace::Workspace;

/// 1 回の実行で見つかった、宣言されていない入出力(ワークディレクトリからの相対パス)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub target: String,
    pub run: String,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub trace: bool,
    /// 条件(バリアント)の overlayfs(上位層, 作業用)。
    pub overlay: Option<(PathBuf, PathBuf)>,
}

/// この環境でサンドボックスが使えるか確かめる。使えなければ理由を返す。
pub fn probe(ws: &Workspace) -> Result<(), String> {
    let exe = fm_sandbox::current_exe().map_err(|e| e.to_string())?;
    let opts = fm_sandbox::Options {
        root: ws.root.clone(),
        probe: true,
        ..fm_sandbox::Options::default()
    };
    let out = std::process::Command::new(exe)
        .arg("__sandbox")
        .args(opts.to_args())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// 実行の設定に、サンドボックスでの起動と監視結果の読み取りを組み込む。
pub fn configure(ws: &Workspace, opts: &mut RunOptions, settings: &Settings) -> anyhow::Result<()> {
    let exe = fm_sandbox::current_exe()?;
    let root = ws.root.clone();
    let trace = settings.trace && fm_sandbox::trace::supported();
    let overlay = settings.overlay.clone();
    opts.wrapper = Some(Arc::new(move |t: &Target, run: &RunDir| {
        let o = fm_sandbox::Options {
            root: root.clone(),
            tmp: Some(run.path.join("tmp").join(&t.name)),
            trace: trace.then(|| trace_path(run, &t.name)),
            overlay: overlay.clone(),
            probe: false,
            command: Vec::new(),
        };
        let _ = std::fs::create_dir_all(run.path.join("trace"));
        Some(Wrapper {
            program: exe.clone(),
            args: std::iter::once("__sandbox".to_string())
                .chain(o.to_args())
                .collect(),
        })
    }));
    let view_ws = ws.clone();
    let root = ws.root.clone();
    let suggestions = ws.suggestions_path();
    opts.after_job = Some(Arc::new(move |t: &Target, run: &RunDir| {
        let path = trace_path(run, &t.name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        let Ok(result) = serde_json::from_str::<fm_sandbox::TraceResult>(&text) else {
            return Vec::new();
        };
        let is_file = |rel: &str| view_ws.view(rel).is_file();
        // ファイル一覧(FileList)に書かれたファイルも、宣言した入力として扱う。
        let listed = crate::state::input_files(&view_ws, t);
        let (reads, writes) = undeclared(&root, t, &listed, &result, &is_file);
        if !reads.is_empty() || !writes.is_empty() {
            let s = Suggestion {
                target: t.name.clone(),
                run: run.id.clone(),
                reads: reads.clone(),
                writes,
            };
            if let (Ok(line), Ok(mut f)) = (
                serde_json::to_string(&s),
                crate::history::append_file(&suggestions),
            ) {
                let _ = writeln!(f, "{line}");
            }
        }
        reads
    }));
    Ok(())
}

fn trace_path(run: &RunDir, target: &str) -> PathBuf {
    run.path.join("trace").join(format!("{target}.json"))
}

/// 監視の結果から、宣言されていない入力と出力を求める(ワークディレクトリ内のものだけ)。
pub fn undeclared(
    root: &Path,
    t: &Target,
    listed: &[String],
    r: &fm_sandbox::TraceResult,
    is_file: &dyn Fn(&str) -> bool,
) -> (Vec<String>, Vec<String>) {
    let declared: BTreeSet<&str> = t
        .input_paths()
        .chain(t.output_paths())
        .chain(listed.iter().map(String::as_str))
        .collect();
    let rel = |p: &str| -> Option<String> {
        let r = Path::new(p)
            .strip_prefix(root)
            .ok()?
            .to_string_lossy()
            .into_owned();
        (!r.is_empty() && !r.starts_with(".fm/") && r != ".fm").then_some(r)
    };
    let written: BTreeSet<String> = r.writes.iter().filter_map(|p| rel(p)).collect();
    let reads = r
        .reads
        .iter()
        .filter_map(|p| rel(p))
        .filter(|p| !declared.contains(p.as_str()) && !written.contains(p) && is_file(p))
        .collect();
    let writes = written
        .iter()
        .filter(|p| !declared.contains(p.as_str()) && is_file(p))
        .cloned()
        .collect();
    (reads, writes)
}

/// ターゲットごとの最新の提案。
pub fn read_suggestions(ws: &Workspace) -> Vec<Suggestion> {
    let Ok(f) = std::fs::File::open(ws.suggestions_path()) else {
        return Vec::new();
    };
    let mut latest: Vec<Suggestion> = Vec::new();
    for s in BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Suggestion>(&l).ok())
    {
        latest.retain(|x| x.target != s.target);
        latest.push(s);
    }
    latest
}

/// 提案を書き直す(取り込んだものを消すため)。
pub fn write_suggestions(ws: &Workspace, items: &[Suggestion]) -> anyhow::Result<()> {
    let mut text = String::new();
    for s in items {
        text.push_str(&serde_json::to_string(s)?);
        text.push('\n');
    }
    std::fs::write(ws.suggestions_path(), text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_undeclared() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["in.v", "inc.vh", "out.v", "extra.log"] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        let mut t = Target::new("t");
        t.inputs.push(("i".into(), "in.v".into()));
        t.outputs.push(("o".into(), "out.v".into()));
        let abs = |p: &str| root.join(p).to_string_lossy().into_owned();
        let r = fm_sandbox::TraceResult {
            reads: [
                abs("in.v"),
                abs("inc.vh"),
                "/usr/lib/libc.so".into(),
                abs(".fm/graph"),
            ]
            .into(),
            writes: [abs("out.v"), abs("extra.log"), abs("gone.tmp")].into(),
            ..Default::default()
        };
        let is_file = |p: &str| root.join(p).is_file();
        let (reads, writes) = undeclared(root, &t, &[], &r, &is_file);
        assert_eq!(reads, vec!["inc.vh"]);
        assert_eq!(writes, vec!["extra.log"]);
    }
}
