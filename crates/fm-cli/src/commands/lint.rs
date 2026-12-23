//! `fm lint` と `fm fmt`。

use std::collections::HashMap;
use std::process::ExitCode;

use super::{Ctx, report_diags};
use crate::{error, info};

/// Flowfile を評価して、エラー・警告・書き方の指摘を表示する(中間表現は書かない)。
pub fn lint(ctx: &Ctx<'_>, strict: bool) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    match fm_lang::build(&ws.root, ws.variant.as_deref()) {
        Ok(out) => {
            let mut all = out.warnings;
            all.extend(out.lints);
            for m in fm_engine::check::missing_inputs(&ws, &out.graph) {
                let at = out.graph.target(&m.jobs[0]);
                let at = at.and_then(|t| t.location.as_ref());
                let loc = at.map(|l| fm_lang::Loc::new(l.file.clone(), l.line));
                all.push(fm_lang::Diag::warning(loc.as_ref(), m.to_string()));
            }
            report_diags(&all);
            if all.is_empty() {
                info!("no problems found ({} target(s))", out.graph.targets.len());
                Ok(ExitCode::SUCCESS)
            } else {
                info!("{} warning(s)", all.len());
                Ok(if strict {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                })
            }
        }
        Err(diags) => {
            report_diags(&diags);
            let errors = diags
                .iter()
                .filter(|d| d.severity == fm_lang::Severity::Error)
                .count();
            error!("{errors} error(s)");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Flowfile と、そこから Source しているファイルを整形する。
pub fn fmt(ctx: &Ctx<'_>, check: bool) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let root = ws.root.clone();
    let loader = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
    let mut parser = fm_lang::parse::Parser::new(&loader);
    if let Err(d) = parser.parse_root(fm_engine::FLOWFILE) {
        report_diags(&[d]);
        error!("fix the errors before formatting");
        return Ok(ExitCode::FAILURE);
    }
    let mut changed = Vec::new();
    let mut results: HashMap<String, String> = HashMap::new();
    for (path, text) in &parser.sources {
        match fm_lang::format::format(text) {
            Ok(f) if &f != text => {
                changed.push(path.clone());
                results.insert(path.clone(), f);
            }
            Ok(_) => {}
            Err(e) => {
                error!("{path}: {e}");
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    if check {
        for p in &changed {
            error!("{p} is not formatted");
        }
        return Ok(if changed.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    for p in &changed {
        std::fs::write(ws.root.join(p), &results[p])?;
        info!("formatted {p}");
    }
    if changed.is_empty() {
        info!("already formatted");
    }
    Ok(ExitCode::SUCCESS)
}
