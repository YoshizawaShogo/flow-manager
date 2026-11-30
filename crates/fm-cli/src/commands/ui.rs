//! `fm run` の表示(完全な CLI)。
//!
//! ジョブの出力は届いたそばから `名前 | 行` の形で流す。並列に動くジョブの行は混ざるが、
//! 先頭の名前でどのジョブの行か分かる。ジョブの開始・終了も 1 行ずつ出し、
//! 最後に全体のサマリー(件数・所要時間・時間のかかったジョブ・失敗とログの場所)を出す。
//! 遡って見たり入力したりするのは `fm tui` の役目。

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;

use fm_engine::events::{Event, JobStatus};

use super::util::{duration, status_mark};
use crate::output::{Level, Style, paint, verbose_enough};
use crate::{debug, error, info, warning};

/// サマリーに出す「時間のかかったジョブ」の数。
const SLOWEST: usize = 5;

/// 表示した結果のうち、サマリーに使うもの。
#[derive(Debug, Default)]
pub struct Seen {
    /// (名前, 所要時間) 実行したジョブ。
    pub durations: Vec<(String, u64)>,
    /// (名前, 理由) 失敗・中止したジョブ。
    pub failed: Vec<(String, String)>,
    pub skipped: usize,
    pub up_to_date: usize,
    /// 実行中に出た警告(サマリーで再掲する)。
    pub warnings: Vec<String>,
}

pub struct Printer {
    thread: Option<JoinHandle<Seen>>,
}

impl Printer {
    pub fn start(rx: Receiver<Event>, total: usize) -> Self {
        Self {
            thread: Some(std::thread::spawn(move || print_events(rx, total))),
        }
    }

    /// 表示の終了を待ち、サマリー用の情報を返す。
    pub fn finish(mut self) -> Seen {
        self.thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default()
    }
}

/// 名前の列の幅(長すぎる名前で本文が右に寄りすぎないよう上限を設ける)。
const NAME_WIDTH: usize = 24;

fn print_events(rx: Receiver<Event>, mut total: usize) -> Seen {
    let mut seen = Seen::default();
    let mut started = 0usize;
    let mut width = 0usize;
    let show_output = verbose_enough(Level::Info);
    let mut out_lines: HashMap<String, usize> = HashMap::new();
    for e in rx {
        let mut out = std::io::stdout().lock();
        match e {
            Event::RunStarted { targets, .. } => {
                width = targets
                    .iter()
                    .map(|t| t.name.len())
                    .max()
                    .unwrap_or(0)
                    .min(NAME_WIDTH);
            }
            Event::TargetsAdded { parent, targets } => {
                let longest = targets.iter().map(|t| t.name.len()).max().unwrap_or(0);
                width = width.max(longest.min(NAME_WIDTH));
                let n = targets.iter().filter(|t| t.has_run).count();
                total += n;
                if show_output && n > 0 {
                    let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
                    let _ = writeln!(
                        out,
                        "{} {parent} added {n} job(s): {}",
                        paint(Style::Blue, "◆"),
                        names.join(", ")
                    );
                }
            }
            Event::JobStarted { name, .. } => {
                started += 1;
                if show_output {
                    let _ = writeln!(
                        out,
                        "{} {} {name}",
                        paint(Style::Dim, &format!("[{started}/{}]", total.max(started))),
                        paint(Style::Blue, "▶")
                    );
                }
            }
            Event::JobOutput { name, line } => {
                *out_lines.entry(name.clone()).or_default() += 1;
                if show_output {
                    let _ = writeln!(
                        out,
                        "{} {line}",
                        paint(Style::Dim, &format!("{name:<width$} |"))
                    );
                }
            }
            Event::JobFinished {
                name,
                status,
                duration_ms,
                reason,
                ..
            } => {
                let executed = matches!(
                    status,
                    JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
                );
                match status {
                    JobStatus::UpToDate => seen.up_to_date += 1,
                    JobStatus::Skipped => seen.skipped += 1,
                    _ => {}
                }
                if executed {
                    seen.durations.push((name.clone(), duration_ms));
                }
                if matches!(status, JobStatus::Failed | JobStatus::Cancelled) {
                    seen.failed
                        .push((name.clone(), reason.clone().unwrap_or_default()));
                }
                let show = match status {
                    JobStatus::UpToDate | JobStatus::Skipped => verbose_enough(Level::Debug),
                    JobStatus::Ok => show_output,
                    _ => true,
                };
                if show {
                    let mut line = format!("{} {name}", status_mark(status));
                    if executed {
                        line.push_str(&paint(Style::Dim, &format!("  {}", duration(duration_ms))));
                    }
                    if let Some(r) = &reason
                        && status != JobStatus::Ok
                    {
                        line.push_str(&format!("  {}", paint(Style::Dim, r)));
                    }
                    let _ = writeln!(out, "{line}");
                }
            }
            Event::Silent { name, for_ms } => {
                drop(out);
                let text = format!("{name} has produced no new output for {}", duration(for_ms));
                warning!("{text}");
                seen.warnings.push(text);
            }
            Event::InputWait {
                name,
                waiting: true,
                detail,
            } => {
                drop(out);
                warning!("{name} is waiting for input: {detail}");
                seen.warnings.push(format!("{name} waited for input"));
            }
            Event::Message { level, text } => {
                drop(out);
                match level.as_str() {
                    "error" => error!("{text}"),
                    "warning" => {
                        warning!("{text}");
                        seen.warnings.push(text);
                    }
                    "info" => info!("{text}"),
                    _ => debug!("{text}"),
                }
            }
            Event::RunFinished { .. } => break,
            _ => {}
        }
    }
    seen
}

/// 実行全体のサマリーを表示する。
pub fn print_summary(
    run_id: &str,
    ok: bool,
    elapsed_ms: u64,
    seen: &Seen,
    log_of: &dyn Fn(&str) -> Option<String>,
) {
    let mut out = std::io::stdout().lock();
    let rule = paint(Style::Dim, &"─".repeat(60));
    let _ = writeln!(out, "{rule}");
    let ran = seen.durations.len();
    let failed = seen.failed.len();
    let head = format!(
        "run {run_id}: {} in {}",
        if ok { "ok" } else { "FAILED" },
        duration(elapsed_ms)
    );
    let _ = writeln!(
        out,
        "{}",
        paint(if ok { Style::Green } else { Style::Red }, &head)
    );
    let mut counts = vec![format!("{} ran", ran - failed.min(ran))];
    if failed > 0 {
        counts.push(format!("{failed} failed"));
    }
    if seen.up_to_date > 0 {
        counts.push(format!("{} up to date", seen.up_to_date));
    }
    if seen.skipped > 0 {
        counts.push(format!("{} skipped", seen.skipped));
    }
    let _ = writeln!(out, "  {}", counts.join(", "));
    if !seen.durations.is_empty() {
        let mut slow = seen.durations.clone();
        slow.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
        let _ = writeln!(out, "  slowest:");
        for (name, d) in slow.iter().take(SLOWEST) {
            let _ = writeln!(out, "    {:>8}  {name}", duration(*d));
        }
    }
    if !seen.warnings.is_empty() {
        let _ = writeln!(out, "  warnings:");
        for w in &seen.warnings {
            let _ = writeln!(out, "    {} {w}", paint(Style::Yellow, "!"));
        }
    }
    if failed > 0 {
        let _ = writeln!(out, "  failed:");
        for (name, reason) in &seen.failed {
            let log = log_of(name)
                .map(|l| format!("  log: {l}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    {} {name}  {}{}",
                paint(Style::Red, "✘"),
                paint(Style::Dim, reason),
                paint(Style::Dim, &log)
            );
        }
    }
    let _ = out.flush();
}
