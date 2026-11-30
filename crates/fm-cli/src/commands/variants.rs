//! `fm variants`: Flowfile に書かれた条件(バリアント)と、それぞれの最新の実行結果。

use std::io::Write as _;
use std::process::ExitCode;

use fm_engine::{Workspace, history};

use super::util::{ago, duration};
use super::{Ctx, report_diags};
use crate::info;
use crate::output::{Style, paint};

pub fn run(ctx: &Ctx<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let root = ws.root.clone();
    let loader = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
    let mut parser = fm_lang::parse::Parser::new(&loader);
    let stmts = match parser.parse_root(fm_engine::FLOWFILE) {
        Ok(s) => s,
        Err(d) => {
            report_diags(&[d]);
            return Ok(ExitCode::FAILURE);
        }
    };
    let names = fm_lang::variants(&stmts);
    if names.is_empty() {
        info!("no variants; define one with 'Variant <name>' in the Flowfile");
    }
    let now = fm_engine::hash::now_ms();
    let mut out = std::io::stdout().lock();
    let rows = std::iter::once(None).chain(names.into_iter().map(Some));
    for v in rows {
        let w = Workspace {
            root: ws.root.clone(),
            variant: v.clone(),
        };
        let label = v.clone().unwrap_or_else(|| "(default)".into());
        let last = history::runs(&w)
            .into_iter()
            .find_map(|(_, p)| history::read_summary(&p));
        let detail = match last {
            Some(s) => format!(
                "{}  {}  {} ran, {} failed  {}",
                if s.ok {
                    paint(Style::Green, "ok    ")
                } else {
                    paint(Style::Red, "failed")
                },
                duration(s.finished_ms.saturating_sub(s.started_ms)),
                s.counts.ok + s.counts.failed,
                s.counts.failed,
                paint(Style::Dim, &ago(s.finished_ms, now))
            ),
            None => paint(Style::Dim, "never run"),
        };
        let _ = writeln!(out, "  {label:<20} {detail}");
    }
    Ok(ExitCode::SUCCESS)
}
