//! 画面の状態と、その遷移。egui に依存せず、[`DeckClient`] を差し替えてテストする。
//!
//! 取得中も失敗しても、前回のスナップショットと詳細は消さない。

use std::collections::HashMap;

use deck_api::{
    AgentSession, AnswerRequest, ApiErrorKind, AttentionAnswer, AttentionId, AttentionItem,
    AttentionStatus, BindingTarget, DeckEvent, EventEnvelope, IdempotencyKey, ProjectId,
    SessionState, StateSnapshot, Timestamp, TrackCard, WorkDetail, WorkRef,
};

use crate::{
    ClientError, ClientRequest, ClientResponse, ConnectionState, DeckClient, RequestId, StateFetch,
};

/// スナップショットを取り直す間隔。304 を受けると、状態がまだ最新だと分かる。
pub const REFRESH_SECS: i64 = 30;
/// オフラインのときに取り直す間隔。つながったら早く回答できるように戻す。
pub const OFFLINE_REFRESH_SECS: i64 = 5;

/// 作業の詳細の取得の状態。
#[derive(Debug, Default)]
pub struct DetailSlot {
    pub data: Option<WorkDetail>,
    pub request: Option<RequestId>,
    pub error: Option<String>,
}

/// アイコンの画像1枚の取得の状態。版（画像の内容）ごとに1回だけ取る。
#[derive(Debug, Default)]
pub struct IconSlot {
    pub data: Option<Vec<u8>>,
    request: Option<RequestId>,
    /// 届かずに失敗した。次に状態の取得に成功したら取り直す。
    retry: bool,
}

/// 判断待ち1件への回答の状態。
#[derive(Debug, Default)]
pub struct AnswerSlot {
    pub request: Option<RequestId>,
    pub error: Option<String>,
    /// 最後に送った答えと鍵。同じ答えを送り直すときは同じ鍵を使い、二重に答えない。
    sent: Option<(AttentionAnswer, IdempotencyKey)>,
}

#[derive(Debug, Default)]
pub struct Model {
    pub snapshot: Option<StateSnapshot>,
    /// まだ一度も結果がなければ `None`。
    pub connection: Option<ConnectionState>,
    /// スナップショットかサービスの失敗の説明。
    pub state_error: Option<String>,
    pub details: HashMap<WorkRef, DetailSlot>,
    /// 鍵は `ProjectSummary::icon_version`。
    pub icons: HashMap<String, IconSlot>,
    pub answers: HashMap<AttentionId, AnswerSlot>,
    /// 直前に受け付けられた回答の問い。画面に知らせを出す。
    pub last_answered: Option<String>,
    state_request: Option<RequestId>,
    sources_request: Option<RequestId>,
    /// 取得の応答を待つ間に届いた出来事。応答が出来事より古いときに、もう一度適用する。
    during_fetch: Vec<EventEnvelope>,
    subscription: Option<RequestId>,
    last_attempt: Option<Timestamp>,
    last_fetched_at: Option<Timestamp>,
}

impl Model {
    pub fn is_fetching(&self) -> bool {
        self.state_request.is_some() || self.sources_request.is_some()
    }

    /// サービスに GitHub を取り直させる（更新のボタン）。終わったら全体を取り直す。
    pub fn refresh_sources(&mut self, client: &mut impl DeckClient) {
        if self.sources_request.is_none() {
            self.sources_request = Some(client.send(ClientRequest::RefreshSources));
        }
    }

    pub fn is_offline(&self) -> bool {
        matches!(self.connection, Some(ConnectionState::Offline { .. }))
    }

    /// スナップショットを取り直す。取得中なら何もしない。
    pub fn refresh(&mut self, client: &mut impl DeckClient, now: Timestamp) {
        if self.state_request.is_some() {
            return;
        }
        self.last_attempt = Some(now);
        self.state_request = Some(client.send(ClientRequest::GetState {
            if_none_match: self.snapshot.as_ref().map(|s| s.rev),
        }));
    }

    /// フレームごとに呼ぶ。届いた結果を取り込み、必要なら取り直す。
    pub fn update(&mut self, client: &mut impl DeckClient, now: Timestamp) {
        while let Some((id, result)) = client.poll() {
            self.handle(client, id, result, now);
        }
        let interval = if self.is_offline() {
            OFFLINE_REFRESH_SECS
        } else {
            REFRESH_SECS
        };
        let due = self
            .last_attempt
            .is_none_or(|at| at.secs_until(now) >= interval);
        if due {
            self.refresh(client, now);
        }
    }

    /// 版を指定せずに全体を取り直す。取得中の要求があっても、その応答は使わずに送り直す。
    fn refetch_all(&mut self, client: &mut impl DeckClient, now: Timestamp) {
        self.last_attempt = Some(now);
        self.state_request = Some(client.send(ClientRequest::GetState {
            if_none_match: None,
        }));
    }

    pub fn open_work(&mut self, client: &mut impl DeckClient, work: &WorkRef) {
        let slot = self.details.entry(work.clone()).or_default();
        if slot.request.is_none() {
            slot.error = None;
            slot.request = Some(client.send(ClientRequest::GetWorkDetail { work: work.clone() }));
        }
    }

    /// 版の画像をまだ取っていなければ取る。画面に出す企画の分だけを呼ぶ。
    pub fn load_icon(&mut self, client: &mut impl DeckClient, project: ProjectId, version: String) {
        if self.icons.contains_key(&version) {
            return;
        }
        let request = client.send(ClientRequest::GetProjectIcon {
            project,
            version: version.clone(),
        });
        let slot = IconSlot {
            request: Some(request),
            ..IconSlot::default()
        };
        self.icons.insert(version, slot);
    }

    pub fn answer(
        &mut self,
        client: &mut impl DeckClient,
        id: &AttentionId,
        answer: AttentionAnswer,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) {
        let slot = self.answers.entry(id.clone()).or_default();
        if slot.request.is_some() {
            return;
        }
        let key = match &slot.sent {
            Some((sent, key)) if *sent == answer => key.clone(),
            _ => new_key(),
        };
        slot.sent = Some((answer.clone(), key.clone()));
        slot.error = None;
        self.last_answered = None;
        slot.request = Some(client.send(ClientRequest::AnswerAttention {
            id: id.clone(),
            request: AnswerRequest {
                answer,
                idempotency_key: key,
                approval: None,
            },
        }));
    }

    fn handle(
        &mut self,
        client: &mut impl DeckClient,
        id: RequestId,
        result: Result<ClientResponse, ClientError>,
        now: Timestamp,
    ) {
        match &result {
            Ok(_) | Err(ClientError::Api(_)) => {
                self.connection = Some(ConnectionState::Online { fetched_at: now });
            }
            Err(ClientError::Offline(reason)) => {
                self.connection = Some(ConnectionState::Offline {
                    last_fetched_at: self.last_fetched_at,
                    reason: reason.clone(),
                });
            }
            Err(ClientError::Decode(_)) => {}
        }

        if self.sources_request == Some(id) {
            self.sources_request = None;
            // 最終取得の時刻だけが変わると版が進まないので、版を指定せずに取り直す。
            // 失敗（オフラインなど）も、取り直しの結果で画面に出る。
            self.refetch_all(client, now);
        } else if self.state_request == Some(id) {
            self.state_request = None;
            self.handle_state(client, result, now);
        } else if self.subscription == Some(id) {
            match result {
                Ok(ClientResponse::Event(event)) => self.apply(client, *event, now),
                // つなぎ直しは実装が行う。
                Err(ClientError::Offline(_)) => {}
                // ストリームが終わった。次の取得に成功したら購読し直す。
                _ => self.subscription = None,
            }
        } else if let Some(slot) = self
            .icons
            .values_mut()
            .find(|slot| slot.request == Some(id))
        {
            slot.request = None;
            match result {
                Ok(ClientResponse::ProjectIcon(bytes)) => slot.data = Some(bytes),
                Err(ClientError::Offline(_)) => slot.retry = true,
                // サービスが画像を返せない（ないなど）ときは、取り直さない。
                _ => {}
            }
        } else if let Some((work, slot)) = self
            .details
            .iter_mut()
            .find(|(_, slot)| slot.request == Some(id))
        {
            slot.request = None;
            match result {
                Ok(ClientResponse::WorkDetail(detail)) if detail.summary.work == *work => {
                    slot.data = Some(*detail);
                    slot.error = None;
                }
                Ok(_) => slot.error = Some("応答が要求と合いません".to_owned()),
                Err(error) => slot.error = Some(describe(&error)),
            }
        } else if let Some((attention, slot)) = self
            .answers
            .iter_mut()
            .find(|(_, slot)| slot.request == Some(id))
        {
            slot.request = None;
            let attention = attention.clone();
            match result {
                Ok(ClientResponse::AttentionAnswered(item)) => {
                    self.answers.remove(&attention);
                    self.last_answered = Some(item.ask.clone());
                    self.put_attention(*item);
                }
                Ok(_) => slot.error = Some("応答が要求と合いません".to_owned()),
                Err(error) => {
                    // すでに閉じた判断待ちなら、一覧を取り直す。
                    let conflict = matches!(&error, ClientError::Api(api) if api.kind == ApiErrorKind::Conflict);
                    slot.error = Some(describe(&error));
                    if conflict {
                        // 手元の状態がずれているので、304 にならないように全体を取り直す。
                        self.refetch_all(client, now);
                    }
                }
            }
        }
    }

    fn handle_state(
        &mut self,
        client: &mut impl DeckClient,
        result: Result<ClientResponse, ClientError>,
        now: Timestamp,
    ) {
        let during_fetch = std::mem::take(&mut self.during_fetch);
        match result {
            Ok(ClientResponse::State(StateFetch::Changed(snapshot))) => {
                self.snapshot = Some(*snapshot);
                // 応答より後の出来事が先に届いていたら、置き換えで失わないように適用し直す。
                // 古いものは `apply` が版を見て捨てる。
                for event in during_fetch {
                    self.apply(client, event, now);
                }
                self.last_fetched_at = Some(now);
                self.state_error = None;
            }
            Ok(ClientResponse::State(StateFetch::NotModified)) => {
                if let Some(snapshot) = &mut self.snapshot {
                    snapshot.generated_at = snapshot.generated_at.max(now);
                }
                self.last_fetched_at = Some(now);
                self.state_error = None;
            }
            Ok(_) => self.state_error = Some("応答が要求と合いません".to_owned()),
            Err(error) => {
                self.state_error = Some(describe(&error));
                return;
            }
        }
        // 届かずに失敗したアイコンは、画面がもう一度求められるように忘れる。
        self.icons.retain(|_, slot| !slot.retry);
        if self.subscription.is_none()
            && let Some(snapshot) = &self.snapshot
        {
            self.subscription = Some(client.send(ClientRequest::Subscribe {
                since: snapshot.rev,
            }));
        }
    }

    fn apply(&mut self, client: &mut impl DeckClient, envelope: EventEnvelope, now: Timestamp) {
        if let DeckEvent::Gap(_) = envelope.event {
            // 続きを受けられないので、版を指定せずに全体を取り直す。
            self.refetch_all(client, now);
            return;
        }
        if self.state_request.is_some() {
            self.during_fetch.push(envelope.clone());
        }
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        if envelope.rev <= snapshot.rev {
            return;
        }
        snapshot.rev = envelope.rev;
        snapshot.generated_at = snapshot.generated_at.max(envelope.at);
        self.last_fetched_at = Some(now);
        match envelope.event {
            DeckEvent::ProjectUpdated(project) => {
                // 取れなかったアイコンは、企画の知らせが来たら取り直せるようにする。
                if let Some(version) = &project.icon_version
                    && self
                        .icons
                        .get(version)
                        .is_some_and(|slot| slot.data.is_none() && slot.request.is_none())
                {
                    self.icons.remove(version);
                }
                upsert(&mut snapshot.projects, project, |a, b| a.id == b.id);
            }
            DeckEvent::WorkUpdated(work) => {
                upsert(&mut snapshot.works, work, |a, b| a.work == b.work);
            }
            DeckEvent::TrackUpdated(track) => TrackCard::apply_update(&mut snapshot.tracks, track),
            DeckEvent::SessionUpdated(session) => {
                upsert(&mut snapshot.sessions, session, |a, b| a.id == b.id);
            }
            DeckEvent::BindingAdded(binding) => {
                upsert(&mut snapshot.bindings, binding, |a, b| a == b);
            }
            DeckEvent::BindingRemoved(binding) => snapshot.bindings.retain(|b| *b != binding),
            DeckEvent::SourceUpdated(status) => {
                upsert(&mut snapshot.sources, status, |a, b| a.source == b.source);
            }
            DeckEvent::AttentionOpened(item) => self.put_attention(item),
            DeckEvent::AttentionResolved(resolved) => {
                snapshot.attention.retain(|a| a.id != resolved.id);
            }
            // 会話、全体の流れ、節目の報告、Agent と dot の承認の設定、スレッドは Web に出さない。
            DeckEvent::MessageAppended(_)
            | DeckEvent::ReportPosted(_)
            | DeckEvent::MessageDelta(_)
            | DeckEvent::TurnFinished(_)
            | DeckEvent::TimelineAppended(_)
            | DeckEvent::AgentSettingsUpdated(_)
            | DeckEvent::DotApprovalUpdated(_)
            | DeckEvent::IdeaIssueSettingUpdated(_)
            | DeckEvent::MergeQueueUpdated(_)
            | DeckEvent::PrReviewUpdated(_)
            | DeckEvent::Gap(_)
            | DeckEvent::ThreadCreated(_)
            | DeckEvent::ThreadPostAdded(_)
            | DeckEvent::ThreadPostDraftUpdated(_)
            | DeckEvent::ThreadSessionStarted(_) => {}
        }
    }

    /// 開いている判断待ちだけを一覧に残す。
    fn put_attention(&mut self, item: AttentionItem) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        if item.status == AttentionStatus::Open {
            upsert(&mut snapshot.attention, item, |a, b| a.id == b.id);
        } else {
            snapshot.attention.retain(|a| a.id != item.id);
        }
    }
}

fn upsert<T>(list: &mut Vec<T>, item: T, same: impl Fn(&T, &T) -> bool) {
    match list.iter_mut().find(|old| same(old, &item)) {
        Some(old) => *old = item,
        None => list.push(item),
    }
}

pub fn describe(error: &ClientError) -> String {
    match error {
        ClientError::Offline(_) => "サービスに届きません".to_owned(),
        ClientError::Api(api) => api.message.clone(),
        ClientError::Decode(detail) => format!("応答を読めません（{detail}）"),
    }
}

/// 作業に紐づくセッションのうち、先に知らせたいもの。
pub fn session_for<'a>(snapshot: &'a StateSnapshot, work: &WorkRef) -> Option<&'a AgentSession> {
    let rank = |state: SessionState| match state {
        SessionState::WaitingPermission | SessionState::WaitingInput => 0,
        SessionState::Working | SessionState::Queued => 1,
        SessionState::Failed => 2,
        SessionState::Interrupted | SessionState::Idle => 3,
        SessionState::Done | SessionState::Unknown => 4,
    };
    snapshot
        .bindings
        .iter()
        .filter(|b| matches!(&b.target, BindingTarget::Work(target) if target == work))
        .filter_map(|b| snapshot.sessions.iter().find(|s| s.id == b.session))
        .min_by_key(|s| rank(s.state))
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionResolved, Rev, TextAnswer};

    use super::*;
    use crate::fake::FakeDeckClient;

    fn at(secs: i64) -> Timestamp {
        Timestamp::parse_rfc3339("2026-12-01T09:30:00Z")
            .map(|t| Timestamp::from_unix_secs(t.unix_secs() + secs).unwrap())
            .unwrap()
    }

    fn snapshot() -> StateSnapshot {
        serde_json::from_str(include_str!("../tests/fixtures/api/state_snapshot.json")).unwrap()
    }

    fn changed() -> Result<ClientResponse, ClientError> {
        Ok(ClientResponse::State(StateFetch::Changed(Box::new(
            snapshot(),
        ))))
    }

    /// 最初の取得に成功した状態。要求は GetState と Subscribe の2つ。
    fn loaded() -> (Model, FakeDeckClient) {
        let mut client = FakeDeckClient::default();
        client.responses.push_back(changed());
        let mut model = Model::default();
        model.update(&mut client, at(0));
        model.update(&mut client, at(0));
        (model, client)
    }

    #[test]
    fn first_fetch_then_subscribe_from_rev() {
        let (model, client) = loaded();
        assert!(!model.is_fetching());
        assert!(matches!(
            client.sent[1].1,
            ClientRequest::Subscribe { since: Rev(1204) }
        ));
    }

    #[test]
    fn offline_keeps_previous_snapshot_and_fetch_time() {
        let (mut model, mut client) = loaded();
        client
            .responses
            .push_back(Err(ClientError::Offline("切断".into())));
        model.update(&mut client, at(REFRESH_SECS));
        assert!(matches!(
            client.sent[2].1,
            ClientRequest::GetState {
                if_none_match: Some(Rev(1204))
            }
        ));
        model.update(&mut client, at(REFRESH_SECS));
        assert!(model.is_offline());
        assert!(model.snapshot.is_some());
        assert!(matches!(
            model.connection,
            Some(ConnectionState::Offline { last_fetched_at: Some(t), .. }) if t == at(0)
        ));
    }

    #[test]
    fn not_modified_keeps_the_state_fresh() {
        let (mut model, mut client) = loaded();
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::NotModified)));
        model.update(&mut client, at(1000));
        model.update(&mut client, at(1000));
        assert_eq!(model.snapshot.unwrap().generated_at, at(1000));
    }

    #[test]
    fn does_not_send_a_second_fetch_while_one_is_pending() {
        let mut client = FakeDeckClient::default();
        let mut model = Model::default();
        model.update(&mut client, at(0));
        model.update(&mut client, at(REFRESH_SECS * 3));
        assert_eq!(client.sent.len(), 1);
        assert!(model.is_fetching());
    }

    #[test]
    fn events_update_the_snapshot_and_old_ones_are_ignored() {
        let (mut model, mut client) = loaded();
        let subscription = client.sent[1].0;
        let id = snapshot().attention[0].id.clone();
        let resolved = |rev| {
            Ok(ClientResponse::Event(Box::new(EventEnvelope {
                rev: Rev(rev),
                at: at(10),
                event: DeckEvent::AttentionResolved(AttentionResolved {
                    id: id.clone(),
                    status: AttentionStatus::Answered,
                    answer: None,
                    resolved_at: at(10),
                    resolution: None,
                }),
            })))
        };
        client.push(subscription, resolved(1204));
        model.update(&mut client, at(10));
        assert_eq!(model.snapshot.as_ref().unwrap().attention.len(), 1);
        client.push(subscription, resolved(1205));
        model.update(&mut client, at(11));
        let state = model.snapshot.as_ref().unwrap();
        assert!(state.attention.is_empty());
        assert_eq!(state.rev, Rev(1205));
    }

    #[test]
    fn a_snapshot_older_than_an_event_does_not_undo_it() {
        let (mut model, mut client) = loaded();
        let subscription = client.sent[1].0;
        let id = snapshot().attention[0].id.clone();
        // 取得を送り、応答より先に版が1つ新しい出来事が届く。
        model.update(&mut client, at(REFRESH_SECS));
        let fetch = client.sent.last().unwrap().0;
        client.push(
            subscription,
            Ok(ClientResponse::Event(Box::new(EventEnvelope {
                rev: Rev(1205),
                at: at(31),
                event: DeckEvent::AttentionResolved(AttentionResolved {
                    id,
                    status: AttentionStatus::Answered,
                    answer: None,
                    resolved_at: at(31),
                    resolution: None,
                }),
            }))),
        );
        client.push(fetch, changed());
        model.update(&mut client, at(31));
        let state = model.snapshot.unwrap();
        assert!(state.attention.is_empty());
        assert_eq!(state.rev, Rev(1205));
    }

    #[test]
    fn conflict_refetches_without_etag() {
        let (mut model, mut client) = loaded();
        let id = snapshot().attention[0].id.clone();
        client
            .responses
            .push_back(Err(ClientError::Api(deck_api::ApiError {
                hint: None,
                kind: ApiErrorKind::Conflict,
                message: "閉じています".into(),
                approval_kind: None,
            })));
        model.answer(
            &mut client,
            &id,
            AttentionAnswer::Text(TextAnswer { text: "a".into() }),
            || IdempotencyKey("k".into()),
        );
        model.update(&mut client, at(1));
        assert!(matches!(
            client.sent.last().unwrap().1,
            ClientRequest::GetState {
                if_none_match: None
            }
        ));
    }

    #[test]
    fn offline_retries_sooner() {
        let (mut model, mut client) = loaded();
        let subscription = client.sent[1].0;
        client.push(subscription, Err(ClientError::Offline("切断".into())));
        model.update(&mut client, at(1));
        assert!(model.is_offline());
        let sent = client.sent.len();
        model.update(&mut client, at(OFFLINE_REFRESH_SECS));
        assert_eq!(client.sent.len(), sent + 1);
    }

    #[test]
    fn source_events_replace_the_status() {
        let (mut model, mut client) = loaded();
        let subscription = client.sent[1].0;
        let event: EventEnvelope = serde_json::from_str(include_str!(
            "../tests/fixtures/api/event_source_updated.json"
        ))
        .unwrap();
        let event = EventEnvelope {
            rev: Rev(1205),
            ..event
        };
        let DeckEvent::SourceUpdated(status) = event.event.clone() else {
            panic!("見本が SourceUpdated でない");
        };
        let count = snapshot().sources.len();
        client.push(subscription, Ok(ClientResponse::Event(Box::new(event))));
        model.update(&mut client, at(1));
        let sources = model.snapshot.unwrap().sources;
        assert_eq!(sources.len(), count);
        assert!(sources.contains(&status));
    }

    #[test]
    fn gap_refetches_without_etag_and_ended_stream_resubscribes() {
        let (mut model, mut client) = loaded();
        let subscription = client.sent[1].0;
        let gap = EventEnvelope {
            rev: Rev(1300),
            at: at(1),
            event: DeckEvent::Gap(deck_api::Gap {
                since: Rev(1204),
                reason: "古い".into(),
            }),
        };
        client.responses.push_back(changed());
        client.push(subscription, Ok(ClientResponse::Event(Box::new(gap))));
        model.update(&mut client, at(1));
        assert!(matches!(
            client.sent[2].1,
            ClientRequest::GetState {
                if_none_match: None
            }
        ));
        client.push(subscription, Err(ClientError::Decode("終了".into())));
        model.update(&mut client, at(2));
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::NotModified)));
        model.update(&mut client, at(2 + REFRESH_SECS));
        model.update(&mut client, at(2 + REFRESH_SECS));
        assert!(matches!(
            client.sent.last().unwrap().1,
            ClientRequest::Subscribe { .. }
        ));
    }

    #[test]
    fn retrying_the_same_answer_reuses_the_key() {
        let (mut model, mut client) = loaded();
        let id = snapshot().attention[0].id.clone();
        let answer = |text: &str| AttentionAnswer::Text(TextAnswer { text: text.into() });
        let mut keys = ["k1", "k2", "k3"].into_iter();
        let mut next = || IdempotencyKey(keys.next().unwrap().into());
        let mut send = |model: &mut Model, client: &mut FakeDeckClient, text: &str| {
            client
                .responses
                .push_back(Err(ClientError::Offline("切断".into())));
            model.answer(client, &id, answer(text), &mut next);
            // 送信中の二度押しは送らない。
            model.answer(client, &id, answer(text), || unreachable!());
            model.update(client, at(1));
            match &client.sent.last().unwrap().1 {
                ClientRequest::AnswerAttention { request, .. } => request.idempotency_key.0.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(send(&mut model, &mut client, "a"), "k1");
        assert_eq!(send(&mut model, &mut client, "a"), "k1");
        assert_eq!(send(&mut model, &mut client, "b"), "k2");
        assert_eq!(
            model.answers[&id].error.as_deref(),
            Some("サービスに届きません")
        );
    }

    #[test]
    fn accepted_answer_closes_the_item() {
        let (mut model, mut client) = loaded();
        let mut item = snapshot().attention[0].clone();
        item.status = AttentionStatus::Answered;
        let id = item.id.clone();
        client
            .responses
            .push_back(Ok(ClientResponse::AttentionAnswered(Box::new(item))));
        model.answer(
            &mut client,
            &id,
            AttentionAnswer::Text(TextAnswer { text: "a".into() }),
            || IdempotencyKey("k".into()),
        );
        model.update(&mut client, at(1));
        assert!(model.snapshot.unwrap().attention.is_empty());
        assert!(model.answers.is_empty());
        assert!(model.last_answered.is_some());
    }

    #[test]
    fn work_detail_is_kept_when_a_reload_fails() {
        let (mut model, mut client) = loaded();
        let detail: WorkDetail =
            serde_json::from_str(include_str!("../tests/fixtures/api/work_detail.json")).unwrap();
        let work = detail.summary.work.clone();
        client
            .responses
            .push_back(Ok(ClientResponse::WorkDetail(Box::new(detail))));
        model.open_work(&mut client, &work);
        model.update(&mut client, at(1));
        client
            .responses
            .push_back(Err(ClientError::Offline("切断".into())));
        model.open_work(&mut client, &work);
        model.update(&mut client, at(2));
        let slot = &model.details[&work];
        assert!(slot.data.is_some());
        assert!(slot.error.is_some());
    }

    #[test]
    fn icons_are_fetched_once_and_retried_only_after_being_unreachable() {
        let (mut model, mut client) = loaded();
        let sent = client.sent.len();
        client
            .responses
            .push_back(Err(ClientError::Offline("切断".into())));
        model.load_icon(&mut client, ProjectId("p".into()), "v1".into());
        model.load_icon(&mut client, ProjectId("p".into()), "v1".into());
        assert_eq!(client.sent.len(), sent + 1);
        model.update(&mut client, at(1));
        // 状態の取得に成功するまでは取り直さない。
        model.load_icon(&mut client, ProjectId("p".into()), "v1".into());
        assert_eq!(client.sent.len(), sent + 1);
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::NotModified)));
        model.update(&mut client, at(REFRESH_SECS));
        model.update(&mut client, at(REFRESH_SECS));
        client
            .responses
            .push_back(Ok(ClientResponse::ProjectIcon(vec![1, 2])));
        model.load_icon(&mut client, ProjectId("p".into()), "v1".into());
        model.update(&mut client, at(REFRESH_SECS));
        assert_eq!(model.icons["v1"].data, Some(vec![1, 2]));
    }

    #[test]
    fn session_for_follows_the_binding() {
        let state = snapshot();
        let work = state.works[0].work.clone();
        let session = session_for(&state, &work).unwrap();
        assert_eq!(session.state, SessionState::WaitingPermission);
    }
}
