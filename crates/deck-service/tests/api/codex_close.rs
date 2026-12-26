//! 利用者が画面から、Codex の会話を終わらせる（#90）。

use deck_store::MessageQueue;

use crate::codex_approvals::ALL;
use crate::codex_start::{Deck, Disk, assert_reclaiming, idle_codex};
use crate::common::*;
use crate::send_queue::marks::put;

/// 画面の「終わらせる」と同じ要求。
async fn close(d: &Deck, id: &SessionId) -> Response {
    let request = Request::post(format!("/v2/sessions/{id}/close"));
    d.h.raw(request.body(Body::empty()).unwrap()).await
}

/// 終わらせると、次の Codex を始められる。前のものが消えるまでは、待てばよいと断る。
#[tokio::test]
async fn the_next_codex_starts_after_the_first_is_closed() {
    let disk = Disk::new("close-next");
    let d = disk.open();
    let (first, world) = d.codex("k1").await;
    world.descendants_alive.store(true, Ordering::SeqCst);
    close(&d, &first).await;
    d.until(&first, SessionState::Interrupted).await;
    assert_reclaiming(d.start(idle_codex("k2")));
    world.descendants_alive.store(false, Ordering::SeqCst);
    d.until_free(&disk, &first);
    assert_eq!(d.session(&first).await.state, SessionState::Done);

    let (second, _) = d.codex("k2").await;
    assert_ne!(second, first);
    assert_eq!(d.codex_starts(), 2);
}

/// 手が空いていない時に終わらせても、確認は閉じ、渡していない文は渡らない。利用者の文は残る。もう一度頼んでも、変わらない。
#[tokio::test]
async fn a_codex_can_be_closed_with_work_in_hand() {
    for case in ["ターンの途中", "確認", "渡していない発言"] {
        let disk = Disk::new("close-busy");
        let d = disk.open();
        let (id, world) = d.working().await;
        let mut left = Vec::new();
        match case {
            "確認" => {
                world.ask(1, "ls", &ALL);
                assert_eq!(d.cards().await.len(), 1);
            }
            "渡していない発言" => {
                d.h.service.send_message(&id, say("u", "u"), true).unwrap();
                put(&mut disk.store(), &id, MessageQueue::Bot, "b");
                assert_eq!(d.rows(&id).len(), 2);
                left.push(("u".to_owned(), None));
            }
            _ => {}
        }
        world.descendants_alive.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            assert_eq!(close(&d, &id).await.status(), StatusCode::OK, "{case}");
        }
        // 終わる途中になったことは、少し遅れて見えることがある。
        d.until(&id, SessionState::Interrupted).await;
        assert!(d.cards().await.is_empty(), "{case}");
        world.descendants_alive.store(false, Ordering::SeqCst);
        d.until_free(&disk, &id);
        let ended = d.session(&id).await;
        assert_eq!(ended.state, SessionState::Done, "{case}");

        let again: SessionResponse = read(close(&d, &id).await).await;
        assert_eq!(again.session.state, SessionState::Done, "{case}");
        d.h.service.tick_coordinators();
        d.idle_for_minutes();
        assert_eq!(world.turns(), ["a"], "{case}");
        assert_eq!(d.rows(&id), left, "{case}");
        assert_eq!(d.session(&id).await.state, ended.state, "{case}");
    }
}
