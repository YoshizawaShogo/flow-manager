//! この GUI を開いた TUI とのつながり(`fm_engine::link` のやり取りを、標準入出力で行う)。

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use eframe::egui;
use fm_engine::link::{self, Message, Selection};

pub struct Link {
    to: Sender<Message>,
    from: Receiver<Message>,
    /// TUI と最後に合わせた選択。
    pub shared: Selection,
}

impl Link {
    pub fn new(to: Sender<Message>, from: Receiver<Message>) -> Self {
        Self {
            to,
            from,
            shared: Selection::default(),
        }
    }

    /// 標準入出力でつなぐ。
    pub fn stdio(ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            link::receive(std::io::stdin().lock(), |m| {
                let sent = tx.send(m).is_ok();
                ctx.request_repaint();
                sent
            });
            // TUI が閉じた。
            drop(tx);
            ctx.request_repaint();
        });
        Self::new(link::sender(std::io::stdout()), rx)
    }

    pub fn send(&self, m: Message) {
        let _ = self.to.send(m);
    }

    /// 届いたものと、まだつながっているか。
    pub fn receive(&self) -> (Vec<Message>, bool) {
        let mut out = Vec::new();
        loop {
            match self.from.try_recv() {
                Ok(m) => out.push(m),
                Err(TryRecvError::Empty) => return (out, true),
                Err(TryRecvError::Disconnected) => return (out, false),
            }
        }
    }
}
