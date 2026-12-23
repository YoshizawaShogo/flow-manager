//! fm の実行エンジン。
//!
//! - `workspace`: ワークディレクトリと `.fm/`、`fm build`(中間表現の書き出し)
//! - `state`: 前回成功時の記録と、内容ハッシュによる再実行の判定
//! - `run`: 依存順の並列実行(優先度・プール・親子・ManagedTarget)
//! - `history`: 実行ごとの履歴(テキスト)
//! - `events`: 実行中の通知(TUI・GUI・ソケットが購読する)

pub mod branch;
pub mod check;
pub mod events;
pub mod exec;
pub mod filelist;
pub mod gitignore;
pub mod hash;
pub mod health;
pub mod history;
pub mod license;
pub mod link;
pub mod load;
pub mod lock;
pub mod managed;
pub mod merge;
pub mod run;
pub mod sandbox;
pub mod session;
pub mod state;
pub mod tree;
pub mod who;
pub mod workspace;

pub use events::{Bus, Counts, Event, JobStatus, TargetInfo};
pub use run::{
    Applied, FIXED, Outcome, Plan, RunHandle, RunOptions, accept, execute, load_or_compile,
    mark_changed, plan, prepare,
};
pub use state::StateDb;
pub use workspace::{Compiled, FLOWFILE, Workspace, compile, load_graph, stale_reasons};
