//! グラフの見せ方: どのグループを畳むか、どのグループの中だけを見るか。
//!
//! 変えるのは画面だけで、フローにもジョブにも触らない。畳んだグループは 1 つの箱になり、中のジョブと
//! 外のジョブをつなぐ線は、その箱につながる 1 本にまとまる。

use std::collections::{BTreeSet, HashMap};

use fm_engine::TargetInfo;

use crate::layout::{self, Layout};

/// ジョブがこれより多いフローは、グループを畳んだ状態から始める。
const MANY: usize = 30;

/// 利用者が決めた見せ方。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folds {
    /// 自分で開け閉めしたグループ。ほかは `starts_open` に従う。
    open: HashMap<String, bool>,
    /// このグループの中だけを見る。
    pub focus: Option<String>,
}

/// 図の 1 つの箱: ジョブか、畳んだグループ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub managed: bool,
    /// 畳んだグループなら、中のジョブ。ジョブなら自分だけ。
    pub jobs: Vec<String>,
    pub folded: bool,
}

#[derive(Debug, Clone, Default)]
pub struct View {
    pub nodes: Vec<Node>,
    pub edges: Vec<(String, String)>,
    pub layout: Layout,
}

/// `name` が `group` そのものか、その中にあるか。
pub fn within(name: &str, group: &str) -> bool {
    name.strip_prefix(group)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// `name` を囲むグループ(外側から)。
fn groups_of(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('.').map(|(k, _)| &name[..k])
}

/// 最初から開いておくか。小さいフローは全部、大きいフローは、全体を包む一番外の 1 つだけ。
fn starts_open(infos: &[TargetInfo], group: &str) -> bool {
    infos.len() <= MANY || infos.iter().all(|i| within(&i.name, group))
}

impl Folds {
    pub fn is_open(&self, infos: &[TargetInfo], group: &str) -> bool {
        self.open
            .get(group)
            .copied()
            .unwrap_or_else(|| starts_open(infos, group))
    }

    pub fn toggle(&mut self, infos: &[TargetInfo], group: &str) {
        let open = self.is_open(infos, group);
        self.open.insert(group.to_string(), !open);
    }

    pub fn set_all(&mut self, infos: &[TargetInfo], open: bool) {
        for g in infos.iter().flat_map(|i| groups_of(&i.name)) {
            self.open.insert(g.to_string(), open);
        }
    }

    /// 見る範囲を決める(`None` は全体)。
    pub fn look_at(&mut self, group: Option<String>) {
        self.focus = group;
    }

    /// 見る範囲に入っているか。
    pub fn shows(&self, name: &str) -> bool {
        self.focus.as_deref().is_none_or(|f| within(name, f))
    }

    /// 図に出す箱と線を決めて、配置する。
    pub fn view(&self, infos: &[TargetInfo]) -> View {
        // 見ている範囲を囲むグループは、枠にも箱にもしない(パンくずで示す)。
        let inside = |g: &&str| match &self.focus {
            Some(f) => within(g, f) && *g != f.as_str(),
            None => true,
        };
        let mut open: HashMap<&str, bool> = HashMap::new();
        let mut box_of: HashMap<&str, &str> = HashMap::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut at: HashMap<&str, usize> = HashMap::new();
        for i in infos.iter().filter(|i| self.shows(&i.name)) {
            let folded = groups_of(&i.name)
                .filter(inside)
                .find(|g| !*open.entry(g).or_insert_with(|| self.is_open(infos, g)));
            // 実行時に子を作るジョブは、子のグループと同じ名前を持つ。畳めば子はそのジョブの箱に入る。
            let name = folded.unwrap_or(&i.name);
            box_of.insert(&i.name, name);
            let k = *at.entry(name).or_insert_with(|| {
                nodes.push(Node {
                    name: name.to_string(),
                    managed: false,
                    jobs: Vec::new(),
                    folded: false,
                });
                nodes.len() - 1
            });
            nodes[k].jobs.push(i.name.clone());
            nodes[k].folded |= folded.is_some();
            nodes[k].managed |= i.managed && name == i.name;
        }
        let edges: BTreeSet<(String, String)> = layout::edges(infos)
            .iter()
            .filter_map(|(a, b)| Some((*box_of.get(a.as_str())?, *box_of.get(b.as_str())?)))
            .filter(|(a, b)| a != b)
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let edges: Vec<_> = edges.into_iter().collect();
        // 箱の順は、中のジョブの表示順のいちばん早いもの。
        let order: HashMap<String, usize> =
            fm_engine::tree::display_order(infos).into_iter().collect();
        nodes.sort_by_key(|n| {
            let first = n.jobs.iter().filter_map(|j| order.get(j)).min();
            first.copied().unwrap_or(usize::MAX)
        });
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        let layout = layout::layout(&names, &edges, self.focus.as_deref());
        View {
            nodes,
            edges,
            layout,
        }
    }

    /// 見る範囲と、それを囲むグループ(外側から)。
    pub fn trail(&self) -> Vec<String> {
        let Some(f) = &self.focus else {
            return Vec::new();
        };
        groups_of(f).map(String::from).chain([f.clone()]).collect()
    }
}

/// グループが 1 つでもあるか(開け閉めのボタンを出すかどうか)。
pub fn has_groups(infos: &[TargetInfo]) -> bool {
    infos.iter().any(|i| i.name.contains('.'))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn info(name: &str, order: usize, deps: &[&str]) -> TargetInfo {
        TargetInfo {
            name: name.into(),
            parent: None,
            deps: deps.iter().map(|s| s.to_string()).collect(),
            order,
            managed: false,
            has_run: true,
        }
    }

    pub fn sample() -> Vec<TargetInfo> {
        vec![
            info("common.text", 0, &[]),
            info("common.lib", 1, &["common.text"]),
            info("stats.main", 2, &[]),
            info("stats.bin", 3, &["stats.main", "common.lib", "common.text"]),
            info("stats.deep.x", 4, &["stats.main"]),
            info("report", 5, &["stats.bin"]),
        ]
    }

    fn names(v: &View) -> Vec<&str> {
        v.nodes.iter().map(|n| n.name.as_str()).collect()
    }

    #[test]
    fn folding_a_group_gathers_its_jobs_and_lines_in_one_box() {
        let infos = sample();
        let mut f = Folds::default();
        assert_eq!(f.view(&infos).nodes.len(), 6);
        f.toggle(&infos, "common");
        let v = f.view(&infos);
        let common = v.nodes.iter().find(|n| n.name == "common").unwrap();
        assert!(common.folded);
        assert_eq!(common.jobs, ["common.text", "common.lib"]);
        // 2 本あった common → stats.bin は 1 本になり、中どうしの線は消える。
        let from: Vec<_> = v.edges.iter().filter(|(a, _)| a == "common").collect();
        assert_eq!(from, [&("common".to_string(), "stats.bin".to_string())]);
        assert!(!v.layout.groups.iter().any(|g| g.name == "common"));
        f.toggle(&infos, "common");
        assert_eq!(f.view(&infos).nodes.len(), 6);
    }

    #[test]
    fn looking_at_a_group_shows_only_what_is_in_it() {
        let infos = sample();
        let mut f = Folds::default();
        // 畳んであっても、中を見ると決めたら中が見える。
        f.set_all(&infos, false);
        f.look_at(Some("stats".into()));
        let v = f.view(&infos);
        assert_eq!(names(&v), ["stats.main", "stats.bin", "stats.deep"]);
        assert!(v.layout.groups.is_empty());
        assert_eq!(f.trail(), ["stats"]);
        f.look_at(None);
        assert_eq!(names(&f.view(&infos)), ["common", "stats", "report"]);
    }

    #[test]
    fn large_flows_start_folded() {
        let mut infos: Vec<TargetInfo> = (0..40)
            .map(|k| info(&format!("chip.b{}.j{k}", k % 4), k, &[]))
            .collect();
        let v = Folds::default().view(&infos);
        // 全体を包む chip は開いておく(箱 1 つだけにならないように)。
        assert_eq!(names(&v), ["chip.b0", "chip.b1", "chip.b2", "chip.b3"]);
        infos.truncate(8);
        assert_eq!(Folds::default().view(&infos).nodes.len(), 8);
    }

    #[test]
    fn folding_may_make_a_loop_and_still_draws() {
        // a.x → b.y → a.z: 畳むと a ⇄ b になる。
        let infos = vec![
            info("a.x", 0, &[]),
            info("b.y", 1, &["a.x"]),
            info("a.z", 2, &["b.y"]),
            info("end", 3, &["a.z"]),
        ];
        let mut f = Folds::default();
        f.set_all(&infos, false);
        let v = f.view(&infos);
        assert_eq!(v.edges.len(), 3);
        assert_eq!(v.layout.nodes.len(), 3);
        assert_ne!(v.layout.nodes["a"].layer, v.layout.nodes["b"].layer);
        assert!(v.layout.nodes["end"].layer > v.layout.nodes["a"].layer);
    }
}
