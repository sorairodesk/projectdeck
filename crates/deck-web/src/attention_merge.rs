//! 似た判断待ちを、合流の候補として見つける（#270 の最初の段）。ブラウザなしで試験できる。
//!
//! 並列に走るエージェントが、同じことを別々に聞いてくることがある。ここでは開いている判断待ち同士を
//! 比べ、同じ種類で、問いの文がよく似ているもの（選択肢が同じなら少し似ているだけでよい）と、
//! 同じ操作の権限の確認を、組にして返す。自動では合流せず、画面に候補として並べるだけにする
//! （似ていても別の問いのことがあるため）。1回の答えを全部へ伝えるのは次の段。
//!
//! 文の似かたは、記号と空白を除いた文字の2文字ずつの組（日本語でも分かち書きなしで比べられる）の
//! 重なり（Jaccard 係数）で測る。

use std::collections::{BTreeSet, HashSet};

use deck_api::{AttentionId, AttentionItem, AttentionKind};

use crate::answer;

/// 問いの文だけで候補にする似かたの下限。
const ASK_ALONE: f64 = 0.7;
/// 選択肢が同じときに候補にする、問いの文の似かたの下限。
const ASK_WITH_OPTIONS: f64 = 0.4;
/// 比べる問いの文の長さの上限（文字）。
const ASK_CHARS: usize = 400;

/// 合流の候補1つ（2件以上の判断待ち）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeGroup {
    /// 古い順。
    pub ids: Vec<AttentionId>,
    /// 似ていると見た理由。
    pub reason: &'static str,
}

impl MergeGroup {
    /// この組の、`id` 以外の判断待ち。
    pub fn others(&self, id: &AttentionId) -> Vec<AttentionId> {
        self.ids
            .iter()
            .filter(|other| *other != id)
            .cloned()
            .collect()
    }
}

/// 2件が似ているか。似ていれば、その理由。
fn similar(a: &Prepared, b: &Prepared) -> Option<&'static str> {
    if a.kind != b.kind {
        return None;
    }
    if a.kind == AttentionKind::Permission {
        return (a.operation.is_some() && a.operation == b.operation)
            .then_some("同じ操作の権限の確認");
    }
    let ask = jaccard(&a.grams, &b.grams);
    let same_options = a.options.len() >= 2 && a.options == b.options;
    if same_options && ask >= ASK_WITH_OPTIONS {
        Some("問いが似ていて、選択肢が同じ")
    } else if ask >= ASK_ALONE {
        Some("問いがよく似ている")
    } else {
        None
    }
}

/// 比べるために整えた判断待ち。
struct Prepared<'a> {
    id: &'a AttentionId,
    kind: AttentionKind,
    grams: HashSet<(char, char)>,
    options: BTreeSet<String>,
    /// 権限の確認の、ツールと対象（止められたパス、なければ入力）。
    operation: Option<(String, String)>,
}

impl<'a> Prepared<'a> {
    fn of(item: &'a AttentionItem) -> Self {
        Self {
            id: &item.id,
            kind: item.kind,
            grams: grams(&normalize(&item.ask)),
            options: item
                .options
                .iter()
                .map(|option| normalize(option))
                .filter(|option| !option.is_empty())
                .collect(),
            operation: item.permission.as_ref().map(|permission| {
                let target = permission
                    .blocked_path
                    .clone()
                    .unwrap_or_else(|| permission.input_preview.trim().to_string());
                (permission.tool_name.clone(), target)
            }),
        }
    }
}

/// 開いている判断待ちから、合流の候補を作る。似ている組をつないだまとまりごとに1つ。
/// 古い判断待ちを含むまとまりが先。
pub fn groups(items: &[&AttentionItem]) -> Vec<MergeGroup> {
    let mut sorted: Vec<&AttentionItem> = items.to_vec();
    sorted.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
    let prepared: Vec<Prepared> = sorted.iter().map(|item| Prepared::of(item)).collect();
    let mut parent: Vec<usize> = (0..prepared.len()).collect();
    let mut reasons: Vec<Option<&'static str>> = vec![None; prepared.len()];
    for i in 0..prepared.len() {
        for j in i + 1..prepared.len() {
            if prepared[i].id == prepared[j].id {
                continue;
            }
            if let Some(reason) = similar(&prepared[i], &prepared[j]) {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    let (root, child) = (a.min(b), a.max(b));
                    parent[child] = root;
                    reasons[root] = reasons[root].or(reasons[child]).or(Some(reason));
                }
            }
        }
    }
    let mut groups: Vec<(usize, MergeGroup)> = Vec::new();
    for (i, item) in prepared.iter().enumerate() {
        let root = find(&mut parent, i);
        match groups.iter_mut().find(|(r, _)| *r == root) {
            Some((_, group)) => group.ids.push(item.id.clone()),
            None => groups.push((
                root,
                MergeGroup {
                    ids: vec![item.id.clone()],
                    reason: reasons[root].unwrap_or_default(),
                },
            )),
        }
    }
    groups
        .into_iter()
        .map(|(_, group)| group)
        .filter(|group| group.ids.len() >= 2)
        .collect()
}

/// `id` を含む候補。
pub fn group_of<'a>(groups: &'a [MergeGroup], id: &AttentionId) -> Option<&'a MergeGroup> {
    groups.iter().find(|group| group.ids.contains(id))
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Markdown の記法・記号・空白を除き、英字を小文字にする。
fn normalize(text: &str) -> String {
    answer::plain_line(text, ASK_CHARS)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn grams(text: &str) -> HashSet<(char, char)> {
    let chars: Vec<char> = text.chars().collect();
    match chars.as_slice() {
        [] => HashSet::new(),
        [only] => HashSet::from([(*only, ' ')]),
        _ => chars.windows(2).map(|pair| (pair[0], pair[1])).collect(),
    }
}

fn jaccard(a: &HashSet<(char, char)>, b: &HashSet<(char, char)>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    shared as f64 / (a.len() + b.len() - shared) as f64
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionStatus, PermissionRequest, TimeoutDefault, Timestamp};

    use super::*;

    fn item(
        id: &str,
        created: i64,
        kind: AttentionKind,
        ask: &str,
        options: &[&str],
    ) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Open,
            ask: ask.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(1_765_000_000 + created).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    fn permission(id: &str, created: i64, tool: &str, input: &str) -> AttentionItem {
        let mut item = item(
            id,
            created,
            AttentionKind::Permission,
            &format!("{tool} を使ってよいか"),
            &[],
        );
        item.permission = Some(PermissionRequest {
            request_id: format!("r-{id}"),
            tool_name: tool.into(),
            tool_use_id: None,
            block_id: None,
            input_preview: input.into(),
            truncation: None,
            blocked_path: None,
        });
        item
    }

    fn ids(group: &MergeGroup) -> Vec<&str> {
        group.ids.iter().map(|id| id.0.as_str()).collect()
    }

    #[test]
    fn the_same_question_from_two_sessions_is_a_candidate() {
        let a = item(
            "a",
            10,
            AttentionKind::Decision,
            "設定ファイルは **YAML** と TOML のどちらにしますか？",
            &["YAML", "TOML"],
        );
        let b = item(
            "b",
            5,
            AttentionKind::Decision,
            "設定ファイルは YAML と TOML のどちらにしますか",
            &["toml", "yaml"],
        );
        let c = item(
            "c",
            1,
            AttentionKind::Decision,
            "ログの保存期間は何日にしますか？",
            &["7日", "30日"],
        );
        let found = groups(&[&a, &b, &c]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["b", "a"]);
        assert_eq!(found[0].reason, "問いが似ていて、選択肢が同じ");
        assert_eq!(
            found[0].others(&AttentionId("a".into())),
            [AttentionId("b".into())]
        );
    }

    #[test]
    fn same_options_alone_are_not_enough() {
        let a = item(
            "a",
            1,
            AttentionKind::Decision,
            "この PR をマージしますか？",
            &["はい", "いいえ"],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "古いブランチを消しますか？",
            &["はい", "いいえ"],
        );
        assert!(groups(&[&a, &b]).is_empty());
    }

    #[test]
    fn a_closely_worded_question_needs_no_options() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "API のベース URL は何にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Question,
            "API のベース URL を何にしますか",
            &[],
        );
        let found = groups(&[&a, &b]);
        assert_eq!(found[0].reason, "問いがよく似ている");
    }

    #[test]
    fn different_kinds_never_merge() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "API のベース URL は何にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Decision,
            "API のベース URL は何にしますか？",
            &[],
        );
        assert!(groups(&[&a, &b]).is_empty());
    }

    #[test]
    fn permissions_merge_only_on_the_same_operation() {
        let a = permission("a", 1, "Bash", "cargo test -p deck-web");
        let b = permission("b", 2, "Bash", " cargo test -p deck-web ");
        let c = permission("c", 3, "Bash", "cargo test -p deck-api");
        let d = permission("d", 4, "Write", "cargo test -p deck-web");
        let found = groups(&[&a, &b, &c, &d]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["a", "b"]);
        assert_eq!(found[0].reason, "同じ操作の権限の確認");
    }

    #[test]
    fn chains_of_similar_questions_become_one_group() {
        let a = item(
            "a",
            1,
            AttentionKind::Question,
            "デプロイ先のポート番号は何番にしますか？",
            &[],
        );
        let b = item(
            "b",
            2,
            AttentionKind::Question,
            "デプロイ先のポート番号は何番にしますか",
            &[],
        );
        let c = item(
            "c",
            3,
            AttentionKind::Question,
            "本番のデプロイ先のポート番号は何番にしますか",
            &[],
        );
        let found = groups(&[&c, &a, &b]);
        assert_eq!(found.len(), 1);
        assert_eq!(ids(&found[0]), ["a", "b", "c"]);
        assert!(group_of(&found, &AttentionId("c".into())).is_some());
        assert!(group_of(&found, &AttentionId("x".into())).is_none());
    }
}
