//! TUI の状態と、イベントによる更新。
//!
//! `App::update` は I/O をしない。状態を変え、実行してほしい処理([`Effect`])を返すだけ。
//! 描画は `view` が状態から行う。テストはイベントを流して状態と Effect を確かめる。

use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet, VecDeque};

use fm_engine::events::{Event, JobStatus, TargetInfo};
use fm_engine::link::{Message as Link, Selection};
use fm_engine::managed::{self, Undecided};
use fm_engine::merge::{Change, MAIN, OnConflict};
use fm_engine::session::{Notice as SessionNotice, Request, RunRequest};
pub use fm_engine::tree::Pick;
use fm_engine::tree::{self, TreeNode};
use ratatui::crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};

use super::keys;
use super::shell::Shell;
use super::view::{self, Areas, Button};

/// ジョブごとに覚えておく出力の行数。
const KEEP_LINES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Tree,
    Notices,
    /// 右ペイン(入力・シェル)にキーを渡す。
    Terminal,
}

/// 右ペインの表示。種類ごとに 1 つだけ(ありえない組み合わせを作らない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// 選んだジョブの端末: 出力を見て、右ペインにフォーカスすると入力もできる。
    Console,
    /// 選んだターゲットの定義(入出力・依存・展開済みの Run など)。
    Target,
    Shell,
    /// 利用者が変える値(変数・Template の既定値・Enable の引数)の一覧と編集。
    Params,
    /// 状態の記号の凡例と、キー操作の一覧。
    Help,
    /// 左の一覧で選んだブランチの詳細と、できる操作(左が Branches のときだけ)。
    Branch,
}

/// 左の一覧に何を出すか。右ペインに出せるものも、これで変わる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    Jobs,
    Branches,
}

/// Branches の一覧の 1 つのブランチ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRow {
    pub name: String,
    /// 作った人。
    pub owner: String,
    pub copied_from: Option<String>,
    /// 書き込める人。
    pub writers: fm_engine::who::Writers,
    pub scope: String,
    pub created_ms: u64,
    pub status: fm_engine::merge::Status,
    pub message: String,
    pub asked_ms: Option<u64>,
    /// 本体に取り込むと変わるファイル。
    pub changes: Vec<fm_engine::merge::Change>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
    Info,
}

/// 左下のお知らせ。選ぶと該当するジョブに飛ぶ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeItem {
    pub level: Level,
    pub target: Option<String>,
    pub text: String,
    /// 入力待ちの知らせ(解除されたら消す)。
    pub input_wait: bool,
    pub about: About,
    /// 出した時刻(大きく表示したときに添える)。
    pub at_ms: u64,
}

/// 何についての知らせか。`Event` 以外は、直れば消える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    /// 起きたこと。
    Event,
    /// 存在しない入力。
    Paths,
    /// Flowfile の誤りと指摘。
    Flowfile,
    /// ほかの画面での取り込みで、ここの表示が古くなったこと。
    Merged,
}

/// 実行の確認(TUI の中で出す)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Confirm {
    pub request: RunRequest,
    /// 開いていない別のブランチ(か本体)で動かすなら、その名前。
    pub branch: Option<String>,
    /// 今動いている、自分のほかの実行(このマシンの全部)。
    pub others: Vec<fm_engine::load::Load>,
    pub will_run: usize,
    pub up_to_date: usize,
    pub estimate_ms: u64,
    /// 計画で調べたジョブと、そのうち動くものの理由(↻ の表示もこれで新しくする)。
    pub checked: Vec<String>,
    pub changed: BTreeMap<String, String>,
}

/// GUI で選ばれたマージの、確認の窓。`from` を `into` に取り込む。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeAsk {
    pub into: String,
    pub from: String,
    pub changes: Vec<Change>,
}

impl MergeAsk {
    pub fn conflicts(&self) -> usize {
        self.changes.iter().filter(|c| c.conflict).count()
    }

    /// 選べる答え: (押すところの文, キー, 両方で変わったファイルの扱い)。
    pub fn choices(&self) -> Vec<(&'static str, char, OnConflict)> {
        if self.conflicts() == 0 {
            return vec![("[Merge (y)]", 'y', OnConflict::Refuse)];
        }
        let mut v = vec![("[Take theirs (t)]", 't', OnConflict::Theirs)];
        // 本体へは、取り込む側のものを残して続ける形はない(断るか、直してから頼む)。
        if self.into != MAIN {
            v.push(("[Keep its own (k)]", 'k', OnConflict::Mine));
        }
        v
    }
}

/// 何のために名前を聞くか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Naming {
    Copy,
    /// 本体から、このジョブやグループを範囲にして作る。
    Create(Vec<String>),
    Rename,
}

/// ブランチの名前を聞く窓。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyAsk {
    pub from: String,
    pub what: Naming,
    pub name: String,
}

/// 読み直すと一覧から消えるジョブがあるときの、確認の窓。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadAsk {
    pub gone: Vec<String>,
}

/// 値の変更の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Edit,
    Undo,
    Redo,
}

/// Params タブで行った変更 1 つ。行は動きうるので、場所ではなく名前で覚える。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamEdit {
    param: fm_lang::params::Param,
    from: String,
    to: String,
}

/// ジョブの、画面に出す状態。記号・色・所要時間の欄・行の明るさ・階層のまとめは、すべてこれ 1 つで決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// 標準入力を待っている。
    Input,
    /// 今回の実行の状態か、前回の結果。
    Status(JobStatus),
    /// 前回は成功したが、そのあとで入力・コマンドが変わった(または上流が動く)。次の実行で動く。
    Changed,
    /// ManagedTarget が前に作ったジョブで、次も作られるか分からない(か、最後の実行では作られなかった)。
    Undecided,
    /// 結果がない(一度も実行していない)。
    Unknown,
}

impl Shown {
    /// 階層のまとめで、どれを代表にするか(大きいほど目立たせる)。
    fn rank(self) -> u8 {
        match self {
            Shown::Input => 10,
            Shown::Status(JobStatus::Failed | JobStatus::Cancelled) => 9,
            Shown::Status(JobStatus::Running) => 8,
            Shown::Status(JobStatus::Queued) => 7,
            Shown::Status(JobStatus::Waiting) => 6,
            Shown::Status(JobStatus::Skipped) => 5,
            Shown::Changed => 4,
            // まとめは、今あるはずのジョブで決める(親が動くなら、親の ↻ が出る)。
            Shown::Undecided => 0,
            Shown::Unknown => 3,
            Shown::Status(JobStatus::Ok) => 2,
            Shown::Status(JobStatus::UpToDate) => 1,
        }
    }
}

pub use fm_engine::check::Checked;

/// 外のプログラムで開くファイル。Input と定義は `$VISUAL` / `$EDITOR`、Output は `$PAGER`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Open {
    /// 編集する。`line` があれば、その行から(`+行` を渡す)。
    Edit { file: String, line: Option<usize> },
    /// 読むだけ。
    View { file: String },
    /// 本体と `branch` の、`file` の差分を読む。
    Diff { branch: String, file: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// 実行計画を立てる(結果は `AppEvent::Planned` で戻る)。
    Plan(RunRequest),
    Submit(RunRequest),
    /// 動いているセッションへの依頼(停止・入力)。
    Session(Request),
    SpawnShell {
        rows: u16,
        cols: u16,
    },
    ShellWrite(Vec<u8>),
    ShellResize {
        rows: u16,
        cols: u16,
    },
    /// 履歴のログを読む(結果は `AppEvent::LogLoaded`)。
    LoadLog(String),
    /// ManagedTarget が生成した子の中身を読む(結果は `AppEvent::DetailsLoaded`)。
    LoadChildren {
        run_id: String,
    },
    /// Params タブの一覧を読み直す。
    LoadParams,
    /// 値を Flowfile に書き、`fm build` をやり直す。
    SetParam {
        param: fm_lang::params::Param,
        value: String,
        step: Step,
    },
    /// 画面をいったん外のプログラムに渡してファイルを開く。定義を編集したら作り直す。
    Open(Open),
    /// どのジョブが最新でないかを確かめる(結果は `AppEvent::Outdated`)。
    CheckOutdated,
    /// ブランチの一覧を読み直す。
    LoadBranches,
    /// 選んだもの(ジョブか namespace)の今の状態を、前回の結果として記録し直す。
    Accept(Vec<String>),
    /// 選んだものに「変わった」と印を付け、次の実行で動くようにする。
    MarkChanged(Vec<String>),
    /// GUI(依存グラフとタイムライン)を別の窓で開く。
    OpenGui,
    /// GUI で選ばれたマージで、何が変わるかを調べる。
    PreviewMerge {
        into: String,
        from: String,
    },
    /// 確認の済んだマージをする。
    Merge {
        into: String,
        from: String,
        on: OnConflict,
    },
    /// 複製の名前を聞く窓を出す。
    AskCopy(String),
    /// 新しい名前を聞く窓を出す。
    AskRename(String),
    RenameBranch {
        from: String,
        to: String,
    },
    CopyBranch {
        from: String,
        name: String,
    },
    /// 範囲を決めて、本体からブランチを作る。
    CreateBranch {
        name: String,
        scope: Vec<String>,
    },
    /// ジョブの一覧に移って、作るブランチの範囲を選んでもらう。
    ChooseScope,
    /// 開いていないブランチを全部動かす計画を立てる(結果は `Planned`)。
    PlanIn(String),
    /// そのブランチを開いて、全部動かす。
    RunIn {
        branch: String,
        jobs: usize,
    },
    /// 別のブランチ(か本体)に移る。
    SwitchBranch(String),
    /// ブランチの中から、本体にマージを依頼する。
    MergeRequest,
    /// 本体で、マージの依頼を断る。
    MergeReject(String),
    /// 読み直す: Flowfile が変わっていれば `fm build` し、値の一覧と ↻ も新しくする。
    Reload,
    /// 読み直してよいか調べる: 一覧から消えるジョブがあれば窓を出し、なければそのまま読み直す。
    AskReload,
    Quit,
}

pub struct App {
    pub infos: Vec<TargetInfo>,
    /// ターゲットの中身(Job detail で見せる)。中間表現のものと、実行時に生成された子。
    pub targets: HashMap<String, fm_graph::Target>,
    /// namespace の変数 (完全修飾名, 値)。namespace を選んだときに見せる。
    pub vars: Vec<(String, String)>,
    /// Params タブの一覧・選択・編集中の値。
    pub params: Vec<fm_lang::params::Param>,
    pub param_selected: usize,
    pub param_scroll: usize,
    pub editing: Option<String>,
    /// 選んだものに関係なく、すべての値を見せる。
    pub params_all: bool,
    /// この TUI が開いた GUI への送り口。
    pub gui: Option<std::sync::mpsc::Sender<Link>>,
    /// ワークディレクトリ(ほかの実行の場所を短く書くため)。
    pub root: std::path::PathBuf,
    /// GUI を開いている途中か、開いている。
    gui_open: bool,
    /// GUI と最後に合わせた選択。
    shared: Option<Selection>,
    /// GUI で選ばれたが、手が離せなくてまだ合わせていないもの。
    from_gui: Option<Selection>,
    pub merge: Option<MergeAsk>,
    pub copy: Option<CopyAsk>,
    pub reload: Option<ReloadAsk>,
    /// 元に戻せる変更と、やり直せる変更(どちらも最後のものが次)。
    undo: Vec<ParamEdit>,
    redo: Vec<ParamEdit>,
    /// 同時に実行する数(`-j`)。確認の窓で変え、TUI を閉じるまで覚えておく。
    pub run_jobs: usize,
    pub nodes: Vec<TreeNode>,
    pub status: HashMap<String, JobStatus>,
    pub start_ms: HashMap<String, u64>,
    pub took_ms: HashMap<String, u64>,
    pub reasons: HashMap<String, String>,
    pub waiting_input: HashSet<String>,
    pub output: HashMap<String, VecDeque<String>>,
    pub partial: HashMap<String, String>,
    /// 履歴から読んだログ(実行中の出力がないジョブ用)。
    pub history_logs: HashMap<String, Vec<String>>,
    pub notices: Vec<NoticeItem>,
    pub run_id: Option<String>,
    pub live: bool,
    pub running: bool,
    pub folds: HashMap<String, bool>,
    pub selected: Option<String>,
    /// 複数選んだジョブ(空なら、操作は `selected` に効く)。グループを選ぶと、中のジョブが入る。
    pub picked: std::collections::BTreeSet<String>,
    pub tree_scroll: usize,
    pub notice_selected: usize,
    pub notice_scroll: usize,
    /// お知らせを画面いっぱいに出している。
    pub notices_big: bool,
    pub focus: Focus,
    pub right: Right,
    /// 出力の表示位置(末尾から何行遡っているか)。0 なら末尾に追従。
    pub log_scroll: usize,
    /// Job detail と Help の、先頭から飛ばす行数(上から読む文章なので、ログとは向きが逆)。
    pub page_scroll: usize,
    pub shell: Option<Shell>,
    pub jobs_width: u16,
    /// 左がブランチの一覧のときの幅(列が多いので、別に覚える)。
    pub branches_width: u16,
    pub dragging: bool,
    pub size: (u16, u16),
    pub tick: u64,
    pub message: super::status::Status,
    pub confirm: Option<Confirm>,
    /// 動いている実行(セッションの ticket)。
    pub active_runs: std::collections::BTreeSet<u64>,
    /// 動いているジョブと、それを動かしている実行。ほかの実行の知らせで表示を上書きしない。
    running_by: HashMap<String, u64>,
    /// 今処理している知らせの、実行(ticket)。
    event_run: u64,
    /// 確かめている間に、もう一度確かめるよう頼まれた。
    recheck: bool,
    /// 確かめている間に動いた・終わったジョブ(確かめた結果はもう古い)。
    moved_while_checking: std::collections::BTreeSet<String>,
    /// ブランチの中で動いているなら、その名前。
    pub branch: Option<String>,
    pub branches: Vec<BranchRow>,
    /// ブランチの中なら、そこで動かせるジョブ。ほかは本体から引き継いだ結果に固定されている。
    pub scope: Option<std::collections::BTreeSet<String>>,
    /// 本体と各ブランチの今の状態(裏で調べるので、少し遅れて入る)。
    pub health: BTreeMap<String, fm_engine::health::Health>,
    /// 自分が本体に書けるか。
    pub main_writable: bool,
    /// 読み直したときまでに済んでいた、最後の取り込み。
    pub seen_merge: Option<fm_engine::merge::Mark>,
    /// 本体に書き込める人(マージを受けられる人)。
    pub main_writers: fm_engine::who::Writers,
    pub left: Left,
    /// 左が Jobs だったときの右ペイン(戻ったら、またそれを出す)。
    jobs_right: Right,
    /// 左の Branches で選んでいるもの(本体は `main`)。
    pub branch_at: String,
    /// 今実行したら動くジョブと、その理由(入力・コマンドが変わった、上流が動く)。
    /// 実行していない間に確かめ直す。
    /// 存在せず、どのジョブも作らない入力。
    pub missing: Vec<fm_engine::check::Missing>,
    /// ManagedTarget ごとの、最後に動いたときに作った子。
    pub made: managed::Made,
    pub outdated: BTreeMap<String, String>,
    /// 各ジョブが最後に実際に実行して成功したとき: (開始時刻, 所要時間)。
    pub last_ran: HashMap<String, (u64, u64)>,
    /// 確かめている最中(重ねて頼まない)。
    pub checking: bool,
    /// More のメニューを開いている。
    pub menu: bool,
    /// 時刻の表示に使う、UTC からのずれ(秒)。
    pub tz_offset: i64,
    pub quit: bool,
}

impl App {
    pub fn new(infos: Vec<TargetInfo>, tz_offset: i64) -> Self {
        let mut app = Self {
            infos: Vec::new(),
            targets: HashMap::new(),
            vars: Vec::new(),
            params: Vec::new(),
            param_selected: 0,
            param_scroll: 0,
            editing: None,
            params_all: false,
            gui: None,
            root: std::path::PathBuf::new(),
            gui_open: false,
            shared: None,
            from_gui: None,
            merge: None,
            copy: None,
            reload: None,
            undo: Vec::new(),
            redo: Vec::new(),
            run_jobs: std::thread::available_parallelism().map_or(1, |n| n.get()),
            nodes: Vec::new(),
            status: HashMap::new(),
            start_ms: HashMap::new(),
            took_ms: HashMap::new(),
            reasons: HashMap::new(),
            waiting_input: HashSet::new(),
            output: HashMap::new(),
            partial: HashMap::new(),
            history_logs: HashMap::new(),
            notices: Vec::new(),
            run_id: None,
            live: false,
            running: false,
            folds: HashMap::new(),
            selected: None,
            picked: std::collections::BTreeSet::new(),
            tree_scroll: 0,
            notice_selected: 0,
            notice_scroll: 0,
            notices_big: false,
            focus: Focus::Tree,
            right: Right::Console,
            main_writable: true,
            seen_merge: None,
            main_writers: fm_engine::who::Writers::default(),
            health: BTreeMap::new(),
            scope: None,
            left: Left::Jobs,
            jobs_right: Right::Console,
            branch_at: MAIN.into(),
            log_scroll: 0,
            page_scroll: 0,
            shell: None,
            jobs_width: 48,
            branches_width: 66,
            dragging: false,
            size: (120, 40),
            tick: 0,
            message: super::status::Status::default(),
            confirm: None,
            active_runs: std::collections::BTreeSet::new(),
            running_by: HashMap::new(),
            event_run: 0,
            recheck: false,
            moved_while_checking: std::collections::BTreeSet::new(),
            branch: None,
            branches: Vec::new(),
            missing: Vec::new(),
            made: managed::Made::new(),
            outdated: BTreeMap::new(),
            last_ran: HashMap::new(),
            checking: false,
            menu: false,
            tz_offset,
            quit: false,
        };
        app.set_infos(infos);
        app
    }

    pub fn set_infos(&mut self, infos: Vec<TargetInfo>) {
        self.nodes = tree::build(&tree::display_order(&infos));
        self.infos = infos;
        self.picked
            .retain(|p| self.infos.iter().any(|i| &i.name == p));
        if self.selected.is_none() {
            self.selected = self.rows().first().map(|(_, n)| n.path.clone());
        }
    }

    fn jobs_under(&self, node: &TreeNode) -> Vec<String> {
        tree::jobs_under(&self.infos, node)
    }

    pub fn pick_state(&self, node: &TreeNode) -> Pick {
        tree::pick_state(&self.infos, node, &self.picked)
    }

    /// `path` の行を、選ぶか外す。
    fn toggle_pick(&mut self, path: &str) {
        let Some(node) = tree::find(&self.nodes, path) else {
            return;
        };
        tree::toggle_pick(&self.infos, node, &mut self.picked);
        self.say_picked();
        if self.picked.is_empty() {
            self.look_at(path.to_string());
        } else {
            self.look_at_last_pick();
        }
    }

    /// 複数選んでいるとき、右ペインに出すのは一覧で一番下のもの。
    fn look_at_last_pick(&mut self) {
        let rows = self.rows();
        let last = rows
            .iter()
            .rev()
            .find(|(_, n)| self.pick_state(n) != Pick::None);
        if let Some(path) = last.map(|(_, n)| n.path.clone()) {
            self.look_at(path);
        }
    }

    /// 右ペインに出すものを変える(複数選択には触らない)。
    fn look_at(&mut self, path: String) {
        if self.selected.as_ref() != Some(&path) {
            self.selected = Some(path);
            self.log_scroll = 0;
            self.page_scroll = 0;
            self.reset_params_view();
        }
    }

    /// Shift+↑↓: 選んでいる範囲を、上か下へ 1 つ広げる。
    fn extend_picks(&mut self, down: bool) {
        // 開いているグループの行は、中のジョブがそれぞれの行にあるので数えない。
        let rows: Vec<(String, Vec<String>)> = self
            .rows()
            .iter()
            .filter(|(_, n)| n.children.is_empty() || !self.expanded(n))
            .map(|(_, n)| (n.path.clone(), self.jobs_under(n)))
            .collect();
        if self.picked.is_empty()
            && let Some(n) = self
                .selected
                .as_ref()
                .and_then(|s| tree::find(&self.nodes, s))
        {
            self.picked.extend(self.jobs_under(n));
        }
        let on = |(_, jobs): &(String, Vec<String>)| jobs.iter().any(|j| self.picked.contains(j));
        let next = if down {
            rows.iter().rposition(on).map(|k| k + 1)
        } else {
            rows.iter().position(on).and_then(|k| k.checked_sub(1))
        };
        if let Some((_, jobs)) = next.and_then(|k| rows.get(k)) {
            self.picked.extend(jobs.iter().cloned());
        }
        self.say_picked();
        self.look_at_last_pick();
        if down {
            self.ensure_visible();
        }
    }

    /// ほかのジョブを選び直したら、複数選択はやめる(見ているものと、操作の対象が食い違わないように)。
    fn unpick(&mut self) {
        if !self.picked.is_empty() {
            self.picked.clear();
            self.message
                .set("picks cleared (□, Ctrl+click or Shift+↑↓ picks several)".into());
        }
    }

    fn say_picked(&mut self) {
        self.message.set(match self.picked.len() {
            0 => "nothing picked: commands work on the current row".into(),
            n => format!("{n} job(s) picked: Run and the other commands work on them; Esc clears"),
        });
    }

    /// 操作の対象: 選んだもの全部。何も選んでいなければ、今の行。全部選ばれているグループは、
    /// グループの名前にまとめる。
    pub fn acting_on(&self) -> Vec<String> {
        if self.picked.is_empty() {
            return self.selected.clone().into_iter().collect();
        }
        fn gather(app: &App, node: &TreeNode, out: &mut Vec<String>) {
            let jobs = app.jobs_under(node);
            if !jobs.is_empty() && jobs.iter().all(|j| app.picked.contains(j)) {
                out.push(node.path.clone());
                return;
            }
            if node.is_target && app.picked.contains(&node.path) {
                out.push(node.path.clone());
            }
            for c in &node.children {
                gather(app, c, out);
            }
        }
        let mut out = Vec::new();
        for n in &self.nodes {
            gather(self, n, &mut out);
        }
        out
    }

    pub fn notify(&mut self, level: Level, target: Option<String>, text: String) {
        // 同じ知らせは重ねず、新しいものとして末尾に移す。
        self.notices
            .retain(|n| !(n.level == level && n.target == target && n.text == text));
        // 新しいものは末尾に付くので、そこを見せる。
        self.notice_scroll = usize::MAX;
        self.notices.push(NoticeItem {
            level,
            target,
            text,
            input_wait: false,
            about: About::Event,
            at_ms: fm_engine::hash::now_ms(),
        });
    }

    /// 編集に対する指摘を、今のものに入れ替える(直ったものは消え、残っているものは動かさない)。
    /// 新しい指摘があれば true。
    pub fn set_findings(
        &mut self,
        about: About,
        found: Vec<(Level, Option<String>, String)>,
    ) -> bool {
        self.notices.retain(|n| {
            n.about != about || found.iter().any(|(l, _, t)| *l == n.level && *t == n.text)
        });
        let mut new = false;
        for (level, target, text) in found {
            if self
                .notices
                .iter()
                .any(|n| n.about == about && n.text == text)
            {
                continue;
            }
            new = true;
            self.notices.push(NoticeItem {
                level,
                target,
                text,
                input_wait: false,
                about,
                at_ms: fm_engine::hash::now_ms(),
            });
        }
        self.notice_selected = self
            .notice_selected
            .min(self.notices.len().saturating_sub(1));
        if new {
            self.notice_scroll = usize::MAX;
        }
        new
    }

    /// Params の値のせいで見つからない入力(値がそのパスか、その上のフォルダのとき)。
    pub fn missing_for(&self, label: &str) -> Option<&str> {
        let (_, value) = self.vars.iter().find(|(n, _)| n == label)?;
        if value.is_empty() {
            return None;
        }
        let paths = self.missing.iter().map(|m| m.path.as_str());
        paths.into_iter().find(|p| {
            p.strip_prefix(value.trim_end_matches('/'))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    pub fn status_of(&self, name: &str) -> JobStatus {
        self.status.get(name).copied().unwrap_or(JobStatus::Waiting)
    }

    /// ブランチの範囲外で、動かないジョブか(作られた子は、親と同じ)。
    pub fn is_fixed(&self, name: &str) -> bool {
        let fixed = |s| fm_engine::branch::is_fixed(s, &self.infos, name);
        self.scope.as_ref().is_some_and(fixed)
    }

    /// 選んだものが全部、ブランチの範囲外か。そうなら、効かないことと理由を知らせる。
    fn refuse_fixed(&mut self) -> bool {
        let on = self.acting_on();
        let inside = |job: &str, g: &str| {
            job.strip_prefix(g)
                .is_some_and(|r| r.is_empty() || r.starts_with('.'))
        };
        let mut jobs = self
            .infos
            .iter()
            .filter(|i| on.iter().any(|g| inside(&i.name, g)))
            .peekable();
        if jobs.peek().is_none() || !jobs.all(|i| self.is_fixed(&i.name)) {
            return false;
        }
        let text = format!("{}: {}", on.join(", "), fm_engine::FIXED);
        self.message.set("not in this branch; see notices".into());
        self.notify(Level::Warning, None, text);
        true
    }

    /// 作られた子で、今もあるはずとは言えないなら、その理由。
    pub fn undecided(&self, name: &str) -> Option<Undecided<'_>> {
        match managed::undecided(&self.infos, &self.outdated, &self.made, name) {
            // 親がまだ動いている間は、これから作られるかもしれない。
            Some(Undecided::NotMade(p)) if self.status_of(p) == JobStatus::Running => {
                Some(Undecided::Next(p))
            }
            u => u,
        }
    }

    /// ノード配下のターゲットの状態をまとめる: (完了数, 総数, 代表の状態)。
    /// ジョブの、画面に出す状態。失敗などの結果は「変わった」より優先する(失敗したものは、
    /// どのみち次の実行で動くので)。「変わった」は、前回成功したものにだけ出す。
    pub fn shown(&self, name: &str) -> Shown {
        if self.waiting_input.contains(name) {
            return Shown::Input;
        }
        match self.status.get(name).copied() {
            // 今回動いたか、前の結果をそのまま使ったかは分けない(いつ動いたかは時刻で分かる)。
            Some(JobStatus::Ok | JobStatus::UpToDate) => {
                if self.undecided(name).is_some() {
                    Shown::Undecided
                } else if self.outdated_reason(name).is_some() {
                    Shown::Changed
                } else {
                    Shown::Status(JobStatus::Ok)
                }
            }
            Some(s) => Shown::Status(s),
            None => Shown::Unknown,
        }
    }

    /// ノード配下のジョブのまとめ: (完了数, 総数, 代表の状態)。代表は `Shown::rank` のいちばん大きいもの。
    pub fn summary(&self, node: &TreeNode) -> (usize, usize, Shown) {
        let targets = node.targets();
        let done = targets
            .iter()
            .filter(|t| self.status_of(t).is_done())
            .count();
        let rep = targets
            .iter()
            .map(|t| self.shown(t))
            .max_by_key(|s| s.rank())
            .unwrap_or(Shown::Unknown);
        (done, targets.len(), rep)
    }

    pub fn expanded(&self, node: &TreeNode) -> bool {
        if let Some(open) = self.folds.get(&node.path) {
            return *open;
        }
        // 自動: 配下が全部成功して終わったら畳む(最上位は畳まない。全体が 1 行になってしまうため)。
        if !node.path.contains('.') {
            return true;
        }
        let (done, total, rep) = self.summary(node);
        !(done == total
            && done > 0
            && matches!(rep, Shown::Status(JobStatus::Ok | JobStatus::UpToDate)))
    }

    pub fn rows(&self) -> Vec<(usize, &TreeNode)> {
        tree::flatten(&self.nodes, &|n| self.expanded(n))
    }

    fn selected_row(&self) -> Option<usize> {
        let sel = self.selected.as_deref()?;
        self.rows().iter().position(|(_, n)| n.path == sel)
    }

    /// 選んでいるのがターゲット(実行できるもの)ならその名前。
    pub fn selected_target(&self) -> Option<String> {
        let sel = self.selected.as_ref()?;
        self.infos
            .iter()
            .any(|i| &i.name == sel)
            .then(|| sel.clone())
    }

    /// 選んでいるのがグループ(自分では何も実行しないもの)なら、その中のジョブ。
    pub fn group_jobs(&self, name: &str) -> Option<Vec<String>> {
        if self.infos.iter().any(|i| i.name == name && i.has_run) {
            return None;
        }
        let prefix = format!("{name}.");
        Some(
            self.infos
                .iter()
                .filter(|i| i.has_run && i.name.starts_with(&prefix))
                .map(|i| i.name.clone())
                .collect(),
        )
    }

    /// 出力を表示するジョブ。
    pub fn log_target(&self) -> Option<String> {
        self.selected.clone()
    }

    /// `target` を選び、祖先を開き、見える位置までスクロールする。
    pub fn jump_to(&mut self, target: &str) {
        let mut prefix = String::new();
        for seg in target.split('.') {
            if !prefix.is_empty() {
                prefix.push('.');
            }
            prefix.push_str(seg);
            if prefix != target {
                self.folds.insert(prefix.clone(), true);
            }
        }
        self.selected = Some(target.to_string());
        self.log_scroll = 0;
        self.page_scroll = 0;
        self.reset_params_view();
        self.focus = Focus::Tree;
        self.ensure_visible();
    }

    fn ensure_visible(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        // 枠(2 行)と表の見出しを除いた高さ。
        let height = usize::from(
            view::areas(self)
                .tree
                .height
                .saturating_sub(2 + view::TREE_HEADER),
        )
        .max(1);
        if row < self.tree_scroll {
            self.tree_scroll = row;
        } else if row >= self.tree_scroll + height {
            self.tree_scroll = row + 1 - height;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        self.unpick();
        let rows: Vec<String> = self.rows().iter().map(|(_, n)| n.path.clone()).collect();
        if rows.is_empty() {
            return;
        }
        let cur = self.selected_row().unwrap_or(0);
        let next = cur.saturating_add_signed(delta).min(rows.len() - 1);
        self.selected = Some(rows[next].clone());
        self.log_scroll = 0;
        self.page_scroll = 0;
        self.reset_params_view();
        self.ensure_visible();
    }

    /// 選んだジョブの出力を、履歴から読む必要があれば Effect を返す(1 回だけ)。
    fn log_effect(&mut self) -> Option<Effect> {
        let t = self.selected_target()?;
        if self.output.contains_key(&t) || self.history_logs.contains_key(&t) {
            return None;
        }
        // 読み終わるまでの間は空として扱い、何度も読みに行かない。
        self.history_logs.insert(t.clone(), Vec::new());
        Some(Effect::LoadLog(t))
    }

    /// 表示する出力の行(末尾の未確定の行も含む)。
    pub fn log_lines(&self, target: &str) -> Vec<String> {
        let mut lines: Vec<String> = match self.output.get(target) {
            Some(buf) => buf.iter().cloned().collect(),
            None => self.history_logs.get(target).cloned().unwrap_or_default(),
        };
        if let Some(p) = self.partial.get(target) {
            lines.push(p.clone());
        }
        lines
    }

    pub fn update(&mut self, event: super::AppEvent) -> Vec<Effect> {
        use super::AppEvent as E;
        let mut fx = Vec::new();
        match event {
            E::Term(t) => self.term_event(t, &mut fx),
            E::Notice(env) => {
                if let SessionNotice::Run { event } = env.event {
                    // 複数の端末から頼んだ実行が同時に動くことがあるので、実行ごとに数える。
                    self.event_run = env.ticket.unwrap_or(0);
                    if let Some(t) = env.ticket {
                        match &event {
                            Event::RunStarted { .. } => {
                                self.active_runs.insert(t);
                            }
                            Event::RunFinished { .. } => {
                                self.active_runs.remove(&t);
                            }
                            _ => {}
                        }
                    }
                    self.run_event(event, &mut fx);
                }
            }
            E::Connected => self.live = true,
            E::Disconnected => {
                self.live = false;
                self.running = false;
                self.active_runs.clear();
                self.running_by.clear();
            }
            E::Shell(bytes) => {
                if let Some(s) = &mut self.shell {
                    s.parser.process(&bytes);
                }
            }
            E::ShellExited => {
                self.shell = None;
                if self.right == Right::Shell {
                    self.right = self.home();
                    self.focus = Focus::Tree;
                }
                self.message.set("the shell exited".into());
            }
            E::Planned(result) => match result {
                Ok(c) if !c.request.force && c.branch.is_none() => {
                    // 計画を立てたついでに、調べたジョブの ↻ を新しくする。
                    for n in &c.checked {
                        self.outdated.remove(n);
                    }
                    self.outdated.extend(c.changed.clone());
                    self.planned(c);
                }
                Ok(c) => self.planned(c),
                Err(e) => {
                    self.message.set("cannot run; see notices".into());
                    self.notify(Level::Error, None, e);
                }
            },
            E::LogLoaded { target, lines } => {
                self.history_logs.insert(target, lines);
            }
            E::DetailsLoaded(targets) => {
                for t in targets {
                    self.targets.insert(t.name.clone(), t);
                }
            }
            E::Message(m) => self.message.set(m),
            E::Problem(m) => {
                self.message.set("see notices".into());
                self.notify(Level::Error, None, m);
            }
            E::GuiOpened(to) => {
                self.gui = Some(to);
                self.gui_open = true;
                self.show_in_gui();
                self.message
                    .set("opened the GUI: what you select there is selected here".into());
            }
            E::GuiClosed => {
                self.gui = None;
                self.gui_open = false;
                self.from_gui = None;
            }
            E::Gui(m) => self.gui_message(m, &mut fx),
            E::MergePreview { into, from, result } => self.merge_previewed(into, from, result),
            E::Copied { name, result } => match result {
                Ok(()) => {
                    self.show_left(Left::Branches, &mut fx);
                    self.branch_at.clone_from(&name);
                    self.page_scroll = 0;
                    self.message.set(format!("made {name}; Enter opens it"));
                    fx.push(Effect::LoadBranches);
                }
                Err(e) => {
                    self.message.set("no branch was made; see notices".into());
                    self.notify(Level::Error, None, e);
                }
            },
            E::Health(h) => self.health = h,
            E::Restore(name) => fx.push(Effect::SwitchBranch(name)),
            E::Tick => self.tick += 1,
            E::Checked(result) => {
                self.checking = false;
                if let Ok(c) = result {
                    // 履歴になくても、成功した記録があるもの(ブランチが引き継いだ結果など)は、済んでいる。
                    for i in &self.infos {
                        if c.last_ran.contains_key(&i.name) && !self.status.contains_key(&i.name) {
                            self.status.insert(i.name.clone(), JobStatus::UpToDate);
                        }
                    }
                    self.last_ran.extend(c.last_ran);
                    self.outdated = c.outdated;
                    let found = c.missing.iter().map(|m| {
                        let job = m.jobs.first().cloned();
                        (Level::Warning, job, m.to_string())
                    });
                    let found = found.collect();
                    if self.set_findings(About::Paths, found) {
                        self.message
                            .set("warning: an input does not exist; see notices".into());
                    }
                    self.missing = c.missing;
                    for n in std::mem::take(&mut self.moved_while_checking) {
                        self.outdated.remove(&n);
                    }
                }
                if std::mem::take(&mut self.recheck) {
                    self.check_outdated(&mut fx);
                }
            }
        }
        self.sync_selection();
        if self.right == Right::Console
            && let Some(e) = self.log_effect()
        {
            fx.push(e);
        }
        fx
    }

    /// ほかの人や端末が、開いている所に取り込んだなら知らせる。画面は勝手に変えない。
    pub fn notice_merge(&mut self, now: Option<fm_engine::merge::Mark>) {
        let found = match now {
            Some(m) if self.seen_merge.as_ref() != Some(&m) => {
                let text = format!("{} merged {} here; press R to see it", m.by, m.from);
                vec![(Level::Warning, None, text)]
            }
            _ => Vec::new(),
        };
        if self.set_findings(About::Merged, found) {
            self.message
                .set("this is not the latest any more; see notices".into());
        }
    }

    fn gui_message(&mut self, m: Link, fx: &mut Vec<Effect>) {
        match m {
            Link::Select(s) => self.from_gui = Some(s),
            Link::Merge { into, from } => {
                if self.confirm.is_some() || self.merge.is_some() {
                    let why = "answer the question in the TUI first".to_string();
                    self.tell_gui(Link::Merged {
                        into,
                        from,
                        result: Err(why),
                    });
                    return;
                }
                self.message.set(format!(
                    "looking at what merging {from} into {into} changes…"
                ));
                fx.push(Effect::PreviewMerge { into, from });
            }
            Link::Copy { ref from } | Link::Rename { ref from } => {
                let from = from.clone();
                if self.confirm.is_some() || self.merge.is_some() || self.reload.is_some() {
                    self.message
                        .set("answer this first, then ask again from the GUI".into());
                    return;
                }
                self.menu = false;
                self.show_left(Left::Branches, fx);
                self.branch_at.clone_from(&from);
                if matches!(m, Link::Rename { .. }) {
                    self.ask_rename(from);
                } else {
                    self.ask_copy(from);
                }
            }
            Link::Open { branch } => {
                if self.confirm.is_some() || self.merge.is_some() || self.copy.is_some() {
                    self.message
                        .set("answer this first, then ask again from the GUI".into());
                } else if branch == self.here() {
                    self.show_in_gui();
                } else {
                    fx.push(Effect::SwitchBranch(branch));
                }
            }
            // TUI から GUI へのもの、TUI どうしのもの。
            Link::Merged { .. }
            | Link::Raise
            | Link::Show { .. }
            | Link::OpenGui { .. }
            | Link::GuiOpened
            | Link::GuiClosed
            | Link::Problem(_) => {}
        }
    }

    /// GUI の図を、今開いているブランチと選択に合わせる。
    pub fn show_in_gui(&mut self) {
        self.tell_gui(Link::Show {
            branch: self.here().to_string(),
        });
        self.shared = None;
    }

    fn tell_gui(&self, m: Link) {
        if let Some(gui) = &self.gui {
            let _ = gui.send(m);
        }
    }

    /// 選択を GUI と合わせる: GUI で選ばれたものへ移り、こちらで変わったら送る。
    ///
    /// 打っている途中や確認の窓が開いている間は動かさず、終わってから最後に選ばれたものへ移る。
    fn sync_selection(&mut self) {
        let typing =
            self.focus == Focus::Terminal && matches!(self.right, Right::Console | Right::Shell);
        let busy = typing
            || self.editing.is_some()
            || self.menu
            || self.confirm.is_some()
            || self.merge.is_some()
            || self.copy.is_some()
            || self.reload.is_some();
        if busy {
            return;
        }
        if let Some(s) = self.from_gui.take() {
            let known = |n: &String| self.infos.iter().any(|i| &i.name == n);
            let picked = s.picked.into_iter().filter(known).collect();
            if self.picked != picked {
                self.picked = picked;
                self.say_picked();
            }
            let to = tree::last_picked(&self.nodes, &self.picked).or(s.current);
            if let Some(name) = to.filter(|n| self.selected.as_ref() != Some(n))
                && tree::find(&self.nodes, &name).is_some()
            {
                // 見ているタブと、キーの行き先は変えない。
                let focus = self.focus;
                self.jump_to(&name);
                self.focus = focus;
            }
            self.shared = Some(self.selection());
        }
        if self.gui.is_some() && self.shared.as_ref() != Some(&self.selection()) {
            let now = self.selection();
            self.tell_gui(Link::Select(now.clone()));
            self.shared = Some(now);
        }
    }

    fn selection(&self) -> Selection {
        Selection {
            current: self.selected.clone(),
            picked: self.picked.clone(),
        }
    }

    fn merge_previewed(&mut self, into: String, from: String, result: Result<Vec<Change>, String>) {
        let result = match result {
            Ok(c) if c.is_empty() => Err(format!("{into} already has everything from {from}")),
            // 調べている間に、ほかの確認が始まった。
            Ok(_) if self.confirm.is_some() || self.merge.is_some() => {
                Err("answer the question in the TUI first".into())
            }
            other => other,
        };
        match result {
            Ok(changes) => {
                self.menu = false;
                self.message.clear();
                self.merge = Some(MergeAsk {
                    into,
                    from,
                    changes,
                });
            }
            Err(e) => self.merge_done(into, from, Err(e)),
        }
    }

    /// マージが済んだか、しないことになった。GUI にも伝える。
    pub fn merge_done(&mut self, into: String, from: String, result: Result<String, String>) {
        match &result {
            Ok(s) => self.notify(Level::Info, None, format!("{into}: {s}")),
            Err(e) => self
                .message
                .set(format!("not merged: {}", e.replace('\n', "; "))),
        }
        self.tell_gui(Link::Merged { into, from, result });
    }

    /// 確認の窓への答え。`None` ならやめる。
    fn answer_merge(&mut self, on: Option<OnConflict>, fx: &mut Vec<Effect>) {
        let Some(MergeAsk { into, from, .. }) = self.merge.take() else {
            return;
        };
        match on {
            Some(on) => fx.push(Effect::Merge { into, from, on }),
            None => self.merge_done(into, from, Err("cancelled in the TUI".into())),
        }
    }

    fn run_event(&mut self, event: Event, fx: &mut Vec<Effect>) {
        match event {
            Event::RunStarted {
                run_id, targets, ..
            } => {
                self.run_id = Some(run_id);
                self.running = true;
                for t in &targets {
                    if self.running_by.contains_key(&t.name) {
                        // ほかの実行が動かしている最中。その表示のままにする。
                        continue;
                    }
                    self.status.insert(t.name.clone(), JobStatus::Waiting);
                    self.start_ms.remove(&t.name);
                    self.took_ms.remove(&t.name);
                    self.output.remove(&t.name);
                    self.partial.remove(&t.name);
                    self.history_logs.remove(&t.name);
                    self.reasons.remove(&t.name);
                }
                let mut infos = self.infos.clone();
                for t in targets {
                    if !infos.iter().any(|i| i.name == t.name) {
                        infos.push(t);
                    }
                }
                self.set_infos(infos);
            }
            Event::TargetsAdded { parent, targets } => {
                let names: Vec<String> = targets.iter().map(|t| t.name.clone()).collect();
                for t in &targets {
                    let p = t.parent.clone().unwrap_or_else(|| parent.clone());
                    self.made.entry(p).or_default().insert(t.name.clone());
                }
                let mut infos = self.infos.clone();
                infos.retain(|i| !names.contains(&i.name));
                infos.extend(targets);
                self.set_infos(infos);
                self.notify(
                    Level::Info,
                    Some(parent.clone()),
                    format!("{parent} added {}", names.join(", ")),
                );
                if let Some(id) = &self.run_id {
                    fx.push(Effect::LoadChildren { run_id: id.clone() });
                }
            }
            Event::JobQueued { name } => {
                if !self
                    .status
                    .get(&name)
                    .is_some_and(|s| s.is_done() || *s == JobStatus::Running)
                {
                    self.status.insert(name, JobStatus::Queued);
                }
            }
            Event::JobStarted { name, at_ms } => {
                self.running_by.insert(name.clone(), self.event_run);
                self.no_longer_outdated(&name);
                if self.infos.iter().any(|i| i.managed && i.name == name) {
                    self.made.insert(name.clone(), Default::default());
                }
                self.status.insert(name.clone(), JobStatus::Running);
                self.start_ms.insert(name, at_ms);
            }
            Event::JobOutput { name, line } => {
                // さかのぼって読んでいる間は、新しい行が来ても見ている場所を動かさない。
                if self.log_scroll > 0 && self.log_target().as_deref() == Some(name.as_str()) {
                    self.log_scroll += 1;
                }
                self.partial.remove(&name);
                let buf = self.output.entry(name).or_default();
                buf.push_back(strip_ansi(&line));
                if buf.len() > KEEP_LINES {
                    buf.pop_front();
                }
            }
            Event::JobPartial { name, text } => {
                self.partial.insert(name, strip_ansi(&text));
            }
            Event::JobFinished {
                name,
                status,
                duration_ms,
                reason,
                ..
            } => {
                if self
                    .running_by
                    .get(&name)
                    .is_some_and(|r| *r != self.event_run)
                {
                    // 待っていた側の実行が(停止などで)先に終わっただけ。ジョブはまだ動いている。
                    return;
                }
                self.running_by.remove(&name);
                if status.is_success() {
                    self.no_longer_outdated(&name);
                }
                self.status.insert(name.clone(), status);
                // 所要時間は、実際に動いたときのものだけを残す。
                if !matches!(status, JobStatus::UpToDate | JobStatus::Skipped) {
                    self.took_ms.insert(name.clone(), duration_ms);
                    if status == JobStatus::Ok
                        && let Some(s) = self.start_ms.get(&name)
                    {
                        self.last_ran.insert(name.clone(), (*s, duration_ms));
                    }
                }
                self.waiting_input.remove(&name);
                self.notices
                    .retain(|n| !(n.input_wait && n.target.as_deref() == Some(&name)));
                if let Some(r) = &reason {
                    self.reasons.insert(name.clone(), r.clone());
                }
                if matches!(status, JobStatus::Failed | JobStatus::Cancelled) {
                    let why = reason.unwrap_or_else(|| "failed".into());
                    self.notify(Level::Error, Some(name.clone()), format!("{name}: {why}"));
                }
                // 入力していたジョブが終わったら、入力をやめる(表示は Console のまま)。
                if self.right == Right::Console
                    && self.selected.as_deref() == Some(&name)
                    && self.focus == Focus::Terminal
                {
                    self.focus = Focus::Tree;
                }
            }
            Event::InputWait {
                name,
                waiting,
                detail,
            } => {
                if waiting {
                    self.waiting_input.insert(name.clone());
                    self.notices.push(NoticeItem {
                        level: Level::Warning,
                        target: Some(name.clone()),
                        text: format!("{name} is waiting for input ({detail}); Enter here to type"),
                        input_wait: true,
                        about: About::Event,
                        at_ms: fm_engine::hash::now_ms(),
                    });
                } else {
                    self.waiting_input.remove(&name);
                    self.notices
                        .retain(|n| !(n.input_wait && n.target.as_deref() == Some(&name)));
                }
            }
            Event::Silent { name, for_ms } => {
                self.notify(
                    Level::Warning,
                    Some(name.clone()),
                    format!(
                        "{name}: no new output for {}",
                        crate::commands::util::duration(for_ms)
                    ),
                );
            }
            Event::Message { level, text } => {
                let lv = match level.as_str() {
                    "error" => Level::Error,
                    "warning" => Level::Warning,
                    "info" => Level::Info,
                    _ => return,
                };
                self.notify(lv, None, text);
            }
            Event::RunFinished { ok, .. } => {
                self.running = !self.active_runs.is_empty();
                let run = self.event_run;
                self.running_by.retain(|_, r| *r != run);
                self.check_outdated(fx);
                if self.left == Left::Branches {
                    fx.push(Effect::LoadBranches);
                }
                self.message.set(if ok {
                    "run finished".into()
                } else {
                    "run finished with errors".into()
                });
                let _ = fx;
            }
        }
    }

    fn term_event(&mut self, ev: TermEvent, fx: &mut Vec<Effect>) {
        match ev {
            TermEvent::Key(k) if k.kind != KeyEventKind::Release => self.key(k, fx),
            TermEvent::Mouse(m) => self.mouse(m, fx),
            TermEvent::Paste(text) => match (self.focus, self.right) {
                (Focus::Terminal, Right::Shell) => {
                    let bracketed = self
                        .shell
                        .as_ref()
                        .is_some_and(|s| s.parser.screen().bracketed_paste());
                    let mut data = Vec::new();
                    if bracketed {
                        data.extend_from_slice(b"\x1b[200~");
                    }
                    data.extend_from_slice(text.as_bytes());
                    if bracketed {
                        data.extend_from_slice(b"\x1b[201~");
                    }
                    fx.push(Effect::ShellWrite(data));
                }
                (Focus::Terminal, Right::Console) => {
                    if let Some(t) = self.selected_target() {
                        fx.push(Effect::Session(Request::Input {
                            name: t,
                            data: text,
                        }));
                    }
                }
                _ => {}
            },
            TermEvent::Resize(w, h) => {
                self.size = (w, h);
                let r = view::areas(self).right;
                fx.push(Effect::ShellResize {
                    rows: r.height.saturating_sub(2),
                    cols: r.width.saturating_sub(2),
                });
            }
            _ => {}
        }
    }

    fn key(&mut self, k: KeyEvent, fx: &mut Vec<Effect>) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.reload.is_some() {
            match k.code {
                KeyCode::Char('y') if !ctrl => self.answer_reload(true, fx),
                KeyCode::Esc => self.answer_reload(false, fx),
                _ => {}
            }
            return;
        }
        // 複製の名前を聞く窓。
        if let Some(c) = &mut self.copy {
            match k.code {
                KeyCode::Esc => self.answer_copy(false, fx),
                KeyCode::Enter if !c.name.is_empty() => self.answer_copy(true, fx),
                KeyCode::Backspace => {
                    c.name.pop();
                }
                KeyCode::Char(ch) if !ctrl => c.name.push(ch),
                _ => {}
            }
            return;
        }
        // マージの確認の窓。うっかり打ったキーで進まないよう、書いてあるキーだけが効く。
        if let Some(m) = &self.merge {
            match k.code {
                KeyCode::Esc => self.answer_merge(None, fx),
                KeyCode::Char(c) if !ctrl => {
                    let on = m.choices().into_iter().find(|(_, key, _)| *key == c);
                    if let Some((_, _, on)) = on {
                        self.answer_merge(Some(on), fx);
                    }
                }
                _ => {}
            }
            return;
        }
        // 確認の窓。
        if self.confirm.is_some() {
            match k.code {
                // Ctrl+Y(やり直し)を `y` と取り違えて実行しない。
                KeyCode::Char(c) if ctrl && c != 'c' => {}
                // 実行の設定は、窓を開いたまま変える。
                KeyCode::Char('+' | '=') => self.run_jobs = (self.run_jobs + 1).min(1024),
                KeyCode::Char('-') => self.run_jobs = self.run_jobs.saturating_sub(1).max(1),
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.confirm_run(fx),
                _ => self.confirm_cancel(),
            }
            return;
        }
        // More のメニュー: コマンドのキーで実行し、ほかのキーで閉じる。
        if self.menu {
            self.menu = false;
            if let KeyCode::Char(c) = k.code
                && !ctrl
                && let Some(b) = self.button_for_key(c)
                && b != view::Button::More
            {
                self.press(b, fx);
            }
            return;
        }
        // 右ペインにフォーカスがあるときは、Ctrl-O 以外のキーをすべて渡す。
        if self.focus == Focus::Terminal {
            if ctrl && k.code == KeyCode::Char('o') {
                self.stop_editing();
                self.focus = Focus::Tree;
                return;
            }
            match self.right {
                Right::Params => self.params_key(k, fx),
                Right::Shell => {
                    let app_cursor = self
                        .shell
                        .as_ref()
                        .is_some_and(|s| s.parser.screen().application_cursor());
                    if let Some(s) = self.shell.as_mut() {
                        s.parser.screen_mut().set_scrollback(0);
                    }
                    if let Some(bytes) = keys::encode(k, app_cursor) {
                        fx.push(Effect::ShellWrite(bytes));
                    }
                }
                Right::Console => {
                    if let (Some(t), Some(bytes)) = (self.selected_target(), keys::encode(k, false))
                    {
                        self.log_scroll = 0;
                        self.page_scroll = 0;
                        fx.push(Effect::Session(Request::Input {
                            name: t,
                            data: String::from_utf8_lossy(&bytes).into_owned(),
                        }));
                    }
                }
                Right::Target | Right::Help | Right::Branch => self.focus = Focus::Tree,
            }
            return;
        }
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit_unless_running(fx);
            return;
        }
        if ctrl && let KeyCode::Char(c) = k.code {
            // Ctrl と一緒の文字は、コマンドのキーとして扱わない。
            self.undo_key(c, fx);
            return;
        }
        match k.code {
            KeyCode::Char('n') => self.enlarge_notices(!self.notices_big),
            KeyCode::Esc if self.notices_big => self.enlarge_notices(false),
            KeyCode::Char('q') => self.quit_unless_running(fx),
            KeyCode::Tab | KeyCode::BackTab if !self.notices_big => {
                self.focus = if self.focus == Focus::Tree && !self.notices.is_empty() {
                    Focus::Notices
                } else {
                    Focus::Tree
                };
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Enter | KeyCode::Char('j' | 'k' | 'c')
                if self.focus == Focus::Notices =>
            {
                self.notice_key(k);
            }
            KeyCode::Char('b') => {
                let to = match self.left {
                    Left::Jobs => Left::Branches,
                    Left::Branches => Left::Jobs,
                };
                self.show_left(to, fx);
            }
            KeyCode::Char('i' | 'e') if self.left == Left::Branches => self.jobs_only(),
            KeyCode::Char('i') => self.start_typing(),
            KeyCode::Char('e') => match self.definition() {
                Some(o) => fx.push(Effect::Open(o)),
                None => self
                    .message
                    .set("select a job to edit its definition".into()),
            },
            KeyCode::Char(c) if view::tabs(self).iter().any(|t| view::tab_key(*t) == c) => {
                if let Some(t) = view::tabs(self).iter().find(|t| view::tab_key(**t) == c) {
                    let t = *t;
                    self.select_tab(t, fx);
                }
            }
            KeyCode::Char(c) if self.button_for_key(c).is_some() => {
                if let Some(b) = self.button_for_key(c) {
                    self.press(b, fx);
                }
            }
            _ if self.focus == Focus::Notices => self.notice_key(k),
            _ if self.left == Left::Branches => self.branch_key(k, fx),
            KeyCode::Up | KeyCode::Down if k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.extend_picks(k.code == KeyCode::Down);
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home => self.move_selection(isize::MIN / 2),
            KeyCode::End => self.move_selection(isize::MAX / 2),
            KeyCode::Left => self.set_fold(false),
            KeyCode::Right => self.set_fold(true),
            KeyCode::Enter => self.toggle_fold(),
            KeyCode::Esc if !self.picked.is_empty() => {
                self.picked.clear();
                self.message
                    .set("nothing picked: commands work on the current row".into());
            }
            KeyCode::Char('[') => self.scroll_log(5),
            KeyCode::Char(']') => self.scroll_log(-5),
            _ => {}
        }
    }

    /// お知らせを画面いっぱいに広げるか、元に戻す。
    fn enlarge_notices(&mut self, big: bool) {
        self.notices_big = big;
        self.notice_scroll = usize::MAX;
        self.notice_selected = self.notices.len().saturating_sub(1);
        self.focus = if big { Focus::Notices } else { Focus::Tree };
    }

    fn notice_key(&mut self, k: KeyEvent) {
        let n = self.notices.len();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.notice_selected = self.notice_selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.notice_selected = (self.notice_selected + 1).min(n.saturating_sub(1));
            }
            KeyCode::Enter => return self.open_notice(self.notice_selected),
            KeyCode::Char('c') => {
                self.notices.retain(|x| x.input_wait);
                self.notice_selected = 0;
                self.notice_scroll = 0;
                self.notices_big = false;
                self.focus = Focus::Tree;
            }
            _ => {}
        }
        // 選んだお知らせの全体が見えるところまで動かす。
        let a = view::areas(self).notices;
        let height = usize::from(a.height.saturating_sub(2)).max(1);
        let rows = view::notice_rows(self, usize::from(a.width.saturating_sub(2)));
        let mine = |(i, _): &(usize, _)| *i == self.notice_selected;
        if let (Some(first), Some(last)) = (rows.iter().position(mine), rows.iter().rposition(mine))
        {
            let top = view::notice_top(self);
            self.notice_scroll = top.max((last + 1).saturating_sub(height)).min(first);
        }
    }

    pub fn open_notice(&mut self, idx: usize) {
        self.notice_selected = idx;
        let Some(n) = self.notices.get(idx).cloned() else {
            return;
        };
        if let Some(t) = &n.target {
            self.notices_big = false;
            self.unpick();
            if self.left == Left::Branches {
                self.left = Left::Jobs;
                self.right = self.jobs_right;
            }
            self.jump_to(t);
            if n.input_wait {
                self.right = Right::Console;
                self.start_typing();
            }
        }
    }

    /// Console で、選んだジョブの標準入力にキーを送り始める。
    pub fn start_typing(&mut self) {
        match self.selected_target() {
            Some(t) if self.status_of(&t) == JobStatus::Running => {
                self.right = Right::Console;
                self.focus = Focus::Terminal;
                self.log_scroll = 0;
                self.page_scroll = 0;
                self.message.set(format!("typing into {t}; Ctrl-O to stop"));
            }
            _ => self
                .message
                .set("select a running job to type into it".into()),
        }
    }

    fn set_fold(&mut self, open: bool) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        let rows = self.rows();
        let Some((_, node)) = rows.iter().find(|(_, n)| n.path == sel) else {
            return;
        };
        if !node.children.is_empty() {
            let path = node.path.clone();
            self.folds.insert(path, open);
        } else if !open && let Some((parent, _)) = sel.rsplit_once('.') {
            // 子で ← を押したら親へ。
            let parent = parent.to_string();
            self.unpick();
            self.look_at(parent);
            self.ensure_visible();
        }
    }

    fn toggle_fold(&mut self) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        let rows = self.rows();
        if let Some((_, node)) = rows.iter().find(|(_, n)| n.path == sel)
            && !node.children.is_empty()
        {
            let open = self.expanded(node);
            self.folds.insert(sel, !open);
        }
    }

    /// 右ペインを動かす。`delta` が正なら古い方(上)へ。
    fn scroll_log(&mut self, delta: isize) {
        if let Some(total) = self.page_len() {
            self.page_scroll = self
                .page_scroll
                .saturating_add_signed(-delta)
                .min(total.saturating_sub(1));
            return;
        }
        if self.right == Right::Shell {
            if let Some(s) = self.shell.as_mut() {
                let cur = s.parser.screen().scrollback();
                s.parser
                    .screen_mut()
                    .set_scrollback(cur.saturating_add_signed(delta));
            }
            return;
        }
        // いちばん上までさかのぼったら、ログの先頭が画面の先頭に来るところで止める。
        let total = self.log_target().map_or(0, |t| self.log_lines(&t).len());
        let height = usize::from(view::areas(self).right.height.saturating_sub(2));
        self.log_scroll = self
            .log_scroll
            .saturating_add_signed(delta)
            .min(total.saturating_sub(height));
    }

    /// 上から読むペイン(Job detail と Help)なら、その(折り返した後の)行数。
    pub fn page_len(&self) -> Option<usize> {
        matches!(self.right, Right::Target | Right::Help | Right::Branch)
            .then(|| view::page_rows(self).len())
    }

    fn confirm_run(&mut self, fx: &mut Vec<Effect>) {
        if let Some(c) = self.confirm.take() {
            if let Some(branch) = c.branch {
                self.message.set(format!("opening {branch} to run it…"));
                fx.push(Effect::RunIn {
                    branch,
                    jobs: self.run_jobs,
                });
                return;
            }
            // 進み具合が見えるように、ジョブの一覧に移る。
            self.show_left(Left::Jobs, fx);
            self.message.set(format!(
                "starting {} job(s), up to {} at a time",
                c.will_run, self.run_jobs
            ));
            fx.push(Effect::Submit(RunRequest {
                jobs: Some(self.run_jobs),
                ..c.request
            }));
        }
    }

    fn confirm_cancel(&mut self) {
        self.confirm = None;
        self.message.set("cancelled".into());
    }

    fn planned(&mut self, c: Confirm) {
        if c.will_run == 0
            && let Some(b) = &c.branch
        {
            self.message.set(format!("{b}: already up to date"));
        } else if c.will_run == 0 {
            // 何を確かめた結果なのかが分かるように、頼んだものの名前を出す。
            let what = match &c.request.targets[..] {
                [] => "everything".to_string(),
                [a] => a.clone(),
                [a, b] => format!("{a}, {b}"),
                [a, rest @ ..] => format!("{a} and {} more", rest.len()),
            };
            self.message
                .set(format!("{what}: already up to date; F to rerun anyway"));
        } else {
            self.message.clear();
            self.confirm = Some(c);
        }
    }

    /// 最新でないジョブを確かめ直す。確かめている最中なら、終わってからもう一度だけ行う。
    pub fn check_outdated(&mut self, fx: &mut Vec<Effect>) {
        if self.checking {
            self.recheck = true;
            return;
        }
        self.checking = true;
        self.moved_while_checking.clear();
        fx.push(Effect::CheckOutdated);
    }

    /// 動き始めた・成功したジョブは、もう「変わった」ではない。
    fn no_longer_outdated(&mut self, name: &str) {
        self.outdated.remove(name);
        if self.checking {
            self.moved_while_checking.insert(name.to_string());
        }
    }

    /// 今実行したら動くなら、その理由。ほかのジョブの実行中でも出す。
    pub fn outdated_reason(&self, name: &str) -> Option<&str> {
        self.outdated.get(name).map(String::as_str)
    }

    /// ジョブが最後に実際に動いたとき: (開始時刻, 所要時間)。今回の実行や履歴に実行の記録があれば
    /// それを、なければ(前回の結果をそのまま使っているなら)前回成功したときの記録を使う。
    pub fn ran(&self, name: &str) -> Option<(u64, Option<u64>)> {
        match self.start_ms.get(name) {
            Some(s) => Some((*s, self.took_ms.get(name).copied())),
            None => self.last_ran.get(name).map(|(s, d)| (*s, Some(*d))),
        }
    }

    /// 選んでいるジョブを定義している場所(Flowfile などの行)。
    pub fn definition(&self) -> Option<Open> {
        let t = self.targets.get(self.selected.as_deref()?)?;
        let l = t.location.as_ref()?;
        Some(Open::Edit {
            file: l.file.clone(),
            line: Some(l.line),
        })
    }

    fn button_for_key(&self, c: char) -> Option<Button> {
        Button::ALL.into_iter().find(|b| b.key() == c)
    }

    pub fn press(&mut self, b: Button, fx: &mut Vec<Effect>) {
        self.do_press(b, fx);
        if matches!(fx.last(), Some(Effect::Plan(_) | Effect::PlanIn(_))) {
            // 調べ終わるまでの間も、押したことが分かるように。
            self.message.set("checking what has to run…".into());
        }
    }

    /// `name` を全部動かす計画を立てる(開いているかどうかで、立て方が違う)。
    pub fn run_all_of(&self, name: &str) -> Effect {
        if name == self.here() {
            Effect::Plan(RunRequest::default())
        } else {
            Effect::PlanIn(name.to_string())
        }
    }

    /// 選んだジョブへの操作は、そのジョブが見えていないときは行わない。
    fn jobs_only(&mut self) {
        self.message
            .set("that works on jobs; press b to go back to them".into());
    }

    fn do_press(&mut self, b: Button, fx: &mut Vec<Effect>) {
        match b {
            // 一覧で選んでいるブランチを、全部動かす。
            Button::Run | Button::RunAll if self.left == Left::Branches => {
                let name = self.branch_names()[self.branch_row()].to_string();
                fx.push(self.run_all_of(&name));
            }
            Button::ForceRerun
            | Button::StopJob
            | Button::MarkChanged
            | Button::MakeBranch
            | Button::Accept
                if self.left == Left::Branches =>
            {
                self.jobs_only();
            }
            Button::Run | Button::ForceRerun | Button::MarkChanged | Button::Accept
                if self.refuse_fixed() => {}
            Button::Run => {
                fx.push(Effect::Plan(RunRequest {
                    targets: self.acting_on(),
                    ..RunRequest::default()
                }));
            }
            Button::RunAll => fx.push(Effect::Plan(RunRequest::default())),
            // 選んだターゲット(グループなら配下)を、最新でもやり直す。依存先は普通に判定する。
            Button::ForceRerun => match self.acting_on() {
                on if on.is_empty() => self.message.set("select what to rerun".into()),
                targets => fx.push(Effect::Plan(RunRequest {
                    targets,
                    force: true,
                    ..RunRequest::default()
                })),
            },
            Button::RerunFailed => {
                let failed: Vec<String> = self
                    .status
                    .iter()
                    .filter(|(_, s)| matches!(s, JobStatus::Failed | JobStatus::Cancelled))
                    .map(|(n, _)| n.clone())
                    .filter(|n| self.infos.iter().any(|i| &i.name == n && i.has_run))
                    .collect();
                if failed.is_empty() {
                    self.message.set("nothing has failed".into());
                } else {
                    fx.push(Effect::Plan(RunRequest {
                        targets: failed,
                        ..RunRequest::default()
                    }));
                }
            }
            Button::StopJob => {
                let mut on: Vec<String> = self.picked.iter().cloned().collect();
                if on.is_empty() {
                    on.extend(self.selected_target());
                }
                on.retain(|t| self.status_of(t) == JobStatus::Running);
                if on.is_empty() {
                    self.message.set("select a running job to stop it".into());
                } else {
                    self.message.set(format!("stopping {}", on.join(", ")));
                    for name in on {
                        fx.push(Effect::Session(Request::StopJob { name }));
                    }
                }
            }
            Button::StopAll => {
                self.message.set("stopping the run".into());
                fx.push(Effect::Session(Request::Stop));
            }
            Button::More => self.menu = true,
            Button::Gui => {
                if self.gui_open {
                    self.tell_gui(Link::Raise);
                    self.message.set("the GUI is already open".into());
                } else {
                    self.gui_open = true;
                    self.message.set("opening the GUI…".into());
                    fx.push(Effect::OpenGui);
                }
            }
            Button::MakeBranch => self.ask_create(),
            Button::MarkChanged => match self.acting_on() {
                on if on.is_empty() => {
                    self.message
                        .set("select a job or a namespace to mark".into());
                }
                on => fx.push(Effect::MarkChanged(on)),
            },
            Button::Accept => match self.acting_on() {
                on if on.is_empty() => {
                    self.message
                        .set("select a job or a namespace to accept".into());
                }
                on => fx.push(Effect::Accept(on)),
            },
            Button::Reload => {
                self.message.set("reloading…".into());
                fx.push(Effect::AskReload);
            }
            Button::Quit => self.quit_unless_running(fx),
        }
    }

    /// 終了する。実行中は終了しない(動かしたまま忘れないように、先に止めてもらう)。
    fn quit_unless_running(&mut self, fx: &mut Vec<Effect>) {
        if self.running {
            self.message.set("cannot quit while running".into());
            self.notify(
                Level::Warning,
                None,
                "to quit, stop the run first: Stop all (S)".into(),
            );
            return;
        }
        self.quit = true;
        fx.push(Effect::Quit);
    }

    fn reset_params_view(&mut self) {
        self.param_selected = 0;
        self.param_scroll = 0;
        self.editing = None;
    }

    /// Params タブに見せる値(`params` の添字)。
    ///
    /// - ジョブを選んでいれば、そのジョブが使う変数と引数、効いている Template の既定値
    /// - namespace を選んでいれば、その中で定義された値
    /// - 何も選んでいないか「すべて」なら全部
    pub fn visible_params(&self) -> Vec<usize> {
        use fm_lang::params::ParamKind;
        let all = 0..self.params.len();
        let Some(sel) = self.selected.as_deref().filter(|_| !self.params_all) else {
            return all.collect();
        };
        if let Some(t) = self.targets.get(sel) {
            let uses: HashSet<&str> = t.uses.iter().map(String::as_str).collect();
            return all
                .filter(|&i| {
                    let p = &self.params[i];
                    match p.kind {
                        ParamKind::Variable | ParamKind::Argument => {
                            uses.contains(p.label.as_str())
                        }
                        ParamKind::Default => {
                            let mine = format!("{sel}.{}", p.key);
                            let overridden = self
                                .params
                                .iter()
                                .any(|q| q.kind == ParamKind::Argument && q.label == mine);
                            t.template
                                .as_deref()
                                .is_some_and(|tp| p.label == format!("{tp}.{}", p.key))
                                && uses.contains(mine.as_str())
                                && !overridden
                        }
                    }
                })
                .collect();
        }
        let prefix = format!("{sel}.");
        all.filter(|&i| self.params[i].label.starts_with(&prefix))
            .collect()
    }

    /// Params タブの、画面の `y` の行にある値(`visible_params` の添字)。
    fn param_row_at(&self, y: u16) -> Option<usize> {
        // 枠(1 行)と表の見出し(2 行)の下が、見えている先頭の行。枠と全文の行は除く。
        let r = view::areas(self).right;
        let row = usize::from(y.checked_sub(r.y + 3)?);
        let height = usize::from(r.height.saturating_sub(5));
        let at = row + self.param_scroll;
        (row < height && at < self.visible_params().len()).then_some(at)
    }

    /// 値を打つのをやめる。Enter を押していないので保存はせず、打ちかけていたならそう伝える。
    fn stop_editing(&mut self) {
        let Some(typed) = self.editing.take() else {
            return;
        };
        let visible = self.visible_params();
        if let Some(p) = visible.get(self.param_selected).map(|&i| &self.params[i])
            && p.value != typed
        {
            self.message
                .set(format!("{} not changed (Enter saves)", p.label));
        }
    }

    /// Ctrl+Z で値の変更を元に戻し、Ctrl+Y でやり直す。
    fn undo_key(&mut self, c: char, fx: &mut Vec<Effect>) {
        let (step, last) = match c {
            'z' => (Step::Undo, self.undo.last()),
            'y' => (Step::Redo, self.redo.last()),
            _ => return,
        };
        let word = if step == Step::Undo { "undo" } else { "redo" };
        let Some(e) = last.cloned() else {
            self.message.set(format!("nothing to {word}"));
            return;
        };
        let (now, next) = match step {
            Step::Undo => (e.to, e.from),
            _ => (e.from, e.to),
        };
        let same = |p: &&fm_lang::params::Param| {
            (p.kind, &p.label, &p.file, &p.key)
                == (e.param.kind, &e.param.label, &e.param.file, &e.param.key)
        };
        // エディタなどで別の値になっていたら、その変更を消さないように手を出さない。
        match self.params.iter().find(same) {
            Some(p) if p.value == now => fx.push(Effect::SetParam {
                param: p.clone(),
                value: next,
                step,
            }),
            _ => {
                self.message.set(format!(
                    "cannot {word}: {} was changed elsewhere",
                    e.param.label
                ));
            }
        }
    }

    /// 値を書き換えたあとに呼ぶ。`params` は、読み直した新しい一覧。
    pub fn param_written(
        &mut self,
        old: fm_lang::params::Param,
        params: Vec<fm_lang::params::Param>,
        step: Step,
    ) {
        self.params = params;
        match step {
            Step::Undo => self.redo.extend(self.undo.pop()),
            Step::Redo => self.undo.extend(self.redo.pop()),
            Step::Edit => {
                let new = self.params.iter().find(|p| {
                    (p.kind, &p.label, &p.file, &p.key)
                        == (old.kind, &old.label, &old.file, &old.key)
                });
                if let Some(to) = new.map(|p| p.value.clone()).filter(|v| *v != old.value) {
                    self.redo.clear();
                    self.undo.push(ParamEdit {
                        from: old.value.clone(),
                        to,
                        param: old.clone(),
                    });
                }
            }
        }
        // 変わった行が見えていれば、そこへ移る。
        let at = self
            .visible_params()
            .iter()
            .position(|&i| self.params[i].label == old.label && self.params[i].kind == old.kind);
        if let Some(at) = at {
            self.param_selected = at;
            self.show_param_row();
        }
    }

    /// Params タブのキー。編集中は文字を受け取り、Enter で確定、Esc で取り消す。
    fn params_key(&mut self, k: KeyEvent, fx: &mut Vec<Effect>) {
        if let Some(buf) = self.editing.as_mut() {
            match k.code {
                KeyCode::Enter => {
                    let value = buf.clone();
                    self.editing = None;
                    let visible = self.visible_params();
                    if let Some(p) = visible
                        .get(self.param_selected)
                        .and_then(|&i| self.params.get(i))
                        .cloned()
                    {
                        fx.push(Effect::SetParam {
                            param: p,
                            value,
                            step: Step::Edit,
                        });
                    }
                }
                KeyCode::Esc => self.editing = None,
                KeyCode::Tab | KeyCode::BackTab => {
                    // enum なら、候補を順に切り替える。
                    let visible = self.visible_params();
                    if let Some(choices) = visible
                        .get(self.param_selected)
                        .and_then(|&i| self.params.get(i))
                        .and_then(|p| p.ty.choices())
                        .filter(|c| !c.is_empty())
                        .map(<[String]>::to_vec)
                    {
                        let n = choices.len();
                        let now = self.editing.clone().unwrap_or_default();
                        let cur = choices.iter().position(|c| *c == now);
                        let next = match (cur, k.code == KeyCode::BackTab) {
                            (Some(i), false) => (i + 1) % n,
                            (Some(i), true) => (i + n - 1) % n,
                            (None, _) => 0,
                        };
                        if let Some(b) = self.editing.as_mut() {
                            *b = choices[next].clone();
                        }
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => buf.push(c),
                // 打っている途中なら、打ち始める前の値に戻す。
                KeyCode::Char('z') => {
                    let visible = self.visible_params();
                    let p = visible.get(self.param_selected).map(|&i| &self.params[i]);
                    self.editing = p.map(|p| p.value.clone());
                }
                _ => {}
            }
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL)
            && let KeyCode::Char(c) = k.code
        {
            self.undo_key(c, fx);
            return;
        }
        let visible = self.visible_params();
        let n = visible.len();
        match k.code {
            KeyCode::Char('a') => {
                self.params_all = !self.params_all;
                self.reset_params_view();
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.param_selected = self.param_selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.param_selected = (self.param_selected + 1).min(n.saturating_sub(1));
            }
            KeyCode::Enter => {
                if let Some(p) = visible
                    .get(self.param_selected)
                    .and_then(|&i| self.params.get(i))
                {
                    self.editing = Some(p.value.clone());
                }
            }
            KeyCode::Esc => self.focus = Focus::Tree,
            _ => {}
        }
        self.show_param_row();
    }

    /// 選んでいる値の行が見えるところまでスクロールする。
    fn show_param_row(&mut self) {
        // 枠・表の見出し 2 行・下の全文 1 行を除いた高さ。
        let height = usize::from(view::areas(self).right.height.saturating_sub(5)).max(1);
        if self.param_selected < self.param_scroll {
            self.param_scroll = self.param_selected;
        } else if self.param_selected >= self.param_scroll + height {
            self.param_scroll = self.param_selected + 1 - height;
        }
    }

    /// 今の左側の幅。
    pub fn left_width(&self) -> u16 {
        match self.left {
            Left::Jobs => self.jobs_width,
            Left::Branches => self.branches_width,
        }
    }

    /// ジョブを見るときの右ペインのタブ(左がブランチの一覧なら、戻ったときのもの)。
    pub fn jobs_tab(&self) -> Right {
        match self.left {
            Left::Jobs => self.right,
            Left::Branches => self.jobs_right,
        }
    }

    /// 左の一覧に合った、右ペインの最初のタブ。
    fn home(&self) -> Right {
        match self.left {
            Left::Jobs => Right::Console,
            Left::Branches => Right::Branch,
        }
    }

    /// 左の一覧を切り替える。右ペインも、それに合うものに替える。
    pub fn show_left(&mut self, left: Left, fx: &mut Vec<Effect>) {
        if self.left == left {
            return;
        }
        self.left = left;
        self.notices_big = false;
        self.focus = Focus::Tree;
        self.page_scroll = 0;
        match left {
            Left::Jobs => self.right = self.jobs_right,
            Left::Branches => {
                self.jobs_right = self.right;
                self.right = Right::Branch;
                fx.push(Effect::LoadBranches);
            }
        }
        // 左の幅が変わると、右の Shell の大きさも変わる。
        if self.shell.is_some() {
            let r = view::areas(self).right;
            fx.push(Effect::ShellResize {
                rows: r.height.saturating_sub(2),
                cols: r.width.saturating_sub(2),
            });
        }
    }

    /// 今開いているのはどれか(本体は `main`)。
    pub fn here(&self) -> &str {
        self.branch.as_deref().unwrap_or(MAIN)
    }

    /// 最後に更新したとき(編集したか、まだなら作ったとき)。
    pub fn updated_ms(&self, b: &BranchRow) -> u64 {
        let h = self.health.get(&b.name);
        h.map_or(b.created_ms, |h| h.updated_ms(b.created_ms))
    }

    /// 左の Branches に並べるもの: 本体(いつも先頭)と、全部のブランチ(更新の新しい順)。
    pub fn branch_names(&self) -> Vec<&str> {
        let mut rows: Vec<&BranchRow> = self.branches.iter().collect();
        rows.sort_by_key(|b| std::cmp::Reverse(self.updated_ms(b)));
        let names = rows.into_iter().map(|b| b.name.as_str());
        std::iter::once(MAIN).chain(names).collect()
    }

    pub fn branch_row(&self) -> usize {
        let names = self.branch_names();
        names.iter().position(|n| *n == self.branch_at).unwrap_or(0)
    }

    fn look_at_branch(&mut self, row: usize) {
        let names = self.branch_names();
        let name = names[row.min(names.len() - 1)].to_string();
        if self.branch_at != name || self.right != Right::Branch {
            self.branch_at = name;
            self.right = Right::Branch;
            self.page_scroll = 0;
        }
    }

    /// ブランチの複製の名前を聞く。空いている名前(`x-2` など)を入れておく。
    pub fn ask_copy(&mut self, from: String) {
        let stem = match from.rsplit_once('-') {
            _ if from == MAIN => "try",
            Some((s, n)) if n.parse::<u32>().is_ok() && !s.is_empty() => s,
            _ => &from,
        };
        let taken = self.branch_names();
        let first = (from == MAIN).then(|| stem.to_string());
        let name = first
            .into_iter()
            .chain((2..).map(|k| format!("{stem}-{k}")))
            .find(|n| !taken.contains(&n.as_str()))
            .unwrap_or_default();
        self.copy = Some(CopyAsk {
            from,
            what: Naming::Copy,
            name,
        });
    }

    /// 名前を変える窓を出す。今の名前から直せるように、入れておく。
    pub fn ask_rename(&mut self, from: String) {
        self.copy = Some(CopyAsk {
            name: from.clone(),
            from,
            what: Naming::Rename,
        });
    }

    /// 名前を変え終えた。
    pub fn renamed(&mut self, from: &str, to: &str) {
        if let Some(h) = self.health.remove(from) {
            self.health.insert(to.into(), h);
        }
        if self.branch_at == from {
            self.branch_at = to.into();
        }
        if self.branch.as_deref() == Some(from) {
            self.branch = Some(to.into());
        }
        self.message.set(format!("renamed {from} to {to}"));
    }

    /// 今選んでいるものからブランチを作るなら、その範囲。作られた子は、それを作る親で表す。
    pub fn branch_scope(&self) -> Vec<String> {
        let mut scope: Vec<String> = Vec::new();
        for mut n in self.acting_on() {
            let up = |n: &str| self.infos.iter().find(|i| i.name == n)?.parent.clone();
            while let Some(p) = up(&n) {
                n = p;
            }
            if !scope.contains(&n) {
                scope.push(n);
            }
        }
        scope
    }

    /// 選んでいるジョブやグループを範囲にして、ブランチを作る窓を出す。
    fn ask_create(&mut self) {
        if self.branch.is_some() {
            self.message
                .set("only in main: press b, choose main, Enter; then select and press B".into());
            return;
        }
        let scope = self.branch_scope();
        let Some(first) = scope.first() else {
            self.message
                .set("select the jobs or groups it works on first".into());
            return;
        };
        let stem: String = first
            .rsplit('.')
            .next()
            .unwrap_or(first)
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let taken = self.branch_names();
        let name = std::iter::once(stem.clone())
            .chain((2..).map(|k| format!("{stem}-{k}")))
            .find(|n| !taken.contains(&n.as_str()))
            .unwrap_or_default();
        self.copy = Some(CopyAsk {
            from: MAIN.into(),
            what: Naming::Create(scope),
            name,
        });
    }

    /// `names`(新しい Flowfile のジョブ)で作り直すと一覧から消える、動いたことのあるジョブ。
    /// 作られた子は、親が残るなら残す。
    pub fn gone_with(&self, names: &HashSet<&str>) -> Vec<String> {
        let stays = |i: &TargetInfo| {
            let mut n = i;
            loop {
                if names.contains(n.name.as_str()) {
                    return true;
                }
                let up = n.parent.as_ref();
                match up.and_then(|p| self.infos.iter().find(|x| &x.name == p)) {
                    Some(p) => n = p,
                    None => return false,
                }
            }
        };
        let gone = self.infos.iter().filter(|i| i.has_run && !stays(i));
        gone.filter(|i| self.ran(&i.name).is_some())
            .map(|i| i.name.clone())
            .collect()
    }

    /// 読み直しの確認の窓への答え。
    fn answer_reload(&mut self, yes: bool, fx: &mut Vec<Effect>) {
        self.reload = None;
        if yes {
            self.message.set("reloading…".into());
            fx.push(Effect::Reload);
        } else {
            self.message
                .set("not reloaded: this is the flow as of the last build".into());
        }
    }

    fn answer_copy(&mut self, yes: bool, fx: &mut Vec<Effect>) {
        let Some(c) = self.copy.take() else { return };
        if !yes {
            self.message.set("cancelled".into());
            return;
        }
        if c.what == Naming::Rename && c.name == c.from {
            self.message.set("the name is the same".into());
            return;
        }
        self.message.set(match c.what {
            Naming::Rename => format!("renaming {}…", c.from),
            _ => format!("making branch {}…", c.name),
        });
        fx.push(match c.what {
            Naming::Create(scope) => Effect::CreateBranch {
                name: c.name,
                scope,
            },
            Naming::Copy => Effect::CopyBranch {
                from: c.from,
                name: c.name,
            },
            Naming::Rename => Effect::RenameBranch {
                from: c.from,
                to: c.name,
            },
        });
    }

    /// 左が Branches のときの、一覧を動くキー。
    fn branch_key(&mut self, k: KeyEvent, fx: &mut Vec<Effect>) {
        let row = self.branch_row();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.look_at_branch(row.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.look_at_branch(row + 1),
            KeyCode::Home => self.look_at_branch(0),
            KeyCode::End => self.look_at_branch(usize::MAX),
            KeyCode::Enter if self.branch_names()[row] != self.here() => {
                fx.push(Effect::SwitchBranch(self.branch_names()[row].to_string()));
            }
            KeyCode::Char('[') => self.scroll_log(5),
            KeyCode::Char(']') => self.scroll_log(-5),
            _ => {}
        }
    }

    /// 右ペインのタブを切り替える。
    pub fn select_tab(&mut self, tab: Right, fx: &mut Vec<Effect>) {
        self.notices_big = false;
        match tab {
            Right::Console | Right::Target | Right::Help | Right::Branch => {
                self.right = tab;
                self.focus = Focus::Tree;
                self.log_scroll = 0;
                self.page_scroll = 0;
            }
            Right::Params => {
                self.right = Right::Params;
                self.focus = Focus::Terminal;
                self.editing = None;
                fx.push(Effect::LoadParams);
                self.message
                    .set("↑↓ select, Enter edit, Ctrl-O leave".into());
            }
            Right::Shell => {
                self.right = Right::Shell;
                self.focus = Focus::Terminal;
                if self.shell.is_none() {
                    let r = view::areas(self).right;
                    fx.push(Effect::SpawnShell {
                        rows: r.height.saturating_sub(2),
                        cols: r.width.saturating_sub(2),
                    });
                }
                self.message.set("shell; Ctrl-O to leave".into());
            }
        }
    }

    fn mouse(&mut self, m: MouseEvent, fx: &mut Vec<Effect>) {
        let a: Areas = view::areas(self);
        let (x, y) = (m.column, m.row);
        let inside = |r: ratatui::layout::Rect| {
            x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(l) = view::reload_layout(self) {
                    if inside(l.yes) {
                        self.answer_reload(true, fx);
                    } else if inside(l.cancel) {
                        self.answer_reload(false, fx);
                    }
                    return;
                }
                if let Some(l) = view::copy_layout(self) {
                    if inside(l.yes) {
                        self.answer_copy(true, fx);
                    } else if inside(l.cancel) {
                        self.answer_copy(false, fx);
                    }
                    return;
                }
                if let Some(l) = view::merge_layout(self) {
                    if inside(l.cancel) {
                        self.answer_merge(None, fx);
                    } else if let Some((_, on)) = l.choices.iter().find(|(r, _)| inside(*r)) {
                        self.answer_merge(Some(*on), fx);
                    }
                    return;
                }
                if let Some(l) = view::confirm_layout(self) {
                    // 確認の窓: ボタンだけが効く(外をクリックしても閉じない)。
                    if inside(l.run) {
                        self.confirm_run(fx);
                    } else if inside(l.cancel) {
                        self.confirm_cancel();
                    } else if inside(l.plus) {
                        self.run_jobs = (self.run_jobs + 1).min(1024);
                    } else if inside(l.minus) {
                        self.run_jobs = self.run_jobs.saturating_sub(1).max(1);
                    }
                    return;
                }
                if self.menu {
                    // メニューの中ならそのコマンド、外なら閉じるだけ。
                    self.menu = false;
                    if inside(view::menu_area(self))
                        && let Some(b) = view::menu_item_at(self, y)
                    {
                        self.press(b, fx);
                    }
                    return;
                }
                // お知らせの題の行は、広げるか戻す。
                if inside(a.notices) && y == a.notices.y && x != a.divider {
                    self.stop_editing();
                    self.enlarge_notices(!self.notices_big);
                    return;
                }
                // 編集中の行以外をクリックしたら、編集をやめる。
                let on_row = inside(a.right).then(|| self.param_row_at(y)).flatten();
                if self.editing.is_some() {
                    if self.right == Right::Params && on_row == Some(self.param_selected) {
                        self.focus = Focus::Terminal;
                        return;
                    }
                    self.stop_editing();
                }
                if x == a.divider && y < a.bar.y && !self.notices_big {
                    self.dragging = true;
                } else if inside(a.bar) {
                    if let Some(b) = view::button_at(self, x) {
                        self.press(b, fx);
                    }
                } else if inside(a.tabs) {
                    if let Some(t) = view::tab_at(self, x) {
                        self.select_tab(t, fx);
                    }
                } else if self.notices_big {
                    let width = usize::from(a.notices.width.saturating_sub(2));
                    let row = usize::from(y - a.notices.y - 1) + view::notice_top(self);
                    let row = view::notice_rows(self, width).get(row).map(|(i, _)| *i);
                    if let Some(row) = row {
                        self.open_notice(row);
                    }
                } else if inside(a.left_tabs) {
                    if let Some(l) = view::left_tab_at(self, x) {
                        self.show_left(l, fx);
                    }
                } else if inside(a.tree) {
                    self.focus = Focus::Tree;
                    // 枠と表の見出しの下が、見えている先頭の行。
                    let first = a.tree.y + 1 + view::TREE_HEADER;
                    if y < first {
                        return;
                    }
                    if self.left == Left::Branches {
                        if let Some(row) = view::branch_at_line(self, usize::from(y - first)) {
                            self.look_at_branch(row);
                        }
                        return;
                    }
                    let row = usize::from(y - first) + self.tree_scroll;
                    let rows: Vec<(usize, String, bool)> = self
                        .rows()
                        .iter()
                        .map(|(d, n)| (*d, n.path.clone(), !n.children.is_empty()))
                        .collect();
                    if let Some((_, path, group)) = rows.get(row).cloned() {
                        // 左端の □ か Ctrl+クリックなら、足すか外す。
                        if x < a.tree.x + 1 + view::PICK_W
                            || m.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            self.toggle_pick(&path);
                            return;
                        }
                        self.unpick();
                        let same = self.selected.as_deref() == Some(path.as_str());
                        self.selected = Some(path);
                        self.log_scroll = 0;
                        self.page_scroll = 0;
                        if !same {
                            self.reset_params_view();
                        }
                        if group && same {
                            self.toggle_fold();
                        }
                    }
                } else if inside(a.notices) {
                    let row =
                        usize::from(y.saturating_sub(a.notices.y + 1)) + view::notice_top(self);
                    let width = usize::from(a.notices.width.saturating_sub(2));
                    let row = view::notice_rows(self, width).get(row).map(|(i, _)| *i);
                    if let Some(row) = row {
                        self.open_notice(row);
                    }
                } else if inside(a.right) {
                    match self.right {
                        // 入力を待っているジョブだけ、クリックで打ち始める。そうでなければ、見るために
                        // 触っただけで r や q がジョブに送られてしまう(打ちたいときは i)。
                        Right::Console => {
                            if self
                                .selected_target()
                                .is_some_and(|t| self.waiting_input.contains(&t))
                            {
                                self.start_typing();
                            } else if self.focus != Focus::Terminal {
                                self.focus = Focus::Tree;
                                // 打てるとき(動いているとき)だけ、打ち方を知らせる。
                                if let Some(t) = self
                                    .selected_target()
                                    .filter(|t| self.status_of(t) == JobStatus::Running)
                                {
                                    self.message.set(format!("press i to type into {t}"));
                                }
                            }
                        }
                        Right::Shell => self.focus = Focus::Terminal,
                        Right::Params => {
                            self.focus = Focus::Terminal;
                            // クリックした行を、そのまま編集する。空いた所なら、何も編集しない。
                            if let Some(row) = on_row {
                                self.param_selected = row;
                                let i = self.visible_params()[row];
                                self.editing = Some(self.params[i].value.clone());
                            }
                        }
                        Right::Target | Right::Branch => {
                            // 行に結びついた操作(ファイルを開く・ブランチの操作)をする。
                            let row =
                                usize::from(y.saturating_sub(a.right.y + 1)) + self.page_scroll;
                            if let Some((_, Some(e))) = view::page_rows(self).into_iter().nth(row) {
                                fx.push(e);
                            }
                        }
                        Right::Help => {}
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let w = x.clamp(view::MIN_LEFT, self.size.0.saturating_sub(view::MIN_RIGHT));
                match self.left {
                    Left::Jobs => self.jobs_width = w,
                    Left::Branches => self.branches_width = w,
                }
                let r = view::areas(self).right;
                fx.push(Effect::ShellResize {
                    rows: r.height.saturating_sub(2),
                    cols: r.width.saturating_sub(2),
                });
            }
            MouseEventKind::Up(_) => self.dragging = false,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let delta: isize = if m.kind == MouseEventKind::ScrollUp {
                    -3
                } else {
                    3
                };
                if self.notices_big {
                    self.notice_scroll = view::notice_top(self).saturating_add_signed(delta);
                } else if inside(a.tree) && self.left == Left::Branches {
                    let row = self.branch_row();
                    self.look_at_branch(row.saturating_add_signed(delta.signum()));
                } else if inside(a.tree) {
                    let max = self.rows().len().saturating_sub(1);
                    self.tree_scroll = self.tree_scroll.saturating_add_signed(delta).min(max);
                } else if inside(a.notices) {
                    self.notice_scroll = view::notice_top(self).saturating_add_signed(delta);
                } else if inside(a.right) {
                    self.scroll_log(-delta);
                }
            }
            _ => {}
        }
    }
}

/// 表示用に、端末の制御文字(色・カーソル移動)を取り除く。`\r` で上書きされる進捗表示は最後の部分を残す。
pub fn strip_ansi(s: &str) -> String {
    let s = s.rsplit('\r').find(|p| !p.is_empty()).unwrap_or("");
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::AppEvent;
    use fm_engine::session::Envelope;

    fn info(name: &str, order: usize, deps: &[&str]) -> TargetInfo {
        TargetInfo {
            name: name.into(),
            parent: None,
            deps: deps.iter().map(|s| s.to_string()).collect(),
            order,
            managed: false,
            has_run: true,
        }
    }

    fn app() -> App {
        App::new(
            vec![
                info("rtl.a", 0, &[]),
                info("rtl.b", 1, &[]),
                info("cpu.alu", 2, &["rtl.a"]),
            ],
            0,
        )
    }

    fn run(event: Event) -> AppEvent {
        AppEvent::Notice(Envelope {
            ticket: Some(1),
            event: SessionNotice::Run { event },
        })
    }

    fn key(c: KeyCode) -> AppEvent {
        AppEvent::Term(TermEvent::Key(KeyEvent::new(c, KeyModifiers::NONE)))
    }

    fn finished(name: &str, status: JobStatus) -> AppEvent {
        run(Event::JobFinished {
            name: name.into(),
            status,
            at_ms: 0,
            duration_ms: 1000,
            exit_code: Some(0),
            reason: Some("exit code 1".into()),
        })
    }

    #[test]
    fn finished_groups_fold_and_failures_become_notices() {
        let mut a = app();
        a.update(finished("rtl.a", JobStatus::Ok));
        a.update(finished("rtl.b", JobStatus::Ok));
        a.update(finished("cpu.alu", JobStatus::Failed));
        let paths: Vec<String> = a.rows().iter().map(|(_, n)| n.path.clone()).collect();
        // 最上位の階層は、全部成功しても畳まない。
        assert_eq!(paths, vec!["rtl", "rtl.a", "rtl.b", "cpu", "cpu.alu"]);

        // それより下の階層は、全部成功したら畳む。失敗があれば開いたまま。
        let mut b = App::new(
            vec![
                info("top.rtl.a", 0, &[]),
                info("top.rtl.b", 1, &[]),
                info("top.cpu.alu", 2, &[]),
            ],
            0,
        );
        b.update(finished("top.rtl.a", JobStatus::Ok));
        b.update(finished("top.rtl.b", JobStatus::Ok));
        b.update(finished("top.cpu.alu", JobStatus::Failed));
        let paths: Vec<String> = b.rows().iter().map(|(_, n)| n.path.clone()).collect();
        assert_eq!(paths, vec!["top", "top.rtl", "top.cpu", "top.cpu.alu"]);
        assert_eq!(a.notices.len(), 1);
        assert_eq!(a.notices[0].target.as_deref(), Some("cpu.alu"));
    }

    #[test]
    fn clicking_a_notice_jumps_to_its_job() {
        let mut a = app();
        a.update(finished("rtl.a", JobStatus::Ok));
        a.update(finished("rtl.b", JobStatus::Ok));
        a.notify(Level::Warning, Some("rtl.b".into()), "look".into());
        a.selected = Some("cpu.alu".into());
        let notices = view::areas(&a).notices;
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: notices.x + 2,
            row: notices.y + 1,
            modifiers: KeyModifiers::NONE,
        };
        a.update(AppEvent::Term(TermEvent::Mouse(click)));
        assert_eq!(a.selected.as_deref(), Some("rtl.b"));
        // 畳まれていた rtl が開いている。
        assert!(a.rows().iter().any(|(_, n)| n.path == "rtl.b"));
    }

    #[test]
    fn input_mode_sends_keys_to_the_job() {
        let mut a = app();
        a.update(run(Event::JobStarted {
            name: "cpu.alu".into(),
            at_ms: 0,
        }));
        a.update(run(Event::InputWait {
            name: "cpu.alu".into(),
            waiting: true,
            detail: "sh".into(),
        }));
        assert!(a.notices[0].input_wait);
        a.selected = Some("cpu.alu".into());
        a.update(key(KeyCode::Char('i')));
        assert_eq!(a.focus, Focus::Terminal);
        let fx = a.update(key(KeyCode::Char('y')));
        assert_eq!(
            fx,
            vec![Effect::Session(Request::Input {
                name: "cpu.alu".into(),
                data: "y".into()
            })]
        );
        // q もジョブへの入力になる(TUI は終了しない)。
        let fx = a.update(key(KeyCode::Char('q')));
        assert!(
            !a.quit
                && matches!(&fx[0], Effect::Session(Request::Input { data, .. }) if data == "q")
        );
        a.update(run(Event::InputWait {
            name: "cpu.alu".into(),
            waiting: false,
            detail: String::new(),
        }));
        assert!(a.notices.is_empty());
        let ctrl_o = AppEvent::Term(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        )));
        a.update(ctrl_o);
        assert_eq!(a.focus, Focus::Tree);
    }

    #[test]
    fn run_asks_for_confirmation() {
        let mut a = app();
        a.selected = Some("cpu".into());
        let fx = a.update(key(KeyCode::Char('r')));
        assert_eq!(
            fx,
            vec![Effect::Plan(RunRequest {
                targets: vec!["cpu".into()],
                ..RunRequest::default()
            })]
        );
        let c = Confirm {
            request: RunRequest::default(),
            will_run: 2,
            up_to_date: 1,
            ..Confirm::default()
        };
        a.update(AppEvent::Planned(Ok(c)));
        // 確認の窓で、同時実行数を変えられる。
        a.run_jobs = 4;
        a.update(key(KeyCode::Char('+')));
        assert!(a.confirm.is_some());
        let fx = a.update(key(KeyCode::Char('y')));
        assert_eq!(
            fx,
            vec![Effect::Submit(RunRequest {
                jobs: Some(5),
                ..RunRequest::default()
            })]
        );

        // Force rerun は、選んだものを最新でもやり直す依頼になる。
        let fx = a.update(key(KeyCode::Char('F')));
        assert_eq!(
            fx,
            vec![Effect::Plan(RunRequest {
                targets: vec!["cpu".into()],
                force: true,
                ..RunRequest::default()
            })]
        );
    }

    #[test]
    fn tabs_are_separate_from_commands() {
        let mut a = app();
        a.selected = Some("cpu.alu".into());
        a.update(key(KeyCode::Char('d')));
        assert_eq!(a.right, Right::Target);
        let tabs = view::areas(&a).tabs;
        let mut x = tabs.x;
        while view::tab_at(&a, x) != Some(Right::Console) {
            x += 1;
        }
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: tabs.y,
            modifiers: KeyModifiers::NONE,
        };
        a.update(AppEvent::Term(TermEvent::Mouse(click)));
        assert_eq!(a.right, Right::Console);
    }

    #[test]
    fn params_tab_edits_a_value() {
        let mut a = app();
        let fx = a.update(key(KeyCode::Char('p')));
        assert_eq!(fx, vec![Effect::LoadParams]);
        assert_eq!(a.focus, Focus::Terminal);
        let p = fm_lang::params::Param {
            kind: fm_lang::params::ParamKind::Variable,
            label: "chip.freq".into(),
            file: "Flowfile".into(),
            line: 2,
            key: "freq".into(),
            value: "500".into(),
            ty: fm_lang::types::Ty::Int {
                min: None,
                max: None,
            },
        };
        a.params = vec![p.clone()];
        a.params_all = true;
        a.update(key(KeyCode::Enter));
        assert_eq!(a.editing.as_deref(), Some("500"));
        a.update(key(KeyCode::Backspace));
        a.update(key(KeyCode::Backspace));
        a.update(key(KeyCode::Backspace));
        for c in "600".chars() {
            a.update(key(KeyCode::Char(c)));
        }
        let fx = a.update(key(KeyCode::Enter));
        assert_eq!(
            fx,
            vec![Effect::SetParam {
                param: p,
                value: "600".into(),
                step: Step::Edit,
            }]
        );
        assert!(a.editing.is_none());
    }

    #[test]
    fn params_follow_the_selected_job() {
        use fm_lang::params::{Param, ParamKind};
        let mut a = app();
        let p = |kind, label: &str, key: &str| Param {
            kind,
            label: label.into(),
            file: "Flowfile".into(),
            line: 1,
            key: key.into(),
            value: "v".into(),
            ty: fm_lang::types::Ty::Str,
        };
        a.params = vec![
            p(ParamKind::Variable, "cpu.freq", "freq"),
            p(ParamKind::Variable, "rtl.width", "width"),
            p(ParamKind::Default, "lib.synth.effort", "effort"),
            p(ParamKind::Default, "lib.synth.module", "module"),
            p(ParamKind::Argument, "cpu.alu.module", "module"),
        ];
        let mut t = fm_graph::Target::new("cpu.alu");
        t.template = Some("lib.synth".into());
        t.uses = vec![
            "cpu.freq".into(),
            "cpu.alu.module".into(),
            "cpu.alu.effort".into(),
        ];
        a.targets.insert("cpu.alu".into(), t);
        a.selected = Some("cpu.alu".into());
        let labels = |a: &App| -> Vec<String> {
            a.visible_params()
                .iter()
                .map(|&i| a.params[i].label.clone())
                .collect()
        };
        // 使う変数・自分の引数・引数で上書きされていない既定値だけ。
        assert_eq!(
            labels(&a),
            vec!["cpu.freq", "lib.synth.effort", "cpu.alu.module"]
        );
        a.selected = Some("rtl".into());
        assert_eq!(labels(&a), vec!["rtl.width"]);
        a.params_all = true;
        assert_eq!(labels(&a).len(), 5);
    }

    #[test]
    fn clicking_a_params_row_selects_that_row() {
        use fm_lang::params::{Param, ParamKind};
        let mut a = app();
        a.params_all = true;
        a.params = (0..5)
            .map(|i| Param {
                kind: ParamKind::Variable,
                label: format!("v{i}"),
                file: "Flowfile".into(),
                line: i + 1,
                key: format!("v{i}"),
                value: "x".into(),
                ty: fm_lang::types::Ty::Str,
            })
            .collect();
        a.right = Right::Params;
        let right = view::areas(&a).right;
        let click = |row: u16| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: right.x + 5,
                row,
                modifiers: KeyModifiers::NONE,
            }))
        };
        // 描画では、枠の下に見出し 2 行があり、その下から各行が並ぶ。
        // クリックした行が選ばれ、そのまま編集が始まる。
        a.update(click(right.y + 3 + 2));
        assert_eq!(a.param_selected, 2);
        assert_eq!(a.editing.as_deref(), Some("x"));
        a.update(click(right.y + 3));
        assert_eq!(a.param_selected, 0);
        // 見出しをクリックしても選び直さない。
        a.update(click(right.y + 1));
        assert_eq!(a.param_selected, 0);
    }

    #[test]
    fn enum_values_are_picked_with_tab() {
        use fm_lang::params::{Param, ParamKind};
        let mut a = app();
        a.params_all = true;
        a.right = Right::Params;
        a.focus = Focus::Terminal;
        a.params = vec![Param {
            kind: ParamKind::Default,
            label: "lib.synth.effort".into(),
            file: "Flowfile".into(),
            line: 1,
            key: "effort".into(),
            value: "medium".into(),
            ty: fm_lang::types::Ty::parse("Enum(low, medium, high)").unwrap(),
        }];
        a.update(key(KeyCode::Enter));
        assert_eq!(a.editing.as_deref(), Some("medium"));
        a.update(key(KeyCode::Tab));
        assert_eq!(a.editing.as_deref(), Some("high"));
        a.update(key(KeyCode::Tab));
        assert_eq!(a.editing.as_deref(), Some("low"));
        a.update(key(KeyCode::BackTab));
        assert_eq!(a.editing.as_deref(), Some("high"));
        let fx = a.update(key(KeyCode::Enter));
        assert!(
            matches!(&fx[..], [Effect::SetParam { value, .. }] if value == "high"),
            "{fx:?}"
        );
    }

    #[test]
    fn job_detail_scrolls_even_without_a_log() {
        let mut a = app();
        let mut t = fm_graph::Target::new("cpu.alu");
        t.inputs = (0..200)
            .map(|i| (format!("in{i}"), format!("rtl/f{i}.v")))
            .collect();
        a.targets.insert("cpu.alu".into(), t);
        a.selected = Some("cpu.alu".into());
        a.right = Right::Target;
        let right = view::areas(&a).right;
        let wheel = |kind| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind,
                column: right.x + 5,
                row: right.y + 5,
                modifiers: KeyModifiers::NONE,
            }))
        };
        // ホイールを下へ回すと、下の行が見えてくる(ログがなくても)。
        a.update(wheel(MouseEventKind::ScrollDown));
        assert_eq!(a.page_scroll, 3);
        a.update(key(KeyCode::Char(']')));
        assert_eq!(a.page_scroll, 8);
        a.update(key(KeyCode::Char('[')));
        a.update(wheel(MouseEventKind::ScrollUp));
        assert_eq!(a.page_scroll, 0);
        // 最後の行より先へは行かない。
        for _ in 0..100 {
            a.update(key(KeyCode::Char(']')));
        }
        assert_eq!(a.page_scroll, a.page_len().unwrap() - 1);
        // 選び直すと先頭に戻る。
        a.jump_to("cpu.alu");
        assert_eq!(a.page_scroll, 0);
    }

    #[test]
    fn job_detail_opens_inputs_outputs_and_the_definition() {
        let mut a = app();
        let mut t = fm_graph::Target::new("cpu.alu");
        t.location = Some(fm_graph::Location {
            file: "Flowfile".into(),
            line: 12,
        });
        t.inputs = vec![("src".into(), "src/alu.c".into())];
        t.outputs = vec![("bin".into(), "build/alu".into())];
        a.targets.insert("cpu.alu".into(), t);
        a.selected = Some("cpu.alu".into());
        a.right = Right::Target;
        let right = view::areas(&a).right;
        let rows = view::page_rows(&a);
        let row_of = |text: &str| {
            rows.iter()
                .position(|(l, _)| l.to_string().contains(text))
                .unwrap_or_else(|| panic!("no row with {text}"))
        };
        let click = |row: usize| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: right.x + 5,
                row: right.y + 1 + u16::try_from(row).unwrap(),
                modifiers: KeyModifiers::NONE,
            }))
        };
        let edit_def = Effect::Open(Open::Edit {
            file: "Flowfile".into(),
            line: Some(12),
        });
        assert_eq!(
            a.update(click(row_of("defined at"))),
            vec![edit_def.clone()]
        );
        assert_eq!(
            a.update(click(row_of("src/alu.c"))),
            vec![Effect::Open(Open::Edit {
                file: "src/alu.c".into(),
                line: None
            })]
        );
        assert_eq!(
            a.update(click(row_of("build/alu"))),
            vec![Effect::Open(Open::View {
                file: "build/alu".into()
            })]
        );
        // 見出しなど、開くものがない行は何もしない。
        assert!(a.update(click(0)).is_empty());
        assert_eq!(a.update(key(KeyCode::Char('e'))), vec![edit_def]);
    }

    #[test]
    fn more_menu_holds_the_other_commands() {
        let mut a = app();
        // 下の列には、よく使うものと More だけ。
        assert!(!view::Button::BAR.contains(&view::Button::RunAll));
        assert!(a.update(key(KeyCode::Char('m'))).is_empty());
        assert!(a.menu);
        // メニューの中でキーを押すと、閉じてそのコマンドを実行する。
        let fx = a.update(key(KeyCode::Char('a')));
        assert!(!a.menu);
        assert_eq!(fx, vec![Effect::Plan(RunRequest::default())]);
        // ほかのキーは閉じるだけ。
        a.update(key(KeyCode::Char('m')));
        assert!(a.update(key(KeyCode::Esc)).is_empty());
        assert!(!a.menu);
        // クリックでも選べる。
        a.update(key(KeyCode::Char('m')));
        let r = view::menu_area(&a);
        // 見出しをクリックしても、何も起きない。
        assert_eq!(view::menu_item_at(&a, r.y + 1), None);
        // どのコマンドも、ちょうど 1 つの系統にある。
        for b in view::Button::ALL {
            let n = view::menu_rows().iter().filter(|r| **r == Ok(b)).count();
            assert_eq!(n, usize::from(b != view::Button::More), "{b:?}");
        }
        let row = view::menu_rows()
            .iter()
            .position(|b| *b == Ok(view::Button::RunAll))
            .unwrap();
        let fx = a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x + 3,
            row: r.y + 1 + u16::try_from(row).unwrap(),
            modifiers: KeyModifiers::NONE,
        })));
        assert_eq!(fx, vec![Effect::Plan(RunRequest::default())]);
        // メニューを開かなくても、キーはそのまま効く。
        a.confirm = None;
        assert_eq!(
            a.update(key(KeyCode::Char('a'))),
            vec![Effect::Plan(RunRequest::default())]
        );
    }

    #[test]
    fn changed_jobs_are_marked_until_they_run() {
        let mut a = app();
        // 確かめ始めると、終わるまで重ねて頼まない。
        let mut fx = Vec::new();
        a.check_outdated(&mut fx);
        a.check_outdated(&mut fx);
        assert_eq!(fx, vec![Effect::CheckOutdated]);
        let map: BTreeMap<String, String> =
            [("cpu.alu".to_string(), "input rtl/a.v changed".to_string())].into();
        a.update(AppEvent::Checked(Ok(Checked {
            missing: Vec::new(),
            outdated: map,
            last_ran: [("rtl.a".to_string(), (1_000, 2_000))].into(),
        })));
        assert!(a.checking, "asked twice, so it checks once more");
        // 前回の結果をそのまま使うジョブは、前回成功したときの時刻と所要時間を出す。
        assert_eq!(a.ran("rtl.a"), Some((1_000, Some(2_000))));
        assert_eq!(a.ran("rtl.b"), None);
        assert_eq!(a.outdated_reason("cpu.alu"), Some("input rtl/a.v changed"));
        a.checking = false;
        a.recheck = false;
        // ほかのジョブの実行中でも出し、実行が終わったら確かめ直す。
        a.running = true;
        assert_eq!(a.outdated_reason("cpu.alu"), Some("input rtl/a.v changed"));
        let fx = a.update(run(Event::RunFinished {
            ok: true,
            at_ms: 0,
            counts: Default::default(),
        }));
        assert!(fx.contains(&Effect::CheckOutdated), "{fx:?}");
        // 時間では確かめ直さない。R(Reload)で読み直す。
        let mut a = app();
        for _ in 0..100 {
            assert!(a.update(AppEvent::Tick).is_empty());
        }
        assert_eq!(a.update(key(KeyCode::Char('R'))), vec![Effect::AskReload]);
        // 実行前の計画でも、調べたジョブの ↻ を新しくする。
        a.outdated.insert("rtl.a".into(), "old".into());
        a.update(AppEvent::Planned(Ok(Confirm {
            will_run: 1,
            checked: vec!["rtl.a".into(), "cpu.alu".into()],
            changed: [("cpu.alu".to_string(), "input changed".to_string())].into(),
            ..Confirm::default()
        })));
        assert_eq!(a.outdated_reason("rtl.a"), None);
        assert_eq!(a.outdated_reason("cpu.alu"), Some("input changed"));
    }

    #[test]
    fn confirm_buttons_can_be_clicked() {
        let mut a = app();
        a.run_jobs = 4;
        a.confirm = Some(Confirm {
            will_run: 1,
            ..Confirm::default()
        });
        let click = |r: ratatui::layout::Rect| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + 1,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }))
        };
        let l = view::confirm_layout(&a).unwrap();
        a.update(click(l.plus));
        a.update(click(l.plus));
        a.update(click(l.minus));
        assert_eq!(a.run_jobs, 5);
        // 窓の中の、ボタンでないところを押しても閉じない。
        a.update(click(l.area));
        assert!(a.confirm.is_some());
        let fx = a.update(click(l.run));
        assert_eq!(
            fx,
            vec![Effect::Submit(RunRequest {
                jobs: Some(5),
                ..RunRequest::default()
            })]
        );
        a.confirm = Some(Confirm::default());
        let l = view::confirm_layout(&a).unwrap();
        assert!(a.update(click(l.cancel)).is_empty());
        assert!(a.confirm.is_none());
    }

    #[test]
    fn clicking_a_job_row_below_the_table_header() {
        let mut a = app();
        let tree = view::areas(&a).tree;
        let click = |row: u16| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: tree.x + 6,
                row,
                modifiers: KeyModifiers::NONE,
            }))
        };
        let first = tree.y + 1 + view::TREE_HEADER;
        let rows: Vec<String> = a.rows().iter().map(|(_, n)| n.path.clone()).collect();
        a.update(click(first + 1));
        assert_eq!(a.selected.as_deref(), Some(rows[1].as_str()));
        // 見出しを押しても選び直さない。
        a.update(click(tree.y + 1));
        assert_eq!(a.selected.as_deref(), Some(rows[1].as_str()));
    }

    #[test]
    fn failure_wins_over_changed_in_one_display_state() {
        let mut a = app();
        let changed: BTreeMap<String, String> = ["rtl.a", "rtl.b", "cpu.alu"]
            .into_iter()
            .map(|n| (n.to_string(), "input changed".to_string()))
            .collect();
        a.outdated = changed;
        a.status.insert("rtl.a".into(), JobStatus::Failed);
        a.status.insert("rtl.b".into(), JobStatus::Ok);
        // 失敗は「変わった」より優先。「変わった」は前回成功したものだけ。
        assert_eq!(a.shown("rtl.a"), Shown::Status(JobStatus::Failed));
        assert_eq!(a.shown("rtl.b"), Shown::Changed);
        assert_eq!(a.shown("cpu.alu"), Shown::Unknown);
        // 階層のまとめも同じ状態から決まる(失敗がいちばん目立つ)。
        let rtl = a.nodes.iter().find(|n| n.path == "rtl").unwrap().clone();
        assert_eq!(a.summary(&rtl).2, Shown::Status(JobStatus::Failed));
        a.status.insert("rtl.a".into(), JobStatus::UpToDate);
        a.outdated.remove("rtl.a");
        assert_eq!(a.summary(&rtl).2, Shown::Changed);
        // 入力待ちは何より優先。
        a.waiting_input.insert("rtl.b".into());
        assert_eq!(a.shown("rtl.b"), Shown::Input);
        assert_eq!(a.summary(&rtl).2, Shown::Input);
    }

    #[test]
    fn branches_are_listed_on_the_left_and_explained_on_the_right() {
        use fm_engine::merge::{ChangeKind, Status};
        let row = |name: &str, status| BranchRow {
            name: name.into(),
            owner: "alice".into(),
            copied_from: None,
            writers: fm_engine::who::Writers {
                owner: Some("alice".into()),
                group: Some(("eda".into(), 1200)),
                others: false,
            },
            scope: "stats".into(),
            created_ms: 0,
            status,
            message: "faster".into(),
            asked_ms: Some(0),
            changes: vec![Change {
                path: "stats/main.c".into(),
                kind: ChangeKind::Modified,
                conflict: false,
                outside_scope: false,
                rebuilt: false,
            }],
        };
        let mut a = app();
        a.size = (170, 40);
        a.branches = vec![row("dev", Status::Pending), row("dev2", Status::None)];
        // 更新の新しい順に並び、本体はいつも先頭。
        let edited = |t| fm_engine::health::Health {
            edited: Some((t, "f".into())),
            ..Default::default()
        };
        a.health.insert("dev2".into(), edited(5));
        a.health.insert("main".into(), edited(1));
        assert_eq!(a.branch_names(), ["main", "dev2", "dev"]);
        a.health.insert("dev".into(), edited(9));
        assert_eq!(a.branch_names(), ["main", "dev", "dev2"]);
        a.right = Right::Target;
        let page = |a: &App| -> Vec<String> {
            let rows = view::page_rows(a);
            rows.iter().map(|(l, _)| l.to_string()).collect()
        };
        let has = |a: &App, text: &str| page(a).iter().any(|l| l.contains(text));
        let press = |a: &mut App, text: &str| {
            let right = view::areas(a).right;
            let i = page(a).iter().position(|l| l.contains(text));
            let i = i.unwrap_or_else(|| panic!("no {text} in {:#?}", page(a)));
            click(a, right.x + 4, right.y + 1 + u16::try_from(i).unwrap())
        };
        fn click(a: &mut App, column: u16, row: u16) -> Vec<Effect> {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })))
        }
        assert_eq!(a.update(key(KeyCode::Char('b'))), [Effect::LoadBranches]);
        assert_eq!((a.left, a.right), (Left::Branches, Right::Branch));
        assert!(has(&a, "You are here"));
        // 一覧のブランチをクリックすると、右にその詳細が出る(本体の下の線は、押しても何も起きない)。
        let tree = view::areas(&a).tree;
        assert!(a.branches_width > a.jobs_width && tree.width == a.branches_width);
        click(&mut a, tree.x + 4, tree.y + 1 + view::TREE_HEADER + 1);
        assert_eq!(a.branch_at, "main");
        click(&mut a, tree.x + 4, tree.y + 1 + view::TREE_HEADER + 2);
        assert_eq!(a.branch_at, "dev");
        for want in [
            "Made by",
            "alice, group eda (gid 1200)",
            ".fm/branches/dev",
            "Scope",
            "stats",
            "requested",
            "stats/main.c",
        ] {
            assert!(has(&a, want), "{want}: {:#?}", page(&a));
        }
        let switch = |n: &str| vec![Effect::SwitchBranch(n.into())];
        let preview = |into: &str, from: &str| {
            vec![Effect::PreviewMerge {
                into: into.into(),
                from: from.into(),
            }]
        };
        assert_eq!(press(&mut a, "[Open this branch"), switch("dev"));
        // 本体も複製できる。
        a.look_at_branch(0);
        assert_eq!(press(&mut a, "[Copy it"), [Effect::AskCopy("main".into())]);
        a.ask_copy("main".into());
        assert_eq!(a.copy.take().unwrap().name, "try");
        a.look_at_branch(1);
        // 状態と、最後に編集したとき。ファイルは差分を開く。
        a.health.insert(
            "dev".into(),
            fm_engine::health::Health {
                jobs: 3,
                failed: vec!["stats.bin".into()],
                to_run: vec!["stats.main".into()],
                edited: Some((9, "stats/main.c".into())),
            },
        );
        assert!(has(&a, "failed: stats.bin; 1 more to run"));
        assert!(has(&a, "(stats/main.c)"));
        assert_eq!(
            press(&mut a, "changed  stats/main.c"),
            [Effect::Open(Open::Diff {
                branch: "dev".into(),
                file: "stats/main.c".into()
            })]
        );
        assert_eq!(a.update(key(KeyCode::Enter)), switch("dev"));
        // 取り込みは、いつも確認の窓を通す。
        assert_eq!(press(&mut a, "[Accept"), preview("main", "dev"));
        assert_eq!(
            press(&mut a, "[Reject"),
            [Effect::MergeReject("dev".into())]
        );
        // 依頼がなくても取り込めるが、断るものはない。
        a.update(key(KeyCode::Down));
        assert_eq!(a.branch_at, "dev2");
        assert!(!has(&a, "[Accept") && !has(&a, "[Reject"));
        assert_eq!(
            press(&mut a, "[Merge it into main"),
            preview("main", "dev2")
        );
        // 複製: 空いている名前を勧め、書き換えもできる。
        assert_eq!(press(&mut a, "[Copy it"), [Effect::AskCopy("dev2".into())]);
        a.ask_copy("dev2".into());
        assert_eq!(a.copy.as_ref().unwrap().name, "dev2-2");
        a.update(key(KeyCode::Backspace));
        a.update(key(KeyCode::Char('q')));
        assert_eq!(
            a.update(key(KeyCode::Enter)),
            [Effect::CopyBranch {
                from: "dev2".into(),
                name: "dev2-q".into()
            }]
        );
        // 一覧では、選んでいるブランチを全部動かす。開いていないものなら、警告つきで確かめる。
        a.selected = Some("rtl.a".into());
        a.look_at_branch(0);
        assert_eq!(
            a.update(key(KeyCode::Char('r'))),
            [Effect::Plan(RunRequest::default())]
        );
        a.look_at_branch(1);
        assert_eq!(a.branch_at, "dev");
        for k in ['r', 'a'] {
            assert_eq!(
                a.update(key(KeyCode::Char(k))),
                [Effect::PlanIn("dev".into())]
            );
        }
        assert_eq!(
            press(&mut a, "[Run everything"),
            [Effect::PlanIn("dev".into())]
        );
        a.update(AppEvent::Planned(Ok(Confirm {
            branch: Some("dev".into()),
            will_run: 2,
            changed: [("rtl.a".to_string(), "x".to_string())].into(),
            ..Confirm::default()
        })));
        // 別のブランチの計画で、ここの表示を変えない。
        assert!(a.outdated.is_empty());
        let l = view::confirm_layout(&a).unwrap();
        assert!(l.title.contains("in dev"), "{}", l.title);
        let warn = l
            .lines
            .iter()
            .find(|l| l.to_string().contains("another branch"));
        assert_eq!(warn.unwrap().style.fg, Some(ratatui::style::Color::Yellow));
        assert_eq!(
            a.update(key(KeyCode::Char('y'))),
            [Effect::RunIn {
                branch: "dev".into(),
                jobs: a.run_jobs
            }]
        );
        // 見えていないジョブには、何もしない。
        assert!(a.update(key(KeyCode::Char('C'))).is_empty());
        assert!(a.message.get().unwrap().contains("press b"));
        a.look_at_branch(2);
        assert_eq!(a.branch_at, "dev2");
        // 戻れば、前に見ていたタブになる。
        a.update(key(KeyCode::Char('b')));
        assert_eq!((a.left, a.right), (Left::Jobs, Right::Target));

        // ブランチの中: 自分は依頼、ほかは切り替えと取り込み。
        a.branch = Some("dev2".into());
        a.show_left(Left::Branches, &mut Vec::new());
        assert_eq!(press(&mut a, "[Ask main"), [Effect::MergeRequest]);
        assert!(!has(&a, "[Open"));
        a.look_at_branch(0);
        assert_eq!(press(&mut a, "[Take what changed"), preview("dev2", "main"));
        assert_eq!(press(&mut a, "[Go to main"), switch("main"));
        a.look_at_branch(1);
        assert_eq!(press(&mut a, "[Take what changed"), preview("dev2", "dev"));
    }

    #[test]
    fn console_scrolling_stops_at_the_top_and_stays_put() {
        let mut a = app();
        a.selected = Some("cpu.alu".into());
        a.right = Right::Console;
        let out = |a: &mut App, line: &str| {
            a.update(run(Event::JobOutput {
                name: "cpu.alu".into(),
                line: line.into(),
            }))
        };
        for i in 0..300 {
            out(&mut a, &i.to_string());
        }
        let right = view::areas(&a).right;
        let height = usize::from(right.height - 2);
        let wheel = |kind| {
            AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind,
                column: right.x + 5,
                row: right.y + 5,
                modifiers: KeyModifiers::NONE,
            }))
        };
        // 上へ回し続けても、ログの先頭が画面の先頭に来たところで止まる。
        for _ in 0..200 {
            a.update(wheel(MouseEventKind::ScrollUp));
        }
        assert_eq!(a.log_scroll, 300 - height);
        // さかのぼっている間に行が増えても、見ている場所は動かない。
        a.update(wheel(MouseEventKind::ScrollDown));
        let before = a.log_scroll;
        out(&mut a, "new");
        assert_eq!(a.log_scroll, before + 1);
        // いちばん下にいるときは、新しい行についていく。
        for _ in 0..200 {
            a.update(wheel(MouseEventKind::ScrollDown));
        }
        assert_eq!(a.log_scroll, 0);
        out(&mut a, "newer");
        assert_eq!(a.log_scroll, 0);
    }

    #[test]
    fn the_gui_opens_from_the_tui() {
        let mut a = app();
        assert_eq!(a.update(key(KeyCode::Char('g'))), vec![Effect::OpenGui]);
        a.update(AppEvent::Problem("fm-gui exited: no display".into()));
        assert_eq!(a.notices.len(), 1);
    }

    #[test]
    fn quitting_waits_until_nothing_runs() {
        let started = || {
            run(Event::RunStarted {
                run_id: "r1".into(),
                targets: Vec::new(),
                planned: Vec::new(),
                jobs: 1,
                at_ms: 0,
            })
        };
        let ctrl_c = || {
            AppEvent::Term(TermEvent::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            )))
        };
        let mut a = app();
        a.update(started());
        for k in [key(KeyCode::Char('q')), ctrl_c()] {
            assert!(!a.update(k).contains(&Effect::Quit));
            assert!(!a.quit);
            assert!(a.message.get().unwrap().contains("cannot quit"));
            assert!(a.notices.last().unwrap().text.contains("Stop all (S)"));
        }
        let mut fx = Vec::new();
        a.press(Button::Quit, &mut fx);
        assert!(fx.is_empty() && !a.quit);
        // 止まれば終了できる。
        a.update(AppEvent::Disconnected);
        assert!(a.update(key(KeyCode::Char('q'))).contains(&Effect::Quit));
        assert!(a.quit);
    }

    #[test]
    fn a_group_explains_why_it_has_no_output() {
        let a = app();
        assert_eq!(
            a.group_jobs("rtl"),
            Some(vec!["rtl.a".into(), "rtl.b".into()])
        );
        assert_eq!(a.group_jobs("rtl.a"), None);
    }

    fn linked(a: &mut App) -> std::sync::mpsc::Receiver<Link> {
        let (tx, rx) = std::sync::mpsc::channel();
        a.update(AppEvent::GuiOpened(tx));
        rx
    }

    fn select(current: &str, picked: &[&str]) -> Link {
        Link::Select(Selection {
            current: Some(current.into()),
            picked: picked.iter().map(ToString::to_string).collect(),
        })
    }

    #[test]
    fn the_cursor_and_the_gui_follow_each_other() {
        let mut a = app();
        a.selected = Some("rtl.a".into());
        let rx = linked(&mut a);
        let sent = || rx.try_iter().collect::<Vec<_>>();
        // 開いたときは、開いているブランチと選択を GUI に映す。
        let show = |b: &str| Link::Show { branch: b.into() };
        assert_eq!(sent(), [show("main"), select("rtl.a", &[])]);
        // GUI で別のブランチを選んだら、そこへ移る。
        let open = |b: &str| AppEvent::Gui(Link::Open { branch: b.into() });
        assert_eq!(a.update(open("dev")), [Effect::SwitchBranch("dev".into())]);
        a.update(open("main"));
        assert_eq!(sent(), [show("main"), select("rtl.a", &[])]);
        // 畳んだグループの中でも、開いてそこへ移る。送り返しはしない。
        a.folds.insert("cpu".into(), false);
        a.update(AppEvent::Gui(select("cpu.alu", &[])));
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
        assert!(a.rows().iter().any(|(_, n)| n.path == "cpu.alu"));
        // 複数なら全部が対象になり、右に出すのは一覧で一番下のもの。
        a.update(AppEvent::Gui(select("rtl.b", &["rtl.a", "rtl.b"])));
        assert_eq!(a.selected.as_deref(), Some("rtl.b"));
        assert_eq!(a.acting_on(), ["rtl"]);
        assert_eq!(sent(), []);
        // こちらで動かしたら、GUI に送る。
        a.update(key(KeyCode::Esc));
        assert_eq!(sent(), [select("rtl.b", &[])]);
        // ここにないジョブは無視する。
        a.update(AppEvent::Gui(select("gone", &["gone"])));
        assert_eq!((a.selected.as_deref(), a.picked.len()), (Some("rtl.b"), 0));
        a.update(AppEvent::GuiClosed);
        assert!(a.gui.is_none());
    }

    #[test]
    fn clicking_a_job_drops_the_picks_but_changing_tabs_does_not() {
        let mut a = app();
        let tree = view::areas(&a).tree;
        let first = tree.y + 1 + view::TREE_HEADER;
        let row = |a: &App, name: &str| {
            let at = a.rows().iter().position(|(_, n)| n.path == name).unwrap();
            first + u16::try_from(at).unwrap()
        };
        let click = |a: &mut App, column, row| {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })));
        };
        let (a1, b1) = (row(&a, "rtl.a"), row(&a, "rtl.b"));
        click(&mut a, tree.x + 1, a1);
        // タブを変えても、選んだものは残る。
        a.update(key(KeyCode::Char('d')));
        assert_eq!(a.acting_on(), ["rtl.a"]);
        click(&mut a, tree.x + 10, b1);
        assert!(a.picked.is_empty());
        assert_eq!(a.acting_on(), ["rtl.b"]);
    }

    #[test]
    fn a_selection_in_the_gui_waits_while_the_tui_is_busy() {
        let mut a = app();
        a.selected = Some("rtl.a".into());
        let _rx = linked(&mut a);
        a.confirm = Some(Confirm::default());
        a.update(AppEvent::Gui(select("rtl.b", &[])));
        a.update(AppEvent::Gui(select("cpu.alu", &[])));
        assert_eq!(a.selected.as_deref(), Some("rtl.a"));
        a.update(key(KeyCode::Esc));
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
        // ジョブに打っている間に移ると、別のジョブへ打ってしまう。
        a.right = Right::Console;
        a.focus = Focus::Terminal;
        a.update(AppEvent::Gui(select("rtl.a", &[])));
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
        a.update(AppEvent::Term(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        ))));
        assert_eq!(a.selected.as_deref(), Some("rtl.a"));
    }

    #[test]
    fn a_merge_picked_in_the_gui_is_confirmed_here() {
        let change = |conflict| Change {
            path: "a.src".into(),
            kind: fm_engine::merge::ChangeKind::Modified,
            conflict,
            outside_scope: false,
            rebuilt: false,
        };
        let mut a = app();
        let rx = linked(&mut a);
        let ask = |a: &mut App, into: &str, changes| {
            let (into, from) = (into.to_string(), "y".to_string());
            let m = Link::Merge {
                into: into.clone(),
                from: from.clone(),
            };
            assert_eq!(
                a.update(AppEvent::Gui(m)),
                [Effect::PreviewMerge {
                    into: into.clone(),
                    from: from.clone()
                }]
            );
            a.update(AppEvent::MergePreview {
                into,
                from,
                result: Ok(changes),
            })
        };
        let merge = |into: &str, on| {
            vec![Effect::Merge {
                into: into.into(),
                from: "y".into(),
                on,
            }]
        };
        let answer = || match rx.try_iter().last() {
            Some(Link::Merged { result, .. }) => result,
            m => panic!("{m:?}"),
        };
        ask(&mut a, "x", vec![change(false)]);
        // 書いていないキーでは、進みも閉じもしない。
        for k in [KeyCode::Enter, KeyCode::Char('t'), KeyCode::Char('q')] {
            assert!(a.update(key(k)).is_empty() && a.merge.is_some());
        }
        assert_eq!(
            a.update(key(KeyCode::Char('y'))),
            merge("x", OnConflict::Refuse)
        );
        // 両方で変わっていれば、どちらを採るかを選ばないと進まない。
        ask(&mut a, "x", vec![change(true)]);
        assert!(a.update(key(KeyCode::Char('y'))).is_empty());
        assert_eq!(
            a.update(key(KeyCode::Char('k'))),
            merge("x", OnConflict::Mine)
        );
        ask(&mut a, "main", vec![change(true)]);
        assert!(a.update(key(KeyCode::Char('k'))).is_empty());
        // クリックでも答えられる。
        let l = view::merge_layout(&a).unwrap();
        let click = |a: &mut App, r: ratatui::layout::Rect| {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + 1,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            })))
        };
        assert_eq!(
            click(&mut a, l.choices[0].0),
            merge("main", OnConflict::Theirs)
        );
        ask(&mut a, "main", vec![change(true)]);
        let l = view::merge_layout(&a).unwrap();
        assert!(click(&mut a, l.cancel).is_empty() && a.merge.is_none());
        assert_eq!(answer(), Err("cancelled in the TUI".into()));
        // 名前の変更も GUI から頼める。今の名前から直せる。
        a.update(AppEvent::Gui(Link::Rename { from: "y".into() }));
        assert_eq!(a.copy.as_ref().unwrap().name, "y");
        assert!(a.update(key(KeyCode::Enter)).is_empty(), "same name");
        a.ask_rename("y".into());
        a.update(key(KeyCode::Char('2')));
        assert_eq!(
            a.update(key(KeyCode::Enter)),
            [Effect::RenameBranch {
                from: "y".into(),
                to: "y2".into()
            }]
        );
        a.branch_at = "y".into();
        a.renamed("y", "y2");
        assert_eq!(a.branch_at, "y2");
        // 複製も GUI から頼める。名前はここで聞く。
        a.update(AppEvent::Gui(Link::Copy {
            from: "main".into(),
        }));
        assert_eq!(a.left, Left::Branches);
        assert_eq!(a.copy.take().unwrap().name, "try");
        // 取り込むものがなければ、窓は出さない。
        ask(&mut a, "x", Vec::new());
        assert!(a.merge.is_none() && answer().is_err());
    }

    #[test]
    fn clicking_the_console_tells_how_to_type_only_while_the_job_runs() {
        let mut a = app();
        a.selected = Some("rtl.a".into());
        a.right = Right::Console;
        let r = view::areas(&a).right;
        let click = |a: &mut App| {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x + 3,
                row: r.y + 3,
                modifiers: KeyModifiers::NONE,
            })));
        };
        click(&mut a);
        assert_eq!(a.message.get(), None);
        a.status.insert("rtl.a".into(), JobStatus::Running);
        click(&mut a);
        assert_eq!(a.message.get(), Some("press i to type into rtl.a"));
        // クリックしただけでは、キーはジョブに送られない。
        assert_eq!(a.focus, Focus::Tree);
    }

    #[test]
    fn clicking_elsewhere_stops_editing_a_value() {
        let p = |label: &str| fm_lang::params::Param {
            kind: fm_lang::params::ParamKind::Variable,
            label: label.into(),
            file: "Flowfile".into(),
            line: 1,
            key: label.into(),
            value: "1".into(),
            ty: fm_lang::types::Ty::Str,
        };
        let mut a = app();
        a.update(key(KeyCode::Char('p')));
        a.params = vec![p("x"), p("y")];
        a.params_all = true;
        let click = |a: &mut App, column, row| {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })))
        };
        let areas = view::areas(&a);
        let (right, tree, notices) = (areas.right, areas.tree, areas.notices);
        let first = right.y + 3;
        let start = |a: &mut App| {
            click(a, right.x + 5, first);
            a.update(key(KeyCode::Char('2')));
            assert_eq!(a.editing.as_deref(), Some("12"));
        };
        // 編集中の行なら、打った内容はそのまま。
        start(&mut a);
        click(&mut a, right.x + 5, first);
        assert_eq!(a.editing.as_deref(), Some("12"));
        // 空いた所: 編集はやめるが、Params の行は選んだまま。書き込みもしない。
        assert!(click(&mut a, right.x + 5, first + 5).is_empty());
        assert_eq!((a.editing.clone(), a.focus), (None, Focus::Terminal));
        assert!(a.message.get().unwrap().contains("Enter saves"));
        // 別の行なら、そちらの編集に移る。
        start(&mut a);
        click(&mut a, right.x + 5, first + 1);
        assert_eq!((a.editing.as_deref(), a.param_selected), (Some("1"), 1));
        // Params の外と Ctrl-O でも。
        for (x, y) in [(tree.x + 6, tree.y + 1), (notices.x + 2, notices.y + 1)] {
            start(&mut a);
            click(&mut a, x, y);
            assert_eq!(a.editing, None);
        }
        start(&mut a);
        a.update(AppEvent::Term(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        ))));
        assert_eq!((a.editing.clone(), a.focus), (None, Focus::Tree));
    }

    #[test]
    fn ctrl_z_and_ctrl_y_undo_and_redo_values() {
        let ctrl = |c| {
            AppEvent::Term(TermEvent::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::CONTROL,
            )))
        };
        let p = |line, value: &str| fm_lang::params::Param {
            kind: fm_lang::params::ParamKind::Variable,
            label: "opt".into(),
            file: "Flowfile".into(),
            line,
            key: "opt".into(),
            value: value.into(),
            ty: fm_lang::types::Ty::Str,
        };
        let mut a = app();
        a.params = vec![p(1, "a")];
        assert!(a.update(ctrl('z')).is_empty());
        assert_eq!(a.message.get(), Some("nothing to undo"));
        a.param_written(p(1, "a"), vec![p(1, "b")], Step::Edit);
        // 上に行が増えて場所が動いても、今の場所に書き戻す。
        a.params = vec![p(5, "b")];
        let set = |from: &str, value: &str, step| {
            vec![Effect::SetParam {
                param: p(5, from),
                value: value.into(),
                step,
            }]
        };
        assert_eq!(a.update(ctrl('z')), set("b", "a", Step::Undo));
        a.param_written(p(5, "b"), vec![p(5, "a")], Step::Undo);
        assert!(a.update(ctrl('z')).is_empty());
        assert_eq!(a.update(ctrl('y')), set("a", "b", Step::Redo));
        a.param_written(p(5, "a"), vec![p(5, "b")], Step::Redo);
        // ほかで変えられていたら、手を出さない。
        a.params = vec![p(5, "someone else's")];
        assert!(a.update(ctrl('z')).is_empty());
        assert!(a.message.get().unwrap().contains("changed elsewhere"));
        // 新しく変えたら、やり直しはなくなる。
        a.params = vec![p(5, "b")];
        a.param_written(p(5, "b"), vec![p(5, "a")], Step::Undo);
        a.param_written(p(5, "a"), vec![p(5, "c")], Step::Edit);
        assert!(a.update(ctrl('y')).is_empty());
        // 確認の窓の Ctrl+Y は、実行にしない。Ctrl と一緒の文字はコマンドにもならない。
        a.confirm = Some(Confirm::default());
        assert!(a.update(ctrl('y')).is_empty());
        assert!(a.confirm.is_some());
        a.confirm = None;
        assert!(a.update(ctrl('r')).is_empty());
    }

    #[test]
    fn a_generated_job_is_undecided_until_its_parent_makes_it_again() {
        let child = |n: &str| TargetInfo {
            parent: Some("m".into()),
            ..info(n, 1, &[])
        };
        let mut m = info("m", 0, &[]);
        m.managed = true;
        let mut a = App::new(vec![m, child("m.a"), child("m.b")], 0);
        for n in ["m", "m.a", "m.b"] {
            a.status.insert(n.into(), JobStatus::Ok);
        }
        a.start_ms.insert("m.b".into(), 5);
        a.made
            .insert("m".into(), ["m.a".to_string(), "m.b".into()].into());
        let look = |a: &App| [a.shown("m"), a.shown("m.a"), a.shown("m.b")];
        let ok = Shown::Status(JobStatus::Ok);
        assert_eq!(look(&a), [ok, ok, ok]);
        a.outdated.insert("m".into(), "input changed".into());
        assert_eq!(
            look(&a),
            [Shown::Changed, Shown::Undecided, Shown::Undecided]
        );
        // 親が動いて、a だけを作り直した。b は前の結果が残っているだけ。
        a.update(run(Event::JobStarted {
            name: "m".into(),
            at_ms: 9,
        }));
        assert_eq!(a.undecided("m.b"), Some(Undecided::Next("m")));
        a.update(run(Event::TargetsAdded {
            parent: "m".into(),
            targets: vec![child("m.a")],
        }));
        a.update(finished("m", JobStatus::Ok));
        a.update(finished("m.a", JobStatus::Ok));
        assert_eq!(look(&a), [ok, ok, Shown::Undecided]);
        assert_eq!(a.undecided("m.b"), Some(Undecided::NotMade("m")));
        // 前の時刻は残る。
        assert_eq!(a.ran("m.b").unwrap().0, 5);
    }

    #[test]
    fn a_reload_that_drops_jobs_asks_first() {
        let mut m = info("m", 0, &[]);
        m.managed = true;
        let child = TargetInfo {
            parent: Some("m".into()),
            ..info("m.x", 1, &[])
        };
        let mut a = App::new(vec![m, child, info("old", 2, &[]), info("new", 3, &[])], 0);
        a.right = Right::Target;
        for n in ["m", "m.x", "old"] {
            a.start_ms.insert(n.into(), 1);
        }
        let gone = |a: &App, names: &[&str]| a.gone_with(&names.iter().copied().collect());
        // 作られた子は、親が残れば消えない。動いたことのないジョブは、消えても失うものがない。
        assert!(gone(&a, &["m", "old"]).is_empty());
        assert_eq!(gone(&a, &["m", "new"]), ["old"]);
        assert_eq!(gone(&a, &["old"]), ["m", "m.x"]);
        a.reload = Some(ReloadAsk {
            gone: vec!["old".into()],
        });
        for k in [KeyCode::Enter, KeyCode::Char('R')] {
            assert!(a.update(key(k)).is_empty() && a.reload.is_some());
        }
        let l = view::reload_layout(&a).unwrap();
        let text: Vec<String> = l.lines.iter().map(ToString::to_string).collect();
        assert!(text.concat().contains("fm log old"), "{text:?}");
        assert_eq!(a.update(key(KeyCode::Char('y'))), [Effect::Reload]);
        a.reload = Some(ReloadAsk { gone: Vec::new() });
        assert!(a.update(key(KeyCode::Esc)).is_empty() && a.reload.is_none());
    }

    #[test]
    fn notices_can_fill_the_screen() {
        let mut a = app();
        a.right = Right::Target;
        for k in 0..60 {
            let job = (k == 3).then(|| "cpu.alu".to_string());
            a.notify(Level::Error, job, format!("problem {k}"));
        }
        let click = |a: &mut App, column, row| {
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })));
        };
        let small = view::areas(&a).notices;
        assert!(small.height * 3 <= a.size.1);
        // 題の行をクリックすると広がり、新しいものから見える。
        click(&mut a, small.x + 3, small.y);
        let big = view::areas(&a).notices;
        assert_eq!((big.x, big.y, big.width), (0, 0, a.size.0));
        assert_eq!(a.notice_selected, 59);
        assert!(view::notice_top(&a) > 0);
        // もう一度で戻る。n と Esc でも同じ。
        click(&mut a, big.x + 3, big.y);
        assert_eq!(view::areas(&a).notices, small);
        a.update(key(KeyCode::Char('n')));
        a.update(key(KeyCode::Esc));
        assert!(!a.notices_big);
        // ジョブの知らせを選ぶと、元の画面に戻ってそのジョブへ飛ぶ。
        a.update(key(KeyCode::Char('n')));
        a.notice_scroll = 0;
        click(&mut a, 5, 1 + 3);
        assert!(!a.notices_big);
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
    }

    #[test]
    fn jobs_outside_the_branch_refuse_what_would_have_no_effect() {
        let mut a = app();
        a.right = Right::Target;
        a.branch = Some("dev".into());
        a.scope = Some(["cpu.alu".to_string()].into());
        assert!(a.is_fixed("rtl.a") && !a.is_fixed("cpu.alu"));
        a.selected = Some("rtl".into());
        for k in ['r', 'F', 'C', 'A'] {
            assert!(a.update(key(KeyCode::Char(k))).is_empty(), "{k}");
        }
        assert!(
            a.notices[0]
                .text
                .starts_with("rtl: outside this branch's scope")
        );
        // 範囲内のものが混ざっていれば、進める。
        a.picked = ["rtl.a".to_string(), "cpu.alu".into()].into();
        assert_eq!(
            a.update(key(KeyCode::Char('C'))),
            [Effect::MarkChanged(vec!["rtl.a".into(), "cpu".into()])]
        );
        a.scope = None;
        assert!(!a.is_fixed("rtl.a"));
    }

    #[test]
    fn a_result_taken_over_by_a_branch_counts_as_done() {
        let mut a = app();
        let check = |outdated: &[&str]| {
            AppEvent::Checked(Ok(Checked {
                last_ran: [("rtl.a".to_string(), (1, 2))].into(),
                outdated: outdated
                    .iter()
                    .map(|n| (n.to_string(), "x".into()))
                    .collect(),
                ..Checked::default()
            }))
        };
        assert_eq!(a.shown("rtl.a"), Shown::Unknown);
        a.update(check(&[]));
        assert_eq!(a.shown("rtl.a"), Shown::Status(JobStatus::Ok));
        assert_eq!(a.shown("rtl.b"), Shown::Unknown);
        a.update(check(&["rtl.a"]));
        assert_eq!(a.shown("rtl.a"), Shown::Changed);
    }

    #[test]
    fn a_branch_is_made_for_what_is_selected() {
        let mut a = app();
        a.right = Right::Target;
        a.infos.push(TargetInfo {
            parent: Some("cpu.alu".into()),
            ..info("cpu.alu.x", 9, &[])
        });
        let infos = a.infos.clone();
        a.set_infos(infos);
        a.picked = ["rtl.a".to_string(), "rtl.b".into(), "cpu.alu.x".into()].into();
        a.update(key(KeyCode::Char('B')));
        let c = a.copy.clone().unwrap();
        // メニューにも、先に選ぶことと、今の範囲が出る。
        let help = view::menu_help(&a, view::Button::MakeBranch);
        assert_eq!(help, "it will work on what is selected now: rtl, cpu.alu");
        // グループにまとめ、作られた子は親で表す。
        assert_eq!(c.what, Naming::Create(vec!["rtl".into(), "cpu.alu".into()]));
        assert_eq!(c.name, "rtl");
        assert_eq!(
            a.update(key(KeyCode::Enter)),
            [Effect::CreateBranch {
                name: "rtl".into(),
                scope: vec!["rtl".into(), "cpu.alu".into()]
            }]
        );
        a.update(AppEvent::Copied {
            name: "rtl".into(),
            result: Ok(()),
        });
        assert_eq!((a.left, a.branch_at.as_str()), (Left::Branches, "rtl"));
        // ブランチの中では作らない。
        a.show_left(Left::Jobs, &mut Vec::new());
        a.branch = Some("dev".into());
        a.update(key(KeyCode::Char('B')));
        assert!(a.copy.is_none());
        // 選んだジョブで作ることと、main への行き方の両方を書く。
        let help = view::menu_help(&a, view::Button::MakeBranch);
        assert!(help.contains("selected jobs") && help.contains("choose main, Enter"));
    }

    #[test]
    fn a_merge_by_someone_else_is_told_until_reloaded() {
        let mark = |at_ms| {
            Some(fm_engine::merge::Mark {
                at_ms,
                from: "dev".into(),
                by: "alice".into(),
            })
        };
        let mut a = app();
        a.seen_merge = mark(1);
        a.notice_merge(mark(1));
        assert!(a.notices.is_empty());
        a.notice_merge(mark(2));
        a.notice_merge(mark(2));
        assert_eq!(a.notices.len(), 1);
        assert_eq!(
            a.notices[0].text,
            "alice merged dev here; press R to see it"
        );
        // 読み直したら消える。
        a.seen_merge = mark(2);
        a.notice_merge(mark(2));
        assert!(a.notices.is_empty());
    }

    #[test]
    fn warnings_about_an_edit_go_away_when_fixed() {
        let mut a = app();
        a.vars = vec![
            ("lib".into(), "libs/typo.lib".into()),
            ("dir".into(), "libs".into()),
            ("mode".into(), "lib".into()),
        ];
        let checked = |missing| {
            AppEvent::Checked(Ok(Checked {
                missing,
                ..Checked::default()
            }))
        };
        let missing = vec![fm_engine::check::Missing {
            path: "libs/typo.lib".into(),
            jobs: vec!["rtl.a".into()],
        }];
        a.update(checked(missing.clone()));
        assert_eq!(a.notices.len(), 1);
        assert!(a.message.get().unwrap().starts_with("warning"));
        assert_eq!(a.missing_for("lib"), Some("libs/typo.lib"));
        assert_eq!(a.missing_for("dir"), Some("libs/typo.lib"));
        assert_eq!(a.missing_for("mode"), None);
        // 確かめ直しても重ならず、下の行の文も出し直さない。
        a.message.clear();
        a.update(checked(missing));
        assert_eq!((a.notices.len(), a.message.get().is_none()), (1, true));
        a.update(checked(Vec::new()));
        assert!(a.notices.is_empty() && a.missing_for("lib").is_none());
    }

    #[test]
    fn accept_applies_to_the_selection() {
        let mut a = app();
        a.selected = None;
        assert!(a.update(key(KeyCode::Char('A'))).is_empty());
        a.selected = Some("cpu".into());
        assert_eq!(
            a.update(key(KeyCode::Char('A'))),
            vec![Effect::Accept(vec!["cpu".into()])]
        );
        assert_eq!(
            a.update(key(KeyCode::Char('C'))),
            vec![Effect::MarkChanged(vec!["cpu".into()])]
        );
    }

    #[test]
    fn commands_work_on_every_picked_job() {
        let mut a = app();
        a.folds.insert("rtl".into(), true);
        a.folds.insert("cpu".into(), true);
        let row_of = |a: &App, p: &str| {
            let at = a.rows().iter().position(|(_, n)| n.path == p).unwrap();
            u16::try_from(at).unwrap()
        };
        let click = |a: &mut App, p: &str, dx: u16, modifiers| {
            let tree = view::areas(a).tree;
            let row = tree.y + 1 + view::TREE_HEADER + row_of(a, p);
            a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: tree.x + dx,
                row,
                modifiers,
            })))
        };
        let plan = |targets: &[&str]| {
            vec![Effect::Plan(RunRequest {
                targets: targets.iter().map(|s| s.to_string()).collect(),
                ..RunRequest::default()
            })]
        };
        a.selected = Some("rtl.b".into());
        // □ のクリックと Ctrl+クリックで 2 つ選ぶ。右に出すのは、一覧で一番下のもの。
        click(&mut a, "rtl.a", 1, KeyModifiers::NONE);
        assert_eq!(a.selected.as_deref(), Some("rtl.a"));
        click(&mut a, "cpu.alu", 12, KeyModifiers::CONTROL);
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
        assert_eq!(a.update(key(KeyCode::Char('r'))), plan(&["rtl.a", "cpu"]));
        assert_eq!(
            a.update(key(KeyCode::Char('C'))),
            vec![Effect::MarkChanged(vec!["rtl.a".into(), "cpu".into()])]
        );
        // 一部だけ選ばれたグループは、押すと全部になり、もう一度で外れる。
        let state = |a: &App, p: &str| {
            let rows = a.rows();
            a.pick_state(rows.iter().find(|(_, n)| n.path == p).unwrap().1)
        };
        assert_eq!(state(&a, "rtl"), Pick::Some);
        click(&mut a, "rtl", 1, KeyModifiers::NONE);
        assert_eq!(state(&a, "rtl"), Pick::All);
        assert_eq!(a.update(key(KeyCode::Char('r'))), plan(&["rtl", "cpu"]));
        click(&mut a, "rtl", 1, KeyModifiers::NONE);
        assert_eq!(state(&a, "rtl"), Pick::None);
        // Esc で、見ていたものだけに戻る。
        a.update(key(KeyCode::Esc));
        assert_eq!(a.update(key(KeyCode::Char('r'))), plan(&["cpu.alu"]));
        // Shift+↑↓ で広げる。開いているグループの行は飛ばす。
        let shift = |c| AppEvent::Term(TermEvent::Key(KeyEvent::new(c, KeyModifiers::SHIFT)));
        a.selected = Some("rtl.b".into());
        a.update(shift(KeyCode::Down));
        assert_eq!(a.selected.as_deref(), Some("cpu.alu"));
        assert_eq!(a.acting_on(), ["rtl.b", "cpu"]);
        a.update(shift(KeyCode::Up));
        a.update(shift(KeyCode::Up));
        assert_eq!(a.acting_on(), ["rtl", "cpu"]);
        // ただの ↑↓ は、クリックと同じく 1 つを選び直す。
        a.update(key(KeyCode::Up));
        assert!(a.picked.is_empty());
        assert_eq!(a.acting_on().len(), 1);
    }

    #[test]
    fn overlapping_runs_keep_each_others_display() {
        let from = |ticket, event| {
            AppEvent::Notice(Envelope {
                ticket: Some(ticket),
                event: SessionNotice::Run { event },
            })
        };
        let started = |targets: Vec<TargetInfo>| Event::RunStarted {
            run_id: "r".into(),
            planned: vec![],
            targets,
            jobs: 1,
            at_ms: 0,
        };
        let done = |name: &str, status, ms| Event::JobFinished {
            name: name.into(),
            status,
            at_ms: 0,
            duration_ms: ms,
            exit_code: None,
            reason: None,
        };
        let mut a = app();
        for n in ["rtl.a", "rtl.b", "cpu.alu"] {
            a.status.insert(n.into(), JobStatus::UpToDate);
            a.outdated.insert(n.into(), "input changed".into());
        }
        a.update(from(1, started(vec![info("rtl.a", 0, &[])])));
        a.update(from(
            1,
            Event::JobStarted {
                name: "rtl.a".into(),
                at_ms: 5,
            },
        ));
        // 実行に含まれないジョブは、実行中でも「変わった」と出す(最新には見せない)。
        assert_eq!(a.shown("rtl.b"), Shown::Changed);
        assert_eq!(a.shown("rtl.a"), Shown::Status(JobStatus::Running));
        // 重ねて始めた実行は、動いているジョブの表示を変えない。先に止まっても同じ。
        a.update(from(
            2,
            started(vec![info("rtl.a", 0, &[]), info("rtl.b", 1, &[])]),
        ));
        a.update(from(
            2,
            Event::JobQueued {
                name: "rtl.a".into(),
            },
        ));
        a.update(from(2, done("rtl.a", JobStatus::Cancelled, 0)));
        assert_eq!(a.shown("rtl.a"), Shown::Status(JobStatus::Running));
        assert_eq!(a.ran("rtl.a"), Some((5, None)));
        // 終わったら、もう一方が「最新」と知らせても、実際に動いた時刻と所要時間を残す。
        a.update(from(1, done("rtl.a", JobStatus::Ok, 700)));
        a.update(from(2, done("rtl.a", JobStatus::UpToDate, 0)));
        assert_eq!(a.shown("rtl.a"), Shown::Status(JobStatus::Ok));
        assert_eq!(a.ran("rtl.a"), Some((5, Some(700))));
        // 確かめている間に終わったジョブを、古い結果で「変わった」に戻さない。
        a.checking = false;
        a.check_outdated(&mut Vec::new());
        a.update(from(2, done("rtl.b", JobStatus::Ok, 1)));
        a.update(AppEvent::Checked(Ok(Checked {
            outdated: [("rtl.b".to_string(), "old".to_string())].into(),
            ..Checked::default()
        })));
        assert_eq!(a.shown("rtl.b"), Shown::Status(JobStatus::Ok));
    }

    #[test]
    fn clicking_the_console_keeps_the_keys_unless_the_job_waits_for_input() {
        let mut a = app();
        a.selected = Some("cpu.alu".into());
        a.right = Right::Console;
        a.status.insert("cpu.alu".into(), JobStatus::Running);
        let right = view::areas(&a).right;
        let click = AppEvent::Term(TermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: right.x + 5,
            row: right.y + 5,
            modifiers: KeyModifiers::NONE,
        }));
        a.update(click);
        assert!(matches!(
            a.update(key(KeyCode::Char('a')))[..],
            [Effect::Plan(_)]
        ));
        // 入力を待っているジョブなら、クリックで打ち始める。
        a.waiting_input.insert("cpu.alu".into());
        a.update(AppEvent::Term(TermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: right.x + 5,
            row: right.y + 5,
            modifiers: KeyModifiers::NONE,
        })));
        assert_eq!(a.focus, Focus::Terminal);
    }

    #[test]
    fn identical_notices_are_not_repeated() {
        let mut a = app();
        for _ in 0..3 {
            a.notify(Level::Info, Some("x".into()), "x added y".into());
        }
        assert_eq!(a.notices.len(), 1);
    }

    #[test]
    fn strips_control_sequences() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi("10%\r50%\r"), "50%");
        assert_eq!(strip_ansi("\x1b]0;title\x07ok"), "ok");
    }
}
