//! 渡そうとした発言の印（#90）。相手の受け付けの返事を待つ送り先（Codex）で、同じ発言を二度渡さず、届いたか分からない
//! 発言を黙って渡し直さないために付ける。印のない発言は、まだ渡していない。サービスからは、まだだれも付けない。
//!
//! 印のある発言の書き直しと取り消しは、今ある口（[`crate::SendQueueStore`]・[`crate::BotOutboxStore`]）の中で確かめる。
//! どの道から来ても効くように。印のない発言では、どの口も前と同じに動く。

use deck_api::{QueuedMessageId, Timestamp, queued_states};

use crate::{IdempotentResponse, NewBotMessage, QueueTarget, QueuedRecord, StoreError};

/// 発言の印の保存。どの書き込みも出来事を記録せず、`rev` を進めない。
pub trait MessageStore {
    /// セッションへの発言を受ける。終わっていないことの確かめ・行・再送の鍵を1つの書き込みにする。
    fn accept_message(
        &mut self,
        message: &NewMessage,
        key: Option<&IdempotentResponse>,
    ) -> Result<Accepted, StoreError>;
    /// 送り先の発言に付いた印。発言が残っているものだけを返す。
    fn message_marks(
        &self,
        target: &QueueTarget,
    ) -> Result<Vec<(MessageRef, MessageMark)>, StoreError>;
    /// 渡し始める。印を付け、同じ書き込みの中で読んだ発言を返す。**渡してよいのは、返った本文だけ。**
    ///
    /// 発言がないか、同じ送り先の発言にもう印があれば、何もせずに `None`（1つの送り先に、印は1つまで）。どれを次に
    /// 渡すかは、呼ぶ側が決める。
    fn start_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
    ) -> Result<Option<NewMessage>, StoreError>;
    /// 渡した結果を書く。発言・世代・試行がどれも同じ印にだけ効く。効かなければ、何も書かずに `false`。
    fn finish_message(
        &mut self,
        at: Timestamp,
        message: &MessageRef,
        attempt: &Attempt,
        end: &MessageEnd,
    ) -> Result<bool, StoreError>;
    /// 世代が終わったので、返事を待っていた発言を「分からない」にする。変えた数を返す。
    fn lose_messages(
        &mut self,
        at: Timestamp,
        generation: &str,
        reason: &str,
    ) -> Result<usize, StoreError>;
    /// 利用者が、もう一度送ると決めた。印を外すのと、再送の鍵を残すのを、1つの書き込みにする。印がなくても鍵は残す。
    fn resend_message(
        &mut self,
        message: &MessageRef,
        key: &IdempotentResponse,
    ) -> Result<Resent, StoreError>;
    /// 自動の片付け。印のない発言だけを消し、消したものを返す。印のあるものは残す（利用者が取り消すのは、今ある口）。
    fn drop_unmarked(&mut self, messages: &[MessageRef]) -> Result<Vec<MessageRef>, StoreError>;
    /// サービスの起動で、返事を待ったまま残った印を「分からない」にし、発言のない印を消す。変えた数を返す。
    fn forget_message_sends(&mut self, at: Timestamp) -> Result<usize, StoreError>;
}

/// 発言のある表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageQueue {
    /// 利用者の発言（`send_queue`）。
    User,
    /// bot の発言（`bot_outbox`）。
    Bot,
}

/// 発言1つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MessageRef {
    pub queue: MessageQueue,
    pub id: QueuedMessageId,
}

/// 足す発言・渡す発言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewMessage {
    User(QueuedRecord),
    Bot(NewBotMessage),
}

impl NewMessage {
    pub fn target(&self) -> &QueueTarget {
        match self {
            NewMessage::User(record) => &record.target,
            NewMessage::Bot(message) => &message.target,
        }
    }
}

/// 渡す試み1回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// 渡した相手の世代。
    pub generation: String,
    /// この試みの ID。もう一度送ると変わる。
    pub attempt: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkState {
    /// 渡して、受け付けの返事を待っている。
    Sending,
    /// 受け付けられなかった。
    Rejected,
    /// 届いたか分からない。知らない状態の名前も、こう読む。
    Unknown,
}

impl MarkState {
    /// 契約（[`queued_states`]）の名前。
    pub fn name(self) -> &'static str {
        match self {
            MarkState::Sending => queued_states::SENDING,
            MarkState::Rejected => queued_states::REJECTED,
            MarkState::Unknown => queued_states::UNKNOWN,
        }
    }

    pub(crate) fn of(name: &str) -> Self {
        match name {
            queued_states::SENDING => MarkState::Sending,
            queued_states::REJECTED => MarkState::Rejected,
            _ => MarkState::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageMark {
    pub state: MarkState,
    pub attempt: Attempt,
    /// 受け付けられなかった・分からない理由の名前。
    pub reason: Option<String>,
    pub at: Timestamp,
}

/// 渡した結果。中身は理由の名前。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageEnd {
    /// 受け付けられた。発言を消す。
    Accepted,
    Rejected(String),
    Unknown(String),
}

/// [`MessageStore::accept_message`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// この鍵で前に残した応答。同じ要求のものかは、呼ぶ側が中を見て決める。
    KeyKnown(String),
    /// セッションが終わっている。
    Ended,
    Queued,
}

/// [`MessageStore::resend_message`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resent {
    /// この鍵で前に残した応答。
    KeyKnown(String),
    /// 印がないので、鍵だけを残す（発言は、そのまま順番を待っている）。
    NotMarked,
    /// 印を外した。順番が来れば渡る。
    Ready,
}

/// 書き直してよいか。受け付けられなかった発言は、書き直すと印が外れる。
pub(crate) fn check_edit(
    id: &QueuedMessageId,
    mark: Option<&MessageMark>,
) -> Result<(), StoreError> {
    match mark.map(|mark| mark.state) {
        None | Some(MarkState::Rejected) => Ok(()),
        Some(MarkState::Sending | MarkState::Unknown) => Err(StoreError::Conflict(format!(
            "{id} はもう渡したかもしれないので、書き直せない"
        ))),
    }
}

/// 消してよいか・もう一度送ってよいか。返事を待っている間は、どちらもできない。
pub(crate) fn check_settled(
    id: &QueuedMessageId,
    mark: Option<&MessageMark>,
) -> Result<(), StoreError> {
    match mark {
        Some(mark) if mark.state == MarkState::Sending => Err(StoreError::Conflict(format!(
            "{id} は渡して返事を待っている"
        ))),
        _ => Ok(()),
    }
}

/// [`MessageStore::finish_message`] ですること。
pub(crate) enum Finish {
    Nothing,
    /// 発言と印を消す。
    Remove,
    Mark(MarkState, String),
}

/// 結果を書いてよいか。「分からない」にした後でも、同じ試みの返事なら受ける（期限のすぐ後に届くことがある）。
pub(crate) fn finish(mark: Option<&MessageMark>, attempt: &Attempt, end: &MessageEnd) -> Finish {
    let Some(mark) = mark.filter(|mark| mark.attempt == *attempt) else {
        return Finish::Nothing;
    };
    match (mark.state, end) {
        (MarkState::Sending | MarkState::Unknown, MessageEnd::Accepted) => Finish::Remove,
        (MarkState::Sending | MarkState::Unknown, MessageEnd::Rejected(reason)) => {
            Finish::Mark(MarkState::Rejected, reason.clone())
        }
        (MarkState::Sending, MessageEnd::Unknown(reason)) => {
            Finish::Mark(MarkState::Unknown, reason.clone())
        }
        _ => Finish::Nothing,
    }
}
