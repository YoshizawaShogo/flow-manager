//! `fm gitignore`: ジョブが作るものを Git で無視する設定を出す。

use std::process::ExitCode;

use fm_engine::gitignore;

use super::{Ctx, report_diags};
use crate::info;

pub fn run(ctx: &Ctx<'_>, write: bool) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    // ブランチの中でも、隠れているジョブの分まで含める。
    let graph = match fm_lang::build(&ws.root, ws.variant.as_deref()) {
        Ok(out) => out.graph,
        Err(diags) => {
            report_diags(&diags);
            return Ok(ExitCode::FAILURE);
        }
    };
    let block = gitignore::block(&ws, &graph);
    if !write {
        print!("{block}");
        return Ok(ExitCode::SUCCESS);
    }
    let path = ws.root.join(".gitignore");
    let old = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let new = gitignore::merged(&old, &block);
    if new == old {
        info!(".gitignore is up to date");
    } else {
        std::fs::write(&path, new)?;
        info!("wrote .gitignore; add an ignored file anyway with `git add -f FILE`");
    }
    Ok(ExitCode::SUCCESS)
}
