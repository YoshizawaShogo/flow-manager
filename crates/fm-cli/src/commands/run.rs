//! `fm run`: 実行計画を示して確認を取り、依存順に並列実行する。

use std::collections::BTreeMap;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fm_engine::{Bus, Plan, RunOptions, StateDb, Workspace};

use super::util::duration;
use super::{Ctx, report_diags};
use crate::cli::RunArgs;
use crate::output::{Style, paint};
use crate::{error, info, warning};

pub fn run(ctx: &Ctx<'_>, args: &RunArgs) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let Some(graph) = load_graph(&ws)? else {
        return Ok(ExitCode::FAILURE);
    };
    let state = StateDb::open(&ws.state_dir())?;
    let opts = ctx.run_options(args)?;
    let plan = fm_engine::plan(&ws, &graph, &state, &args.targets, &opts)?;

    if !plan.missing.is_empty() {
        for (t, p) in &plan.missing {
            error!("{t}: input {p} does not exist and no target produces it");
        }
        return Ok(ExitCode::FAILURE);
    }
    if args.dry_run {
        print_plan(&plan);
        return Ok(ExitCode::SUCCESS);
    }
    if plan.will_run.is_empty() {
        info!(
            "everything is up to date ({} target(s))",
            plan.up_to_date.len()
        );
        return Ok(ExitCode::SUCCESS);
    }
    if !confirm(&plan, &opts, args.yes)? {
        return Ok(ExitCode::FAILURE);
    }

    let interrupt = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        // 2 回目の Ctrl-C ではすぐに終了する。
        signal_hook::flag::register_conditional_shutdown(sig, 130, Arc::clone(&interrupt))?;
        signal_hook::flag::register(sig, Arc::clone(&interrupt))?;
    }
    let bus = Arc::new(Bus::default());
    let prepared = fm_engine::prepare(&ws)?;
    let run_id = prepared.run_id.clone();
    let server = fm_engine::control::serve(&ws, Arc::clone(&bus), prepared.handle.clone());
    if let Err(e) = &server {
        warning!("live view is unavailable: {e:#}");
    }
    let ui = super::ui::start(
        ctx,
        &ws,
        Arc::clone(&bus),
        prepared.handle.clone(),
        &plan,
        args,
    );
    let outcome = fm_engine::execute(
        &ws,
        graph,
        state,
        &args.targets,
        &opts,
        Arc::clone(&bus),
        prepared,
        Arc::clone(&interrupt),
    );
    if outcome.is_err() {
        // 途中で失敗しても、表示側が終われるように終了を知らせる。
        bus.emit(fm_engine::Event::RunFinished {
            ok: false,
            at_ms: fm_engine::hash::now_ms(),
            counts: fm_engine::Counts::default(),
        });
    }
    drop(bus);
    ui.finish();
    drop(server);
    let outcome = outcome?;

    let c = outcome.counts;
    let mut parts = vec![format!("{} ok", c.ok)];
    if c.up_to_date > 0 {
        parts.push(format!("{} up to date", c.up_to_date));
    }
    for (n, w) in [
        (c.failed, "failed"),
        (c.skipped, "skipped"),
        (c.cancelled, "cancelled"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {w}"));
        }
    }
    let rel = |p: &std::path::Path| super::build::relative(&ws, p);
    if outcome.ok {
        info!("run {run_id}: {}", parts.join(", "));
        Ok(ExitCode::SUCCESS)
    } else {
        error!("run {run_id}: {}", parts.join(", "));
        for f in &outcome.failed {
            let log = outcome.log_dir.join(format!("{f}.log"));
            if log.exists() {
                error!("{f} failed; log: {}", rel(&log));
            } else {
                error!("{f} failed");
            }
        }
        if interrupt.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(ExitCode::from(130));
        }
        Ok(ExitCode::FAILURE)
    }
}

/// 中間表現を読む。なければコンパイルし、古ければ警告する。
pub fn load_graph(ws: &Workspace) -> anyhow::Result<Option<fm_graph::Graph>> {
    match fm_engine::load_or_compile(ws) {
        Ok((g, compiled)) => {
            if compiled {
                info!(
                    "no compiled graph yet; ran `fm build` ({} target(s))",
                    g.targets.len()
                );
            } else {
                let stale = fm_engine::stale_reasons(ws, &g);
                if !stale.is_empty() {
                    warning!(
                        "the flow changed since the last `fm build` ({}); using the previous graph\n\
                         run `fm build` to apply the changes",
                        stale.join(", ")
                    );
                }
            }
            Ok(Some(g))
        }
        Err(diags) => {
            report_diags(&diags);
            Ok(None)
        }
    }
}

fn print_plan(plan: &Plan) {
    let mut out = std::io::stdout().lock();
    for name in &plan.order {
        if let Some(reason) = plan.will_run.get(name) {
            let _ = writeln!(
                out,
                "{} {name}  {}",
                paint(Style::Blue, "run "),
                paint(Style::Dim, reason)
            );
        } else if plan.up_to_date.contains(name) {
            let _ = writeln!(out, "{} {name}", paint(Style::Dim, "skip"));
        }
    }
    let _ = writeln!(
        out,
        "{} to run, {} up to date",
        plan.will_run.len(),
        plan.up_to_date.len()
    );
}

/// 実行件数と見積もりを示して確認する。
fn confirm(plan: &Plan, opts: &RunOptions, yes: bool) -> anyhow::Result<bool> {
    let n = plan.will_run.len();
    let mut msg = format!(
        "{n} job(s) to run, {} up to date, up to {} at a time",
        plan.up_to_date.len(),
        opts.jobs
    );
    if plan.estimate_ms > 0 {
        msg.push_str(&format!("; estimated {}", duration(plan.estimate_ms)));
        if plan.unknown_estimates > 0 {
            msg.push_str(&format!(" (+{} without history)", plan.unknown_estimates));
        }
    }
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for name in plan.will_run.keys() {
        let group = name.rsplit_once('.').map_or("(top)", |(g, _)| g);
        *groups.entry(group.to_string()).or_default() += 1;
    }
    let mut lines: Vec<String> = groups
        .iter()
        .take(12)
        .map(|(g, c)| format!("  {g:<32} {c}"))
        .collect();
    if groups.len() > 12 {
        lines.push(format!("  … and {} more group(s)", groups.len() - 12));
    }
    eprintln!("{msg}\n{}", lines.join("\n"));
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        error!("not running {n} job(s) without confirmation; pass -y/--yes");
        return Ok(false);
    }
    eprint!("Run them? [Y/n] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    let a = answer.trim().to_ascii_lowercase();
    let ok = a.is_empty() || a == "y" || a == "yes";
    if !ok {
        info!("cancelled");
    }
    Ok(ok)
}
