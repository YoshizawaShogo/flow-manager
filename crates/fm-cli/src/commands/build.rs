//! `fm build`: Flowfile を評価して中間表現(`.fm/graph`)を書き出す。

use std::process::ExitCode;

use super::{Ctx, report_diags};
use crate::info;

pub fn run(ctx: &Ctx<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    match fm_engine::compile(&ws) {
        Ok(c) => {
            report_diags(&c.warnings);
            info!(
                "compiled {} target(s) into {}",
                c.graph.targets.len(),
                relative(&ws, &ws.graph_path())
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(diags) => {
            report_diags(&diags);
            Ok(ExitCode::FAILURE)
        }
    }
}

/// ワークディレクトリからの相対パスで表示する。
pub fn relative(ws: &fm_engine::Workspace, p: &std::path::Path) -> String {
    p.strip_prefix(&ws.root).unwrap_or(p).display().to_string()
}
