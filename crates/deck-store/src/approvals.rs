//! 版を確かめて答える権限の確認（#90）の、確定と送達。型と、SQLite と試験用の保存先が同じに使う判定。
//!
//! 確定は [`ApprovalStore::resolve_approval`] だけを通す。人の答えと期限のどちらが勝つかを、1つの書き込みの中で決め、
//! 判断待ちの終わり・再送の鍵・送達の始まりを一緒に書く。

use deck_api::{
    ApprovalChoice, ApprovalDelivery, ApprovalOffer, ApprovalRef, AttentionAnswer, AttentionId,
    AttentionItem, AttentionKind, AttentionResolution, AttentionResolved, AttentionStatus,
    DeckEvent, DenyAnswer, IdempotencyKey, Rev, SessionId, Timestamp, delivery_states,
};

use crate::StoreError;

/// サービスが止まった間に、送れたか分からなくなった理由の名前。
pub const SERVICE_STOPPED: &str = "service_stopped";

/// 版を確かめて答える確認の保存。
pub trait ApprovalStore {
    fn approval(&self, attention: &AttentionId) -> Result<Option<ApprovalRecord>, StoreError>;
    /// 確認を確定する。`human` がなければ期限の処理。何かを書くのは [`ApprovalResolution::Decided`] のときだけで、
    /// 途中で失敗したら何も記録しない。確定した後に失敗を返すことはない。
    fn resolve_approval(
        &mut self,
        attention: &AttentionId,
        human: Option<&HumanApproval>,
        hooks: &mut dyn ApprovalHooks,
    ) -> Result<ApprovalResolution, StoreError>;
    /// 送達の結果を1回だけ書き、`rev` を1つ進める（セッションの今の行を、変えずに書き直す）。最後の `rev` と、足した
    /// 出来事の数を返す。送っている途中（`pending`）でなければ、何も書かずに `None`。
    fn finish_approval(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        end: &ApprovalEnd,
    ) -> Result<Option<(Rev, usize)>, StoreError>;
    /// 選べる答えを書き直し、`finish_approval` と同じく `rev` を進める。開いていて、世代が同じで、違うときだけ書く。
    /// 書かなければ `None`。版（世代と指紋）と期限は変えない。
    fn update_approval_choices(
        &mut self,
        at: Timestamp,
        attention: &AttentionId,
        generation: &str,
        choices: &[String],
    ) -> Result<Option<(Rev, usize)>, StoreError>;
    /// サービスの起動で、送っている途中のまま残ったものを「分からない」にする。送り直さない。`rev` は進まない。
    /// 変えた件数を返す。
    fn forget_approval_sends(&mut self, at: Timestamp) -> Result<usize, StoreError>;
}

/// 版を確かめる確認を開くときに添える、開いた経路（[`crate::StoreWrite::approvals`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOpening {
    pub attention: AttentionId,
    pub route: String,
}

/// 版を確かめる確認の記録1つ。期限と要求の ID は、判断待ちの側にある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRecord {
    pub route: String,
    pub session: SessionId,
    pub generation: String,
    pub fingerprint: String,
    pub choices: Vec<String>,
    /// 人が選んだ答え。答える前と、期限切れなど人が答えずに閉じたときは `None`。
    pub choice: Option<String>,
    /// 送達の段階（[`delivery_states`]）。確定するまでは `None`。
    pub delivery: Option<String>,
    pub reason: Option<String>,
    pub recovery: Option<String>,
}

impl ApprovalRecord {
    /// 開いた時点の版と、今の選べる答え。
    pub(crate) fn offer(&self) -> ApprovalOffer {
        ApprovalOffer {
            generation: self.generation.clone(),
            fingerprint: self.fingerprint.clone(),
            choices: self.choices.clone(),
            delivery: None,
        }
    }

    pub(crate) fn delivery(&self) -> Option<ApprovalDelivery> {
        Some(ApprovalDelivery {
            state: self.delivery.clone()?,
            reason: self.reason.clone(),
        })
    }
}

/// 人の答え。
#[derive(Debug, Clone, PartialEq)]
pub struct HumanApproval {
    /// 答えが届いた経路。
    pub route: String,
    /// 見ていた版と、選んだ答え。
    pub seen: ApprovalRef,
    pub answer: AttentionAnswer,
    pub key: IdempotencyKey,
}

/// 確定の書き込みの中で、保存先が呼ぶ。勝者が決まってから出来事と応答を作るため。
pub trait ApprovalHooks {
    /// 期限と比べる時刻。照合が終わった後に、書き込みの鍵を持ったまま1回だけ呼ぶ。
    fn now(&mut self) -> Timestamp;
    /// 確定と一緒に書く出来事（全体の流れの行、セッションの待ち状態）。判断待ちを閉じる出来事は保存先が作り、この前に
    /// 置く。`item` は確定した後の形。
    fn events(&mut self, item: &AttentionItem, by: ApprovalWinner, at: Timestamp)
    -> Vec<DeckEvent>;
    /// 人が勝ったときに、再送の鍵と一緒に残す応答（JSON）。
    fn response(&mut self, item: &AttentionItem) -> Result<String, StoreError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalWinner {
    Human,
    Deadline,
}

/// 答えが、今の確認と違う所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMismatch {
    Route,
    Generation,
    Fingerprint,
}

/// [`ApprovalStore::resolve_approval`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalResolution {
    /// この鍵で前に残した応答。同じ要求のものかは、呼ぶ側が中を見て決める。
    KeyKnown(String),
    /// 版を確かめる確認ではない。
    NotVersioned,
    Mismatch(ApprovalMismatch),
    /// もう閉じている。
    Closed {
        status: AttentionStatus,
        resolution: Option<AttentionResolution>,
    },
    /// 期限の処理が、期限より前に呼ばれた。
    TooEarly,
    /// 選べない答え。確認は開いたまま。
    NotOffered,
    /// 確定した。`rev` と `count` は、足した出来事の最後の `rev` と数。`item` は確定した後の形。
    Decided {
        by: ApprovalWinner,
        at: Timestamp,
        rev: Rev,
        count: usize,
        item: Box<AttentionItem>,
    },
}

/// 送達の終わり。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalEnd {
    pub state: ApprovalEndState,
    /// 渡していない・分からない理由の名前。
    pub reason: Option<String>,
    /// 後始末の名前。後で進んでも、最初の値のまま。
    pub recovery: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalEndState {
    Written,
    NotSent,
    Unknown,
}

impl ApprovalEndState {
    pub(crate) fn name(self) -> &'static str {
        match self {
            ApprovalEndState::Written => delivery_states::WRITTEN,
            ApprovalEndState::NotSent => delivery_states::NOT_SENT,
            ApprovalEndState::Unknown => delivery_states::UNKNOWN,
        }
    }
}

/// [`judge`] の答え。
pub(crate) enum Verdict {
    /// 何も書かずに終わる。
    Stop(ApprovalResolution),
    Decide(ApprovalWinner, Timestamp),
}

/// 確定してよいかを、決まった順に見る。書き込みの鍵を持ったまま呼ぶ。
///
/// 照合 → 開いているか → 期限 → 選べる答え。期限が過ぎていれば、選んだ答えは見ずに期限の勝ちにする。
pub(crate) fn judge(
    item: &AttentionItem,
    record: &ApprovalRecord,
    human: Option<&HumanApproval>,
    hooks: &mut dyn ApprovalHooks,
) -> Result<Verdict, StoreError> {
    let stop = |resolution| Ok(Verdict::Stop(resolution));
    if let Some(human) = human {
        let mismatch = if human.route != record.route {
            Some(ApprovalMismatch::Route)
        } else if human.seen.generation != record.generation {
            Some(ApprovalMismatch::Generation)
        } else if human.seen.fingerprint != record.fingerprint {
            Some(ApprovalMismatch::Fingerprint)
        } else {
            None
        };
        if let Some(mismatch) = mismatch {
            return stop(ApprovalResolution::Mismatch(mismatch));
        }
    }
    if item.status != AttentionStatus::Open {
        return stop(ApprovalResolution::Closed {
            status: item.status,
            resolution: item.resolution,
        });
    }
    let deadline = item
        .deadline
        .ok_or_else(|| StoreError::Conflict(format!("{} に期限がない", item.id)))?;
    let now = hooks.now();
    if now >= deadline {
        return Ok(Verdict::Decide(ApprovalWinner::Deadline, now));
    }
    match human {
        None => stop(ApprovalResolution::TooEarly),
        Some(human) if !offered(record, human) => stop(ApprovalResolution::NotOffered),
        Some(_) => Ok(Verdict::Decide(ApprovalWinner::Human, now)),
    }
}

/// 選べる答えで、答えの中身とも合うか。「以後も許可」と、入力を直した許可は受けない。
fn offered(record: &ApprovalRecord, human: &HumanApproval) -> bool {
    let fits = match &human.answer {
        AttentionAnswer::Allow(allow) => {
            human.seen.choice == ApprovalChoice::AllowOnce
                && !allow.remember
                && allow.edited_input.is_none()
        }
        AttentionAnswer::Deny(_) => human.seen.choice != ApprovalChoice::AllowOnce,
        _ => false,
    };
    fits && record.offer().offers(human.seen.choice)
}

/// 確定した確認を閉じる。`item` を確定した後の形にし、記録する出来事を返す。期限の勝ちは、Claude の確認の期限と同じ形
/// （断って閉じ、理由は期限切れ）。
pub(crate) fn close(
    item: &mut AttentionItem,
    human: Option<&HumanApproval>,
    by: ApprovalWinner,
    at: Timestamp,
) -> DeckEvent {
    let (answer, resolution) = match (by, human) {
        (ApprovalWinner::Human, Some(human)) => (human.answer.clone(), None),
        _ => (
            AttentionAnswer::Deny(DenyAnswer {
                message: String::new(),
            }),
            Some(AttentionResolution::Expired),
        ),
    };
    item.status = AttentionStatus::Answered;
    item.answer = Some(answer);
    item.resolved_at = Some(at);
    item.resolution = resolution;
    if let Some(offer) = item.permission.as_mut().and_then(|p| p.approval.as_mut()) {
        offer.delivery = Some(ApprovalDelivery {
            state: delivery_states::PENDING.into(),
            reason: None,
        });
    }
    DeckEvent::AttentionResolved(AttentionResolved {
        id: item.id.clone(),
        status: item.status,
        answer: item.answer.clone(),
        resolved_at: at,
        resolution,
    })
}

/// 確定と一緒に書く出来事に、判断待ちを開く・閉じるものがないこと。
pub(crate) fn check_extra(events: &[DeckEvent]) -> Result<(), StoreError> {
    match events.iter().any(|event| {
        matches!(
            event,
            DeckEvent::AttentionOpened(_) | DeckEvent::AttentionResolved(_)
        )
    }) {
        true => Err(StoreError::Conflict(
            "確定と一緒に、判断待ちを開いたり閉じたりできない".into(),
        )),
        false => Ok(()),
    }
}

/// 開く確認と、添えた経路を突き合わせて、記録にする。確かめられない確認や、もう答えの入った確認は開かない。
pub(crate) fn openings(
    events: &[DeckEvent],
    routes: &[ApprovalOpening],
) -> Result<Vec<(AttentionId, ApprovalRecord)>, StoreError> {
    let refuse =
        |id: &AttentionId, why: &str| Err(StoreError::Conflict(format!("{id} を開けない: {why}")));
    let mut records = Vec::new();
    for event in events {
        let DeckEvent::AttentionOpened(item) = event else {
            continue;
        };
        let offer = item.permission.as_ref().and_then(|p| p.approval.as_ref());
        let mut given = routes.iter().filter(|route| route.attention == item.id);
        let (offer, route) = match (offer, given.next(), given.next()) {
            (None, None, _) => continue,
            (Some(offer), Some(route), None) => (offer, route),
            (Some(_), None, _) => return refuse(&item.id, "版を確かめる確認に、経路がない"),
            (None, ..) => return refuse(&item.id, "版を確かめる確認ではない"),
            (Some(_), Some(_), Some(_)) => return refuse(&item.id, "経路が2つある"),
        };
        let (Some(session), AttentionKind::Permission) = (&item.session, item.kind) else {
            return refuse(&item.id, "セッションの権限の確認ではない");
        };
        if item.deadline.is_none() {
            return refuse(&item.id, "期限がない");
        }
        if item.status != AttentionStatus::Open
            || item.answer.is_some()
            || item.resolved_at.is_some()
            || item.resolution.is_some()
            || item.is_by_policy()
            || offer.delivery.is_some()
        {
            return refuse(&item.id, "もう答えが入っている");
        }
        records.push((
            item.id.clone(),
            ApprovalRecord {
                route: route.route.clone(),
                session: session.clone(),
                generation: offer.generation.clone(),
                fingerprint: offer.fingerprint.clone(),
                choices: offer.choices.clone(),
                choice: None,
                delivery: None,
                reason: None,
                recovery: None,
            },
        ));
    }
    match routes
        .iter()
        .find(|route| records.iter().all(|(id, _)| *id != route.attention))
    {
        Some(route) => refuse(&route.attention, "この書き込みで開かない"),
        None => Ok(records),
    }
}

/// 確かめずに答えた（[`AttentionStatus::Answered`]）ことにして閉じるのを断る。確定の途中（送達を始めた記録）だけ通す。
pub(crate) fn check_resolved(
    resolved: &AttentionResolved,
    record: Option<&ApprovalRecord>,
) -> Result<(), StoreError> {
    match record {
        Some(record)
            if resolved.status == AttentionStatus::Answered
                && record.delivery.as_deref() != Some(delivery_states::PENDING) =>
        {
            Err(StoreError::Conflict(format!(
                "{} は版を確かめて答える確認",
                resolved.id
            )))
        }
        _ => Ok(()),
    }
}
