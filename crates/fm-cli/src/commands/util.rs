//! コマンド間で共有する表示の小道具。

use fm_engine::JobStatus;

use crate::output::{Style, paint};

/// 所要時間を短く表す(`850ms`、`12.3s`、`3m 05s`、`1h 02m`)。
pub fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        format!("{}m {:02}s", ms / 60_000, ms % 60_000 / 1000)
    } else {
        format!("{}h {:02}m", ms / 3_600_000, ms % 3_600_000 / 60_000)
    }
}

/// 状態の記号(色付き)。
pub fn status_mark(s: JobStatus) -> String {
    match s {
        JobStatus::Ok => paint(Style::Green, "✔"),
        JobStatus::UpToDate => paint(Style::Green, "✔"),
        JobStatus::Failed => paint(Style::Red, "✘"),
        JobStatus::Skipped => paint(Style::Yellow, "⊘"),
        JobStatus::Cancelled => paint(Style::Red, "■"),
        JobStatus::Running => paint(Style::Blue, "●"),
        JobStatus::Waiting => paint(Style::Dim, "○"),
        JobStatus::Queued => paint(Style::Yellow, "◌"),
    }
}

pub fn status_word(s: JobStatus) -> &'static str {
    match s {
        JobStatus::Ok => "ok",
        JobStatus::UpToDate => "up to date",
        JobStatus::Failed => "failed",
        JobStatus::Skipped => "skipped",
        JobStatus::Cancelled => "cancelled",
        JobStatus::Running => "running",
        JobStatus::Waiting => "waiting",
        JobStatus::Queued => "queued",
    }
}

/// 経過時間の説明(`5m ago`)。
pub fn ago(ms: u64, now: u64) -> String {
    let d = now.saturating_sub(ms) / 1000;
    if d < 60 {
        format!("{d}s ago")
    } else if d < 3600 {
        format!("{}m ago", d / 60)
    } else if d < 86_400 {
        format!("{}h ago", d / 3600)
    } else {
        format!("{}d ago", d / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration(850), "850ms");
        assert_eq!(duration(12_345), "12.3s");
        assert_eq!(duration(185_000), "3m 05s");
        assert_eq!(duration(3_720_000), "1h 02m");
        assert_eq!(ago(0, 90_000), "1m ago");
    }
}
