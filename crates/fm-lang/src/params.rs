//! 利用者が変える値(変数・Template の既定値・Enable の引数)の一覧と、その書き換え。
//!
//! Flowfile はフローの設計者が書き、利用者は TUI から値だけを変える、という使い方のため。
//! 書き換えは値の部分だけを置き換え、インデントやコメントは保つ。

use std::path::Path;

use crate::diag::Diag;
use crate::parse::{Def, Parser, Stmt};
use crate::types::Ty;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// `name = value`
    Variable,
    /// Template の Param の既定値(`name = value`)。
    Default,
    /// `Enable template key=value As name` の引数。
    Argument,
}

/// 変えられる値 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub kind: ParamKind,
    /// 完全修飾名(`chip.freq`、`chip.tools.synth.effort`、`chip.alu.module`)。
    /// 既定値はテンプレートの下、引数は実体の下の名前で、`${...}` で参照するときと同じ。
    pub label: String,
    /// 書かれているファイル(ワークディレクトリからの相対)と行(1 始まり)。
    pub file: String,
    pub line: usize,
    /// 変数名・引数名。
    pub key: String,
    /// 書かれている値(展開前)。
    pub value: String,
    /// 値の型(Enable の引数は、その Template の Param の型)。
    pub ty: Ty,
}

/// `root` の Flowfile(と Source したファイル)から、変えられる値を書かれた順に集める。
pub fn collect(root: &Path) -> Result<Vec<Param>, Diag> {
    let loader = |p: &str| std::fs::read_to_string(root.join(p)).ok();
    let mut parser = Parser::new(&loader);
    let stmts = parser.parse_root("Flowfile")?;
    let mut templates = Vec::new();
    collect_templates(&stmts, "", &mut templates);
    let mut out = Vec::new();
    walk(&stmts, "", &templates, &mut out);
    Ok(out)
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Template ごとの (完全修飾名, Param の型)。
type Templates = Vec<(String, Vec<(String, Ty)>)>;

fn collect_templates(stmts: &[Stmt], prefix: &str, out: &mut Templates) {
    for st in stmts {
        match st {
            Stmt::Namespace { name, body, .. } => {
                collect_templates(body, &join(prefix, name), out);
            }
            Stmt::Def(d) => {
                let me = join(prefix, &d.name);
                if d.kind.is_template() {
                    out.push((me.clone(), param_types(d)));
                }
                collect_templates(&d.body, &me, out);
            }
            _ => {}
        }
    }
}

fn param_types(d: &Def) -> Vec<(String, Ty)> {
    d.params
        .iter()
        .map(|p| (p.name.clone(), p.ty.clone()))
        .collect()
}

/// Enable が指す Template の、引数 `key` の型。書かれた名前(`tools.synth`)で終わる Template のうち、
/// Enable を書いた場所に近いものを選ぶ。
fn arg_type(templates: &Templates, prefix: &str, template: &str, key: &str) -> Ty {
    let mut best: Option<(&Vec<(String, Ty)>, usize)> = None;
    for (fq, params) in templates {
        if fq == template || fq.ends_with(&format!(".{template}")) {
            let shared = fq
                .chars()
                .zip(prefix.chars())
                .take_while(|(a, b)| a == b)
                .count();
            if best.is_none_or(|(_, n)| shared > n) {
                best = Some((params, shared));
            }
        }
    }
    best.and_then(|(params, _)| params.iter().find(|(k, _)| k == key))
        .map_or(Ty::Str, |(_, t)| t.clone())
}

fn walk(stmts: &[Stmt], prefix: &str, templates: &Templates, out: &mut Vec<Param>) {
    for st in stmts {
        match st {
            Stmt::Var(a) => out.push(Param {
                kind: ParamKind::Variable,
                label: join(prefix, &a.name),
                file: a.loc.file.clone(),
                line: a.loc.line,
                key: a.name.clone(),
                value: a.value.raw.clone(),
                ty: a.ty.clone(),
            }),
            Stmt::Namespace { name, body, .. } => {
                walk(body, &join(prefix, name), templates, out);
            }
            Stmt::Def(d) => {
                let me = join(prefix, &d.name);
                for p in &d.params {
                    if let Some(v) = &p.default {
                        out.push(Param {
                            kind: ParamKind::Default,
                            label: format!("{me}.{}", p.name),
                            file: p.loc.file.clone(),
                            line: p.loc.line,
                            key: p.name.clone(),
                            value: v.raw.clone(),
                            ty: p.ty.clone(),
                        });
                    }
                }
                walk(&d.body, &me, templates, out);
            }
            Stmt::Enable(e) => {
                let me = join(prefix, &e.name);
                for (k, v) in &e.args {
                    out.push(Param {
                        kind: ParamKind::Argument,
                        label: format!("{me}.{k}"),
                        file: e.loc.file.clone(),
                        line: e.loc.line,
                        key: k.clone(),
                        value: v.raw.clone(),
                        ty: arg_type(templates, prefix, &e.template.join("."), k),
                    });
                }
            }
            Stmt::Pool { .. } | Stmt::Variant { .. } => {}
        }
    }
}

/// 値を書き換えて、ファイルに書く。
pub fn set(root: &Path, p: &Param, new_value: &str) -> Result<(), String> {
    let new_value = new_value.trim();
    if new_value.contains('\n') {
        return Err("the value must be on one line".into());
    }
    if p.kind == ParamKind::Argument && new_value.chars().any(char::is_whitespace) {
        return Err("Enable arguments cannot contain spaces".into());
    }
    // 参照を含まない値は、書き込む前に型を確かめる(間違った値を Flowfile に残さない)。
    if !new_value.contains("${") {
        p.ty.check(new_value)
            .map_err(|why| format!("{} must be {}: {why}", p.label, p.ty))?;
    }
    let path = root.join(&p.file);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", p.file))?;
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let idx = p
        .line
        .checked_sub(1)
        .filter(|&i| i < lines.len())
        .ok_or_else(stale)?;
    let line = &lines[idx];
    let updated = match p.kind {
        ParamKind::Variable | ParamKind::Default => replace_assignment(line, &p.key, new_value),
        ParamKind::Argument => replace_argument(line, &p.key, new_value),
    }
    .ok_or_else(stale)?;
    lines[idx] = updated;
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    std::fs::write(&path, out).map_err(|e| format!("cannot write {}: {e}", p.file))
}

fn stale() -> String {
    "the Flowfile changed; reload the list".into()
}

/// `  name = old  # comment` の old を置き換える。
fn replace_assignment(line: &str, key: &str, new_value: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once('=')?;
    let name = lhs.split_once(':').map_or(lhs, |(n, _)| n);
    if name.trim() != key {
        return None;
    }
    let comment = comment_of(rhs);
    let mut s = format!("{} = {new_value}", lhs.trim_end());
    if let Some(c) = comment {
        s.push_str("  ");
        s.push_str(c);
    }
    Some(s)
}

/// `Enable t key=old As n` の key=old を置き換える(他の部分はそのまま)。
fn replace_argument(line: &str, key: &str, new_value: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let mut found = false;
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let ws_len = rest.len() - rest.trim_start().len();
        out.push_str(&rest[..ws_len]);
        rest = &rest[ws_len..];
        let word_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..word_len];
        if !found && word.starts_with(&prefix) {
            out.push_str(&prefix);
            out.push_str(new_value);
            found = true;
        } else {
            out.push_str(word);
        }
        rest = &rest[word_len..];
    }
    (found && line.trim_start().starts_with("Enable")).then_some(out)
}

/// 行内コメント(空白の直後の `#` 以降)。
fn comment_of(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    (0..b.len())
        .find(|&i| b[i] == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()))
        .map(|i| &s[i..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_and_sets_values() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("lib")).unwrap();
        std::fs::write(
            root.join("Flowfile"),
            "\
Namespace chip:
    freq: Int(100..1000) = 500   # MHz
    Namespace tools:
        Source lib/t.flow
    Enable tools.synth module=alu effort=low As alu
",
        )
        .unwrap();
        std::fs::write(
            root.join("lib/t.flow"),
            "Template synth\n    Param\n        module: Str\n        effort: Enum(low, medium, high) = medium\n    Run\n        x ${module}\n",
        )
        .unwrap();
        let ps = collect(root).unwrap();
        let labels: Vec<&str> = ps.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "chip.freq",
                "chip.tools.synth.effort",
                "chip.alu.module",
                "chip.alu.effort"
            ]
        );
        assert_eq!(ps[1].file, "lib/t.flow");

        set(root, &ps[0], "600").unwrap();
        set(root, &ps[1], "high").unwrap();
        set(root, &ps[3], "${chip.freq}").unwrap();
        // 型に合わない値は書き込まない(Enable の引数は、Template の Param の型で確かめる)。
        let e = set(root, &ps[0], "fast").unwrap_err();
        assert!(e.contains("chip.freq must be Int(100..1000)"), "{e}");
        assert!(set(root, &ps[0], "5000").is_err());
        assert!(
            set(root, &ps[3], "max")
                .unwrap_err()
                .contains("not one of low, medium, high")
        );
        assert_eq!(ps[3].ty.to_string(), "Enum(low, medium, high)");
        let flow = std::fs::read_to_string(root.join("Flowfile")).unwrap();
        assert!(
            flow.contains("    freq: Int(100..1000) = 600  # MHz\n"),
            "{flow}"
        );
        assert!(
            flow.contains("    Enable tools.synth module=alu effort=${chip.freq} As alu\n"),
            "{flow}"
        );
        let lib = std::fs::read_to_string(root.join("lib/t.flow")).unwrap();
        assert!(
            lib.contains("        effort: Enum(low, medium, high) = high\n"),
            "{lib}"
        );

        assert!(set(root, &ps[2], "a b").is_err());
        // 行がずれていたら書き換えない。
        let mut moved = ps[0].clone();
        moved.line = 3;
        assert!(set(root, &moved, "1").is_err());
    }
}
