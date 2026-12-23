//! 依存グラフの配置(左から右への層状配置)。
//!
//! 横の位置(層)は、依存元からの最長距離。縦は、namespace ごとにほかと重ならない場所を取り、
//! その中にジョブを積む。こうすると、枠どうし・枠と無関係なジョブが重ならない。
//! namespace に属さないジョブは、依存元の高さの平均に近い、空いている所に置く。

use std::collections::{BTreeMap, HashMap, HashSet};

use fm_engine::TargetInfo;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pos {
    pub layer: usize,
    pub row: f32,
}

/// namespace の枠。行はジョブと同じ単位で、`top` から `bottom` までを専有する。
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub name: String,
    pub layers: (usize, usize),
    pub top: f32,
    pub bottom: f32,
    /// 中に入っている枠の深さ(外側の枠ほど少し大きく描く)。
    pub height: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub nodes: HashMap<String, Pos>,
    /// 外側のものから順。
    pub groups: Vec<Group>,
}

/// 依存(親子関係を含む)。親は子の後に置く。
pub fn edges(infos: &[TargetInfo]) -> Vec<(String, String)> {
    let names: HashSet<&str> = infos.iter().map(|i| i.name.as_str()).collect();
    let mut out = Vec::new();
    for i in infos {
        for d in &i.deps {
            if names.contains(d.as_str()) {
                out.push((d.clone(), i.name.clone()));
            }
        }
        if let Some(p) = &i.parent
            && names.contains(p.as_str())
        {
            out.push((i.name.clone(), p.clone()));
        }
    }
    out
}

/// 縦の位置は半行を 1 とする整数で数える(ジョブは 2、枠の見出しは 1)。
const JOB: usize = 2;

/// namespace 1 つ分。
#[derive(Default)]
struct Space<'a> {
    jobs: Vec<&'a str>,
    /// (表示順を保つための番号, 中身)。
    subs: BTreeMap<&'a str, (usize, Space<'a>)>,
}

/// 配置の済んだひとかたまり。縦の位置は、かたまりの上端から。
#[derive(Default)]
struct Block {
    nodes: Vec<(String, usize, usize)>,
    groups: Vec<Group>,
    end: usize,
}

struct Ctx<'a> {
    layer: HashMap<&'a str, usize>,
    preds: HashMap<&'a str, Vec<&'a str>>,
}

/// `names`(表示順)を配置する。`focus` があれば、その中の名前空間だけを枠にする。
pub fn layout(names: &[&str], edges: &[(String, String)], focus: Option<&str>) -> Layout {
    let mut preds: HashMap<&str, Vec<&str>> = HashMap::new();
    for (a, b) in edges {
        preds.entry(b.as_str()).or_default().push(a.as_str());
    }
    let layer = layers(names, edges, &preds);
    let mut root = Space::default();
    let skip = focus.map_or(0, |f| f.len() + 1);
    for (k, name) in names.iter().enumerate() {
        let mut at = &mut root;
        for (dot, _) in name.match_indices('.').filter(|(dot, _)| *dot >= skip) {
            at = &mut at
                .subs
                .entry(&name[..dot])
                .or_insert_with(|| (k, Space::default()))
                .1;
        }
        at.jobs.push(name);
    }
    let block = place(&root, &Ctx { layer, preds });
    let mut groups = block.groups;
    for g in &mut groups {
        // 半行単位から行へ。
        g.top /= 2.0;
        g.bottom /= 2.0;
    }
    groups.sort_by(|a, b| b.height.cmp(&a.height).then(a.name.cmp(&b.name)));
    Layout {
        nodes: block
            .nodes
            .into_iter()
            .map(|(n, layer, y)| {
                let row = y as f32 / 2.0;
                (n, Pos { layer, row })
            })
            .collect(),
        groups,
    }
}

/// 層 = 依存元からの最長距離。グループを畳むと輪ができることがあるので、そのときは表示順で早い箱を
/// 先に置き、輪を閉じる線は無視する。
fn layers<'a>(
    names: &[&'a str],
    edges: &'a [(String, String)],
    preds: &HashMap<&'a str, Vec<&'a str>>,
) -> HashMap<&'a str, usize> {
    let mut left: HashMap<&str, usize> = names
        .iter()
        .map(|n| (*n, preds.get(n).map_or(0, Vec::len)))
        .collect();
    let mut succs: HashMap<&str, Vec<&str>> = HashMap::new();
    for (a, b) in edges {
        succs.entry(a.as_str()).or_default().push(b.as_str());
    }
    let mut out: HashMap<&'a str, usize> = HashMap::new();
    let mut ready: Vec<&'a str> = names.iter().copied().filter(|n| left[n] == 0).collect();
    let mut rest = names.iter().copied();
    loop {
        let Some(n) = ready.pop().or_else(|| rest.find(|n| !out.contains_key(n))) else {
            return out;
        };
        if out.contains_key(n) {
            continue;
        }
        let from = preds.get(n).into_iter().flatten();
        let l = from.filter_map(|p| out.get(p)).map(|l| l + 1).max();
        out.insert(n, l.unwrap_or(0));
        for s in succs.get(n).into_iter().flatten() {
            if let Some(k) = left.get_mut(s) {
                *k = k.saturating_sub(1);
                if *k == 0 {
                    ready.push(s);
                }
            }
        }
    }
}

fn place(space: &Space<'_>, ctx: &Ctx<'_>) -> Block {
    let mut out = Block::default();
    let mut used: HashSet<(usize, usize)> = HashSet::new();
    let mut subs: Vec<_> = space.subs.iter().collect();
    subs.sort_by_key(|(_, (k, _))| *k);
    for (name, (_, sub)) in subs {
        let b = place(sub, ctx);
        let first = b.nodes.iter().map(|n| n.1).min().unwrap_or(0);
        let last = b.nodes.iter().map(|n| n.1).max().unwrap_or(0);
        let height = b.groups.iter().map(|g| g.height + 1).max().unwrap_or(0);
        // 見出しの分と、中に枠があれば下の余白。
        let size = 1 + b.end + usize::from(height > 0);
        let free =
            |y: usize| (y..y + size).all(|y| (first..=last).all(|l| !used.contains(&(l, y))));
        let y = (0..).find(|y| free(*y)).unwrap_or(out.end);
        used.extend((y..y + size).flat_map(|y| (first..=last).map(move |l| (l, y))));
        let shift = y + 1;
        out.nodes
            .extend(b.nodes.into_iter().map(|(n, l, y)| (n, l, y + shift)));
        out.groups.extend(b.groups.into_iter().map(|g| Group {
            top: g.top + shift as f32,
            bottom: g.bottom + shift as f32,
            ..g
        }));
        out.groups.push(Group {
            name: (*name).to_string(),
            layers: (first, last),
            top: y as f32,
            bottom: (y + size) as f32,
            height,
        });
        out.end = out.end.max(y + size);
    }
    let mut at: HashMap<&str, usize> = HashMap::new();
    let placed: Vec<(String, usize)> = out.nodes.iter().map(|n| (n.0.clone(), n.2)).collect();
    at.extend(placed.iter().map(|(n, y)| (n.as_str(), *y)));
    let layer_of = |n: &str| ctx.layer.get(n).copied().unwrap_or(0);
    let mut layers: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for j in &space.jobs {
        layers.entry(layer_of(j)).or_default().push(j);
    }
    for (l, jobs) in layers {
        // 依存元の高さの平均に近い所へ。依存元がこの中になければ上から。
        let mut wanted: Vec<(usize, &str)> = jobs
            .into_iter()
            .map(|j| {
                let ys: Vec<usize> = ctx
                    .preds
                    .get(j)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| at.get(p).copied())
                    .collect();
                (ys.iter().sum::<usize>() / ys.len().max(1), j)
            })
            .collect();
        wanted.sort_by_key(|(y, _)| *y);
        for (want, j) in wanted {
            let free = |y: usize| (y..y + JOB).all(|y| !used.contains(&(l, y)));
            let y = (0..)
                .flat_map(|d| [Some(want + d), want.checked_sub(d)])
                .flatten()
                .find(|y| free(*y))
                .unwrap_or(want);
            used.extend((y..y + JOB).map(|y| (l, y)));
            at.insert(j, y);
            out.nodes.push((j.to_string(), l, y));
            out.end = out.end.max(y + JOB);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::info;

    fn lay(infos: &[TargetInfo]) -> Layout {
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        layout(&names, &edges(infos), None)
    }

    #[test]
    fn layers_follow_longest_path() {
        let infos = vec![
            info("rtl", 0, &[]),
            info("alu", 1, &["rtl"]),
            info("fpu", 2, &["rtl"]),
            info("sta", 3, &["alu"]),
            info("top", 4, &["sta", "fpu"]),
        ];
        let p = lay(&infos).nodes;
        assert_eq!(p["rtl"].layer, 0);
        assert_eq!(p["alu"].layer, 1);
        assert_eq!(p["fpu"].layer, 1);
        assert_eq!(p["sta"].layer, 2);
        assert_eq!(p["top"].layer, 3);
        assert_ne!(p["alu"].row, p["fpu"].row);
    }

    #[test]
    fn groups_share_no_space_with_anything_outside_them() {
        // 枠が重なっていた形: 3 つの namespace が同じ層を使い、互いに依存する。
        let infos = vec![
            info("common.text", 0, &[]),
            info("common.numbers", 1, &[]),
            info("common.lib", 2, &["common.text", "common.numbers"]),
            info("stats.main", 3, &[]),
            info("stats.deep.x", 4, &[]),
            info(
                "stats.bin",
                5,
                &["stats.main", "stats.deep.x", "common.lib"],
            ),
            info("words.main", 6, &[]),
            info("words.bin", 7, &["words.main", "common.lib"]),
            info("report", 8, &["stats.bin", "words.bin"]),
            info("lint", 9, &[]),
        ];
        let l = lay(&infos);
        assert_eq!(l.nodes.len(), infos.len());
        assert_eq!(l.groups.len(), 4);
        for g in &l.groups {
            for (n, p) in &l.nodes {
                let inside = p.layer >= g.layers.0
                    && p.layer <= g.layers.1
                    && p.row + 1.0 > g.top
                    && p.row < g.bottom;
                assert_eq!(
                    inside,
                    n.starts_with(&format!("{}.", g.name)),
                    "{n} in {}",
                    g.name
                );
            }
        }
        // ジョブどうしも重ならない。
        for (a, p) in &l.nodes {
            for (b, q) in &l.nodes {
                assert!(a == b || p.layer != q.layer || (p.row - q.row).abs() >= 1.0);
            }
        }
    }
}
