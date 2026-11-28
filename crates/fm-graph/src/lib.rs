//! fm の中間表現。
//!
//! `fm build` が Flowfile を評価した結果で、変数はすべて展開済み、依存も解決済みの
//! ターゲットの一覧になっている。`fm run` や `fm status`、GUI はこの中間表現だけを読む。
//!
//! テキスト形式は人が読んで差分を取れることを優先した行ベースの書式で、
//! 1 行が 1 つの事実を表す。
//!
//! ```text
//! format 1
//! source Flowfile 3f2a…
//! pool lic 2
//! var chip.freq = 500
//! io chip.alu.net chip.alu = out/alu.v
//!
//! target chip.alu
//!     kind target
//!     order 3
//!     dep chip.rtl
//!     input rtl src/alu.v
//!     output net out/alu.v
//!     env LM_LICENSE_FILE 27000@lic
//!     run yosys -p "read src/alu.v; synth; write out/alu.v"
//! ```
//!
//! 値は行末までをそのまま使うので、エスケープは不要(値に改行は入らない)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};

pub const FORMAT_VERSION: u32 = 1;

/// ターゲットの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Target,
    /// 実行時に子を生成する ManagedTarget。
    Managed,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Target => "target",
            Kind::Managed => "managed",
        }
    }
}

/// 記述ファイル中の位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub file: String,
    pub line: usize,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// 完全修飾名(`chip.cpu.alu`)。
    pub name: String,
    pub kind: Kind,
    /// 親ジョブ(Target の中に書かれた Target の場合)。
    pub parent: Option<String>,
    /// 記述ファイルに書かれた順番。表示順と、同順位のときの実行順に使う。
    pub order: usize,
    pub priority: i64,
    pub pool: Option<String>,
    /// Template から作られた実体なら、その Template の完全修飾名。
    pub template: Option<String>,
    pub location: Option<Location>,
    /// 依存するターゲット(参照と、出力パスの一致から求めたもの)。
    pub deps: Vec<String>,
    /// (変数名, パス)。1 つの変数が複数のファイルを持つときは複数行になる。
    pub inputs: Vec<(String, String)>,
    pub outputs: Vec<(String, String)>,
    pub env: Vec<(String, String)>,
    pub run: Vec<String>,
    /// ManagedTarget の子の候補(Flowfile の構文のまま)。
    pub candidates: Vec<String>,
    /// ManagedTarget の候補の中で名前を探すスコープ(内側から順)。
    pub lookup: Vec<String>,
    /// 値を決めるのに使った変数・引数(完全修飾名)。TUI で関係する値だけを見せるのに使う。
    pub uses: Vec<String>,
    /// 入力のうち、ファイル一覧(`FileList` 型)のもの。書かれたファイルも入力として扱う。
    pub filelists: Vec<String>,
}

impl Target {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::Target,
            parent: None,
            order: 0,
            priority: 0,
            pool: None,
            template: None,
            location: None,
            deps: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            env: Vec::new(),
            run: Vec::new(),
            candidates: Vec::new(),
            lookup: Vec::new(),
            uses: Vec::new(),
            filelists: Vec::new(),
        }
    }

    pub fn input_paths(&self) -> impl Iterator<Item = &str> {
        self.inputs.iter().map(|(_, p)| p.as_str())
    }

    pub fn output_paths(&self) -> impl Iterator<Item = &str> {
        self.outputs.iter().map(|(_, p)| p.as_str())
    }
}

/// `fm build` の入力になったファイルとその内容のハッシュ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub path: String,
    pub hash: String,
}

/// Input に書かれたグロブと、展開結果のハッシュ。ファイルの増減を検出するために使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobRecord {
    pub pattern: String,
    pub hash: String,
}

/// `$Env{NAME}` で参照した外部の環境変数と、その値のハッシュ
/// (値そのものは秘密かもしれないので残さない)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvRecord {
    pub name: String,
    pub hash: String,
}

/// 名前の表の 1 項目。ManagedTarget の子を実行時に評価するときに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// 参照すると依存が生じるターゲット(入出力変数とターゲット自身)。
    pub owner: Option<String>,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graph {
    pub variant: Option<String>,
    pub sources: Vec<Source>,
    pub globs: Vec<GlobRecord>,
    pub environ: Vec<EnvRecord>,
    pub pools: BTreeMap<String, usize>,
    pub symbols: Vec<Symbol>,
    pub targets: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "graph line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

impl Graph {
    pub fn target(&self, name: &str) -> Option<&Target> {
        self.targets.iter().find(|t| t.name == name)
    }

    pub fn index(&self) -> HashMap<&str, usize> {
        self.targets
            .iter()
            .enumerate()
            .map(|(i, t)| (t.name.as_str(), i))
            .collect()
    }

    /// 依存に、親子関係(親は子が全部終わってから完了する)を加えたもの。
    pub fn effective_deps(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut deps: BTreeMap<String, BTreeSet<String>> = self
            .targets
            .iter()
            .map(|t| (t.name.clone(), t.deps.iter().cloned().collect()))
            .collect();
        for t in &self.targets {
            if let Some(p) = &t.parent
                && let Some(d) = deps.get_mut(p)
            {
                d.insert(t.name.clone());
            }
        }
        deps
    }

    /// トポロジカル順。同順位は記述に書いた順(`order`)。循環があれば `Err` に循環中の名前を返す。
    pub fn topo_order(&self) -> Result<Vec<String>, Vec<String>> {
        let deps = self.effective_deps();
        let order: HashMap<&str, usize> = self
            .targets
            .iter()
            .map(|t| (t.name.as_str(), t.order))
            .collect();
        let mut indegree: HashMap<&str, usize> = HashMap::new();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        for (name, ds) in &deps {
            let known: Vec<&str> = ds
                .iter()
                .map(String::as_str)
                .filter(|d| deps.contains_key(*d))
                .collect();
            indegree.insert(name, known.len());
            for d in known {
                dependents.entry(d).or_default().push(name);
            }
        }
        let mut ready: BTreeSet<(usize, &str)> = indegree
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(name, _)| (order[name], *name))
            .collect();
        let mut out = Vec::new();
        while let Some(first) = ready.pop_first() {
            out.push(first.1.to_string());
            for d in dependents.get(first.1).into_iter().flatten() {
                let n = indegree.get_mut(d).expect("known target");
                *n -= 1;
                if *n == 0 {
                    ready.insert((order[d], *d));
                }
            }
        }
        if out.len() == deps.len() {
            Ok(out)
        } else {
            let done: BTreeSet<&str> = out.iter().map(String::as_str).collect();
            Err(deps
                .keys()
                .filter(|k| !done.contains(k.as_str()))
                .cloned()
                .collect())
        }
    }

    /// `names` とその依存をすべて含む集合。`names` が空なら全ターゲット。
    ///
    /// 名前は階層の指定でもある(`chip.cpu` は配下の `chip.cpu.alu` なども含む)。
    /// グロブも使える: `*` は区切り 1 つ分の中の任意の文字列、`**` は 0 段以上の階層。
    /// 例: `chip.*.synth`、`chip.**.synth`、`chip.cpu.syn*`。
    /// 指定(名前・階層・グロブ)に当たるターゲット。依存は含めない。`names` が空なら全部。
    /// 実行時に ManagedTarget が作る子の名前なら、それを作る ManagedTarget
    /// (中間表現にある、いちばん近い祖先)。
    pub fn managed_ancestor(&self, name: &str) -> Option<&str> {
        let mut cur = name;
        while let Some((parent, _)) = cur.rsplit_once('.') {
            if let Some(t) = self.target(parent) {
                return (t.kind == Kind::Managed).then_some(t.name.as_str());
            }
            cur = parent;
        }
        None
    }

    pub fn select(&self, names: &[String]) -> Result<BTreeSet<String>, String> {
        let all = self.targets.iter().map(|t| t.name.clone());
        if names.is_empty() {
            return Ok(all.collect());
        }
        let mut out = BTreeSet::new();
        for n in names {
            let pattern: Vec<&str> = n.split('.').collect();
            let matched: Vec<String> = self
                .targets
                .iter()
                .map(|t| t.name.clone())
                .filter(|k| matches_target(&pattern, &k.split('.').collect::<Vec<_>>()))
                .collect();
            if matched.is_empty() {
                // 実行時に作られる子は、その名前のまま選ぶ(作られたときに当てはまる)。
                if self.managed_ancestor(n).is_some() {
                    out.insert(n.clone());
                    continue;
                }
                return Err(n.clone());
            }
            out.extend(matched);
        }
        Ok(out)
    }

    pub fn closure(&self, names: &[String]) -> Result<BTreeSet<String>, String> {
        let deps = self.effective_deps();
        let mut stack: Vec<String> = Vec::new();
        if names.is_empty() {
            stack.extend(deps.keys().cloned());
        }
        for n in names {
            let pattern: Vec<&str> = n.split('.').collect();
            let matched: Vec<&String> = deps
                .keys()
                .filter(|k| matches_target(&pattern, &k.split('.').collect::<Vec<_>>()))
                .collect();
            if matched.is_empty() {
                // 実行時に作られる子なら、それを作る ManagedTarget を実行の対象にする。
                if let Some(a) = self.managed_ancestor(n) {
                    stack.push(a.to_string());
                    continue;
                }
                return Err(n.clone());
            }
            stack.extend(matched.into_iter().cloned());
        }
        let mut seen = BTreeSet::new();
        while let Some(n) = stack.pop() {
            if seen.insert(n.clone())
                && let Some(ds) = deps.get(&n)
            {
                stack.extend(ds.iter().cloned());
            }
        }
        Ok(seen)
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        s.push_str("# fm graph: generated by `fm build`. Do not edit.\n");
        let _ = writeln!(s, "format {FORMAT_VERSION}");
        if let Some(v) = &self.variant {
            let _ = writeln!(s, "variant {v}");
        }
        for src in &self.sources {
            let _ = writeln!(s, "source {} {}", src.path, src.hash);
        }
        for g in &self.globs {
            let _ = writeln!(s, "glob {} {}", g.hash, g.pattern);
        }
        for e in &self.environ {
            let _ = writeln!(s, "environ {} {}", e.name, e.hash);
        }
        for (name, size) in &self.pools {
            let _ = writeln!(s, "pool {name} {size}");
        }
        for sym in &self.symbols {
            match &sym.owner {
                Some(owner) => {
                    let _ = writeln!(s, "io {} {owner} = {}", sym.name, sym.value);
                }
                None => {
                    let _ = writeln!(s, "var {} = {}", sym.name, sym.value);
                }
            }
        }
        for t in &self.targets {
            s.push('\n');
            let _ = writeln!(s, "target {}", t.name);
            let mut field = |k: &str, v: &str| {
                let _ = writeln!(s, "    {k} {v}");
            };
            field("kind", t.kind.as_str());
            field("order", &t.order.to_string());
            if let Some(p) = &t.parent {
                field("parent", p);
            }
            if t.priority != 0 {
                field("priority", &t.priority.to_string());
            }
            if let Some(p) = &t.pool {
                field("pool", p);
            }
            if let Some(tp) = &t.template {
                field("template", tp);
            }
            if let Some(l) = &t.location {
                field("location", &l.to_string());
            }
            for d in &t.deps {
                field("dep", d);
            }
            for (n, p) in &t.inputs {
                field("input", &format!("{n} {p}"));
            }
            for (n, p) in &t.outputs {
                field("output", &format!("{n} {p}"));
            }
            for (k, v) in &t.env {
                field("env", &format!("{k} {v}"));
            }
            for r in &t.run {
                field("run", r);
            }
            for u in &t.uses {
                field("use", u);
            }
            for l in &t.filelists {
                field("filelist", l);
            }
            if !t.lookup.is_empty() {
                field("lookup", &t.lookup.join(" "));
            }
            for c in &t.candidates {
                field("candidate", c);
            }
        }
        s
    }

    pub fn from_text(text: &str) -> Result<Self, ParseError> {
        let mut g = Graph::default();
        let mut version_seen = false;
        let mut current: Option<Target> = None;
        for (i, raw) in text.lines().enumerate() {
            let line = i + 1;
            let err = |m: &str| ParseError {
                line,
                message: m.to_string(),
            };
            if raw.trim().is_empty() || raw.starts_with('#') {
                continue;
            }
            if let Some(rest) = raw.strip_prefix("    ") {
                let t = current
                    .as_mut()
                    .ok_or_else(|| err("field outside of a target"))?;
                let (key, value) = rest.split_once(' ').unwrap_or((rest, ""));
                let pair = || {
                    value
                        .split_once(' ')
                        .map(|(a, b)| (a.to_string(), b.to_string()))
                        .ok_or_else(|| err("expected '<name> <value>'"))
                };
                match key {
                    "kind" => {
                        t.kind = match value {
                            "target" => Kind::Target,
                            "managed" => Kind::Managed,
                            _ => return Err(err("unknown kind")),
                        }
                    }
                    "order" => t.order = value.parse().map_err(|_| err("bad order"))?,
                    "parent" => t.parent = Some(value.to_string()),
                    "priority" => t.priority = value.parse().map_err(|_| err("bad priority"))?,
                    "pool" => t.pool = Some(value.to_string()),
                    "template" => t.template = Some(value.to_string()),
                    "location" => {
                        let (file, l) =
                            value.rsplit_once(':').ok_or_else(|| err("bad location"))?;
                        t.location = Some(Location {
                            file: file.to_string(),
                            line: l.parse().map_err(|_| err("bad location"))?,
                        });
                    }
                    "dep" => t.deps.push(value.to_string()),
                    "input" => t.inputs.push(pair()?),
                    "output" => t.outputs.push(pair()?),
                    "env" => t.env.push(pair()?),
                    "run" => t.run.push(value.to_string()),
                    "use" => t.uses.push(value.to_string()),
                    "filelist" => t.filelists.push(value.to_string()),
                    "lookup" => t.lookup = value.split(' ').map(String::from).collect(),
                    "candidate" => t.candidates.push(value.to_string()),
                    _ => return Err(err(&format!("unknown field '{key}'"))),
                }
                continue;
            }
            if let Some(t) = current.take() {
                g.targets.push(t);
            }
            let (key, value) = raw.split_once(' ').unwrap_or((raw, ""));
            match key {
                "format" => {
                    if value != FORMAT_VERSION.to_string() {
                        return Err(err(&format!(
                            "unsupported format version {value}; run `fm build` again"
                        )));
                    }
                    version_seen = true;
                }
                "variant" => g.variant = Some(value.to_string()),
                "source" => {
                    let (path, hash) = value.rsplit_once(' ').ok_or_else(|| err("bad source"))?;
                    g.sources.push(Source {
                        path: path.to_string(),
                        hash: hash.to_string(),
                    });
                }
                "glob" => {
                    let (hash, pattern) = value.split_once(' ').ok_or_else(|| err("bad glob"))?;
                    g.globs.push(GlobRecord {
                        pattern: pattern.to_string(),
                        hash: hash.to_string(),
                    });
                }
                "environ" => {
                    let (name, hash) = value.split_once(' ').ok_or_else(|| err("bad environ"))?;
                    g.environ.push(EnvRecord {
                        name: name.to_string(),
                        hash: hash.to_string(),
                    });
                }
                "pool" => {
                    let (name, size) = value.split_once(' ').ok_or_else(|| err("bad pool"))?;
                    g.pools.insert(
                        name.to_string(),
                        size.parse().map_err(|_| err("bad pool size"))?,
                    );
                }
                "var" => {
                    let (name, v) = value.split_once(" = ").ok_or_else(|| err("bad var"))?;
                    g.symbols.push(Symbol {
                        name: name.to_string(),
                        owner: None,
                        value: v.to_string(),
                    });
                }
                "io" => {
                    let (head, v) = value.split_once(" = ").ok_or_else(|| err("bad io"))?;
                    let (name, owner) = head.split_once(' ').ok_or_else(|| err("bad io"))?;
                    g.symbols.push(Symbol {
                        name: name.to_string(),
                        owner: Some(owner.to_string()),
                        value: v.to_string(),
                    });
                }
                "target" => current = Some(Target::new(value)),
                _ => return Err(err(&format!("unknown entry '{key}'"))),
            }
        }
        if let Some(t) = current.take() {
            g.targets.push(t);
        }
        if !version_seen {
            return Err(ParseError {
                line: 1,
                message: "missing 'format' line".into(),
            });
        }
        Ok(g)
    }
}

/// ターゲット名(ドットで区切った段)が、パターンかその配下に当たるか。
fn matches_target(pattern: &[&str], name: &[&str]) -> bool {
    match pattern.split_first() {
        // パターンを使い切ったら、残りの段は配下なので一致。
        None => true,
        Some((&"**", rest)) => (0..=name.len()).any(|k| matches_target(rest, &name[k..])),
        Some((seg, rest)) => match name.split_first() {
            Some((n, name_rest)) => glob_segment(seg, n) && matches_target(rest, name_rest),
            None => false,
        },
    }
}

/// 1 段の中の `*`(任意の文字列)だけを扱う照合。
fn glob_segment(pattern: &str, s: &str) -> bool {
    let Some((head, tail)) = pattern.split_once('*') else {
        return pattern == s;
    };
    let Some(rest) = s.strip_prefix(head) else {
        return false;
    };
    (0..=rest.len())
        .filter(|&i| rest.is_char_boundary(i))
        .any(|i| glob_segment(tail, &rest[i..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Graph {
        let mut a = Target::new("chip.alu");
        a.order = 1;
        a.inputs.push(("rtl".into(), "src/alu.v".into()));
        a.outputs.push(("net".into(), "out/alu.v".into()));
        a.env.push(("LM_LICENSE_FILE".into(), "27000@lic".into()));
        a.run.push("yosys  -p \"x\"  ".into());
        a.uses.push("chip.freq".into());
        a.location = Some(Location {
            file: "Flowfile".into(),
            line: 12,
        });
        let mut top = Target::new("chip.top");
        top.order = 2;
        top.deps.push("chip.alu".into());
        top.priority = -3;
        let mut m = Target::new("chip.check");
        m.kind = Kind::Managed;
        m.order = 3;
        m.candidates = vec!["Template fix".into(), "    Run".into()];
        m.lookup = vec!["chip.check".into(), "chip".into(), String::new()];
        Graph {
            variant: Some("slow".into()),
            sources: vec![Source {
                path: "Flowfile".into(),
                hash: "ab".into(),
            }],
            globs: vec![GlobRecord {
                pattern: "src/*.v".into(),
                hash: "cd".into(),
            }],
            environ: vec![EnvRecord {
                name: "HOME".into(),
                hash: "ef".into(),
            }],
            pools: [("lic".to_string(), 2)].into(),
            symbols: vec![
                Symbol {
                    name: "chip.freq".into(),
                    owner: None,
                    value: "500 MHz".into(),
                },
                Symbol {
                    name: "chip.alu.net".into(),
                    owner: Some("chip.alu".into()),
                    value: "out/alu.v".into(),
                },
            ],
            targets: vec![a, top, m],
        }
    }

    #[test]
    fn text_roundtrip() {
        let g = sample();
        let text = g.to_text();
        assert_eq!(Graph::from_text(&text).unwrap(), g);
    }

    #[test]
    fn topo_and_closure() {
        let mut g = sample();
        let mut child = Target::new("chip.top.part");
        child.parent = Some("chip.top".into());
        child.order = 0;
        g.targets.push(child);
        let order = g.topo_order().unwrap();
        // 実行可能になったものの中では、記述順(order)の小さいものが先。
        assert_eq!(
            order,
            vec!["chip.top.part", "chip.alu", "chip.top", "chip.check"]
        );
        let c = g.closure(&["chip.top".into()]).unwrap();
        assert!(c.contains("chip.alu") && c.contains("chip.top.part"));
        assert!(!c.contains("chip.check"));
        assert!(g.closure(&["nope".into()]).is_err());
    }

    #[test]
    fn target_globs() {
        let m = |p: &str, n: &str| {
            matches_target(
                &p.split('.').collect::<Vec<_>>(),
                &n.split('.').collect::<Vec<_>>(),
            )
        };
        assert!(m("chip.cpu", "chip.cpu.alu"));
        assert!(m("chip.*.synth", "chip.cpu.synth"));
        assert!(!m("chip.*.synth", "chip.cpu.alu.synth"));
        assert!(m("chip.**.synth", "chip.cpu.alu.synth"));
        assert!(m("chip.**.synth", "chip.synth"));
        assert!(m("chip.cpu.syn*", "chip.cpu.synth"));
        assert!(!m("chip.cpu.syn*", "chip.cpu.sta"));
        assert!(m("*", "anything.deep"));
        assert!(!m("chip.fpu", "chip.cpu.fpu"));
    }

    #[test]
    fn generated_children_resolve_to_their_managed_target() {
        let g = sample();
        // chip.check は ManagedTarget。chip.check.fix_alu は実行時に作られる子。
        assert_eq!(g.managed_ancestor("chip.check.fix_alu"), Some("chip.check"));
        assert_eq!(g.managed_ancestor("chip.alu.x"), None);
        let c = g.closure(&["chip.check.fix_alu".into()]).unwrap();
        assert!(c.contains("chip.check"));
        let s = g.select(&["chip.check.fix_alu".into()]).unwrap();
        assert_eq!(
            s.into_iter().collect::<Vec<_>>(),
            vec!["chip.check.fix_alu"]
        );
        assert!(g.closure(&["chip.nope".into()]).is_err());
    }

    #[test]
    fn detects_cycles() {
        let mut a = Target::new("a");
        a.deps.push("b".into());
        let mut b = Target::new("b");
        b.deps.push("a".into());
        let g = Graph {
            targets: vec![a, b],
            ..Default::default()
        };
        assert_eq!(g.topo_order().unwrap_err(), vec!["a", "b"]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Graph::from_text("format 99\n").is_err());
        assert!(Graph::from_text("target x\n").is_err());
        assert!(Graph::from_text("format 1\n    kind target\n").is_err());
    }
}
