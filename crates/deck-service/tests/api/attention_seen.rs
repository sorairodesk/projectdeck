//! 判断待ちを「見た」時刻（#237・#254）：`POST /v2/attention/{id}/seen` で最初と最後に見た時刻を残し、
//! 知らせ直しの文と、判断ごとの人の時間（`GET /v2/time-use` の `decisions`）に使う。

use crate::common::*;

/// ntfy へ送った本文（標準入力）を覚える。
#[derive(Default)]
struct Sent(std::sync::Mutex<Vec<String>>);

impl CommandRunner for Sent {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        self.0
            .lock()
            .unwrap()
            .push(String::from_utf8(input.to_vec()).unwrap());
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

async fn seen(h: &Harness, id: &str, k: &str) -> Response {
    let request = SeenRequest {
        idempotency_key: key(k),
    };
    h.post(&format!("/v2/attention/{id}/seen"), &request).await
}

fn ask(id: &str, text: &str) -> AttentionItem {
    let mut item = attention(id, AttentionKind::Decision);
    item.ask = text.into();
    item.work = Some(work_ref(1));
    item
}

fn dismiss() -> AttentionAnswer {
    AttentionAnswer::Dismiss(DismissAnswer { reason: None })
}

#[tokio::test]
async fn seen_keeps_the_first_and_the_last_time_and_replays_the_key() {
    let h = harness();
    h.emit(vec![DeckEvent::AttentionOpened(ask("a1", "どうしますか"))]);
    h.advance(60);
    let first: AttentionSeen = read(seen(&h, "a1", "s1").await).await;
    assert!(first.open);
    assert_eq!(first.first_seen_at, Some(at(T0 + 60)));
    assert_eq!(first.last_seen_at, Some(at(T0 + 60)));

    h.advance(60);
    let second: AttentionSeen = read(seen(&h, "a1", "s2").await).await;
    assert_eq!(second.first_seen_at, Some(at(T0 + 60)));
    assert_eq!(second.last_seen_at, Some(at(T0 + 120)));

    // 同じ鍵の再送は、時計が進んでも最初の応答を返す。
    h.advance(60);
    let again: AttentionSeen = read(seen(&h, "a1", "s2").await).await;
    assert_eq!(again, second);

    // ない判断待ちは断る。
    error(seen(&h, "missing", "s3").await, ApiErrorKind::NotFound).await;
}

#[tokio::test]
async fn seen_after_the_answer_records_nothing() {
    let h = harness();
    h.emit(vec![DeckEvent::AttentionOpened(ask("a1", "どうしますか"))]);
    let response = answer(&h, &AttentionId("a1".into()), dismiss(), "ans").await;
    assert_eq!(response.status(), StatusCode::OK);
    let closed: AttentionSeen = read(seen(&h, "a1", "s1").await).await;
    assert_eq!(
        closed,
        AttentionSeen {
            attention: AttentionId("a1".into()),
            open: false,
            first_seen_at: None,
            last_seen_at: None,
        }
    );
}

#[tokio::test]
async fn time_use_counts_from_the_first_look_to_the_answer() {
    let h = harness();
    h.emit(vec![
        DeckEvent::AttentionOpened(ask("seen-twice", "見てから答えたもの")),
        DeckEvent::AttentionOpened(ask("never-seen", "見ずに答えたもの")),
        DeckEvent::AttentionOpened(ask("seen-late", "答えたあとに開いたもの")),
        DeckEvent::AttentionOpened(ask("still-open", "まだ開いているもの")),
    ]);
    h.advance(100);
    seen(&h, "seen-twice", "s1").await;
    seen(&h, "still-open", "s2").await;
    h.advance(200);
    // 2回目以降の見た印は、最初の時刻を変えない。
    seen(&h, "seen-twice", "s3").await;
    h.advance(300);
    for (id, k) in [
        ("seen-twice", "a1"),
        ("never-seen", "a2"),
        ("seen-late", "a3"),
    ] {
        let response = answer(&h, &AttentionId(id.into()), dismiss(), k).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    // 答えたあとに開いた印は残らない。
    seen(&h, "seen-late", "s4").await;
    h.advance(60);

    let since = format!("{}", at(T0 - 3600));
    let path = format!("/v2/time-use?since={}", percent_encode(&since));
    let report: TimeUseReport = read(h.get(&path).await).await;
    assert_eq!(report.decisions.len(), 1, "{:?}", report.decisions);
    let decision = &report.decisions[0];
    assert_eq!(decision.attention, AttentionId("seen-twice".into()));
    assert_eq!(decision.first_seen_at, at(T0 + 100));
    assert_eq!(decision.answered_at, at(T0 + 600));
    // 最初に見てから答えるまで（2回目に見た時刻からではない）。
    assert_eq!(decision.human_secs, 500);
    assert_eq!(decision.ask, "見てから答えたもの");
    assert_eq!(decision.project, Some(ProjectId("p".into())));
    // 見ずに答えたものと、答えたあとに開いたものは「分からない」。開いているものは数えない。
    assert_eq!(report.decisions_unknown, 2);

    // 数え終えたものは、読み直しても同じ（見た時刻の覚えは消えても、数えた時間は残る）。
    let again: TimeUseReport = read(h.get(&path).await).await;
    assert_eq!(again.decisions, report.decisions);

    // 答えた時刻が期間の外なら入れない。ほかの企画で絞ると入れない。
    let after = format!("{}", at(T0 + 601));
    let later: TimeUseReport = read(
        h.get(&format!("/v2/time-use?since={}", percent_encode(&after)))
            .await,
    )
    .await;
    assert!(later.decisions.is_empty() && later.decisions_unknown == 0);
    let other: TimeUseReport = read(
        h.get(&format!(
            "/v2/time-use?project=other&since={}",
            percent_encode(&since)
        ))
        .await,
    )
    .await;
    assert!(other.decisions.is_empty() && other.decisions_unknown == 0);
}

/// 答えのないまま閉じたもの・Deck が失効させたもの・権限の確認は、見ていても見ていなくても、人の時間に
/// 数えない。週の振り返りの「決めた判断」のうち、利用者が答えたものと数がそろう（#819・#894）。
#[tokio::test]
async fn only_decisions_a_person_answered_count_and_match_the_weekly_review() {
    let h = harness();
    let ids = ["seen", "unseen"].map(|look| {
        ["answered", "withdrawn", "superseded", "permission"].map(|how| format!("{how}-{look}"))
    });
    for id in ids.iter().flatten() {
        let mut item = ask(id, id);
        if id.starts_with("permission") {
            item.kind = AttentionKind::Permission;
        }
        h.emit(vec![DeckEvent::AttentionOpened(item)]);
    }
    h.advance(60);
    for id in &ids[0] {
        seen(&h, id, id).await;
    }
    h.advance(60);
    for id in ids.iter().flatten() {
        let (status, answer, resolution) = match id.split('-').next().unwrap() {
            "answered" => (AttentionStatus::Dismissed, Some(dismiss()), None),
            "permission" => (AttentionStatus::Answered, Some(allow()), None),
            "superseded" => (
                AttentionStatus::Dismissed,
                Some(dismiss()),
                Some(AttentionResolution::Superseded),
            ),
            _ => (AttentionStatus::Dismissed, None, None),
        };
        h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId(id.clone()),
            status,
            answer,
            resolved_at: at(T0 + 120),
            resolution,
        })]);
    }
    h.advance(60);

    let report: TimeUseReport = read(h.get(TIME_USE_PATH).await).await;
    let counted: Vec<&str> = report.decisions.iter().map(|d| d.ask.as_str()).collect();
    assert_eq!(counted, ["answered-seen"]);
    assert_eq!(report.decisions_unknown, 1, "見ずに答えた1件だけ");

    let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
    let mut mine = Vec::new();
    let mut by_deck = Vec::new();
    for decision in &review.decisions {
        let list = if decision.by_deck {
            &mut by_deck
        } else {
            &mut mine
        };
        list.push(decision.id.0.as_str());
    }
    mine.sort_unstable();
    by_deck.sort_unstable();
    assert_eq!(mine, ["answered-seen", "answered-unseen"]);
    assert_eq!(
        by_deck,
        [
            "superseded-seen",
            "superseded-unseen",
            "withdrawn-seen",
            "withdrawn-unseen"
        ]
    );
    assert_eq!(
        mine.len(),
        report.decisions.len() + report.decisions_unknown as usize
    );
}

/// 企画で絞っても「決めた判断」と数がそろう。作業（Issue）も Track もない質問は、セッションの企画で数える。
/// おやすみモードの夜に Deck が答えたものは、見ていても利用者の判断に数えない（#819）。
#[tokio::test]
async fn a_project_filter_and_night_answers_match_the_weekly_review() {
    let h = harness();
    let mut stopped = session("s", SessionState::Unknown);
    stopped.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    stopped.role = Some(SessionRole::Work);
    h.emit(vec![
        DeckEvent::SessionUpdated(stopped),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: SessionId("s".into()),
        }),
    ]);
    let night = "restart-perm:permission:s:1";
    for id in ["seen", "unseen", night] {
        let mut item = attention(id, AttentionKind::Decision);
        item.session = Some(SessionId("s".into()));
        item.options = vec!["作業を再開する".into(), "このままにする".into()];
        h.emit(vec![DeckEvent::AttentionOpened(item)]);
    }
    h.advance(60);
    seen(&h, "seen", "s1").await;
    seen(&h, night, "s2").await;
    h.advance(60);
    for id in ["seen", "unseen"] {
        let response = answer(&h, &AttentionId(id.into()), dismiss(), id).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &on).await).await;
    h.service.tick_coordinators();
    assert!(h.state().await.attention.is_empty(), "夜に Deck が答えた");
    h.advance(60);

    for query in ["", "?project=p"] {
        let report: TimeUseReport = read(h.get(&format!("{TIME_USE_PATH}{query}")).await).await;
        let counted: Vec<&str> = report
            .decisions
            .iter()
            .map(|d| d.attention.0.as_str())
            .collect();
        assert_eq!(counted, ["seen"], "{query}");
        assert_eq!(report.decisions[0].project, Some(ProjectId("p".into())));
        assert_eq!(report.decisions_unknown, 1, "{query}");
        let path = format!("{}{query}", weekly_review_paths::WEEKLY_REVIEW);
        let review: WeeklyReview = read(h.get(&path).await).await;
        let mut decided: Vec<(&str, bool)> = review
            .decisions
            .iter()
            .map(|d| (d.id.0.as_str(), d.by_deck))
            .collect();
        decided.sort_unstable();
        assert_eq!(
            decided,
            [(night, true), ("seen", false), ("unseen", false)],
            "{query}"
        );
    }
}

/// 権限の確認が多い週でも、期間の終わりと同じ秒に答えても、出さないセッションのものや整合性の直しで
/// 閉じたものがあっても、「決めた判断」と数がそろう（#1016）。
#[tokio::test]
async fn busy_weeks_edges_hidden_sessions_and_repairs_match_the_weekly_review() {
    let h = harness();
    let counts = async || {
        let report: TimeUseReport = read(h.get(TIME_USE_PATH).await).await;
        let review: WeeklyReview = read(h.get(weekly_review_paths::WEEKLY_REVIEW).await).await;
        let of = |by_deck: bool| {
            let rows = review.decisions.iter().filter(|d| d.by_deck == by_deck);
            rows.count()
        };
        (report.decisions_unknown as usize, of(false), of(true))
    };
    let close = |id: &str, answer: AttentionAnswer, secs: i64| {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId(id.into()),
            status: AttentionStatus::Dismissed,
            answer: Some(answer),
            resolved_at: at(secs),
            resolution: None,
        })
    };
    // 会話の記録も一覧もない外のセッションは、画面に出さない。
    h.emit(vec![DeckEvent::SessionUpdated(session(
        "hidden",
        SessionState::Idle,
    ))]);
    let mut hidden = ask("hidden", "出さない");
    hidden.session = Some(SessionId("hidden".into()));
    h.emit(vec![
        DeckEvent::AttentionOpened(ask("edge", "答えた")),
        DeckEvent::AttentionOpened(ask("repaired", "直しで閉じた")),
        DeckEvent::AttentionOpened(hidden),
        close("edge", dismiss(), T0),
        close(
            "repaired",
            AttentionAnswer::Dismiss(DismissAnswer {
                reason: Some(deck_store::REPAIR_REASON.into()),
            }),
            T0,
        ),
        close("hidden", dismiss(), T0),
    ]);
    // 期間の終わり（今）は含まない。
    assert_eq!(counts().await, (0, 0, 0));
    h.advance(1);
    assert_eq!(counts().await, (1, 1, 1));

    for n in 0..210 {
        let id = format!("p{n}");
        let mut item = ask(&id, "許可しますか");
        item.kind = AttentionKind::Permission;
        h.emit(vec![
            DeckEvent::AttentionOpened(item),
            close(&id, allow(), T0 + 1),
        ]);
    }
    h.advance(1);
    assert_eq!(counts().await, (1, 1, 1));
}

#[tokio::test]
async fn the_resend_tells_unseen_and_seen_asks_apart() {
    use deck_service::{Notifications, NtfySettings};
    let h = harness();
    let sent = Arc::new(Sent::default());
    let notifications = Arc::new(Notifications::in_memory(
        Some(NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail: false,
            click: None,
            delay: Duration::from_millis(200),
        }),
        sent.clone(),
    ));
    h.service.enable_notifications(notifications).unwrap();
    let risky = |id: &str| {
        let mut item = ask(id, "戻せない判断");
        item.risk = Some(RiskTier::Irreversible);
        item
    };
    h.emit(vec![
        DeckEvent::AttentionOpened(risky("unseen")),
        DeckEvent::AttentionOpened(risky("looked")),
    ]);
    h.advance(3600);
    seen(&h, "looked", "s1").await;
    h.advance(3 * 3600);
    h.service.remind_deadlines();
    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("まだ見ていない") && b.contains("まだ画面で開かれていません")),
        "{bodies:?}"
    );
    assert!(
        bodies.iter().any(|b| b.contains("見たまま答えを待っている")
            && b.contains("最後に画面で開いたのは3時間前です")),
        "{bodies:?}"
    );
}
