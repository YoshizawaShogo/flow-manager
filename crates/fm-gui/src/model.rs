//! GUI が表示するデータ。実行中なら `.fm/run.sock` からのイベント、そうでなければ
//! 中間表現と最新の実行履歴から作る。

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use fm_engine::events::{Event, JobStatus, TargetInfo};
use fm_engine::hash::now_ms;
use fm_engine::{Workspace, history, session};

use crate::layout::{self, Pos};

const KEEP_LINES: usize = 2000;

/// 接続係スレッドからの知らせ。
pub enum Feed {
    Connected,
    Event(Box<Event>),
    Disconnected,
}

pub struct Model {
    pub ws: Workspace,
    pub infos: Vec<TargetInfo>,
    pub positions: HashMap<String, Pos>,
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
    feed: Receiver<Feed>,
}

impl Model {
    pub fn new(ws: Workspace, ctx: &eframe::egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let ws2 = ws.clone();
        // 接続係: 動いているセッションがあればつなぎ、イベントを流す。終わったら待ち直す。
        std::thread::spawn(move || {
            loop {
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
            positions: HashMap::new(),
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
            feed: rx,
        };
        m.reload();
        m
    }

    /// 中間表現と最新の実行履歴から読み直す。
    pub fn reload(&mut self) {
        if let Ok(Some(g)) = fm_engine::load_graph(&self.ws) {
            self.set_infos(g.targets.iter().map(TargetInfo::from_target).collect());
        }
        self.status.clear();
        self.start_ms.clear();
        self.end_ms.clear();
        self.reasons.clear();
        if let Some((id, path)) = history::runs(&self.ws).into_iter().next() {
            let jobs = history::read_jobs(&path);
            // ManagedTarget が実行時に生成した子は中間表現にないので、履歴から親の下に足す。
            let mut infos = self.infos.clone();
            for j in &jobs {
                if infos.iter().any(|i| i.name == j.name) {
                    continue;
                }
                let parent = j
                    .name
                    .rsplit_once('.')
                    .map(|(p, _)| p.to_string())
                    .filter(|p| infos.iter().any(|i| &i.name == p));
                if parent.is_some() {
                    let order = infos.iter().map(|i| i.order).max().unwrap_or(0) + 1;
                    infos.push(TargetInfo {
                        name: j.name.clone(),
                        parent,
                        deps: Vec::new(),
                        order,
                        managed: false,
                        has_run: true,
                    });
                }
            }
            if infos.len() != self.infos.len() {
                self.set_infos(infos);
            }
            for j in jobs {
                self.status.insert(j.name.clone(), j.status);
                if matches!(
                    j.status,
                    JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
                ) {
                    self.start_ms.insert(j.name.clone(), j.start_ms);
                    self.end_ms.insert(j.name.clone(), j.end_ms);
                }
                if let Some(r) = j.reason {
                    self.reasons.insert(j.name, r);
                }
            }
            self.finished = history::read_summary(&path).map(|s| s.ok);
            self.run_id = Some(id);
        }
    }

    fn set_infos(&mut self, infos: Vec<TargetInfo>) {
        self.positions = layout::layout(&infos);
        self.tree = fm_engine::tree::build(&fm_engine::tree::display_order(&infos));
        self.infos = infos;
    }

    /// 届いたイベントを反映する。
    pub fn poll(&mut self) {
        while let Ok(f) = self.feed.try_recv() {
            match f {
                Feed::Connected => self.live = true,
                Feed::Disconnected => {
                    self.live = false;
                    self.reload();
                }
                Feed::Event(e) => self.apply(*e),
            }
        }
    }

    fn apply(&mut self, e: Event) {
        match e {
            Event::RunStarted {
                run_id, targets, ..
            } => {
                self.run_id = Some(run_id);
                self.finished = None;
                self.status.clear();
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
            Event::TargetsAdded { targets, .. } => {
                let mut infos = self.infos.clone();
                infos.extend(targets);
                self.set_infos(infos);
            }
            Event::JobQueued { name } => {
                self.status.insert(name, JobStatus::Queued);
            }
            Event::JobStarted { name, at_ms } => {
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
