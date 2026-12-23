//! `fm branch` と `fm switch`: フローの一部を切り出して開発するブランチ。

use std::os::unix::process::CommandExt as _;
use std::process::ExitCode;

use fm_engine::branch;

use super::Ctx;
use super::util::ago;
use crate::cli::BranchAction;
use crate::{info, warning};

pub fn run(ctx: &Ctx<'_>, action: Option<&BranchAction>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    match action {
        None | Some(BranchAction::List) => list(&ws),
        Some(BranchAction::Create { name, scope }) => create(&ws, name, scope),
        Some(BranchAction::Copy { from, name }) => {
            let main = fm_engine::Workspace {
                root: branch::main_root(&ws),
                variant: None,
            };
            branch::copy(&main, from, name)?;
            info!("copied {from} to branch {name}; enter it with `fm switch {name}`");
            Ok(ExitCode::SUCCESS)
        }
        Some(BranchAction::Rename { from, to }) => {
            let main = fm_engine::Workspace {
                root: branch::main_root(&ws),
                variant: None,
            };
            branch::rename(&main, from, to)?;
            crate::tui::renamed(&ws, from, to);
            info!("renamed branch {from} to {to}");
            Ok(ExitCode::SUCCESS)
        }
        Some(BranchAction::Delete { name }) => delete(&ws, name),
    }
}

fn list(ws: &fm_engine::Workspace) -> anyhow::Result<ExitCode> {
    if let Some(b) = branch::current(ws) {
        info!(
            "you are in branch {} (scope: {}); `fm switch NAME` or `fm switch main` to go elsewhere",
            b.name,
            b.scope_text()
        );
    }
    let mut all = branch::list(ws);
    if all.is_empty() {
        info!("no branches; make one with `fm branch create NAME SCOPE...`");
        return Ok(ExitCode::SUCCESS);
    }
    let now = fm_engine::hash::now_ms();
    let w = all.iter().map(|b| b.name.len()).max().unwrap_or(4).max(4);
    let who = fm_engine::who::all(ws);
    let main = fm_engine::Workspace {
        root: branch::main_root(ws),
        variant: None,
    };
    let health: std::collections::HashMap<String, _> = all
        .iter()
        .filter_map(|b| {
            let h = fm_engine::health::health(&fm_engine::merge::place(&main, &b.name));
            Some((b.name.clone(), h.ok()?))
        })
        .collect();
    let updated = |b: &branch::BranchMeta| {
        let h = health.get(&b.name);
        h.map_or(b.created_ms, |h| h.updated_ms(b.created_ms))
    };
    // 更新の新しい順。
    all.sort_by_key(|b| std::cmp::Reverse(updated(b)));
    let can = |n: &str| who.get(n).map(|w| w.short()).unwrap_or_default();
    let o = all
        .iter()
        .map(|b| can(&b.name).len())
        .max()
        .unwrap_or(0)
        .max(9);
    println!(
        "{:<w$}  {:<o$}  {:<10}  {:<10}  scope",
        "name", "can write", "updated", "state"
    );
    for b in all {
        println!(
            "{:<w$}  {:<o$}  {:<10}  {:<10}  {}",
            b.name,
            can(&b.name),
            ago(updated(&b), now),
            health.get(&b.name).map_or("?".into(), |h| h.word()),
            b.scope_text()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn create(ws: &fm_engine::Workspace, name: &str, scope: &[String]) -> anyhow::Result<ExitCode> {
    let graph = match fm_engine::load_or_compile(ws) {
        Ok((g, _)) => g,
        Err(diags) => {
            super::report_diags(&diags);
            return Ok(ExitCode::FAILURE);
        }
    };
    let state = fm_engine::StateDb::open(&ws.state_dir())?;
    let meta = branch::create(ws, &graph, &state, name, scope)?;
    info!(
        "made branch {name}: copied {} file(s); {} target(s) run in it, the rest keep their results",
        meta.base.len(),
        meta.targets.len()
    );
    if !meta.added.is_empty() {
        info!(
            "added {} to the scope: the branch needs their results, which are not built yet",
            meta.added.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    info!("only the scope and what it depends on are visible in the branch");
    info!("enter it with `fm switch {name}` or `fm tui --branch {name}`");
    Ok(ExitCode::SUCCESS)
}

fn delete(ws: &fm_engine::Workspace, name: &str) -> anyhow::Result<ExitCode> {
    anyhow::ensure!(
        branch::current(ws).is_none(),
        "delete branches from the main work directory"
    );
    let dir = branch::branch_dir(ws, name);
    anyhow::ensure!(branch::read_meta(&dir).is_some(), "no branch named {name}");
    std::fs::remove_dir_all(&dir)
        .map_err(|e| anyhow::anyhow!("cannot delete branch {name}: {e}"))?;
    info!("deleted branch {name}");
    Ok(ExitCode::SUCCESS)
}

/// ブランチに入って、シェル(か `command`)を動かす。`fm_args` なら `command` は fm の引数。
pub fn switch(
    ctx: &Ctx<'_>,
    name: &str,
    command: &[String],
    fm_args: bool,
) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let here = branch::current(&ws);
    // 入る先: 本体なら "-"。
    let dir = if name == "main" {
        if here.is_none() && !fm_args {
            info!("this is the main work directory");
            return Ok(ExitCode::SUCCESS);
        }
        "-".into()
    } else {
        if branch::read_meta(&branch::branch_dir(&ws, name)).is_none() {
            anyhow::bail!("no branch named {name}; see `fm branch`");
        }
        // 今見えている場所のパス(ブランチの中なら .fm/main の下)。
        branch::branch_dir(&ws, name).to_string_lossy().into_owned()
    };
    let exe = fm_sandbox::current_exe()?;
    let mut cmd = std::process::Command::new(&exe);
    // `-C` で外から指定したときも、そのワークディレクトリの中で動かす。
    if !std::env::current_dir().is_ok_and(|d| d.starts_with(&ws.root)) {
        cmd.current_dir(&ws.root);
    }
    if here.is_none()
        && let Ok(text) = serde_json::to_string(&fm_engine::who::all(&ws))
    {
        cmd.env(fm_engine::who::ENV, text);
    }
    if here.is_none() && name == "main" {
        // 本体で本体を開く(TUI から): そのまま動かす。
        let err = cmd.args(command).exec();
        warning!("cannot run fm: {err}");
        return Ok(ExitCode::FAILURE);
    }
    cmd.arg("__enter")
        .arg(&ws.root)
        .arg(&dir)
        .arg(name)
        .arg("--");
    if fm_args {
        cmd.arg(&exe).args(command);
    } else {
        if command.is_empty() {
            info!("entering {name}; exit the shell to go back");
        }
        cmd.args(command);
    }
    let err = cmd.exec();
    warning!("cannot enter branch {name}: {err}");
    Ok(ExitCode::FAILURE)
}
