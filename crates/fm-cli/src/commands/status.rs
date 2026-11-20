//! `fm status`: ターゲットの状態を階層で表示する。
//!
//! 実行中の `fm run` があれば、その状況を表示する。なければ、前回の結果と、
//! 今実行したら再実行されるか(とその理由)を表示する。

use std::collections::HashMap;
use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

use fm_engine::events::{Event, JobStatus};
use fm_engine::hash::{HashCache, now_ms};
use fm_engine::history::{self, JobRecord};
use fm_engine::state::{Decision, decide};
use fm_engine::{StateDb, session, tree};
use fm_graph::Kind;

use super::Ctx;
use super::util::{ago, duration, status_mark, status_word};
use crate::output::{Style, paint};
use crate::{info, warning};

/// 前回の結果を探しに行く実行履歴の数。
const HISTORY_DEPTH: usize = 30;

pub fn run(ctx: &Ctx<'_>, targets: &[String]) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let Some(graph) = fm_engine::load_graph(&ws)? else {
        info!("the flow has not been built yet; run `fm build` or `fm run`");
        return Ok(ExitCode::SUCCESS);
    };
    let stale = fm_engine::stale_reasons(&ws, &graph);
    if !stale.is_empty() {
        warning!(
            "the flow changed since the last `fm build` ({}); run `fm build`",
            stale.join(", ")
        );
    }
    let closure = graph
        .closure(targets)
        .map_err(|n| anyhow::anyhow!("unknown target '{n}'"))?;

    let live = live_statuses(&ws);
    if let Some((id, _)) = &live {
        info!("run {id} is in progress");
    }
    let state = StateDb::open(&ws.state_dir())?;
    let cache = HashCache::new(state.known_sigs(&ws.root));
    let last = last_results(&ws);
    let order: HashMap<String, usize> = graph
        .topo_order()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, n)| (n, i))
        .collect();
    let names: Vec<(String, usize)> = closure
        .iter()
        .map(|n| (n.clone(), order.get(n).copied().unwrap_or(usize::MAX)))
        .collect();
    let nodes = tree::build(&names);
    let rows = tree::flatten(&nodes, &|_| true);
    let now = now_ms();
    let mut out = std::io::stdout().lock();
    for (depth, node) in rows {
        let indent = "  ".repeat(depth);
        if !node.is_target {
            let _ = writeln!(
                out,
                "{indent}{}",
                paint(Style::Bold, &format!("{}/", node.label))
            );
            continue;
        }
        let t = graph.target(&node.path).expect("target");
        let (mark, detail) = if let Some(s) = live.as_ref().and_then(|(_, m)| m.get(&node.path)) {
            (status_mark(*s), paint(Style::Blue, status_word(*s)))
        } else if t.run.is_empty() {
            (paint(Style::Dim, "▸"), paint(Style::Dim, "group"))
        } else if t.kind == Kind::Managed {
            let d = match last.get(&node.path) {
                Some(j) => format!("managed; last run {}", ago(j.end_ms, now)),
                None => "managed; never run".into(),
            };
            (paint(Style::Blue, "◆"), paint(Style::Dim, &d))
        } else {
            match decide(&ws, t, state.get(&node.path), &cache) {
                Decision::UpToDate => {
                    let d = match state.get(&node.path) {
                        Some(r) => format!(
                            "up to date (took {}, {})",
                            duration(r.duration_ms),
                            ago(r.finished_ms, now)
                        ),
                        None => "up to date".into(),
                    };
                    (status_mark(JobStatus::Ok), paint(Style::Dim, &d))
                }
                Decision::Run(reason) => match last.get(&node.path) {
                    Some(j) if j.status == JobStatus::Failed => (
                        status_mark(JobStatus::Failed),
                        paint(
                            Style::Red,
                            &format!(
                                "failed {} ({})",
                                ago(j.end_ms, now),
                                j.reason.as_deref().unwrap_or("error")
                            ),
                        ),
                    ),
                    _ => (
                        paint(Style::Yellow, "○"),
                        paint(Style::Yellow, &format!("will run: {reason}")),
                    ),
                },
            }
        };
        let _ = writeln!(out, "{indent}{mark} {}  {detail}", node.label);
    }
    Ok(ExitCode::SUCCESS)
}

/// 実行中の `fm run` に接続し、(実行 ID, ターゲットごとの状態) を得る。
fn live_statuses(ws: &fm_engine::Workspace) -> Option<(String, HashMap<String, JobStatus>)> {
    let mut stream = session::connect(ws)?;
    session::send(&mut stream, &session::Request::Subscribe).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let mut id = String::new();
    let mut map = HashMap::new();
    for env in session::notices(stream) {
        let session::Notice::Run { event } = env.event else {
            continue;
        };
        match event {
            Event::RunStarted {
                run_id, targets, ..
            } => {
                id = run_id;
                map.clear();
                for t in targets {
                    map.insert(t.name, JobStatus::Waiting);
                }
            }
            Event::JobStarted { name, .. } => {
                map.insert(name, JobStatus::Running);
            }
            Event::JobFinished { name, status, .. } => {
                map.insert(name, status);
            }
            Event::RunFinished { .. } => return None,
            _ => {}
        }
    }
    (!id.is_empty()).then_some((id, map))
}

/// ターゲットごとの最新の実行結果(履歴から)。
fn last_results(ws: &fm_engine::Workspace) -> HashMap<String, JobRecord> {
    let mut out = HashMap::new();
    for (_, path) in history::runs(ws).into_iter().take(HISTORY_DEPTH) {
        for j in history::read_jobs(&path) {
            if matches!(j.status, JobStatus::UpToDate | JobStatus::Skipped) {
                continue;
            }
            out.entry(j.name.clone()).or_insert(j);
        }
    }
    out
}
