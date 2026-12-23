//! fm のセッション: ワークディレクトリごとに 1 つ、裏で動く実行エンジン。
//!
//! - `fm run` や `fm tui` が必要なときに自動で立ち上げる(`fm __session`)。自分で新しい
//!   セッションを作るので、SSH が切れて端末が閉じても、実行中のジョブは止まらない
//! - 実行の依頼は、届いたらすぐに並べて動かす(複数の端末から同時に頼める)。同じジョブを
//!   2 つの実行が同時に動かすことはない(ジョブごとのロック。`lock` を参照)。実行中のものが
//!   なくなったら、少し待って自分で終了する(やることがないのに居座らない)
//! - 接続口は Unix ドメインソケット。1 行 1 件の JSON で依頼を受け、イベントを流す
//!
//! ```text
//! {"cmd":"run","targets":["chip.**"],…}   実行を依頼(結果のイベントが流れてくる)
//! {"cmd":"subscribe"}                                          すべてのイベントを受け取る(TUI など)
//! {"cmd":"stop"} / {"cmd":"stop_job","name":"a"} / {"cmd":"input","name":"a","data":"y\n"}
//! ```
//!
//! イベントは `{"ticket":N, "event":…}` の形で、どの依頼の実行かを `ticket` で示す。

use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::events::{Bus, Counts, Event};
use crate::hash::now_ms;
use crate::run::{RunHandle, RunOptions};
use crate::workspace::Workspace;

/// 仕事がなくなってから終了するまでの猶予(立ち上げ直後に依頼が届くまでの時間も兼ねる)。
const IDLE_GRACE: Duration = Duration::from_secs(3);
/// 再送のために覚えておく出力行の上限。超えたら古い出力行から捨てる。
const MAX_REPLAY_OUTPUT: usize = 20_000;

/// 実行の依頼。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub targets: Vec<String>,
    /// 指定したターゲット自身を、最新でも実行し直す(依存先は普通に判定する)。
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub jobs: Option<usize>,
    #[serde(default)]
    pub no_sandbox: bool,
    #[serde(default)]
    pub no_trace: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Run(RunRequest),
    Subscribe,
    Stop,
    StopJob { name: String },
    Input { name: String, data: String },
}

/// セッションから流れてくる 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    /// どの依頼の実行か。セッション全体の知らせなら `None`。
    pub ticket: Option<u64>,
    pub event: Notice,
}

/// セッションの知らせ: 実行のイベントか、依頼の受付の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// 依頼を受け付けた。`ahead` は先に待っている実行の数。
    Accepted {
        ahead: usize,
    },
    /// 依頼を断った(終了処理中など)。
    Rejected {
        reason: String,
    },
    Run {
        event: Event,
    },
}

#[derive(Default)]
struct State {
    queue: VecDeque<(u64, RunRequest)>,
    running: Vec<(u64, RunHandle)>,
    /// 始めたが、まだ終わっていない実行の数(準備中のものも含む)。
    active: usize,
    next_ticket: u64,
    replay: Vec<Envelope>,
    replay_outputs: usize,
    /// (送り先, 受け取る ticket。`None` ならすべて)
    clients: Vec<(Sender<Envelope>, Option<u64>)>,
    closing: bool,
}

impl State {
    fn broadcast(&mut self, env: Envelope) {
        if let Notice::Run { event } = &env.event {
            if matches!(event, Event::RunStarted { .. }) {
                // 終わった実行の分は捨てる(つなぎ直した TUI には、動いている実行だけを送る)。
                let live: Vec<u64> = self.running.iter().map(|(t, _)| *t).collect();
                self.replay.retain(|e| {
                    e.ticket.is_some_and(|t| live.contains(&t)) || e.ticket == env.ticket
                });
                self.replay_outputs = self
                    .replay
                    .iter()
                    .filter(|e| {
                        matches!(
                            &e.event,
                            Notice::Run {
                                event: Event::JobOutput { .. }
                            }
                        )
                    })
                    .count();
            }
            if matches!(event, Event::JobOutput { .. }) {
                self.replay_outputs += 1;
                if self.replay_outputs > MAX_REPLAY_OUTPUT {
                    let mut dropped = 0;
                    self.replay.retain(|e| {
                        let out = matches!(
                            &e.event,
                            Notice::Run {
                                event: Event::JobOutput { .. }
                            }
                        );
                        if out && dropped < MAX_REPLAY_OUTPUT / 2 {
                            dropped += 1;
                            false
                        } else {
                            true
                        }
                    });
                    self.replay_outputs -= dropped;
                }
            }
            self.replay.push(env.clone());
        }
        self.clients.retain(|(tx, filter)| {
            if filter.is_some() && *filter != env.ticket {
                return true;
            }
            tx.send(env.clone()).is_ok()
        });
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// `fm build` を同時に 2 つ行わない。
    compile: Mutex<()>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 依頼から実行の設定を作る関数(サンドボックスの準備など。警告は第 3 引数で知らせる)。
pub type OptionsFn =
    dyn Fn(&Workspace, &RunRequest, &dyn Fn(String)) -> anyhow::Result<RunOptions> + Send + Sync;

/// `fm __session` の本体。仕事がなくなるまで動き、終わったら戻る。
pub fn serve(ws: &Workspace, options: &OptionsFn) -> anyhow::Result<()> {
    // 端末から切り離す(SSH が切れても止まらない)。
    let _ = nix::unistd::setsid();
    std::fs::create_dir_all(ws.state_dir())?;
    let path = ws.socket_path();
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        use std::os::unix::fs::MetadataExt as _;
        anyhow::ensure!(
            m.uid() == rustix::process::getuid().as_raw(),
            "{} belongs to someone else",
            path.display()
        );
        if connect(ws).is_some() {
            // 既に動いているセッションがある。
            return Ok(());
        }
        std::fs::remove_file(&path)?;
    }
    // 長いパスのまま返ってきたら、代わりの置き場所を使えなかったということ。
    anyhow::ensure!(
        path.as_os_str().len() < 108,
        "no safe place for the session's socket: $XDG_RUNTIME_DIR or /tmp/fm-{} must be your own directory, not writable by others",
        rustix::process::getuid().as_raw()
    );
    let listener = listen(&path)?;
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        wake: Condvar::new(),
        compile: Mutex::new(()),
    });
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // ほかの人に、この人の権限でジョブを動かさせない。
                if !is_me(&stream) {
                    continue;
                }
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || client(stream, &shared));
            }
        });
    }
    let result = run_queue(ws, &shared, options);
    let _ = std::fs::remove_file(&path);
    result
}

fn run_queue(ws: &Workspace, shared: &Arc<Shared>, options: &OptionsFn) -> anyhow::Result<()> {
    let mut idle_since = Instant::now();
    std::thread::scope(|scope| {
        loop {
            let job = {
                let mut st = shared.lock();
                loop {
                    if let Some(j) = st.queue.pop_front() {
                        st.active += 1;
                        break Some(j);
                    }
                    if st.active > 0 {
                        idle_since = Instant::now();
                    }
                    let left = IDLE_GRACE.saturating_sub(idle_since.elapsed());
                    if left.is_zero() && st.active == 0 {
                        st.closing = true;
                        break None;
                    }
                    st = shared
                        .wake
                        .wait_timeout(st, left.max(Duration::from_millis(100)))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            };
            let Some((ticket, req)) = job else {
                return Ok(());
            };
            // 届いた依頼は、すぐに並べて動かす。
            scope.spawn(move || {
                execute_one(ws, shared, ticket, &req, options);
                let mut st = shared.lock();
                st.active -= 1;
                shared.wake.notify_all();
            });
        }
    })
}

fn execute_one(
    ws: &Workspace,
    shared: &Arc<Shared>,
    ticket: u64,
    req: &RunRequest,
    options: &OptionsFn,
) {
    let send = |event: Event| {
        shared.lock().broadcast(Envelope {
            ticket: Some(ticket),
            event: Notice::Run { event },
        });
    };
    let message = |level: &str, text: String| {
        send(Event::Message {
            level: level.into(),
            text,
        });
    };
    let finish_failed = |text: String| {
        message("error", text);
        send(Event::RunFinished {
            ok: false,
            at_ms: now_ms(),
            counts: Counts::default(),
        });
    };
    let compiled = {
        let _one_at_a_time = shared.compile.lock().unwrap_or_else(|e| e.into_inner());
        crate::run::load_or_compile(ws)
    };
    let graph = match compiled {
        Ok((g, compiled)) => {
            if compiled {
                message(
                    "info",
                    format!(
                        "no compiled graph yet; ran `fm build` ({} target(s))",
                        g.targets.len()
                    ),
                );
            }
            g
        }
        Err(diags) => {
            let text = diags
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            return finish_failed(text);
        }
    };
    let warn = |t: String| message("warning", t);
    let mut opts = match options(ws, req, &warn) {
        Ok(o) => o,
        Err(e) => return finish_failed(format!("{e:#}")),
    };
    if req.force {
        match graph.select(&req.targets) {
            Ok(s) => opts.force = s,
            Err(n) => return finish_failed(format!("unknown target '{n}'")),
        }
    }
    let state = match crate::state::StateDb::open(&ws.state_dir()) {
        Ok(s) => s,
        Err(e) => return finish_failed(format!("{e:#}")),
    };
    let prepared = match crate::run::prepare(ws) {
        Ok(p) => p,
        Err(e) => return finish_failed(format!("{e:#}")),
    };
    shared
        .lock()
        .running
        .push((ticket, prepared.handle.clone()));
    let bus = Arc::new(Bus::default());
    let rx = bus.subscribe();
    let forward = {
        let shared = Arc::clone(shared);
        std::thread::spawn(move || {
            for event in rx {
                let done = matches!(event, Event::RunFinished { .. });
                shared.lock().broadcast(Envelope {
                    ticket: Some(ticket),
                    event: Notice::Run { event },
                });
                if done {
                    break;
                }
            }
        })
    };
    let result = crate::run::execute(
        ws,
        graph,
        state,
        &req.targets,
        &opts,
        Arc::clone(&bus),
        prepared,
        Arc::new(AtomicBool::new(false)),
    );
    if let Err(e) = &result {
        bus.emit(Event::Message {
            level: "error".into(),
            text: format!("{e:#}"),
        });
        bus.emit(Event::RunFinished {
            ok: false,
            at_ms: now_ms(),
            counts: Counts::default(),
        });
    }
    drop(bus);
    let _ = forward.join();
    shared.lock().running.retain(|(t, _)| *t != ticket);
}

fn client(stream: UnixStream, shared: &Arc<Shared>) {
    let Ok(reader) = stream.try_clone() else {
        return;
    };
    let (tx, rx) = mpsc::channel::<Envelope>();
    let writer = std::thread::spawn(move || {
        let mut w = std::io::BufWriter::new(stream);
        for env in rx {
            let Ok(line) = serde_json::to_string(&env) else {
                continue;
            };
            if writeln!(w, "{line}").is_err() || w.flush().is_err() {
                break;
            }
        }
    });
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Request>(&line) else {
            continue;
        };
        let mut st = shared.lock();
        match req {
            Request::Run(r) => {
                if st.closing {
                    let _ = tx.send(Envelope {
                        ticket: None,
                        event: Notice::Rejected {
                            reason: "the session is shutting down".into(),
                        },
                    });
                    continue;
                }
                st.next_ticket += 1;
                let ticket = st.next_ticket;
                // 並べて動かすので、前に待っているものはない(同じジョブはロックで順番になる)。
                let ahead = 0;
                st.queue.push_back((ticket, r));
                st.clients.push((tx.clone(), Some(ticket)));
                let _ = tx.send(Envelope {
                    ticket: Some(ticket),
                    event: Notice::Accepted { ahead },
                });
                shared.wake.notify_all();
            }
            Request::Subscribe => {
                for env in &st.replay {
                    let _ = tx.send(env.clone());
                }
                st.clients.push((tx.clone(), None));
            }
            Request::Stop => {
                // 待っている実行も取り消す。
                st.queue.clear();
                for (_, h) in &st.running {
                    h.stop();
                }
            }
            Request::StopJob { name } => {
                for (_, h) in &st.running {
                    h.stop_job(&name);
                }
            }
            Request::Input { name, data } => {
                for (_, h) in &st.running {
                    h.send_input(&name, data.as_bytes());
                }
            }
        }
    }
    drop(tx);
    let _ = writer.join();
}

/// 動いているセッションに接続する。なければ `None`。ほかの人が用意した偽の接続口には、何も送らない。
pub fn connect(ws: &Workspace) -> Option<UnixStream> {
    let path = ws.socket_path();
    let stream = if path.as_os_str().len() < 108 {
        UnixStream::connect(&path).ok()?
    } else {
        // ブランチを外から見ると、接続口のパスが上限を超えることがある。フォルダを開いて、短いパスでつなぐ。
        use std::os::fd::AsRawFd as _;
        let dir = std::fs::File::open(path.parent()?).ok()?;
        let name = path.file_name()?;
        let short = Path::new("/proc/self/fd")
            .join(dir.as_raw_fd().to_string())
            .join(name);
        UnixStream::connect(short).ok()?
    };
    is_me(&stream).then_some(stream)
}

/// 本人だけがつなげる接続口を作る。権限を絞るまでの一瞬につながれても、`is_me` で断る。
pub fn listen(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// つながった相手のプロセスが、自分のものか(OS が教える UID で確かめる)。
pub fn is_me(stream: &UnixStream) -> bool {
    rustix::net::sockopt::socket_peercred(stream).is_ok_and(|c| c.uid == rustix::process::getuid())
}

/// セッションに接続する。動いていなければ `fm`(`exe`)で立ち上げる。
pub fn connect_or_start(ws: &Workspace, exe: &Path) -> anyhow::Result<UnixStream> {
    if let Some(s) = connect(ws) {
        return Ok(s);
    }
    std::fs::create_dir_all(ws.state_dir())?;
    let log = std::fs::File::create(ws.state_dir().join("session.log"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("-C").arg(&ws.root);
    if let Some(v) = &ws.variant {
        cmd.arg("--variant").arg(v);
    }
    cmd.arg("__session")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log);
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(s) = connect(ws) {
            // 終了したら回収する(ゾンビを残さない)。
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(s);
        }
        if let Ok(Some(status)) = child.try_wait() {
            let text =
                std::fs::read_to_string(ws.state_dir().join("session.log")).unwrap_or_default();
            anyhow::bail!("the fm session exited ({status}): {}", text.trim());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!("the fm session did not start")
}

pub fn send(stream: &mut UnixStream, req: &Request) -> std::io::Result<()> {
    let line = serde_json::to_string(req).map_err(std::io::Error::other)?;
    writeln!(stream, "{line}")
}

/// セッションから届く知らせを読み続ける。
pub fn notices(stream: UnixStream) -> impl Iterator<Item = Envelope> {
    BufReader::new(stream)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str(&l).ok())
}

/// 実行を依頼する。終了処理中のセッションに当たったら、立ち上げ直して依頼し直す。
/// 戻り値は (依頼の ticket, 先に待っている数, この実行の知らせを読むための接続)。
pub fn submit(
    ws: &Workspace,
    exe: &Path,
    req: &RunRequest,
) -> anyhow::Result<(u64, usize, UnixStream)> {
    for _ in 0..5 {
        let mut stream = connect_or_start(ws, exe)?;
        send(&mut stream, &Request::Run(req.clone()))?;
        // 返事がなければ(接続が切れたら)、終了処理中だったとみなして立ち上げ直す。
        if let Some(l) = read_line_unbuffered(&mut stream) {
            match serde_json::from_str::<Envelope>(&l) {
                Ok(Envelope {
                    ticket: Some(t),
                    event: Notice::Accepted { ahead },
                }) => return Ok((t, ahead, stream)),
                Ok(Envelope {
                    event: Notice::Rejected { .. },
                    ..
                }) => {}
                other => anyhow::bail!("unexpected reply from the fm session: {other:?}"),
            }
        }
        // 終了処理中だったので、終わるのを待ってから立ち上げ直す。
        std::thread::sleep(Duration::from_millis(200));
    }
    anyhow::bail!("could not reach the fm session")
}

/// 1 行だけ読む。続きの知らせを読み過ぎないよう、1 バイトずつ読む。
fn read_line_unbuffered(stream: &mut UnixStream) -> Option<String> {
    use std::io::Read as _;
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match stream.read(&mut b) {
            Ok(1) if b[0] == b'\n' => return String::from_utf8(line).ok(),
            Ok(1) => line.push(b[0]),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_user_can_reach_the_session() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let l = listen(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let c = UnixStream::connect(&path).unwrap();
        assert!(is_me(&c) && is_me(&l.accept().unwrap().0));
    }
}
