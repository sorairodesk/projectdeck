//! bot が送る文の入口（#773）の試験のうち、本物の停止・保護を境界に差し込むもの。動きの全体は
//! `tests/api/bot_outbox.rs`。

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ImageInput, LaunchSpec, PermissionDecision, StartedSession,
};
use deck_store::QueueTarget;

use super::*;
use crate::coordinator::GLOBAL_COORDINATOR;
use crate::service::bot_control::scope;
use crate::service::bot_send::BotSent;
use deck_agent::fake::RuntimeCall;

type OnSend = Box<dyn FnOnce() + Send>;

/// 外から呼び出しを見られる runtime。bot の仕事の印は [`Shared::marks`] に残す。
#[derive(Clone, Default)]
pub(super) struct Shared {
    pub(super) fake: Arc<Mutex<FakeAgentRuntime>>,
    pub(super) marks: Arc<Mutex<Vec<SessionId>>>,
    /// 次の送信を、この失敗にする。
    pub(super) fail_send: Arc<Mutex<Option<AgentError>>>,
    /// 次の「bot の仕事」の記録を、この失敗にする。
    fail_mark: Arc<Mutex<Option<AgentError>>>,
    /// 次の送信の中で、1回だけ行うこと。
    on_send: Arc<Mutex<Option<OnSend>>>,
}

impl AgentRuntime for Shared {
    fn executor_name(&self) -> &'static str {
        lock(&self.fake).executor_name()
    }
    fn live_sessions(&self) -> Vec<SessionId> {
        lock(&self.fake).live_sessions()
    }
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        lock(&self.fake).start(spec)
    }
    fn send(&mut self, id: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        // 中で次の送信の分を入れられるように、鍵を放してから行う。
        let run = lock(&self.on_send).take();
        if let Some(run) = run {
            run();
        }
        if let Some(error) = lock(&self.fail_send).take() {
            return Err(error);
        }
        lock(&self.fake).send(id, text)
    }
    fn send_with_images(
        &mut self,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        lock(&self.fake).send_with_images(id, text, images)
    }
    fn mark_bot_work(&mut self, id: &SessionId) -> Result<(), AgentError> {
        if let Some(error) = lock(&self.fail_mark).take() {
            return Err(error);
        }
        lock(&self.marks).push(id.clone());
        Ok(())
    }
    fn answer_permission(
        &mut self,
        id: &SessionId,
        request: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        lock(&self.fake).answer_permission(id, request, decision)
    }
    fn interrupt(&mut self, id: &SessionId) -> Result<(), AgentError> {
        lock(&self.fake).interrupt(id)
    }
    fn close(&mut self, id: &SessionId) -> Result<(), AgentError> {
        lock(&self.fake).close(id)
    }
    fn drain_events(&mut self) -> Vec<DeckEvent> {
        lock(&self.fake).drain_events()
    }
}

pub(super) fn session() -> SessionId {
    SessionId("worker".into())
}

fn global() -> CoordinatorId {
    CoordinatorId(GLOBAL_COORDINATOR.into())
}

pub(super) fn record(h: &Harness, event: DeckEvent) {
    let mut inner = lock(&h.service.inner);
    let now = h.service.clock.now();
    h.service.record(&mut inner, now, event).unwrap();
}

pub(super) fn state(h: &Harness, state: SessionState) {
    record(
        h,
        DeckEvent::SessionUpdated(AgentSession {
            id: session(),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("h".into()),
            cwd: Some("/tmp".into()),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }),
    );
}

/// 手動で始めた作業のセッションが1つ、待機しているサービス。
pub(super) fn sending() -> (Harness, Shared) {
    let h = harness();
    let runtime = Shared::default();
    let mut spec = LaunchSpec::work("/tmp");
    spec.session_id = Some(session());
    lock(&runtime.fake).start(spec).unwrap();
    *lock(&h.service.runtime) = Box::new(runtime.clone());
    h.service.poll_works().unwrap();
    state(&h, SessionState::Idle);
    record(
        &h,
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Work(WorkRef {
                project: project(),
                repo: repo(),
                issue: IssueNumber(1),
            }),
            session: session(),
        }),
    );
    (h, runtime)
}

pub(super) fn sent(runtime: &Shared) -> Vec<String> {
    lock(&runtime.fake)
        .calls
        .iter()
        .filter_map(|call| match call {
            RuntimeCall::Send { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn launches(runtime: &Shared) -> usize {
    let fake = lock(&runtime.fake);
    fake.calls
        .iter()
        .filter(|call| matches!(call, RuntimeCall::Start(_)))
        .count()
}

pub(super) fn bot_send(h: &Harness, text: &str) -> BotSent {
    let mut runtime = lock(&h.service.runtime);
    h.service
        .bot_send_to_session(runtime.as_mut(), &session(), text, &[])
        .unwrap()
}

fn deliver(h: &Harness) {
    let mut runtime = lock(&h.service.runtime);
    h.service.deliver_queued(runtime.as_mut());
}

pub(super) fn resume(h: &Harness) {
    h.service.bot_drive().unwrap();
    h.service.bot_test_command(BotOperation::Resume);
    assert!(h.service.bot_running());
}

pub(super) fn outbox(h: &Harness, target: &QueueTarget) -> usize {
    lock(&h.service.inner)
        .store
        .bot_messages_for(target)
        .unwrap()
        .len()
}

/// 確かめたあと、渡す直前に止まったら、渡さず、順番待ちにも入れない。
#[test]
fn a_pause_right_before_a_bot_message_is_sent_sends_and_queues_nothing() {
    let (h, runtime) = sending();
    h.service.bot_test_pause_at("bot_send");
    assert_eq!(bot_send(&h, "直して"), BotSent::Held);
    assert!(sent(&runtime).is_empty() && lock(&runtime.marks).is_empty());
    assert_eq!(outbox(&h, &QueueTarget::Session(session())), 0);
    resume(&h);
    assert!(matches!(bot_send(&h, "直して"), BotSent::Sent(_)));
    assert_eq!(sent(&runtime), ["直して"]);
    assert_eq!(*lock(&runtime.marks), [session()]);
}

/// ためた発言を渡す直前に止まっても渡らず、再開後に1回だけ渡る。
#[test]
fn a_pause_right_before_a_queued_bot_message_is_delivered_keeps_it() {
    let (h, runtime) = sending();
    state(&h, SessionState::Working);
    assert!(matches!(bot_send(&h, "直して"), BotSent::Queued(_)));
    state(&h, SessionState::Idle);
    h.service.bot_test_pause_at("bot_deliver");
    deliver(&h);
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert!(sent(&runtime).is_empty() && lock(&runtime.marks).is_empty());
    resume(&h);
    deliver(&h);
    deliver(&h);
    assert_eq!(sent(&runtime), ["直して"]);
    assert_eq!(*lock(&runtime.marks), [session()]);
}

/// リポジトリの保護中は、新しい発言は断り、ためた発言は残す。全体の保護でも同じ。
#[test]
fn a_protected_scope_holds_bot_messages_until_it_is_lifted() {
    for held in [
        scope::repo_all("Example/Project-Deck"),
        scope::instance_all(),
    ] {
        let (h, runtime) = sending();
        state(&h, SessionState::Working);
        assert!(matches!(bot_send(&h, "1"), BotSent::Queued(_)));
        h.service.bot_test_exclusion(held, true);
        state(&h, SessionState::Idle);
        deliver(&h);
        assert_eq!(bot_send(&h, "2"), BotSent::Held);
        assert!(sent(&runtime).is_empty());
        h.service.bot_test_clear_exclusions();
        deliver(&h);
        assert_eq!(sent(&runtime), ["1"]);
    }
}

fn notify(h: &Harness, repos: Vec<RepoRef>, text: &str) {
    let mut runtime = lock(&h.service.runtime);
    h.service
        .queue_dot_result(runtime.as_mut(), &global(), repos, text.into());
}

/// dot への知らせを送る直前に止まったら、dot を起こさず、知らせは残って再開後に1回届く。
#[test]
fn a_pause_right_before_a_notice_goes_to_the_dot_keeps_the_notice() {
    let (h, runtime) = sending();
    h.service.bot_test_pause_at("dot_results");
    notify(&h, vec![], "n1");
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert_eq!((launches(&runtime), sent(&runtime).len()), (1, 0));
    // メモリの分は、停止中の定期整理で移る。二重に残らない。
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    assert_eq!(outbox(&h, &QueueTarget::Coordinator(global())), 1);
    resume(&h);
    h.service.tick_coordinators();
    h.service.tick_coordinators();
    assert_eq!(sent(&runtime), ["n1"]);
    assert_eq!(outbox(&h, &QueueTarget::Coordinator(global())), 0);
}

/// 全体の保護だけがあるとき、対象のない知らせは待つ。リポジトリの保護では、対象のない知らせは届く。
#[test]
fn a_notice_about_no_repository_waits_only_for_the_whole_instance() {
    let (h, runtime) = sending();
    h.service.bot_test_exclusion(scope::instance_all(), true);
    notify(&h, vec![], "n1");
    assert!(sent(&runtime).is_empty());
    h.service.bot_test_clear_exclusions();
    h.service
        .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
    notify(&h, vec![repo()], "n2");
    assert_eq!(sent(&runtime), ["n1"]);
}

/// 利用者の相談でも、送る直前に止まったら dot を起こさない。
#[test]
fn a_pause_right_before_the_user_speaks_to_the_dot_refuses_the_message() {
    let (h, runtime) = sending();
    h.service.bot_test_pause_at("dot_send");
    let request = SendRequest {
        text: "相談".into(),
        attachments: Vec::new(),
        interrupt: false,
        idempotency_key: IdempotencyKey("k".into()),
    };
    let refused = h
        .service
        .send_coordinator_message(&global(), request)
        .unwrap_err();
    assert!(refused.message.contains("bot_pause_fenced"), "{refused:?}");
    assert_eq!((launches(&runtime), sent(&runtime).len()), (1, 0));
}

fn failing_pr(h: &Harness, head: &str) {
    pr_of_issue(h, 1, head, CiState::Failed);
}

/// 作業 #`issue` に、開いた PR（番号は 6＋`issue`）を付ける。
fn pr_of_issue(h: &Harness, issue: u32, head: &str, ci: CiState) {
    record(
        h,
        DeckEvent::WorkUpdated(WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: project(),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: Some(PrRef {
                number: 6 + issue,
                url: format!("https://example.invalid/{}", 6 + issue),
                state: PrState::Open,
                head_sha: Some(head.into()),
                ci: Some(ci),
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }),
    );
}

/// PR の知らせを渡す直前に止まったとき・保護中のとき、知らせ済みにも、CI の直しの回数にも数えない。あとで1回
/// だけ届く。
#[test]
fn a_held_pr_notice_changes_neither_the_memory_nor_the_fix_count() {
    let (h, runtime) = sending();
    h.service.send_pr_notices();
    let rounds = |h: &Harness| {
        let memory = lock(&h.service.pr_notices);
        memory.loops().values().map(|r| r.rounds).sum::<u32>()
    };
    failing_pr(&h, "h1");
    h.service.bot_test_pause_at("bot_send");
    h.service.send_pr_notices();
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert_eq!((sent(&runtime).len(), rounds(&h)), (0, 0));
    resume(&h);

    h.service
        .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
    for _ in 0..5 {
        h.service.send_pr_notices();
    }
    assert_eq!((sent(&runtime).len(), rounds(&h)), (0, 0));
    h.service.bot_test_clear_exclusions();

    h.service.send_pr_notices();
    h.service.send_pr_notices();
    let sent = sent(&runtime);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("CI が落ちました"));
    assert_eq!(rounds(&h), 1);
}

/// 届いたか分からない送信のすぐあとに Deck が止まっても、dot への控えを1通残し、作業セッションには送り直さない
/// （#1490）。
#[test]
fn an_unconfirmed_pr_notice_leaves_its_copy_for_the_dot_when_deck_stops() {
    let (h, runtime) = sending();
    let request = CreateCoordinatorRequest { project: project() };
    let dot = h.service.create_coordinator(request).unwrap().id;
    let dot = QueueTarget::Coordinator(dot);
    h.service.send_pr_notices();
    failing_pr(&h, "h1");
    let (sending, reached) = std::sync::mpsc::channel();
    let (stopped, wait) = std::sync::mpsc::channel();
    *lock(&runtime.on_send) = Some(Box::new(move || {
        sending.send(()).unwrap();
        wait.recv().unwrap();
    }));
    *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
    std::thread::scope(|threads| {
        threads.spawn(|| h.service.send_pr_notices());
        reached.recv_timeout(Duration::from_secs(10)).unwrap();
        h.service.stopping.store(true, Ordering::SeqCst);
        stopped.send(()).unwrap();
    });
    assert!(lock(&runtime.fail_send).is_none(), "送っていない");
    assert_eq!(outbox(&h, &dot), 1);

    h.service.stopping.store(false, Ordering::SeqCst);
    h.service.send_pr_notices();
    h.service.send_pr_notices();
    assert_eq!((sent(&runtime).len(), outbox(&h, &dot)), (0, 1));
    let memory = lock(&h.service.pr_notices);
    assert_eq!(memory.loops().values().map(|r| r.rounds).sum::<u32>(), 1);
}

/// 作業セッションに書き始める前の失敗は「届いたか分からない」にせず、次の回に送り直す。dot にも回さず、直しの回数も
/// 1回のまま（#1624）。
#[test]
fn a_pr_notice_that_was_never_written_is_sent_in_the_next_round() {
    let (h, runtime) = sending();
    let request = CreateCoordinatorRequest { project: project() };
    let dot = h.service.create_coordinator(request).unwrap().id;
    h.service.send_pr_notices();
    failing_pr(&h, "h1");
    *lock(&runtime.fail_mark) = Some(AgentError::BotWorkUnrecorded("試験".into()));
    h.service.send_pr_notices();
    assert!(lock(&runtime.fail_mark).is_none(), "境界に当たっていない");
    assert!(sent(&runtime).is_empty());

    h.service.send_pr_notices();
    h.service.send_pr_notices();
    let sent = sent(&runtime);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("CI が落ちました"), "{}", sent[0]);
    assert_eq!(outbox(&h, &QueueTarget::Coordinator(dot)), 0);
    let memory = lock(&h.service.pr_notices);
    assert_eq!(memory.loops().values().map(|r| r.rounds).sum::<u32>(), 1);
}

/// 届いたか分からない知らせのうち dot に回さないもの（CI が通った知らせ）は、同じ回が終わる前にプロセスが終わっても、
/// 次の起動で送り直さない（#1624）。
#[test]
fn an_unconfirmed_notice_kept_from_the_dot_is_not_sent_again_when_the_round_is_cut_short() {
    let (h, runtime) = sending();
    let dir = tempfile::tempdir().unwrap();
    let (file, at_exit) = (dir.path().join("n.json"), dir.path().join("at-exit.json"));
    let now = h.service.clock.now().unix_secs();
    *lock(&h.service.pr_notices) = NoticeMemory::open(file.clone(), now);
    let work = WorkRef {
        project: project(),
        repo: repo(),
        issue: IssueNumber(2),
    };
    record(
        &h,
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Work(work),
            session: session(),
        }),
    );
    h.service.send_pr_notices();
    failing_pr(&h, "h1");
    h.service.send_pr_notices();
    assert_eq!(sent(&runtime).len(), 1);

    state(&h, SessionState::Idle);
    pr_of_issue(&h, 1, "h2", CiState::Passed);
    pr_of_issue(&h, 2, "h3", CiState::Failed);
    let (hooks, from, to) = (runtime.on_send.clone(), file.clone(), at_exit.clone());
    *lock(&runtime.on_send) = Some(Box::new(move || {
        *lock(&hooks) = Some(Box::new(move || {
            std::fs::copy(from, to).unwrap();
        }));
    }));
    *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
    h.service.send_pr_notices();
    assert_eq!(sent(&runtime).len(), 2, "{:?}", sent(&runtime));

    *lock(&h.service.pr_notices) = NoticeMemory::open(at_exit, now);
    state(&h, SessionState::Idle);
    h.service.send_pr_notices();
    let passed = |text: &String| text.contains("CI が通りました");
    assert!(!sent(&runtime).iter().any(passed), "{:?}", sent(&runtime));
}

/// 作業セッションに届いたか分からない知らせは、dot への控えを残せなかったら、残せるまで控えだけをやり直し、作業
/// セッションには送り直さない（#1624）。
#[test]
fn an_unconfirmed_pr_notice_retries_only_its_copy_for_the_dot() {
    let (h, runtime) = sending();
    let request = CreateCoordinatorRequest { project: project() };
    let dot = h.service.create_coordinator(request).unwrap().id;
    let dot = QueueTarget::Coordinator(dot);
    h.service.send_pr_notices();
    failing_pr(&h, "h1");
    *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
    h.fail_queue.store(true, Ordering::SeqCst);
    h.service.send_pr_notices();
    h.service.send_pr_notices();
    h.fail_queue.store(false, Ordering::SeqCst);
    assert_eq!((sent(&runtime).len(), outbox(&h, &dot)), (0, 0));

    h.service.send_pr_notices();
    h.service.send_pr_notices();
    assert_eq!((sent(&runtime).len(), outbox(&h, &dot)), (0, 1));
    let memory = lock(&h.service.pr_notices);
    assert_eq!(memory.loops().values().map(|r| r.rounds).sum::<u32>(), 1);
}

/// 送信と停止を同時に繰り返しても止まらず、停止が返ったあとに渡る発言は0件。
#[test]
fn nothing_is_sent_after_a_pause_has_returned_however_they_race() {
    let (h, runtime) = sending();
    let done = AtomicBool::new(false);
    let started = Instant::now();
    // 確認に落ちても、送る側のスレッドを終わらせる（待ち続けないように）。
    struct Finish<'a>(&'a AtomicBool);
    impl Drop for Finish<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    std::thread::scope(|threads| {
        let _finish = Finish(&done);
        for _ in 0..2 {
            threads.spawn(|| {
                let mut round = 0;
                while !done.load(Ordering::SeqCst) {
                    round += 1;
                    let _ = bot_send(&h, &format!("m{round}"));
                    notify(&h, vec![], &format!("n{round}"));
                }
            });
        }
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(2));
            h.service.bot_test_pause_now();
            let at_pause = (launches(&runtime), sent(&runtime).len());
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!((launches(&runtime), sent(&runtime).len()), at_pause);
            assert!(started.elapsed() < Duration::from_secs(120));
            // 停止は、ほかの処理がロックを放したときに進む。
            while h.service.bot_drive().unwrap() != BotPhase::Paused {
                assert!(started.elapsed() < Duration::from_secs(120));
            }
            h.service.bot_test_command(BotOperation::Resume);
        }
    });
    assert!(!sent(&runtime).is_empty());
}

fn origin(h: &Harness) -> Option<String> {
    let inner = lock(&h.service.inner);
    let table = deck_store::BotTable::SessionOrigins;
    inner.store.bot_doc(table, &session().0).unwrap()
}

/// 利用者が始めた会話も、bot の文を1度受けたら、停止中に利用者の会話として起こさない（#1455）。担当の bot を決めずに
/// 送った文でも、起動元の行に残る。
#[test]
fn a_session_that_took_a_bot_message_is_no_longer_the_users_alone() {
    let (h, runtime) = sending();
    assert!(h.service.user_may_run(&session()));
    assert!(origin(&h).is_none());
    assert!(matches!(bot_send(&h, "直して"), BotSent::Sent(_)));
    assert!(!h.service.user_may_run(&session()));
    let row = origin(&h).unwrap();
    assert!(row.contains(r#""bot":null"#) && row.contains(r#""bot_work":true"#));
    // 起動した bot が残っている行は、書き換えない。
    let by_dot = r#"{"session":"worker","bot":"dot-1","provider":null}"#;
    let write = |body: &str| {
        h.service
            .bot_write_session_origin(&session().0, body.into())
            .unwrap();
    };
    write(by_dot);
    state(&h, SessionState::Idle);
    assert!(matches!(bot_send(&h, "続けて"), BotSent::Sent(_)));
    assert_eq!(origin(&h).unwrap(), by_dot);
    // 残せなければ、渡さない。読めない行は書き換えない。
    write("{");
    state(&h, SessionState::Idle);
    let mut runtime_lock = lock(&h.service.runtime);
    let refused = h
        .service
        .bot_send_to_session(runtime_lock.as_mut(), &session(), "もう一度", &[]);
    drop(runtime_lock);
    assert!(refused.unwrap_err().message.contains("記録できない"));
    assert_eq!(sent(&runtime), ["直して", "続けて"]);
    assert_eq!(lock(&runtime.marks).len(), 2);
    assert_eq!(origin(&h).unwrap(), "{");
    assert!(!h.service.user_may_run(&session()));
}

/// 担当の bot がいる会話は、起動元の行がなくても、停止中に利用者の会話として起こさない（#1455）。
#[test]
fn a_session_assigned_to_a_bot_is_not_the_users_alone() {
    let (h, _) = sending();
    assert!(h.service.user_may_run(&session()));
    h.service
        .assign_worker(&session(), &CoordinatorId("dot-1".into()));
    assert!(origin(&h).is_none());
    assert!(!h.service.user_may_run(&session()));
}
