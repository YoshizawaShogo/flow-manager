//! `fm log`: ジョブのログを表示する。

use std::process::ExitCode;

use fm_engine::history;

use super::Ctx;
use crate::{error, info};

pub fn run(ctx: &Ctx<'_>, target: &str, run_id: Option<&str>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    for (id, path) in history::runs(&ws) {
        if run_id.is_some_and(|r| r != id) {
            continue;
        }
        let log = path.join("logs").join(format!("{target}.log"));
        if let Ok(text) = std::fs::read_to_string(&log) {
            let job = history::read_jobs(&path)
                .into_iter()
                .find(|j| j.name == target);
            match job {
                Some(j) => info!(
                    "{target} in run {id}: {}{}",
                    super::util::status_word(j.status),
                    j.reason.map(|r| format!(" ({r})")).unwrap_or_default()
                ),
                None => info!("{target} in run {id}"),
            }
            print!("{text}");
            return Ok(ExitCode::SUCCESS);
        }
    }
    match run_id {
        Some(r) => error!("no log for '{target}' in run {r}"),
        None => error!("no log for '{target}'; it has not run yet"),
    }
    Ok(ExitCode::FAILURE)
}
