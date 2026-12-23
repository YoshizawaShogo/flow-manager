//! GUI が表示するデータ。実行中なら セッション(`.fm/run-<uid>.sock`)からのイベント、そうでなければ
//! 中間表現と最新の実行履歴から作る。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use fm_engine::events::{Event, JobStatus, TargetInfo};
use fm_engine::hash::now_ms;
use fm_engine::{Workspace, history, session};

const KEEP_LINES: usize = 2000;

/// 接続係スレッドからの知らせ。
pub enum Feed {
    Connected,
    Event(Box<Event>),
    Disconnected,
    /// fm の記録が動いた(ほかの画面が確かめ直した場合を含む)か、読み直しを頼まれた。
    Moved {
        /// 今実行したら動くジョブと理由。
        changed: BTreeMap<String, String>,
        /// 成功した記録のあるジョブ(履歴になくても、済んでいる)。
        done: Vec<String>,
        /// 図のもとの Flowfile が、そのあとで変わっていれば、その説明。
        stale: Vec<String>,
    },
}

/// 履歴をさかのぼる実行の数(TUI と同じ)。
const HISTORY_DEPTH: usize = 30;

/// ジョブやグループの、画面に出す状態(考え方は TUI と同じ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Status(JobStatus),
    /// 前回は成功したが、そのあとで入力などが変わった。次の実行で動く。
    Changed,
    /// ManagedTarget が前に作ったジョブで、次も作られるか分からない(TUI の `?` と同じ)。
    Undecided,
}

impl Shown {
    /// グループのまとめで、どれを代表にするか(大きいほど目立たせる)。
    fn rank(self) -> u8 {
        match self {
            Shown::Status(JobStatus::Failed | JobStatus::Cancelled) => 8,
            Shown::Status(JobStatus::Running) => 7,
            Shown::Status(JobStatus::Queued) => 6,
            Shown::Status(JobStatus::Skipped) => 5,
            Shown::Changed => 4,
            // まとめは、今あるはずのジョブで決める(親が動くなら、親の ↻ が出る)。
            Shown::Undecided => 0,
            Shown::Status(JobStatus::Waiting) => 2,
            Shown::Status(JobStatus::Ok | JobStatus::UpToDate) => 1,
        }
    }
}

pub struct Model {
    pub ws: Workspace,
    pub infos: Vec<TargetInfo>,
    /// ジョブの一覧が変わるたびに増える(図を作り直す目印)。
    pub generation: u64,
    /// 今実行したら動くジョブと理由。
    pub changed: BTreeMap<String, String>,
    /// ManagedTarget ごとの、最後に動いたときに作った子。
    made: fm_engine::managed::Made,
    /// Flowfile が変わっていて、図が古いかもしれない理由。
    pub stale: Vec<String>,
    pub tree: Vec<fm_engine::tree::TreeNode>,
    pub status: HashMap<String, JobStatus>,
    pub start_ms: HashMap<String, u64>,
    pub end_ms: HashMap<String, u64>,
    pub reasons: HashMap<String, String>,
    pub output: HashMap<String, VecDeque<String>>,
    pub run_id: Option<String>,
    pub live: bool,
    pub finished: Option<bool>,
    pub messages: Vec<(String, String)>,
    /// ブランチなら、そこで動かせるジョブ。ほかは本体から引き継いだ結果に固定されている。
    scope: Option<BTreeSet<String>>,
    /// 手放したら、裏のスレッドを止める(ブランチを移るたびに増え続けないように)。
    alive: Arc<AtomicBool>,
    feed: Receiver<Feed>,
    reread: Sender<()>,
}

impl Drop for Model {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl Model {
    /// ブランチの範囲外で、動かないジョブか。
    pub fn is_fixed(&self, name: &str) -> bool {
        let fixed = |s| fm_engine::branch::is_fixed(s, &self.infos, name);
        self.scope.as_ref().is_some_and(fixed)
    }

    pub fn new(ws: Workspace, ctx: &eframe::egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let (reread, asked) = mpsc::channel();
        watch(ws.clone(), tx.clone(), asked, ctx.clone());
        let ctx = ctx.clone();
        let ws2 = ws.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let going = Arc::clone(&alive);
        // 接続係: 動いているセッションがあればつなぎ、イベントを流す。終わったら待ち直す。
        std::thread::spawn(move || {
            while going.load(Ordering::SeqCst) {
                if let Some(mut stream) = session::connect(&ws2)
                    && session::send(&mut stream, &session::Request::Subscribe).is_ok()
                {
                    if tx.send(Feed::Connected).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    for env in session::notices(stream) {
                        let session::Notice::Run { event } = env.event else {
                            continue;
                        };
                        if tx.send(Feed::Event(Box::new(event))).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                    if tx.send(Feed::Disconnected).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let mut m = Self {
            ws,
            infos: Vec::new(),
            generation: 0,
            changed: BTreeMap::new(),
            made: Default::default(),
            stale: Vec::new(),
            tree: Vec::new(),
            status: HashMap::new(),
            start_ms: HashMap::new(),
            end_ms: HashMap::new(),
            reasons: HashMap::new(),
            output: HashMap::new(),
            run_id: None,
            live: false,
            finished: None,
            messages: Vec::new(),
            scope: None,
            alive,
            feed: rx,
            reread,
        };
        m.reload();
        m
    }

    /// 読み直す(窓に戻ってきたときなど)。表示を新しくするだけで、`fm build` はしない(それは TUI の Reload)。
    pub fn reread(&mut self) {
        let _ = self.reread.send(());
    }

    /// 中間表現と実行履歴から読み直す。
    pub fn reload(&mut self) {
        self.scope = fm_engine::branch::current(&self.ws).map(|b| b.targets);
        if let Ok(Some(g)) = fm_engine::load_graph(&self.ws) {
            self.set_infos(g.targets.iter().map(TargetInfo::from_target).collect());
        }
        self.status.clear();
        self.start_ms.clear();
        self.end_ms.clear();
        self.reasons.clear();
        let runs: Vec<_> = history::runs(&self.ws)
            .into_iter()
            .take(HISTORY_DEPTH)
            .collect();
        let Some((id, latest)) = runs.first() else {
            return;
        };
        // ジョブごとに、いちばん新しい実行での結果を使う。時刻は最新の実行のものだけ(Timeline 用)。
        let mut infos = self.infos.clone();
        for (k, (_, path)) in runs.iter().enumerate() {
            for j in history::read_jobs(path) {
                if self.status.contains_key(&j.name) {
                    continue;
                }
                // ManagedTarget が実行時に生成した子は中間表現にないので、履歴から親の下に足す。
                if !infos.iter().any(|i| i.name == j.name) {
                    let parent = j.name.rsplit_once('.').map(|(p, _)| p.to_string());
                    let Some(parent) = parent.filter(|p| infos.iter().any(|i| &i.name == p)) else {
                        continue;
                    };
                    let order = infos.iter().map(|i| i.order).max().unwrap_or(0) + 1;
                    infos.push(TargetInfo {
                        name: j.name.clone(),
                        parent: Some(parent),
                        deps: Vec::new(),
                        order,
                        managed: false,
                        has_run: true,
                    });
                }
                self.status.insert(j.name.clone(), j.status);
                if k == 0
                    && matches!(
                        j.status,
                        JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
                    )
                {
                    self.start_ms.insert(j.name.clone(), j.start_ms);
                    self.end_ms.insert(j.name.clone(), j.end_ms);
                }
                if let Some(r) = j.reason {
                    self.reasons.insert(j.name, r);
                }
            }
        }
        self.made = fm_engine::managed::last_made(&runs, &infos);
        self.finished = history::read_summary(latest).map(|s| s.ok);
        self.run_id = Some(id.clone());
        if infos.len() != self.infos.len() {
            self.set_infos(infos);
        }
    }

    fn set_infos(&mut self, infos: Vec<TargetInfo>) {
        self.generation += 1;
        self.tree = fm_engine::tree::build(&fm_engine::tree::display_order(&infos));
        self.infos = infos;
    }

    /// 届いたイベントを反映する。fm の記録が動いていたら true。
    pub fn poll(&mut self) -> bool {
        let mut moved = false;
        while let Ok(f) = self.feed.try_recv() {
            match f {
                Feed::Connected => self.live = true,
                Feed::Disconnected => {
                    self.live = false;
                    self.reload();
                }
                Feed::Event(e) => self.apply(*e),
                Feed::Moved {
                    changed,
                    done,
                    stale,
                } => {
                    moved = true;
                    self.stale = stale;
                    self.changed = changed;
                    // 実行中の状態はイベントの方が新しいので、履歴では上書きしない。
                    if !(self.live && self.finished.is_none()) {
                        self.reload();
                    }
                    for n in done {
                        if self.infos.iter().any(|i| i.name == n) {
                            self.status.entry(n).or_insert(JobStatus::UpToDate);
                        }
                    }
                }
            }
        }
        moved
    }

    fn apply(&mut self, e: Event) {
        match e {
            Event::RunStarted {
                run_id, targets, ..
            } => {
                self.run_id = Some(run_id);
                self.finished = None;
                // この実行に含まれないジョブは、前の結果のまま。
                for t in &targets {
                    self.status.remove(&t.name);
                }
                self.start_ms.clear();
                self.end_ms.clear();
                self.reasons.clear();
                self.output.clear();
                self.messages.clear();
                // 実行対象外のターゲットも表示したいので、中間表現の一覧に足す形にする。
                let mut infos = self.infos.clone();
                for t in targets {
                    if !infos.iter().any(|i| i.name == t.name) {
                        infos.push(t);
                    }
                }
                self.set_infos(infos);
            }
            Event::TargetsAdded { parent, targets } => {
                for t in &targets {
                    let p = t.parent.clone().unwrap_or_else(|| parent.clone());
                    self.made.entry(p).or_default().insert(t.name.clone());
                }
                let mut infos = self.infos.clone();
                infos.extend(targets);
                self.set_infos(infos);
            }
            Event::JobQueued { name } => {
                self.status.insert(name, JobStatus::Queued);
            }
            Event::JobStarted { name, at_ms } => {
                self.changed.remove(&name);
                if self.infos.iter().any(|i| i.managed && i.name == name) {
                    self.made.insert(name.clone(), Default::default());
                }
                self.status.insert(name.clone(), JobStatus::Running);
                self.start_ms.insert(name, at_ms);
            }
            Event::JobOutput { name, line } => {
                let buf = self.output.entry(name).or_default();
                buf.push_back(line);
                if buf.len() > KEEP_LINES {
                    buf.pop_front();
                }
            }
            Event::JobFinished {
                name,
                status,
                at_ms,
                reason,
                ..
            } => {
                if status.is_success() {
                    self.changed.remove(&name);
                }
                self.status.insert(name.clone(), status);
                if self.start_ms.contains_key(&name) {
                    self.end_ms.insert(name.clone(), at_ms);
                }
                if let Some(r) = reason {
                    self.reasons.insert(name, r);
                }
            }
            Event::Message { level, text } => {
                if level != "debug" {
                    self.messages.push((level, text));
                }
            }
            Event::InputWait {
                name,
                waiting: true,
                detail,
            } => {
                self.messages.push((
                    "warning".into(),
                    format!("{name} may be waiting for input: {detail}"),
                ));
            }
            Event::RunFinished { ok, .. } => self.finished = Some(ok),
            _ => {}
        }
    }

    /// 画面に出す状態。「変わった」は、前回成功したものにだけ出す。
    pub fn shown(&self, name: &str) -> Shown {
        let s = self.status_of(name);
        let undecided = || {
            fm_engine::managed::undecided(&self.infos, &self.changed, &self.made, name).is_some()
        };
        if s.is_success() && undecided() {
            Shown::Undecided
        } else if s.is_success() && self.changed.contains_key(name) {
            Shown::Changed
        } else {
            Shown::Status(s)
        }
    }

    /// まとめて見たときの状態。
    pub fn shown_all<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Shown {
        names
            .into_iter()
            .map(|n| self.shown(n))
            .max_by_key(|s| s.rank())
            .unwrap_or(Shown::Status(JobStatus::Waiting))
    }

    /// `name` がグループ(同じ名前のジョブがない namespace)なら、その中のジョブ。
    pub fn group_jobs(&self, name: &str) -> Option<Vec<String>> {
        if self.infos.iter().any(|i| i.name == name) {
            return None;
        }
        let prefix = format!("{name}.");
        let jobs = self.infos.iter().filter(|i| i.name.starts_with(&prefix));
        Some(jobs.map(|i| i.name.clone()).collect())
    }

    pub fn status_of(&self, name: &str) -> JobStatus {
        self.status.get(name).copied().unwrap_or(JobStatus::Waiting)
    }

    /// ジョブの出力。実行中のものはイベントから、そうでなければ履歴のログから。
    pub fn log_of(&self, name: &str) -> Vec<String> {
        if let Some(buf) = self.output.get(name) {
            return buf.iter().cloned().collect();
        }
        for (_, path) in history::runs(&self.ws).into_iter().take(30) {
            if let Ok(text) = std::fs::read_to_string(path.join("logs").join(format!("{name}.log")))
            {
                return text.lines().map(String::from).collect();
            }
        }
        Vec::new()
    }

    /// タイムライン用: (名前, 開始, 終了)。実行中のものは今を終了とする。
    pub fn spans(&self) -> Vec<(String, u64, u64)> {
        let now = now_ms();
        let mut v: Vec<(String, u64, u64)> = self
            .start_ms
            .iter()
            .map(|(n, s)| (n.clone(), *s, self.end_ms.get(n).copied().unwrap_or(now)))
            .collect();
        v.sort_by_key(|(n, s, _)| (*s, n.clone()));
        v
    }
}

/// fm の記録が動いたら、確かめ直して知らせる。
///
/// 見るのは fm 自身の数個のファイルの時刻だけで、入力ファイルは監視しない。続けて動いている間は待ち、
/// 1 回分落ち着いてから確かめる。`asked` に届いたら、動いていなくても確かめる。
fn watch(ws: Workspace, tx: Sender<Feed>, asked: Receiver<()>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let mut handled = None;
        let mut last = fm_engine::check::stamp(&ws);
        loop {
            let now = fm_engine::check::stamp(&ws);
            if now == last && handled.as_ref() != Some(&now) {
                let checked = fm_engine::check::check(&ws).unwrap_or_default();
                handled = Some(now.clone());
                let graph = fm_engine::load_graph(&ws).ok().flatten();
                let moved = Feed::Moved {
                    changed: checked.outdated,
                    done: checked.last_ran.into_keys().collect(),
                    stale: graph.map_or(Vec::new(), |g| fm_engine::stale_reasons(&ws, &g)),
                };
                if tx.send(moved).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            last = now;
            match asked.recv_timeout(Duration::from_millis(500)) {
                Ok(()) => handled = None,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
}
