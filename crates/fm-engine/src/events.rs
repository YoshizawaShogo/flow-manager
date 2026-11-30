//! 実行中に起きたことの通知。TUI・GUI・プレーン表示・制御ソケットはこれを購読する。
//!
//! ソケットでは 1 行 1 イベントの JSON(JSON Lines)として流す。

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// 依存の完了を待っている。
    Waiting,
    /// 依存は終わり、`-j` やプールの空きを待っている。
    Queued,
    Running,
    Ok,
    UpToDate,
    Failed,
    Skipped,
    Cancelled,
}

impl JobStatus {
    pub fn is_done(self) -> bool {
        !matches!(self, Self::Waiting | Self::Queued | Self::Running)
    }

    pub fn is_success(self) -> bool {
        matches!(self, Self::Ok | Self::UpToDate)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Ok => "ok",
            Self::UpToDate => "up_to_date",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }
}

/// 表示に必要なターゲットの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInfo {
    pub name: String,
    pub parent: Option<String>,
    pub deps: Vec<String>,
    pub order: usize,
    pub managed: bool,
    pub has_run: bool,
}

impl TargetInfo {
    pub fn from_target(t: &fm_graph::Target) -> Self {
        Self {
            name: t.name.clone(),
            parent: t.parent.clone(),
            deps: t.deps.clone(),
            order: t.order,
            managed: t.kind == fm_graph::Kind::Managed,
            has_run: !t.run.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub ok: usize,
    pub up_to_date: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: usize,
}

impl Counts {
    pub fn add(&mut self, s: JobStatus) {
        match s {
            JobStatus::Ok => self.ok += 1,
            JobStatus::UpToDate => self.up_to_date += 1,
            JobStatus::Failed => self.failed += 1,
            JobStatus::Skipped => self.skipped += 1,
            JobStatus::Cancelled => self.cancelled += 1,
            JobStatus::Waiting | JobStatus::Queued | JobStatus::Running => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    RunStarted {
        run_id: String,
        targets: Vec<TargetInfo>,
        /// 実行予定(コマンドを実行する見込みのもの)。
        planned: Vec<String>,
        jobs: usize,
        at_ms: u64,
    },
    /// ManagedTarget が子を生成した。
    TargetsAdded {
        parent: String,
        targets: Vec<TargetInfo>,
    },
    /// 依存が終わり、実行の順番を待ち始めた。
    JobQueued {
        name: String,
    },
    JobStarted {
        name: String,
        at_ms: u64,
    },
    JobOutput {
        name: String,
        line: String,
    },
    /// 改行のまだ来ていない出力の末尾(プロンプトなど)。次の JobOutput で確定する。
    JobPartial {
        name: String,
        text: String,
    },
    /// ジョブの出力が `for_ms` の間変わっていない(入力待ちかどうかは問わない)。
    Silent {
        name: String,
        for_ms: u64,
    },
    JobFinished {
        name: String,
        status: JobStatus,
        at_ms: u64,
        duration_ms: u64,
        exit_code: Option<i32>,
        reason: Option<String>,
    },
    /// ジョブが入力待ちらしい(`waiting = false` で解除)。
    InputWait {
        name: String,
        waiting: bool,
        detail: String,
    },
    Message {
        level: String,
        text: String,
    },
    RunFinished {
        ok: bool,
        at_ms: u64,
        counts: Counts,
    },
}

/// イベントの配信先。購読者が切断したら自動で外す。
#[derive(Debug, Default)]
pub struct Bus {
    subs: Mutex<Vec<Sender<Event>>>,
}

impl Bus {
    pub fn subscribe(&self) -> Receiver<Event> {
        let (tx, rx) = mpsc::channel();
        self.lock().push(tx);
        rx
    }

    pub fn emit(&self, e: Event) {
        self.lock().retain(|tx| tx.send(e.clone()).is_ok());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Sender<Event>>> {
        self.subs.lock().unwrap_or_else(|e| e.into_inner())
    }
}
