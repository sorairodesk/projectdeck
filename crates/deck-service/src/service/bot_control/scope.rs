//! 作業範囲の正規化・競合・被覆（設計書 §2.2）。純粋な関数だけで、保存も時計も使わない。
//!
//! - 競合（[`conflicts`]）は、引き渡しの重複判定に使う。
//! - 被覆（[`covers`]）は、後続世代の除外（W／W′）に使う。**重複とは別に**「排他の範囲 ⊇ 項目の範囲」の
//!   ときだけ真にする。区画単位の排他は、同じ repo の台帳項目・永続除外（どちらも `repo_all`）を覆わない。
//!   別 repo の排他や、部分的に重なるだけの排他も被覆に使わない。

use std::collections::{BTreeMap, BTreeSet};

use deck_api::{BotScope, BotScopeKind};

/// 範囲の検査の失敗（利用者の入力の誤り）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScopeError(pub String);

impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 管理者が登録した区画（repo ごとの `partition_id` の集合）。区画は非重複で、Track・PR・worktree・
/// branch の読み替えではない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartitionRegistry {
    repos: BTreeMap<String, BTreeSet<String>>,
}

impl PartitionRegistry {
    pub fn new(partitions: impl IntoIterator<Item = (String, Vec<String>)>) -> Self {
        Self {
            repos: partitions
                .into_iter()
                .map(|(repo, ids)| (canonical_repo(&repo), ids.into_iter().collect()))
                .collect(),
        }
    }

    fn knows(&self, repo: &str, partition: &str) -> bool {
        self.repos
            .get(repo)
            .is_some_and(|ids| ids.contains(partition))
    }
}

/// 正規の repo ID（`owner/name`。小文字、前後の空白なし）。
pub(crate) fn canonical_repo(repo: &str) -> String {
    repo.trim().to_ascii_lowercase()
}

fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(name)
}

pub(crate) fn instance_all() -> BotScope {
    BotScope {
        kind: BotScopeKind::InstanceAll,
        repo: None,
        partition: None,
    }
}

pub(crate) fn repo_all(repo: &str) -> BotScope {
    BotScope {
        kind: BotScopeKind::RepoAll,
        repo: Some(canonical_repo(repo)),
        partition: None,
    }
}

/// 外部発行台帳の項目と永続除外の範囲（§2.2）。repo が確定していれば `repo_all`、確定できなければ
/// `instance_all`。PR 番号・run ID・branch・元の実行区画では**狭めない**ので、引数にも取らない。
pub(crate) fn item_scope(repo: Option<&str>) -> BotScope {
    match repo.map(canonical_repo) {
        Some(repo) if valid_repo(&repo) => repo_all(&repo),
        _ => instance_all(),
    }
}

/// 要求された範囲を正規形にする。
///
/// - `instance_all`：repo・区画を持たない。
/// - `repo_all`：正規の repo ID を要し、区画を持たない。
/// - `partition`：正規の repo ID と区画IDを要する。**区画が未登録・解決不能なら `repo_all`** に広げる
///   （区画だけが不明なとき）。
pub(crate) fn normalize(
    scope: &BotScope,
    registry: &PartitionRegistry,
) -> Result<BotScope, ScopeError> {
    match scope.kind {
        BotScopeKind::InstanceAll => {
            if scope.repo.is_some() || scope.partition.is_some() {
                return Err(ScopeError("instance_all は repo・区画を持てない".into()));
            }
            Ok(instance_all())
        }
        BotScopeKind::RepoAll => {
            if scope.partition.is_some() {
                return Err(ScopeError("repo_all は区画を持てない".into()));
            }
            let repo = repo_of(scope)?;
            Ok(repo_all(&repo))
        }
        BotScopeKind::Partition => {
            let repo = repo_of(scope)?;
            let partition = scope
                .partition
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| ScopeError("partition には区画IDが要る".into()))?;
            if partition == "repo_all" || partition == "instance_all" {
                return Err(ScopeError(format!(
                    "{partition} は予約値で、区画IDにできない"
                )));
            }
            if registry.knows(&repo, partition) {
                Ok(BotScope {
                    kind: BotScopeKind::Partition,
                    repo: Some(repo),
                    partition: Some(partition.to_string()),
                })
            } else {
                Ok(repo_all(&repo))
            }
        }
    }
}

fn repo_of(scope: &BotScope) -> Result<String, ScopeError> {
    let repo = scope
        .repo
        .as_deref()
        .map(canonical_repo)
        .ok_or_else(|| ScopeError("repo の正規IDが要る".into()))?;
    if !valid_repo(&repo) {
        return Err(ScopeError(format!("repo の形が正しくない: {repo}")));
    }
    Ok(repo)
}

/// 正規化済みの2つの範囲が競合するか。同じ repo の `repo_all` は全区画と、`instance_all` はすべてと
/// 競合する。ブランチが違うだけでは非重複としない（区画の外には branch がない）。
pub(crate) fn conflicts(a: &BotScope, b: &BotScope) -> bool {
    use BotScopeKind::*;
    match (a.kind, b.kind) {
        (InstanceAll, _) | (_, InstanceAll) => true,
        (RepoAll, _) | (_, RepoAll) => a.repo == b.repo,
        (Partition, Partition) => a.repo == b.repo && a.partition == b.partition,
    }
}

/// 排他の範囲 `exclusion` が、項目の範囲 `item` を**包含する**（`exclusion ⊇ item`）か。
pub(crate) fn covers(exclusion: &BotScope, item: &BotScope) -> bool {
    use BotScopeKind::*;
    match (exclusion.kind, item.kind) {
        (InstanceAll, _) => true,
        (RepoAll, RepoAll) | (RepoAll, Partition) => exclusion.repo == item.repo,
        (Partition, Partition) => {
            exclusion.repo == item.repo && exclusion.partition == item.partition
        }
        // 区画の排他は repo_all を覆わず、repo_all は instance_all を覆わない。
        (Partition, RepoAll | InstanceAll) | (RepoAll, InstanceAll) => false,
    }
}

/// 表示用の短い名前。
pub(crate) fn label(scope: &BotScope) -> String {
    match scope.kind {
        BotScopeKind::InstanceAll => "instance_all".into(),
        BotScopeKind::RepoAll => format!("repo_all:{}", scope.repo.as_deref().unwrap_or("?")),
        BotScopeKind::Partition => format!(
            "partition:{}#{}",
            scope.repo.as_deref().unwrap_or("?"),
            scope.partition.as_deref().unwrap_or("?")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> PartitionRegistry {
        PartitionRegistry::new([(
            "Example/Repo-A".to_string(),
            vec!["docs".into(), "web".into()],
        )])
    }

    fn partition(repo: &str, id: &str) -> BotScope {
        BotScope {
            kind: BotScopeKind::Partition,
            repo: Some(repo.into()),
            partition: Some(id.into()),
        }
    }

    #[test]
    fn ledger_items_are_never_narrower_than_repo_all() {
        // repo が確定していれば repo_all。PR・run・branch・元の区画は引数にも取れない。
        assert_eq!(
            item_scope(Some("Example/Repo-A")),
            repo_all("example/repo-a")
        );
        // 確定できない（なし・空・形が違う）なら instance_all。
        for unknown in [
            None,
            Some(""),
            Some("noslash"),
            Some("a/b/c"),
            Some("a b/c"),
        ] {
            assert_eq!(item_scope(unknown), instance_all(), "{unknown:?}");
        }
    }

    #[test]
    fn normalize_canonicalizes_and_widens_unregistered_partitions() {
        let reg = registry();
        let docs = normalize(&partition("EXAMPLE/repo-a", "docs"), &reg).unwrap();
        assert_eq!(docs, partition("example/repo-a", "docs"));
        // 未登録の区画は repo_all（区画だけが不明）。
        assert_eq!(
            normalize(&partition("example/repo-a", "nope"), &reg).unwrap(),
            repo_all("example/repo-a")
        );
        // repo 自体が未登録でも、区画は解決できないので repo_all。
        assert_eq!(
            normalize(&partition("example/other", "docs"), &reg).unwrap(),
            repo_all("example/other")
        );
        // 予約値・形の誤り・余計な欄は断る。
        for bad in [
            partition("example/repo-a", "repo_all"),
            partition("example/repo-a", " "),
            partition("bad", "docs"),
            BotScope {
                kind: BotScopeKind::RepoAll,
                repo: Some("example/repo-a".into()),
                partition: Some("docs".into()),
            },
            BotScope {
                kind: BotScopeKind::InstanceAll,
                repo: Some("example/repo-a".into()),
                partition: None,
            },
            BotScope {
                kind: BotScopeKind::RepoAll,
                repo: None,
                partition: None,
            },
        ] {
            assert!(normalize(&bad, &reg).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn conflicts_follow_the_scope_lattice() {
        let a_docs = partition("example/repo-a", "docs");
        let a_web = partition("example/repo-a", "web");
        let a_all = repo_all("example/repo-a");
        let b_all = repo_all("example/repo-b");
        let b_docs = partition("example/repo-b", "docs");
        assert!(conflicts(&a_docs, &a_docs));
        assert!(!conflicts(&a_docs, &a_web), "別区画は競合しない");
        assert!(
            !conflicts(&a_docs, &b_docs),
            "別 repo の同名区画は競合しない"
        );
        assert!(conflicts(&a_all, &a_docs) && conflicts(&a_docs, &a_all));
        assert!(conflicts(&a_all, &a_all));
        assert!(!conflicts(&a_all, &b_all));
        assert!(!conflicts(&a_all, &b_docs));
        for s in [&a_docs, &a_all, &b_all, &b_docs] {
            assert!(conflicts(&instance_all(), s) && conflicts(s, &instance_all()));
        }
    }

    /// V（負例）：区画だけの排他は、同じ repo の台帳項目（repo_all）を覆わない。
    #[test]
    fn partition_exclusion_does_not_cover_repo_wide_items() {
        let ledger = item_scope(Some("example/repo-a"));
        let unknown_repo = item_scope(None);
        let a_docs = partition("example/repo-a", "docs");
        assert!(!covers(&a_docs, &ledger));
        assert!(!covers(&a_docs, &unknown_repo));
        // 別 repo の repo_all は覆わない。
        assert!(!covers(&repo_all("example/repo-b"), &ledger));
        // repo が不明な項目は repo_all では覆えず、instance_all が要る。
        assert!(!covers(&repo_all("example/repo-a"), &unknown_repo));
        assert!(covers(&instance_all(), &unknown_repo));
        // 同じ repo の repo_all は覆う。
        assert!(covers(&repo_all("example/repo-a"), &ledger));
    }

    #[test]
    fn covers_is_inclusion_not_overlap() {
        let a_docs = partition("example/repo-a", "docs");
        let a_web = partition("example/repo-a", "web");
        let a_all = repo_all("example/repo-a");
        assert!(
            covers(&a_all, &a_docs),
            "repo_all は同じ repo の全区画を覆う"
        );
        assert!(covers(&a_docs, &a_docs));
        assert!(!covers(&a_docs, &a_web), "重なりのない区画は覆わない");
        assert!(
            !covers(&a_docs, &a_all),
            "部分的に重なるだけの排他は覆わない"
        );
        assert!(!covers(&a_all, &instance_all()));
        assert!(covers(&instance_all(), &a_all) && covers(&instance_all(), &instance_all()));
        // 重なる（競合する）ことと、覆うことは別。
        assert!(conflicts(&a_docs, &a_all) && !covers(&a_docs, &a_all));
    }
}
