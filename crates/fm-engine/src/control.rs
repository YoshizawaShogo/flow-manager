//! 実行中の `fm run` への接続口(`.fm/run.sock`、Unix ドメインソケット)。
//!
//! 接続すると、それまでのイベントを最初から受け取り、続けて新しいイベントを受け取る
//! (1 行 1 イベントの JSON)。クライアントは次の 1 行コマンドを送れる。
//!
//! ```text
//! {"cmd":"stop"}                      実行全体を止める
//! {"cmd":"stop_job","name":"a.b"}     1 つのジョブを止める
//! {"cmd":"input","name":"a.b","data":"yes\n"}   ジョブの標準入力に送る
//! ```
//!
//! CLI で始めた実行を、GUI や別の端末の `fm status` から見たり止めたりするのに使う。

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::events::{Bus, Event};
use crate::run::RunHandle;
use crate::workspace::Workspace;

/// 再送のために覚えておく出力行の上限。超えたら古い出力行から捨てる。
const MAX_REPLAY_OUTPUT: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Stop,
    StopJob { name: String },
    Input { name: String, data: String },
}

#[derive(Default)]
struct Shared {
    replay: Vec<Event>,
    outputs: usize,
    clients: Vec<Sender<Event>>,
}

/// 動いている間ソケットを提供する。破棄するとソケットを片付ける。
pub struct Server {
    path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn serve(ws: &Workspace, bus: Arc<Bus>, handle: RunHandle) -> anyhow::Result<Server> {
    let path = ws.socket_path();
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            anyhow::bail!("another `fm run` is already running in this workspace");
        }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Mutex::new(Shared::default()));

    // 記録係: すべてのイベントを覚え、接続中のクライアントに配る。
    {
        let rx = bus.subscribe();
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            for e in rx {
                let finished = matches!(e, Event::RunFinished { .. });
                let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                if matches!(e, Event::JobOutput { .. }) {
                    s.outputs += 1;
                    if s.outputs > MAX_REPLAY_OUTPUT {
                        let mut dropped = 0;
                        s.replay.retain(|x| {
                            if dropped < MAX_REPLAY_OUTPUT / 2
                                && matches!(x, Event::JobOutput { .. })
                            {
                                dropped += 1;
                                false
                            } else {
                                true
                            }
                        });
                        s.outputs -= dropped;
                    }
                }
                s.replay.push(e.clone());
                s.clients.retain(|c| c.send(e.clone()).is_ok());
                if finished {
                    // 実行が終わったら、クライアントへの送信を閉じる。
                    s.clients.clear();
                }
            }
        });
    }

    {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let shared = Arc::clone(&shared);
                        let handle = handle.clone();
                        std::thread::spawn(move || client(stream, &shared, &handle));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(_) => break,
                }
            }
        });
    }
    Ok(Server { path, stop })
}

fn client(stream: UnixStream, shared: &Mutex<Shared>, handle: &RunHandle) {
    let _ = stream.set_nonblocking(false);
    let (tx, rx) = std::sync::mpsc::channel();
    let replay = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let finished = s
            .replay
            .iter()
            .any(|e| matches!(e, Event::RunFinished { .. }));
        if !finished {
            s.clients.push(tx);
        }
        s.replay.clone()
    };
    let Ok(reader) = stream.try_clone() else {
        return;
    };
    let handle = handle.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            match serde_json::from_str::<Command>(&line) {
                Ok(Command::Stop) => handle.stop(),
                Ok(Command::StopJob { name }) => handle.stop_job(&name),
                Ok(Command::Input { name, data }) => handle.send_input(&name, data.as_bytes()),
                Err(_) => {}
            }
        }
    });
    let mut w = std::io::BufWriter::new(stream);
    for e in replay.into_iter().chain(rx) {
        let Ok(line) = serde_json::to_string(&e) else {
            continue;
        };
        if writeln!(w, "{line}").is_err() || w.flush().is_err() {
            break;
        }
    }
}

/// 実行中の `fm run` に接続する。実行中でなければ `None`。
pub fn connect(ws: &Workspace) -> Option<UnixStream> {
    UnixStream::connect(ws.socket_path()).ok()
}

/// 接続先にコマンドを送る。
pub fn send(stream: &mut UnixStream, cmd: &Command) -> std::io::Result<()> {
    let line = serde_json::to_string(cmd).map_err(std::io::Error::other)?;
    writeln!(stream, "{line}")
}

/// 接続先からイベントを読み続ける。
pub fn events(stream: UnixStream) -> impl Iterator<Item = Event> {
    BufReader::new(stream)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
}
