//! 1日の目安（#272）：目安に届いた企画の急ぎでない判断待ちは、1件ずつ知らせず、次の朝の1通にまとめる。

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

impl Sent {
    fn bodies(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// 待つ時間（本物の時計）。Deck の時計は偽物で、試験の中で進める。
const DELAY: Duration = Duration::from_millis(200);

fn notifications(sent: Arc<Sent>) -> Arc<deck_service::Notifications> {
    use deck_service::{Notifications, NtfySettings};
    Arc::new(Notifications::in_memory(
        Some(NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail: true,
            click: None,
            delay: DELAY,
        }),
        sent,
    ))
}

/// 企画 `project` の作業の判断待ち。
fn ask(id: &str, project: &str, text: &str) -> AttentionItem {
    let mut item = attention(id, AttentionKind::Decision);
    item.ask = text.into();
    let mut work = work_ref(1);
    work.project = ProjectId(project.into());
    item.work = Some(work);
    item
}

async fn set_target(h: &Harness, target: Option<u32>, k: &str) {
    let request = SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: None,
        daily_target: target,
        idempotency_key: key(k),
    };
    let response = h.post("/v2/attention-limits", &request).await;
    assert_eq!(response.status(), StatusCode::OK);
}

/// 開いて、答える（取り下げる）。今日答えた数に入る。
async fn answered(h: &Harness, id: &str) {
    h.emit(vec![DeckEvent::AttentionOpened(ask(id, "p", "答えるもの"))]);
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let response = answer(h, &AttentionId(id.into()), dismiss, id).await;
    assert_eq!(response.status(), StatusCode::OK);
}

/// 開いて、待つ時間がたつまで待つ。
async fn open_and_wait(h: &Harness, items: Vec<AttentionItem>) {
    h.emit(items.into_iter().map(DeckEvent::AttentionOpened).collect());
    tokio::time::sleep(DELAY * 4).await;
}

/// 保留にした権限の確認（#841）は、元の確認で知らせてあるので、もう知らせない。
#[tokio::test(flavor = "multi_thread")]
async fn a_held_permission_is_not_announced_again() {
    let h = harness();
    let sent = Arc::new(Sent::default());
    let notifications = notifications(sent.clone());
    h.service
        .enable_notifications(notifications.clone())
        .unwrap();
    let _push = deck_service::spawn_push(h.service.clone(), notifications);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut held = ask("held-permission:p", "p", "保留");
    held.kind = AttentionKind::Permission;
    open_and_wait(&h, vec![held, ask("other", "p", "ほかの判断")]).await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("ほかの判断"), "{}", bodies[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_the_daily_target_quiet_asks_wait_for_one_morning_digest() {
    let h = harness();
    // T0 は UTC の 9:30。「今日」は UTC で数える。
    h.service.set_attention_digest_utc_offset(Some(0));
    let sent = Arc::new(Sent::default());
    let notifications = notifications(sent.clone());
    h.service
        .enable_notifications(notifications.clone())
        .unwrap();
    let push = deck_service::spawn_push(h.service.clone(), notifications);
    tokio::time::sleep(Duration::from_millis(100)).await;

    set_target(&h, Some(2), "t").await;
    answered(&h, "done-1").await;

    // 目安の前（今日答えたのは1件）は、今までどおり1件ずつ。
    open_and_wait(&h, vec![ask("before", "p", "目安の前の判断")]).await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("目安の前の判断"), "{}", bodies[0]);

    // 2件目を答えて目安に届いた。急ぎでない判断待ちは、届いたことの1通だけで止まる。
    answered(&h, "done-2").await;
    open_and_wait(&h, vec![ask("quiet-1", "p", "静かな判断1")]).await;
    open_and_wait(&h, vec![ask("quiet-2", "p", "静かな判断2")]).await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        bodies[1].contains("今日の目安に届きました"),
        "{}",
        bodies[1]
    );
    assert!(
        bodies[1].contains("今日 2 件答えて、1日の目安 2 件"),
        "{}",
        bodies[1]
    );
    assert!(bodies[1].contains("明日の朝 8 時"), "{}", bodies[1]);
    assert!(
        !bodies.iter().any(|b| b.contains("静かな判断")),
        "{bodies:?}"
    );

    // 割り込むもの（権限の確認・期限のある判断・戻せない判断）と、目安のない企画は1件ずつ送る。
    let mut permission = ask("permission", "p", "権限の確認");
    permission.kind = AttentionKind::Permission;
    let mut deadline = ask("deadline", "p", "期限のある判断");
    deadline.deadline = Some(at(T0 + 3600));
    let mut irreversible = ask("irreversible", "p", "戻せない判断");
    irreversible.reversal = Some(ReversalPlan {
        reversibility: Reversibility::Irreversible,
        how: None,
        until: None,
    });
    let other = ask("other", "q", "目安のない企画の判断");
    open_and_wait(&h, vec![permission, deadline, irreversible, other]).await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 6, "{bodies:?}");
    for text in [
        "権限の確認",
        "期限のある判断",
        "戻せない判断",
        "目安のない企画の判断",
    ] {
        assert!(
            bodies.iter().any(|b| b.contains(text)),
            "{text}: {bodies:?}"
        );
    }

    // 朝の 8 時（UTC）の前はまとめない。
    h.advance(81_000 - 60);
    h.service.attention_digest_tick();
    assert_eq!(sent.bodies().len(), 6);
    // 1件は朝までに答えた。まとめは1通で、覚えた2件・まだ開いている1件。
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    answer(&h, &AttentionId("quiet-1".into()), dismiss, "late").await;
    h.advance(60);
    h.service.attention_digest_tick();
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 7, "{bodies:?}");
    assert!(
        bodies[6].contains("送らなかった判断待ち 2 件（まだ開いているのは 1 件）"),
        "{}",
        bodies[6]
    );
    assert!(bodies[6].contains("企画 p：2 件"), "{}", bodies[6]);
    // 送ったら、次の見回りではもう送らない。
    h.service.attention_digest_tick();
    assert_eq!(sent.bodies().len(), 7);

    // 新しい日は数え直すので、1件ずつに戻る。
    open_and_wait(&h, vec![ask("next-day", "p", "次の日の判断")]).await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 8, "{bodies:?}");
    assert!(bodies[7].contains("次の日の判断"), "{}", bodies[7]);
    push.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_without_a_target_are_told_one_by_one() {
    let h = harness();
    h.service.set_attention_digest_utc_offset(Some(0));
    let sent = Arc::new(Sent::default());
    let notifications = notifications(sent.clone());
    h.service
        .enable_notifications(notifications.clone())
        .unwrap();
    let push = deck_service::spawn_push(h.service.clone(), notifications);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 上限だけを決めて、目安はない。何件答えても止めない。
    set_target(&h, None, "t").await;
    for id in ["done-1", "done-2", "done-3"] {
        answered(&h, id).await;
    }
    open_and_wait(
        &h,
        vec![ask("a", "p", "1つ目の判断"), ask("b", "p", "2つ目の判断")],
    )
    .await;
    let bodies = sent.bodies();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(!bodies.iter().any(|b| b.contains("目安")), "{bodies:?}");
    // 覚えたものはないので、朝もまとめない。
    h.advance(86_400);
    h.service.attention_digest_tick();
    assert_eq!(sent.bodies().len(), 2);
    push.abort();
}
