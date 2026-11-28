//! 構文木の評価: 名前の表を作り、Template を Enable で実体化し、値を展開して中間表現を作る。
//!
//! 名前は「実体」(namespace・変数・引数・入出力・ターゲット)の木で管理する。
//! 同じ階層に同じ名前は 1 つだけ(namespace だけは開き直してマージできる)。
//!
//! 名前解決: `${a.b.c}` の先頭 `a` は、参照した場所から外側へ順に探す。見つかったら
//! 残りの `b.c` はその実体の子として辿る。Template の実体の中では、Template を定義した
//! 場所のスコープが外側になる(関数のレキシカルスコープと同じ)。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;

use fm_graph::{EnvRecord, GlobRecord, Graph, Kind, Location, Source, Symbol, Target};

use crate::diag::{Diag, Loc};
use crate::parse::{BlockKind, Def, Loader, Parser, Stmt, Value, parse_candidates};
use crate::print::print_def;
use crate::types::Ty;
use crate::value::{Piece, normalize_path, parse_template};

/// ManagedTarget が入れ子で子を生成できる深さの上限。
pub const MAX_MANAGED_DEPTH: usize = 8;

/// Run ブロックが長いときに、スクリプトへの切り出しを勧める行数。
const LONG_RUN_LINES: usize = 20;

type Id = usize;
const ROOT: Id = 0;

#[derive(Debug, Clone)]
enum ParamValue {
    /// `scope` から見た名前で展開する式(Enable の引数、または既定値)。
    Expr { value: Value, scope: Id },
    /// 実行時の Enable から渡された文字列(シェルが展開済み)。
    Literal(String),
}

#[derive(Debug)]
enum EKind {
    Root,
    Namespace,
    Var(Value, Ty),
    Param(ParamValue, Ty),
    Io {
        output: bool,
        value: Value,
    },
    Def {
        def: Rc<Def>,
        /// Target / ManagedTarget、または Template の実体なら true。
        concrete: bool,
        instance_of: Option<String>,
    },
    /// 実行時の評価で、中間表現の名前の表から復元した実体。
    Frozen {
        value: Option<String>,
        owner: Option<String>,
    },
}

#[derive(Debug)]
struct Ent {
    name: String,
    kind: EKind,
    parent: Option<Id>,
    /// 自分の子で見つからなかったときに次に探すスコープ。
    lex: Option<Id>,
    children: Vec<Id>,
    by_name: HashMap<String, Id>,
    loc: Option<Loc>,
    /// 記述順を表す通し番号。
    pos: usize,
    used: Cell<bool>,
}

#[derive(Debug, Clone, Default)]
struct Resolved {
    text: String,
    /// 参照により依存するターゲット(完全修飾名)。
    deps: BTreeSet<String>,
    /// 参照した入出力変数のファイル。生成元のターゲットへの依存を求めるのに使う
    /// (親の入力を子が参照した場合など、ターゲット自身への依存が除かれるときに必要)。
    files: BTreeSet<String>,
    /// 値を決めるのに使った変数・引数(完全修飾名)。間接的に使ったものも含む。
    vars: BTreeSet<String>,
    /// 値に含まれる、ファイル一覧(`FileList` 型の値)のパス。
    lists: BTreeSet<String>,
}

/// 実行時の Enable の引数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnableRequest {
    pub template: String,
    pub args: Vec<(String, String)>,
    pub name: String,
}

enum ArgSrc {
    Expr(Value),
    Literal(String),
}

struct Ev<'r> {
    ents: Vec<Ent>,
    pools: BTreeMap<String, Option<Loc>>,
    memo: RefCell<HashMap<Id, Resolved>>,
    stack: RefCell<Vec<Id>>,
    root_dir: &'r Path,
    globs: RefCell<BTreeMap<String, String>>,
    /// 参照した外部の環境変数と、その値のハッシュ。
    environ: RefCell<BTreeMap<String, String>>,
    /// 展開中の Env ブロックの項目(自分自身への `$Env{…}` は外部の環境を指す)。
    env_stack: RefCell<Vec<(Id, String)>>,
    errors: RefCell<Vec<Diag>>,
    warnings: RefCell<Vec<Diag>>,
    lints: RefCell<Vec<Diag>>,
    seq: usize,
    queue: VecDeque<(Id, crate::parse::Enable, usize)>,
    /// 実行時の評価で、子を生成している ManagedTarget。
    runtime_parent: Option<Id>,
}

impl<'r> Ev<'r> {
    fn new(root_dir: &'r Path) -> Self {
        Self {
            ents: vec![Ent {
                name: String::new(),
                kind: EKind::Root,
                parent: None,
                lex: None,
                children: Vec::new(),
                by_name: HashMap::new(),
                loc: None,
                pos: 0,
                used: Cell::new(true),
            }],
            pools: BTreeMap::new(),
            memo: RefCell::new(HashMap::new()),
            stack: RefCell::new(Vec::new()),
            root_dir,
            globs: RefCell::new(BTreeMap::new()),
            environ: RefCell::new(BTreeMap::new()),
            env_stack: RefCell::new(Vec::new()),
            errors: RefCell::new(Vec::new()),
            warnings: RefCell::new(Vec::new()),
            lints: RefCell::new(Vec::new()),
            seq: 0,
            queue: VecDeque::new(),
            runtime_parent: None,
        }
    }

    fn fq(&self, id: Id) -> String {
        let mut parts = Vec::new();
        let mut cur = Some(id);
        while let Some(i) = cur {
            if i == ROOT {
                break;
            }
            parts.push(self.ents[i].name.as_str());
            cur = self.ents[i].parent;
        }
        parts.reverse();
        parts.join(".")
    }

    fn fq_child(&self, parent: Id, name: &str) -> String {
        let p = self.fq(parent);
        if p.is_empty() {
            name.to_string()
        } else {
            format!("{p}.{name}")
        }
    }

    fn next_pos(&mut self) -> usize {
        self.seq += 1;
        self.seq
    }

    fn error(&self, d: Diag) {
        self.errors.borrow_mut().push(d);
    }

    fn insert(
        &mut self,
        parent: Id,
        name: &str,
        kind: EKind,
        loc: Option<Loc>,
        pos: usize,
    ) -> Result<Id, Diag> {
        if let Some(&existing) = self.ents[parent].by_name.get(name) {
            if matches!(self.ents[existing].kind, EKind::Namespace)
                && matches!(kind, EKind::Namespace)
            {
                return Ok(existing);
            }
            let mut d = Diag::error(
                loc.as_ref(),
                format!("'{}' is already defined", self.fq_child(parent, name)),
            );
            if let Some(l) = &self.ents[existing].loc {
                d = d.with_hint(format!(
                    "previous definition at {l}; namespaces, variables and targets share \
                     names within a scope, and each name can be defined only once"
                ));
            }
            return Err(d);
        }
        if !matches!(kind, EKind::Frozen { .. } | EKind::Io { .. }) {
            self.check_shadowing(parent, name, loc.as_ref());
        }
        let id = self.ents.len();
        self.ents.push(Ent {
            name: name.to_string(),
            kind,
            parent: Some(parent),
            lex: Some(parent),
            children: Vec::new(),
            by_name: HashMap::new(),
            loc,
            pos,
            used: Cell::new(false),
        });
        self.ents[parent].children.push(id);
        self.ents[parent].by_name.insert(name.to_string(), id);
        Ok(id)
    }

    fn check_shadowing(&self, parent: Id, name: &str, loc: Option<&Loc>) {
        let mut s = self.ents[parent].lex;
        while let Some(id) = s {
            if let Some(&other) = self.ents[id].by_name.get(name) {
                if let Some(ol) = &self.ents[other].loc {
                    self.lints.borrow_mut().push(Diag::warning(
                        loc,
                        format!("'{name}' shadows '{}' defined at {ol}", self.fq(other)),
                    ));
                }
                return;
            }
            s = self.ents[id].lex;
        }
    }

    /// 文を、スコープ `scope` に宣言する。
    fn declare(&mut self, scope: Id, stmts: &[Stmt]) {
        for st in stmts {
            let pos = self.next_pos();
            let r = match st {
                Stmt::Var(a) => self
                    .insert(
                        scope,
                        &a.name,
                        EKind::Var(a.value.clone(), a.ty.clone()),
                        Some(a.loc.clone()),
                        pos,
                    )
                    .map(|_| ()),
                Stmt::Namespace { name, loc, body } => {
                    match self.insert(scope, name, EKind::Namespace, Some(loc.clone()), pos) {
                        Ok(id) => {
                            self.declare(id, body);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                Stmt::Def(d) => {
                    // 既定値に参照がなければ、使われなくてもここで型を確かめる。
                    for p in &d.params {
                        if let Some(v) = &p.default
                            && !v.raw.contains("${")
                            && let Err(why) = p.ty.check(&v.raw)
                        {
                            self.error(Diag::error(
                                Some(&v.loc),
                                format!("the default of '{}' must be {}: {why}", p.name, p.ty),
                            ));
                        }
                    }
                    let def = Rc::new((**d).clone());
                    let concrete = !d.kind.is_template();
                    let kind = EKind::Def {
                        def: Rc::clone(&def),
                        concrete,
                        instance_of: None,
                    };
                    match self.insert(scope, &d.name, kind, Some(d.loc.clone()), pos) {
                        Ok(id) => {
                            if concrete {
                                self.populate(id, &def);
                            }
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                Stmt::Enable(e) => {
                    self.queue.push_back((scope, e.clone(), pos));
                    Ok(())
                }
                Stmt::Variant { .. } => Ok(()),
                Stmt::Pool { name, size: _, loc } => {
                    if let Some(prev) = self.pools.get(name) {
                        let mut d =
                            Diag::error(Some(loc), format!("pool '{name}' is already defined"));
                        if let Some(p) = prev {
                            d = d.with_hint(format!("previous definition at {p}"));
                        }
                        Err(d)
                    } else {
                        self.pools.insert(name.clone(), Some(loc.clone()));
                        Ok(())
                    }
                }
            };
            if let Err(d) = r {
                self.error(d);
            }
        }
    }

    /// ターゲット `id` の中身(入出力・変数・入れ子)を宣言する。
    fn populate(&mut self, id: Id, def: &Rc<Def>) {
        for (items, output) in [(&def.inputs, false), (&def.outputs, true)] {
            for a in items {
                let pos = self.next_pos();
                let kind = EKind::Io {
                    output,
                    value: a.value.clone(),
                };
                if let Err(d) = self.insert(id, &a.name, kind, Some(a.loc.clone()), pos) {
                    self.error(d);
                }
            }
        }
        self.declare(id, &def.body);
    }

    fn is_candidate(&self, id: Id) -> bool {
        self.ents[id]
            .parent
            .is_some_and(|p| match &self.ents[p].kind {
                EKind::Def { def, .. } => def.kind.is_managed(),
                EKind::Frozen { .. } => Some(p) == self.runtime_parent,
                _ => false,
            })
    }

    fn process_queue(&mut self) {
        while let Some((scope, e, pos)) = self.queue.pop_front() {
            let r = self.lookup(scope, &e.template, &e.loc, None).and_then(|t| {
                if self.is_candidate(t) && self.runtime_parent.is_none() {
                    return Err(Diag::error(
                        Some(&e.loc),
                        format!(
                            "'{}' is a candidate of a managed target; it can only be enabled \
                             from that target's Run block",
                            self.fq(t)
                        ),
                    ));
                }
                let args = e
                    .args
                    .iter()
                    .map(|(k, v)| (k.clone(), ArgSrc::Expr(v.clone())))
                    .collect();
                self.instantiate_template(scope, t, &e.name, args, &e.loc, pos)
            });
            if let Err(d) = r {
                self.error(d);
            }
        }
    }

    fn instantiate_template(
        &mut self,
        scope: Id,
        template: Id,
        name: &str,
        args: Vec<(String, ArgSrc)>,
        loc: &Loc,
        pos: usize,
    ) -> Result<Id, Diag> {
        let def = match &self.ents[template].kind {
            EKind::Def { def, .. } if def.kind.is_template() => Rc::clone(def),
            _ => {
                return Err(Diag::error(
                    Some(loc),
                    format!("'{}' is not a Template", self.fq(template)),
                ));
            }
        };
        self.ents[template].used.set(true);
        for (k, _) in &args {
            if !def.params.iter().any(|p| &p.name == k) {
                let known: Vec<&str> = def.params.iter().map(|p| p.name.as_str()).collect();
                return Err(Diag::error(
                    Some(loc),
                    format!("'{}' has no parameter '{k}'", self.fq(template)),
                )
                .with_hint(if known.is_empty() {
                    "it takes no parameters".to_string()
                } else {
                    format!("its parameters are: {}", known.join(", "))
                }));
            }
        }
        let kind = EKind::Def {
            def: Rc::clone(&def),
            concrete: true,
            instance_of: Some(self.fq(template)),
        };
        let inst = self.insert(scope, name, kind, Some(loc.clone()), pos)?;
        self.ents[inst].lex = self.ents[template].lex;
        let mut args = args;
        for p in &def.params {
            let given = args
                .iter()
                .position(|(k, _)| k == &p.name)
                .map(|i| args.remove(i).1);
            let pv = match given {
                Some(ArgSrc::Expr(value)) => ParamValue::Expr { value, scope },
                Some(ArgSrc::Literal(s)) => ParamValue::Literal(s),
                None => match &p.default {
                    Some(d) => ParamValue::Expr {
                        value: d.clone(),
                        scope: inst,
                    },
                    None => {
                        return Err(Diag::error(
                            Some(loc),
                            format!(
                                "missing argument '{}' for template '{}'",
                                p.name,
                                self.fq(template)
                            ),
                        ));
                    }
                },
            };
            let pos = self.next_pos();
            self.insert(
                inst,
                &p.name,
                EKind::Param(pv, p.ty.clone()),
                Some(p.loc.clone()),
                pos,
            )?;
        }
        self.populate(inst, &def);
        Ok(inst)
    }

    /// `segs` を `scope` から探す。`skip` は評価中の定義自身で、`a = ${a.x}` の `a` が
    /// 自分自身を指さないように飛ばす。ドット付きの名前の先頭は、メンバーを持つもの
    /// (namespace・ターゲット)だけに一致する。
    fn lookup(&self, scope: Id, segs: &[String], loc: &Loc, skip: Option<Id>) -> Result<Id, Diag> {
        let mut s = Some(scope);
        let mut found = None;
        while let Some(id) = s {
            if let Some(&c) = self.ents[id].by_name.get(&segs[0])
                && Some(c) != skip
                && (segs.len() == 1 || self.has_members(c))
            {
                found = Some(c);
                break;
            }
            s = self.ents[id].lex;
        }
        let Some(mut cur) = found else {
            return Err(Diag::error(
                Some(loc),
                format!("'{}' is not defined", segs.join(".")),
            ));
        };
        for (i, seg) in segs.iter().enumerate().skip(1) {
            cur = *self.ents[cur].by_name.get(seg).ok_or_else(|| {
                Diag::error(
                    Some(loc),
                    format!("'{}' has no member '{seg}'", segs[..i].join(".")),
                )
            })?;
        }
        self.ents[cur].used.set(true);
        Ok(cur)
    }

    fn has_members(&self, id: Id) -> bool {
        match &self.ents[id].kind {
            EKind::Root | EKind::Namespace | EKind::Def { concrete: true, .. } => true,
            EKind::Frozen { value, .. } => value.is_none() || !self.ents[id].children.is_empty(),
            _ => false,
        }
    }

    /// 値が型に合うかを確かめる(展開した後の値で)。
    fn check_type(&self, id: Id, ty: &Ty, value: &str, at: &Loc) -> Result<(), Diag> {
        ty.check(value)
            .map_err(|why| Diag::error(Some(at), format!("'{}' must be {ty}: {why}", self.fq(id))))
    }

    fn value_of(&self, id: Id, at: &Loc) -> Result<Resolved, Diag> {
        if let Some(r) = self.memo.borrow().get(&id) {
            return Ok(r.clone());
        }
        if self.stack.borrow().contains(&id) {
            let stack = self.stack.borrow();
            let start = stack.iter().position(|&x| x == id).unwrap_or(0);
            let mut names: Vec<String> = stack[start..].iter().map(|&x| self.fq(x)).collect();
            names.push(self.fq(id));
            return Err(Diag::error(
                Some(at),
                format!("reference cycle: {}", names.join(" -> ")),
            ));
        }
        self.stack.borrow_mut().push(id);
        let r = self.compute(id, at);
        self.stack.borrow_mut().pop();
        if let Ok(v) = &r {
            self.memo.borrow_mut().insert(id, v.clone());
        }
        r
    }

    fn compute(&self, id: Id, at: &Loc) -> Result<Resolved, Diag> {
        let ent = &self.ents[id];
        match &ent.kind {
            EKind::Var(v, ty) => {
                let mut r = self.expand(v, ent.parent.unwrap_or(ROOT), Some(id))?;
                self.check_type(id, ty, &r.text, &v.loc)?;
                r.vars.insert(self.fq(id));
                if *ty == Ty::FileList {
                    r.lists.insert(normalize_path(r.text.trim()));
                }
                Ok(r)
            }
            EKind::Param(ParamValue::Expr { value, scope }, ty) => {
                let mut r = self.expand(value, *scope, Some(id))?;
                self.check_type(id, ty, &r.text, &value.loc)?;
                r.vars.insert(self.fq(id));
                if *ty == Ty::FileList {
                    r.lists.insert(normalize_path(r.text.trim()));
                }
                Ok(r)
            }
            EKind::Param(ParamValue::Literal(s), ty) => {
                self.check_type(id, ty, s, at)?;
                let lists = if *ty == Ty::FileList {
                    [normalize_path(s.trim())].into()
                } else {
                    BTreeSet::new()
                };
                Ok(Resolved {
                    text: s.clone(),
                    vars: [self.fq(id)].into(),
                    lists,
                    ..Resolved::default()
                })
            }
            EKind::Io { output, value } => {
                let owner = ent.parent.unwrap_or(ROOT);
                let r = self.expand(value, owner, Some(id))?;
                let files = self.files(&r.text, !*output, &value.loc)?;
                let mut deps = r.deps;
                deps.insert(self.fq(owner));
                let mut refs = r.files;
                refs.extend(files.iter().cloned());
                Ok(Resolved {
                    text: files.join(" "),
                    deps,
                    files: refs,
                    vars: r.vars,
                    lists: r.lists,
                })
            }
            EKind::Def { concrete: true, .. } => {
                let outs = self.outputs_of(id, at)?;
                Ok(Resolved {
                    text: outs.join(" "),
                    deps: [self.fq(id)].into(),
                    files: BTreeSet::new(),
                    vars: BTreeSet::new(),
                    lists: BTreeSet::new(),
                })
            }
            EKind::Def { .. } => Err(Diag::error(
                Some(at),
                format!("'{}' is a Template; Enable it to use it", self.fq(id)),
            )),
            EKind::Frozen {
                value: Some(v),
                owner,
            } => Ok(Resolved {
                text: v.clone(),
                deps: owner.iter().cloned().collect(),
                files: if owner.is_some() {
                    v.split_whitespace().map(String::from).collect()
                } else {
                    BTreeSet::new()
                },
                vars: BTreeSet::new(),
                lists: BTreeSet::new(),
            }),
            EKind::Frozen { value: None, .. } | EKind::Namespace | EKind::Root => Err(Diag::error(
                Some(at),
                format!("'{}' is a namespace, not a value", self.fq(id)),
            )),
        }
    }

    fn outputs_of(&self, id: Id, at: &Loc) -> Result<Vec<String>, Diag> {
        let mut out = Vec::new();
        for &c in &self.ents[id].children {
            match &self.ents[c].kind {
                EKind::Io { output: true, .. } => {
                    out.extend(
                        self.value_of(c, at)?
                            .text
                            .split_whitespace()
                            .map(String::from),
                    );
                }
                EKind::Def { concrete: true, .. } => out.extend(self.outputs_of(c, at)?),
                _ => {}
            }
        }
        Ok(out)
    }

    fn files(&self, text: &str, input: bool, loc: &Loc) -> Result<Vec<String>, Diag> {
        let mut out = Vec::new();
        for tok in text.split_whitespace() {
            if input && tok.contains(['*', '?', '[']) {
                let matched = crate::glob_files(self.root_dir, tok)
                    .map_err(|e| Diag::error(Some(loc), format!("invalid glob '{tok}': {e}")))?;
                if matched.is_empty() {
                    self.warnings.borrow_mut().push(Diag::warning(
                        Some(loc),
                        format!("'{tok}' matched no files"),
                    ));
                }
                self.globs.borrow_mut().insert(
                    tok.to_string(),
                    crate::hash_hex(matched.join("\n").as_bytes()),
                );
                out.extend(matched);
            } else {
                let p = normalize_path(tok);
                if !input && (p.starts_with('/') || p == ".." || p.starts_with("../")) {
                    return Err(Diag::error(
                        Some(loc),
                        format!("output '{tok}' is outside the work directory"),
                    )
                    .with_hint("jobs can write only inside the work directory"));
                }
                out.push(p);
            }
        }
        Ok(out)
    }

    fn expand(&self, value: &Value, scope: Id, skip: Option<Id>) -> Result<Resolved, Diag> {
        let pieces = parse_template(&value.raw).map_err(|e| {
            let d = Diag::error(Some(&value.loc), e.message);
            match e.hint {
                Some(h) => d.with_hint(h),
                None => d,
            }
        })?;
        let mut r = Resolved::default();
        for p in pieces {
            match p {
                Piece::Lit(s) => r.text.push_str(&s),
                Piece::Ref(segs) => {
                    let id = self.lookup(scope, &segs, &value.loc, skip)?;
                    let v = self.value_of(id, &value.loc)?;
                    r.text.push_str(&v.text);
                    r.deps.extend(v.deps);
                    r.files.extend(v.files);
                    r.vars.extend(v.vars);
                    r.lists.extend(v.lists);
                }
                Piece::Env(name) => {
                    let v = self.env_value(scope, &name, &value.loc)?;
                    r.text.push_str(&v.text);
                    r.deps.extend(v.deps);
                    r.files.extend(v.files);
                    r.vars.extend(v.vars);
                }
            }
        }
        Ok(r)
    }

    /// `$Env{name}`: 最も内側のターゲットの Env ブロック、なければ外部の環境変数。
    fn env_value(&self, scope: Id, name: &str, loc: &Loc) -> Result<Resolved, Diag> {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            if let EKind::Def {
                def,
                concrete: true,
                ..
            } = &self.ents[id].kind
            {
                let busy = self
                    .env_stack
                    .borrow()
                    .iter()
                    .any(|(t, n)| *t == id && n == name);
                if !busy && let Some(a) = def.env.iter().find(|a| a.name == name) {
                    self.env_stack.borrow_mut().push((id, name.to_string()));
                    let r = self.expand(&a.value, id, None);
                    self.env_stack.borrow_mut().pop();
                    return r;
                }
                break;
            }
            cur = self.ents[id].parent;
        }
        match std::env::var(name) {
            Ok(v) => {
                self.environ
                    .borrow_mut()
                    .insert(name.to_string(), crate::hash_hex(v.as_bytes()));
                Ok(Resolved {
                    text: v,
                    ..Resolved::default()
                })
            }
            Err(_) => Err(Diag::error(
                Some(loc),
                format!("environment variable '{name}' is not set"),
            )
            .with_hint("set it before `fm build`, or define it in the target's Env block")),
        }
    }

    fn sorted_children(&self, id: Id) -> Vec<Id> {
        let mut c = self.ents[id].children.clone();
        c.sort_by_key(|&x| self.ents[x].pos);
        c
    }

    /// 実体化されたターゲットを記述順に集める。
    fn collect_concrete(&self, id: Id, out: &mut Vec<Id>) {
        for c in self.sorted_children(id) {
            match &self.ents[c].kind {
                EKind::Def { concrete: true, .. } => {
                    out.push(c);
                    self.collect_concrete(c, out);
                }
                EKind::Namespace | EKind::Frozen { .. } => self.collect_concrete(c, out),
                _ => {}
            }
        }
    }

    fn parent_target(&self, id: Id) -> Option<String> {
        let mut cur = self.ents[id].parent;
        while let Some(p) = cur {
            if matches!(self.ents[p].kind, EKind::Def { concrete: true, .. })
                || Some(p) == self.runtime_parent
            {
                return Some(self.fq(p));
            }
            cur = self.ents[p].parent;
        }
        None
    }

    fn gen_target(&self, id: Id, order: usize) -> Result<(Target, BTreeSet<String>), Diag> {
        let me = self.fq(id);
        let EKind::Def {
            def, instance_of, ..
        } = &self.ents[id].kind
        else {
            unreachable!("gen_target on a non-target");
        };
        let mut t = Target::new(me.clone());
        t.kind = if def.kind.is_managed() {
            Kind::Managed
        } else {
            Kind::Target
        };
        t.order = order;
        t.priority = def.priority.unwrap_or(0);
        if let Some((p, loc)) = &def.pool {
            if !self.pools.contains_key(p) {
                return Err(Diag::error(Some(loc), format!("pool '{p}' is not defined"))
                    .with_hint(format!("define it with 'Pool {p} = <size>'")));
            }
            t.pool = Some(p.clone());
        }
        t.template = instance_of.clone();
        t.location = Some(Location {
            file: def.loc.file.clone(),
            line: def.loc.line,
        });
        t.parent = self.parent_target(id);

        let mut deps = BTreeSet::new();
        let mut files = BTreeSet::new();
        let mut uses: BTreeSet<String> = BTreeSet::new();
        for (items, outputs) in [(&def.inputs, false), (&def.outputs, true)] {
            for a in items {
                let cid = self.ents[id].by_name[&a.name];
                let r = self.value_of(cid, &a.loc)?;
                for f in r.text.split_whitespace() {
                    let pair = (a.name.clone(), f.to_string());
                    if outputs {
                        t.outputs.push(pair);
                    } else {
                        if r.lists.contains(f) && !t.filelists.iter().any(|l| l == f) {
                            t.filelists.push(f.to_string());
                        }
                        t.inputs.push(pair);
                    }
                }
                deps.extend(r.deps);
                uses.extend(r.vars);
                if !outputs {
                    files.extend(r.files);
                }
            }
        }
        for a in &def.env {
            // `PATH = …:$Env{PATH}` の右辺の PATH は外部の環境変数を指す。
            self.env_stack.borrow_mut().push((id, a.name.clone()));
            let r = self.expand(&a.value, id, None);
            self.env_stack.borrow_mut().pop();
            let r = r?;
            t.env.push((a.name.clone(), r.text));
            deps.extend(r.deps);
            files.extend(r.files);
            uses.extend(r.vars);
        }
        let candidates: BTreeSet<&str> = if def.kind.is_managed() {
            def.body
                .iter()
                .filter_map(|s| match s {
                    Stmt::Def(d) => Some(d.name.as_str()),
                    _ => None,
                })
                .collect()
        } else {
            BTreeSet::new()
        };
        for v in &def.run {
            check_enable_usage(&v.raw, def.kind.is_managed(), &candidates, &v.loc, &me)?;
            let r = self.expand(v, id, None)?;
            t.run.push(r.text);
            deps.extend(r.deps);
            files.extend(r.files);
            uses.extend(r.vars);
        }
        t.uses = uses.into_iter().collect();
        t.deps = deps
            .into_iter()
            .filter(|d| d != &me && !me.starts_with(&format!("{d}.")))
            .collect();
        if def.kind.is_managed() {
            let mut lookup = Vec::new();
            let mut s = Some(id);
            while let Some(x) = s {
                lookup.push(self.fq(x));
                s = self.ents[x].lex;
            }
            t.lookup = lookup;
            for st in &def.body {
                if let Stmt::Def(d) = st {
                    print_def(d, 0, &mut t.candidates);
                }
            }
        }
        Ok((t, files))
    }

    /// 名前の表(中間表現の `var` / `io` 行)を作る。Template の中は含めない。
    fn symbols(&self, id: Id, out: &mut Vec<Symbol>) {
        for c in self.sorted_children(id) {
            let ent = &self.ents[c];
            let at = ent.loc.clone().unwrap_or_else(|| Loc::new("?", 0));
            let owner = match &ent.kind {
                EKind::Var(..) | EKind::Param(..) => None,
                EKind::Io { .. } => Some(self.fq(ent.parent.unwrap_or(ROOT))),
                EKind::Def { concrete: true, .. } => Some(self.fq(c)),
                EKind::Namespace | EKind::Frozen { .. } => {
                    self.symbols(c, out);
                    continue;
                }
                _ => continue,
            };
            match self.value_of(c, &at) {
                Ok(r) => out.push(Symbol {
                    name: self.fq(c),
                    owner,
                    value: r.text,
                }),
                Err(d) => self.error(d),
            }
            if matches!(ent.kind, EKind::Def { .. }) {
                self.symbols(c, out);
            }
        }
    }

    fn unused_lints(&self) {
        for (i, ent) in self.ents.iter().enumerate() {
            if ent.used.get() {
                continue;
            }
            let what = match &ent.kind {
                EKind::Var(..) => "variable",
                EKind::Def {
                    def,
                    concrete: false,
                    ..
                } if def.kind.is_template() && !self.is_candidate(i) => "template (never enabled)",
                _ => continue,
            };
            self.lints.borrow_mut().push(Diag::warning(
                ent.loc.as_ref(),
                format!("unused {what} '{}'", self.fq(i)),
            ));
        }
    }
}

/// `Enable` は ManagedTarget の Run の中でだけ使える。候補の名前も確かめる。
fn check_enable_usage(
    line: &str,
    managed: bool,
    candidates: &BTreeSet<&str>,
    loc: &Loc,
    target: &str,
) -> Result<(), Diag> {
    let words: Vec<&str> = line
        .split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|')
        .filter(|w| !w.is_empty())
        .collect();
    for (i, w) in words.iter().enumerate() {
        if *w != "Enable" {
            continue;
        }
        if !managed {
            return Err(Diag::error(
                Some(loc),
                format!(
                    "'Enable' can only be used in the Run block of a managed target, not in '{target}'"
                ),
            ));
        }
        if let Some(name) = words.get(i + 1)
            && crate::value::is_ident(name)
            && !candidates.contains(name)
        {
            return Err(Diag::error(
                Some(loc),
                format!("'{target}' has no candidate named '{name}'"),
            )
            .with_hint("write the Template or ManagedTemplate inside the managed target"));
        }
    }
    Ok(())
}

/// 出力パスの重複を調べ、入力パスが他のターゲットの出力と一致すれば依存を足す。
fn link_paths(
    existing: &[Target],
    new: &mut [Target],
    referenced: &HashMap<String, BTreeSet<String>>,
) -> Vec<Diag> {
    let mut errors = Vec::new();
    let mut producer: HashMap<String, String> = HashMap::new();
    for t in existing.iter().chain(new.iter()) {
        for p in t.output_paths() {
            if let Some(prev) = producer.insert(p.to_string(), t.name.clone())
                && prev != t.name
            {
                errors.push(Diag::error(
                    None,
                    format!("output '{p}' is produced by both '{prev}' and '{}'", t.name),
                ));
            }
        }
    }
    for t in new.iter_mut() {
        let me = t.name.clone();
        let mut deps: BTreeSet<String> = t.deps.iter().cloned().collect();
        let refs = referenced
            .get(&me)
            .into_iter()
            .flatten()
            .map(String::as_str);
        for p in t.input_paths().chain(refs) {
            if let Some(owner) = producer.get(p)
                && owner != &me
                && !me.starts_with(&format!("{owner}."))
            {
                deps.insert(owner.clone());
            }
        }
        t.deps = deps.into_iter().collect();
    }
    errors
}

/// `fm build` の結果。
#[derive(Debug)]
pub struct BuildOutput {
    pub graph: Graph,
    /// 結果に影響しうる警告(グロブが何にも一致しない、など)。
    pub warnings: Vec<Diag>,
    /// 書き方の指摘(`fm lint` が表示する)。
    pub lints: Vec<Diag>,
}

/// `root_dir` の `Flowfile` を評価する。
pub fn build(root_dir: &Path, variant: Option<&str>) -> Result<BuildOutput, Vec<Diag>> {
    let loader = |p: &str| std::fs::read_to_string(root_dir.join(p)).ok();
    build_from("Flowfile", &loader, root_dir, variant)
}

/// Flowfile に書かれた条件(バリアント)の名前。
pub fn variants(stmts: &[Stmt]) -> Vec<String> {
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Variant { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

pub fn build_from(
    entry: &str,
    loader: Loader<'_>,
    root_dir: &Path,
    variant: Option<&str>,
) -> Result<BuildOutput, Vec<Diag>> {
    let mut parser = Parser::new(loader);
    let stmts = parser.parse_root(entry).map_err(|d| vec![d])?;
    let mut ev = Ev::new(root_dir);
    ev.declare(ROOT, &stmts);
    ev.process_queue();
    let errors = ev.errors.take();
    if !errors.is_empty() {
        return Err(errors);
    }
    check_variants(&stmts).map_err(|d| vec![d])?;
    if let Some(v) = variant {
        ev.apply_variant(&stmts, v).map_err(|d| vec![d])?;
    }

    let mut ids = Vec::new();
    ev.collect_concrete(ROOT, &mut ids);
    let mut targets = Vec::new();
    let mut referenced = HashMap::new();
    for (order, &id) in ids.iter().enumerate() {
        match ev.gen_target(id, order) {
            Ok((t, files)) => {
                referenced.insert(t.name.clone(), files);
                targets.push(t);
            }
            Err(d) => ev.error(d),
        }
    }
    let mut symbols = Vec::new();
    ev.symbols(ROOT, &mut symbols);
    let mut errors = ev.errors.take();
    errors.extend(link_paths(&[], &mut targets, &referenced));
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut graph = Graph {
        variant: None,
        sources: parser
            .sources
            .iter()
            .map(|(p, text)| Source {
                path: p.clone(),
                hash: crate::hash_hex(text.as_bytes()),
            })
            .collect(),
        globs: ev
            .globs
            .borrow()
            .iter()
            .map(|(pattern, hash)| GlobRecord {
                pattern: pattern.clone(),
                hash: hash.clone(),
            })
            .collect(),
        environ: ev
            .environ
            .borrow()
            .iter()
            .map(|(name, hash)| EnvRecord {
                name: name.clone(),
                hash: hash.clone(),
            })
            .collect(),
        pools: BTreeMap::new(),
        symbols,
        targets,
    };
    for st in all_pool_stmts(&stmts) {
        graph.pools.insert(st.0, st.1);
    }
    if let Err(cycle) = graph.topo_order() {
        return Err(vec![Diag::error(
            None,
            format!("dependency cycle among: {}", cycle.join(", ")),
        )]);
    }

    ev.unused_lints();
    let mut lints = ev.lints.take();
    style_lints(&stmts, &mut lints);
    dedup(&mut lints);
    let mut warnings = ev.warnings.take();
    dedup(&mut warnings);
    Ok(BuildOutput {
        graph,
        warnings,
        lints,
    })
}

fn all_pool_stmts(stmts: &[Stmt]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for st in stmts {
        match st {
            Stmt::Pool { name, size, .. } => out.push((name.clone(), *size)),
            Stmt::Namespace { body, .. } => out.extend(all_pool_stmts(body)),
            _ => {}
        }
    }
    out
}

fn dedup(diags: &mut Vec<Diag>) {
    let mut seen = std::collections::HashSet::new();
    diags.retain(|d| seen.insert(d.to_string()));
}

/// 構文木だけで分かる書き方の指摘。
fn style_lints(stmts: &[Stmt], out: &mut Vec<Diag>) {
    for st in stmts {
        match st {
            Stmt::Namespace { body, .. } => style_lints(body, out),
            Stmt::Def(d) => def_lints(d, out),
            _ => {}
        }
    }
}

fn def_lints(d: &Def, out: &mut Vec<Diag>) {
    let kinds: Vec<BlockKind> = d.blocks.iter().map(|(k, _)| *k).collect();
    let mut sorted = kinds.clone();
    sorted.sort();
    if kinds != sorted {
        out.push(
            Diag::warning(
                Some(&d.loc),
                format!("blocks of '{}' are not in the recommended order", d.name),
            )
            .with_hint("order them Param, Input, Output, Env, Run (`fm fmt` does this)"),
        );
    }
    let lines = d.run.iter().filter(|v| !v.raw.trim().is_empty()).count();
    if lines > LONG_RUN_LINES {
        out.push(
            Diag::warning(
                d.block_loc(BlockKind::Run),
                format!("the Run block of '{}' has {lines} lines", d.name),
            )
            .with_hint("consider moving it to a script and calling the script"),
        );
    }
    let has_children = d
        .body
        .iter()
        .any(|s| matches!(s, Stmt::Def(_) | Stmt::Enable(_)));
    if !d.kind.is_template() && d.run.is_empty() && d.outputs.is_empty() && !has_children {
        out.push(Diag::warning(
            Some(&d.loc),
            format!(
                "'{}' has no Run block and no children; it does nothing",
                d.name
            ),
        ));
    }
    for st in &d.body {
        if let Stmt::Def(c) = st {
            def_lints(c, out);
        }
    }
}

/// 実行時に ManagedTarget の候補を実体化した結果。
#[derive(Debug)]
pub struct Instantiated {
    pub targets: Vec<Target>,
    pub symbols: Vec<Symbol>,
}

/// ManagedTarget `managed` の Run が出した Enable 要求から、子ターゲットを作る。
///
/// `graph` は実行中のグラフ(それまでに生成された子も含む)。
pub fn instantiate(
    graph: &Graph,
    managed: &str,
    requests: &[EnableRequest],
    root_dir: &Path,
) -> Result<Instantiated, Vec<Diag>> {
    let err = |m: String| vec![Diag::error(None, m)];
    let Some(mt) = graph.target(managed) else {
        return Err(err(format!("unknown managed target '{managed}'")));
    };
    let mut depth = 0;
    let mut cur = Some(mt);
    while let Some(t) = cur {
        if t.kind == Kind::Managed {
            depth += 1;
        }
        cur = t.parent.as_deref().and_then(|p| graph.target(p));
    }
    if depth > MAX_MANAGED_DEPTH {
        return Err(err(format!(
            "managed targets are nested more than {MAX_MANAGED_DEPTH} levels deep at '{managed}'"
        )));
    }

    let mut ev = Ev::new(root_dir);
    for p in graph.pools.keys() {
        ev.pools.insert(p.clone(), None);
    }
    for sym in &graph.symbols {
        let id = ev.ensure_frozen(&sym.name);
        ev.ents[id].kind = EKind::Frozen {
            value: Some(sym.value.clone()),
            owner: sym.owner.clone(),
        };
    }
    let m = ev.ensure_frozen(managed);
    let chain: Vec<Id> = mt
        .lookup
        .iter()
        .map(|n| {
            if n.is_empty() {
                ROOT
            } else {
                ev.ensure_frozen(n)
            }
        })
        .collect();
    for w in chain.windows(2) {
        ev.ents[w[0]].lex = Some(w[1]);
    }
    ev.runtime_parent = Some(m);

    let file = format!("<candidates of {managed}>");
    let stmts = parse_candidates(&file, &mt.candidates.join("\n")).map_err(|d| vec![d])?;
    ev.declare(m, &stmts);
    let errors = ev.errors.take();
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut instances = Vec::new();
    for req in requests {
        let loc = Loc::new(format!("<Enable in {managed}>"), 0);
        let Some(&t) = ev.ents[m].by_name.get(&req.template) else {
            return Err(vec![Diag::error(
                Some(&loc),
                format!("'{managed}' has no candidate named '{}'", req.template),
            )]);
        };
        let args = req
            .args
            .iter()
            .map(|(k, v)| (k.clone(), ArgSrc::Literal(v.clone())))
            .collect();
        let pos = ev.next_pos();
        match ev.instantiate_template(m, t, &req.name, args, &loc, pos) {
            Ok(id) => instances.push(id),
            Err(d) => return Err(vec![d]),
        }
    }
    ev.process_queue();
    let errors = ev.errors.take();
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut ids = Vec::new();
    for &i in &instances {
        ids.push(i);
        ev.collect_concrete(i, &mut ids);
    }
    let base = graph.targets.iter().map(|t| t.order).max().unwrap_or(0) + 1;
    let mut targets = Vec::new();
    let mut referenced = HashMap::new();
    for (k, &id) in ids.iter().enumerate() {
        match ev.gen_target(id, base + k) {
            Ok((t, files)) => {
                referenced.insert(t.name.clone(), files);
                targets.push(t);
            }
            Err(d) => ev.error(d),
        }
    }
    let mut symbols = Vec::new();
    for &i in &instances {
        let at = Loc::new("<runtime>", 0);
        match ev.value_of(i, &at) {
            Ok(r) => symbols.push(Symbol {
                name: ev.fq(i),
                owner: Some(ev.fq(i)),
                value: r.text,
            }),
            Err(d) => ev.error(d),
        }
        ev.symbols(i, &mut symbols);
    }
    let mut errors = ev.errors.take();
    errors.extend(link_paths(&graph.targets, &mut targets, &referenced));
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Instantiated { targets, symbols })
}

/// 条件の名前の重複を調べる。
fn check_variants(stmts: &[Stmt]) -> Result<(), Diag> {
    let mut seen: HashMap<&str, &Loc> = HashMap::new();
    for s in stmts {
        if let Stmt::Variant { name, loc, .. } = s
            && let Some(prev) = seen.insert(name, loc)
        {
            return Err(
                Diag::error(Some(loc), format!("variant '{name}' is already defined"))
                    .with_hint(format!("previous definition at {prev}")),
            );
        }
    }
    Ok(())
}

impl Ev<'_> {
    /// 条件 `name` の差し替えを適用する。差し替えられるのは既存の変数だけ。
    fn apply_variant(&mut self, stmts: &[Stmt], name: &str) -> Result<(), Diag> {
        let Some(Stmt::Variant { overrides, .. }) = stmts
            .iter()
            .find(|s| matches!(s, Stmt::Variant { name: n, .. } if n == name))
        else {
            let known = variants(stmts);
            return Err(
                Diag::error(None, format!("variant '{name}' is not defined")).with_hint(
                    if known.is_empty() {
                        "define it with 'Variant <name>' in the Flowfile".to_string()
                    } else {
                        format!("defined variants: {}", known.join(", "))
                    },
                ),
            );
        };
        for (path, value) in overrides {
            let mut cur = ROOT;
            for seg in path {
                cur = *self.ents[cur].by_name.get(seg).ok_or_else(|| {
                    Diag::error(
                        Some(&value.loc),
                        format!("'{}' is not defined", path.join(".")),
                    )
                    .with_hint("variants override existing variables by their full name")
                })?;
            }
            match &mut self.ents[cur].kind {
                EKind::Var(v, _) => {
                    *v = value.clone();
                    self.ents[cur].used.set(true);
                }
                _ => {
                    return Err(Diag::error(
                        Some(&value.loc),
                        format!(
                            "'{}' is not a variable; only variables can be overridden",
                            path.join(".")
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 完全修飾名に対応する実体を、途中の階層も含めて(なければ作って)返す。
    fn ensure_frozen(&mut self, name: &str) -> Id {
        let mut cur = ROOT;
        for seg in name.split('.') {
            cur = match self.ents[cur].by_name.get(seg) {
                Some(&c) => c,
                None => {
                    let pos = self.next_pos();
                    self.insert(
                        cur,
                        seg,
                        EKind::Frozen {
                            value: None,
                            owner: None,
                        },
                        None,
                        pos,
                    )
                    .expect("new name cannot conflict")
                }
            };
        }
        cur
    }
}
