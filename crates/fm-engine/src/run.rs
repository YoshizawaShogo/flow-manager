//! 依存順の並列実行。
//!
//! - 実行可能になったものは同時に実行する。`-j` やプールで枠が足りないときは、
//!   明示した優先度(`Priority`)→ 記述に書いた順で始める
//! - 実行直前に、前回の記録と内容ハッシュで再実行の要否を判定する(early cutoff)
//! - 親は子が全部終わってから完了する。ManagedTarget は自分の Run の後に子を生成し、
//!   子が全部終わってから完了する(下流はそこで合流する)

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use fm_graph::{Graph, Kind, Target};

use crate::events::{Bus, Counts, Event, JobStatus, TargetInfo};
use crate::exec::{self, JobSpec, Spawned, Wrapper};
use crate::hash::{HashCache, now_ms};
use crate::history::{JobRecord, RunDir, Summary};
use crate::state::{Decision, StateDb, decide, make_record};
use crate::workspace::Workspace;

/// 実行中のジョブが入力待ちかを確かめる間隔。
const INPUT_CHECK_EVERY: Duration = Duration::from_secs(1);
/// 停止を指示してから強制終了するまでの時間。
const KILL_GRACE: Duration = Duration::from_secs(5);

/// ジョブごとの起動用ラッパー(サンドボックス)を作る関数。
pub type WrapperFn = Arc<dyn Fn(&Target, &RunDir) -> Option<Wrapper> + Send + Sync>;
/// ジョブ終了後に呼ぶ関数(実行時の監視の結果を読むなど)。宣言されていない読み込みを返す
/// (知らせるだけで、判定には使わない)。
pub type AfterJobFn = Arc<dyn Fn(&Target, &RunDir) -> Vec<String> + Send + Sync>;

#[derive(Clone)]
pub struct RunOptions {
    pub jobs: usize,
    /// 判定を無視して実行するターゲット(依存先は普通に判定する)。乱数で結果が変わるジョブを
    /// やり直すときなど。
    pub force: std::collections::BTreeSet<String>,
    pub wrapper: Option<WrapperFn>,
    pub after_job: Option<AfterJobFn>,
    /// 出力が変わらないまま、この時間が過ぎたら警告する(入力待ちかどうかは問わない)。
    pub silence_warning: Duration,
    /// 終了コード 0 で終わってから、宣言した出力が書き換わるのを待つ最大の時間
    /// (ネットワーク越しのファイルシステムなどで遅れて見えることがあるため)。
    pub output_wait: Duration,
    /// ジョブのセッションと制御端末を用意する補助プログラム(`fm`)。
    pub pty_helper: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for RunOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunOptions")
            .field("jobs", &self.jobs)
            .field("force", &self.force)
            .field("wrapper", &self.wrapper.is_some())
            .field("after_job", &self.after_job.is_some())
            .field("silence_warning", &self.silence_warning)
            .finish()
    }
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            jobs: std::thread::available_parallelism().map_or(1, |n| n.get()),
            force: std::collections::BTreeSet::new(),
            wrapper: None,
            after_job: None,
            silence_warning: Duration::from_secs(3600),
            output_wait: Duration::from_secs(60),
            pty_helper: None,
        }
    }
}

/// 実行計画(確認プロンプトと `-n` 用)。
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// 対象のターゲット(トポロジカル順)。
    pub order: Vec<String>,
    /// 実行する見込みのターゲットと理由。上流の結果次第で実行しないこともある。
    pub will_run: BTreeMap<String, String>,
    pub up_to_date: Vec<String>,
    /// 生成元がなく、存在もしない入力 (ターゲット, パス)。
    pub missing: Vec<(String, String)>,
    /// 履歴からの見積もり時間。履歴のないジョブは数に入れていない。
    pub estimate_ms: u64,
    pub unknown_estimates: usize,
}

pub fn plan(
    ws: &Workspace,
    graph: &Graph,
    state: &StateDb,
    targets: &[String],
    opts: &RunOptions,
) -> anyhow::Result<Plan> {
    let targets = &crate::branch::default_targets(ws, targets);
    let closure = graph
        .closure(targets)
        .map_err(|n| anyhow::anyhow!("unknown target '{n}'"))?;
    let order: Vec<String> = graph
        .topo_order()
        .map_err(|c| anyhow::anyhow!("dependency cycle among: {}", c.join(", ")))?
        .into_iter()
        .filter(|n| closure.contains(n))
        .collect();
    let deps = graph.effective_deps();
    let cache = HashCache::new(state.known_sigs(&ws.root));
    let branch = crate::branch::current(ws);
    let missing = crate::check::missing_inputs(ws, graph).into_iter();
    let mut p = Plan {
        order: order.clone(),
        missing: missing
            .flat_map(|m| m.jobs.into_iter().map(move |j| (j, m.path.clone())))
            .filter(|(j, _)| closure.contains(j))
            .collect(),
        ..Plan::default()
    };
    // 強制実行に指定された、実行時に作られる子 → それを作る ManagedTarget。
    let forced_children: HashMap<&str, &str> = opts
        .force
        .iter()
        .filter(|n| graph.target(n).is_none())
        .filter_map(|n| graph.managed_ancestor(n).map(|a| (a, n.as_str())))
        .collect();
    let mut finish: HashMap<&str, u64> = HashMap::new();
    let mut total = 0u64;
    for name in &order {
        let t = graph.target(name).expect("target in graph");
        let frozen = branch.as_ref().is_some_and(|b| !b.targets.contains(name));
        let start = deps[name]
            .iter()
            .filter_map(|d| finish.get(d.as_str()))
            .max()
            .copied()
            .unwrap_or(0);
        if t.run.is_empty() {
            finish.insert(name, start);
            continue;
        }
        let upstream = deps[name].iter().find(|d| p.will_run.contains_key(*d));
        let reason = if frozen {
            // ブランチの中では、スコープの外は固めた結果をそのまま使う。
            None
        } else if opts.force.contains(name) {
            Some("forced".to_string())
        } else if let Some(c) = forced_children.get(name.as_str()) {
            Some(format!("{c} is forced"))
        } else if let Some(d) = upstream {
            Some(format!("dependency {d} will run"))
        } else {
            match decide(ws, t, state.get(name), &cache) {
                Decision::UpToDate => None,
                Decision::Run(r) => Some(explain(graph, t, state.get(name), r)),
            }
        };
        let own = match reason {
            Some(r) => {
                p.will_run.insert(name.clone(), r);
                match state.get(name) {
                    Some(rec) => rec.duration_ms,
                    None => {
                        p.unknown_estimates += 1;
                        0
                    }
                }
            }
            None => {
                p.up_to_date.push(name.clone());
                0
            }
        };
        total += own;
        finish.insert(name, start + own);
    }
    let critical = finish.values().max().copied().unwrap_or(0);
    let jobs = u64::try_from(opts.jobs.max(1)).unwrap_or(1);
    p.estimate_ms = critical.max(total / jobs);
    Ok(p)
}

/// ジョブスレッドと制御元から実行ループへのメッセージ。
#[derive(Debug)]
pub enum Msg {
    Output {
        name: String,
        line: String,
    },
    Partial {
        name: String,
        text: String,
    },
    Exited {
        name: String,
        code: Option<i32>,
        signal: Option<i32>,
        error: Option<String>,
    },
    Stop,
    StopJob(String),
    Input {
        name: String,
        data: Vec<u8>,
    },
}

/// 実行中の fm run を外から止めるための手綱。
#[derive(Debug, Clone)]
pub struct RunHandle {
    tx: Sender<Msg>,
}

impl RunHandle {
    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }

    pub fn stop_job(&self, name: &str) {
        let _ = self.tx.send(Msg::StopJob(name.to_string()));
    }

    /// 実行中のジョブの標準入力(疑似端末)に送る。
    pub fn send_input(&self, name: &str, data: &[u8]) {
        let _ = self.tx.send(Msg::Input {
            name: name.to_string(),
            data: data.to_vec(),
        });
    }
}

#[derive(Debug, Default)]
struct Node {
    status: Option<JobStatus>,
    remaining: usize,
    dependents: Vec<String>,
    ran: bool,
    /// ManagedTarget の Run が終わり、子の完了を待っている。
    own_done: bool,
    /// ManagedTarget の判定を省き、前回の Enable の要求で子を作った。
    reused: bool,
    /// 子の失敗(ManagedTarget・親ジョブの完了時の結果に使う)。
    child_failed: Option<String>,
    /// ほかの実行がロックを持っていて待っている(その説明)。
    lock_wait: Option<String>,
}

struct Running {
    spawned: Spawned,
    start: Instant,
    start_ms: u64,
    cancel_at: Option<Instant>,
    /// 出力(改行のない途中経過も含む)が最後に変わった時刻。
    last_output: Instant,
    warned_silence: bool,
    /// 入力待ちと確定している。
    waiting_input: bool,
    /// このジョブのロック(終わって記録を書くまで持つ)。
    _lock: Option<crate::lock::JobLock>,
    /// プールの枠(同時に動いているほかの実行とも分け合う)。
    _slot: Option<crate::lock::JobLock>,
    /// 始める直前の、宣言した出力の (mtime, サイズ)。ジョブが書き換えたかをこれと比べる
    /// (時計のずれがあっても判定できるように、時刻ではなく変化を見る)。
    outputs_before: Vec<(String, Option<(i64, u64)>)>,
}

/// 終了コード 0 で終わり、出力が書き換わるのを待っているジョブ。
struct Settling {
    running: Running,
    duration: u64,
    code: Option<i32>,
    deadline: Instant,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub run_id: String,
    pub ok: bool,
    pub counts: Counts,
    pub failed: Vec<String>,
    pub log_dir: std::path::PathBuf,
}

/// 実行の準備(履歴ディレクトリの作成)をして、止めるための手綱を返す。
pub struct Prepared {
    pub handle: RunHandle,
    pub run_id: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    run: RunDir,
}

pub fn prepare(ws: &Workspace) -> anyhow::Result<Prepared> {
    let (tx, rx) = mpsc::channel();
    let run = RunDir::create(ws, now_ms())?;
    Ok(Prepared {
        handle: RunHandle { tx: tx.clone() },
        run_id: run.id.clone(),
        tx,
        rx,
        run,
    })
}

/// `targets`(空なら全部)を実行する。`interrupt` が立ったら停止する(Ctrl-C 用)。
#[allow(clippy::too_many_arguments)] // 実行に必要な独立した入力をそのまま受け取る。
pub fn execute(
    ws: &Workspace,
    graph: Graph,
    state: StateDb,
    targets: &[String],
    opts: &RunOptions,
    bus: Arc<Bus>,
    prepared: Prepared,
    interrupt: Arc<AtomicBool>,
) -> anyhow::Result<Outcome> {
    let targets = &crate::branch::default_targets(ws, targets);
    let closure = graph
        .closure(targets)
        .map_err(|n| anyhow::anyhow!("unknown target '{n}'"))?;
    let mut r = Runner {
        ws,
        cache: HashCache::new(state.known_sigs(&ws.root)),
        graph,
        opts,
        bus,
        state,
        run: prepared.run,
        tx: prepared.tx,
        rx: prepared.rx,
        nodes: HashMap::new(),
        ready: BTreeSet::new(),
        blocked: BTreeSet::new(),
        last_lock_retry: Instant::now(),
        running: HashMap::new(),
        settling: HashMap::new(),
        pool_use: HashMap::new(),
        last_input_check: Instant::now(),
        stopping: false,
        counts: Counts::default(),
        failed: Vec::new(),
        started_ms: now_ms(),
        branch: crate::branch::current(ws),
    };
    let planned: Vec<String> = r
        .graph
        .targets
        .iter()
        .filter(|t| closure.contains(&t.name) && !t.run.is_empty())
        .map(|t| t.name.clone())
        .collect();
    let infos = r
        .graph
        .targets
        .iter()
        .filter(|t| closure.contains(&t.name))
        .map(TargetInfo::from_target)
        .collect();
    r.bus.emit(Event::RunStarted {
        run_id: r.run.id.clone(),
        targets: infos,
        planned,
        jobs: opts.jobs,
        at_ms: now_ms(),
    });
    // 開始を知らせてから、着手できるものを順番待ちにする(順番待ちの知らせが開始より後に届くように)。
    r.add_nodes(&closure);
    r.main_loop(&interrupt);
    r.finish(targets)
}

/// ほかの実行が持っているロックを取り直す間隔。
const LOCK_RETRY: Duration = Duration::from_millis(200);

struct Runner<'a> {
    ws: &'a Workspace,
    graph: Graph,
    opts: &'a RunOptions,
    bus: Arc<Bus>,
    state: StateDb,
    run: RunDir,
    cache: HashCache,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    nodes: HashMap<String, Node>,
    /// (優先度の高い順, 記述順, 名前)
    ready: BTreeSet<(Reverse<i64>, usize, String)>,
    /// ほかの実行がロックを持っていて待っているジョブ(少し後で取り直す)。
    blocked: BTreeSet<(Reverse<i64>, usize, String)>,
    last_lock_retry: Instant,
    running: HashMap<String, Running>,
    /// 出力が書き換わるのを待っているジョブ。
    settling: HashMap<String, Settling>,
    pool_use: HashMap<String, usize>,
    last_input_check: Instant,
    stopping: bool,
    /// 停止の理由がジョブの失敗か(利用者の停止なら false)。
    counts: Counts,
    failed: Vec<String>,
    started_ms: u64,
    /// ブランチの中で実行しているなら、その説明(スコープの外は動かさない)。
    branch: Option<crate::branch::BranchMeta>,
}

impl Runner<'_> {
    fn target(&self, name: &str) -> &Target {
        self.graph.target(name).expect("node has a target")
    }

    /// `names` を実行対象に加える(依存関係を張り、着手できるものを ready にする)。
    fn add_nodes(&mut self, names: &BTreeSet<String>) {
        let deps = self.graph.effective_deps();
        for n in names {
            self.nodes.entry(n.clone()).or_default();
        }
        for n in names {
            let ds: Vec<String> = deps
                .get(n)
                .into_iter()
                .flatten()
                .filter(|d| self.nodes.contains_key(*d))
                .cloned()
                .collect();
            let mut remaining = 0;
            for d in &ds {
                let dn = self.nodes.get_mut(d).expect("dep node");
                match dn.status {
                    Some(s) if s.is_success() => {}
                    Some(_) => remaining += 1, // 失敗済みの依存(ManagedTarget の子の追加時)
                    None => {
                        dn.dependents.push(n.clone());
                        remaining += 1;
                    }
                }
            }
            self.nodes.get_mut(n).expect("node").remaining = remaining;
        }
        for n in names {
            if self.nodes[n].remaining == 0 && self.nodes[n].status.is_none() {
                self.push_ready(n);
            }
        }
    }

    fn push_ready(&mut self, name: &str) {
        let t = self.target(name);
        let has_run = !t.run.is_empty();
        self.ready
            .insert((Reverse(t.priority), t.order, name.to_string()));
        if has_run {
            self.bus.emit(Event::JobQueued {
                name: name.to_string(),
            });
        }
    }

    /// 同時に動かしうるジョブの数: `-j` と、まだ終わっていないジョブの数の小さい方。
    fn load(&self) -> usize {
        let left = self.nodes.iter().filter(|(n, x)| {
            let runs = self.graph.target(n).is_none_or(|t| !t.run.is_empty());
            x.status.is_none_or(|s| !s.is_done()) && runs
        });
        left.count().min(self.opts.jobs.max(1))
    }

    fn main_loop(&mut self, interrupt: &AtomicBool) {
        // ほかの実行を始めるときに、合計を知らせられるように。
        let mut ticket = crate::load::Ticket::put(self.ws, self.load());
        loop {
            if let Some(t) = &mut ticket {
                t.set(self.load());
            }
            if interrupt.load(Ordering::SeqCst) && !self.stopping {
                self.message("warning", "interrupted; stopping running jobs");
                self.stop_all();
            }
            if !self.stopping {
                // ロック待ちのものも、ときどき取り直してみる。
                if self.last_lock_retry.elapsed() >= LOCK_RETRY {
                    self.last_lock_retry = Instant::now();
                    let blocked = std::mem::take(&mut self.blocked);
                    self.ready.extend(blocked);
                }
                self.start_ready();
            }
            self.check_settling();
            if self.running.is_empty()
                && self.settling.is_empty()
                && ((self.ready.is_empty() && self.blocked.is_empty()) || self.stopping)
            {
                break;
            }
            match self.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.watch_running();
        }
    }

    fn start_ready(&mut self) {
        loop {
            if self.running.len() >= self.opts.jobs.max(1) {
                return;
            }
            let pick = self.ready.iter().find(|(_, _, n)| {
                let t = self.target(n);
                match &t.pool {
                    Some(p) => {
                        self.pool_use.get(p).copied().unwrap_or(0)
                            < self.graph.pools.get(p).copied().unwrap_or(usize::MAX)
                    }
                    None => true,
                }
            });
            let Some(key) = pick.cloned() else { return };
            self.ready.remove(&key);
            if !self.start(&key.2) {
                self.blocked.insert(key);
            }
        }
    }

    /// 着手する。ほかの実行がこのジョブのロックを持っていたら、何もせず false を返す。
    fn start(&mut self, name: &str) -> bool {
        let t = self.target(name).clone();
        let node = &self.nodes[name];
        if node.own_done || t.run.is_empty() {
            // 親(子が全部終わった)・ManagedTarget(子が全部終わった)の完了。
            // 親と ManagedTarget は、子のどれかが実行されたときだけ「実行された」とみなす
            // (ManagedTarget の判定スクリプトは毎回動くので、それだけで下流を動かさない)。
            let ran = self
                .graph
                .targets
                .iter()
                .filter(|c| c.parent.as_deref() == Some(name))
                .any(|c| self.nodes.get(&c.name).is_some_and(|n| n.ran));
            self.nodes.get_mut(name).expect("node").ran = ran;
            let node = &self.nodes[name];
            let status = match &node.child_failed {
                Some(_) => JobStatus::Failed,
                None if ran || (node.own_done && !node.reused) => JobStatus::Ok,
                None => JobStatus::UpToDate,
            };
            let reason = node.child_failed.clone();
            self.complete(name, status, 0, None, reason, None);
            return true;
        }
        if let Some(why) = node.child_failed.clone() {
            // 子が失敗した親は、自分の Run を実行しない。
            self.skip(name, why);
            return true;
        }
        if self
            .branch
            .as_ref()
            .is_some_and(|b| !b.targets.contains(name))
        {
            // ブランチの中では、スコープの外は動かさない(固めた結果をそのまま使う)。
            let why = "outside the branch scope; uses its current result".to_string();
            self.complete(name, JobStatus::UpToDate, 0, None, Some(why), None);
            return true;
        }
        // 同じジョブを 2 つの実行が同時に動かさない。取れたら、相手が書いたかもしれない記録を
        // 読み直してから判定する(相手が作ったばかりなら、たいてい最新になる)。
        let holder = format!("run {} (pid {})", self.run.id, std::process::id());
        let lock = match crate::lock::JobLock::try_acquire(self.ws, name, &holder) {
            Ok(crate::lock::TryLock::Acquired(l)) => {
                self.state.refresh(name);
                Some(l)
            }
            Ok(crate::lock::TryLock::Held(by)) => {
                if self.nodes[name].lock_wait.is_none() {
                    self.message(
                        "info",
                        &format!("{name} is running in {by}; waiting for it"),
                    );
                    self.bus.emit(Event::JobQueued {
                        name: name.to_string(),
                    });
                }
                self.nodes.get_mut(name).expect("node").lock_wait = Some(by);
                return false;
            }
            Err(e) => {
                self.message(
                    "warning",
                    &format!("cannot lock {name}: {e:#}; running anyway"),
                );
                None
            }
        };
        self.nodes.get_mut(name).expect("node").lock_wait = None;
        let reason = if self.opts.force.contains(name) {
            Some("forced".into())
        } else {
            match decide(self.ws, &t, self.state.get(name), &self.cache) {
                Decision::UpToDate => None,
                Decision::Run(r) => Some(explain(&self.graph, &t, self.state.get(name), r)),
            }
        };
        if reason.is_none()
            && let Some(rec) = self
                .state
                .get(name)
                .and_then(|r| crate::state::refreshed(self.ws, r, &self.cache))
        {
            // タイムスタンプだけ変わったファイルは、記録の側を今の状態に合わせる。
            let _ = self.state.put(name, rec);
        }
        if reason.is_none() && t.kind == Kind::Managed {
            // 入力が変わっていない: 判定のスクリプトは実行せず、前回の要求で子を作る。
            let lines = self
                .state
                .get(name)
                .map(|r| r.enables.clone())
                .unwrap_or_default();
            self.nodes.get_mut(name).expect("node").reused = true;
            self.apply_enables(name, &lines, 0, now_ms());
            return true;
        }
        let Some(reason) = reason else {
            self.complete(name, JobStatus::UpToDate, 0, None, None, None);
            return true;
        };
        // プールの枠は、同時に動いているほかの実行とも分け合う(ライセンス数などを超えないように)。
        let slot = match &t.pool {
            Some(p) => {
                let size = self.graph.pools.get(p).copied().unwrap_or(usize::MAX);
                match crate::lock::pool_slot(self.ws, p, size, &holder) {
                    Ok(Some(s)) => Some(s),
                    Ok(None) => return false,
                    Err(e) => {
                        self.message("warning", &format!("cannot lock pool {p}: {e:#}"));
                        None
                    }
                }
            }
            None => None,
        };
        self.launch(&t, reason, lock, slot);
        true
    }

    fn launch(
        &mut self,
        t: &Target,
        reason: String,
        lock: Option<crate::lock::JobLock>,
        slot: Option<crate::lock::JobLock>,
    ) {
        let name = t.name.clone();
        let mut env = t.env.clone();
        env.push(("FM_TARGET".into(), name.clone()));
        env.push(("FM_RUN_ID".into(), self.run.id.clone()));
        env.push((
            "FM_WORKDIR".into(),
            self.ws.root.to_string_lossy().into_owned(),
        ));
        if t.kind == Kind::Managed {
            match self.enable_env(&name) {
                Ok(mut e) => env.append(&mut e),
                Err(e) => {
                    let msg = format!("cannot prepare Enable for {name}: {e:#}");
                    self.complete(&name, JobStatus::Failed, 0, None, Some(msg), None);
                    return;
                }
            }
        }
        // 宣言された出力のディレクトリは fm が用意する。
        for (_, o) in &t.outputs {
            if let Some(dir) = self.ws.write_target(o).parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                let msg = format!("cannot create directory for output {o}: {e}");
                self.complete(&name, JobStatus::Failed, 0, None, Some(msg), None);
                return;
            }
        }
        let wrapper = self.opts.wrapper.as_ref().and_then(|w| w(t, &self.run));
        let spec = JobSpec {
            name: &name,
            script: t.run.join("\n"),
            root: &self.ws.root,
            env,
            log_path: self.run.log_path(&name),
            wrapper,
            pty_helper: self.opts.pty_helper.clone(),
        };
        let outputs_before: Vec<(String, Option<(i64, u64)>)> = t
            .outputs
            .iter()
            .map(|(_, o)| {
                let sig = crate::hash::stat(&self.ws.view(o))
                    .ok()
                    .flatten()
                    .map(|(m, sz, _)| (m, sz));
                (o.clone(), sig)
            })
            .collect();
        let start_ms = now_ms();
        self.bus.emit(Event::JobStarted {
            name: name.clone(),
            at_ms: start_ms,
        });
        self.bus.emit(Event::Message {
            level: "debug".into(),
            text: format!("{name}: {reason}"),
        });
        match exec::spawn(spec, self.tx.clone()) {
            Ok(spawned) => {
                if let Some(p) = &t.pool {
                    *self.pool_use.entry(p.clone()).or_default() += 1;
                }
                self.nodes.get_mut(&name).expect("node").status = Some(JobStatus::Running);
                self.running.insert(
                    name,
                    Running {
                        spawned,
                        start: Instant::now(),
                        start_ms,
                        cancel_at: None,
                        last_output: Instant::now(),
                        warned_silence: false,
                        waiting_input: false,
                        _lock: lock,
                        _slot: slot,
                        outputs_before,
                    },
                );
            }
            Err(e) => {
                let msg = format!("cannot start: {e}");
                self.complete(&name, JobStatus::Failed, 0, None, Some(msg), Some(start_ms));
            }
        }
    }

    /// ManagedTarget の Run の中でだけ使える `Enable` コマンドを用意する。
    fn enable_env(&self, name: &str) -> anyhow::Result<Vec<(String, String)>> {
        let bin = self.run.path.join("managed").join(format!("{name}.bin"));
        std::fs::create_dir_all(&bin)?;
        let exe = fm_sandbox::current_exe().context("cannot locate the fm executable")?;
        let link = bin.join("Enable");
        if !link.exists() {
            std::os::unix::fs::symlink(&exe, &link)?;
        }
        let file = self.run.enable_path(name);
        std::fs::write(&file, "")?;
        let path = match std::env::var_os("PATH") {
            Some(p) => format!("{}:{}", bin.display(), p.to_string_lossy()),
            None => bin.display().to_string(),
        };
        Ok(vec![
            ("PATH".into(), path),
            ("FM_ENABLE_FILE".into(), file.to_string_lossy().into_owned()),
        ])
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Output { name, line } => {
                self.saw_output(&name);
                self.bus.emit(Event::JobOutput { name, line });
            }
            Msg::Partial { name, text } => {
                self.saw_output(&name);
                self.bus.emit(Event::JobPartial { name, text });
            }
            Msg::Exited {
                name,
                code,
                signal,
                error,
            } => self.exited(&name, code, signal, error),
            Msg::Stop => {
                if !self.stopping {
                    self.message("warning", "stop requested; stopping running jobs");
                    self.stop_all();
                }
            }
            Msg::StopJob(name) => {
                if let Some(r) = self.running.get_mut(&name) {
                    exec::kill(&r.spawned, false);
                    r.cancel_at = Some(Instant::now());
                }
            }
            Msg::Input { name, data } => {
                if let Some(r) = self.running.get_mut(&name) {
                    if let Err(e) = exec::send_input(&mut r.spawned, &data) {
                        self.message("warning", &format!("cannot send input to {name}: {e}"));
                    }
                } else {
                    self.message("warning", &format!("{name} is not running"));
                }
            }
        }
    }

    fn stop_all(&mut self) {
        self.stopping = true;
        for r in self.running.values_mut() {
            exec::kill(&r.spawned, false);
            r.cancel_at = Some(Instant::now());
        }
        // 出力を待っているものも、そこで打ち切る。
        let settling: Vec<(String, Settling)> = self.settling.drain().collect();
        for (name, s) in settling {
            let _ = self.state.remove(&name);
            let why = Some("stopped while waiting for its outputs".to_string());
            self.complete(
                &name,
                JobStatus::Cancelled,
                s.duration,
                s.code,
                why,
                Some(s.running.start_ms),
            );
        }
    }

    /// ジョブが書き換えていない(まだ書き換わって見えない)出力。存在しないものも含む。
    /// ディレクトリは、あればよい(中のファイルを書き換えても mtime が変わらないため)。
    fn stale_outputs(&self, r: &Running) -> Vec<String> {
        r.outputs_before
            .iter()
            .filter(|(o, before)| match crate::hash::stat(&self.ws.view(o)) {
                Ok(Some((_, _, true))) => false,
                Ok(Some((mtime, size, false))) => *before == Some((mtime, size)),
                _ => true,
            })
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// 出力を待っているジョブを見て、書き換わったものは成功、期限を過ぎたものは失敗にする。
    fn check_settling(&mut self) {
        let now = Instant::now();
        let names: Vec<String> = self.settling.keys().cloned().collect();
        for name in names {
            let stale = self.stale_outputs(&self.settling[&name].running);
            if stale.is_empty() {
                let s = self.settling.remove(&name).expect("settling");
                self.succeed(&name, s.running, s.duration, s.code);
            } else if now >= self.settling[&name].deadline {
                let s = self.settling.remove(&name).expect("settling");
                let _ = self.state.remove(&name);
                let why = format!(
                    "exited with 0 but did not update its output{} {} within {}s",
                    if stale.len() == 1 { "" } else { "s" },
                    stale.join(", "),
                    self.opts.output_wait.as_secs()
                );
                self.complete(
                    &name,
                    JobStatus::Failed,
                    s.duration,
                    s.code,
                    Some(why),
                    Some(s.running.start_ms),
                );
            }
        }
    }

    /// 出力が変わった: 沈黙の計測をやり直す。
    fn saw_output(&mut self, name: &str) {
        if let Some(r) = self.running.get_mut(name) {
            r.last_output = Instant::now();
            r.warned_silence = false;
        }
    }

    fn watch_running(&mut self) {
        let now = Instant::now();
        let check_input = now.duration_since(self.last_input_check) >= INPUT_CHECK_EVERY;
        if check_input {
            self.last_input_check = now;
        }
        let mut events = Vec::new();
        for (name, r) in &mut self.running {
            if let Some(at) = r.cancel_at
                && now.duration_since(at) > KILL_GRACE
            {
                exec::kill(&r.spawned, true);
            }
            let silent = now.duration_since(r.last_output);
            if !r.warned_silence && silent >= self.opts.silence_warning {
                r.warned_silence = true;
                events.push(Event::Silent {
                    name: name.clone(),
                    for_ms: u64::try_from(silent.as_millis()).unwrap_or(u64::MAX),
                });
            }
            if check_input && r.cancel_at.is_none() {
                let detail = exec::waiting_for_input(&r.spawned);
                if detail.is_some() != r.waiting_input {
                    r.waiting_input = detail.is_some();
                    events.push(Event::InputWait {
                        name: name.clone(),
                        waiting: r.waiting_input,
                        detail: detail.unwrap_or_default(),
                    });
                }
            }
        }
        for e in events {
            self.bus.emit(e);
        }
    }

    fn exited(
        &mut self,
        name: &str,
        code: Option<i32>,
        signal: Option<i32>,
        error: Option<String>,
    ) {
        let Some(r) = self.running.remove(name) else {
            return;
        };
        let t = self.target(name).clone();
        if let Some(p) = &t.pool
            && let Some(n) = self.pool_use.get_mut(p)
        {
            *n -= 1;
        }
        if r.waiting_input {
            self.bus.emit(Event::InputWait {
                name: name.to_string(),
                waiting: false,
                detail: String::new(),
            });
        }
        let duration = u64::try_from(r.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        // 監視で見つけた、宣言されていない読み込みは提案するだけ(判定には使わない)。
        let undeclared = match &self.opts.after_job {
            Some(f) => f(&t, &self.run),
            None => Vec::new(),
        };
        if !undeclared.is_empty() {
            self.message(
                "info",
                &format!(
                    "{name} read {} file(s) not declared as inputs; `fm complete -n` shows them",
                    undeclared.len()
                ),
            );
        }
        if r.cancel_at.is_some() {
            let _ = self.state.remove(name);
            self.complete(
                name,
                JobStatus::Cancelled,
                duration,
                code,
                Some("stopped".into()),
                Some(r.start_ms),
            );
            return;
        }
        if code != Some(0) {
            let why = match (code, signal, error) {
                (_, _, Some(e)) => e,
                (Some(c), _, _) => format!("exit code {c}"),
                (None, Some(s), _) => format!("terminated by signal {s}"),
                _ => "failed".into(),
            };
            let _ = self.state.remove(name);
            self.complete(
                name,
                JobStatus::Failed,
                duration,
                code,
                Some(why),
                Some(r.start_ms),
            );
            return;
        }
        // 宣言した出力は、すべてこのジョブが書き換えていなければならない。遅れて見えることが
        // あるので、まだなら少し待つ(待つ間もほかのジョブは進む)。
        if !self.stale_outputs(&r).is_empty() {
            self.message(
                "debug",
                &format!("{name}: waiting for its outputs to be updated"),
            );
            let deadline = Instant::now() + self.opts.output_wait;
            self.settling.insert(
                name.to_string(),
                Settling {
                    running: r,
                    duration,
                    code,
                    deadline,
                },
            );
            return;
        }
        self.succeed(name, r, duration, code);
    }

    /// 終了コード 0 で終わり、出力もそろった: 記録を書いて完了にする。
    fn succeed(&mut self, name: &str, r: Running, duration: u64, code: Option<i32>) {
        let t = self.target(name).clone();
        if t.kind != Kind::Managed {
            let mut rec = make_record(self.ws, &t, &self.cache, duration);
            rec.params = crate::state::param_values(&self.graph, &t);
            if let Err(e) = self.state.put(name, rec) {
                self.message("error", &format!("cannot write state: {e:#}"));
            }
        }
        if t.kind != Kind::Managed {
            self.nodes.get_mut(name).expect("node").ran = true;
        }
        if t.kind == Kind::Managed {
            self.record_job(name, JobStatus::Ok, duration, code, None, Some(r.start_ms));
            self.expand_managed(name, duration, r.start_ms);
            return;
        }
        self.complete(name, JobStatus::Ok, duration, code, None, Some(r.start_ms));
    }

    /// ManagedTarget の Run が成功した: Enable 要求から子を作り、完了を子に委ねる。
    fn expand_managed(&mut self, name: &str, duration: u64, start_ms: u64) {
        let file = self.run.enable_path(name);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let lines: Vec<String> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(String::from)
            .collect();
        if self.apply_enables(name, &lines, duration, start_ms) {
            // 次回、入力が変わっていなければこの要求を使う。
            let t = self.target(name).clone();
            let mut rec = make_record(self.ws, &t, &self.cache, duration);
            rec.params = crate::state::param_values(&self.graph, &t);
            rec.enables = lines;
            if let Err(e) = self.state.put(name, rec) {
                self.message("error", &format!("cannot write state: {e:#}"));
            }
        }
    }

    /// Enable の要求から子を作る。要求を受け付けたら true。
    fn apply_enables(
        &mut self,
        name: &str,
        lines: &[String],
        duration: u64,
        start_ms: u64,
    ) -> bool {
        let mut requests = Vec::new();
        for line in lines {
            let words: Vec<String> = line.split('\t').map(String::from).collect();
            match fm_lang::parse_enable_args(&words) {
                Ok(r) => requests.push(r),
                Err(e) => {
                    let msg = format!("invalid Enable request '{line}': {e}");
                    self.complete(
                        name,
                        JobStatus::Failed,
                        duration,
                        Some(0),
                        Some(msg),
                        Some(start_ms),
                    );
                    return false;
                }
            }
        }
        if requests.is_empty() {
            // Run の結果は記録済みなので、履歴を重複させない。
            self.nodes.get_mut(name).expect("node").own_done = true;
            let status = if self.nodes[name].reused {
                JobStatus::UpToDate
            } else {
                JobStatus::Ok
            };
            self.complete(
                name,
                status,
                duration,
                Some(0),
                Some("enabled nothing".into()),
                Some(start_ms),
            );
            return true;
        }
        let result = fm_lang::instantiate(&self.graph, name, &requests, &self.ws.root);
        let inst = match result {
            Ok(i) => i,
            Err(diags) => {
                let msg = diags
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                self.complete(
                    name,
                    JobStatus::Failed,
                    duration,
                    Some(0),
                    Some(msg),
                    Some(start_ms),
                );
                return false;
            }
        };
        // 生成した子を履歴に残す(テキスト)。
        let mut record = format!("# children generated by {name} in run {}\n", self.run.id);
        for t in &inst.targets {
            record.push_str(&format!("{}\n", t.name));
            for r in &t.run {
                record.push_str(&format!("    {r}\n"));
            }
        }
        let _ = std::fs::write(self.run.managed_path(name), record);
        let children = Graph {
            targets: inst.targets.clone(),
            ..Graph::default()
        };
        let _ = std::fs::write(self.run.managed_graph_path(name), children.to_text());

        let names: BTreeSet<String> = inst.targets.iter().map(|t| t.name.clone()).collect();
        let infos = inst.targets.iter().map(TargetInfo::from_target).collect();
        self.graph.targets.extend(inst.targets);
        self.graph.symbols.extend(inst.symbols);
        // 子が参照する、まだ対象になっていないターゲットも加える。
        let mut extra = self
            .graph
            .closure(&names.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        extra.retain(|n| !self.nodes.contains_key(n));
        self.bus.emit(Event::TargetsAdded {
            parent: name.to_string(),
            targets: infos,
        });
        let node = self.nodes.get_mut(name).expect("node");
        node.own_done = true;
        node.status = None;
        node.remaining = names.len();
        node.dependents.retain(|d| !names.contains(d));
        self.add_nodes(&extra);
        for c in &names {
            self.nodes
                .get_mut(c)
                .expect("child")
                .dependents
                .push(name.to_string());
        }
        true
    }

    fn record_job(
        &self,
        name: &str,
        status: JobStatus,
        duration: u64,
        code: Option<i32>,
        reason: Option<String>,
        start_ms: Option<u64>,
    ) {
        let end = now_ms();
        self.run.record(&JobRecord {
            name: name.to_string(),
            status,
            start_ms: start_ms.unwrap_or(end),
            end_ms: end,
            duration_ms: duration,
            exit_code: code,
            reason,
        });
    }

    fn complete(
        &mut self,
        name: &str,
        status: JobStatus,
        duration: u64,
        code: Option<i32>,
        reason: Option<String>,
        start_ms: Option<u64>,
    ) {
        let t = self.target(name).clone();
        let aggregate = t.run.is_empty();
        let managed_done = self.nodes[name].own_done;
        // 子をまとめるだけの親と、Run の結果を記録済みの ManagedTarget は、履歴を重複させない。
        let quiet = (aggregate && status.is_success()) || (managed_done && status == JobStatus::Ok);
        if !quiet {
            self.record_job(name, status, duration, code, reason.clone(), start_ms);
        }
        self.nodes.get_mut(name).expect("node").status = Some(status);
        if !aggregate {
            self.counts.add(status);
        }
        if status == JobStatus::Failed || status == JobStatus::Cancelled {
            // 依存するジョブは release で飛ばす。依存しない別の木はそのまま進める。
            self.failed.push(name.to_string());
        }
        self.bus.emit(Event::JobFinished {
            name: name.to_string(),
            status,
            at_ms: now_ms(),
            duration_ms: duration,
            exit_code: code,
            reason,
        });
        self.release(name, status);
    }

    fn release(&mut self, name: &str, status: JobStatus) {
        let dependents = std::mem::take(&mut self.nodes.get_mut(name).expect("node").dependents);
        let t = self.target(name).clone();
        for d in dependents {
            let parent_of_me = t.parent.as_deref() == Some(d.as_str());
            let dn = self.nodes.get_mut(&d).expect("dependent");
            if dn.status.is_some_and(JobStatus::is_done) {
                continue;
            }
            if !status.is_success() {
                if parent_of_me || dn.own_done {
                    // 親は子が全部終わってから「失敗」として終わる。
                    dn.child_failed
                        .get_or_insert_with(|| format!("child {name} {}", status.as_str()));
                } else {
                    // 上流が失敗したら、下流は実行しない。
                    dn.remaining = dn.remaining.saturating_sub(1);
                    let reason = format!("dependency {name} {}", status.as_str());
                    self.skip(&d, reason);
                    continue;
                }
            }
            dn.remaining = dn.remaining.saturating_sub(1);
            if dn.remaining == 0 {
                self.push_ready(&d);
            }
        }
    }

    fn skip(&mut self, name: &str, reason: String) {
        if self.nodes[name].status.is_some_and(JobStatus::is_done) {
            return;
        }
        self.nodes.get_mut(name).expect("node").status = Some(JobStatus::Skipped);
        if !self.target(name).run.is_empty() {
            self.counts.add(JobStatus::Skipped);
        }
        self.record_job(
            name,
            JobStatus::Skipped,
            0,
            None,
            Some(reason.clone()),
            None,
        );
        self.bus.emit(Event::JobFinished {
            name: name.to_string(),
            status: JobStatus::Skipped,
            at_ms: now_ms(),
            duration_ms: 0,
            exit_code: None,
            reason: Some(reason),
        });
        self.release(name, JobStatus::Skipped);
    }

    fn message(&self, level: &str, text: &str) {
        self.bus.emit(Event::Message {
            level: level.into(),
            text: text.into(),
        });
    }

    fn finish(mut self, targets: &[String]) -> anyhow::Result<Outcome> {
        // 停止などで着手しなかったもの。
        let pending: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, n)| !n.status.is_some_and(JobStatus::is_done))
            .map(|(k, _)| k.clone())
            .collect();
        let mut pending = pending;
        pending.sort_by_key(|n| self.target(n).order);
        for n in pending {
            self.skip(&n, "not started".into());
        }
        let ok = self.failed.is_empty();
        let finished_ms = now_ms();
        self.bus.emit(Event::RunFinished {
            ok,
            at_ms: finished_ms,
            counts: self.counts,
        });
        self.run.finish(&Summary {
            id: self.run.id.clone(),
            targets: targets.to_vec(),
            started_ms: self.started_ms,
            finished_ms,
            ok,
            counts: self.counts,
        })?;
        Ok(Outcome {
            run_id: self.run.id.clone(),
            ok,
            counts: self.counts,
            failed: self.failed,
            log_dir: self.run.path.join("logs"),
        })
    }
}

/// 選んだジョブに行った操作の結果。できないものが混ざっていても、できるものは行う。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub done: Vec<String>,
    /// できなかったジョブと、その理由。
    pub skipped: Vec<(String, String)>,
}

/// ブランチの範囲外のジョブ(動かさず、今の結果を使う)。
pub const FIXED: &str = "outside this branch's scope; it keeps its result and does not run here";

/// 対象のジョブと、作られた子(それを作る ManagedTarget つき)。
type Picked = (Vec<String>, Vec<(String, String)>);

/// 名前(ジョブ・namespace・glob・作られた子)から、対象のジョブを集める。知らない名前はエラー。
fn pick(
    ws: &Workspace,
    graph: &Graph,
    names: &[String],
    out: &mut Applied,
) -> anyhow::Result<Picked> {
    let scope = crate::branch::current(ws).map(|b| b.targets);
    let fixed = |n: &String| scope.as_ref().is_some_and(|s| !s.contains(n));
    let mut jobs = BTreeSet::new();
    let mut children = Vec::new();
    for name in names {
        for n in crate::branch::scope_targets(graph, std::slice::from_ref(name))? {
            // 作られた子は、名前としては通るが中間表現にはない。
            match graph.managed_ancestor(&n) {
                Some(a) if graph.target(&n).is_none() => children.push((n.clone(), a.to_string())),
                _ => {
                    jobs.insert(n);
                }
            }
        }
    }
    jobs.retain(|n| graph.target(n).is_some_and(|t| !t.run.is_empty()));
    let (no, yes): (Vec<String>, Vec<String>) = jobs.into_iter().partition(fixed);
    out.skipped
        .extend(no.into_iter().map(|n| (n, FIXED.to_string())));
    children.retain(|(n, a)| {
        if fixed(a) {
            out.skipped.push((n.clone(), FIXED.to_string()));
        }
        !fixed(a)
    });
    Ok((yes, children))
}

/// 今のファイルの状態を、ジョブの結果として認める(実行せずに最新にする)。
///
/// 出力がないものなど、できないジョブは飛ばして理由を返す。
pub fn accept(ws: &Workspace, graph: &Graph, names: &[String]) -> anyhow::Result<Applied> {
    let mut out = Applied::default();
    let (jobs, children) = pick(ws, graph, names, &mut out)?;
    for (n, a) in children {
        let why = format!("made by {a} when it runs; accept {a} instead");
        out.skipped.push((n, why));
    }
    let mut state = StateDb::open(&ws.state_dir())?;
    let cache = HashCache::new(state.known_sigs(&ws.root));
    for name in jobs {
        let t = graph.target(&name).expect("picked from the graph");
        let _lock = match crate::lock::JobLock::try_acquire(ws, &name, "fm accept")? {
            crate::lock::TryLock::Acquired(l) => l,
            crate::lock::TryLock::Held(by) => {
                out.skipped.push((name, format!("running in {by}")));
                continue;
            }
        };
        if let Some((_, o)) = t.outputs.iter().find(|(_, o)| !ws.view(o).exists()) {
            let why = format!("no output {o} yet; run it instead");
            out.skipped.push((name, why));
            continue;
        }
        state.refresh(&name);
        let old = state.get(&name).cloned();
        let mut rec = make_record(ws, t, &cache, old.as_ref().map_or(0, |r| r.duration_ms));
        rec.params = crate::state::param_values(graph, t);
        if let Some(o) = old {
            rec.finished_ms = o.finished_ms;
            rec.enables = o.enables;
        }
        state.put(&name, rec)?;
        out.done.push(name);
    }
    Ok(out)
}

/// ジョブに「変わった」と印を付け、次の実行で動くようにする(ここでは実行しない)。`accept` の逆。
///
/// 宣言していない入力が変わったときや、乱数などで結果を取り直したいときに、利用者が明示して使う。
/// `names` は `accept` と同じ。作られた子は、それを作る ManagedTarget にも付ける(親が動かないと、子も
/// 動かないため)。できないジョブは飛ばして理由を返す。
pub fn mark_changed(ws: &Workspace, graph: &Graph, names: &[String]) -> anyhow::Result<Applied> {
    let mut out = Applied::default();
    let (jobs, children) = pick(ws, graph, names, &mut out)?;
    let mut all: BTreeSet<String> = jobs.into_iter().collect();
    for (n, a) in children {
        all.extend([n, a]);
    }
    let mut state = StateDb::open(&ws.state_dir())?;
    for name in all {
        // 動いている最中に付けた印は、終わったときの記録で消えてしまう。
        let _lock = match crate::lock::JobLock::try_acquire(ws, &name, "fm mark-changed")? {
            crate::lock::TryLock::Acquired(l) => l,
            crate::lock::TryLock::Held(by) => {
                out.skipped.push((name, format!("running in {by}")));
                continue;
            }
        };
        state.refresh(&name);
        match state.get(&name).cloned() {
            Some(mut rec) => {
                rec.marked = true;
                state.put(&name, rec)?;
                out.done.push(name);
            }
            None => {
                let why = "no successful result yet, so it runs anyway".to_string();
                out.skipped.push((name, why));
            }
        }
    }
    Ok(out)
}

/// 実行する理由を、分かる範囲で具体的にする(コマンドが変わったなら、どのパラメータか)。
fn explain(
    graph: &Graph,
    t: &Target,
    rec: Option<&crate::state::Record>,
    reason: String,
) -> String {
    if reason == crate::state::COMMAND_CHANGED
        && let Some(r) = rec
        && let Some(why) = crate::state::changed_params(graph, t, r)
    {
        return why;
    }
    reason
}

pub fn load_or_compile(ws: &Workspace) -> Result<(Graph, bool), Vec<fm_lang::Diag>> {
    match crate::workspace::load_graph(ws) {
        Ok(Some(g)) => Ok((g, false)),
        Ok(None) => crate::workspace::compile(ws).map(|c| (c.graph, true)),
        Err(e) => Err(vec![fm_lang::Diag::error(None, format!("{e:#}"))]),
    }
}
