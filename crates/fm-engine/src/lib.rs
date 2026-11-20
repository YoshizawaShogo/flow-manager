//! fm の実行エンジン。
//!
//! - [`workspace`]: ワークディレクトリと `.fm/`、`fm build`(中間表現の書き出し)

pub mod workspace;

pub use workspace::{Compiled, FLOWFILE, Workspace, compile, load_graph, stale_reasons};
