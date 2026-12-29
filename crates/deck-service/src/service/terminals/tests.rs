//! 外からは起こしにくいもの：時間が来たとき、ファイルを直に書き換えたとき、チェックポイントを戻している間、
//! サービスを止めるとき。要求から始まるものは `tests/api/terminals.rs`。

use futures_util::FutureExt;

use super::super::checkpoints::tests::{service, work_session};
use super::*;
use crate::terminal::lifecycle::{DETACHED_IDLE, IDLE, NOTICE};
use crate::terminal::pty::Next as Output;

const LONG: Duration = Duration::from_secs(20);

struct Deck {
    service: Arc<Service>,
    session: SessionId,
    worktree: tempfile::TempDir,
    data: tempfile::TempDir,
    _home: tempfile::TempDir,
}

fn person() -> Caller {
    Caller {
        actor: Actor::Person,
        login: None,
        from: None,
    }
}

fn token() -> Caller {
    Caller {
        actor: Actor::Token,
        ..person()
    }
}

impl Deck {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let service = Arc::new(service(home.path()));
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(worktree.path())
            .args(["init", "-q"])
            .status();
        assert!(status.unwrap().success());
        service
            .enable_session_diff(crate::DiffPlaces {
                roots: vec![worktree.path().to_path_buf()],
                bases: Default::default(),
            })
            .unwrap();
        service
            .enable_terminals(data.path(), Exclusions::for_home(home.path()))
            .unwrap();
        let session = work_session(&service, worktree.path());
        let deck = Self {
            service,
            session,
            worktree,
            data,
            _home: home,
        };
        deck.switch(true, true);
        deck
    }

    fn switch(&self, enabled: bool, agents: bool) {
        let settings = TerminalSettings { enabled, agents };
        self.service.switch_terminals(&person(), settings).unwrap();
    }

    fn try_open(&self, caller: &Caller) -> Result<Arc<Open>, ApiError> {
        let request = OpenTerminalRequest {
            session: self.session.clone(),
            cols: 80,
            rows: 24,
        };
        let opened = self.service.open_terminal(caller, &request)?;
        self.service.find_terminal(caller, &opened.id)
    }

    fn open(&self, caller: &Caller) -> Arc<Open> {
        self.try_open(caller).unwrap()
    }

    fn count(&self) -> usize {
        self.service.terminal_list(Actor::Person).terminals.len()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.data.path().join(TERMINAL_LOG_FILE)).unwrap()
    }
}

async fn gone(open: &Open) -> TerminalCloseReason {
    tokio::time::timeout(LONG, open.gone()).await.unwrap();
    open.why_closed(open.terminal.ended().await)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connected_terminal_is_told_before_it_is_closed_for_idling() {
    let deck = Deck::new();
    let open = deck.open(&person());
    let mut notices = open.notices();
    let (_, _, connection) = open.attach(person(), None, None).unwrap();
    let connected = Instant::now();
    open.tick(connected + IDLE - NOTICE - Duration::from_secs(5));
    assert!(!notices.has_changed().unwrap());
    open.tick(connected + IDLE - NOTICE + Duration::from_secs(5));
    let notice = notices.borrow_and_update().unwrap();
    assert_eq!(notice.0, TerminalCloseReason::Idle);
    assert!((100..=120).contains(&notice.1), "{notice:?}");
    // つながっている間は、切れているときの短い期限では閉じない。閉じるのは期限が来てから。
    assert_eq!(deck.count(), 1);
    open.tick(connected + IDLE + Duration::from_secs(5));
    assert_eq!(gone(&open).await, TerminalCloseReason::Idle);
    assert_eq!(deck.count(), 0);
    drop(connection);
    assert!(deck.log().contains(r#""closed":"idle""#), "{}", deck.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_nobody_comes_back_to_is_closed() {
    let deck = Deck::new();
    let open = deck.open(&person());
    let (_, first_view, first) = open.attach(person(), None, None).unwrap();
    let (_, _view, second) = open.attach(person(), None, None).unwrap();
    // 取られた画面が切れても、つながったまま。
    drop((first_view, first));
    assert!(open.summary().connected);
    open.tick(Instant::now() + DETACHED_IDLE + Duration::from_secs(5));
    assert_eq!(deck.count(), 1);
    drop(second);
    assert!(!open.summary().connected);
    open.tick(Instant::now() + DETACHED_IDLE - Duration::from_secs(5));
    assert_eq!(deck.count(), 1);
    open.tick(Instant::now() + DETACHED_IDLE + Duration::from_secs(5));
    assert_eq!(gone(&open).await, TerminalCloseReason::Detached);
}

/// ファイルを直に書き換えても効く。打とうとしたときにも見る。
#[tokio::test(flavor = "multi_thread")]
async fn the_switch_is_read_again_every_time() {
    let deck = Deck::new();
    let mine = deck.open(&person());
    let theirs = deck.open(&token());
    // 見張りが書きかけを読まないように、書き終えてから置き換える。
    let write = |text: &str| {
        let ready = deck.data.path().join("ready.json");
        std::fs::write(&ready, text).unwrap();
        std::fs::rename(ready, deck.data.path().join(TERMINAL_SETTINGS_FILE)).unwrap();
    };
    let (_, _, my_connection) = mine.attach(person(), None, None).unwrap();
    let (_, _, their_connection) = theirs.attach(token(), None, None).unwrap();
    write(r#"{"version":1,"enabled":true,"agents":false}"#);
    assert!(their_connection.type_in(b"touch typed\n").await.is_err());
    assert_eq!(gone(&theirs).await, TerminalCloseReason::SwitchedOff);
    // 閉じたあとには、つなげない。溜めた出力も渡さない。
    let late = theirs.attach(token(), None, None).err();
    assert_eq!(late, Some(TerminalCloseReason::SwitchedOff));
    assert!(my_connection.type_in(b"\n").await.is_ok());
    // 壊れたファイルは、切れているのと同じ。見張りが閉じる。
    write("{");
    assert_eq!(gone(&mine).await, TerminalCloseReason::SwitchedOff);
    assert!(!deck.worktree.path().join("typed").exists());
    let list = deck.service.terminal_list(Actor::Person);
    assert!(!list.available);
    assert!(list.reason.unwrap().contains("形が違う"));
}

/// 出力に `shown` が出るまで待つ。
async fn until(open: &Open, view: &mut View, shown: &str) {
    let mut seen = String::new();
    while !seen.contains(shown) {
        let next = tokio::time::timeout(LONG, view.next()).await;
        match next.unwrap_or_else(|_| panic!("{shown} が出ない: {seen}")) {
            Output::Output { start, bytes } => {
                view.ack(start + bytes.len() as u64);
                seen.push_str(&String::from_utf8_lossy(&bytes));
            }
            other => panic!("{shown} の前に終わった: {other:?}、{}", open.about.id),
        }
    }
}

/// 描き直しの途中で切れても、窓の大きさは元に戻る。取られた画面は、描き直させない。
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_redraw_does_not_leave_the_window_smaller() {
    let deck = Deck::new();
    let open = deck.open(&person());
    let (_, _, first) = open.attach(person(), None, None).unwrap();
    // 1つ小さくして待ち始めた所で捨てる。
    assert!(first.redraw().now_or_never().is_none());
    let (_, mut view, second) = open.attach(person(), None, None).unwrap();
    second
        .type_in(b"unset HISTFILE; trap 'echo wi''nch' WINCH; echo \"size=$(stty size)\"\n")
        .await
        .unwrap();
    until(&open, &mut view, "size=24 80").await;
    first.redraw().await;
    second.type_in(b"echo qui''et\n").await.unwrap();
    let mut seen = String::new();
    while !seen.contains("quiet") {
        let next = tokio::time::timeout(LONG, view.next()).await.unwrap();
        let Output::Output { bytes, .. } = next else {
            panic!("終わった")
        };
        seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert!(!seen.contains("winch"), "{seen}");
    second.redraw().await;
    second.type_in(b"\n").await.unwrap();
    until(&open, &mut view, "winch").await;
}

/// 取られた画面からは、つながりが残っていても、打つことも大きさを変えることもできない。
#[tokio::test(flavor = "multi_thread")]
async fn only_the_newest_screen_can_type() {
    let deck = Deck::new();
    let open = deck.open(&person());
    let (_, _, older) = open.attach(person(), None, None).unwrap();
    let untaken = tokio::time::timeout(Duration::from_millis(50), older.taken()).await;
    assert!(untaken.is_err());
    let (_, _, newer) = open.attach(person(), None, None).unwrap();
    tokio::time::timeout(LONG, older.taken()).await.unwrap();
    assert!(older.type_in(b"touch older\n").await.is_err());
    older.resize(10, 10);
    assert_eq!(lock(&open.link).size, Size { cols: 80, rows: 24 });
    newer.type_in(b"touch newer; exit\n").await.unwrap();
    assert_eq!(gone(&open).await, TerminalCloseReason::Shell);
    assert!(deck.worktree.path().join("newer").exists());
    assert!(!deck.worktree.path().join("older").exists());
}

/// 切ったことを残せなくても、開いているものは閉じる。
#[tokio::test(flavor = "multi_thread")]
async fn turning_it_off_closes_even_when_it_cannot_be_saved() {
    let deck = Deck::new();
    let open = deck.open(&person());
    std::fs::create_dir(deck.data.path().join("terminal.json.tmp")).unwrap();
    let off = TerminalSettings {
        enabled: false,
        agents: true,
    };
    let error = deck.service.switch_terminals(&person(), off).err().unwrap();
    assert_eq!(error.kind, ApiErrorKind::Internal);
    assert_eq!(gone(&open).await, TerminalCloseReason::SwitchedOff);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_does_not_open_while_files_are_being_put_back() {
    let deck = Deck::new();
    let real = deck.worktree.path().canonicalize().unwrap();
    lock(&deck.service.restoring).insert(real.clone());
    let refused = deck.try_open(&person()).err().unwrap();
    assert_eq!(refused.kind, ApiErrorKind::Conflict);
    assert_eq!(deck.count(), 0);
    lock(&deck.service.restoring).remove(&real);
    let open = deck.open(&person());
    open.close(CloseReason::Asked, None);
    gone(&open).await;
}

/// 見てから開き終わるまでに、書き換えは始まらない。書き換えの印は `runtime` を持って付ける。
#[tokio::test(flavor = "multi_thread")]
async fn it_waits_for_whoever_decides_what_uses_the_folder() {
    let deck = &Deck::new();
    let real = deck.worktree.path().canonicalize().unwrap();
    std::thread::scope(|scope| {
        let runtime = lock(&deck.service.runtime);
        let tokio = tokio::runtime::Handle::current();
        let opening = scope.spawn(move || {
            let _tokio = tokio.enter();
            deck.try_open(&person()).err()
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!opening.is_finished());
        lock(&deck.service.importing).insert(real);
        drop(runtime);
        let refused = opening.join().unwrap().unwrap();
        assert_eq!(refused.kind, ApiErrorKind::Conflict);
    });
    assert_eq!(deck.count(), 0);
}

/// 除くと決めたフォルダでは、作業セッションがあっても開かない。
#[tokio::test(flavor = "multi_thread")]
async fn it_does_not_open_in_an_excluded_folder() {
    let mut deck = Deck::new();
    let secret = deck.worktree.path().join("secret");
    std::fs::create_dir(&secret).unwrap();
    deck.session = work_session(&deck.service, &secret);
    // 作業セッションの worktree としては使える場所。
    deck.service.work_dir(&deck.session, "見る").unwrap();
    let other = tempfile::tempdir().unwrap();
    let excluded = Exclusions::for_home(other.path()).with_names(["secret".to_string()]);
    let terminals = Terminals {
        rules: deck.service.terminals().unwrap().rules.clone(),
        excluded,
        open: Mutex::default(),
    };
    let error = deck
        .service
        .terminal_place(&terminals, &deck.session)
        .err()
        .unwrap();
    assert_eq!(error.kind, ApiErrorKind::Forbidden);
    assert!(error.message.contains("出さない"), "{}", error.message);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cleanup_sees_an_open_worktree_as_in_use() {
    let deck = Deck::new();
    let state = |service: &Service| {
        let sessions = lock(&service.inner).store.state().unwrap().sessions;
        service.hold_for_terminals(sessions)[0].state
    };
    assert_eq!(state(&deck.service), SessionState::Idle);
    let open = deck.open(&person());
    assert_eq!(state(&deck.service), SessionState::Working);
    open.close(CloseReason::Asked, None);
    gone(&open).await;
    assert_eq!(state(&deck.service), SessionState::Idle);
}

/// 止めるときは、片付くまで待ち、そのあとは開かない。
#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_service_closes_every_terminal() {
    let deck = Deck::new();
    let opens = [deck.open(&person()), deck.open(&token())];
    let service = deck.service.clone();
    tokio::task::spawn_blocking(move || service.shutdown())
        .await
        .unwrap();
    for open in &opens {
        assert!(*open.gone.borrow());
        assert_eq!(gone(open).await, TerminalCloseReason::ServiceStopped);
    }
    assert_eq!(
        deck.log().matches(r#""closed":"service_stopped""#).count(),
        2
    );
    assert_eq!(
        deck.try_open(&person()).err().unwrap().kind,
        ApiErrorKind::Conflict
    );
}
