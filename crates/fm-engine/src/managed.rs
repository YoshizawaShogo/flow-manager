//! ManagedTarget が実行中に作った子が、今も「あるはず」のものか。
//!
//! 子は親が動くたびに作り直されるので、親がこれから動くなら、次も作られるかは分からない。親が動いた
//! のに作らなかった子は、前の結果が残っているだけ。どちらも画面からは消さずに、そうと分かるように出す。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use crate::{JobStatus, TargetInfo, history};

/// 親ごとの、最後に動いたときに作った子。
pub type Made = HashMap<String, BTreeSet<String>>;

/// 履歴(新しい順)から求める。
pub fn last_made(runs: &[(String, PathBuf)], infos: &[TargetInfo]) -> Made {
    let mut made = Made::new();
    for (_, path) in runs {
        let children = history::read_managed_children(path);
        let is_parent = |n: &str| {
            infos.iter().any(|i| i.managed && i.name == n)
                || children.iter().any(|c| c.parent.as_deref() == Some(n))
        };
        for j in history::read_jobs(path) {
            let ran = matches!(
                j.status,
                JobStatus::Ok | JobStatus::Failed | JobStatus::Cancelled
            );
            if ran && is_parent(&j.name) && !made.contains_key(&j.name) {
                let mine = children
                    .iter()
                    .filter(|c| c.parent.as_deref() == Some(j.name.as_str()));
                made.insert(j.name.clone(), mine.map(|c| c.name.clone()).collect());
            }
        }
    }
    made
}

/// 子がどうなるか分からない理由。中身は、それを決める親。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undecided<'a> {
    /// 親がこれから動く。次も作られるかは、そのとき決まる。
    Next(&'a str),
    /// 親は動いたが、これを作らなかった。
    NotMade(&'a str),
}

/// `name` が作られた子で、今もあるはずとは言えないなら、その理由(親の親までたどる)。
pub fn undecided<'a>(
    infos: &'a [TargetInfo],
    outdated: &BTreeMap<String, String>,
    made: &Made,
    name: &str,
) -> Option<Undecided<'a>> {
    let parent = |n: &str| {
        let info = infos.iter().find(|i| i.name == n)?;
        info.parent.as_deref()
    };
    let mut child = name;
    while let Some(p) = parent(child) {
        if outdated.contains_key(p) {
            return Some(Undecided::Next(p));
        }
        if made.get(p).is_some_and(|m| !m.contains(child)) {
            return Some(Undecided::NotMade(p));
        }
        child = p;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_undecided_when_its_parent_will_run_or_did_not_make_it() {
        let info = |name: &str, parent: Option<&str>| TargetInfo {
            name: name.into(),
            parent: parent.map(Into::into),
            deps: Vec::new(),
            order: 0,
            managed: false,
            has_run: true,
        };
        let infos = [
            info("m", None),
            info("m.a", Some("m")),
            info("m.b", Some("m")),
            info("m.a.x", Some("m.a")),
        ];
        let made: Made = [("m".to_string(), ["m.a".to_string()].into())].into();
        let calm = BTreeMap::new();
        let look = |outdated: &BTreeMap<String, String>, n: &str| {
            undecided(&infos, outdated, &made, n).map(|u| format!("{u:?}"))
        };
        assert_eq!(look(&calm, "m"), None);
        assert_eq!(look(&calm, "m.a"), None);
        assert_eq!(look(&calm, "m.a.x"), None);
        assert_eq!(look(&calm, "m.b").unwrap(), "NotMade(\"m\")");
        // 親の親が動くなら、孫も分からない。
        let moved: BTreeMap<_, _> = [("m".to_string(), "input changed".to_string())].into();
        for n in ["m.a", "m.b", "m.a.x"] {
            assert_eq!(look(&moved, n).unwrap(), "Next(\"m\")");
        }
        assert_eq!(look(&moved, "m"), None);
    }
}
