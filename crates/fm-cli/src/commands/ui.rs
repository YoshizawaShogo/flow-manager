//! 実行中の表示。端末なら TUI、そうでなければ(CI・パイプ・`--plain`)行単位の表示。

use std::collections::HashMap;
use std::io::{IsTerminal as _, Write as _};
use std::sync::Arc;
use std::thread::JoinHandle;

use fm_engine::events::{Event, JobStatus};
use fm_engine::{Bus, Plan, RunHandle, Workspace};

use super::Ctx;
use super::util::{duration, status_mark};
use crate::cli::RunArgs;
use crate::output::{Level, Style, paint, verbose_enough};
use crate::{debug, error, info, warning};

/// 失敗したジョブについて表示する出力の行数。
const FAILED_TAIL: usize = 40;

pub struct Ui {
    thread: Option<JoinHandle<()>>,
}

impl Ui {
    /// 表示の終了を待つ。
    pub fn finish(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(
    ctx: &Ctx<'_>,
    ws: &Workspace,
    bus: Arc<Bus>,
    handle: RunHandle,
    plan: &Plan,
    args: &RunArgs,
) -> Ui {
    let rx = bus.subscribe();
    let use_tui = !args.plain
        && !ctx.cli.global.quiet
        && std::io::stdout().is_terminal()
        && std::io::stdin().is_terminal();
    let total = plan.will_run.len();
    let thread = if use_tui {
        let ws = ws.clone();
        std::thread::spawn(move || {
            if let Err(e) = crate::tui::run(&ws, rx, handle, total) {
                error!("TUI failed: {e:#}");
            }
        })
    } else {
        std::thread::spawn(move || plain(rx, total))
    };
    Ui {
        thread: Some(thread),
    }
}

/// 行単位の表示。ジョブが終わるたびに、その出力をまとめて表示する(並列でも混ざらない)。
pub fn plain(rx: std::sync::mpsc::Receiver<Event>, mut total: usize) {
    let mut outputs: HashMap<String, Vec<String>> = HashMap::new();
    let mut done = 0usize;
    for e in rx {
        match e {
            Event::JobOutput { name, line } => outputs.entry(name).or_default().push(line),
            Event::TargetsAdded { targets, .. } => {
                total += targets.iter().filter(|t| t.has_run).count();
            }
            Event::JobFinished {
                name,
                status,
                duration_ms,
                reason,
                ..
            } => {
                let lines = outputs.remove(&name).unwrap_or_default();
                let executed = matches!(
                    status,
                    JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
                );
                if executed {
                    done += 1;
                }
                let show = match status {
                    JobStatus::UpToDate => verbose_enough(Level::Debug),
                    JobStatus::Ok => verbose_enough(Level::Info),
                    _ => true,
                };
                if !show {
                    continue;
                }
                let mut out = std::io::stdout().lock();
                let counter = if executed {
                    paint(Style::Dim, &format!("[{done}/{}]", total.max(done)))
                } else {
                    paint(Style::Dim, "     ")
                };
                let mut line = format!("{counter} {} {name}", status_mark(status));
                if executed {
                    line.push_str(&paint(Style::Dim, &format!("  {}", duration(duration_ms))));
                }
                if let Some(r) = &reason
                    && status != JobStatus::Ok
                {
                    line.push_str(&format!("  {}", paint(Style::Dim, r)));
                }
                let _ = writeln!(out, "{line}");
                let shown: &[String] = if status == JobStatus::Failed && lines.len() > FAILED_TAIL {
                    let _ = writeln!(
                        out,
                        "    … ({} earlier lines in the log)",
                        lines.len() - FAILED_TAIL
                    );
                    &lines[lines.len() - FAILED_TAIL..]
                } else {
                    &lines
                };
                for l in shown {
                    let _ = writeln!(out, "    {l}");
                }
                let _ = out.flush();
            }
            Event::Message { level, text } => match level.as_str() {
                "error" => error!("{text}"),
                "warning" => warning!("{text}"),
                "info" => info!("{text}"),
                _ => debug!("{text}"),
            },
            Event::InteractiveStarted { name } => {
                info!("{name} is interactive and uses the terminal");
            }
            Event::RunFinished { .. } => break,
            _ => {}
        }
    }
}
