//! TUI と、その TUI が開いた GUI とのやり取り。
//!
//! GUI の標準入出力を使うので、つながるのは開いた TUI とだけ(同じフォルダを開いているほかの人には
//! 届かない)。GUI が送るのは「何を選んだか」と「何をどこへ取り込みたいか」だけで、変える操作は
//! すべて TUI が確かめてから行う。
//!
//! 1 行に 1 つの JSON。

use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::sync::mpsc::{Sender, channel};

use serde::{Deserialize, Serialize};

/// 選んでいるもの。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    /// カーソルのあるジョブかグループ。
    pub current: Option<String>,
    /// 複数選択したジョブ。
    pub picked: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    /// 選んだものが変わった(どちらからも送る)。
    Select(Selection),
    /// GUI から: `from` を `into` に取り込みたい。
    Merge {
        into: String,
        from: String,
    },
    /// GUI から: このブランチ(か `main`)を複製したい。名前は TUI が聞く。
    Copy {
        from: String,
    },
    /// GUI から: このブランチの名前を変えたい。新しい名前は TUI が聞く。
    Rename {
        from: String,
    },
    /// GUI から: このブランチ(か `main`)を開きたい。
    Open {
        branch: String,
    },
    /// TUI から: 今開いているのはこれ。GUI の図も合わせる。
    Show {
        branch: String,
    },
    /// ブランチの TUI から、それを開いた TUI へ: GUI を開いてほしい。
    OpenGui {
        show: String,
    },
    /// 開いた TUI から、ブランチの TUI へ: GUI がつながった・閉じた・開けなかった。
    GuiOpened,
    GuiClosed,
    Problem(String),
    /// TUI から: `Merge` の結果。やめたときは `Err`。
    Merged {
        into: String,
        from: String,
        result: Result<String, String>,
    },
    /// TUI から: 窓を前に出す。
    Raise,
}

/// 送り口を作る。相手が読まなくても呼んだ側を止めないよう、書くのは別のスレッドで行う。
pub fn sender(mut to: impl Write + Send + 'static) -> Sender<Message> {
    let (tx, rx) = channel::<Message>();
    std::thread::spawn(move || {
        for m in rx {
            let Ok(line) = serde_json::to_string(&m) else {
                continue;
            };
            if writeln!(to, "{line}").and_then(|()| to.flush()).is_err() {
                return;
            }
        }
    });
    tx
}

/// 相手が閉じるまで読む。`f` が false を返したらやめる。読めない行は飛ばす。
pub fn receive(from: impl BufRead, mut f: impl FnMut(Message) -> bool) {
    for line in from.lines() {
        let Ok(line) = line else { return };
        if let Ok(m) = serde_json::from_str(&line)
            && !f(m)
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_trip_and_noise_is_skipped() {
        let (r, w) = std::io::pipe().unwrap();
        let sent = vec![
            Message::Select(Selection {
                current: Some("chip.alu".into()),
                picked: ["a".to_string(), "b".to_string()].into(),
            }),
            Message::Merged {
                into: "main".into(),
                from: "x".into(),
                result: Err("two\nlines".into()),
            },
            Message::Raise,
        ];
        let mut noisy = w.try_clone().unwrap();
        writeln!(noisy, "not a message").unwrap();
        drop(noisy);
        let tx = sender(w);
        for m in &sent {
            tx.send(m.clone()).unwrap();
        }
        drop(tx);
        let mut got = Vec::new();
        receive(std::io::BufReader::new(r), |m| {
            got.push(m);
            true
        });
        assert_eq!(got, sent);
    }
}
