//! 実行中の TUI(次の段階で実装する)。今は行単位の表示に任せる。

use std::sync::mpsc::Receiver;

use fm_engine::events::Event;
use fm_engine::{RunHandle, Workspace};

pub fn run(
    _ws: &Workspace,
    rx: Receiver<Event>,
    _handle: RunHandle,
    total: usize,
) -> anyhow::Result<()> {
    crate::commands::ui::plain(rx, total);
    Ok(())
}
