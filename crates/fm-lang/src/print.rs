//! 構文木を Flowfile の書式に戻す。ManagedTarget の候補を中間表現に保存するときに使う。

use crate::parse::{BlockKind, Def, Stmt};

/// `def` を字下げ `indent` で書き出す。
pub fn print_def(def: &Def, indent: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(indent);
    let p1 = " ".repeat(indent + 4);
    let p2 = " ".repeat(indent + 8);
    out.push(format!("{pad}{} {}", def.kind.keyword(), def.name));
    if def.block_loc(BlockKind::Param).is_some() {
        out.push(format!("{p1}Param"));
        for p in &def.params {
            match &p.default {
                Some(d) => out.push(format!("{p2}{} = {}", p.name, d.raw)),
                None => out.push(format!("{p2}{}", p.name)),
            }
        }
    }
    for (kind, items) in [
        (BlockKind::Input, &def.inputs),
        (BlockKind::Output, &def.outputs),
        (BlockKind::Env, &def.env),
    ] {
        if def.block_loc(kind).is_some() {
            out.push(format!("{p1}{}", kind.keyword()));
            for a in items {
                out.push(format!("{p2}{} = {}", a.name, a.value.raw));
            }
        }
    }
    if let Some(n) = def.priority {
        out.push(format!("{p1}Priority {n}"));
    }
    if let Some((p, _)) = &def.pool {
        out.push(format!("{p1}Pool {p}"));
    }
    if def.interactive {
        out.push(format!("{p1}Interactive"));
    }
    for st in &def.body {
        match st {
            Stmt::Var(a) => out.push(format!("{p1}{} = {}", a.name, a.value.raw)),
            Stmt::Def(d) => print_def(d, indent + 4, out),
            Stmt::Enable(e) => {
                let mut line = format!("{p1}Enable {}", e.template.join("."));
                for (k, v) in &e.args {
                    line.push_str(&format!(" {k}={}", v.raw));
                }
                line.push_str(&format!(" As {}", e.name));
                out.push(line);
            }
            Stmt::Namespace { .. } | Stmt::Pool { .. } | Stmt::Variant { .. } => {}
        }
    }
    if def.block_loc(BlockKind::Run).is_some() {
        out.push(format!("{p1}Run"));
        for v in &def.run {
            if v.raw.is_empty() {
                out.push(String::new());
            } else {
                out.push(format!("{p2}{}", v.raw));
            }
        }
    }
}
