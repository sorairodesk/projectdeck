//! 渡そうとした発言の印（#90）を、サービスがどう扱うか。印は、保存先に直に入れる。渡して付けるのは `codex_send.rs`。

use std::panic::{AssertUnwindSafe, catch_unwind};

use deck_agent::{ProcessState, TreeState};
use deck_store::{
    Attempt, BotOutboxStore, MarkState, MessageEnd, MessageMark, MessageQueue, MessageRef,
    MessageStore, NewBotMessage, QueueTarget, QueuedRecord, SendQueueStore,
};

use crate::bot_boots::{host, host_as};
use crate::codex_messages::as_codex;
use crate::common::*;
use crate::executor_guards::{Place, seeing};

const REFUSED: &str = "相手が断った文";
const LOST: &str = "executor_gone";
const MARKS: [MarkState; 3] = [MarkState::Sending, MarkState::Rejected, MarkState::Unknown];

/// `message` を世代 `generation` に渡そうとして、`state` になったことにする。
pub(crate) fn mark(place: &Place, message: &MessageRef, generation: &str, state: MarkState) {
    mark_in(&mut place.store(), message, generation, state);
}

pub(crate) fn mark_in(
    store: &mut impl MessageStore,
    message: &MessageRef,
    generation: &str,
    state: MarkState,
) {
    let attempt = Attempt {
        generation: generation.into(),
        attempt: "a1".into(),
    };
    let end = match state {
        MarkState::Sending => None,
        MarkState::Rejected => Some(MessageEnd::Rejected(REFUSED.into())),
        MarkState::Unknown => Some(MessageEnd::Unknown(LOST.into())),
    };
    let started = store.start_message(at(T0), message, &attempt).unwrap();
    assert!(started.is_some(), "{message:?}");
    if let Some(end) = end {
        let written = store.finish_message(at(T0), message, &attempt, &end);
        assert!(written.unwrap());
    }
}

fn marks(place: &Place, id: &SessionId) -> Vec<(MessageRef, MessageMark)> {
    let target = QueueTarget::Session(id.clone());
    place.store().message_marks(&target).unwrap()
}

/// `id` への発言を保存先に足す。
pub(crate) fn put(
    store: &mut (impl SendQueueStore + BotOutboxStore),
    id: &SessionId,
    queue: MessageQueue,
    name: &str,
) -> MessageRef {
    let message = MessageRef {
        queue,
        id: QueuedMessageId(name.into()),
    };
    let (id, target) = (message.id.clone(), QueueTarget::Session(id.clone()));
    let (text, queued_at) = (format!("{name} の文"), at(T0));
    match queue {
        MessageQueue::User => store.put_queued_message(&QueuedRecord {
            id,
            target,
            text,
            queued_at,
        }),
        MessageQueue::Bot => store.put_bot_messages(&[NewBotMessage {
            id,
            target,
            repos: Vec::new(),
            text,
            queued_at,
        }]),
    }
    .unwrap();
    message
}

/// 保存先を直に触れる Deck と、手の空いた Codex の会話。
async fn deck() -> (Place, Harness, SessionId) {
    let place = Place::new();
    let h = harness_in_data_dir(place.0.path());
    h.service.poll_works().unwrap();
    let id = h.start(SessionRole::Work, "start").await.session.id;
    h.emit(vec![as_codex(&id, SessionState::Idle)]);
    (place, h, id)
}

async fn listed(h: &Harness, id: &SessionId) -> Vec<(String, Option<String>, Option<String>)> {
    let list = h.queue(&queue_paths::session(id)).await;
    let messages = list.messages.into_iter();
    messages.map(|m| (m.id.0, m.state, m.reason)).collect()
}

fn shown(id: &str, state: &str, reason: Option<&str>) -> (String, Option<String>, Option<String>) {
    (id.into(), Some(state.into()), reason.map(str::to_owned))
}

async fn resend(h: &Harness, message: &MessageRef, k: &str) -> Response {
    let request = ResendQueuedMessageRequest {
        idempotency_key: key(k),
    };
    h.post(&queue_paths::resend(&message.id), &request).await
}

/// 印のある行にだけ、状態とわけを出す。印のない行は、前の版の応答と同じ。
#[tokio::test]
async fn the_list_shows_what_became_of_a_message() {
    for queue in [MessageQueue::User, MessageQueue::Bot] {
        for state in MARKS {
            let (place, h, id) = deck().await;
            let message = put(&mut place.store(), &id, queue, "m");
            put(&mut place.store(), &id, MessageQueue::Bot, "z");
            mark(&place, &message, "g", state);
            let expected = match state {
                MarkState::Sending => shown("m", "sending", None),
                MarkState::Rejected => shown("m", "rejected", Some(REFUSED)),
                MarkState::Unknown => shown("m", "unknown", Some(LOST)),
            };
            assert_eq!(listed(&h, &id).await[0], expected, "{queue:?}");
            let raw: serde_json::Value = read(h.get(&queue_paths::session(&id)).await).await;
            let plain = raw["messages"][1].as_object().unwrap();
            let fields: Vec<&String> = plain.keys().collect();
            assert_eq!(fields, ["id", "queued_at", "text"]);
        }
    }
}

/// 返事を待っている間は断り、断られた・分からない発言は未送信に戻す。同じ鍵の再送は、あとで付いた印に触らず、行がなくなった
/// あとも前と同じ応答を返す。
#[tokio::test]
async fn a_message_is_sent_again_once_per_request() {
    for queue in [MessageQueue::User, MessageQueue::Bot] {
        let (place, h, id) = deck().await;
        let message = put(&mut place.store(), &id, queue, "m");
        mark(&place, &message, "g", MarkState::Sending);
        error(resend(&h, &message, "k").await, ApiErrorKind::Conflict).await;
        assert_eq!(listed(&h, &id).await, [shown("m", "sending", None)]);
        place.store().lose_messages(at(T0), "g", LOST).unwrap();

        // 断った鍵は残っていない。
        let sent: QueuedMessage = read(resend(&h, &message, "k").await).await;
        assert_eq!(
            (sent.state.as_deref(), sent.text.as_str()),
            (None, "m の文")
        );
        assert!(marks(&place, &id).is_empty());
        for (state, k) in [(MarkState::Rejected, "k2"), (MarkState::Unknown, "k3")] {
            mark(&place, &message, "g", state);
            let again: QueuedMessage = read(resend(&h, &message, "k").await).await;
            assert_eq!(again, sent, "同じ鍵");
            assert_eq!(marks(&place, &id).len(), 1);
            read::<QueuedMessage>(resend(&h, &message, k).await).await;
            assert!(marks(&place, &id).is_empty(), "{state:?}");
        }
        // 印がなくても鍵は残る。
        read::<QueuedMessage>(resend(&h, &message, "plain").await).await;
        mark(&place, &message, "g", MarkState::Unknown);
        read::<QueuedMessage>(resend(&h, &message, "plain").await).await;
        assert_eq!(marks(&place, &id).len(), 1);

        let other = put(&mut place.store(), &id, queue, "other");
        error(resend(&h, &other, "k").await, ApiErrorKind::Conflict).await;
        read::<QueuedMessage>(h.delete(&queue_paths::message(&message.id)).await).await;
        let again: QueuedMessage = read(resend(&h, &message, "k").await).await;
        assert_eq!(again, sent);
        error(resend(&h, &message, "new").await, ApiErrorKind::NotFound).await;
        error(resend(&h, &other, "").await, ApiErrorKind::Invalid).await;
    }
}

/// 渡る前になくなる会話では、印も鍵も変えずに断る。終わったことをまだ取り出していなくても断る。
#[tokio::test]
async fn a_message_to_a_codex_that_is_going_away_is_not_sent_again() {
    for queue in [MessageQueue::User, MessageQueue::Bot] {
        for state in [
            SessionState::Done,
            SessionState::Failed,
            SessionState::Interrupted,
            SessionState::Unknown,
        ] {
            let (place, h, id) = deck().await;
            let message = put(&mut place.store(), &id, queue, "m");
            mark(&place, &message, "g", MarkState::Unknown);
            let before = marks(&place, &id);
            h.runtime.push(as_codex(&id, state));
            let refused = error(resend(&h, &message, "k").await, ApiErrorKind::Conflict).await;
            assert_eq!(refused.hint, Some(ApiErrorHint::NewSession), "{state:?}");
            assert_eq!(marks(&place, &id), before, "{queue:?} {state:?}");
            h.service.tick_coordinators();
            assert_eq!(listed(&h, &id).await, [shown("m", "unknown", Some(LOST))]);
            // 鍵は残っていない。
            h.emit(vec![as_codex(&id, SessionState::Idle)]);
            read::<QueuedMessage>(resend(&h, &message, "k").await).await;
            assert!(marks(&place, &id).is_empty());

            // 断られた発言を書き直しても、印が外れるので同じ。印がなければ、今までどおり書き直せる。
            let edit = UpdateQueuedMessageRequest {
                text: "直した".into(),
            };
            let path = queue_paths::message(&message.id);
            mark(&place, &message, "g", MarkState::Rejected);
            h.runtime.push(as_codex(&id, state));
            let refused = error(h.put(&path, &edit).await, ApiErrorKind::Conflict).await;
            assert_eq!(refused.hint, Some(ApiErrorHint::NewSession), "{state:?}");
            let kept = [shown("m", "rejected", Some(REFUSED))];
            assert_eq!(listed(&h, &id).await, kept, "{queue:?} {state:?}");
            h.emit(vec![as_codex(&id, SessionState::Idle)]);
            read::<QueuedMessage>(resend(&h, &message, "k4").await).await;
            h.emit(vec![as_codex(&id, SessionState::Interrupted)]);
            read::<QueuedMessage>(h.put(&path, &edit).await).await;
        }
    }
}

/// 起動すると、返事を待っていた発言は「届いたか分からない」になり、終わった会話へのものも残る。待機の起動では変えない。
#[tokio::test]
async fn messages_waiting_for_an_answer_are_unknown_after_a_restart() {
    let (place, h, id) = deck().await;
    let ended = h.start(SessionRole::Work, "k2").await.session.id;
    let refused = h.start(SessionRole::Work, "k3").await.session.id;
    let user = put(&mut place.store(), &id, MessageQueue::User, "u");
    mark(&place, &user, "g", MarkState::Sending);
    let bot = put(&mut place.store(), &ended, MessageQueue::Bot, "b");
    mark(&place, &bot, "g", MarkState::Sending);
    let told = put(&mut place.store(), &refused, MessageQueue::User, "r");
    mark(&place, &told, "g", MarkState::Rejected);
    h.emit(vec![
        as_codex(&ended, SessionState::Done),
        as_codex(&refused, SessionState::Idle),
    ]);
    drop(h);

    let here = host("b1", deck_agent::ExecMode::Ready, "/a.service", 10);
    let (h, _port) = place.start_as(&here, true);
    assert_eq!(listed(&h, &id).await, [shown("u", "sending", None)]);
    assert_eq!(listed(&h, &ended).await, [shown("b", "sending", None)]);
    drop(h);

    // 整理を保存できなければ、起動しない。
    place.raw(
        "CREATE TRIGGER broken BEFORE UPDATE ON send_queue_marks
         BEGIN SELECT RAISE(ABORT, '試験'); END",
    );
    let start = || catch_unwind(AssertUnwindSafe(|| harness_in_data_dir(place.0.path())));
    assert!(start().is_err());
    place.raw("DROP TRIGGER broken");

    let h = start().unwrap_or_else(|_| panic!("起動しない"));
    let lost = |name| {
        [shown(
            name,
            "unknown",
            Some(queued_reasons::SERVICE_STOPPED),
        )]
    };
    assert_eq!(listed(&h, &id).await, lost("u"));
    assert_eq!(listed(&h, &ended).await, lost("b"));
    let rejected = [shown("r", "rejected", Some(REFUSED))];
    assert_eq!(listed(&h, &refused).await, rejected);
}

/// 前の Codex が消えたと分かるときは、「サービスが止まった」より詳しいわけが残る。
#[tokio::test]
async fn the_known_reason_is_kept_at_the_start() {
    let on = |tree| seeing(ProcessState::Ended, tree);
    let ready = deck_agent::ExecMode::Ready;
    let elsewhere = host_as("host-2", "cgroup:[1]", "b2", ready, "/a.service", 20);
    for (now, why) in [
        (on(TreeState::Gone), queued_reasons::EXECUTOR_GONE),
        (elsewhere, queued_reasons::EXECUTOR_ELSEWHERE),
        (on(TreeState::Populated), queued_reasons::SERVICE_STOPPED),
    ] {
        let place = Place::new();
        place.crash_with("c", "/tmp/ws-work");
        let id = SessionId("c".into());
        let message = put(&mut place.store(), &id, MessageQueue::Bot, "b");
        mark(&place, &message, "g-c", MarkState::Sending);
        let (h, _port) = place.start(&now);
        let list = listed(&h, &id).await;
        assert_eq!(list, [shown("b", "unknown", Some(why))]);
    }
}
