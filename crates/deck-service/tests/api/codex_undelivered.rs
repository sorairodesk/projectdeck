//! Codex の会話に渡らなかった bot の発言を、bot に知らせて片付ける（`service/codex_undelivered.rs`、#90）。

use deck_store::{MarkState, MessageQueue, MessageRef};

use crate::codex_messages::as_codex;
use crate::common::*;
use crate::dot::{dot_harness, set_up_dot};
use crate::executor_guards::Place;
use crate::limit_move::{in_state, told};
use crate::limit_update::{CI_FAILED, show_ci};
use crate::project_registry::removal::register_p_as;
use crate::send_queue::marks::{mark, put};

const DOT: &str = "project-p";
const HEAD: &str = "- b の文";
const UNSENT: &str = "渡さずに取り消しました";
const LOST: &str = "届いたか分かりません";
const NOT_AGAIN: &str = "PR の知らせは、もう一度は出ません";

/// 知らせる bot の、いる・いない。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Bot {
    Here,
    Nowhere,
    Removed,
}

/// 企画 `p` の作業をしている、動いている Codex の会話と、並んでいる利用者と bot の発言。
async fn deck(place: &Place, bot: Bot) -> (Harness, SessionId, MessageRef) {
    let h = match bot {
        Bot::Nowhere => {
            let h = harness_built(place.store(), None, true, None);
            h.service.poll_works().unwrap();
            h
        }
        _ => dot_harness(place.store()).await.0,
    };
    if bot == Bot::Removed {
        register_p_as(&h, place.0.path(), Some("2026-12-23T07:00:00Z"));
    }
    // 偽の実行環境は、開き直すと番号を1から振り直す。重ならない ID にする。
    let id = SessionId("codex-1".into());
    let on_work = BindingTarget::Work(work_ref(1));
    h.emit(vec![
        as_codex(&id, SessionState::Working),
        DeckEvent::BindingAdded(WorkBinding {
            target: on_work,
            session: id.clone(),
        }),
    ]);
    put(&mut place.store(), &id, MessageQueue::User, "u");
    let row = put(&mut place.store(), &id, MessageQueue::Bot, "b");
    (h, id, row)
}

/// 定期の処理が何回か回る。
fn rounds(h: &Harness) {
    for _ in 0..4 {
        h.advance(10);
        h.service.tick_coordinators();
        h.service.pump_runtime();
    }
}

async fn rows(h: &Harness, id: &SessionId) -> Vec<String> {
    let list = h.queue(&queue_paths::session(id)).await;
    list.messages.into_iter().map(|m| m.id.0).collect()
}

/// `text` のある、bot への知らせの数。まだ渡していないものも数える。
async fn notices(h: &Harness, text: &str) -> usize {
    let waiting = h.coordinator_queue(DOT).await;
    told(h, text) + waiting.iter().filter(|row| row.contains(text)).count()
}

/// 終わった会話と、前の実行のものになった会話では、bot の行を、bot に1回知らせて消す。知らせる bot がいなければ、届いたか
/// 分からない行だけを残す。返事を待っている行と、利用者の行には触らない。
#[tokio::test]
async fn what_an_ended_codex_never_got_is_told_once() {
    use MarkState::{Rejected, Sending, Unknown};
    for state in [None, Some(Rejected), Some(Unknown), Some(Sending)] {
        for bot in [Bot::Here, Bot::Nowhere, Bot::Removed] {
            for end in [SessionState::Done, SessionState::Unknown] {
                let what = format!("{state:?} {bot:?} {end:?}");
                let place = Place::new();
                let (h, id, row) = deck(&place, bot).await;
                if let Some(state) = state {
                    mark(&place, &row, "g", state);
                }
                rounds(&h);
                assert_eq!(rows(&h, &id).await, ["u", "b"], "動いている間: {what}");
                h.emit(vec![as_codex(&id, end)]);
                rounds(&h);
                let stays = state == Some(Sending) || (state == Some(Unknown) && bot != Bot::Here);
                let left: &[&str] = if stays { &["u", "b"] } else { &["u"] };
                assert_eq!(rows(&h, &id).await, left, "{what}");
                if bot == Bot::Nowhere {
                    continue;
                }
                let tells = bot == Bot::Here && state != Some(Sending);
                let lost = state == Some(Unknown);
                for (text, expected) in [
                    (HEAD, tells),
                    (UNSENT, tells && !lost),
                    (LOST, lost && tells),
                    ("終わりました", tells && end == SessionState::Done),
                    (
                        "まだ確かめられません",
                        tells && end == SessionState::Unknown,
                    ),
                ] {
                    assert_eq!(
                        notices(&h, text).await,
                        usize::from(expected),
                        "{text}: {what}"
                    );
                }
            }
        }
    }
}

/// 知らせを保存できないか、行を消せなければ、どちらもしない。書けるようになると、1回だけ知らせて消す。
#[tokio::test]
async fn a_failed_write_loses_nothing_and_repeats_nothing() {
    for on in ["INSERT", "DELETE"] {
        for reopens in [false, true] {
            let what = format!("{on} {reopens}");
            let place = Place::new();
            let (mut h, id, _) = deck(&place, Bot::Here).await;
            let row = if on == "INSERT" {
                "NEW.id <> 'b'"
            } else {
                "OLD.id = 'b'"
            };
            place.raw(&format!(
                "CREATE TRIGGER broken BEFORE {on} ON bot_outbox WHEN {row}
                 BEGIN SELECT RAISE(ABORT, '試験'); END"
            ));
            h.emit(vec![as_codex(&id, SessionState::Done)]);
            rounds(&h);
            assert_eq!(rows(&h, &id).await, ["u", "b"], "{what}");
            assert_eq!(notices(&h, HEAD).await, 0, "{what}");
            place.raw("DROP TRIGGER broken");
            if reopens {
                h.service.shutdown();
                drop(h);
                h = harness_built(place.store(), None, true, None);
                // 知らせる bot を開くまでは触らない。
                assert_eq!(rows(&h, &id).await, ["u", "b"], "{what}");
            }
            rounds(&h);
            assert_eq!(rows(&h, &id).await, ["u"], "{what}");
            assert_eq!(notices(&h, HEAD).await, 1, "{what}");
        }
    }
}

/// 渡している途中か、並んでいる途中で版が替わっても、次の版が、届いたか分からないものを分けて1通で知らせる。PR の知らせも、
/// 覚えが古くて出し直されないときに消えないように、同じく知らせる。
#[tokio::test]
async fn the_next_version_tells_what_was_left() {
    let place = Place::new();
    let (h, id, row) = deck(&place, Bot::Here).await;
    let notice = "［Deck からの PR の知らせ］PR #7";
    put(&mut place.store(), &id, MessageQueue::Bot, notice);
    mark(&place, &row, "g", MarkState::Sending);
    h.service.shutdown();
    drop(h);
    let h = harness_built(place.store(), None, true, None);
    assert_eq!(rows(&h, &id).await, ["u", "b", notice]);
    rounds(&h);
    assert_eq!(rows(&h, &id).await, ["u"]);
    let sent = h.launched().into_iter().filter_map(|spec| spec.prompt);
    let sent: Vec<String> = sent
        .chain(h.sent().into_iter().map(|(_, text)| text))
        .collect();
    let [text] = &sent[..] else {
        panic!("{sent:?}")
    };
    let (unsent, lost) = text.split_once(LOST).unwrap();
    let of_pr = format!("- {notice} の文");
    assert!(unsent.contains(UNSENT) && unsent.contains(&of_pr), "{text}");
    assert!(lost.contains(HEAD) && lost.contains(NOT_AGAIN), "{text}");
}

/// 版の切り替えの準備中に落ちた CI は、終わる Codex には渡さない。次の版が、ほかに書いている会話か bot に、1回だけ知らせる。
#[tokio::test]
async fn a_notice_held_by_a_drain_is_told_by_the_next_version() {
    for with_other in [false, true] {
        let place = Place::new();
        let h = harness_in_data_dir(place.0.path());
        let _ = set_up_dot(&h, "1").await;
        let id = SessionId("codex-1".into());
        let on_work = |id: &SessionId| {
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Work(work_ref(1)),
                session: id.clone(),
            })
        };
        h.emit(vec![as_codex(&id, SessionState::Working), on_work(&id)]);
        show_ci(&h, "aaaaaaa111", CiState::Pending);
        h.service.start_drain(600, false).unwrap();
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        assert!(rows(&h, &id).await.is_empty());
        h.service.shutdown();
        drop(h);

        let h = harness_in_data_dir(place.0.path());
        let _ = set_up_dot(&h, "2").await;
        let other = with_other.then(|| SessionId("other".into()));
        if let Some(other) = &other {
            h.emit(vec![in_state(other, SessionState::Working), on_work(other)]);
        }
        // 偽の GitHub は、起動し直すと PR を忘れる。
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        for _ in 0..2 {
            rounds(&h);
            h.service.advance_merge_queue().unwrap();
        }
        assert!(rows(&h, &id).await.is_empty());
        assert_eq!(notices(&h, CI_FAILED).await, usize::from(!with_other));
        if let Some(other) = &other {
            let queued = h.session_queue(other).await;
            let told = queued.iter().filter(|text| text.contains(CI_FAILED));
            assert_eq!(told.count(), 1, "{queued:?}");
        }
    }
}

/// 終わった Codex に並んでいた PR の知らせは、bot がいれば bot に、いなければ、ほかに書いている会話に渡る。
#[tokio::test]
async fn a_pr_notice_left_on_a_codex_reaches_someone() {
    for bot in [Bot::Here, Bot::Nowhere] {
        let place = Place::new();
        let (h, id, _) = deck(&place, bot).await;
        show_ci(&h, "aaaaaaa111", CiState::Pending);
        show_ci(&h, "bbbbbbb222", CiState::Failed);
        assert_eq!(rows(&h, &id).await.len(), 3, "{bot:?}");
        let request = StartSessionRequest {
            target: BindingTarget::Work(work_ref(1)),
            ..start_request(SessionRole::Work, "other")
        };
        let other: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
        let other = other.session.id;
        h.emit(vec![
            as_codex(&id, SessionState::Done),
            in_state(&other, SessionState::Idle),
        ]);
        for _ in 0..3 {
            rounds(&h);
            h.service.advance_merge_queue().unwrap();
        }
        assert_eq!(rows(&h, &id).await, ["u"], "{bot:?}");
        let sent = h.sent_to(&other);
        let sent = sent.iter().filter(|text| text.contains(CI_FAILED)).count();
        assert_eq!(sent, usize::from(bot == Bot::Nowhere), "{bot:?}");
        if bot == Bot::Here {
            assert_eq!(notices(&h, NOT_AGAIN).await, 1);
        }
    }
}
