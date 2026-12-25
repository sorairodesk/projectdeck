//! 起こす前の予約と、作業フォルダの守りの行（#90）。Codex のように、Deck が落ちた後もプロセスが残り得て、残っている間は
//! 作業フォルダを使わせてはいけないものに使う。サービスからは、まだだれも呼ばない。
//!
//! 起こしてよいのは、[`ExecutorStore::reserve_session`] が確定した後だけ。守りは予約と一緒に始まり、その世代のプロセスが
//! 残っていないと確かめた後の [`ExecutorStore::reclaim_executor`] でだけ終わる。

use deck_api::{AgentSession, DeckEvent, IdempotencyKey, Rev, SessionId, SessionState, Timestamp};

use crate::approvals::check_extra;
use crate::{NewMessage, QueueTarget, StoreError};

/// 予約と守りの行の保存。
pub trait ExecutorStore {
    /// セッションの記録・守りの行・起動元・最初の発言・再送の鍵を、1つの書き込みで残す。途中で失敗したら何も残らない。
    /// `response` は、鍵と一緒に残す応答（JSON）を、保存した後のセッションから作る。鍵がなければ呼ばない。
    fn reserve_session(
        &mut self,
        at: Timestamp,
        reservation: &SessionReservation,
        key: Option<&IdempotencyKey>,
        response: &mut dyn FnMut(&AgentSession) -> Result<String, StoreError>,
    ) -> Result<Reserved, StoreError>;
    fn executor_binding(&self, session: &SessionId) -> Result<Option<ExecutorBinding>, StoreError>;
    /// 守りが終わっていない行。予約した順。
    fn live_executors(&self) -> Result<Vec<ExecutorBinding>, StoreError>;
    /// 会話の ID を残す。セッションと世代が同じで、守りが続いていて、まだ別の ID がないときだけ書いて `true`。
    fn keep_thread(
        &mut self,
        at: Timestamp,
        session: &SessionId,
        generation: &str,
        thread: &str,
    ) -> Result<bool, StoreError>;
    /// その世代のプロセスが残っていないと確かめたので、守りを終える。返事を待っていた発言を「分からない」（理由は
    /// `reason`）にするのと、`events`（セッションの終わり）も、1つの書き込みにする。最後の `rev` と、足した出来事の数を
    /// 返す。もう終わっているか、別の世代なら、何も書かずに `None`。
    fn reclaim_executor(
        &mut self,
        at: Timestamp,
        session: &SessionId,
        generation: &str,
        reason: &str,
        events: &[DeckEvent],
    ) -> Result<Option<(Rev, usize)>, StoreError>;
}

/// 守りの行に、予約のときに書くもの。文字列の中身は、保存先では読まない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewExecutorBinding {
    pub session: SessionId,
    pub route: String,
    pub host_id: String,
    /// 起こすサービスの起動の番号（[`crate::BotControlStore::bot_boot_open`]）。
    pub service_boot: u64,
    /// 起動ごとに新しい世代。
    pub generation: String,
    pub workdir: String,
    pub worktree: Option<String>,
    pub codex_home: String,
    pub codex_home_hash: String,
    pub profile: String,
    pub profile_version: String,
    /// 権限の上限（JSON）。
    pub permission_limit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutorGuard {
    /// 守っている。知らない名前も、こう読む。
    Live,
    /// 残っていないと確かめた。
    Reclaimed,
}

impl ExecutorGuard {
    pub(crate) fn name(self) -> &'static str {
        match self {
            ExecutorGuard::Live => "live",
            ExecutorGuard::Reclaimed => "reclaimed",
        }
    }

    pub(crate) fn of(name: &str) -> Self {
        match name == ExecutorGuard::Reclaimed.name() {
            true => ExecutorGuard::Reclaimed,
            false => ExecutorGuard::Live,
        }
    }
}

/// 守りの行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorBinding {
    pub binding: NewExecutorBinding,
    pub guard: ExecutorGuard,
    /// 相手の会話の ID。準備が終わるまで `None`。
    pub thread: Option<String>,
}

/// [`ExecutorStore::reserve_session`] で一緒に残すもの。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionReservation {
    pub binding: NewExecutorBinding,
    /// セッションの記録（ちょうど1つ）・紐づけ・設定・流れの行。
    pub events: Vec<DeckEvent>,
    /// bot が起こす会話の、起動元（[`crate::BotTable::SessionOrigins`]）の本文。
    pub origin: Option<String>,
    /// 最初の発言。bot が起こす会話なら bot の発言、利用者の会話なら利用者の発言。
    pub first: Option<NewMessage>,
}

/// [`ExecutorStore::reserve_session`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reserved {
    /// この鍵で前に残した応答。もう起こしたか、起こせなかったものなので、起こさない。
    KeyKnown(String),
    /// 予約した。`rev` と `count` は、足した出来事の最後の `rev` と数。
    Reserved { rev: Rev, count: usize },
}

/// 予約してよい形か。`newest_boot` は、いちばん新しい起動の番号（なければ0）。
pub(crate) fn check_reservation(
    reservation: &SessionReservation,
    newest_boot: u64,
) -> Result<(), StoreError> {
    let session = &reservation.binding.session;
    let refuse = |why: &str| {
        Err(StoreError::Conflict(format!(
            "{session} を予約できない: {why}"
        )))
    };
    check_events(&reservation.events, session)?;
    let mut records = reservation.events.iter().filter_map(|event| match event {
        DeckEvent::SessionUpdated(session) => Some(session.state),
        _ => None,
    });
    match (records.next(), records.next()) {
        (Some(SessionState::Done | SessionState::Failed), None) => {
            return refuse("もう終わっている");
        }
        (Some(_), None) => {}
        _ => return refuse("セッションの記録がちょうど1つではない"),
    }
    if let Some(first) = &reservation.first {
        if *first.target() != QueueTarget::Session(session.clone()) {
            return refuse("最初の発言の送り先が違う");
        }
        // bot の発言を利用者の列に入れると、停止・保護の許可を取らずに渡る。
        if matches!(first, NewMessage::Bot(_)) != reservation.origin.is_some() {
            return refuse("起動元と、最初の発言の種類が合わない");
        }
    }
    // 終わった起動の番号で守ると、次の起動が「もう残っていない」と読んで、生きているものの守りを解く。
    let boot = reservation.binding.service_boot;
    if boot == 0 || boot != newest_boot {
        return refuse("いちばん新しい起動ではない");
    }
    Ok(())
}

/// 予約・回収と一緒に書いてよい出来事か。判断待ちの開け閉めと、ほかのセッションの記録・紐づけは断る。
pub(crate) fn check_events(events: &[DeckEvent], session: &SessionId) -> Result<(), StoreError> {
    check_extra(events)?;
    match events.iter().any(|event| match event {
        DeckEvent::SessionUpdated(other) => other.id != *session,
        DeckEvent::BindingAdded(binding) | DeckEvent::BindingRemoved(binding) => {
            binding.session != *session
        }
        _ => false,
    }) {
        true => Err(StoreError::Conflict(format!(
            "{session} と一緒に、ほかのセッションは書けない"
        ))),
        false => Ok(()),
    }
}

/// 予約しようとしたセッションが、もうある。
pub(crate) fn already(session: &SessionId) -> StoreError {
    StoreError::Conflict(format!("{session} はもうある"))
}

/// 会話の ID を、ほかのセッションが持っている。
pub(crate) fn thread_taken(session: &SessionId) -> StoreError {
    StoreError::Conflict(format!(
        "{session} の会話の ID は、ほかのセッションが持っている"
    ))
}
