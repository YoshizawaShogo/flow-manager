//! Flowfile の構文解析。
//!
//! インデントでブロックを表す行ベースの言語で、行頭の語で文の種類が決まる。
//!
//! - `Namespace name:` / `Target name` / `Template name` / `ManagedTarget name` / `ManagedTemplate name`
//! - `Enable template key=value … As name`
//! - `Source path` / `Pool name = size`
//! - `name = value`(変数)
//!
//! ターゲットの中には `Param` / `Input` / `Output` / `Env` / `Run` の各ブロック(各 1 回まで)と、
//! `Priority n` / `Pool name`、変数、入れ子のターゲットを書ける。
//! `Run` ブロックの中身はシェルにそのまま渡すので、コメントも含めて生の行として扱う。

use std::collections::HashMap;

use crate::diag::{Diag, Loc};
use crate::types::{TYPE_HELP, Ty, split_typed};
use crate::value::{is_env_key, is_ident, is_keyword_shaped, normalize_path, parse_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefKind {
    Target,
    Template,
    ManagedTarget,
    ManagedTemplate,
}

impl DefKind {
    pub fn from_keyword(s: &str) -> Option<Self> {
        Some(match s {
            "Target" => Self::Target,
            "Template" => Self::Template,
            "ManagedTarget" => Self::ManagedTarget,
            "ManagedTemplate" => Self::ManagedTemplate,
            _ => return None,
        })
    }

    pub fn keyword(self) -> &'static str {
        match self {
            Self::Target => "Target",
            Self::Template => "Template",
            Self::ManagedTarget => "ManagedTarget",
            Self::ManagedTemplate => "ManagedTemplate",
        }
    }

    pub fn is_template(self) -> bool {
        matches!(self, Self::Template | Self::ManagedTemplate)
    }

    pub fn is_managed(self) -> bool {
        matches!(self, Self::ManagedTarget | Self::ManagedTemplate)
    }
}

/// ターゲット内のブロック。並び順が推奨される記述順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockKind {
    Param,
    Input,
    Output,
    Env,
    Run,
}

impl BlockKind {
    pub fn from_keyword(s: &str) -> Option<Self> {
        Some(match s {
            "Param" => Self::Param,
            "Input" => Self::Input,
            "Output" => Self::Output,
            "Env" => Self::Env,
            "Run" => Self::Run,
            _ => return None,
        })
    }

    pub fn keyword(self) -> &'static str {
        match self {
            Self::Param => "Param",
            Self::Input => "Input",
            Self::Output => "Output",
            Self::Env => "Env",
            Self::Run => "Run",
        }
    }
}

/// 展開前の値と、その位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub raw: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assign {
    pub name: String,
    pub value: Value,
    pub loc: Loc,
}

/// 変数の定義(`name: type = value`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarDef {
    pub name: String,
    pub ty: Ty,
    pub value: Value,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub default: Option<Value>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enable {
    pub template: Vec<String>,
    pub args: Vec<(String, Value)>,
    pub name: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    pub kind: DefKind,
    pub name: String,
    pub loc: Loc,
    pub params: Vec<Param>,
    pub inputs: Vec<Assign>,
    pub outputs: Vec<Assign>,
    pub env: Vec<Assign>,
    /// Run ブロックの行(ブロックの字下げを取り除いたもの)。
    pub run: Vec<Value>,
    /// 書かれた順のブロックと、その見出し行の位置。
    pub blocks: Vec<(BlockKind, Loc)>,
    pub priority: Option<i64>,
    pub pool: Option<(String, Loc)>,
    /// 変数・入れ子のターゲット・Enable。
    pub body: Vec<Stmt>,
}

impl Def {
    fn new(kind: DefKind, name: String, loc: Loc) -> Self {
        Self {
            kind,
            name,
            loc,
            params: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            env: Vec::new(),
            run: Vec::new(),
            blocks: Vec::new(),
            priority: None,
            pool: None,
            body: Vec::new(),
        }
    }

    pub fn block_loc(&self, kind: BlockKind) -> Option<&Loc> {
        self.blocks.iter().find(|(k, _)| *k == kind).map(|(_, l)| l)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Var(VarDef),
    Namespace {
        name: String,
        loc: Loc,
        body: Vec<Stmt>,
    },
    Def(Box<Def>),
    Enable(Enable),
    Pool {
        name: String,
        size: usize,
        loc: Loc,
    },
    /// 条件(バリアント): 既存の変数の値を完全修飾名で差し替える。
    Variant {
        name: String,
        loc: Loc,
        overrides: Vec<(Vec<String>, Value)>,
    },
}

/// 文を書ける場所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Root,
    Namespace,
    /// ManagedTarget の子の候補(実行時に解析する断片)。Template / ManagedTemplate だけ。
    Candidates,
}

/// ファイルを読み込む関数。引数はワークスペースのルートからの相対パス。
pub type Loader<'a> = &'a dyn Fn(&str) -> Option<String>;

pub struct Parser<'a> {
    loader: Loader<'a>,
    /// 読み込み済みのファイルと、それを読み込んだ位置。
    included: HashMap<String, Option<Loc>>,
    stack: Vec<String>,
    /// 読み込んだファイルの (パス, 内容)。
    pub sources: Vec<(String, String)>,
}

impl<'a> Parser<'a> {
    pub fn new(loader: Loader<'a>) -> Self {
        Self {
            loader,
            included: HashMap::new(),
            stack: Vec::new(),
            sources: Vec::new(),
        }
    }

    /// 入口のファイル(通常は `Flowfile`)を解析する。
    pub fn parse_root(&mut self, path: &str) -> Result<Vec<Stmt>, Diag> {
        self.parse_file(path, None, Ctx::Root)
    }

    fn parse_file(&mut self, path: &str, from: Option<&Loc>, ctx: Ctx) -> Result<Vec<Stmt>, Diag> {
        if let Some(prev) = self.included.get(path) {
            if self.stack.iter().any(|p| p == path) {
                let mut chain = self.stack.clone();
                chain.push(path.to_string());
                return Err(Diag::error(
                    from,
                    format!("Source cycle: {}", chain.join(" -> ")),
                ));
            }
            let mut d = Diag::error(from, format!("'{path}' is already sourced"));
            if let Some(p) = prev {
                d = d.with_hint(format!(
                    "it was sourced at {p}; a file can be sourced only once because \
                     every name can be defined only once"
                ));
            }
            return Err(d);
        }
        let Some(text) = (self.loader)(path) else {
            return Err(Diag::error(from, format!("cannot read '{path}'")));
        };
        self.included.insert(path.to_string(), from.cloned());
        self.sources.push((path.to_string(), text.clone()));
        self.stack.push(path.to_string());
        let lines: Vec<&str> = text.lines().collect();
        let mut cur = Cursor {
            file: path.to_string(),
            lines: &lines,
            pos: 0,
        };
        let r = self.parse_stmts(&mut cur, None, ctx);
        self.stack.pop();
        r
    }

    /// 字下げが `parent` より深い一続きの文を解析する。`parent` が `None` ならファイルの最上位。
    fn parse_stmts(
        &mut self,
        cur: &mut Cursor<'_>,
        parent: Option<usize>,
        ctx: Ctx,
    ) -> Result<Vec<Stmt>, Diag> {
        let mut stmts = Vec::new();
        let Some(block_indent) = cur.block_indent(parent)? else {
            return Ok(stmts);
        };
        while let Some((i, indent)) = cur.next_in_block(block_indent)? {
            let loc = cur.loc(i);
            let text = strip_comment(cur.lines[i].trim());
            cur.pos = i + 1;
            let mut words = text.split_whitespace();
            let first = words.next().unwrap_or_default();
            if first == "Namespace" {
                if ctx == Ctx::Candidates {
                    return Err(Diag::error(Some(&loc), "Namespace is not allowed here"));
                }
                // `Namespace chip :` のようにコロンの前に空白があっても受け付ける(fm fmt が直す)。
                let rest = text["Namespace".len()..].trim();
                let name = match rest.strip_suffix(':') {
                    Some(n) if !n.trim().is_empty() && !n.trim().contains(' ') => n.trim(),
                    _ => return Err(Diag::error(Some(&loc), "expected 'Namespace <name>:'")),
                };
                let _ = words;
                check_ident(name, &loc)?;
                let body = self.parse_stmts(cur, Some(indent), Ctx::Namespace)?;
                stmts.push(Stmt::Namespace {
                    name: name.to_string(),
                    loc,
                    body,
                });
            } else if let Some(kind) = DefKind::from_keyword(first) {
                if ctx == Ctx::Candidates && !kind.is_template() {
                    return Err(Diag::error(
                        Some(&loc),
                        format!("only Template and ManagedTemplate can be candidates, not {first}"),
                    ));
                }
                let name = def_name(first, &mut words, &loc)?;
                let def = self.parse_def(cur, indent, kind, name, loc)?;
                stmts.push(Stmt::Def(Box::new(def)));
            } else if first == "Enable" {
                if ctx == Ctx::Candidates {
                    return Err(Diag::error(Some(&loc), "Enable is not allowed here"));
                }
                stmts.push(Stmt::Enable(parse_enable(text, &loc)?));
            } else if first == "Source" {
                if ctx == Ctx::Candidates {
                    return Err(Diag::error(Some(&loc), "Source is not allowed here"));
                }
                let arg = text["Source".len()..].trim();
                if arg.is_empty() {
                    return Err(Diag::error(Some(&loc), "expected 'Source <path>'"));
                }
                let base = match cur.file.rsplit_once('/') {
                    Some((dir, _)) => format!("{dir}/{arg}"),
                    None => arg.to_string(),
                };
                let path = normalize_path(&base);
                stmts.extend(self.parse_file(&path, Some(&loc), ctx)?);
            } else if first == "Variant" {
                if ctx != Ctx::Root {
                    return Err(Diag::error(
                        Some(&loc),
                        "Variant can only be written at the top level",
                    ));
                }
                let name = match (words.next(), words.next()) {
                    (Some(n), None) => n,
                    _ => return Err(Diag::error(Some(&loc), "expected 'Variant <name>'")),
                };
                check_ident(name, &loc)?;
                let mut overrides = Vec::new();
                for (l, lhs, rhs) in cur.simple_block(indent)? {
                    let (Some(path), Some(raw)) = (parse_path(&lhs), rhs) else {
                        return Err(Diag::error(
                            Some(&l),
                            "expected '<variable path> = <value>'",
                        ));
                    };
                    overrides.push((path, Value { raw, loc: l }));
                }
                stmts.push(Stmt::Variant {
                    name: name.to_string(),
                    loc,
                    overrides,
                });
            } else if first == "Pool" {
                if ctx == Ctx::Candidates {
                    return Err(Diag::error(
                        Some(&loc),
                        "Pool definitions are not allowed here",
                    ));
                }
                let (lhs, rhs) = split_assign(&text["Pool".len()..])
                    .ok_or_else(|| Diag::error(Some(&loc), "expected 'Pool <name> = <size>'"))?;
                check_ident(lhs, &loc)?;
                let size: usize = rhs.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
                    Diag::error(Some(&loc), "pool size must be a positive integer")
                })?;
                stmts.push(Stmt::Pool {
                    name: lhs.to_string(),
                    size,
                    loc,
                });
            } else if is_keyword_shaped(first) {
                return Err(keyword_error(first, &loc));
            } else {
                if ctx == Ctx::Candidates {
                    return Err(Diag::error(
                        Some(&loc),
                        "only Template and ManagedTemplate can be candidates",
                    ));
                }
                stmts.push(Stmt::Var(parse_var(text, &loc)?));
            }
        }
        Ok(stmts)
    }

    fn parse_def(
        &mut self,
        cur: &mut Cursor<'_>,
        header: usize,
        kind: DefKind,
        name: String,
        loc: Loc,
    ) -> Result<Def, Diag> {
        let mut def = Def::new(kind, name, loc);
        let Some(body_indent) = cur.block_indent(Some(header))? else {
            return Ok(def);
        };
        while let Some((i, indent)) = cur.next_in_block(body_indent)? {
            let loc = cur.loc(i);
            let text = strip_comment(cur.lines[i].trim());
            cur.pos = i + 1;
            let mut words = text.split_whitespace();
            let first = words.next().unwrap_or_default();
            if let Some(block) = BlockKind::from_keyword(first) {
                if words.next().is_some() {
                    return Err(Diag::error(
                        Some(&loc),
                        format!(
                            "'{first}' starts a block; put its contents on the following indented lines"
                        ),
                    ));
                }
                if let Some(prev) = def.block_loc(block) {
                    return Err(Diag::error(
                        Some(&loc),
                        format!(
                            "'{first}' appears twice in {} '{}'",
                            kind.keyword(),
                            def.name
                        ),
                    )
                    .with_hint(format!(
                        "each block can appear only once per target; the first one is at {prev}"
                    )));
                }
                check_block_allowed(kind, block, &loc)?;
                def.blocks.push((block, loc.clone()));
                match block {
                    BlockKind::Run => def.run = cur.raw_block(indent),
                    BlockKind::Param => {
                        for (l, lhs, rhs) in cur.simple_block(indent)? {
                            let (name, ty) = typed_name(&lhs, "parameter", rhs.as_deref(), &l)?;
                            def.params.push(Param {
                                name,
                                ty,
                                default: rhs.map(|raw| Value {
                                    raw,
                                    loc: l.clone(),
                                }),
                                loc: l,
                            });
                        }
                    }
                    BlockKind::Input | BlockKind::Output | BlockKind::Env => {
                        let mut items = Vec::new();
                        for (l, lhs, rhs) in cur.simple_block(indent)? {
                            let Some(raw) = rhs else {
                                return Err(Diag::error(Some(&l), "expected 'name = value'"));
                            };
                            if block == BlockKind::Env {
                                if !is_env_key(&lhs) {
                                    return Err(Diag::error(
                                        Some(&l),
                                        format!("'{lhs}' is not a valid environment variable name"),
                                    ));
                                }
                            } else {
                                check_ident(&lhs, &l)?;
                            }
                            items.push(Assign {
                                name: lhs,
                                value: Value {
                                    raw,
                                    loc: l.clone(),
                                },
                                loc: l,
                            });
                        }
                        match block {
                            BlockKind::Input => def.inputs = items,
                            BlockKind::Output => def.outputs = items,
                            _ => def.env = items,
                        }
                    }
                }
            } else if let Some(child) = DefKind::from_keyword(first) {
                if kind.is_managed() && !child.is_template() {
                    return Err(Diag::error(
                        Some(&loc),
                        format!(
                            "a {} can contain only Template and ManagedTemplate candidates",
                            kind.keyword()
                        ),
                    ));
                }
                let name = def_name(first, &mut words, &loc)?;
                let nested = self.parse_def(cur, indent, child, name, loc)?;
                def.body.push(Stmt::Def(Box::new(nested)));
            } else if first == "Enable" {
                if kind.is_managed() {
                    return Err(Diag::error(
                        Some(&loc),
                        format!("write Enable inside the Run block of a {}", kind.keyword()),
                    ));
                }
                def.body.push(Stmt::Enable(parse_enable(text, &loc)?));
            } else if first == "Priority" {
                let n = words
                    .next()
                    .and_then(|w| w.parse::<i64>().ok())
                    .filter(|_| words.next().is_none())
                    .ok_or_else(|| Diag::error(Some(&loc), "expected 'Priority <integer>'"))?;
                def.priority = Some(n);
            } else if first == "Pool" {
                match (words.next(), words.next()) {
                    (Some(p), None) if is_ident(p) => def.pool = Some((p.to_string(), loc)),
                    _ => return Err(Diag::error(Some(&loc), "expected 'Pool <name>'")),
                }
            } else if first == "Namespace" || first == "Source" {
                return Err(Diag::error(
                    Some(&loc),
                    format!("{first} is not allowed inside a target"),
                ));
            } else if is_keyword_shaped(first) {
                return Err(keyword_error(first, &loc));
            } else {
                // ManagedTarget の中の変数も許す(候補から参照できる)。
                def.body.push(Stmt::Var(parse_var(text, &loc)?));
            }
        }
        Ok(def)
    }
}

/// 実行時の候補(ManagedTarget に書かれた Template 群)を解析する。
pub fn parse_candidates(file: &str, text: &str) -> Result<Vec<Stmt>, Diag> {
    let loader = |_: &str| None;
    let mut p = Parser::new(&loader);
    let lines: Vec<&str> = text.lines().collect();
    let mut cur = Cursor {
        file: file.to_string(),
        lines: &lines,
        pos: 0,
    };
    p.parse_stmts(&mut cur, None, Ctx::Candidates)
}

fn check_block_allowed(kind: DefKind, block: BlockKind, loc: &Loc) -> Result<(), Diag> {
    let ok = match block {
        BlockKind::Param => kind.is_template(),
        BlockKind::Output => !kind.is_managed(),
        _ => true,
    };
    if ok {
        return Ok(());
    }
    let why = match block {
        BlockKind::Param => {
            "only Template and ManagedTemplate take parameters (a Target is enabled where it is written)"
        }
        _ => "a managed target cannot have outputs; its children produce them",
    };
    Err(Diag::error(
        Some(loc),
        format!(
            "'{}' is not allowed in a {}",
            block.keyword(),
            kind.keyword()
        ),
    )
    .with_hint(why))
}

fn keyword_error(word: &str, loc: &Loc) -> Diag {
    Diag::error(Some(loc), format!("unknown or misplaced keyword '{word}'")).with_hint(
        "words that start with an uppercase letter followed by a lowercase letter are reserved \
         for keywords; names must be lowercase",
    )
}

fn check_ident(name: &str, loc: &Loc) -> Result<(), Diag> {
    if is_ident(name) {
        Ok(())
    } else {
        Err(Diag::error(Some(loc), format!("invalid name '{name}'")).with_hint(
            "names start with a lowercase letter and use only lowercase letters, digits and '_'",
        ))
    }
}

fn def_name<'t>(
    keyword: &str,
    words: &mut impl Iterator<Item = &'t str>,
    loc: &Loc,
) -> Result<String, Diag> {
    match (words.next(), words.next()) {
        (Some(n), None) if n.ends_with(':') => {
            Err(Diag::error(Some(loc), format!("'{keyword}' takes no ':'"))
                .with_hint("only 'Namespace <name>:' ends with a colon"))
        }
        (Some(n), None) => {
            check_ident(n, loc)?;
            Ok(n.to_string())
        }
        _ => Err(Diag::error(
            Some(loc),
            format!("expected '{keyword} <name>'"),
        )),
    }
}

/// `name: type` を読む。型がなければ、書き方を案内して失敗する。
fn typed_name(lhs: &str, what: &str, value: Option<&str>, loc: &Loc) -> Result<(String, Ty), Diag> {
    let Some((name, ty)) = split_typed(lhs) else {
        let example = match value {
            Some(v) => format!("{}: Str = {v}", lhs.trim()),
            None => format!("{}: Str", lhs.trim()),
        };
        return Err(
            Diag::error(Some(loc), format!("{what} '{}' has no type", lhs.trim())).with_hint(
                format!("write it as '{example}' (types: {TYPE_HELP}; Str accepts anything)"),
            ),
        );
    };
    check_ident(name, loc)?;
    let ty = Ty::parse(ty).map_err(|e| Diag::error(Some(loc), e))?;
    Ok((name.to_string(), ty))
}

fn parse_var(text: &str, loc: &Loc) -> Result<VarDef, Diag> {
    let (lhs, rhs) = split_assign(text)
        .ok_or_else(|| Diag::error(Some(loc), "expected 'name: type = value'"))?;
    let (name, ty) = typed_name(lhs, "variable", Some(rhs), loc)?;
    Ok(VarDef {
        name,
        ty,
        value: Value {
            raw: rhs.to_string(),
            loc: loc.clone(),
        },
        loc: loc.clone(),
    })
}

fn split_assign(text: &str) -> Option<(&str, &str)> {
    let (l, r) = text.split_once('=')?;
    let l = l.trim();
    (!l.is_empty()).then_some((l, r.trim()))
}

/// `Enable` 文の中身: (Template の名前, 引数, 実体の名前)。
pub type EnableParts = (Vec<String>, Vec<(String, String)>, String);

/// `Enable template key=value … As name` の語の並びを解析する。
pub fn parse_enable_words(words: &[&str]) -> Result<EnableParts, String> {
    let n = words.len();
    if n < 3 || words[n - 2] != "As" {
        return Err("expected 'Enable <template> [key=value ...] As <name>'".into());
    }
    let template =
        parse_path(words[0]).ok_or_else(|| format!("invalid template name '{}'", words[0]))?;
    let name = words[n - 1];
    if !is_ident(name) {
        return Err(format!("invalid name '{name}'"));
    }
    let mut args = Vec::new();
    for w in &words[1..n - 2] {
        let (k, v) = w
            .split_once('=')
            .ok_or_else(|| format!("expected 'key=value', got '{w}'"))?;
        if !is_ident(k) {
            return Err(format!("invalid parameter name '{k}'"));
        }
        if args.iter().any(|(a, _): &(String, String)| a == k) {
            return Err(format!("parameter '{k}' is given twice"));
        }
        args.push((k.to_string(), v.to_string()));
    }
    Ok((template, args, name.to_string()))
}

fn parse_enable(text: &str, loc: &Loc) -> Result<Enable, Diag> {
    let words: Vec<&str> = text.split_whitespace().skip(1).collect();
    let (template, args, name) =
        parse_enable_words(&words).map_err(|m| Diag::error(Some(loc), m))?;
    Ok(Enable {
        template,
        args: args
            .into_iter()
            .map(|(k, raw)| {
                (
                    k,
                    Value {
                        raw,
                        loc: loc.clone(),
                    },
                )
            })
            .collect(),
        name,
        loc: loc.clone(),
    })
}

/// 行内コメント(行頭、または空白の直後の `#` 以降)を取り除く。
fn strip_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return text[..i].trim_end();
        }
    }
    text
}

struct Cursor<'l> {
    file: String,
    lines: &'l [&'l str],
    pos: usize,
}

impl Cursor<'_> {
    fn loc(&self, i: usize) -> Loc {
        Loc::new(self.file.clone(), i + 1)
    }

    fn is_content(line: &str) -> bool {
        let t = line.trim();
        !t.is_empty() && !t.starts_with('#')
    }

    fn indent_of(&self, i: usize) -> Result<usize, Diag> {
        let line = self.lines[i];
        let ws: &str = &line[..line.len() - line.trim_start().len()];
        if ws.contains('\t') {
            return Err(
                Diag::error(Some(&self.loc(i)), "tabs cannot be used for indentation")
                    .with_hint("indent with spaces"),
            );
        }
        Ok(ws.len())
    }

    fn next_content(&self) -> Option<usize> {
        (self.pos..self.lines.len()).find(|&i| Self::is_content(self.lines[i]))
    }

    /// 子ブロックの字下げ幅。子がなければ `None`。
    fn block_indent(&self, parent: Option<usize>) -> Result<Option<usize>, Diag> {
        let Some(i) = self.next_content() else {
            return Ok(None);
        };
        let indent = self.indent_of(i)?;
        match parent {
            Some(p) if indent <= p => Ok(None),
            None if indent != 0 => Err(Diag::error(Some(&self.loc(i)), "unexpected indentation")),
            _ => Ok(Some(indent)),
        }
    }

    /// ブロック内の次の文の行番号と字下げ。ブロックが終わったら `None`。
    fn next_in_block(&self, block_indent: usize) -> Result<Option<(usize, usize)>, Diag> {
        let Some(i) = self.next_content() else {
            return Ok(None);
        };
        let indent = self.indent_of(i)?;
        if indent < block_indent {
            return Ok(None);
        }
        if indent > block_indent {
            return Err(Diag::error(Some(&self.loc(i)), "unexpected indentation"));
        }
        Ok(Some((i, indent)))
    }

    /// `name` または `name = value` の行が並ぶブロック。
    fn simple_block(&mut self, header: usize) -> Result<Vec<(Loc, String, Option<String>)>, Diag> {
        let mut items = Vec::new();
        let Some(indent) = self.block_indent(Some(header))? else {
            return Ok(items);
        };
        while let Some((i, _)) = self.next_in_block(indent)? {
            let loc = self.loc(i);
            let text = strip_comment(self.lines[i].trim());
            self.pos = i + 1;
            match split_assign(text) {
                Some((l, r)) => items.push((loc, l.to_string(), Some(r.to_string()))),
                None if !text.contains('=') => items.push((loc, text.to_string(), None)),
                None => return Err(Diag::error(Some(&loc), "expected 'name = value'")),
            }
        }
        Ok(items)
    }

    /// Run ブロック: 見出しより深く字下げされた行を、共通の字下げを除いてそのまま取る。
    fn raw_block(&mut self, header: usize) -> Vec<Value> {
        let start = self.pos;
        let mut end = start;
        let mut i = start;
        while i < self.lines.len() {
            let line = self.lines[i];
            if line.trim().is_empty() {
                i += 1;
                continue;
            }
            let ws = line.len() - line.trim_start().len();
            if ws <= header {
                break;
            }
            i += 1;
            end = i;
        }
        self.pos = end;
        let body = &self.lines[start..end];
        let strip = body
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.len() - l.trim_start_matches(' ').len())
            .min()
            .unwrap_or(0);
        body.iter()
            .enumerate()
            .map(|(k, l)| Value {
                raw: l
                    .get(strip..)
                    .unwrap_or("")
                    .trim_end_matches('\r')
                    .to_string(),
                loc: self.loc(start + k),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(files: &[(&str, &str)]) -> Result<Vec<Stmt>, Diag> {
        let map: HashMap<String, String> = files
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let loader = move |p: &str| map.get(p).cloned();
        Parser::new(&loader).parse_root(files[0].0)
    }

    #[test]
    fn parses_structure() {
        let src = "\
cc: Str = gcc   # compiler
Pool lic = 2

Namespace chip:
    freq: Int = 500
    Template synth
        Param
            module: Str
            effort: Enum(low, high) = high
        Input
            rtl = src/${module}.v
        Output
            net = out/${module}.v
        Env
            LM_LICENSE_FILE = 1@lic
        Pool lic
        Priority 3
        Run
            yosys -p \"read ${rtl}\"   # shell comment stays

              indented $HOME
    Enable synth module=alu As alu
";
        let stmts = parse(&[("Flowfile", src)]).unwrap();
        assert_eq!(stmts.len(), 3);
        let Stmt::Var(cc) = &stmts[0] else { panic!() };
        assert_eq!(cc.value.raw, "gcc");
        let Stmt::Namespace { body, .. } = &stmts[2] else {
            panic!()
        };
        let Stmt::Def(def) = &body[1] else { panic!() };
        assert_eq!(def.kind, DefKind::Template);
        assert_eq!(def.params.len(), 2);
        assert_eq!(def.params[1].default.as_ref().unwrap().raw, "high");
        assert_eq!(def.params[1].ty.to_string(), "Enum(low, high)");
        assert_eq!(def.priority, Some(3));
        assert_eq!(
            def.run.iter().map(|v| v.raw.as_str()).collect::<Vec<_>>(),
            vec![
                "yosys -p \"read ${rtl}\"   # shell comment stays",
                "",
                "  indented $HOME"
            ]
        );
        let Stmt::Enable(e) = &body[2] else { panic!() };
        assert_eq!(e.template, vec!["synth"]);
        assert_eq!(e.args[0].0, "module");
        assert_eq!(e.name, "alu");
    }

    #[test]
    fn sources_files() {
        let stmts = parse(&[
            ("Flowfile", "Namespace a:\n    Source lib/b.flow\n"),
            ("lib/b.flow", "x: Int = 1\nSource c.flow\n"),
            ("lib/c.flow", "y: Int = 2\n"),
        ])
        .unwrap();
        let Stmt::Namespace { body, .. } = &stmts[0] else {
            panic!()
        };
        assert_eq!(body.len(), 2);

        let e = parse(&[
            ("Flowfile", "Source a.flow\nSource a.flow\n"),
            ("a.flow", "x: Int = 1\n"),
        ])
        .unwrap_err();
        assert!(e.message.contains("already sourced"), "{e}");

        let e = parse(&[
            ("Flowfile", "Source a.flow\n"),
            ("a.flow", "Source Flowfile\n"),
        ])
        .unwrap_err();
        assert!(e.message.contains("Source cycle"), "{e}");
    }

    #[test]
    fn rejects_errors() {
        let cases = [
            (
                "Target a\n    Run\n        x\n    Run\n        y\n",
                "appears twice",
            ),
            (
                "Target a\n    Param\n        p: Str\n",
                "not allowed in a Target",
            ),
            ("Namespace a\n", "expected 'Namespace <name>:'"),
            ("Target a:\n", "takes no ':'"),
            ("Target Bad\n", "invalid name"),
            ("Frobnicate x\n", "unknown or misplaced keyword"),
            ("CC: Str = gcc\n", "invalid name"),
            ("x = 1\n", "variable 'x' has no type"),
            ("x: Number = 1\n", "unknown type"),
            ("x: int = 1\n", "'Int' instead of 'int'"),
            (
                "Template t\n    Param\n        m\n",
                "parameter 'm' has no type",
            ),
            ("  x: Int = 1\n", "unexpected indentation"),
            ("Target a\n\tRun\n", "tabs"),
            ("ManagedTarget m\n    Target t\n", "only Template"),
            (
                "ManagedTarget m\n    Output\n        x = y\n",
                "not allowed",
            ),
            ("Enable t As\n", "expected 'Enable"),
        ];
        for (src, expected) in cases {
            let e = parse(&[("Flowfile", src)]).unwrap_err();
            assert!(e.to_string().contains(expected), "{src:?}: {e}");
        }
    }

    #[test]
    fn enable_words() {
        let (t, a, n) = parse_enable_words(&["lib.synth", "m=alu", "x=${y}", "As", "alu"]).unwrap();
        assert_eq!(t, vec!["lib", "synth"]);
        assert_eq!(
            a,
            vec![("m".into(), "alu".into()), ("x".into(), "${y}".into())]
        );
        assert_eq!(n, "alu");
        assert!(parse_enable_words(&["t", "m=1", "m=2", "As", "x"]).is_err());
        assert!(parse_enable_words(&["t", "as", "x"]).is_err());
    }
}
