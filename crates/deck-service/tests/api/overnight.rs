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
