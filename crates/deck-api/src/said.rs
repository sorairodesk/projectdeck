//! 人に向けた発言（未読の印に数える発言）の決め方。
//!
//! 未読の印は「bot の返答」と「節目の知らせ」だけで数える。ツールの呼び出しと結果、作業の途中で
//! bot が書く見通し（「〜を確かめます」のような、すぐ後にツールを呼ぶ文）まで数えると、作業中の
//! セッションはいつも「新着あり」になり、印が意味を持たなくなるためである。自分の発言（と、自分の
//! 答えを bot へ伝える「答えの知らせ」）も数えない。
//!
//! 決め方（[`SaidTally`]、[`said_seqs`]）：
//!
//! - 節目の知らせ（[`SaidKind::Notice`]、Deck からの知らせとほかのエージェントの窓口からの発言）は、
//!   いつも数える。
//! - bot の本文だけの発言は、次の区切り（利用者の発言か知らせ）までの間で最後の本文で、そのあとに
//!   ツールの呼び出しがないときだけ返答として数える。区切りのまだない最後の返答は、セッションが
//!   処理の途中（`busy`）なら数えない（あとからツールを呼ぶかもしれない）。
//! - 決まった間隔で届く知らせ（[`SaidKind::QuietPrompt`]、Slack の知らせ）は数えず、それに続く bot の
//!   返答も数えない。見張りのたびに「新着あり」にならないようにするためである。
//! - そのほか（利用者の発言、ツールの呼び出しと結果、サブエージェントの中の発言、本文のない発言）は
//!   数えない。
//!
//! 知らせは本文の先頭の形（「［Deck からの…の知らせ］」）で見分ける。種類を足しても、ここを変えずに
//! 節目の知らせとして数える。
//!
//! サービスは一覧に出す値（[`SessionSaid`]）を、画面は「ここから新着」の区切りの位置を、同じ決め方で
//! 決める。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    ChatLine, ContentBlock, ConversationMessage, MessageRole, SessionId, SessionState, Timestamp,
};

/// Deck からの知らせの先頭の、名前の前まで（「［Deck からの自動の知らせ］」の「［Deck からの」）。
const DECK_NOTICE_OPEN: &str = "［Deck からの";

/// Deck からの知らせの先頭の、名前の後ろ（「の知らせ］」）。
const DECK_NOTICE_CLOSE: &str = "の知らせ］";

/// 知らせの名前の長さの上限（文字）。本文の途中の括弧を知らせの印と取り違えないよう、短いものだけを見る。
const NOTICE_NAME_CHARS: usize = 16;

/// 数えない知らせの名前。利用者が判断待ちに答えたことを bot へ伝えるもので、自分の発言にあたる。
pub const OWN_NOTICE_NAME: &str = "答え";

/// 数えず、続く返答も数えない知らせの名前。決まった間隔で届く見張りの知らせ。
pub const QUIET_NOTICE_NAMES: [&str; 2] = ["Slack", "Todo"];

/// ほかのエージェントの窓口から届く発言の先頭。いつも節目の知らせとして数える。
pub const EXTERNAL_NOTICE_PREFIX: &str = "【ほかのエージェントの窓口から】";

/// 数え方を決めてある知らせの先頭と、その種類。試験と、画面の知らせのカードとの突き合わせに使う。
/// ここにない「［Deck からの…の知らせ］」も、節目の知らせとして数える。
pub const KNOWN_NOTICE_PREFIXES: [(&str, SaidKind); 7] = [
    ("［Deck からの自動の知らせ］", SaidKind::Notice),
    ("［Deck からの作業の知らせ］", SaidKind::Notice),
    ("［Deck からの PR の知らせ］", SaidKind::Notice),
    ("［Deck からの答えの知らせ］", SaidKind::Prompt),
    ("［Deck からの Slack の知らせ］", SaidKind::QuietPrompt),
    // 定期の処理が送る。dot を起こすたびに未読を増やさない。
    ("［Deck からの Todo の知らせ］", SaidKind::QuietPrompt),
    (EXTERNAL_NOTICE_PREFIX, SaidKind::Notice),
];

/// セッションごとの、人に向けた最新の発言（[`crate::StateSnapshot::said`]）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSaid {
    pub session: SessionId,
    /// その発言の [`ConversationMessage::seq`]。
    pub seq: u32,
    /// その発言の時刻。
    pub at: Timestamp,
}

impl SessionState {
    /// ターンの途中か（順番待ち・作業中・許可待ち・回答待ち）。途中なら、最後の本文はまだ返答として
    /// 数えない（[`SaidTally::latest`] の `busy`）。
    pub fn in_turn(self) -> bool {
        matches!(
            self,
            SessionState::Queued
                | SessionState::Working
                | SessionState::WaitingPermission
                | SessionState::WaitingInput
        )
    }
}

/// 発言1件の、数え方の上での種類。保存も送りもしない、決め方の中だけの分け方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaidKind {
    /// 節目の知らせ。いつも数える。区切りになる。
    Notice,
    /// 利用者の発言（と答えの知らせ）。数えないが、区切りになる。
    Prompt,
    /// 決まった間隔の知らせ。数えず、区切りになり、そのあとの返答も数えない。
    QuietPrompt,
    /// bot の本文だけの発言。区切りの前の最後のものだけ返答として数える。
    Text,
    /// bot のツールの呼び出し。その前の本文は途中の見通しとして数えない。
    Tool,
    /// 数えず、区切りにもならないもの（ツールの結果、system、サブエージェントの中、空の発言）。
    Other,
}

impl SaidKind {
    /// 区切り（利用者の発言か知らせ）か。
    pub fn is_boundary(self) -> bool {
        matches!(
            self,
            SaidKind::Notice | SaidKind::Prompt | SaidKind::QuietPrompt
        )
    }
}

/// 「［Deck からの…の知らせ］」で始まれば、その「…」（前後の空白を除く）。
fn deck_notice_name(head: &str) -> Option<&str> {
    let rest = head.strip_prefix(DECK_NOTICE_OPEN)?;
    let end = rest.find(DECK_NOTICE_CLOSE)?;
    let name = &rest[..end];
    let plain = name.chars().count() <= NOTICE_NAME_CHARS && !name.contains(['］', '［', '\n']);
    plain.then(|| name.trim())
}

/// 利用者側の本文から決める種類。
fn user_kind(text: &str) -> SaidKind {
    let head = text.trim_start();
    if head.starts_with(EXTERNAL_NOTICE_PREFIX) {
        return SaidKind::Notice;
    }
    match deck_notice_name(head) {
        Some(OWN_NOTICE_NAME) => SaidKind::Prompt,
        Some(name) if QUIET_NOTICE_NAMES.contains(&name) => SaidKind::QuietPrompt,
        Some(_) => SaidKind::Notice,
        None => SaidKind::Prompt,
    }
}

/// 発言の要点から決める種類。`text` は本文（本文の区切りをつないだもの。先頭の形と、空白でない文字が
/// あるかだけを見るので、先頭の一部でよい）。`in_subagent` はサブエージェントの中の発言か。
pub fn said_kind_of(
    role: MessageRole,
    in_subagent: bool,
    has_tool_use: bool,
    text: &str,
    has_attachments: bool,
) -> SaidKind {
    if in_subagent {
        return SaidKind::Other;
    }
    let has_text = !text.trim().is_empty();
    match role {
        MessageRole::User if has_text => user_kind(text),
        MessageRole::User if has_attachments => SaidKind::Prompt,
        MessageRole::Assistant if has_tool_use => SaidKind::Tool,
        MessageRole::Assistant if has_text => SaidKind::Text,
        _ => SaidKind::Other,
    }
}

impl ConversationMessage {
    /// 未読の数え方の上での種類。
    pub fn said_kind(&self) -> SaidKind {
        said_kind_of(
            self.role,
            self.parent_tool_use_id.is_some(),
            self.blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse(_))),
            &self.text(),
            !self.attachments.is_empty(),
        )
    }
}

impl ChatLine {
    /// 未読の数え方の上での種類（[`ConversationMessage::said_kind`] と同じ決まり）。
    pub fn said_kind(&self) -> SaidKind {
        let role = if self.from_user {
            MessageRole::User
        } else {
            MessageRole::Assistant
        };
        said_kind_of(
            role,
            false,
            !self.tools.is_empty(),
            &self.text,
            !self.attachments.is_empty(),
        )
    }
}

/// 発言を古い順に1件ずつ足していき、人に向けた発言を数える。`T` は発言を指す値（`seq` や、`seq` と
/// 時刻の組）。
///
/// 覚えるのは、最後の区切りの種類、そのあとの最後の本文かツール、最後の区切りまでで数えた最新の発言
/// だけなので、続きの発言を足すだけで答えを更新できる（サービスが覚えて、新しい発言だけを読む）。
/// 区切りを1つも見ていない間の発言は、その前が分からないので、ふつうの区切りのあとのものとして数える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaidTally<T> {
    /// 最後の区切りの種類。まだ見ていなければ `None`。
    opened_by: Option<SaidKind>,
    /// 最後の区切りの発言。
    boundary: Option<T>,
    /// 最後の区切りより後ろの、最後の本文かツール（本文なら `true`）。
    tail: Option<(T, bool)>,
    /// 最後の区切りまでで、数えた最新の発言。
    settled: Option<T>,
}

impl<T> Default for SaidTally<T> {
    fn default() -> Self {
        Self {
            opened_by: None,
            boundary: None,
            tail: None,
            settled: None,
        }
    }
}

impl<T: Copy> SaidTally<T> {
    /// 次の（今までのどれより新しい）発言を足す。区切りで決まった、数える発言を古い順に返す。
    pub fn push(&mut self, kind: SaidKind, item: T) -> [Option<T>; 2] {
        if !kind.is_boundary() {
            match kind {
                SaidKind::Text => self.tail = Some((item, true)),
                SaidKind::Tool => self.tail = Some((item, false)),
                _ => {}
            }
            return [None, None];
        }
        // 区切りで、前の区切りからの間が閉じる。最後が本文なら返答として数える。
        let reply = self.closing_reply();
        if let Some(reply) = reply {
            self.settled = Some(reply);
        }
        let notice = (kind == SaidKind::Notice).then_some(item);
        if let Some(notice) = notice {
            self.settled = Some(notice);
        }
        self.opened_by = Some(kind);
        self.boundary = Some(item);
        self.tail = None;
        [reply, notice]
    }

    /// 今の間を閉じたら返答として数える本文。
    fn closing_reply(&self) -> Option<T> {
        match self.tail {
            Some((item, true)) if self.opened_by != Some(SaidKind::QuietPrompt) => Some(item),
            _ => None,
        }
    }

    /// 人に向けた最新の発言。`busy` はセッションがターンの途中か。途中なら、区切りのまだない最後の
    /// 本文は数えない。
    pub fn latest(&self, busy: bool) -> Option<T> {
        match self.closing_reply() {
            Some(reply) if !busy => Some(reply),
            _ => self.settled,
        }
    }

    /// 最後の区切りの発言。まだ見ていなければ `None`。
    pub fn boundary(&self) -> Option<T> {
        self.boundary
    }
}

/// 古い順（`seq` の昇順）に並べた発言のうち、人に向けた発言の `seq`（昇順）。
/// 画面が「ここから新着」の区切りを置くのに使う。
pub fn said_seqs(oldest_first: &[(u32, SaidKind)], busy: bool) -> Vec<u32> {
    let mut tally = SaidTally::default();
    let mut seqs: Vec<u32> = oldest_first
        .iter()
        .flat_map(|(seq, kind)| tally.push(*kind, *seq))
        .flatten()
        .collect();
    if !busy && let Some(reply) = tally.closing_reply() {
        seqs.push(reply);
    }
    seqs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextBlock, ToolResultBlock, ToolUseBlock};

    use SaidKind::*;

    fn latest(oldest_first: &[(u32, SaidKind)], busy: bool) -> Option<u32> {
        said_seqs(oldest_first, busy).last().copied()
    }

    fn kinds(list: &[SaidKind]) -> Vec<(u32, SaidKind)> {
        list.iter()
            .enumerate()
            .map(|(i, kind)| (i as u32, *kind))
            .collect()
    }

    #[test]
    fn counts_only_the_last_text_of_each_turn() {
        // 指示 → 見通し → ツール → 返答 → 指示 → 見通し → ツール → 見通し → 返答。
        let list = kinds(&[
            Prompt, Text, Tool, Other, Text, Prompt, Text, Tool, Other, Text, Text,
        ]);
        assert_eq!(said_seqs(&list, false), [4, 10]);
        // 処理の途中なら、区切りのない最後の返答はまだ数えない。
        assert_eq!(said_seqs(&list, true), [4]);
        assert_eq!(latest(&list, true), Some(4));
        assert_eq!(latest(&list, false), Some(10));
    }

    #[test]
    fn a_running_turn_is_never_new_until_it_ends() {
        // 作業中に見通しとツールが続いても、数えるものは増えない。
        let list = kinds(&[Prompt, Text, Tool, Other, Text, Tool, Other, Text]);
        assert_eq!(said_seqs(&list, true), Vec::<u32>::new());
        // 終われば、最後の本文だけを返答として数える。
        assert_eq!(said_seqs(&list, false), [7]);
    }

    #[test]
    fn notices_always_count_and_own_prompts_never_do() {
        let list = kinds(&[Prompt, Notice, Text, Prompt, Notice]);
        assert_eq!(said_seqs(&list, true), [1, 2, 4]);
        let own = kinds(&[Prompt, Prompt]);
        assert_eq!(latest(&own, false), None);
    }

    #[test]
    fn quiet_notices_and_the_replies_to_them_never_count() {
        // 返答 → Slack の知らせ → 見通し → ツール → 返答。Slack の知らせへの返答は数えない。
        let list = kinds(&[Prompt, Text, QuietPrompt, Text, Tool, Other, Text]);
        assert_eq!(said_seqs(&list, false), [1]);
        assert_eq!(latest(&list, false), Some(1));
        // 次に利用者が話しかければ、その返答はまた数える。
        let list = kinds(&[Prompt, Text, QuietPrompt, Text, Prompt, Text]);
        assert_eq!(said_seqs(&list, false), [1, 5]);
        // 知らせのあとの節目の知らせは数え、その返答も数える。
        let list = kinds(&[QuietPrompt, Text, Notice, Text]);
        assert_eq!(said_seqs(&list, false), [2, 3]);
    }

    #[test]
    fn the_tally_grows_one_message_at_a_time_like_a_full_scan() {
        let all = [
            Prompt,
            Text,
            Tool,
            Other,
            Text,
            Notice,
            Text,
            QuietPrompt,
            Text,
            Prompt,
            Text,
            Tool,
            Text,
            Text,
            Other,
        ];
        for busy in [false, true] {
            let mut tally = SaidTally::default();
            for (seq, kind) in kinds(&all) {
                tally.push(kind, seq);
                let upto = kinds(&all[..=seq as usize]);
                assert_eq!(
                    tally.latest(busy),
                    latest(&upto, busy),
                    "seq {seq} busy {busy}"
                );
            }
        }
        // 区切りを覚える。
        let mut tally = SaidTally::default();
        assert_eq!(tally.boundary(), None);
        tally.push(Text, 0);
        tally.push(Prompt, 1);
        tally.push(Text, 2);
        assert_eq!(tally.boundary(), Some(1));
    }

    #[test]
    fn notices_are_recognised_by_their_shape() {
        for (prefix, kind) in KNOWN_NOTICE_PREFIXES {
            assert_eq!(user_kind(&format!("{prefix}本文")), kind, "{prefix}");
            assert_eq!(user_kind(&format!("\n  {prefix}本文")), kind, "{prefix}");
        }
        // 名前の知らない Deck からの知らせも、節目の知らせとして数える。
        assert_eq!(user_kind("［Deck からの CI の知らせ］落ちました"), Notice);
        // 本文の途中の括弧や、閉じのない形は知らせではない。
        assert_eq!(
            user_kind("これは［Deck からの自動の知らせ］ではない"),
            Prompt
        );
        assert_eq!(user_kind("［Deck からの］ではない"), Prompt);
        assert_eq!(
            user_kind("［Deck からの話をしたい。長い前置きのあとで出てくる自動の知らせ］"),
            Prompt
        );
    }

    #[test]
    fn text_followed_by_a_tool_call_is_progress() {
        // 最後がツールで終わった（返答の本文がない）ターンは、何も数えない。
        let list = kinds(&[Prompt, Text, Tool, Prompt]);
        assert!(said_seqs(&list, false).is_empty());
    }

    fn message(role: MessageRole, blocks: Vec<ContentBlock>) -> ConversationMessage {
        ConversationMessage {
            session: SessionId("s".into()),
            seq: 0,
            role,
            blocks,
            at: Timestamp::from_unix_secs(0).unwrap(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
            attachments: Vec::new(),
        }
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text(TextBlock { text: text.into() })
    }

    #[test]
    fn reads_kinds_from_messages() {
        assert_eq!(
            message(MessageRole::User, vec![text("やって")]).said_kind(),
            Prompt
        );
        assert_eq!(
            message(
                MessageRole::User,
                vec![text("［Deck からの作業の知らせ］終わりました")]
            )
            .said_kind(),
            Notice
        );
        assert_eq!(
            message(
                MessageRole::User,
                vec![text("［Deck からの答えの知らせ］A にした")]
            )
            .said_kind(),
            Prompt
        );
        assert_eq!(
            message(MessageRole::Assistant, vec![text("直しました")]).said_kind(),
            Text
        );
        let tool = ContentBlock::ToolUse(ToolUseBlock {
            block_id: crate::BlockId("b".into()),
            tool_use_id: "t".into(),
            name: "Bash".into(),
            input_preview: String::new(),
            truncation: None,
        });
        assert_eq!(
            message(MessageRole::Assistant, vec![text("確かめます"), tool]).said_kind(),
            Tool
        );
        let result = ContentBlock::ToolResult(ToolResultBlock {
            block_id: crate::BlockId("r".into()),
            tool_use_id: "t".into(),
            is_error: false,
            preview: "ok".into(),
            truncation: None,
        });
        assert_eq!(message(MessageRole::User, vec![result]).said_kind(), Other);
        let mut inner = message(MessageRole::Assistant, vec![text("内側")]);
        inner.parent_tool_use_id = Some("t".into());
        assert_eq!(inner.said_kind(), Other);
    }

    #[test]
    fn reads_kinds_from_chat_lines() {
        let line = |from_user: bool, text: &str, tools: &[&str]| ChatLine {
            seq: 0,
            from_user,
            at: Timestamp::from_unix_secs(0).unwrap(),
            text: text.into(),
            tools: tools.iter().map(|t| (*t).into()).collect(),
            attachments: Vec::new(),
        };
        assert_eq!(line(true, "やって", &[]).said_kind(), Prompt);
        assert_eq!(
            line(true, "【ほかのエージェントの窓口から】やあ", &[]).said_kind(),
            Notice
        );
        assert_eq!(line(false, "見ます", &["Read"]).said_kind(), Tool);
        assert_eq!(line(false, "できました", &[]).said_kind(), Text);
        assert_eq!(line(false, "", &[]).said_kind(), Other);
    }
}
