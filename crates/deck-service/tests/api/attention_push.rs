//! 判断待ちの最初の知らせの送り直し（#1850）：送れなかった・取りこぼした・再起動で送る前だった判断待ちを、
//! 開いている間に3回まで送り直す。前からの分や、送り終えた分は送らない。
//!
//! tokio の時計は止めて進め（`start_paused`）、Deck の時計（偽物）も同じだけ進めるので、実際には待たない。
//! 起動ごとに tokio を分けて捨て（[`alive`]）、止めたサービスの待っている仕事が残らないようにする。

use std::fs;
use std::path::Path;

use deck_service::{Notifications, NtfySettings, spawn_push};
use tokio::task::JoinHandle;

use crate::common::*;

/// 開いてから送るまで待つ秒数。
const DELAY: i64 = 10;

/// ntfy の代わり。`failures` の数だけ失敗させ、送ろうとした本文をすべて覚える。
#[derive(Default)]
struct Phone {
    failures: Mutex<usize>,
    bodies: Mutex<Vec<String>>,
}

impl CommandRunner for Phone {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        let body = String::from_utf8(input.to_vec()).unwrap();
        self.bodies.lock().unwrap().push(body);
        let mut failures = self.failures.lock().unwrap();
        let fails = *failures > 0;
        *failures = failures.saturating_sub(1);
        Ok(CommandOutput {
            code: Some(if fails { 6 } else { 0 }),
            ..CommandOutput::default()
        })
    }
}

impl Phone {
    fn fail(&self, times: usize) {
        *self.failures.lock().unwrap() = times;
    }

    /// 送ろうとした回数。
    fn tries(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }

    /// `text` を含む本文を送ろうとした回数。
    fn tries_of(&self, text: &str) -> usize {
        let bodies = self.bodies.lock().unwrap();
        bodies.iter().filter(|body| body.contains(text)).count()
    }
}

/// サービスの1回の起動。終わると、待っている途中の仕事もプロセスごと消える。
fn alive(run: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(run);
}

/// 知らせを動かしている Deck の1回の起動。
struct Run {
    h: Harness,
    notifications: Arc<Notifications>,
    push: Option<JoinHandle<()>>,
}

impl Run {
    /// `h` で、`now` から知らせを始める。
    async fn on(h: Harness, dir: &Path, phone: &Arc<Phone>, now: i64) -> Self {
        let mut run = Self::before_push(h, dir, phone, now);
        run.start_push().await;
        run
    }

    /// `dir` のデータで起動し、`now` から知らせを始める。
    async fn boot(dir: &Path, phone: &Arc<Phone>, now: i64) -> Self {
        Self::on(harness_in_data_dir(dir), dir, phone, now).await
    }

    /// 知らせの見張りを始める前まで。
    fn before_push(h: Harness, dir: &Path, phone: &Arc<Phone>, now: i64) -> Self {
        h.clock.0.store(now, Ordering::SeqCst);
        let settings = NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail: true,
            click: None,
            delay: Duration::from_secs(DELAY as u64),
        };
        let file = dir.join("notifications.json");
        let notifications =
            Arc::new(Notifications::load_with(Some(settings), file, phone.clone()).unwrap());
        Self {
            h,
            notifications,
            push: None,
        }
    }

    async fn start_push(&mut self) {
        self.push = Some(spawn_push(
            self.h.service.clone(),
            self.notifications.clone(),
        ));
        settle().await;
    }

    /// 判断待ちを今の時刻で開く。
    fn open(&self, id: &str) {
        let now = self.h.clock.0.load(Ordering::SeqCst);
        self.h.emit(vec![DeckEvent::AttentionOpened(ask(id, now))]);
    }

    fn close(&self, id: &str) {
        self.h
            .emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
                id: AttentionId(id.into()),
                status: AttentionStatus::Answered,
                answer: None,
                resolved_at: at(self.h.clock.0.load(Ordering::SeqCst)),
                resolution: None,
            })]);
    }

    /// 二つの時計を `secs` 秒進める。
    async fn pass(&self, secs: i64) {
        for _ in 0..secs {
            self.h.clock.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        settle().await;
    }

    /// 知らせを止める。
    async fn stop_push(&mut self) {
        if let Some(push) = self.push.take() {
            push.abort();
            let _ = push.await;
        }
    }

    /// サービスを止める。
    async fn stop(mut self) {
        self.stop_push().await;
        self.h.service.shutdown();
    }

    fn set_enabled(&self, enabled: bool) {
        let request = SetNotificationSettingsRequest {
            enabled: Some(enabled),
            ..Default::default()
        };
        self.notifications.update(&request).unwrap();
    }

    fn night(&self, on: bool) {
        let now = self.h.clock.0.load(Ordering::SeqCst);
        let request = SetOvernightRequest {
            on,
            until: on.then(|| at(now + 8 * 3600)),
        };
        self.h.service.set_overnight(request).unwrap();
    }
}

/// 今の時刻の仕事が終わるのを待つ（tokio の止めた時計は、ほかの仕事がすべて終わってから進む）。
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

fn ask(id: &str, opened: i64) -> AttentionItem {
    let mut item = attention(id, AttentionKind::Decision);
    item.ask = format!("問い {id}");
    item.created_at = at(opened);
    item
}

/// 覚えのない版が動き、決めた時刻に判断待ちを開いた。
fn older_version(dir: &Path, phone: &Arc<Phone>, asks: &[(i64, &str)]) {
    alive(async {
        let old = Run::before_push(harness_in_data_dir(dir), dir, phone, asks[0].0);
        for (now, id) in asks {
            old.h.clock.0.store(*now, Ordering::SeqCst);
            old.open(id);
        }
        old.stop().await;
    });
}

#[tokio::test(start_paused = true)]
async fn a_failed_push_is_sent_again_and_only_until_it_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let run = Run::on(harness(), dir.path(), &phone, T0).await;
    phone.fail(1);
    run.open("a");
    run.pass(DELAY - 1).await;
    assert_eq!(phone.tries(), 0, "待つ時間の前は送らない");
    run.pass(2).await;
    assert_eq!(phone.tries_of("問い a"), 1);
    assert!(!run.notifications.view().last.unwrap().ok);

    run.pass(120).await;
    assert_eq!(phone.tries_of("問い a"), 2, "開いたままなら送り直す");
    assert!(run.notifications.view().last.unwrap().ok);
    run.pass(600).await;
    assert_eq!(phone.tries(), 2, "届いたら、もう送らない");
}

#[test]
fn a_push_is_given_up_after_three_tries_even_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let now = T0 - 7200;
    phone.fail(usize::MAX);
    alive(async {
        let run = Run::boot(dir.path(), &phone, now).await;
        run.open("a");
        run.pass(DELAY + 1).await;
        assert_eq!(phone.tries(), 1);
        run.stop().await;
    });
    // 回数は起動をまたいで数える。
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 60).await;
        run.pass(600).await;
        assert_eq!(phone.tries(), 3, "3回で諦める");
        // あとでつながるようになっても、諦めたものは送らない。
        phone.fail(0);
        run.pass(300).await;
        run.stop().await;
    });
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 1200).await;
        run.pass(300).await;
        assert_eq!(phone.tries(), 3);
    });
}

#[tokio::test(start_paused = true)]
async fn an_answered_ask_is_not_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let run = Run::on(harness(), dir.path(), &phone, T0).await;
    phone.fail(1);
    run.open("a");
    run.open("quick");
    run.pass(1).await;
    run.close("quick");
    run.pass(DELAY).await;
    assert_eq!(phone.tries(), 1, "待つ間に答えたものは送らない");
    run.close("a");
    run.pass(600).await;
    assert_eq!(phone.tries(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_ask_dropped_from_the_broadcast_is_still_sent_once() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let run = Run::on(harness(), dir.path(), &phone, T0).await;
    // 見張りに順番が回らないまま、放送の控え（1,024 件）より多くの出来事を流す。
    run.open("a");
    let noise = (0..1_100).map(|i| {
        let mut item = ask(&format!("policy-{i}"), T0);
        item.by_policy = Some(true);
        DeckEvent::AttentionOpened(item)
    });
    run.h.emit(noise.collect());
    run.pass(180).await;
    assert_eq!(phone.tries_of("問い a"), 1);
    run.pass(600).await;
    assert_eq!(phone.tries(), 1);
}

#[test]
fn an_ask_waiting_when_the_service_restarts_is_sent_after_the_restart() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let now = T0 - 7200;
    alive(async {
        let run = Run::boot(dir.path(), &phone, now).await;
        run.open("a");
        run.pass(3).await;
        run.stop().await;
    });
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 5).await;
        run.pass(3).await;
        assert_eq!(phone.tries(), 0, "待つ時間は、開いた時刻から数える");
        run.pass(70).await;
        assert_eq!(phone.tries_of("問い a"), 1);
        run.stop().await;
    });
    // 届いたものは、起動し直しても送らない。
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 120).await;
        run.pass(600).await;
        assert_eq!(phone.tries(), 1);
    });
}

#[test]
fn an_ask_opened_while_nobody_watches_around_a_restart_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    alive(async {
        let mut run = Run::boot(dir.path(), &phone, T0 - 7200).await;
        run.pass(30).await;
        // 止めるときに開く「再開しますか」など。知らせの見張りはもう止まっている。
        run.stop_push().await;
        run.open("stopping");
        run.stop().await;
    });
    alive(async {
        // 起動の途中、見張りを始める前に開いたもの。
        let h = harness_in_data_dir(dir.path());
        let mut run = Run::before_push(h, dir.path(), &phone, T0);
        run.open("starting");
        run.start_push().await;
        run.pass(180).await;
        assert_eq!(phone.tries_of("問い stopping"), 1);
        assert_eq!(phone.tries_of("問い starting"), 1);
        assert_eq!(phone.tries(), 2);
    });
}

#[test]
fn asks_open_before_the_first_run_are_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    older_version(
        dir.path(),
        &phone,
        &[(T0 - 3600, "old-1"), (T0 - 60, "old-2")],
    );
    alive(async {
        let run = Run::boot(dir.path(), &phone, T0).await;
        run.pass(600).await;
        assert_eq!(phone.tries(), 0, "前から開いている分は送らない");
        run.open("new");
        run.pass(180).await;
        assert_eq!(phone.tries_of("問い new"), 1);
        assert_eq!(phone.tries(), 1);
    });
}

#[test]
fn asks_opened_while_an_older_version_ran_are_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let now = T0 - 7200;
    alive(async {
        let run = Run::boot(dir.path(), &phone, now).await;
        run.open("mine");
        run.pass(90).await;
        assert_eq!(phone.tries(), 1);
        run.stop().await;
    });
    // 戻してすぐ開いたものと、しばらくして開いたもの。
    older_version(
        dir.path(),
        &phone,
        &[(now + 100, "old-1"), (now + 3600, "old-2")],
    );
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 3700).await;
        run.pass(600).await;
        assert_eq!(phone.tries(), 1, "前の版が送った分を送り直さない");
    });
}

#[test]
fn an_unreadable_ledger_sends_nothing_old() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let now = T0 - 7200;
    alive(async {
        let run = Run::boot(dir.path(), &phone, now).await;
        run.open("a");
        run.open("b");
        run.pass(30).await;
        assert_eq!(phone.tries(), 2);
        run.stop().await;
    });
    fs::write(dir.path().join("attention-pushes.json"), "{ 壊れた").unwrap();
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 60).await;
        run.pass(600).await;
        assert_eq!(phone.tries(), 2);
        run.open("c");
        run.pass(180).await;
        assert_eq!(phone.tries_of("問い c"), 1);
    });
}

#[test]
fn asks_left_to_the_morning_are_not_sent_later() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let now = T0 - 7200;
    phone.fail(1);
    alive(async {
        let run = Run::boot(dir.path(), &phone, now).await;
        run.open("day");
        run.pass(DELAY + 1).await;
        assert_eq!(phone.tries_of("問い day"), 1);
        run.night(true);
        run.open("night");
        run.pass(300).await;
        run.night(false);
        run.pass(300).await;
        assert_eq!(phone.tries(), 1, "夜にかかったものは、あとから送らない");
        run.stop().await;
    });
    alive(async {
        let run = Run::boot(dir.path(), &phone, now + 1200).await;
        run.pass(300).await;
        assert_eq!(phone.tries(), 1);
    });
}

#[tokio::test(start_paused = true)]
async fn turning_the_push_on_does_not_send_what_opened_while_it_was_off() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let run = Run::on(harness(), dir.path(), &phone, T0).await;
    phone.fail(1);
    run.open("before");
    run.pass(DELAY + 1).await;
    assert_eq!(phone.tries(), 1);
    run.set_enabled(false);
    run.open("while-off");
    run.pass(120).await;
    run.set_enabled(true);
    run.pass(600).await;
    assert_eq!(phone.tries(), 1);
    run.open("after");
    run.pass(180).await;
    assert_eq!(phone.tries_of("問い after"), 1);
    assert_eq!(phone.tries(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_daily_target_notice_is_retried_and_held_asks_stay_with_the_digest() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let run = Run::on(harness(), dir.path(), &phone, T0).await;
    run.h.service.set_attention_digest_utc_offset(Some(0));
    let target = SetAttentionLimitRequest {
        project: ProjectId("p".into()),
        hold_limit: None,
        daily_target: Some(1),
        idempotency_key: key("target"),
    };
    let response = run.h.post("/v2/attention-limits", &target).await;
    assert_eq!(response.status(), StatusCode::OK);
    let of_project = |id: &str| {
        let mut item = ask(id, run.h.clock.0.load(Ordering::SeqCst));
        item.work = Some(work_ref(1));
        DeckEvent::AttentionOpened(item)
    };
    run.h.emit(vec![of_project("done")]);
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let response = answer(&run.h, &AttentionId("done".into()), dismiss, "done").await;
    assert_eq!(response.status(), StatusCode::OK);

    phone.fail(1);
    run.h.emit(vec![of_project("first")]);
    run.pass(180).await;
    assert_eq!(phone.tries_of("今日の目安に届きました"), 2);
    run.h.emit(vec![of_project("held")]);
    run.pass(600).await;
    assert_eq!(phone.tries(), 2, "朝のまとめに回したものは送らない");
}

#[tokio::test(start_paused = true)]
async fn asks_answered_by_policy_are_never_sent() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Arc::new(Phone::default());
    let mut run = Run::before_push(harness(), dir.path(), &phone, T0);
    let mut item = ask("policy", T0);
    item.by_policy = Some(true);
    run.h.emit(vec![DeckEvent::AttentionOpened(item)]);
    run.start_push().await;
    run.pass(300).await;
    assert_eq!(phone.tries(), 0);
}
