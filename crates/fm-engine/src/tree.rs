//! ターゲットの階層(ドット区切りの名前)を木にする。TUI・GUI・`fm status` の表示に使う。
//!
//! 兄弟の並び順は、配下で最も早く表示されるターゲットの順(トポロジカル順、
//! 同順位は記述順)。

use std::collections::{BTreeMap, BTreeSet};

use crate::TargetInfo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeNode {
    /// 最後の区切り(`alu`)。
    pub label: String,
    /// 完全修飾名(`chip.cpu.alu`)。
    pub path: String,
    /// この名前のターゲットがあるか(namespace だけなら false)。
    pub is_target: bool,
    pub children: Vec<TreeNode>,
    key: usize,
}

impl TreeNode {
    /// 自分と配下のターゲットの名前。
    pub fn targets(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a str>) {
        if self.is_target {
            out.push(&self.path);
        }
        for c in &self.children {
            c.collect(out);
        }
    }
}

/// 複数選択の印。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    None,
    /// 中の一部だけ。
    Some,
    All,
}

fn parent_of<'a>(infos: &'a [TargetInfo], name: &str) -> Option<&'a str> {
    let info = infos.iter().find(|i| i.name == name)?;
    info.parent.as_deref()
}

/// `node` を選んだときに対象になるジョブ。親と一緒に動く子は、親だけで表す。
pub fn jobs_under(infos: &[TargetInfo], node: &TreeNode) -> Vec<String> {
    let all = node.targets();
    all.iter()
        .filter(|t| !parent_of(infos, t).is_some_and(|p| all.contains(&p)))
        .map(|t| (*t).to_string())
        .collect()
}

/// `node` が全部選ばれているか、一部か、選ばれていないか。
pub fn pick_state(infos: &[TargetInfo], node: &TreeNode, picked: &BTreeSet<String>) -> Pick {
    if picked.is_empty() {
        return Pick::None;
    }
    let jobs = jobs_under(infos, node);
    let on = |t: &&String| {
        picked.contains(*t) || parent_of(infos, t).is_some_and(|p| picked.contains(p))
    };
    match jobs.iter().filter(on).count() {
        0 => Pick::None,
        n if n == jobs.len() => Pick::All,
        _ => Pick::Some,
    }
}

/// `node` を選ぶか、全部選ばれていれば外す。
pub fn toggle_pick(infos: &[TargetInfo], node: &TreeNode, picked: &mut BTreeSet<String>) {
    let jobs = jobs_under(infos, node);
    if jobs.iter().all(|j| picked.contains(j)) {
        for j in &jobs {
            picked.remove(j);
        }
    } else {
        picked.extend(jobs);
    }
}

/// 選ばれているジョブのうち、一覧で一番下のもの。複数選んでいるとき、中身を見せるのはこれ。
pub fn last_picked(nodes: &[TreeNode], picked: &BTreeSet<String>) -> Option<String> {
    let mut all = nodes
        .iter()
        .rev()
        .flat_map(|n| n.targets().into_iter().rev());
    all.find(|t| picked.contains(*t)).map(String::from)
}

/// 名前から節を探す。
pub fn find<'a>(nodes: &'a [TreeNode], path: &str) -> Option<&'a TreeNode> {
    nodes.iter().find_map(|n| {
        if n.path == path {
            return Some(n);
        }
        let inside = path.strip_prefix(&n.path)?.starts_with('.');
        inside.then(|| find(&n.children, path)).flatten()
    })
}

/// `names` は (完全修飾名, 表示順)。
pub fn build(names: &[(String, usize)]) -> Vec<TreeNode> {
    #[derive(Default)]
    struct Tmp {
        is_target: bool,
        key: usize,
        children: BTreeMap<String, Tmp>,
    }
    let mut root = Tmp {
        key: usize::MAX,
        ..Tmp::default()
    };
    for (name, key) in names {
        let mut cur = &mut root;
        for seg in name.split('.') {
            cur = cur.children.entry(seg.to_string()).or_insert(Tmp {
                key: usize::MAX,
                ..Tmp::default()
            });
            cur.key = cur.key.min(*key);
        }
        cur.is_target = true;
    }
    fn convert(prefix: &str, tmp: BTreeMap<String, Tmp>) -> Vec<TreeNode> {
        let mut out: Vec<TreeNode> = tmp
            .into_iter()
            .map(|(label, t)| {
                let path = if prefix.is_empty() {
                    label.clone()
                } else {
                    format!("{prefix}.{label}")
                };
                TreeNode {
                    children: convert(&path, t.children),
                    label,
                    path,
                    is_target: t.is_target,
                    key: t.key,
                }
            })
            .collect();
        out.sort_by_key(|n| n.key);
        out
    }
    convert("", root.children)
}

/// 木を表示用の行(深さ, ノード)に並べる。`expanded` が false のノードの子は出さない。
pub fn flatten<'a>(
    nodes: &'a [TreeNode],
    expanded: &dyn Fn(&TreeNode) -> bool,
) -> Vec<(usize, &'a TreeNode)> {
    fn walk<'a>(
        nodes: &'a [TreeNode],
        depth: usize,
        expanded: &dyn Fn(&TreeNode) -> bool,
        out: &mut Vec<(usize, &'a TreeNode)>,
    ) {
        for n in nodes {
            out.push((depth, n));
            if !n.children.is_empty() && expanded(n) {
                walk(&n.children, depth + 1, expanded, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, expanded, &mut out);
    out
}

/// 実行時の情報から、表示順(トポロジカル順、同順位は記述順)を求める。
pub fn display_order(infos: &[crate::events::TargetInfo]) -> Vec<(String, usize)> {
    let graph = fm_graph::Graph {
        targets: infos
            .iter()
            .map(|i| {
                let mut t = fm_graph::Target::new(i.name.clone());
                t.deps.clone_from(&i.deps);
                t.parent.clone_from(&i.parent);
                t.order = i.order;
                t
            })
            .collect(),
        ..fm_graph::Graph::default()
    };
    let order = graph
        .topo_order()
        .unwrap_or_else(|_| infos.iter().map(|i| i.name.clone()).collect());
    order.into_iter().enumerate().map(|(k, n)| (n, k)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ordered_tree() {
        let names = vec![
            ("chip.top".to_string(), 3),
            ("chip.cpu.alu".to_string(), 1),
            ("lint".to_string(), 0),
            ("chip.cpu".to_string(), 2),
        ];
        let tree = build(&names);
        assert_eq!(tree[0].path, "lint");
        assert_eq!(tree[1].path, "chip");
        assert!(!tree[1].is_target);
        let cpu = &tree[1].children[0];
        assert_eq!(cpu.path, "chip.cpu");
        assert!(cpu.is_target);
        assert_eq!(
            tree[1].targets(),
            vec!["chip.cpu", "chip.cpu.alu", "chip.top"]
        );
        let rows = flatten(&tree, &|n| n.path != "chip.cpu");
        let paths: Vec<&str> = rows.iter().map(|(_, n)| n.path.as_str()).collect();
        assert_eq!(paths, vec!["lint", "chip", "chip.cpu", "chip.top"]);
        assert_eq!(rows[2].0, 1);
    }
}
