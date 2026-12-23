//! `fm run`: 実行計画を示して確認を取り、依存順に並列実行する。

use std::collections::BTreeMap;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fm_engine::load;
use fm_engine::session::{self, RunRequest};
use fm_engine::{Event, Plan, RunOptions, StateDb, Workspace};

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
    let mut plan_opts = RunOptions {
        ..RunOptions::default()
    };
    if let Some(j) = args.jobs {
        plan_opts.jobs = j.max(1);
    }
    if args.force {
        plan_opts.force = graph
            .select(&args.targets)
            .map_err(|n| anyhow::anyhow!("unknown target '{n}'"))?;
    }
    let plan = fm_engine::plan(&ws, &graph, &state, &args.targets, &plan_opts)?;
    drop(state);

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
    let mine = plan_opts.jobs.min(plan.will_run.len());
    if let Some(t) = load::together(&ws, &load::running(), mine) {
        let text = format!(
            "with your other runs, up to {} jobs at a time: {mine} here, {}",
            t.total, t.others
        );
        if t.over {
            warning!("{text}; this machine has {} CPUs", load::cpus());
        } else {
            info!("{text}");
        }
    }
    if !confirm(&plan, &plan_opts, args.yes)? {
        return Ok(ExitCode::FAILURE);
    }

    // Ctrl-C は「実行を止める」意思表示としてセッションに伝える。端末が閉じただけなら
    // (SSH が切れたなど)ジョブはセッションの中で続く。
    let interrupt = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        // 2 回目ではすぐに終了する(ジョブはセッションの中で止まる)。
        signal_hook::flag::register_conditional_shutdown(sig, 130, Arc::clone(&interrupt))?;
        signal_hook::flag::register(sig, Arc::clone(&interrupt))?;
    }
    let req = RunRequest {
        targets: args.targets.clone(),
        force: args.force,
        jobs: args.jobs,
        no_sandbox: args.no_sandbox,
        no_trace: args.no_trace,
    };
    let exe = fm_sandbox::current_exe()?;
    let (ticket, ahead, stream) = session::submit(&ws, &exe, &req)?;
    if ahead > 0 {
        info!("{ahead} run(s) are ahead of this one; waiting");
    }
    let mut control = stream.try_clone()?;
    // Ctrl-C を見張り、押されたら止めるよう頼む。
    {
        let interrupt = Arc::clone(&interrupt);
        std::thread::spawn(move || {
            loop {
                if interrupt.load(Ordering::SeqCst) {
                    warning!("stopping the run");
                    let _ = session::send(&mut control, &session::Request::Stop);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let printer = super::ui::Printer::start(rx, plan.will_run.len());
    let started = std::time::Instant::now();
    let mut run_id = String::new();
    let mut finished = None;
    for env in session::notices(stream) {
        if env.ticket != Some(ticket) {
            continue;
        }
        let session::Notice::Run { event } = env.event else {
            continue;
        };
        match &event {
            Event::RunStarted { run_id: id, .. } => run_id.clone_from(id),
            Event::InputWait {
                name,
                waiting: true,
                ..
            } => {
                let _ = tx.send(event.clone());
                info!("type the input for {name} in `fm tui`");
                continue;
            }
            Event::RunFinished { ok, .. } => finished = Some(*ok),
            _ => {}
        }
        let _ = tx.send(event);
        if finished.is_some() {
            break;
        }
    }
    drop(tx);
    let seen = printer.finish();
    let Some(ok) = finished else {
        error!(
            "lost the connection to the fm session; the run may still be going (see `fm status`)"
        );
        return Ok(ExitCode::FAILURE);
    };
    let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let log_dir = ws.runs_dir().join(&run_id).join("logs");
    let log_of = |name: &str| {
        let log = log_dir.join(format!("{name}.log"));
        log.exists().then(|| super::build::relative(&ws, &log))
    };
    super::ui::print_summary(&run_id, ok, elapsed, &seen, &log_of);
    if ok {
        Ok(ExitCode::SUCCESS)
    } else if interrupt.load(Ordering::SeqCst) {
        Ok(ExitCode::from(130))
    } else {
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
