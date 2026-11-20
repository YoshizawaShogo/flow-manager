//! 依存グラフの配置(左から右への層状配置)。
//!
//! 層 = 依存元からの最長距離。層の中の並びは、表示順(トポロジカル順・記述順)を初期値に、
//! 依存元の位置の平均(重心法)で並べ替えて、辺の交差を減らす。

use std::collections::HashMap;

use fm_engine::TargetInfo;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pos {
    pub layer: usize,
    pub row: f32,
}

/// 依存(親子関係を含む)。親は子の後に置く。
pub fn edges(infos: &[TargetInfo]) -> Vec<(String, String)> {
    let names: std::collections::HashSet<&str> = infos.iter().map(|i| i.name.as_str()).collect();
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

pub fn layout(infos: &[TargetInfo]) -> HashMap<String, Pos> {
    let order: HashMap<String, usize> = fm_engine::tree::display_order(infos).into_iter().collect();
    let mut by_order: Vec<&TargetInfo> = infos.iter().collect();
    by_order.sort_by_key(|i| order.get(&i.name).copied().unwrap_or(usize::MAX));
    let edges = edges(infos);
    let mut preds: HashMap<&str, Vec<&str>> = HashMap::new();
    for (a, b) in &edges {
        preds.entry(b.as_str()).or_default().push(a.as_str());
    }
    let mut layer: HashMap<&str, usize> = HashMap::new();
    for i in &by_order {
        let l = preds
            .get(i.name.as_str())
            .into_iter()
            .flatten()
            .filter_map(|p| layer.get(p))
            .map(|l| l + 1)
            .max()
            .unwrap_or(0);
        layer.insert(&i.name, l);
    }
    let max_layer = layer.values().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<&str>> = vec![Vec::new(); max_layer + 1];
    for i in &by_order {
        layers[layer[i.name.as_str()]].push(&i.name);
    }
    let mut row: HashMap<&str, f32> = HashMap::new();
    for l in &layers {
        for (k, n) in l.iter().enumerate() {
            row.insert(n, k as f32);
        }
    }
    // 重心法を 2 回。
    for _ in 0..2 {
        for l in layers.iter_mut().skip(1) {
            let key = |n: &&str| -> f32 {
                let ps: Vec<f32> = preds
                    .get(n)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| row.get(p).copied())
                    .collect();
                if ps.is_empty() {
                    row[n]
                } else {
                    ps.iter().sum::<f32>() / ps.len() as f32
                }
            };
            let mut keyed: Vec<(f32, usize, &str)> =
                l.iter().enumerate().map(|(k, n)| (key(n), k, *n)).collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            *l = keyed.into_iter().map(|(_, _, n)| n).collect();
            for (k, n) in l.iter().enumerate() {
                row.insert(n, k as f32);
            }
        }
    }
    layer
        .into_iter()
        .map(|(n, l)| {
            (
                n.to_string(),
                Pos {
                    layer: l,
                    row: row[n],
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, order: usize, deps: &[&str]) -> TargetInfo {
        TargetInfo {
            name: name.into(),
            parent: None,
            deps: deps.iter().map(|s| s.to_string()).collect(),
            order,
            managed: false,
            has_run: true,
            interactive: false,
        }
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
        let p = layout(&infos);
        assert_eq!(p["rtl"].layer, 0);
        assert_eq!(p["alu"].layer, 1);
        assert_eq!(p["fpu"].layer, 1);
        assert_eq!(p["sta"].layer, 2);
        assert_eq!(p["top"].layer, 3);
        assert_ne!(p["alu"].row, p["fpu"].row);
    }
}
