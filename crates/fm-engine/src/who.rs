//! 誰が書き込めるか(Linux の権限そのもの)。
//!
//! fm は利用者の管理をしない。本体やブランチを変えられるのは、そのフォルダに書ける人なので、画面にも
//! それを出す。

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use nix::unistd::{AccessFlags, Gid, Group, Uid, User};
use serde::{Deserialize, Serialize};

use crate::merge::{MAIN, place};
use crate::{Workspace, branch};

/// ブランチに入る前に調べた結果を渡す環境変数。中の名前空間では、自分以外の UID・GID が見えないため。
pub const ENV: &str = "FM_WRITERS";

/// フォルダに書き込める人。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writers {
    pub owner: Option<String>,
    /// グループの名前と GID。
    pub group: Option<(String, u32)>,
    pub others: bool,
}

/// uid の名前(分からなければ数字)。
pub fn user_name(uid: u32) -> String {
    match User::from_uid(Uid::from_raw(uid)) {
        Ok(Some(u)) => u.name,
        _ => uid.to_string(),
    }
}

impl Writers {
    /// ワークディレクトリ(本体かブランチ)に書ける人。ファイルと fm の記録(`.fm`)の両方に書けること。
    pub fn of(root: &Path) -> Self {
        let Ok(dir) = std::fs::metadata(root) else {
            return Self::default();
        };
        let fm = std::fs::metadata(root.join(".fm"));
        let both = |bit: u32, same: &dyn Fn(&std::fs::Metadata) -> bool| {
            dir.mode() & bit != 0 && fm.as_ref().map_or(true, |m| m.mode() & bit != 0 && same(m))
        };
        let owner = both(0o200, &|m| m.uid() == dir.uid()).then(|| user_name(dir.uid()));
        let group = both(0o020, &|m| m.gid() == dir.gid()).then(|| {
            let g = Group::from_gid(Gid::from_raw(dir.gid())).ok().flatten();
            let alone = g.as_ref().is_some_and(|g| g.mem.is_empty());
            let name = g.map_or_else(|| dir.gid().to_string(), |g| g.name);
            (name, alone)
        });
        Self {
            // 本人しかいない、本人と同じ名前のグループは、書いても意味がない。
            group: group
                .filter(|(name, alone)| !(*alone && owner.as_ref() == Some(name)))
                .map(|(name, _)| (name, dir.gid())),
            owner,
            others: both(0o002, &|_| true),
        }
    }

    /// 一覧用に短く: `alice +eda +others`。
    pub fn short(&self) -> String {
        let mut s = self.owner.clone().unwrap_or_else(|| "nobody".into());
        if let Some((g, _)) = &self.group {
            s.push_str(&format!(" +{g}"));
        }
        if self.others {
            s.push_str(" +others");
        }
        s
    }

    /// 詳しく: `alice, group eda (gid 1200), others (anyone)`。
    pub fn long(&self) -> String {
        let mut v: Vec<String> = self.owner.iter().cloned().collect();
        if let Some((g, id)) = &self.group {
            v.push(format!("group {g} (gid {id})"));
        }
        if self.others {
            v.push("others (anyone)".into());
        }
        if v.is_empty() {
            v.push("nobody".into());
        }
        v.join(", ")
    }
}

/// 本体と全部のブランチの、書き込める人。
pub fn all(ws: &Workspace) -> BTreeMap<String, Writers> {
    let main = Workspace {
        root: branch::main_root(ws),
        variant: None,
    };
    let known: BTreeMap<String, Writers> = if branch::current(ws).is_some() {
        let text = std::env::var(ENV).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let names = branch::list(&main).into_iter().map(|b| b.name);
    std::iter::once(MAIN.to_string())
        .chain(names)
        .map(|n| {
            let w = known.get(&n).cloned();
            let w = w.unwrap_or_else(|| Writers::of(&place(&main, &n).root));
            (n, w)
        })
        .collect()
}

/// 自分が書けるか。
pub fn can_write(root: &Path) -> bool {
    let ok = |p: &Path| nix::unistd::access(p, AccessFlags::W_OK).is_ok();
    let fm = root.join(".fm");
    ok(root) && (!fm.exists() || ok(&fm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn says_who_can_write_from_the_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let fm = dir.path().join(".fm");
        std::fs::create_dir(&fm).unwrap();
        let set = |p: &Path, mode| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        set(dir.path(), 0o755);
        set(&fm, 0o755);
        let w = Writers::of(dir.path());
        assert_eq!((w.owner, w.others), (Some(user_name(uid)), false));
        assert!(can_write(dir.path()));
        // どちらか片方しか書けないなら、書けることにしない。
        set(dir.path(), 0o777);
        assert!(!Writers::of(dir.path()).others);
        set(&fm, 0o777);
        assert!(Writers::of(dir.path()).others);
        set(dir.path(), 0o555);
        assert_eq!(Writers::of(dir.path()).owner, None);
        set(dir.path(), 0o755);
    }

    #[test]
    fn writers_are_written_short_and_long() {
        let w = Writers {
            owner: Some("alice".into()),
            group: Some(("eda".into(), 1200)),
            others: true,
        };
        assert_eq!(w.short(), "alice +eda +others");
        assert_eq!(w.long(), "alice, group eda (gid 1200), others (anyone)");
        assert_eq!(Writers::default().long(), "nobody");
    }
}
