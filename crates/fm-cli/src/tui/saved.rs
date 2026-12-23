//! 前に見ていた画面を、人ごとに覚えておく。
//!
//! 置き場所は自分のホームの下(`$XDG_STATE_HOME/fm/views/<ワークディレクトリごとの ID>.json`)。本体を何人かで
//! 使っても混ざらず、本体に書き込めない人でも覚えられる。覚えられなくても困らないので、失敗は無視する。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fm_engine::merge::MAIN;
use fm_engine::{Workspace, branch, tree};
use serde::{Deserialize, Serialize};

use super::app::{App, Left, Right};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// 最後に閉じたときに開いていたブランチ(本体なら `main`)。
    pub branch: String,
    /// 左側の幅(ジョブの一覧と、ブランチの一覧)。どのブランチでも同じにする。
    jobs_width: u16,
    branches_width: u16,
    views: BTreeMap<String, View>,
}

/// 1 つのブランチ(か本体)で見ていたもの。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct View {
    /// 左に、ジョブではなくブランチの一覧を出していた。
    branches: bool,
    tab: String,
    job: Option<String>,
    folds: BTreeMap<String, bool>,
    params_all: bool,
}

/// Shell は開き直しても続きにならないので、覚えない。
const TABS: [(&str, Right); 4] = [
    ("console", Right::Console),
    ("detail", Right::Target),
    ("params", Right::Params),
    ("help", Right::Help),
];

fn dir() -> Option<PathBuf> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let base = set("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("fm").join("views"))
}

/// ブランチの中でも、ワークディレクトリのパスは本体と同じなので、同じファイルになる。
fn file(dir: &Path, ws: &Workspace) -> PathBuf {
    let id = fm_lang::hash_hex(ws.root.to_string_lossy().as_bytes());
    dir.join(format!("{}.json", &id[..16]))
}

pub fn load(ws: &Workspace) -> Saved {
    dir().map(|d| load_from(&d, ws)).unwrap_or_default()
}

fn load_from(dir: &Path, ws: &Workspace) -> Saved {
    let text = std::fs::read_to_string(file(dir, ws)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// 今の画面を覚える。`last` は、次に始めるブランチ(分かるときだけ)。
pub fn save(app: &App, ws: &Workspace, last: Option<&str>) {
    if let Some(d) = dir() {
        let _ = save_to(&d, app, ws, last);
    }
}

fn save_to(dir: &Path, app: &App, ws: &Workspace, last: Option<&str>) -> std::io::Result<()> {
    let mut s = load_from(dir, ws);
    s.jobs_width = app.jobs_width;
    s.branches_width = app.branches_width;
    s.views.insert(app.here().to_string(), View::of(app));
    // もうないブランチの分は捨てる(増え続けないように)。読めないだけのものは、また読めるかもしれないので残す。
    let main = branch::main_root(ws).join(".fm").join("branches");
    s.views
        .retain(|n, _| n == app.here() || n == MAIN || main.join(n).symlink_metadata().is_ok());
    if let Some(l) = last {
        s.branch = l.to_string();
    }
    write(dir, ws, &s)
}

fn write(dir: &Path, ws: &Workspace, s: &Saved) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = file(dir, ws);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    std::fs::rename(tmp, path)
}

/// ブランチの名前が変わったので、覚えている画面も新しい名前にする。
pub fn rename(ws: &Workspace, from: &str, to: &str) {
    if let Some(d) = dir() {
        let _ = rename_in(&d, ws, from, to);
    }
}

fn rename_in(dir: &Path, ws: &Workspace, from: &str, to: &str) -> std::io::Result<()> {
    let mut s = load_from(dir, ws);
    let before = s.clone();
    if let Some(v) = s.views.remove(from) {
        s.views.insert(to.to_string(), v);
    }
    if s.branch == from {
        s.branch = to.to_string();
    }
    if s == before {
        return Ok(());
    }
    write(dir, ws, &s)
}

impl View {
    fn of(app: &App) -> Self {
        let tab = app.jobs_tab();
        let tab = TABS.iter().find(|(_, t)| *t == tab);
        let folds = app.folds.iter();
        Self {
            branches: app.left == Left::Branches,
            tab: tab.map_or(String::new(), |(n, _)| (*n).to_string()),
            job: app.selected.clone(),
            folds: folds
                .filter(|(n, _)| tree::find(&app.nodes, n).is_some())
                .map(|(n, o)| (n.clone(), *o))
                .collect(),
            params_all: app.params_all,
        }
    }
}

impl Saved {
    pub fn restore_widths(&self, app: &mut App) {
        if self.jobs_width > 0 {
            app.jobs_width = self.jobs_width;
        }
        if self.branches_width > 0 {
            app.branches_width = self.branches_width;
        }
    }

    /// 今いるブランチで見ていた画面に戻す。なくなったジョブなどは飛ばす。
    pub fn restore(&self, app: &mut App) {
        self.restore_widths(app);
        let here = app.here().to_string();
        let Some(v) = self.views.get(&here) else {
            return;
        };
        if let Some((_, t)) = TABS.iter().find(|(n, _)| *n == v.tab) {
            app.right = *t;
        }
        app.folds
            .extend(v.folds.iter().map(|(n, o)| (n.clone(), *o)));
        app.params_all = v.params_all;
        if let Some(j) = &v.job
            && tree::find(&app.nodes, j).is_some()
        {
            app.jump_to(j);
        }
        if v.branches {
            app.show_left(Left::Branches, &mut Vec::new());
        }
    }

    /// 次に始めるブランチ(本体なら `None`)。
    pub fn last(&self) -> Option<&str> {
        Some(self.branch.as_str()).filter(|b| !b.is_empty() && *b != MAIN)
    }
}

/// 読めるか(権限を変えられたなど)。
pub fn readable(root: &Path) -> std::io::Result<()> {
    std::fs::File::open(root.join(fm_engine::FLOWFILE))?;
    match std::fs::File::open(root.join(".fm").join("graph")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_engine::TargetInfo;

    fn app() -> App {
        let info = |name: &str, order| TargetInfo {
            name: name.into(),
            parent: None,
            deps: Vec::new(),
            order,
            managed: false,
            has_run: true,
        };
        let mut a = App::new(vec![info("g.a", 0), info("g.b", 1), info("h.c", 2)], 0);
        a.size = (120, 30);
        a
    }

    #[test]
    fn the_screen_comes_back_and_what_is_gone_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace {
            root: "/proj/x".into(),
            variant: None,
        };
        let mut a = app();
        a.selected = Some("g.b".into());
        a.right = Right::Params;
        a.folds.insert("h".into(), false);
        a.folds.insert("gone".into(), false);
        a.jobs_width = 60;
        a.branches_width = 80;
        a.show_left(Left::Branches, &mut Vec::new());
        save_to(dir.path(), &a, &ws, Some("dev")).unwrap();

        // 名前が変わったら、覚えているものも付いていく。
        rename_in(dir.path(), &ws, "dev", "dev2").unwrap();
        assert_eq!(load_from(dir.path(), &ws).last(), Some("dev2"));
        rename_in(dir.path(), &ws, "dev2", "dev").unwrap();
        // なくなったブランチの分は、次に閉じたときに捨てる。
        a.branch = Some("old".into());
        save_to(dir.path(), &a, &ws, None).unwrap();
        assert_eq!(load_from(dir.path(), &ws).views.len(), 2);
        a.branch = None;
        save_to(dir.path(), &a, &ws, None).unwrap();
        assert_eq!(load_from(dir.path(), &ws).views.len(), 1);

        let s = load_from(dir.path(), &ws);
        assert_eq!(s.last(), Some("dev"));
        let mut b = app();
        s.restore(&mut b);
        assert_eq!(b.selected.as_deref(), Some("g.b"));
        assert_eq!((b.left, b.left_width()), (Left::Branches, 80));
        assert_eq!(b.folds.get("h"), Some(&false));
        assert!(!b.folds.contains_key("gone"));
        b.show_left(Left::Jobs, &mut Vec::new());
        assert_eq!(b.right, Right::Params);

        // ジョブが消えていても、ほかは戻る。
        let mut c = App::new(vec![app().infos[2].clone()], 0);
        c.size = (120, 30);
        let first = c.selected.clone();
        s.restore(&mut c);
        assert_eq!((c.selected, c.jobs_width), (first, 60));

        // 別のワークディレクトリや、壊れたファイルは、まっさらから。
        let other = Workspace {
            root: "/proj/y".into(),
            variant: None,
        };
        assert_eq!(load_from(dir.path(), &other), Saved::default());
        std::fs::write(file(dir.path(), &ws), "{broken").unwrap();
        assert_eq!(load_from(dir.path(), &ws), Saved::default());
    }
}
