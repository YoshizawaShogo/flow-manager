//! Flowfile の整形(`fm fmt`)。
//!
//! - 字下げを 1 段 4 空白にそろえる(Run の中身は相対的な字下げを保つ)
//! - `name = value` の `=` の前後を 1 空白に、行内コメントの前を 2 空白にする
//! - 予約語の後の空白を 1 つにする
//! - 連続する空行を 1 行にし、末尾の空白と余分な空行を取り除く
//! - ターゲットの中のブロックを推奨順(Param → Input → Output → Env → Run)に並べ替える
//!
//! コメントは直後の文に付いているものとして、一緒に動かす。

use crate::parse::{BlockKind, DefKind};
use crate::value::is_keyword_shaped;

#[derive(Debug, Clone)]
struct Node {
    /// 直前のコメントと空行(空行は空文字列)。
    lead: Vec<String>,
    header: String,
    /// Run ブロックの中身(共通の字下げを除いたもの)。
    raw: Option<Vec<String>>,
    children: Vec<Node>,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_trivia(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with('#')
}

/// `name : type` を `name: type` にそろえる(型の中の空白は `Ty` の書き方に従う)。
fn typed_lhs(lhs: &str) -> String {
    match crate::types::split_typed(lhs) {
        Some((name, ty)) => match crate::types::Ty::parse(ty) {
            Ok(t) => format!("{name}: {t}"),
            Err(_) => format!("{name}: {ty}"),
        },
        None => lhs.trim().to_string(),
    }
}

/// 整形する。字下げが壊れているなど、構造が読めないときは `Err`。
pub fn format(text: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    if let Some((i, _)) = lines
        .iter()
        .enumerate()
        .find(|(_, l)| l[..l.len() - l.trim_start().len()].contains('\t'))
    {
        return Err(format!(
            "line {}: tabs cannot be used for indentation",
            i + 1
        ));
    }
    let mut pos = 0;
    let (nodes, trailing) = parse_level(&lines, &mut pos, None)?;
    let mut out = Vec::new();
    render(&nodes, 0, &mut out);
    for t in trailing {
        push_trivia(&mut out, &t, 0);
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    while out.first().is_some_and(String::is_empty) {
        out.remove(0);
    }
    let mut s = out.join("\n");
    s.push('\n');
    Ok(s)
}

/// 字下げが `parent` より深い一続きの文を読む。戻り値は (文, ファイル末尾のコメント)。
/// コメントは直後の文に付ける。ブロックが終わったら、読みかけのコメントの先頭まで戻り、
/// 外側の文のコメントとして読み直させる。
fn parse_level(
    lines: &[&str],
    pos: &mut usize,
    parent: Option<usize>,
) -> Result<(Vec<Node>, Vec<String>), String> {
    let mut nodes = Vec::new();
    let mut lead: Vec<String> = Vec::new();
    let mut lead_start = *pos;
    let mut block_indent = None;
    while *pos < lines.len() {
        let line = lines[*pos];
        if is_trivia(line) {
            if lead.is_empty() {
                lead_start = *pos;
            }
            lead.push(line.trim().to_string());
            *pos += 1;
            continue;
        }
        let ind = indent(line);
        let bi = *block_indent.get_or_insert(ind);
        if parent.is_some_and(|p| ind <= p) || ind < bi {
            if !lead.is_empty() {
                *pos = lead_start;
            }
            return Ok((nodes, Vec::new()));
        }
        if ind > bi {
            return Err(format!("line {}: unexpected indentation", *pos + 1));
        }
        let header = line.trim().to_string();
        *pos += 1;
        let mut node = Node {
            lead: std::mem::take(&mut lead),
            header,
            raw: None,
            children: Vec::new(),
        };
        if node.header == "Run" {
            let start = *pos;
            let mut end = start;
            while *pos < lines.len() {
                let l = lines[*pos];
                if !l.trim().is_empty() && indent(l) <= ind {
                    break;
                }
                *pos += 1;
                if !l.trim().is_empty() {
                    end = *pos;
                }
            }
            *pos = end;
            let body = &lines[start..end];
            let strip = body
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| indent(l))
                .min()
                .unwrap_or(0);
            node.raw = Some(
                body.iter()
                    .map(|l| l.get(strip..).unwrap_or("").trim_end().to_string())
                    .collect(),
            );
        } else {
            node.children = parse_level(lines, pos, Some(ind))?.0;
        }
        nodes.push(node);
    }
    if parent.is_some() && !lead.is_empty() {
        // ファイル末尾のコメントは最上位に任せる。
        *pos = lead_start;
        return Ok((nodes, Vec::new()));
    }
    Ok((nodes, lead))
}

fn push_trivia(out: &mut Vec<String>, t: &str, level: usize) {
    if t.is_empty() {
        if !out.last().is_some_and(String::is_empty) {
            out.push(String::new());
        }
    } else {
        out.push(format!("{}{t}", "    ".repeat(level)));
    }
}

fn block_rank(n: &Node) -> Option<BlockKind> {
    BlockKind::from_keyword(&n.header)
}

fn render(nodes: &[Node], level: usize, out: &mut Vec<String>) {
    let pad = "    ".repeat(level);
    for n in nodes {
        for t in &n.lead {
            push_trivia(out, t, level);
        }
        out.push(format!("{pad}{}", normalize(&n.header)));
        if let Some(raw) = &n.raw {
            for l in raw {
                if l.is_empty() {
                    out.push(String::new());
                } else {
                    out.push(format!("{pad}    {l}"));
                }
            }
        }
        let first = n.header.split_whitespace().next().unwrap_or_default();
        if DefKind::from_keyword(first).is_some() {
            // ブロックだけを推奨順に並べ替え、それ以外(変数・入れ子など)の位置は保つ。
            let mut children = n.children.clone();
            let slots: Vec<usize> = children
                .iter()
                .enumerate()
                .filter(|(_, c)| block_rank(c).is_some())
                .map(|(i, _)| i)
                .collect();
            let mut blocks: Vec<Node> = slots.iter().map(|&i| children[i].clone()).collect();
            blocks.sort_by_key(block_rank);
            for (slot, b) in slots.into_iter().zip(blocks) {
                children[slot] = b;
            }
            render(&children, level + 1, out);
        } else {
            render(&n.children, level + 1, out);
        }
    }
}

/// 1 行を正規化する(行内コメントは値の後ろに 2 空白空けて残す)。
fn normalize(header: &str) -> String {
    let (code, comment) = split_comment(header);
    let first = code.split_whitespace().next().unwrap_or_default();
    let body = if first == "Source" {
        format!("Source {}", code["Source".len()..].trim())
    } else if is_keyword_shaped(first) {
        let mut words: Vec<&str> = code.split_whitespace().collect();
        if first == "Namespace" && words.last() == Some(&":") {
            words.pop();
            let name = words.pop().unwrap_or_default();
            words.push(name);
            format!("{}:", words.join(" "))
        } else if first == "Pool" && code.contains('=') {
            let (l, r) = code.split_once('=').unwrap_or_default();
            format!(
                "{} = {}",
                l.split_whitespace().collect::<Vec<_>>().join(" "),
                r.trim()
            )
        } else {
            words.join(" ")
        }
    } else if let Some((l, r)) = code.split_once('=') {
        let l = typed_lhs(l);
        if r.trim().is_empty() {
            format!("{l} =")
        } else {
            format!("{l} = {}", r.trim())
        }
    } else {
        typed_lhs(code)
    };
    match comment {
        Some(c) => format!("{body}  {c}"),
        None => body,
    }
}

fn split_comment(line: &str) -> (&str, Option<&str>) {
    let b = line.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()) {
            return (line[..i].trim_end(), Some(&line[i..]));
        }
    }
    (line, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSY: &str = "\
cc   =gcc     # compiler


Namespace   chip :
  freq=500
  # synthesis
  Target   synth
        Run
            for f in a b; do
              echo $f
            done
        # where the netlist goes
        Output
            net=out/x.v
        Input
           rtl  =  src/x.v
  Enable synth m=1   As   s1
";

    #[test]
    fn formats_and_reorders() {
        let out = format(MESSY).unwrap();
        let expected = "\
cc = gcc  # compiler

Namespace chip:
    freq = 500
    # synthesis
    Target synth
        Input
            rtl = src/x.v
        # where the netlist goes
        Output
            net = out/x.v
        Run
            for f in a b; do
              echo $f
            done
    Enable synth m=1 As s1
";
        assert_eq!(out, expected);
        // 2 回かけても変わらない。
        assert_eq!(format(&out).unwrap(), out);
    }

    #[test]
    fn rejects_bad_indentation() {
        assert!(format("Target a\n    Run\n        x\n  Output\n").is_err());
        assert!(format("Target a\n\tRun\n").is_err());
    }
}
