//! おやすみモード（#412）の ON・OFF と終わる時刻。

use crate::common::*;

#[tokio::test]
async fn the_overnight_mode_ends_at_its_time_and_is_kept_as_the_last_night() {
    let h = harness();
    let mode: OvernightMode = read(h.get("/v2/overnight").await).await;
    assert_eq!(mode, OvernightMode::default(), "初めは OFF");

    let on = |until: i64| SetOvernightRequest {
        on: true,
        until: Some(at(until)),
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &on(T0 + 8 * 3600)).await).await;
    let night = OvernightSpan {
        since: at(T0),
        until: at(T0 + 8 * 3600),
    };
    assert_eq!(mode.active, Some(night));
    assert!(h.service.is_overnight());

    // ON の間に送り直すと、始めた時刻はそのままで終わる時刻だけ変わる。
    h.advance(3600);
    let mode: OvernightMode = read(h.post("/v2/overnight", &on(T0 + 9 * 3600)).await).await;
    assert_eq!(mode.active.unwrap().since, at(T0));
    assert_eq!(mode.active.unwrap().until, at(T0 + 9 * 3600));

    // 終わる時刻が来たら、最後に終わった夜になる。
    h.advance(8 * 3600);
    assert!(!h.service.is_overnight());
    let mode: OvernightMode = read(h.get("/v2/overnight").await).await;
    let ended = OvernightSpan {
        since: at(T0),
        until: at(T0 + 9 * 3600),
    };
    assert_eq!(mode.active, None);
    assert_eq!(mode.last, Some(ended));
}

#[tokio::test]
async fn turning_the_overnight_mode_off_ends_the_night_now() {
    let h = harness();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &on).await).await;
    h.advance(600);
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(mode.active, None);
    assert_eq!(
        mode.last,
        Some(OvernightSpan {
            since: at(T0),
            until: at(T0 + 600),
        })
    );
    // OFF の間に OFF を送っても、最後の夜は変わらない。
    let again: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(again, mode);
}

#[tokio::test]
async fn the_end_of_the_night_must_be_within_a_day() {
    let h = harness();
    for until in [
        None,
        Some(at(T0)),
        Some(at(T0 - 60)),
        Some(at(T0 + MAX_OVERNIGHT_HOURS * 3600 + 1)),
    ] {
        let request = SetOvernightRequest { on: true, until };
        error(
            h.post("/v2/overnight", &request).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    let off_with_time = SetOvernightRequest {
        on: false,
        until: Some(at(T0 + 3600)),
    };
    error(
        h.post("/v2/overnight", &off_with_time).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let ok = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + MAX_OVERNIGHT_HOURS * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &ok).await).await;
}

#[tokio::test]
async fn the_overnight_mode_is_kept_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    let before: OvernightMode = read(h.post("/v2/overnight", &on).await).await;

    let next = harness();
    assert!(!next.service.is_overnight(), "読み込む前は OFF");
    next.service.load_overnight(file.clone()).unwrap();
    assert_eq!(next.service.overnight(), before);

    // 止まっている間に終わる時刻を過ぎていたら、読み直したときに終わった夜になる。
    let later = harness();
    later.advance(9 * 3600);
    later.service.load_overnight(file).unwrap();
    let mode = later.service.overnight();
    assert_eq!(mode.active, None);
    assert_eq!(mode.last, before.active);
}

#[tokio::test]
async fn turning_off_when_it_was_never_on_changes_nothing() {
    let h = harness();
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(mode, OvernightMode::default());
}

#[tokio::test]
async fn a_broken_overnight_file_stops_the_start_and_a_failed_save_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{").unwrap();
    let h = harness();
    assert!(h.service.load_overnight(broken).is_err());

    // 残す先のフォルダがなければ保存に失敗し、状態は OFF のまま。
    h.service
        .load_overnight(dir.path().join("missing").join("overnight.json"))
        .unwrap();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 3600)),
    };
    error(h.post("/v2/overnight", &on).await, ApiErrorKind::Invalid).await;
    assert!(!h.service.is_overnight());
}

/// ntfy へ送った本文（標準入力）を覚える。`fail` なら送れなかったことにする。
#[derive(Default)]
struct Sent(std::sync::Mutex<Vec<String>>, std::sync::atomic::AtomicBool);

impl CommandRunner for Sent {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        self.0
            .lock()
            .unwrap()
            .push(String::from_utf8(input.to_vec()).unwrap());
        let failed = self.1.load(std::sync::atomic::Ordering::SeqCst);
        Ok(CommandOutput {
            code: Some(if failed { 7 } else { 0 }),
            ..CommandOutput::default()
        })
    }
}

fn notify(h: &Harness) -> Arc<Sent> {
    use deck_service::{Notifications, NtfySettings};
    let sent = Arc::new(Sent::default());
    h.service
        .enable_notifications(Arc::new(Notifications::in_memory(
            Some(NtfySettings {
                server: "https://ntfy.sh".into(),
                topic: "deck-test".into(),
                token_file: None,
                detail: true,
                click: None,
                delay: Duration::from_secs(10),
            }),
            sent.clone(),
        )))
        .unwrap();
    sent
}

fn night_until(h: &Harness, until: i64) {
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(until)),
    };
    h.service.set_overnight(on).unwrap();
}

fn opened(id: &str, kind: AttentionKind, created: i64) -> DeckEvent {
    let mut item = attention(id, kind);
    item.created_at = at(created);
    DeckEvent::AttentionOpened(item)
}

fn closed(id: &str, resolved: i64, resolution: Option<AttentionResolution>) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(id.into()),
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: at(resolved),
        resolution,
    })
}

#[tokio::test]
async fn the_morning_summary_lists_what_happened_during_the_last_night() {
    let h = harness();
    error(h.get("/v2/overnight/summary").await, ApiErrorKind::NotFound).await;

    night_until(&h, T0 + 8 * 3600);
    let hour = 3600;
    h.emit(vec![
        // 夜より前に開いたものは入れない。
        opened("before", AttentionKind::Decision, T0 - 60),
        // 夜に開いて、今も待っているもの。
        opened("waiting", AttentionKind::Decision, T0 + hour),
        // 夜に答えがないまま期限で断った権限の確認。
        opened("declined", AttentionKind::Permission, T0 + hour),
        closed(
            "declined",
            T0 + hour + 600,
            Some(AttentionResolution::Expired),
        ),
        // 利用者が閉じた権限の確認は入れない。
        opened("answered", AttentionKind::Permission, T0 + hour),
        closed("answered", T0 + hour + 60, None),
        // 夜に期限が来て、決めておいた扱いで Deck が閉じた判断待ち。
        opened("timed_out", AttentionKind::Decision, T0 + hour),
        closed(
            "timed_out",
            T0 + 2 * hour,
            Some(AttentionResolution::Expired),
        ),
        // 夜に開いても、夜が終わってから期限で閉じたものは入れない。
        opened("late", AttentionKind::Permission, T0 + 7 * hour),
        closed("late", T0 + 9 * hour, Some(AttentionResolution::Expired)),
        // 止まりとぶつかりの知らせは、開いていても閉じていても知らせに分ける。
        opened("stall:pr:deck:5", AttentionKind::Blocked, T0 + 2 * hour),
        opened("overlap:deck:6", AttentionKind::Blocked, T0 + 3 * hour),
        closed("overlap:deck:6", T0 + 4 * hour, None),
        // 夜が終わってから開いたものは入れない。
        opened("after", AttentionKind::Decision, T0 + 9 * hour),
    ]);
    h.advance(10 * hour);

    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let ids = |items: &[AttentionItem]| items.iter().map(|a| a.id.0.clone()).collect::<Vec<_>>();
    assert_eq!(
        summary.night,
        OvernightSpan {
            since: at(T0),
            until: at(T0 + 8 * hour),
        }
    );
    assert_eq!(ids(&summary.waiting), ["waiting"]);
    assert_eq!(ids(&summary.declined), ["declined"]);
    assert_eq!(ids(&summary.timed_out), ["timed_out"]);
    assert_eq!(ids(&summary.notices), ["stall:pr:deck:5", "overlap:deck:6"]);
    assert!(summary.waiting[0].display.is_some(), "画面に出す形に整える");
}

#[tokio::test]
async fn the_morning_summary_is_pushed_once_when_the_night_ends() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    let sent = notify(&h);

    night_until(&h, T0 + 3600);
    h.emit(vec![opened("waiting", AttentionKind::Decision, T0 + 60)]);
    h.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty(), "夜の間は送らない");

    h.advance(3600);
    h.service.overnight_tick();
    h.service.overnight_tick();
    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains("おやすみモードのまとめ"),
        "{}",
        bodies[0]
    );
    assert!(bodies[0].contains("答えを待つ判断 1 件"), "{}", bodies[0]);
    assert!(
        !bodies[0].contains("どうする"),
        "中身は送らない: {}",
        bodies[0]
    );

    // 入れ替えたあとも、同じ夜を二度送らない。
    let next = harness();
    next.advance(3600);
    next.service.load_overnight(file).unwrap();
    let again = notify(&next);
    next.service.overnight_tick();
    assert!(again.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_old_night_found_late_is_not_pushed() {
    let h = harness();
    let sent = notify(&h);
    night_until(&h, T0 + 3600);
    h.advance(3600 + 13 * 3600);
    h.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty());
    // まとめは画面でいつでも読める。
    read::<OvernightSummary>(h.get("/v2/overnight/summary").await).await;
}

#[tokio::test]
async fn a_failed_summary_push_is_tried_again_a_few_times() {
    let h = harness();
    let sent = notify(&h);
    sent.1.store(true, std::sync::atomic::Ordering::SeqCst);
    night_until(&h, T0 + 3600);
    h.advance(3600);
    h.service.overnight_tick();
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 2, "送れなければ送り直す");
    // 送れたら、そこで済ませる。
    sent.1.store(false, std::sync::atomic::Ordering::SeqCst);
    h.service.overnight_tick();
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 3);

    // ずっと送れなければ、5回で諦める。
    let h = harness();
    let sent = notify(&h);
    sent.1.store(true, std::sync::atomic::Ordering::SeqCst);
    night_until(&h, T0 + 3600);
    h.advance(3600);
    for _ in 0..8 {
        h.service.overnight_tick();
    }
    assert_eq!(sent.0.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn with_notifications_off_the_night_is_marked_done_without_a_push() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    night_until(&h, T0 + 3600);
    h.advance(3600);
    h.service.overnight_tick();

    // 通知を入れて起動し直しても、済ませた夜は送らない。
    let next = harness();
    next.advance(3600);
    next.service.load_overnight(file).unwrap();
    let sent = notify(&next);
    next.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_file_written_before_the_summary_existed_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let old = OvernightMode {
        active: None,
        last: Some(OvernightSpan {
            since: at(T0 - 8 * 3600),
            until: at(T0 - 60),
        }),
    };
    std::fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
    let h = harness();
    h.service.load_overnight(file).unwrap();
    assert_eq!(h.service.overnight(), old);
    // まだまとめを送っていない夜として扱う。
    let sent = notify(&h);
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 1);
}
