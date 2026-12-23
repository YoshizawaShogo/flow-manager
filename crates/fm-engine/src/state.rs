//! 各ターゲットの前回成功時の記録(`.fm/state.jsonl`)と、再実行の判定。
//!
//! 1 行が 1 件の JSON で、同じターゲットは後の行が勝つ。完了するたびに追記するので、
//! 途中で中断しても完了済みの記録は残る。行が増えすぎたら開くときに書き直す。

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};

use fm_graph::Target;
use serde::{Deserialize, Serialize};

use crate::hash::{FileSig, HashCache};
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Run・Env・入出力の宣言をまとめたハッシュ。
    pub cmd: String,
    /// 宣言した入力の、記録時点の状態。監視で見つけた(宣言されていない)入力は含めない
    /// (fm は提案するだけで、判定には使わない)。
    pub inputs: Vec<(String, FileSig)>,
    pub outputs: Vec<(String, FileSig)>,
    pub duration_ms: u64,
    pub finished_ms: u64,
    /// ManagedTarget が前回出した Enable の要求(1 件 1 行、語はタブ区切り)。
    /// 入力が変わっていなければ、判定のスクリプトを実行せずにこれで子を作る。
    #[serde(default)]
    pub enables: Vec<String>,
    /// ジョブが使った変数・Param の値(展開した後)。パラメータも依存の一つなので、コマンドの
    /// ハッシュが変わったときに、どれが変わったのかを示すのに使う。
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// 利用者が「変わった」と印を付けた(次の実行で動かす)。成功するか accept すると記録ごと
    /// 新しくなるので、そのとき消える。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marked: bool,
}

/// 利用者が印を付けたときの理由(ファイルが実際に変わったものと区別する)。
pub const MARKED: &str = "marked as changed by hand";

/// 「コマンドや宣言が変わった」の理由(どのパラメータかが分からないとき)。
pub const COMMAND_CHANGED: &str = "command or declarations changed";

/// ジョブが使う変数・Param の、今の値。
pub fn param_values(graph: &fm_graph::Graph, t: &Target) -> BTreeMap<String, String> {
    t.uses
        .iter()
        .filter_map(|u| {
            graph
                .symbols
                .iter()
                .find(|s| &s.name == u)
                .map(|s| (u.clone(), s.value.clone()))
        })
        .collect()
}

/// コマンドのハッシュが変わったとき、変わったパラメータを言葉にする(分からなければ `None`)。
pub fn changed_params(graph: &fm_graph::Graph, t: &Target, rec: &Record) -> Option<String> {
    if rec.params.is_empty() {
        return None;
    }
    let now = param_values(graph, t);
    let changes: Vec<String> = now
        .iter()
        .filter(|(k, v)| rec.params.get(*k) != Some(v))
        .map(|(k, v)| match rec.params.get(k) {
            Some(old) => format!("parameter {k} changed ({old} → {v})"),
            None => format!("parameter {k} is new ({v})"),
        })
        .collect();
    (!changes.is_empty()).then(|| changes.join(", "))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Entry {
    Put { target: String, record: Record },
    Remove { target: String },
}

#[derive(Debug)]
pub struct StateDb {
    path: PathBuf,
    records: HashMap<String, Record>,
    log: Option<File>,
    /// 使っている間の共有ロック(書き直しは、ほかに誰も使っていないときだけ)。
    /// 読むだけで開いたときは、ない。
    _lock: Option<crate::lock::StateLock>,
}

/// 読むだけで記録を全部取り出す(ロックも作らないので、書き込めない場所のものも読める)。
pub fn read_records(state_dir: &Path) -> HashMap<String, Record> {
    read_all(&state_dir.join("state.jsonl")).0
}

/// 記録を全部読む: (ターゲットごとの最新の記録, 行数)。中断で壊れた最終行は読み飛ばす。
fn read_all(path: &Path) -> (HashMap<String, Record>, usize) {
    let mut records = HashMap::new();
    let mut lines = 0usize;
    if let Ok(f) = File::open(path) {
        for line in BufReader::new(f).lines() {
            let Ok(line) = line else { break };
            lines += 1;
            match serde_json::from_str::<Entry>(&line) {
                Ok(Entry::Put { target, record }) => {
                    records.insert(target, record);
                }
                Ok(Entry::Remove { target }) => {
                    records.remove(&target);
                }
                Err(_) => {}
            }
        }
    }
    (records, lines)
}

/// 最新の記録だけに書き直す。
fn compact(path: &Path, records: &HashMap<String, Record>) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        let mut keys: Vec<&String> = records.keys().collect();
        keys.sort();
        for k in keys {
            let e = Entry::Put {
                target: k.clone(),
                record: records[k].clone(),
            };
            writeln!(f, "{}", serde_json::to_string(&e)?)?;
        }
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

impl StateDb {
    pub fn open(state_dir: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(state_dir)?;
        let lock = crate::lock::StateLock::shared(state_dir)?;
        let path = state_dir.join("state.jsonl");
        let (records, lines) = read_all(&path);
        let mut db = Self {
            path,
            records,
            log: None,
            _lock: Some(lock),
        };
        if lines > 200 && lines > db.records.len() * 3 {
            // ほかの実行が追記している最中に書き直すと、その追記が消えるので、ひとりのときだけ。
            let records = db.records.clone();
            let path = db.path.clone();
            if let Some(l) = &db._lock {
                l.if_alone(|| compact(&path, &records))?;
            }
            db.log = None;
        }
        Ok(db)
    }

    /// 読むだけ(ロックもファイルも作らない。書けない場所のものも見られる)。書こうとすると失敗する。
    pub fn read_only(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("state.jsonl"),
            records: read_records(state_dir),
            log: None,
            _lock: None,
        }
    }

    pub fn get(&self, target: &str) -> Option<&Record> {
        self.records.get(target)
    }

    /// ほかの実行が書いたかもしれないので、1 つのターゲットの記録をファイルから読み直す。
    pub fn refresh(&mut self, target: &str) {
        let (mut all, _) = read_all(&self.path);
        match all.remove(target) {
            Some(r) => {
                self.records.insert(target.to_string(), r);
            }
            None => {
                self.records.remove(target);
            }
        }
    }

    /// すべての記録(ターゲット名と、前回成功したときの記録)。
    pub fn records(&self) -> impl Iterator<Item = (&str, &Record)> {
        self.records.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn put(&mut self, target: &str, record: Record) -> anyhow::Result<()> {
        self.append(&Entry::Put {
            target: target.to_string(),
            record: record.clone(),
        })?;
        self.records.insert(target.to_string(), record);
        Ok(())
    }

    pub fn remove(&mut self, target: &str) -> anyhow::Result<()> {
        if self.records.remove(target).is_some() {
            self.append(&Entry::Remove {
                target: target.to_string(),
            })?;
        }
        Ok(())
    }

    fn append(&mut self, e: &Entry) -> anyhow::Result<()> {
        anyhow::ensure!(self._lock.is_some(), "the state was opened only to read");
        if self.log.is_none() {
            self.log = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
        }
        let mut line = serde_json::to_string(e)?;
        line.push('\n');
        if let Some(f) = self.log.as_mut() {
            f.write_all(line.as_bytes())?;
        }
        Ok(())
    }

    /// ハッシュキャッシュの初期値(記録済みのファイルの状態)。
    pub fn known_sigs(&self, root: &Path) -> Vec<(String, FileSig)> {
        let mut out = Vec::new();
        for r in self.records.values() {
            for (p, s) in r.inputs.iter().chain(&r.outputs) {
                out.push((abs(root, p).to_string_lossy().into_owned(), s.clone()));
            }
        }
        out
    }
}

fn abs(root: &Path, p: &str) -> PathBuf {
    if p.starts_with('/') {
        PathBuf::from(p)
    } else {
        root.join(p)
    }
}

/// Run・Env・入出力の宣言のハッシュ。どれかが変われば再実行する。
pub fn command_hash(t: &Target) -> String {
    let mut h = blake3::Hasher::new();
    let mut put = |tag: &str, s: &str| {
        h.update(tag.as_bytes()).update(s.as_bytes()).update(b"\0");
    };
    for r in &t.run {
        put("r", r);
    }
    for (k, v) in &t.env {
        put("e", &format!("{k}={v}"));
    }
    for (n, p) in &t.inputs {
        put("i", &format!("{n}={p}"));
    }
    for (n, p) in &t.outputs {
        put("o", &format!("{n}={p}"));
    }
    // ManagedTarget の候補が変われば、判定をやり直す。
    for c in &t.candidates {
        put("c", c);
    }
    h.finalize().to_hex().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    Run(String),
}

/// 前回の記録と比べて、実行が必要かを判定する。
pub fn decide(ws: &Workspace, t: &Target, rec: Option<&Record>, cache: &HashCache) -> Decision {
    let Some(rec) = rec else {
        return Decision::Run("never run successfully".into());
    };
    if rec.marked {
        return Decision::Run(MARKED.into());
    }
    if rec.cmd != command_hash(t) {
        return Decision::Run(COMMAND_CHANGED.into());
    }
    for (_, o) in &t.outputs {
        match cache.sig(&ws.view(o)) {
            Ok(Some(sig)) => match rec.outputs.iter().find(|(p, _)| p == o) {
                Some((_, prev)) if prev.hash == sig.hash => {}
                Some(_) => return Decision::Run(format!("output {o} was modified outside of fm")),
                None => return Decision::Run(format!("output {o} was not produced last time")),
            },
            Ok(None) => return Decision::Run(format!("output {o} does not exist")),
            Err(e) => return Decision::Run(format!("cannot read output {o}: {e}")),
        }
    }
    for i in input_files(ws, t) {
        if !rec.inputs.iter().any(|(p, _)| *p == i) {
            return Decision::Run(format!("input {i} is new"));
        }
    }
    for (p, prev) in &rec.inputs {
        match cache.sig(&ws.view(p)) {
            Ok(Some(sig)) if sig.hash == prev.hash => {}
            Ok(Some(_)) => return Decision::Run(format!("input {p} changed")),
            Ok(None) => return Decision::Run(format!("input {p} does not exist")),
            Err(e) => return Decision::Run(format!("cannot read input {p}: {e}")),
        }
    }
    Decision::UpToDate
}

/// 最新と判定した記録のうち、mtime やサイズは変わったが中身(ハッシュ)が同じファイルの状態を、
/// 今のものに書き換えた記録。何も変わっていなければ `None`。ファイル自体の mtime には触らない
/// (次回からハッシュを計算し直さずに済むように、記録の側を合わせる)。
pub fn refreshed(ws: &Workspace, rec: &Record, cache: &HashCache) -> Option<Record> {
    let mut changed = false;
    let mut fix = |items: &[(String, FileSig)]| -> Vec<(String, FileSig)> {
        items
            .iter()
            .map(|(p, prev)| match cache.sig(&ws.view(p)) {
                Ok(Some(now))
                    if now.hash == prev.hash
                        && (now.mtime_ns, now.size) != (prev.mtime_ns, prev.size) =>
                {
                    changed = true;
                    (p.clone(), now)
                }
                _ => (p.clone(), prev.clone()),
            })
            .collect()
    };
    let inputs = fix(&rec.inputs);
    let outputs = fix(&rec.outputs);
    changed.then(|| Record {
        inputs,
        outputs,
        ..rec.clone()
    })
}

/// ジョブの入力のファイル: 宣言した入力と、ファイル一覧(`FileList` 型)に書かれたファイル。
/// 一覧は判定のたびに読み直す。
pub fn input_files(ws: &Workspace, t: &Target) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, p) in &t.inputs {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    for l in &t.filelists {
        for p in crate::filelist::extract(ws, l) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// 成功したジョブの記録を作る(宣言した入出力だけ)。
pub fn make_record(ws: &Workspace, t: &Target, cache: &HashCache, duration_ms: u64) -> Record {
    let mut inputs = Vec::new();
    for p in input_files(ws, t) {
        if let Ok(Some(sig)) = cache.sig(&ws.view(&p)) {
            inputs.push((p, sig));
        }
    }
    let mut outputs = Vec::new();
    for (_, o) in &t.outputs {
        if let Ok(Some(sig)) = cache.sig(&ws.view(o)) {
            outputs.push((o.clone(), sig));
        }
    }
    Record {
        cmd: command_hash(t),
        inputs,
        outputs,
        duration_ms,
        finished_ms: crate::hash::now_ms(),
        enables: Vec::new(),
        params: BTreeMap::new(),
        marked: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        let mut t = Target::new("t");
        t.inputs.push(("i".into(), "in.txt".into()));
        t.outputs.push(("o".into(), "out.txt".into()));
        t.run.push("cp in.txt out.txt".into());
        t
    }

    #[test]
    fn decision_follows_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = Workspace {
            root: root.to_path_buf(),
            variant: None,
        };
        let t = target();
        let cache = HashCache::default();
        assert!(matches!(decide(&ws, &t, None, &cache), Decision::Run(_)));

        fs::write(root.join("in.txt"), "a").unwrap();
        fs::write(root.join("out.txt"), "a").unwrap();
        let rec = make_record(&ws, &t, &cache, 5);
        assert_eq!(decide(&ws, &t, Some(&rec), &cache), Decision::UpToDate);

        // 同じ内容で書き直しても(mtime が変わっても)最新のまま。
        fs::write(root.join("in.txt"), "a").unwrap();
        assert_eq!(decide(&ws, &t, Some(&rec), &cache), Decision::UpToDate);

        fs::write(root.join("in.txt"), "b").unwrap();
        assert_eq!(
            decide(&ws, &t, Some(&rec), &cache),
            Decision::Run("input in.txt changed".into())
        );

        let mut t2 = target();
        t2.run[0].push_str(" -v");
        assert!(matches!(
            decide(&ws, &t2, Some(&rec), &cache),
            Decision::Run(_)
        ));
    }

    #[test]
    fn db_persists() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Record {
            cmd: "x".into(),
            inputs: vec![],
            outputs: vec![],
            duration_ms: 1,
            finished_ms: 2,
            enables: Vec::new(),
            params: BTreeMap::new(),
            marked: false,
        };
        {
            let mut db = StateDb::open(dir.path()).unwrap();
            db.put("a", rec.clone()).unwrap();
            db.put("b", rec.clone()).unwrap();
            db.remove("b").unwrap();
        }
        let db = StateDb::open(dir.path()).unwrap();
        assert_eq!(db.get("a"), Some(&rec));
        assert!(db.get("b").is_none());
    }
}
