//! `fm merge`: ブランチの変更を本体に取り込む依頼と、その確認。

use std::process::ExitCode;

use fm_engine::merge::{self, ChangeKind, Status};
use fm_engine::{Workspace, branch};

use super::Ctx;
use super::util::ago;
use crate::cli::MergeAction;
use crate::info;

pub fn run(ctx: &Ctx<'_>, action: Option<&MergeAction>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    match action {
        None | Some(MergeAction::List) => list(&ws),
        Some(MergeAction::Request { message }) => {
            let b = merge::request(&ws, message)?;
            info!(
                "asked to merge branch {}; the main work directory reviews it with `fm merge show {}`",
                b.name, b.name
            );
            Ok(ExitCode::SUCCESS)
        }
        Some(MergeAction::Show { name }) => show(&ws, name),
        Some(MergeAction::Accept { name, overwrite }) => {
            let m = merge::accept(&ws, name, *overwrite)?;
            info!(
                "merged branch {name}: {} file(s); {} job(s) are up to date without rerunning",
                m.files,
                m.kept.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        Some(MergeAction::Reject { name }) => {
            merge::reject(&ws, name)?;
            info!("declined the merge request of branch {name}");
            Ok(ExitCode::SUCCESS)
        }
    }
}

pub fn status_word(s: Status) -> &'static str {
    match s {
        Status::None => "-",
        Status::Pending => "waiting for review",
        Status::Accepted => "merged",
        Status::Rejected => "declined",
    }
}

fn list(ws: &Workspace) -> anyhow::Result<ExitCode> {
    anyhow::ensure!(
        branch::current(ws).is_none(),
        "list merge requests in the main work directory"
    );
    let now = fm_engine::hash::now_ms();
    let mut any = false;
    for b in branch::list(ws) {
        let Some(r) = merge::read_request(ws, &b.name) else {
            continue;
        };
        any = true;
        let s = merge::status(ws, &b.name);
        println!(
            "{:<16} {:<20} {:<10} {}",
            b.name,
            status_word(s),
            ago(r.created_ms, now),
            r.message
        );
    }
    if !any {
        info!("no merge requests");
    }
    Ok(ExitCode::SUCCESS)
}

fn show(ws: &Workspace, name: &str) -> anyhow::Result<ExitCode> {
    let changes = merge::changes(ws, name)?;
    if let Some(r) = merge::read_request(ws, name) {
        println!("branch {name}: {}", status_word(merge::status(ws, name)));
        if !r.message.is_empty() {
            println!("  {}", r.message);
        }
    }
    if changes.is_empty() {
        info!("nothing to merge: the main work directory already has the branch's files");
        return Ok(ExitCode::SUCCESS);
    }
    for c in &changes {
        let kind = match c.kind {
            ChangeKind::Added => "added",
            ChangeKind::Modified => "changed",
            ChangeKind::Deleted => "deleted",
        };
        let mut notes = Vec::new();
        if c.conflict {
            notes.push("CONFLICT: also changed in main");
        }
        if c.outside_scope {
            notes.push("outside the branch scope");
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join("; "))
        };
        println!("  {kind:<8} {}{notes}", c.path);
    }
    Ok(ExitCode::SUCCESS)
}
