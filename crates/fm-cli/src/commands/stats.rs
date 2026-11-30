//! `fm stats`: ジョブ履歴を集計する。

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::process::ExitCode;

use fm_engine::JobStatus;
use fm_engine::history;

use super::Ctx;
use super::util::duration;
use crate::info;
use crate::output::{Style, paint};

#[derive(Default)]
struct Agg {
    runs: usize,
    failed: usize,
    total_ms: u64,
    max_ms: u64,
    last_ms: Option<u64>,
}

pub fn run(ctx: &Ctx<'_>, depth: usize, all: bool) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let runs: Vec<_> = history::runs(&ws).into_iter().take(depth).collect();
    if runs.is_empty() {
        info!("no runs yet");
        return Ok(ExitCode::SUCCESS);
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", paint(Style::Bold, "Recent runs"));
    for (id, path) in runs.iter().take(10) {
        let Some(s) = history::read_summary(path) else {
            let _ = writeln!(out, "  {id}  (unfinished)");
            continue;
        };
        let c = s.counts;
        let mark = if s.ok {
            paint(Style::Green, "ok    ")
        } else {
            paint(Style::Red, "failed")
        };
        let _ = writeln!(
            out,
            "  {id}  {mark}  {:>8}  {} ran, {} up to date, {} failed",
            duration(s.finished_ms.saturating_sub(s.started_ms)),
            c.ok + c.failed + c.cancelled,
            c.up_to_date,
            c.failed
        );
    }

    let mut agg: HashMap<String, Agg> = HashMap::new();
    for (_, path) in &runs {
        for j in history::read_jobs(path) {
            if !matches!(j.status, JobStatus::Ok | JobStatus::Failed) {
                continue;
            }
            let a = agg.entry(j.name).or_default();
            a.runs += 1;
            if j.status == JobStatus::Failed {
                a.failed += 1;
            }
            a.total_ms += j.duration_ms;
            a.max_ms = a.max_ms.max(j.duration_ms);
            a.last_ms.get_or_insert(j.duration_ms);
        }
    }
    let mut rows: Vec<(String, Agg)> = agg.into_iter().collect();
    rows.sort_by_key(|(_, a)| std::cmp::Reverse(a.total_ms / a.runs.max(1) as u64));
    let limit = if all { rows.len() } else { 20 };
    let width = rows
        .iter()
        .take(limit)
        .map(|(n, _)| n.len())
        .max()
        .unwrap_or(6)
        .max(6);
    let _ = writeln!(
        out,
        "\n{}",
        paint(
            Style::Bold,
            &format!("Jobs by average time (last {} run(s))", runs.len())
        )
    );
    let _ = writeln!(
        out,
        "  {:<width$}  {:>4}  {:>4}  {:>8}  {:>8}  {:>8}",
        "target", "runs", "fail", "avg", "last", "max"
    );
    for (name, a) in rows.iter().take(limit) {
        let avg = a.total_ms / a.runs.max(1) as u64;
        let fail = if a.failed > 0 {
            paint(Style::Red, &format!("{:>4}", a.failed))
        } else {
            format!("{:>4}", 0)
        };
        let _ = writeln!(
            out,
            "  {name:<width$}  {:>4}  {fail}  {:>8}  {:>8}  {:>8}",
            a.runs,
            duration(avg),
            duration(a.last_ms.unwrap_or(0)),
            duration(a.max_ms)
        );
    }
    if rows.len() > limit {
        let _ = writeln!(out, "  … {} more (use --all)", rows.len() - limit);
    }

    // 最新の実行の、namespace ごとの合計。
    let mut by_ns: BTreeMap<String, u64> = BTreeMap::new();
    for j in history::read_jobs(&runs[0].1) {
        if matches!(j.status, JobStatus::Ok | JobStatus::Failed) {
            let ns = j
                .name
                .rsplit_once('.')
                .map_or("(top)", |(n, _)| n)
                .to_string();
            *by_ns.entry(ns).or_default() += j.duration_ms;
        }
    }
    if !by_ns.is_empty() {
        let _ = writeln!(
            out,
            "\n{}",
            paint(
                Style::Bold,
                &format!("Time by namespace (run {})", runs[0].0)
            )
        );
        let mut v: Vec<_> = by_ns.into_iter().collect();
        v.sort_by_key(|(_, ms)| std::cmp::Reverse(*ms));
        for (ns, ms) in v {
            let _ = writeln!(out, "  {ns:<32}  {:>8}", duration(ms));
        }
    }
    Ok(ExitCode::SUCCESS)
}
