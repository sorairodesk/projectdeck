//! Codex の取り込み待ち（#90）。写しを扱う部品は [`crate::codex_start::Copies`] の偽物。

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use deck_service::codex_workshop::{CodexWorkshop, End, Outcome};

use crate::codex_start::{Deck, Disk, on_codex};
use crate::common::*;
use crate::dot::set_up_dot;
use crate::start_queue::{track_id, wait_after_done};

const WEEK: i64 = 7 * 24 * 60 * 60;

/// Codex が終わって、守りが解けたところまで進める。
async fn ended(disk: &Disk, d: &Deck) -> SessionId {
    let (id, world) = d.codex("k").await;
    world.crash();
    d.until_free(disk, &id);
    id
}

/// bot の道具での開始が、取り込み待ちで断られるか。
async fn bot_refused(d: &Deck, app: &Router) -> bool {
    let asked = d.bot_asks(app, serde_json::json!({})).await;
    asked.is_err_and(|text| text.contains("取り込み待ち"))
}

fn waits(d: &Deck) -> bool {
    let target = on_codex("k").target;
    d.h.service.codex_import_waits(&target).unwrap()
}

fn end_of(d: &Deck, id: &SessionId) -> End {
    d.copies.end(id).unwrap()
}

#[tokio::test]
async fn the_bot_waits_until_the_changes_are_dropped_but_the_user_does_not() {
    let disk = Disk::new("wait-bot");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    d.copies.changes.store(2, Ordering::SeqCst);
    let id = ended(&disk, &d).await;

    // 調べる前から、待たせる。終わったときは、何も書かない。
    assert!(waits(&d) && bot_refused(&d, &app).await);
    assert_eq!(end_of(&d, &id).waiting, None);
    d.h.service.settle_codex_waits();
    assert_eq!(end_of(&d, &id).waiting.unwrap().changes, Some(2));
    assert!(bot_refused(&d, &app).await);
    assert_eq!(d.claude_starts(), 0);

    d.h.service.drop_codex_changes(&id).unwrap();
    assert_eq!(end_of(&d, &id).outcome.unwrap().0, Outcome::Discarded);
    assert!(!waits(&d));
    d.bot_asks(&app, serde_json::json!({})).await.unwrap();
    assert_eq!(d.claude_starts(), 1);
    assert!(d.h.service.drop_codex_changes(&id).is_err());
}

#[tokio::test]
async fn a_start_by_the_user_is_not_held() {
    let disk = Disk::new("wait-user");
    let d = disk.open();
    d.copies.changes.store(1, Ordering::SeqCst);
    ended(&disk, &d).await;
    let mut request = on_codex("claude");
    request.provider = None;
    d.start(request).unwrap();
    assert!(waits(&d));
}

#[tokio::test]
async fn no_change_is_not_waited_for() {
    let disk = Disk::new("wait-none");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    let id = ended(&disk, &d).await;
    d.h.service.settle_codex_waits();
    assert_eq!(end_of(&d, &id).outcome.unwrap().0, Outcome::Unchanged);
    assert!(!waits(&d) && !bot_refused(&d, &app).await);
}

#[tokio::test]
async fn an_automatic_start_is_not_made_while_waiting() {
    let disk = Disk::new("wait-auto");
    let d = disk.open();
    d.copies.changes.store(1, Ordering::SeqCst);
    let id = ended(&disk, &d).await;
    adopt(&d.h, &track_id(&d.h, 1).await, "adopt").await;
    wait_after_done(&d.h, 1).await;
    for _ in 0..3 {
        d.h.advance(60);
        d.h.service.start_ready_tracks().unwrap();
    }
    assert_eq!(d.claude_starts(), 0);

    d.h.service.drop_codex_changes(&id).unwrap();
    d.h.service.start_ready_tracks().unwrap();
    assert_eq!(d.claude_starts(), 1);
    assert!(card_of(&d.h.state().await, 1).track.auto_start.is_some());
}

#[tokio::test]
async fn the_wait_ends_after_a_week_and_is_told_once() {
    let disk = Disk::new("wait-week");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    d.copies.changes.store(1, Ordering::SeqCst);
    let id = ended(&disk, &d).await;
    d.h.service.settle_codex_waits();
    d.h.advance(WEEK - 60);
    d.h.service.settle_codex_waits();
    assert!(waits(&d));

    d.h.advance(120);
    d.h.service.settle_codex_waits();
    d.h.service.settle_codex_waits();
    assert_eq!(end_of(&d, &id).outcome.unwrap().0, Outcome::Expired);
    assert!(!waits(&d) && !bot_refused(&d, &app).await);
    let told = d.h.state().await.attention.into_iter();
    let told = told.filter(|item| item.id.0.starts_with("codex-import-expired:"));
    assert_eq!(told.count(), 1);
    assert!(d.h.service.codex_changes(&id).is_err());
}

#[tokio::test]
async fn a_restart_while_looking_keeps_the_wait() {
    let disk = Disk::new("wait-restart");
    let d = disk.open();
    d.copies.unlookable.store(true, Ordering::SeqCst);
    let id = ended(&disk, &d).await;
    d.h.service.settle_codex_waits();
    let since = end_of(&d, &id).waiting.unwrap().since;
    *disk.reuse.lock().unwrap() = Some(d.copies.clone());
    drop(d);

    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    assert!(waits(&d) && bot_refused(&d, &app).await);
    assert_eq!(end_of(&d, &id).waiting.unwrap().since, since);
    d.copies.unlookable.store(false, Ordering::SeqCst);
    d.h.service.settle_codex_waits();
    assert_eq!(end_of(&d, &id).outcome.unwrap().0, Outcome::Unchanged);
}

/// 守りを解いた後、`end.json` を書く前に落ちたもの。
#[tokio::test]
async fn an_end_that_was_not_recorded_is_picked_up_at_the_next_start() {
    let disk = Disk::new("wait-lost");
    let d = disk.open();
    let id = ended(&disk, &d).await;
    assert_eq!(end_of(&d, &id), End::default());
    *disk.reuse.lock().unwrap() = Some(d.copies.clone());
    drop(d);

    let d = disk.open();
    assert!(waits(&d));
    assert!(end_of(&d, &id).waiting.is_some());
}

/// 閉じる途中の Codex には、まだ印がない。写しは作業フォルダと別なので、守りには当たらない。
#[tokio::test]
async fn the_bot_waits_for_a_closing_codex() {
    let mut disk = Disk::new("wait-closing");
    disk.grace = Duration::from_secs(30);
    let d = disk.open();
    let apart = tempfile::tempdir().unwrap();
    d.copies.set_apart(apart.path());
    let app = set_up_dot(&d.h, "").await;
    let (id, world) = d.codex("k").await;
    world.stuck.store(true, Ordering::SeqCst);
    let _ = d.h.service.close_session(&id);
    assert!(waits(&d) && bot_refused(&d, &app).await);
    assert_eq!(d.claude_starts(), 0);
    // 利用者が始めるのは止めない。
    let mut request = on_codex("claude");
    request.provider = None;
    d.start(request).unwrap();
}

/// 再起動の後、前の Codex が残っているか分からない間。
#[tokio::test]
async fn the_bot_waits_for_a_codex_that_may_be_left_from_the_last_run() {
    let disk = Disk::new("wait-unknown");
    let d = disk.open();
    let apart = tempfile::tempdir().unwrap();
    d.copies.set_apart(apart.path());
    let (id, world) = d.codex("k").await;
    world.descendants_alive.store(true, Ordering::SeqCst);
    *disk.reuse.lock().unwrap() = Some(d.copies.clone());
    d.h.service.shutdown();
    drop(d);

    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    assert_eq!(d.session(&id).await.state, SessionState::Unknown);
    // 期限も捨てる操作もないので、取り込み待ちとは言わずに断る。
    let refused = d.bot_asks(&app, serde_json::json!({})).await.unwrap_err();
    assert!(waits(&d) && refused.contains("前の Codex"), "{refused}");
    assert!(!refused.contains("取り込み待ち"), "{refused}");
    assert_eq!(d.claude_starts(), 0);
}

/// 手の空いた Claude の後で始めた Codex が取り込み待ちの間は、その Claude の再開も、始め直しも勧めない。
#[tokio::test]
async fn an_idle_claude_before_the_waiting_codex_is_not_offered_to_be_resumed() {
    let disk = Disk::new("wait-idle-claude");
    let d = disk.open();
    let _app = set_up_dot(&d.h, "").await;
    let mut request = on_codex("claude");
    request.provider = None;
    let claude = d.start(request).unwrap().id;
    // 手の空いた会話を利用者に知らせるのは、作業中の列の Track だけ（Todo のままだと、待ちがなくても 0 件）。
    let change = UpdateTrackRequest {
        column: Some(Column::InProgress),
        ..track_change("wip")
    };
    let path = format!("/v2/tracks/{}", track_id(&d.h, 1).await);
    read::<Track>(d.h.post(&path, &change).await).await;
    d.claude.finish_turn(0);
    d.until(&claude, SessionState::Idle).await;
    d.h.advance(60);
    d.copies.changes.store(1, Ordering::SeqCst);
    let id = ended(&disk, &d).await;
    d.h.service.settle_codex_waits();

    // 利用者宛ての止まりの知らせのうち、この Claude を指すもの。
    let told_of_claude = async || {
        for _ in 0..30 {
            d.h.service.watch_stalls().unwrap();
            d.h.advance(300);
        }
        let items = d.h.state().await.attention.into_iter();
        let items = items.filter(|item| item.id.0.starts_with("stall:"));
        items
            .filter(|item| item.session.as_ref() == Some(&claude))
            .count()
    };
    assert_eq!(told_of_claude().await, 0);
    // 待ちが終われば、見張りに戻る。
    d.h.service.drop_codex_changes(&id).unwrap();
    assert!(told_of_claude().await > 0);
}

#[tokio::test]
async fn an_unreadable_end_can_still_be_dropped() {
    let disk = Disk::new("wait-unreadable");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    let id = ended(&disk, &d).await;
    d.copies.unreadable.store(true, Ordering::SeqCst);
    d.h.service.settle_codex_waits();
    d.h.service.settle_codex_waits();
    let told = d.h.state().await.attention.into_iter();
    let told = told.filter(|item| item.id.0.starts_with("codex-import-unreadable:"));
    assert_eq!(told.count(), 1);
    assert!(waits(&d));

    d.h.service.drop_codex_changes(&id).unwrap();
    assert!(!waits(&d) && !bot_refused(&d, &app).await);
}

/// 期限切れを残した後、知らせる前に落ちたもの。
#[tokio::test]
async fn an_expiry_not_yet_told_is_told_at_the_next_start() {
    let disk = Disk::new("wait-untold");
    let d = disk.open();
    let id = ended(&disk, &d).await;
    let mut end = End::default();
    end.outcome = Some((Outcome::Expired, at(T0)));
    d.copies.set_end(&id, &end).unwrap();
    *disk.reuse.lock().unwrap() = Some(d.copies.clone());
    drop(d);

    let d = disk.open();
    d.h.service.settle_codex_waits();
    d.h.service.settle_codex_waits();
    assert!(end_of(&d, &id).told);
    let told = d.h.state().await.attention.into_iter();
    let told = told.filter(|item| item.id.0.starts_with("codex-import-expired:"));
    assert_eq!(told.count(), 1);
}
