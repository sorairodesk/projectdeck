//! 表示の速さの見張り（#243）：週に1回、p95 が目標を超えた操作だけを ntfy で知らせる。

use crate::common::*;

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

/// `op` を `count` 回、どれも `ms` ミリ秒で記録する。
async fn record(h: &Harness, op: PerfOp, count: u32, ms: u32) {
    let samples = (0..count)
        .map(|_| PerfSample {
            op,
            ms,
            narrow: false,
        })
        .collect();
    let response = h.post(PERF_PATH, &PerfBatch { samples }).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

const WEEK: i64 = 7 * 86_400;

#[tokio::test]
async fn only_operations_over_budget_are_pushed_once_a_week() {
    let h = harness();
    let sent = notify(&h);
    // 探す（結果が出るまで）は 200ms の目標を超えた。企画の一覧は 1 秒の中。スレッドは超えたが 19 回だけ。
    record(&h, PerfOp::SearchResults, 20, 450).await;
    record(&h, PerfOp::Home, 30, 800).await;
    record(&h, PerfOp::Thread, 19, 5_000).await;

    h.service.perf_watch_tick();
    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("今週の表示の速さ"), "{}", bodies[0]);
    assert!(
        bodies[0].contains("探す（結果が出るまで）"),
        "{}",
        bodies[0]
    );
    assert!(!bodies[0].contains("企画の一覧"), "目標の中は並べない");
    assert!(!bodies[0].contains("スレッド"), "20 回未満は判定しない");

    // 7日たつまでは見ない。
    h.advance(WEEK - 60);
    h.service.perf_watch_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 1);
    // 7日たったら見直す。前の記録は7日より前になったので数えず、新しく超えた起動だけを並べる。
    h.advance(120);
    record(&h, PerfOp::Startup, 20, 2_500).await;
    h.service.perf_watch_tick();
    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(bodies[1].contains("起動"), "{}", bodies[1]);
    assert!(!bodies[1].contains("探す"), "{}", bodies[1]);
    // また7日たち、記録がみな古くなったら、超えたものはないので送らない。
    h.advance(WEEK + 60);
    h.service.perf_watch_tick();
    assert_eq!(
        sent.0.lock().unwrap().len(),
        2,
        "超えたものがなければ送らない"
    );
}

#[tokio::test]
async fn nothing_is_sent_when_nothing_is_over_or_notifications_are_off() {
    let h = harness();
    record(&h, PerfOp::SearchResults, 20, 450).await;
    // 通知を切っているあいだは見ずに待つ。
    h.service.perf_watch_tick();
    let sent = notify(&h);
    h.service.perf_watch_tick();
    assert_eq!(
        sent.0.lock().unwrap().len(),
        1,
        "通知をつけたら次の見回りで送る"
    );

    let calm = harness();
    let sent = notify(&calm);
    record(&calm, PerfOp::Startup, 40, 1_500).await;
    calm.service.perf_watch_tick();
    assert!(sent.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_push_is_tried_again_on_the_next_round() {
    let h = harness();
    let sent = notify(&h);
    sent.1.store(true, std::sync::atomic::Ordering::SeqCst);
    record(&h, PerfOp::Startup, 20, 3_000).await;
    h.service.perf_watch_tick();
    h.service.perf_watch_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 2, "送れなければ送り直す");
    sent.1.store(false, std::sync::atomic::Ordering::SeqCst);
    h.service.perf_watch_tick();
    h.service.perf_watch_tick();
    assert_eq!(
        sent.0.lock().unwrap().len(),
        3,
        "送れたらその週はもう送らない"
    );
}
