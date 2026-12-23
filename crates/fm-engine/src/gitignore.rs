//! `.gitignore` に書く内容: ジョブが作るもの(中間生成物)と fm の記録。
//!
//! 本当の入力(どのジョブも作らないファイルと Flowfile)だけを Git で管理できるように、宣言された出力を
//! 無視させる。本当の入力が 1 つもないフォルダは、フォルダごとまとめる(宣言していないログなども一緒に
//! 無視できる)。無視されるものを管理したいときは `git add -f` で足せる。

use std::collections::BTreeSet;

use fm_graph::Graph;

use crate::Workspace;

const BEGIN: &str = "# fm begin: files the jobs make (`fm gitignore -w` rewrites this part)";
const END: &str = "# fm end";

/// どのジョブも作らない、ワークディレクトリの中の入力と、記述ファイル。
pub fn sources(ws: &Workspace, graph: &Graph) -> BTreeSet<String> {
    let made: BTreeSet<&str> = graph
        .targets
        .iter()
        .flat_map(|t| t.output_paths())
        .collect();
    graph
        .targets
        .iter()
        .flat_map(|t| crate::state::input_files(ws, t))
        .chain(graph.sources.iter().map(|s| s.path.clone()))
        .filter(|p| !made.contains(p.as_str()) && inside(p))
        .collect()
}

fn inside(p: &str) -> bool {
    !p.starts_with('/') && !p.split('/').any(|s| s == "..")
}

/// 無視するパターン(`/` で始まる、ワークディレクトリからのパス)。
pub fn patterns(ws: &Workspace, graph: &Graph) -> Vec<String> {
    let keep = sources(ws, graph);
    let has_source = |dir: &str| {
        let dir = format!("{dir}/");
        keep.iter().any(|k| k.starts_with(&dir))
    };
    let mut out = BTreeSet::new();
    for p in graph.targets.iter().flat_map(|t| t.output_paths()) {
        let p = p.trim_start_matches("./");
        if !inside(p) {
            continue;
        }
        // 本当の入力を含まない、いちばん外側のフォルダ。
        let whole = p
            .match_indices('/')
            .map(|(i, _)| &p[..i])
            .find(|d| !has_source(d));
        out.insert(match whole {
            Some(d) => format!("/{}/", escape(d)),
            None => format!("/{}", escape(p)),
        });
    }
    let mut v = vec!["/.fm/".to_string()];
    v.extend(out);
    v
}

fn escape(p: &str) -> String {
    let mut s = String::with_capacity(p.len());
    for c in p.chars() {
        if matches!(c, '*' | '?' | '[' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

/// 書き出す部分。
pub fn block(ws: &Workspace, graph: &Graph) -> String {
    format!("{BEGIN}\n{}\n{END}\n", patterns(ws, graph).join("\n"))
}

/// 今の `.gitignore` の、fm の部分だけを差し替える(なければ末尾に足す)。
pub fn merged(old: &str, block: &str) -> String {
    let start = old.find(BEGIN);
    let end = start.and_then(|s| old[s..].find(END).map(|e| s + e + END.len()));
    match (start, end) {
        (Some(s), Some(e)) => {
            let rest = old[e..].strip_prefix('\n').unwrap_or(&old[e..]);
            format!("{}{block}{rest}", &old[..s])
        }
        _ if old.is_empty() => block.to_string(),
        _ if old.ends_with('\n') => format!("{old}\n{block}"),
        _ => format!("{old}\n\n{block}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_what_jobs_make_but_never_a_source() {
        let dir = tempfile::tempdir().unwrap();
        let flow = "Target a\n    Input\n        s = src/a.c\n    Output\n        o = build/obj/a.o\n        g = src/gen.h\n    Run\n        cp ${s} ${o}; cp ${s} ${g}\n\
Target b\n    Input\n        i = build/obj/a.o\n    Output\n        o = report.txt\n    Run\n        cp ${i} ${o}\n";
        std::fs::write(dir.path().join("Flowfile"), flow).unwrap();
        let ws = Workspace::find(dir.path(), None).unwrap();
        let g = crate::compile(&ws)
            .unwrap_or_else(|e| panic!("{e:?}"))
            .graph;
        // build は丸ごと、src は本当の入力があるので、作られるファイルだけ。
        assert_eq!(
            patterns(&ws, &g),
            ["/.fm/", "/build/", "/report.txt", "/src/gen.h"]
        );
    }

    #[test]
    fn rewrites_only_its_own_part() {
        let new = |p: &str| format!("{BEGIN}\n{p}\n{END}\n");
        let first = merged("*.swp", &new("/a"));
        assert_eq!(first, format!("*.swp\n\n{}", new("/a")));
        let with_tail = format!("{first}!/keep\n");
        assert_eq!(
            merged(&with_tail, &new("/b")),
            format!("*.swp\n\n{}!/keep\n", new("/b"))
        );
        assert_eq!(merged("", &new("/a")), new("/a"));
    }
}
