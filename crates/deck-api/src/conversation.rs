//! 会話の発言と、送信・起動・fork の要求。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    AttachmentId, AttachmentRef, BindingTarget, BlockId, Effort, IdempotencyKey, Provider,
    SessionId, SessionRole, Timestamp, TurnId,
};

/// 応答の詳細度。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Detail {
    /// 既定。ツールの入出力は先頭だけ、添付は省いたことだけ（種類と大きさも送らない）、思考の本文は送らない。
    /// 出来事のストリームでは、途中経過の文字（`MessageDelta`）も送らない。
    /// 省いた本文は [`crate::SessionRoute::GetBlock`] で開いたときに取る。
    #[default]
    Summary,
    /// 省かずに送る。
    Full,
}

/// 本文を短くしたときの情報。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Truncation {
    /// 送った文字数。
    pub shown_chars: u32,
    /// 元の本文の大きさ（バイト）。
    pub total_bytes: u32,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextBlock {
    pub text: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolUseBlock {
    pub block_id: BlockId,
    pub tool_use_id: String,
    pub name: String,
    /// 入力の先頭（`detail=full` なら全部）。
    pub input_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolResultBlock {
    pub block_id: BlockId,
    pub tool_use_id: String,
    pub is_error: bool,
    /// 出力の先頭（`detail=full` なら全部）。
    pub preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
}

/// 添付。本文は [`crate::SessionRoute::GetBlock`] で取る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentBlock {
    pub block_id: BlockId,
    pub media_type: String,
    pub total_bytes: u32,
}

/// 省いた理由。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OmitReason {
    /// 思考の本文（thinking）。`detail` によらず送らない。
    Thinking,
    /// `detail=summary` で省いた。
    Detail,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OmittedBlock {
    pub reason: OmitReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<BlockId>,
}

/// 発言の中身の1区切り。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ContentBlock {
    Text(TextBlock),
    ToolUse(ToolUseBlock),
    ToolResult(ToolResultBlock),
    Attachment(AttachmentBlock),
    Omitted(OmittedBlock),
}
crate::adjacent::adjacent_deserialize!(ContentBlock, content = "data", {
    "text" => Text(TextBlock),
    "tool_use" => ToolUse(ToolUseBlock),
    "tool_result" => ToolResult(ToolResultBlock),
    "attachment" => Attachment(AttachmentBlock),
    "omitted" => Omitted(OmittedBlock),
});

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

/// 会話の発言。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationMessage {
    pub session: SessionId,
    /// セッションの中の順番を表す番号。発言の順序は時刻ではなくこれで決め、ページ分けのカーソルにも使う。
    /// 値は増えていくが、連番とは限らない（観測しているだけのセッションでは、会話の記録の中の位置）。
    pub seq: u32,
    pub role: MessageRole,
    pub blocks: Vec<ContentBlock>,
    pub at: Timestamp,
    /// Deck から送って始まったターンの発言なら、そのターン。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// CLI が付けた発言の UUID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_uuid: Option<String>,
    /// サブエージェントの発言なら、それを呼んだツールの ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    /// この発言に添えた画像（[`crate::SendRequest::attachments`] で送ったもの）。添えていなければ空で、
    /// JSON では省く。本体は [`crate::SessionRoute::GetAttachment`] で取る。ツールの結果や CLI の
    /// 会話の記録から読む発言には付かない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
}

impl ConversationMessage {
    /// 本文の区切り（[`ContentBlock::Text`]）を、空行を挟んでつなげた文。
    pub fn text(&self) -> String {
        let texts: Vec<&str> = self
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(block) => Some(block.text.as_str()),
                _ => None,
            })
            .collect();
        texts.join("\n\n")
    }
}

/// 話題の会話の1件。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatLine {
    /// 元の発言の [`ConversationMessage::seq`]。
    pub seq: u32,
    pub from_user: bool,
    pub at: Timestamp,
    /// 本文（[`ConversationMessage::text`]）。ツールだけの発言では空。
    pub text: String,
    /// この発言で使ったツールの名前。
    pub tools: Vec<String>,
    /// 元の発言の [`ConversationMessage::attachments`]。添えていなければ空で、JSON では省く。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
}

/// `GET /v2/sessions/{session}/chat` の応答。`lines` は `seq` の昇順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatPage {
    pub session: SessionId,
    pub lines: Vec<ChatLine>,
    /// 元の発言のページ（[`MessagePage::has_more`]）に続きがあるか。
    pub has_more: bool,
}

impl ChatPage {
    /// 発言のページから、会話に出すものを選ぶ。ツールの結果（`system`）、サブエージェントの中の発言、
    /// 本文もツールも添付もない発言は出さない。
    pub fn from_messages(page: &MessagePage) -> Self {
        let lines = page
            .messages
            .iter()
            .filter(|message| message.parent_tool_use_id.is_none())
            .filter(|message| message.role != MessageRole::System)
            .filter_map(|message| {
                let text = message.text();
                let tools: Vec<String> = message
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolUse(tool) => Some(tool.name.clone()),
                        _ => None,
                    })
                    .collect();
                (!text.is_empty() || !tools.is_empty() || !message.attachments.is_empty()).then(
                    || ChatLine {
                        seq: message.seq,
                        from_user: message.role == MessageRole::User,
                        at: message.at,
                        text,
                        tools,
                        attachments: message.attachments.clone(),
                    },
                )
            })
            .collect();
        Self {
            session: page.session.clone(),
            lines,
            has_more: page.has_more,
        }
    }
}

/// `GET /v2/sessions/{session}/messages` の問い合わせ。`before` と `after` は `seq`。
/// どちらもなければ最新の `limit` 件を返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePageQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<u32>,
    pub limit: u32,
    #[serde(default)]
    pub detail: Detail,
}

/// 会話のページ。`messages` は `seq` の昇順。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePage {
    pub session: SessionId,
    pub messages: Vec<ConversationMessage>,
    /// 問い合わせの向きに、まだ続きがあるか。
    pub has_more: bool,
}

/// 省いた本文（`GET /v2/sessions/{session}/blocks/{block}`）。添付の本体はこの JSON ではなく、
/// `media_type` の HTTP 応答で別に返す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlockBody {
    pub block_id: BlockId,
    pub media_type: String,
    pub text: String,
}

/// 発言を送る（`POST /v2/sessions/{session}/messages`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendRequest {
    pub text: String,
    /// 添える画像。[`crate::SessionRoute::UploadAttachment`] で上げた ID を、添える順に並べる。省くと
    /// 添付なしで、今までの動きのまま。[`crate::MAX_ATTACHMENTS_PER_SEND`] 件まで。同じ ID の重複、
    /// 知らない ID、すでに別の発言に添えた ID は `invalid`。`text` が空（空白だけも含む）でも、`attachments` が1件以上
    /// あれば送れる（写真だけの発言。`text` と `attachments` の両方が空なら今までどおり `invalid`）。ルートが `SendMessage`・
    /// `SendCoordinatorMessage`・`SendThreadMessage` のどれでも同じ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentId>,
    /// 「今すぐ伝える」（#487）。作業中の相手の今の操作を終わらせ、順番待ちの発言を追い越して渡す。順番待ちの中身は
    /// 残る。省くと今までどおりで、作業中なら順番待ちに入る。追い越せない相手（起きる順番や権限の確認を待っている、
    /// 版の切り替えの準備中など）では順番待ちに入り、[`SendOutcome::queued`] が `true` になる。使えるルートは
    /// `SendMessage` だけで、`SendCoordinatorMessage`・`SendThreadMessage` では `invalid`。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
    /// 同じ鍵の再送は、最初の結果を返して二重に送らない。CLI には同じ仕組みがないので、サービスで止める。
    pub idempotency_key: IdempotencyKey,
}

/// 送信の結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendOutcome {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// 作業中に送ったので、今のターンのあとに処理する。
    pub queued: bool,
    /// 同じ `idempotency_key` で受け付け済みだった。
    pub duplicate: bool,
}

/// セッションを起動する（`POST /v2/sessions`）。作業フォルダはサービスが紐づけ先から決める
/// （作業用はその Issue の worktree）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartSessionRequest {
    /// `work` か `chat`。`coordinator` はサービスが自分で起動するので、ここでは断る。
    pub role: SessionRole,
    pub target: BindingTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// 起動するモデル（`claude --model` に渡す別名か ID）。省くと企画の設定、役割ごとの既定の順に決める
    /// （会話用と作業用は `sonnet`、`coordinator` は `opus`。サービスの設定で変えられる）。指定した値は
    /// 起動したセッションの設定（[`crate::AgentSettings`]）として保存する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 推論の強さ。省くと企画の設定を使い、それもなければ `claude` の既定のままにする。指定した値は
    /// 起動したセッションの設定として保存する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// 動かす実行役。省くと Claude。`codex` は、Deck に設定があり、`role` が `work` のときだけ始められる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    pub idempotency_key: IdempotencyKey,
}

/// 既存のセッションから fork した新しいセッションで続ける（`POST /v2/sessions/{session}/fork`）。
/// 観測しているだけのセッションに送りたいときに使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForkSessionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub idempotency_key: IdempotencyKey,
}

#[cfg(test)]
mod chat_tests {
    use super::*;

    fn message(seq: u32, role: MessageRole, texts: &[&str]) -> ConversationMessage {
        ConversationMessage {
            attachments: Vec::new(),
            session: SessionId("s1".into()),
            seq,
            role,
            at: Timestamp::from_unix_secs(1_000).unwrap(),
            blocks: texts
                .iter()
                .map(|text| {
                    ContentBlock::Text(TextBlock {
                        text: (*text).into(),
                    })
                })
                .collect(),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        }
    }

    #[test]
    fn chat_page_skips_system_and_subagent_messages() {
        let mut inner = message(3, MessageRole::Assistant, &["内側"]);
        inner.parent_tool_use_id = Some("toolu_1".into());
        let page = ChatPage::from_messages(&MessagePage {
            session: SessionId("s1".into()),
            messages: vec![
                message(0, MessageRole::User, &["質問"]),
                message(1, MessageRole::System, &["結果"]),
                message(2, MessageRole::Assistant, &["答え", "続き"]),
                inner,
            ],
            has_more: true,
        });
        let lines: Vec<_> = page
            .lines
            .iter()
            .map(|l| (l.seq, l.from_user, l.text.as_str()))
            .collect();
        assert_eq!(lines, [(0, true, "質問"), (2, false, "答え\n\n続き")]);
        assert!(page.has_more);
    }
}
