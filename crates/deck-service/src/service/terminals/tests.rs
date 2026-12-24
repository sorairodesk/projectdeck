//! 外からは起こしにくいもの：時間が来たとき、ファイルを直に書き換えたとき、チェックポイントを戻している間、
//! サービスを止めるとき。要求から始まるものは `tests/api/terminals.rs`。

use super::super::checkpoints::tests::{service, work_session};
use super::*;
use crate::terminal::lifecycle::{DETACHED_IDLE, IDLE, NOTICE};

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
    let (_, _, connection) = open.attach(person(), None, None);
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
    let (_, first_view, first) = open.attach(person(), None, None);
    let (_, _view, second) = open.attach(person(), None, None);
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
    let file = deck.data.path().join(TERMINAL_SETTINGS_FILE);
    std::fs::write(&file, r#"{"version":1,"enabled":true,"agents":false}"#).unwrap();
    assert!(theirs.type_in(b"touch typed\n").await.is_err());
    assert_eq!(gone(&theirs).await, TerminalCloseReason::SwitchedOff);
    assert!(mine.type_in(b"\n").await.is_ok());
    // 壊れたファイルは、切れているのと同じ。見張りが閉じる。
    std::fs::write(&file, "{").unwrap();
    assert_eq!(gone(&mine).await, TerminalCloseReason::SwitchedOff);
    assert!(!deck.worktree.path().join("typed").exists());
    let list = deck.service.terminal_list(Actor::Person);
    assert!(!list.available);
    assert!(list.reason.unwrap().contains("形が違う"));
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
