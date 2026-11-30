//! ファイル一覧(`FileList` 型の入力)から、入力として扱うファイルを抜き出す。
//!
//! EDA のファイル一覧(`.f` など)は、パスだけでなくオプションも混ざった、決まった書式のない
//! テキストのことが多い。厳密には読まず、次の規則で「パスらしいもの」を拾う(拾い漏れても、
//! 一覧ファイル自体は入力なので、一覧を書き換えれば再実行される)。
//!
//! - 空白で区切った語のうち、実在する普通のファイルだけを入力にする(ディレクトリは対象外)
//! - `+incdir+x` や `-vfoo.v` のような前置きは外してから見る
//! - `-f other.f` / `-F other.f` は、その一覧の中も同じように読む(8 段まで)
//! - `//` と、`#` で始まる語から後ろは、その行のコメントとして飛ばす
//! - `$NAME` と `${NAME}` は環境変数で展開する
//! - 相対パスは、一覧ファイルのある場所、なければワークディレクトリから探す
//!
//! 返すパスは、ワークディレクトリの中ならそこからの相対、外なら絶対パス。

use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::workspace::Workspace;

const MAX_DEPTH: usize = 8;

/// `list`(ワークディレクトリからの相対か絶対パス)に書かれた、入力にするファイル。
pub fn extract(ws: &Workspace, list: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut seen = HashSet::new();
    walk(ws, list, 0, &mut seen, &mut out);
    out.remove(list);
    out.into_iter().collect()
}

fn walk(
    ws: &Workspace,
    list: &str,
    depth: usize,
    seen: &mut HashSet<String>,
    out: &mut BTreeSet<String>,
) {
    if depth > MAX_DEPTH || !seen.insert(list.to_string()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(ws.view(list)) else {
        return;
    };
    let base = Path::new(list)
        .parent()
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let mut words = Vec::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("");
        for w in line.split_whitespace() {
            if w.starts_with('#') {
                break;
            }
            words.push(expand_env(w));
        }
    }
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        if w == "-f" || w == "-F" {
            if let Some(p) = words.get(i + 1).and_then(|n| resolve(ws, &base, n)) {
                out.insert(p.clone());
                walk(ws, &p, depth + 1, seen, out);
            }
            i += 2;
            continue;
        }
        if let Some(p) = candidates(w).iter().find_map(|c| resolve(ws, &base, c)) {
            out.insert(p);
        }
        i += 1;
    }
}

/// 語から考えられるパス: そのまま、`+word+` の後ろ、`-X` の後ろ。
fn candidates(w: &str) -> Vec<String> {
    let mut out = vec![w.to_string()];
    if w.starts_with('+')
        && let Some(last) = w.rsplit('+').find(|s| !s.is_empty())
    {
        out.push(last.to_string());
    }
    if w.starts_with('-') && w.len() > 2 {
        out.push(w[2..].trim_start_matches('=').to_string());
    }
    out
}

/// 実在する普通のファイルなら、返す形のパス(ワークディレクトリの中は相対、外は絶対)。
fn resolve(ws: &Workspace, base: &Path, cand: &str) -> Option<String> {
    if cand.is_empty() {
        return None;
    }
    let tries: Vec<PathBuf> = if cand.starts_with('/') {
        vec![PathBuf::from(cand)]
    } else {
        vec![
            ws.abs(&base.to_string_lossy()).join(cand),
            ws.root.join(cand),
        ]
    };
    for t in tries {
        let t = clean(&t);
        let shown = match t.strip_prefix(&ws.root) {
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => t.to_string_lossy().into_owned(),
        };
        if ws.view(&shown).is_file() {
            return Some(shown);
        }
    }
    None
}

/// `.` と `..` を取り除く(シンボリックリンクはたどらない)。
fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `$NAME` と `${NAME}` を環境変数で展開する(なければそのまま残す)。
fn expand_env(w: &str) -> String {
    let mut out = String::new();
    let mut rest = w;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, consumed) = if let Some(inner) = after.strip_prefix('{') {
            match inner.find('}') {
                Some(end) => (&inner[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => {
                out.push_str(&v);
                rest = &after[consumed..];
            }
            _ => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_paths_out_of_a_loose_file_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let w = |p: &str, t: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("Flowfile", "");
        w("rtl/top.v", "");
        w("rtl/alu.v", "");
        w("rtl/inc/defs.vh", "");
        w("lib/cells.v", "");
        w(
            "rtl/chip.f",
            "// the chip\n\
             top.v  +incdir+inc\n\
             -v ../lib/cells.v   # library\n\
             +define+WIDTH=8 -timescale 1ns/1ps\n\
             -f sub.f\n\
             missing.v\n",
        );
        w("rtl/sub.f", "alu.v\ninc/defs.vh\n-f chip.f\n");
        let ws = Workspace {
            root: root.clone(),
            variant: None,
        };
        assert_eq!(
            extract(&ws, "rtl/chip.f"),
            [
                "lib/cells.v",
                "rtl/alu.v",
                "rtl/inc/defs.vh",
                "rtl/sub.f",
                "rtl/top.v"
            ]
        );
        assert_eq!(candidates("+incdir+inc"), ["+incdir+inc", "inc"]);
        assert_eq!(candidates("-vfoo.v"), ["-vfoo.v", "foo.v"]);
        assert_eq!(expand_env("$FM_SURELY_UNSET_42/x"), "$FM_SURELY_UNSET_42/x");
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_env("${HOME}/a"), format!("{home}/a"));
    }
}
