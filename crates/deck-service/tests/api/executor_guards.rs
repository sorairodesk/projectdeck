//! 作業フォルダの守り（#90）：前の Service が起こした Codex が、もう残っていないと確かめるまで、作業フォルダを使わせない。

use deck_agent::{
    ExecMode, FakeSupervisor, OutsideNote, ProcessState, StartedBy, StopPort, TreeState,
};
use deck_service::HostObserver;
use deck_store::{
    Attempt, BotControlStore, ExecutorGuard, ExecutorStore, MarkState, MessageEnd, MessageQueue,
    MessageStore, NewExecutorBinding, SendQueueStore, SessionReservation,
};

use crate::bot_boots::{Host, host, host_as, root, run_of};
use crate::common::*;
use crate::send_queue::marks::put;

/// 守りを知る最初の版（移行 V47）。
const GUARD_VERSION: u32 = 47;
/// 作業の作業フォルダ（[`harness_in_data_dir_as`] が用意する所）。
const WORK_DIR: &str = "/tmp/ws-work";
const A: &str = "/a.service";
const B: &str = "/b.service";

pub(crate) struct Place(pub(crate) tempfile::TempDir);

impl Place {
    pub(crate) fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub(crate) fn store(&self) -> SqliteStore {
        SqliteStore::open(StoreLocation {
            database: self.0.path().join("deck.sqlite3"),
            backup_dir: self.0.path().join("backups"),
        })
        .unwrap()
    }

    pub(crate) fn raw(&self, sql: &str) {
        let c = rusqlite::Connection::open(self.0.path().join("deck.sqlite3")).unwrap();
        c.execute_batch(sql).unwrap();
    }

    /// Service を起こす。停止ポートも、本物と同じ順でつなぐ。
    pub(crate) fn start(&self, host: &Arc<Host>) -> (Harness, StopPort) {
        self.start_as(host, false)
    }

    pub(crate) fn start_as(&self, host: &Arc<Host>, standby: bool) -> (Harness, StopPort) {
        let host: Arc<dyn HostObserver> = host.clone();
        let h = harness_in_data_dir_as(self.0.path(), host, standby);
        let port = StopPort::new(0);
        h.service.set_bot_stop_port(port.clone());
        (h, port)
    }

    /// 起動 `boot` の Service が、`dir` で Codex を起こしたことにする。
    fn reserve(&self, boot: u64, id: &str, dir: &str) {
        reserve_in(&mut self.store(), boot, id, dir);
    }

    fn guard(&self, id: &str) -> ExecutorGuard {
        let row = self.store().executor_binding(&SessionId(id.into()));
        row.unwrap().unwrap().guard
    }

    fn min_reader(&self) -> u32 {
        self.store().refresh_min_reader(at(T0)).unwrap()
    }

    /// Codex を `dir` で起こした Service が落ちた後にする。
    pub(crate) fn crash_with(&self, id: &str, dir: &str) {
        self.crash_after(id, dir, |_| {});
    }

    /// [`Self::crash_with`] の、落ちる前に `last` を行うもの。
    fn crash_after(&self, id: &str, dir: &str, last: impl FnOnce(&Harness)) {
        let (h, port) = self.start(&host("b1", ExecMode::Ready, A, 10));
        self.reserve(1, id, dir);
        port.register(run_of(id, StartedBy::Manual, FakeSupervisor::alive()))
            .unwrap();
        last(&h);
    }
}

/// 起動の記録が何も言わない前の Service が、`dir` に Codex を残したことにする。
pub(crate) fn leave_codex_in(store: &mut MemoryStore, dir: &str) {
    store.bot_boot_open(at(T0), &|_| "{}".into()).unwrap();
    reserve_in(store, 1, "c", dir);
}

fn reserve_in(store: &mut impl ExecutorStore, boot: u64, id: &str, dir: &str) {
    let reservation = SessionReservation {
        binding: NewExecutorBinding {
            session: SessionId(id.into()),
            route: "codex".into(),
            host_id: "host-1".into(),
            service_boot: boot,
            generation: format!("g-{id}"),
            workdir: dir.into(),
            worktree: None,
            codex_home: "/c".into(),
            codex_home_hash: "x".into(),
            profile: "p".into(),
            profile_version: "1".into(),
            permission_limit: "{}".into(),
        },
        events: vec![DeckEvent::SessionUpdated(codex(
            id,
            dir,
            SessionState::Working,
        ))],
        origin: None,
        first: None,
    };
    let made = store.reserve_session(at(T0), &reservation, None, &mut |_| unreachable!());
    made.unwrap();
}

fn codex(id: &str, dir: &str, state: SessionState) -> AgentSession {
    let mut session = session(id, state);
    session.provider = Provider::Codex;
    session.role = Some(SessionRole::Work);
    session.ownership = Ownership::Owned(OwnedProcess { pid: 7 });
    session.cwd = Some(dir.into());
    session
}

async fn saved(h: &Harness, id: &str) -> AgentSession {
    let sessions = h.state().await.sessions;
    let found = sessions.into_iter().find(|s| s.id.0 == id);
    found.unwrap_or_else(|| panic!("{id} がない"))
}

fn reason(session: &AgentSession) -> &str {
    &session.restart_handling.as_ref().unwrap().reason
}

/// 次の Service から見た、前の Service（[`Place::crash_with`]）の残り。
pub(crate) fn seeing(process: ProcessState, tree: TreeState) -> Arc<Host> {
    let now = host("b1", ExecMode::Ready, B, 20);
    now.show(process, &root(A, 10), tree);
    now
}

fn gone(host: &Host) {
    host.show(ProcessState::Ended, &root(A, 10), TreeState::Gone);
}

/// 前の Codex が `dir` に残っているかもしれない Deck。
pub(crate) struct Guarded {
    pub(crate) place: Place,
    host: Arc<Host>,
    port: StopPort,
}

impl Guarded {
    pub(crate) fn on(dir: &str) -> (Self, Harness) {
        let place = Place::new();
        place.crash_with("c", dir);
        let host = seeing(ProcessState::Ended, TreeState::Populated);
        let (h, port) = place.start(&host);
        h.service.poll_works().unwrap();
        (Self { place, host, port }, h)
    }

    /// 残っていた Codex が消え、守りが解けた。
    pub(crate) fn lift(&self, h: &Harness) {
        gone(&self.host);
        h.service.review_executor_guards();
        assert_eq!(self.place.guard("c"), ExecutorGuard::Reclaimed);
        let _ = &self.port;
    }
}

/// 守りの断りか。
pub(crate) async fn assert_guarded(response: Response) {
    let error = error(response, ApiErrorKind::Conflict).await;
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater), "{error:?}");
    assert!(error.message.contains("前の Codex"), "{}", error.message);
}

async fn start_in_work_dir(h: &Harness, k: &str) -> Result<SessionResponse, ApiError> {
    h.service.poll_works().unwrap();
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(1)),
        ..start_request(SessionRole::Work, k)
    };
    h.service.start_session(request, false)
}

fn refused(result: Result<SessionResponse, ApiError>) {
    let error = result.unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::Conflict);
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));
    assert!(error.message.contains("前の Codex"), "{}", error.message);
}

/// 前の Service の残りがないと分かったときだけ、公開の前に守りを解き、セッションを終わりにする。
#[tokio::test]
async fn a_guard_ends_at_the_start_only_when_nothing_is_left() {
    for (process, tree, ended) in [
        (ProcessState::Ended, TreeState::Gone, true),
        (ProcessState::Ended, TreeState::Empty, true),
        (ProcessState::Ended, TreeState::Populated, false),
        (ProcessState::Ended, TreeState::Unreadable, false),
        (ProcessState::Alive, TreeState::Gone, false),
        (ProcessState::Unreadable, TreeState::Gone, false),
    ] {
        let place = Place::new();
        place.crash_with("c", WORK_DIR);
        assert_eq!(place.min_reader(), GUARD_VERSION);
        let (h, _port) = place.start(&seeing(process, tree));
        let what = format!("{process:?} {tree:?}");
        let left = saved(&h, "c").await;
        if ended {
            assert_eq!(place.guard("c"), ExecutorGuard::Reclaimed, "{what}");
            assert_eq!(left.state, SessionState::Failed, "{what}");
            assert!(reason(&left).contains("再起動で終わった"));
            assert!(place.min_reader() < GUARD_VERSION, "{what}");
            start_in_work_dir(&h, "k").await.unwrap();
        } else {
            assert_eq!(place.guard("c"), ExecutorGuard::Live, "{what}");
            assert_eq!(left.state, SessionState::Unknown, "{what}");
            assert!(reason(&left).contains("まだ終わったと確かめられない"));
            assert_eq!(left.observed, None);
            assert_eq!(place.min_reader(), GUARD_VERSION, "{what}");
            refused(start_in_work_dir(&h, "k").await);
            assert!(h.launched().is_empty());
        }
    }
}

/// 残りが後で消えたら、見直しで1回だけ終わりにする。
#[tokio::test]
async fn a_later_review_ends_the_guard_once() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let now = seeing(ProcessState::Ended, TreeState::Populated);
    let (h, _port) = place.start(&now);
    let before = h.state().await.rev;
    h.service.review_executor_guards();
    assert_eq!(h.state().await.rev, before, "変わらなければ、何も書かない");
    let mut live = h.service.subscribe(Some(before)).unwrap();

    gone(&now);
    h.service.review_executor_guards();
    assert_eq!(saved(&h, "c").await.state, SessionState::Failed);
    assert_eq!(place.guard("c"), ExecutorGuard::Reclaimed);
    assert!(place.min_reader() < GUARD_VERSION);
    let mut told = Vec::new();
    while let Ok(event) = live.live.try_recv() {
        told.push(event.event.clone());
    }
    assert!(
        matches!(&told[..], [DeckEvent::SessionUpdated(s), DeckEvent::TimelineAppended(_)]
            if s.id.0 == "c" && s.state == SessionState::Failed),
        "{told:?}"
    );
    let after = h.state().await.rev;
    h.service.review_executor_guards();
    assert_eq!(h.state().await.rev, after);
    start_in_work_dir(&h, "k").await.unwrap();
}

/// ホストの名前でなく、起動の番号（`boot_id`）と観測で決める。名前は設定の値で、同じ PC でも変わる。
#[tokio::test]
async fn the_host_name_alone_never_ends_a_guard() {
    let ready = ExecMode::Ready;
    let (same, other) = ("cgroup:[1]", "cgroup:[2]");
    for (name, namespace, boot, left, ended) in [
        // PC を再起動した。
        ("host-1", same, "b2", true, true),
        // 名前だけを変えた。残りがあれば守る。
        ("host-2", same, "b1", true, false),
        ("host-2", same, "b1", false, true),
        // 別の PC か、名前を変えて再起動した。
        ("host-2", same, "b2", true, true),
        ("host-1", other, "b1", false, false),
    ] {
        let place = Place::new();
        place.crash_with("c", WORK_DIR);
        let now = host_as(name, namespace, boot, ready, B, 20);
        let tree = if left {
            TreeState::Populated
        } else {
            TreeState::Gone
        };
        now.show(ProcessState::Ended, &root(A, 10), tree);
        let (h, _port) = place.start(&now);
        let expected = if ended {
            ExecutorGuard::Reclaimed
        } else {
            ExecutorGuard::Live
        };
        assert_eq!(
            place.guard("c"),
            expected,
            "{name} {namespace} {boot} {left}"
        );
        if name == "host-2" && boot == "b2" {
            assert!(reason(&saved(&h, "c").await).contains("別の PC"));
        }
    }
}

/// 起動の記録が欠けていれば、別の PC に見えても守る。
#[tokio::test]
async fn a_boot_record_that_does_not_say_enough_keeps_the_guard() {
    for sql in [
        "UPDATE bot_service_boots SET body = json_remove(body, '$.host_id')",
        "UPDATE bot_service_boots SET body = json_remove(body, '$.boot_id')",
        "UPDATE bot_service_boots SET body = 'x'",
        "DELETE FROM bot_service_boots",
    ] {
        let place = Place::new();
        place.crash_with("c", WORK_DIR);
        place.raw(sql);
        let now = host_as("host-2", "cgroup:[1]", "b2", ExecMode::Ready, B, 20);
        gone(&now);
        let (h, _port) = place.start(&now);
        assert_eq!(place.guard("c"), ExecutorGuard::Live, "{sql}");
        refused(start_in_work_dir(&h, "k").await);
    }
}

/// 別の端末の実行が残っているかもしれなくても、サービスの PC の分が終わっていれば解く。終わったと言えなければ守る。
#[tokio::test]
async fn runs_on_another_device_do_not_hold_the_guard() {
    let forget = "UPDATE bot_service_boots SET body = json_remove(body, '$.boot_id')";
    for (name, boot, tree, sql, ended) in [
        ("host-1", "b1", TreeState::Gone, "", true),
        ("host-1", "b1", TreeState::Populated, "", false),
        // 別の PC。
        ("host-2", "b2", TreeState::Populated, "", true),
        // 別の PC かが分からない。
        ("host-2", "b2", TreeState::Gone, forget, false),
    ] {
        let place = Place::new();
        {
            let (_h, port) = place.start(&host("b1", ExecMode::Ready, A, 10));
            place.reserve(1, "c", WORK_DIR);
            port.register(run_of("c", StartedBy::Manual, FakeSupervisor::alive()))
                .unwrap();
            port.record_outside("far", 1, OutsideNote::Runs { bot: true })
                .unwrap();
        }
        place.raw(sql);
        let now = host_as(name, "cgroup:[1]", boot, ExecMode::Ready, B, 20);
        now.show(ProcessState::Ended, &root(A, 10), tree);
        let (_h, _port) = place.start(&now);
        let expected = if ended {
            ExecutorGuard::Reclaimed
        } else {
            ExecutorGuard::Live
        };
        assert_eq!(place.guard("c"), expected, "{name} {boot} {tree:?} {sql}");
    }
}

/// 予約した直後（まだ起こしていない）に落ちたなら、何も読めなくても残っていない。
#[tokio::test]
async fn a_reservation_that_never_ran_is_ended() {
    let place = Place::new();
    {
        let (_h, _port) = place.start(&host("b1", ExecMode::Ready, A, 10));
        place.reserve(1, "c", WORK_DIR);
    }
    let (h, _port) = place.start(&host("b1", ExecMode::Ready, B, 20));
    assert_eq!(place.guard("c"), ExecutorGuard::Reclaimed);
    assert_eq!(saved(&h, "c").await.state, SessionState::Failed);
}

/// 守りを解くだけで、もう終わっているセッションの終わり方は書き換えない。
#[tokio::test]
async fn a_finished_session_keeps_how_it_ended() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let done = codex("c", WORK_DIR, SessionState::Done);
    place
        .store()
        .commit(at(T0), vec![DeckEvent::SessionUpdated(done)])
        .unwrap();
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Gone));
    assert_eq!(place.guard("c"), ExecutorGuard::Reclaimed);
    let left = saved(&h, "c").await;
    assert_eq!(left.state, SessionState::Done);
    assert_eq!(left.restart_handling, None);
}

/// Track が終わっていても、残っているかもしれない間は、正常に終わったことにしない。
#[tokio::test]
async fn a_guarded_session_is_not_settled_with_its_track() {
    let (guard, h) = Guarded::on(WORK_DIR);
    let done = CreateTrackRequest {
        column: Column::Done,
        ..new_track("終わったもの", vec![], "done")
    };
    let track: Track = read(h.post("/v2/tracks", &done).await).await;
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Track(track.id),
        session: SessionId("c".into()),
    })]);
    h.service.tick_coordinators();
    assert_eq!(saved(&h, "c").await.state, SessionState::Unknown);
    guard.lift(&h);
    assert_eq!(saved(&h, "c").await.state, SessionState::Failed);
}

/// 起動ごとに決める。同じフォルダに残りが1つでもあれば、使わせない。
#[tokio::test]
async fn each_boot_is_judged_by_itself() {
    let place = Place::new();
    place.crash_with("first", WORK_DIR);
    {
        let (_h, port) = place.start(&host("b1", ExecMode::Ready, B, 20));
        place.reserve(2, "second", WORK_DIR);
        port.register(run_of("second", StartedBy::Manual, FakeSupervisor::alive()))
            .unwrap();
    }
    let now = host("b1", ExecMode::Ready, "/c.service", 30);
    now.show(ProcessState::Ended, &root(A, 10), TreeState::Populated);
    now.show(ProcessState::Ended, &root(B, 20), TreeState::Gone);
    let (h, _port) = place.start(&now);
    assert_eq!(place.guard("first"), ExecutorGuard::Live);
    assert_eq!(place.guard("second"), ExecutorGuard::Reclaimed);
    refused(start_in_work_dir(&h, "k").await);
    gone(&now);
    h.service.review_executor_guards();
    start_in_work_dir(&h, "k").await.unwrap();
}

/// 待機の起動は、残っていなくても確かめず、書かない。
#[tokio::test]
async fn a_standby_keeps_every_guard_and_writes_nothing() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let (h, _port) = place.start_as(&seeing(ProcessState::Ended, TreeState::Gone), true);
    h.service.review_executor_guards();
    assert_eq!(place.guard("c"), ExecutorGuard::Live);
    assert_eq!(place.min_reader(), GUARD_VERSION);
    assert!(h.service.is_guarded(std::path::Path::new(WORK_DIR)));
}

/// 保存先の写しで（待機でなく）起こしても、本番が動いていれば守り、本番の保存先は変えない。
#[tokio::test]
async fn a_copy_of_the_store_keeps_the_guard_while_production_runs() {
    let place = Place::new();
    let (_production, port) = place.start(&host("b1", ExecMode::Ready, A, 10));
    place.reserve(1, "c", WORK_DIR);
    port.register(run_of("c", StartedBy::Manual, FakeSupervisor::alive()))
        .unwrap();
    let copy = Place::new();
    let target = copy.0.path().join("deck.sqlite3");
    place.raw(&format!("VACUUM INTO '{}'", target.display()));
    let (_h, _port) = copy.start(&seeing(ProcessState::Alive, TreeState::Populated));
    assert_eq!(copy.guard("c"), ExecutorGuard::Live);
    assert_eq!(place.guard("c"), ExecutorGuard::Live);
    let sessions = place.store().state().unwrap().sessions;
    assert_eq!(sessions[0].state, SessionState::Working);
}

/// 終わったことを書けなければ、起動は続け、守ったままにする。書けるようになった回に終わりにする。
#[tokio::test]
async fn a_guard_that_cannot_be_ended_yet_stays() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    place.raw(
        "CREATE TRIGGER broken BEFORE UPDATE ON executor_bindings
         BEGIN SELECT RAISE(ABORT, 'x'); END;",
    );
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Gone));
    assert_eq!(saved(&h, "c").await.state, SessionState::Unknown);
    refused(start_in_work_dir(&h, "k").await);
    place.raw("DROP TRIGGER broken");
    h.service.review_executor_guards();
    assert_eq!(saved(&h, "c").await.state, SessionState::Failed);
    start_in_work_dir(&h, "k").await.unwrap();
}

/// 起動をくり返しても、守っている間は同じことを書かない。
#[tokio::test]
async fn a_second_restart_tells_nothing_new() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let left = || seeing(ProcessState::Ended, TreeState::Populated);
    let first = place.start(&left()).0.state().await.rev;
    let second = place.start(&left()).0.state().await.rev;
    assert_eq!(first, second);
}

/// 開いていた Codex の権限の確認は閉じるだけで、再開するかは聞かない。Claude の分は今までどおり聞く。
#[tokio::test]
async fn a_lost_codex_confirmation_is_closed_without_asking_to_resume() {
    for state in [TreeState::Gone, TreeState::Populated] {
        let place = Place::new();
        place.crash_with("c", WORK_DIR);
        let mut claude = codex("claude", "/tmp", SessionState::WaitingPermission);
        claude.provider = Provider::ClaudeCode;
        place
            .store()
            .commit(
                at(T0),
                vec![
                    DeckEvent::SessionUpdated(claude),
                    DeckEvent::AttentionOpened(permission("p1", "c")),
                    DeckEvent::AttentionOpened(permission("p2", "claude")),
                ],
            )
            .unwrap();
        let (h, _port) = place.start(&seeing(ProcessState::Ended, state));
        let open = h.state().await.attention;
        let of = |id: &str| {
            let mine = open
                .iter()
                .filter(|a| a.session == Some(SessionId(id.into())));
            mine.count()
        };
        assert_eq!((of("c"), of("claude")), (0, 1), "{open:?}");
        assert_ne!(open[0].id.0, "a-p2");
    }
}

/// 前の実行の Codex には、手すきでもドレイン中でも、ためた発言があっても、ためずに断る。
#[tokio::test]
async fn a_guarded_session_takes_no_messages() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let id = SessionId("c".into());
    let target = deck_store::QueueTarget::Session(id.clone());
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Populated));
    let send = |k: &str| h.service.send_message(&id, say("続き", k), false);
    let refused = |result: Result<SendOutcome, ApiError>| {
        let error = result.unwrap_err();
        assert_eq!(error.hint, Some(ApiErrorHint::NewSession), "{error:?}");
        assert!(error.message.contains("再開できない"), "{}", error.message);
        assert!(!error.message.contains("fork"));
    };
    refused(send("k1"));
    let waiting = deck_store::QueuedRecord {
        id: QueuedMessageId("q".into()),
        target: target.clone(),
        text: "前の".into(),
        queued_at: at(T0),
    };
    place.store().put_queued_message(&waiting).unwrap();
    refused(send("k2"));
    h.service.start_drain(600, false).unwrap();
    refused(send("k3"));
    assert_eq!(place.store().queued_messages(&target).unwrap().len(), 1);
    assert!(h.launched().is_empty());
}

/// 残っているかもしれない Codex の会話は、閉じるよう頼まれても、わけを返して断る（#1202）。守りの行がないものも同じ。
#[tokio::test]
async fn a_codex_that_may_be_left_is_not_closed() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let lost = codex("lost", "/x", SessionState::Unknown);
    let events = vec![DeckEvent::SessionUpdated(lost)];
    place.store().commit(at(T0), events).unwrap();
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Populated));
    for (id, hint) in [("c", Some(ApiErrorHint::RetryLater)), ("lost", None)] {
        let refused = h.service.close_session(&SessionId(id.into())).unwrap_err();
        assert_eq!(refused.kind, ApiErrorKind::Conflict, "{id}");
        assert_eq!(refused.hint, hint, "{id}");
        assert!(refused.message.contains("閉じられない"), "{id}");
        assert_eq!(saved(&h, id).await.state, SessionState::Unknown, "{id}");
    }
    assert_eq!(place.guard("c"), ExecutorGuard::Live);
}

/// 終わる途中の Codex のフォルダで起こせなかったときは、待てば直る断りにし、同じ鍵で送り直せる。
#[tokio::test]
async fn a_folder_being_cleared_is_said_to_be_ready_soon() {
    let (h, _app, id) = crate::waiting::working().await;
    h.emit(vec![crate::limit_move::in_state(&id, SessionState::Idle)]);
    let send = || h.service.send_message(&id, say("続き", "k"), false);
    let reclaiming = deck_agent::FencedWhy::Reclaiming;
    h.runtime.0.lock().unwrap().fail_send = Some(deck_agent::AgentError::Fenced(reclaiming));
    let error = send().unwrap_err();
    assert_eq!(error.message, reclaiming.to_string());
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));
    let kind = approval_kinds::RECLAIMING;
    assert_eq!(error.approval_kind.as_deref(), Some(kind));
    let sent = h.sent().len();
    assert!(!send().unwrap().duplicate);
    assert_eq!(h.sent().len(), sent + 1);
}

/// bot の発言も、前の Codex には断り、守っているフォルダの Claude には、待っている分も含めて守りが解けてから渡す。
#[tokio::test]
async fn bot_messages_wait_for_a_guarded_folder() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let (guard, h) = Guarded::on(&cwd);
    let app = crate::dot::set_up_dot(&h, "1").await;
    let track = card_of(&h.state().await, 1).track.id;
    let mut claude = codex("claude", &cwd, SessionState::Unknown);
    claude.provider = Provider::ClaudeCode;
    h.emit(vec![DeckEvent::SessionUpdated(claude)]);
    let bound = ["c", "claude"].map(|id| {
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.clone()),
            session: SessionId(id.into()),
        })
    });
    h.emit(bound.to_vec());
    for (id, why) in [("c", "再開できない"), ("claude", "前の Codex")] {
        let message = serde_json::json!({ "session": id, "text": "bot から" });
        let (failed, text) = tool(&app, "project-p", "send_to_session", message).await;
        assert!(failed && text.contains(why), "{id} {text}");
    }
    let claude = SessionId("claude".into());
    let waiting = deck_store::QueuedRecord {
        id: QueuedMessageId("q".into()),
        target: deck_store::QueueTarget::Session(claude.clone()),
        text: "待っていた".into(),
        queued_at: at(T0),
    };
    guard.place.store().put_queued_message(&waiting).unwrap();
    let round = || {
        h.advance(600);
        h.service.tick_coordinators();
        h.sent_to(&claude).len()
    };
    assert_eq!((round(), round()), (0, 0));
    guard.lift(&h);
    assert_eq!((round(), round()), (1, 1), "{:?}", h.sent());
}

/// 守りの行がない Codex のセッションは、動いていたものだけを終わりにする。
#[tokio::test]
async fn a_codex_session_without_a_guard_is_ended_unless_already_lost() {
    let place = Place::new();
    drop(place.start(&host("b1", ExecMode::Ready, A, 10)));
    let states = [
        ("w", SessionState::Working, SessionState::Failed),
        ("i", SessionState::Idle, SessionState::Failed),
        ("u", SessionState::Unknown, SessionState::Unknown),
        ("d", SessionState::Done, SessionState::Done),
    ];
    let events = states.map(|(id, state, _)| DeckEvent::SessionUpdated(codex(id, "/x", state)));
    place.store().commit(at(T0), events.to_vec()).unwrap();
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Gone));
    for (id, _, expected) in states {
        let left = saved(&h, id).await;
        assert_eq!(left.state, expected, "{id}");
        assert_eq!(
            left.restart_handling.is_some(),
            expected == SessionState::Failed
        );
    }
}

/// 守りの間に bot を止めると、残りが消えたところで「停止中」になる。
#[tokio::test]
async fn a_pause_during_a_guard_finishes_when_the_leftover_is_gone() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let now = seeing(ProcessState::Ended, TreeState::Populated);
    let (h, _port) = place.start(&now);
    pause_bot(&h);
    h.service.bot_drive().unwrap();
    let status = h.service.bot_status().unwrap();
    let left: Vec<_> = status
        .unresolved
        .iter()
        .map(|u| u.target.as_str())
        .collect();
    assert_eq!(left, ["service-boot:1"]);
    gone(&now);
    h.service.review_executor_guards();
    h.service.bot_drive().unwrap();
    let status = h.service.bot_status().unwrap();
    assert_eq!(status.phase, BotPhase::Paused, "{status:?}");
}

/// bot には、再開できるものとして見せない。
#[tokio::test]
async fn the_dot_is_not_told_that_a_guarded_session_can_be_resumed() {
    let place = Place::new();
    place.crash_with("c", WORK_DIR);
    let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Populated));
    let mut claude = codex("claude", "/tmp", SessionState::Unknown);
    claude.provider = Provider::ClaudeCode;
    h.service.poll_works().unwrap();
    let track = card_of(&h.state().await, 1).track.id;
    let bound = ["c", "claude"].map(|id| {
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.clone()),
            session: SessionId(id.into()),
        })
    });
    h.emit(vec![DeckEvent::SessionUpdated(claude)]);
    h.emit(bound.to_vec());
    let app = mcp_router(h.service.clone());
    let (_, text) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let sessions = listed["sessions"].as_array().unwrap();
    let resumable = |id: &str| {
        let found = sessions.iter().find(|s| s["id"] == id).unwrap();
        found.get("resumable").is_some()
    };
    assert!(!resumable("c"));
    assert!(resumable("claude"));
}

/// サービスを止めても、Codex に続きを頼む記録は残さない。途中で切ったものは、落ちたときと同じ終わりにして、どれにも
/// 終わったわけを残す。先に終わっていたものは変えない。
#[tokio::test]
async fn a_shutdown_never_asks_codex_to_continue() {
    for state in [
        SessionState::Working,
        SessionState::WaitingInput,
        SessionState::WaitingPermission,
        SessionState::Idle,
        SessionState::Failed,
    ] {
        let place = Place::new();
        let (id, why) = {
            let (h, _port) = place.start(&host("b1", ExecMode::Ready, A, 10));
            let id = start_in_work_dir(&h, "k").await.unwrap().session.id;
            h.emit(vec![
                DeckEvent::SessionUpdated(codex(&id.0, WORK_DIR, state)),
                DeckEvent::AttentionOpened(permission("p", &id.0)),
            ]);
            let (closed, expected, told) = match state {
                SessionState::Failed => (state, state, false),
                SessionState::Idle => (SessionState::Done, SessionState::Done, true),
                _ => (SessionState::Done, SessionState::Failed, true),
            };
            {
                let mut runtime = h.runtime.0.lock().unwrap();
                runtime.silent_start = true;
                let ended = DeckEvent::SessionUpdated(codex(&id.0, WORK_DIR, closed));
                runtime.on_close.insert(id.clone(), vec![ended]);
            }
            h.service.shutdown();
            let kept = saved(&h, &id.0).await;
            assert_eq!(kept.state, expected, "{state:?}");
            let why = kept.restart_handling.map(|handled| handled.reason);
            let gone = why.as_deref().is_some_and(|why| why.contains("終わった"));
            assert_eq!(gone, told, "{state:?} {why:?}");
            (id, why)
        };
        let (h, _port) = place.start(&seeing(ProcessState::Ended, TreeState::Gone));
        let paused = saved(&h, &id.0).await.paused_for_update;
        assert_eq!(paused, None, "{state:?}");
        let asks = h.state().await.attention;
        assert!(asks.is_empty(), "{state:?} {asks:?}");
        h.service.tick_coordinators();
        h.service.tick_coordinators();
        assert!(h.launched().is_empty(), "{state:?}");
        assert!(h.sent().is_empty(), "{state:?}");
        let handled = saved(&h, &id.0).await.restart_handling;
        assert_eq!(handled.map(|handled| handled.reason), why, "{state:?}");
    }
}

/// 終わらせている途中に Deck が落ちた会話には、再起動で終わったのではないと分かるわけを残す。守っている間に、もう一度
/// 起き直しても変わらない（#2173）。
#[tokio::test]
async fn an_ending_codex_says_so_after_a_crash() {
    for at_once in [true, false] {
        let place = Place::new();
        place.crash_after("c", WORK_DIR, |h| {
            let ending = codex("c", WORK_DIR, SessionState::Interrupted);
            h.emit(vec![DeckEvent::SessionUpdated(ending)]);
        });
        let left = seeing(ProcessState::Ended, TreeState::Populated);
        for _ in 0..if at_once { 0 } else { 2 } {
            let (h, _port) = place.start(&left);
            let kept = saved(&h, "c").await;
            assert_eq!(kept.state, SessionState::Unknown);
            let why = reason(&kept);
            assert!(why.contains("終わらせている途中") && why.contains("確かめられない"));
        }
        gone(&left);
        let (h, _port) = place.start(&left);
        let ended = saved(&h, "c").await;
        assert_eq!(ended.state, SessionState::Failed);
        let why = reason(&ended);
        let told = why.starts_with("終わらせている途中に Deck が止まった。Codex");
        assert!(told, "{at_once} {why}");
    }
}

/// 新しく始める作業は、守っているフォルダと同じ・その中・その外側・リンク越しの、どれでも断る。
#[tokio::test]
async fn every_overlap_with_a_guarded_folder_stops_a_new_session() {
    std::fs::create_dir_all(WORK_DIR).unwrap();
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("link");
    std::os::unix::fs::symlink(WORK_DIR, &link).unwrap();
    let through = link.to_string_lossy().into_owned();
    let deeper = link.join("まだない").to_string_lossy().into_owned();
    let inside = format!("{WORK_DIR}/sub");
    for (dir, blocked) in [
        (WORK_DIR, true),
        (&inside, true),
        ("/tmp", true),
        (&through, true),
        (&deeper, true),
        ("/tmp/ws-work-other", false),
        ("/tmp/ws-wor", false),
    ] {
        let (guard, h) = Guarded::on(dir);
        let first = start_in_work_dir(&h, "k").await;
        if blocked {
            refused(first);
            assert!(h.launched().is_empty(), "{dir}");
            guard.lift(&h);
            start_in_work_dir(&h, "k").await.unwrap();
        } else {
            first.unwrap();
        }
        assert_eq!(h.launched().len(), 1, "{dir}");
    }
}

/// 前の実行の Claude の会話は、同じフォルダの守りが解ければ、起こし直せる。
#[tokio::test]
async fn a_claude_conversation_resumes_once_its_folder_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_string_lossy().into_owned();
    let (guard, h) = Guarded::on(&cwd);
    let other = tempfile::tempdir().unwrap();
    for (id, dir) in [("claude", dir.path()), ("free", other.path())] {
        let mut left = codex(id, &dir.to_string_lossy(), SessionState::Unknown);
        left.provider = Provider::ClaudeCode;
        h.emit(vec![DeckEvent::SessionUpdated(left)]);
    }
    let send = |id: &str| (format!("/v2/sessions/{id}/messages"), say("続き", id));
    let (path, body) = send("free");
    read::<SendOutcome>(h.post(&path, &body).await).await;
    assert_eq!(h.launched().len(), 1);
    let (path, body) = send("claude");
    assert_guarded(h.post(&path, &body).await).await;
    assert_eq!(h.launched().len(), 1);
    guard.lift(&h);
    read::<SendOutcome>(h.post(&path, &body).await).await;
    assert_eq!(h.launched().len(), 2);
}

/// チェックポイントへは、守りが解けるまで戻さない。
#[tokio::test]
async fn a_checkpoint_is_not_restored_over_a_guarded_folder() {
    let places = tempfile::tempdir().unwrap();
    let repo = places.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "t"],
        &["config", "user.email", "t@example.com"],
        &["commit", "-q", "--allow-empty", "-m", "base"],
    ] {
        let mut git = std::process::Command::new("git");
        assert!(
            git.arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let (guard, h) = Guarded::on(&repo.to_string_lossy());
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![places.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut idle = codex(&id.0, &repo.to_string_lossy(), SessionState::Idle);
    idle.provider = Provider::ClaudeCode;
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
    let list = format!("/v2/sessions/{id}/checkpoints");
    let file = repo.join("a");
    std::fs::write(&file, "前").unwrap();
    let make = CreateCheckpointRequest {
        label: None,
        idempotency_key: key("cp"),
    };
    let made: Checkpoint = read(h.post(&list, &make).await).await;
    std::fs::write(&file, "後").unwrap();
    let restore = RestoreCheckpointRequest {
        confirm: true,
        idempotency_key: key("r"),
    };
    let path = format!("{list}/{}/restore", made.number);
    assert_guarded(h.post(&path, &restore).await).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "後");
    guard.lift(&h);

    // 終わった Codex に残った発言は、もう渡らないので止めない。動いている Claude の分は、今までどおり止める。
    let target = |id: &str| deck_store::QueueTarget::Session(SessionId(id.into()));
    let waiting = |id: &str| deck_store::QueuedRecord {
        id: QueuedMessageId(format!("q-{id}")),
        target: target(id),
        text: "続き".into(),
        queued_at: at(T0),
    };
    let mut other = codex("other", &repo.to_string_lossy(), SessionState::Unknown);
    other.provider = Provider::ClaudeCode;
    h.emit(vec![DeckEvent::SessionUpdated(other)]);
    let mut store = guard.place.store();
    store.put_queued_message(&waiting("other")).unwrap();
    error(h.post(&path, &restore).await, ApiErrorKind::Conflict).await;
    store
        .remove_queued_message(&QueuedMessageId("q-other".into()))
        .unwrap();
    store.put_queued_message(&waiting("c")).unwrap();
    // 動いている Codex が受け付けなかった発言は、待っても渡らないので、どうするかを言う。
    let dir = repo.to_string_lossy();
    for who in ["other", &id.0] {
        let on = SessionId(who.into());
        h.emit(vec![DeckEvent::SessionUpdated(codex(
            who,
            &dir,
            SessionState::Idle,
        ))]);
        let message = put(&mut store, &on, MessageQueue::User, "r");
        let attempt = Attempt {
            generation: "g".into(),
            attempt: "a1".into(),
        };
        for state in [None, Some(MarkState::Sending), Some(MarkState::Rejected)] {
            // 渡している途中の発言は、待てば片付く。
            let rejected = state == Some(MarkState::Rejected);
            let what = match rejected {
                false => "送る順番を待っている発言",
                true => "受け付けられなかった発言",
            };
            match state {
                None => {}
                Some(MarkState::Rejected) => {
                    let no = MessageEnd::Rejected("だめ".into());
                    let ended = store.finish_message(at(T0), &message, &attempt, &no);
                    assert!(ended.unwrap());
                }
                Some(_) => {
                    let started = store.start_message(at(T0), &message, &attempt);
                    assert!(started.unwrap().is_some());
                }
            }
            let refused = error(h.post(&path, &restore).await, ApiErrorKind::Conflict).await;
            assert!(refused.message.contains(what), "{refused:?}");
            assert_eq!(refused.message.contains("もう一度送るか"), rejected);
            assert_eq!(refused.message.contains("別のセッション"), who == "other");
        }
        store.remove_queued_message(&message.id).unwrap();
    }
    read::<RestoreCheckpointOutcome>(h.post(&path, &restore).await).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "前");
}

/// スレッドの会話も、守っているフォルダでは始めず、起こし直さない。
#[tokio::test]
async fn a_thread_waits_for_a_guarded_folder() {
    let place = Place::new();
    let created = {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, A, 10));
        h.service.poll_works().unwrap();
        let request = |k: &str| CreateTextThreadRequest {
            idempotency_key: key(k),
            title: String::new(),
            body: "本文".into(),
            author: None,
            anchor: Some(ThreadAnchor {
                channel: ChannelRef::Project(ProjectId("p".into())),
                message: None,
            }),
        };
        let mut paths = Vec::new();
        for k in ["old", "new"] {
            let response = h.post("/v2/projects/p/threads", &request(k)).await;
            let made: NewThread = read(response).await;
            paths.push(format!("/v2/threads/{}/messages", made.thread.0));
        }
        // 1つはもう話していて、もう1つはこれから。
        let first = h.post(&paths[0], &say("どう直す", "m1")).await;
        let first: ThreadSendOutcome = read(first).await;
        let mut idle = codex(&first.session.0, "/tmp/ws", SessionState::Idle);
        idle.provider = Provider::ClaudeCode;
        idle.role = Some(SessionRole::Chat);
        h.emit(vec![DeckEvent::SessionUpdated(idle)]);
        place.reserve(1, "c", "/tmp/ws");
        port.register(run_of("c", StartedBy::Manual, FakeSupervisor::alive()))
            .unwrap();
        paths
    };
    let now = seeing(ProcessState::Ended, TreeState::Populated);
    let (h, _port) = place.start(&now);
    for path in &created {
        assert_guarded(h.post(path, &say("続き", "m2")).await).await;
    }
    assert!(h.launched().is_empty());
    gone(&now);
    h.service.review_executor_guards();
    for (done, path) in created.iter().enumerate() {
        let response = h.post(path, &say("続き", &format!("m3-{done}"))).await;
        read::<ThreadSendOutcome>(response).await;
        assert_eq!(h.launched().len(), done + 1);
    }
}
