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
            info!("{}", summary(name, &m));
            Ok(build_result(&m))
        }
        Some(MergeAction::From {
            source,
            only,
            dry_run: true,
            ..
        }) => {
            print_changes(&merge::incoming(&ws, source, only)?, source);
            Ok(ExitCode::SUCCESS)
        }
        Some(MergeAction::From {
            source,
            only,
            overwrite,
            keep_mine,
            ..
        }) => {
            let on = match (overwrite, keep_mine) {
                (true, _) => merge::OnConflict::Theirs,
                (_, true) => merge::OnConflict::Mine,
                _ => merge::OnConflict::Refuse,
            };
            let m = merge::pull(&ws, source, only, on)?;
            info!("{}", summary(source, &m));
            Ok(build_result(&m))
        }
        Some(MergeAction::Reject { name }) => {
            merge::reject(&ws, name)?;
            info!("declined the merge request of branch {name}");
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// 取り込んだ結果の 1 行の説明(TUI でも使う)。
pub fn summary(from: &str, m: &merge::Merged) -> String {
    let mut s = format!("merged {} file(s) from {from}", m.files);
    if !m.kept.is_empty() {
        s.push_str(&format!(
            "; {} job(s) keep the results made there",
            m.kept.len()
        ));
    }
    if !m.mine.is_empty() {
        s.push_str(&format!("; kept this side's {}", m.mine.join(", ")));
    }
    if !m.added_scope.is_empty() {
        s.push_str(&format!("; {} can now run here", m.added_scope.join(", ")));
    }
    s
}

fn build_result(m: &merge::Merged) -> ExitCode {
    match &m.build_error {
        Some(e) => {
            crate::error!("the files were merged, but `fm build` failed: {e}");
            ExitCode::FAILURE
        }
        None => ExitCode::SUCCESS,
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
    print_changes(&changes, name);
    Ok(ExitCode::SUCCESS)
}

fn print_changes(changes: &[merge::Change], from: &str) {
    if changes.is_empty() {
        info!("nothing to merge from {from}: its changes are already here");
        return;
    }
    for c in changes {
        let kind = match c.kind {
            ChangeKind::Added => "added",
            ChangeKind::Modified => "changed",
            ChangeKind::Deleted => "deleted",
        };
        let mut notes = Vec::new();
        if c.conflict {
            notes.push("CONFLICT: both sides changed it");
        }
        if c.rebuilt {
            notes.push("made on both sides; this side's is kept and rebuilt if needed");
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
}
