//! 似た判断待ちの組（#270）。似ているかの見分けは、画面（deck-web）とサービスがここの同じ関数を使う。
//!
//! - **見分け：** 同じ種類で、問いの文がよく似ているもの（選択肢が同じなら少し似ているだけでよい）と、似た操作の
//!   権限の確認を組にする（[`groups`]・[`similar`]）。文の似かたは、記号と空白を除いた文字の2文字ずつの組
//!   （日本語でも分かち書きなしで比べられる）の重なり（Jaccard 係数）で測る。自動では合流しない
//!   （似ていても別の問いのことがあるため）。
//! - **記録：** 組にまとめて同じ答えを送ったら、画面が [`RecordGroupAnswerRequest`] で1件の記録を残す。
//!   1件ずつの答えの記録は、それぞれの判断待ちに今までどおり残る。
//! - **食い違い：** 似た質問に違う答えが出たら、サービスが食い違いの判断待ち（[`is_answer_conflict`]）を開く。
//!
//! 記録の型のうち、iPhone・Mac のアプリが送る [`RecordGroupAnswerRequest`] だけを Swift に書き出す（#994）。

use std::collections::{BTreeSet, HashSet};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    AttentionAnswer, AttentionId, AttentionItem, AttentionKind, IdempotencyKey, ProjectId,
    Timestamp, is_held_permission,
};

/// 食い違いの判断待ちの ID の頭。続きは、後から答えた判断待ちの ID。
pub const ANSWER_CONFLICT_PREFIX: &str = "answer-conflict:";

/// 似た質問への答えの食い違いを知らせる判断待ちか。
pub fn is_answer_conflict(id: &AttentionId) -> bool {
    id.0.starts_with(ANSWER_CONFLICT_PREFIX)
}

/// 組にまとめて同じ答えを送ったことの記録を頼む（`POST /v2/attention/groups`）。応答は [`GroupAnswer`]。
/// 同じ鍵の再送は最初の応答を返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordGroupAnswerRequest {
    pub idempotency_key: IdempotencyKey,
    /// 利用者が答えた1件。答えはサービスが保存から読む。
    pub first: AttentionId,
    /// 同じ答えが届いたもの。1件以上。
    pub sent: Vec<AttentionId>,
    /// 送ったが届かなかったもの（開いたまま残る）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<AttentionId>,
    /// 選択肢や答えの種類が合わず、送らなかったもの。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<AttentionId>,
    /// 似ているが、利用者が組から外したもの。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<AttentionId>,
}

/// 組にまとめて送った答え1回の記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GroupAnswer {
    pub recorded_at: Timestamp,
    pub first: AttentionId,
    /// `first` への答え（選んだ番号は `first` の選択肢の並び）。
    pub answer: AttentionAnswer,
    pub sent: Vec<AttentionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<AttentionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<AttentionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<AttentionId>,
}

/// 似た質問への答えの食い違い1つの、今の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnswerConflictState {
    /// 判断待ちが開いている。
    Open,
    /// 前の答えにそろえると決めた。
    KeepEarlier,
    /// 後の答えにそろえると決めた。
    KeepLater,
    /// 別の問いなのでこのままにすると決めた。同じ組では、もう聞かない。
    Separate,
    /// 案を選ばず、文章で答えた。その文を、両方の側の相手に伝える。
    Written,
    /// 答えずに閉じた。
    Dismissed,
    /// 1日の上限を超えたので、判断待ちを開かずに記録だけした。
    OverLimit,
}

/// 似た質問への答えの食い違い1つの記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerConflict {
    pub found_at: Timestamp,
    pub state: AnswerConflictState,
    /// 開いた判断待ち。上限で開かなかったものは省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionId>,
    /// 質問の企画。分からなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 前の答えの質問。先頭が判断待ちに並べた1件。
    pub earlier: Vec<AttentionId>,
    /// 後の答えの質問。先頭が判断待ちに並べた1件。
    pub later: Vec<AttentionId>,
    /// 聞いているあいだに加わった、どちらの答えとも違うもの。そろえると決まれば、これの答えも変わる。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<AttentionId>,
    /// 決まったあとに同じ組へ加わったものと、並べた質問より詳しいことを聞いていたもの。決まったことは、
    /// これの答えを変えない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<AttentionId>,
}

/// 似た判断待ちの組の記録（`GET /v2/attention/groups` の応答）。どちらも新しい順。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttentionGroupLog {
    pub answers: Vec<GroupAnswer>,
    pub conflicts: Vec<AnswerConflict>,
}

/// 画面に出す前に伏せた所の印の頭。後ろに種類が続く（deck-service の `redact`）。
pub const REDACTED_HEAD: &str = "[伏字";

/// 食い違いを見る、前の答えの古さの上限（秒）。
pub const EARLIER_ANSWER_SECS: i64 = 24 * 60 * 60;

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
fn alike(a: &Prepared, b: &Prepared) -> Option<&'static str> {
    if a.kind != b.kind {
        return None;
    }
    // 食い違いの判断待ちは1件ずつ別のことを聞いているので、文が似ていても組にしない。
    if is_answer_conflict(a.id) || is_answer_conflict(b.id) {
        return None;
    }
    // 保留の確認（#841）は、許可すると別の時に別の会話で動くので、1件ずつ答える。
    if is_held_permission(a.id) || is_held_permission(b.id) {
        return None;
    }
    if a.kind == AttentionKind::Permission {
        return (a.operation.is_some() && a.operation == b.operation)
            .then_some("似た操作の権限の確認");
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

/// 2件が似ているか。似ていれば、その理由（画面に出す文）。
pub fn similar(a: &AttentionItem, b: &AttentionItem) -> Option<&'static str> {
    alike(&Prepared::of(a), &Prepared::of(b))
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
            if let Some(reason) = alike(&prepared[i], &prepared[j]) {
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

/// `from` への答えを、`to` にも同じ答えとして送れるか。送れないときは、その理由。
/// 送れるのは、同じ種類で、選択肢が同じ（並びは問わない）問いと、ツール・止められたパス・入力・
/// 問いの文・危なさの段階が全部同じで、省いた所も伏せた所もない権限の確認だけ。1件を見て許可した中身と
/// 違うものへ、見ないままの許可を送らない（#1894）。版を確かめる確認（#90）は、いつも1件ずつ答える。
pub fn can_send_together(from: &AttentionItem, to: &AttentionItem) -> Result<(), &'static str> {
    if from.kind != to.kind {
        return Err("種類が違う");
    }
    if is_held_permission(&from.id) || is_held_permission(&to.id) {
        return Err("1件ずつ答える確認");
    }
    let (a, b) = (Prepared::of(from), Prepared::of(to));
    if from.kind == AttentionKind::Permission {
        let (Some(seen), Some(other)) = (&from.permission, &to.permission) else {
            return Err("ツールか対象が違う");
        };
        if a.operation != b.operation {
            return Err("ツールか対象が違う");
        }
        if seen.approval.is_some() || other.approval.is_some() {
            return Err("1件ずつ答える確認");
        }
        if seen.truncation.is_some() || other.truncation.is_some() {
            return Err("全文が見えていない");
        }
        if seen.input_preview.trim() != other.input_preview.trim() {
            return Err("入力が違う");
        }
        // 見えるのは伏せた後の文なので、伏せた所だけが違う操作が、同じに見える（#90）。
        if seen.input_preview.contains(REDACTED_HEAD) {
            return Err("伏せた所がある");
        }
        if from.ask != to.ask {
            return Err("問いの文が違う");
        }
        if from.risk != to.risk {
            return Err("危なさの段階が違う");
        }
        return Ok(());
    }
    if from.options.is_empty() {
        return Err("選択肢のない問い");
    }
    if a.options.len() != from.options.len()
        || a.options != b.options
        || b.options.len() != to.options.len()
        || from.multi_select != to.multi_select
    {
        return Err("選択肢が違う");
    }
    Ok(())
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
/// 選択肢の文を突き合わせる鍵にも使う。
pub fn normalize(text: &str) -> String {
    plain_line(text, ASK_CHARS)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Markdown の問いを、記号を外した1行の文にする。画面の1行の文（deck-web の `answer::plain_line`）と同じ文に
/// なるようにし、そろっていることを deck-web の試験が確かめる。`max` 文字を超えたら切る。
fn plain_line(markdown: &str, max: usize) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut text = String::new();
    // 開いている囲みの行き先。リンクと画像のほかは `None`。
    let mut targets: Vec<Option<String>> = Vec::new();
    let mut events = Parser::new_ext(markdown, options).peekable();
    while let Some(event) = events.next() {
        match event {
            Event::Text(part) | Event::Html(part) | Event::InlineHtml(part) | Event::Code(part) => {
                text.push_str(&part);
            }
            Event::SoftBreak | Event::HardBreak | Event::Rule => text.push(' '),
            Event::Start(tag) => {
                targets.push(match tag {
                    Tag::Link { dest_url, .. } => Some(dest_url.to_string()),
                    Tag::Image { dest_url, .. } => {
                        let bare = matches!(events.peek(), Some(Event::End(_)));
                        text.push_str(if bare { "画像" } else { "画像：" });
                        Some(dest_url.to_string())
                    }
                    Tag::Emphasis
                    | Tag::Strong
                    | Tag::Strikethrough
                    | Tag::TableHead
                    | Tag::TableRow
                    | Tag::TableCell => None,
                    _ => {
                        text.push(' ');
                        None
                    }
                });
            }
            Event::End(tag) => {
                match targets.pop().flatten() {
                    // 画面で開けない行き先は、文字で見せている。
                    Some(href) if !href.is_empty() && !opens(&href) => {
                        text.push_str(&format!("（{href}）"));
                    }
                    _ => {}
                }
                if !matches!(
                    tag,
                    TagEnd::Link
                        | TagEnd::Image
                        | TagEnd::Emphasis
                        | TagEnd::Strong
                        | TagEnd::Strikethrough
                        | TagEnd::TableCell
                        | TagEnd::TableRow
                        | TagEnd::TableHead
                ) {
                    text.push(' ');
                }
            }
            _ => {}
        }
    }
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(max).collect()
}

/// 画面がリンクとして開く行き先か（deck-web の `markdown::safe_href` と同じ）。
fn opens(href: &str) -> bool {
    let lower = href.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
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
    use super::*;
    use crate::{AttentionStatus, PermissionRequest, TimeoutDefault};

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
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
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
            cwd: None,
            approval: None,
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
        assert_eq!(found[0].reason, "似た操作の権限の確認");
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

    #[test]
    fn answer_conflicts_never_merge() {
        let ask = "似た質問に、違う答えが出ています。どちらにそろえますか？";
        let mut a = item("a", 1, AttentionKind::Decision, ask, &["前", "後"]);
        let b = item("b", 2, AttentionKind::Decision, ask, &["前", "後"]);
        assert_eq!(groups(&[&a, &b]).len(), 1);
        a.id = AttentionId(format!("{ANSWER_CONFLICT_PREFIX}dot-ask:project-p:1"));
        assert!(is_answer_conflict(&a.id) && !is_answer_conflict(&b.id));
        assert!(groups(&[&a, &b]).is_empty());
        assert_eq!(similar(&a, &b), None);
    }

    /// 保留の確認（#841）は、同じ操作でも1件ずつ答える。
    #[test]
    fn held_permissions_are_answered_one_by_one() {
        let a = permission("permission:s:1", 1, "Bash", "npm install x");
        let mut b = permission("permission:s:2", 2, "Bash", "npm install x");
        assert_eq!(can_send_together(&a, &b), Ok(()));
        b.id = AttentionId(format!("{}permission:s:0", crate::HELD_PERMISSION_PREFIX));
        assert!(groups(&[&a, &b]).is_empty());
        assert_eq!(can_send_together(&a, &b), Err("1件ずつ答える確認"));
        assert_eq!(can_send_together(&b, &a), Err("1件ずつ答える確認"));
    }

    /// 権限の確認は、中身が全部同じで、全文が見えているときだけ、まとめて答えられる（#1894）。
    #[test]
    fn a_permission_not_seen_in_full_is_answered_on_its_own() {
        let edit = |id: &str, change: &dyn Fn(&mut AttentionItem)| {
            let mut item = permission(id, 1, "Write", r#"{"content":"a"}"#);
            item.permission.as_mut().unwrap().blocked_path = Some("/outside/note.txt".into());
            item.risk = Some(crate::RiskTier::Irreversible);
            change(&mut item);
            item
        };
        let shown = edit("shown", &|_| {});
        assert_eq!(can_send_together(&shown, &edit("same", &|_| {})), Ok(()));
        let input = edit("input", &|item| {
            item.permission.as_mut().unwrap().input_preview = r#"{"content":"b"}"#.into();
        });
        let cut = edit("cut", &|item| {
            item.permission.as_mut().unwrap().truncation = Some(crate::Truncation {
                shown_chars: 15,
                total_bytes: 900,
            });
        });
        let ask = edit("ask", &|item| {
            item.ask.push_str("（作業フォルダの外に触る）");
        });
        let risk = edit("risk", &|item| {
            item.risk = Some(crate::RiskTier::ReversibleWrite);
        });
        for (other, why) in [
            (&input, "入力が違う"),
            (&cut, "全文が見えていない"),
            (&ask, "問いの文が違う"),
            (&risk, "危なさの段階が違う"),
        ] {
            assert_eq!(can_send_together(&shown, other), Err(why));
            assert_eq!(can_send_together(other, &shown), Err(why));
            // 似ていることは、今までどおり見せる。
            assert_eq!(similar(&shown, other), Some("似た操作の権限の確認"));
        }
        // どちらも省かれていれば、見えている所が同じでも送らない。
        assert_eq!(can_send_together(&cut, &cut), Err("全文が見えていない"));
        // 伏せた所は、見えている文が同じでも、中身が違うことがある。
        let hidden = edit("hidden", &|item| {
            let input = format!(r#"{{"command":"curl -H {REDACTED_HEAD}: トークン]"}}"#);
            item.permission.as_mut().unwrap().input_preview = input;
        });
        assert_eq!(can_send_together(&hidden, &hidden), Err("伏せた所がある"));
    }

    /// 版を確かめる確認は、1件への許可を、もう1件へは送らない。
    #[test]
    fn approvals_that_check_the_version_are_answered_one_by_one() {
        let with = |id: &str, versioned: bool| {
            let mut item = permission(id, 1, "command", "ls");
            item.permission.as_mut().unwrap().approval = versioned.then(|| crate::ApprovalOffer {
                generation: "g".into(),
                fingerprint: id.into(),
                choices: vec!["allow_once".into(), "deny".into()],
                delivery: None,
            });
            item
        };
        let (plain, other) = (with("plain", false), with("other", false));
        let (a, b) = (with("a", true), with("b", true));
        assert_eq!(can_send_together(&plain, &other), Ok(()));
        for (from, to) in [(&a, &b), (&plain, &a), (&a, &plain)] {
            assert_eq!(can_send_together(from, to), Err("1件ずつ答える確認"));
        }
    }
}
