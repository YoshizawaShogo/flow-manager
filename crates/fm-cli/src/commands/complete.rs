//! `fm complete`: 実行時の監視で見つけた、宣言されていない入出力を記述に取り込む。
//!
//! 初回から完璧な記述を求めず、実行してから足りないものを足していく(PDCA)ための機能。
//! AI なしの既定動作では、使われたファイルをそのまま足す。

use std::collections::BTreeMap;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::ExitCode;

use fm_engine::sandbox::{self, Suggestion};

use super::Ctx;
use crate::output::{Style, paint};
use crate::{error, info, warning};

pub fn run(ctx: &Ctx<'_>, yes: bool, dry_run: bool) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let Some(graph) = fm_engine::load_graph(&ws)? else {
        info!("the flow has not been built yet");
        return Ok(ExitCode::SUCCESS);
    };
    if !fm_engine::stale_reasons(&ws, &graph).is_empty() {
        warning!("the flow changed since the last `fm build`; suggestions may be outdated");
    }
    let all = sandbox::read_suggestions(&ws);
    // 既に宣言されたものは除く。
    let mut items: Vec<Suggestion> = Vec::new();
    for mut s in all.clone() {
        let Some(t) = graph.target(&s.target) else {
            continue;
        };
        let declared: Vec<&str> = t.input_paths().chain(t.output_paths()).collect();
        s.reads.retain(|p| !declared.contains(&p.as_str()));
        s.writes.retain(|p| !declared.contains(&p.as_str()));
        if !s.reads.is_empty() || !s.writes.is_empty() {
            items.push(s);
        }
    }
    if items.is_empty() {
        info!("nothing to suggest; every file the jobs used is declared");
        return Ok(ExitCode::SUCCESS);
    }

    let mut out = std::io::stdout().lock();
    for s in &items {
        let t = graph.target(&s.target).expect("target exists");
        let place = match (&t.template, &t.location) {
            (Some(tp), _) => format!("instance of template {tp}"),
            (None, Some(l)) => l.to_string(),
            (None, None) => "?".into(),
        };
        let _ = writeln!(
            out,
            "{}  {}",
            paint(Style::Bold, &s.target),
            paint(Style::Dim, &place)
        );
        for p in &s.reads {
            let _ = writeln!(out, "  {} Input   {p}", paint(Style::Green, "+"));
        }
        for p in &s.writes {
            let _ = writeln!(out, "  {} Output  {p}", paint(Style::Green, "+"));
        }
    }
    drop(out);
    if dry_run {
        return Ok(ExitCode::SUCCESS);
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            error!("not editing the Flowfile without confirmation; pass -y/--yes");
            return Ok(ExitCode::FAILURE);
        }
        eprint!("Add them to the Flowfile? [Y/n] ");
        let _ = std::io::stderr().flush();
        let mut a = String::new();
        std::io::stdin().lock().read_line(&mut a)?;
        let a = a.trim().to_ascii_lowercase();
        if !(a.is_empty() || a == "y" || a == "yes") {
            info!("cancelled");
            return Ok(ExitCode::FAILURE);
        }
    }

    // ファイルごとに、下の行から順に書き換える(上の行番号がずれないように)。
    let mut by_file: BTreeMap<String, Vec<(usize, &Suggestion)>> = BTreeMap::new();
    let mut applied = Vec::new();
    for s in &items {
        let t = graph.target(&s.target).expect("target exists");
        match (&t.template, &t.location) {
            (None, Some(l)) => {
                by_file.entry(l.file.clone()).or_default().push((l.line, s));
            }
            (Some(tp), _) => warning!(
                "{} is an instance of template {tp}; add the files to the template by hand \
                 (they may depend on its parameters)",
                s.target
            ),
            (None, None) => warning!("cannot find where {} is defined", s.target),
        }
    }
    for (file, mut edits) in by_file {
        edits.sort_by_key(|(line, _)| std::cmp::Reverse(*line));
        let path = ws.root.join(&file);
        let mut text = std::fs::read_to_string(&path)?;
        for (line, s) in edits {
            let mut taken: Vec<String> = graph
                .symbols
                .iter()
                .filter_map(|sym| sym.name.strip_prefix(&format!("{}.", s.target)))
                .filter(|n| !n.contains('.'))
                .map(String::from)
                .collect();
            let mut named = |paths: &[String]| -> Vec<(String, String)> {
                paths
                    .iter()
                    .map(|p| {
                        let n = fm_lang::edit::name_for_path(p, &taken);
                        taken.push(n.clone());
                        (n, p.clone())
                    })
                    .collect()
            };
            let outputs = named(&s.writes);
            let inputs = named(&s.reads);
            if !outputs.is_empty() {
                text = fm_lang::edit::add_to_block(&text, line, "Output", &outputs)
                    .map_err(|e| anyhow::anyhow!("{file}:{line}: {e}"))?;
            }
            if !inputs.is_empty() {
                text = fm_lang::edit::add_to_block(&text, line, "Input", &inputs)
                    .map_err(|e| anyhow::anyhow!("{file}:{line}: {e}"))?;
            }
            applied.push(s.target.clone());
        }
        std::fs::write(&path, text)?;
        info!("updated {file}");
    }
    let remaining: Vec<Suggestion> = all
        .into_iter()
        .filter(|s| !applied.contains(&s.target))
        .collect();
    sandbox::write_suggestions(&ws, &remaining)?;
    if !applied.is_empty() {
        info!("run `fm build` to apply the changes");
    }
    Ok(ExitCode::SUCCESS)
}
