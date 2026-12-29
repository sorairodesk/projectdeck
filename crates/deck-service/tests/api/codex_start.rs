//! 利用者が Codex で作業を始める（#90）。本物の検査と [`ProcessPool`] をつなぎ、子プロセスだけを偽物にする。

#[path = "../../../deck-agent/tests/codex_support/mod.rs"]
pub(crate) mod codex_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::time::{Duration, Instant};

use codex_support::{Launcher, Opts, Place, World, launcher, runtime_for};
use deck_agent::{
    ClaudeRuntime, CodexDenial, CodexDesk, LaunchPreparationError, PoolLimits, ProcessPool,
    RoutedRuntime, StopPort, Supervision,
};
use deck_api::approval_kinds as kinds;
use deck_service::codex_copy::{CodexCopies, CopyError};
use deck_service::codex_workshop::{CodexWorkshop, End, Outcome};
use deck_service::{CodexGate, CodexPort};
use deck_store::{
    ExecutorBinding, ExecutorGuard, ExecutorStore, MarkState, MessageQueue, MessageStore,
    QueueTarget,
};

use crate::bot_control::pause;
use crate::common::*;
use crate::dot::set_up_dot;
use crate::duet::duet_tool;
use crate::executor_guards::Guarded;
use crate::gateway::{agent_token, enable_cloud, gateway_tool};
use crate::limit_move::{FULL, Login, TEAM_FIRST};
use crate::schedules::{add_waking, tick};
use crate::send_queue::marks::{mark_in, put};
use crate::start_queue::{
    OpenCli, choose_mac, open_queue, start, started_session, track_id, wait_after_done,
};
use crate::start_while_paused::{asked, bearer, cookie, lock_api, screen, tailscale, token};

/// 無操作の会話を止めるまでの秒数。
const IDLE: i64 = 900;

type Step = Box<dyn FnOnce() -> std::io::Result<()> + Send>;

/// 本物の検査に、試験の仕掛けを足したもの。
pub(crate) struct Gate {
    desk: CodexDesk,
    deny: Mutex<Option<LaunchPreparationError>>,
    /// 設定を書く直前（予約の後）に、1回だけ行う。
    before_configure: Mutex<Option<Step>>,
}

impl Gate {
    fn new(files: &Place) -> Self {
        let root = files.0.join("root");
        let desk = CodexDesk::with_profile(files.profile(), &root, Supervision::ExecutionUnit);
        Self {
            desk: desk.unwrap(),
            deny: Mutex::default(),
            before_configure: Mutex::default(),
        }
    }
}

impl CodexGate for Gate {
    fn examine(&self, spec: &LaunchSpec) -> Result<String, CodexDenial> {
        match *self.deny.lock().unwrap() {
            Some(why) => Err(CodexDenial {
                why,
                inputs: Vec::new(),
            }),
            None => CodexGate::examine(&self.desk, spec),
        }
    }

    fn configure(&self, spec: &LaunchSpec) -> std::io::Result<()> {
        if let Some(step) = self.before_configure.lock().unwrap().take() {
            step()?;
        }
        self.desk.configure(spec)
    }

    fn record(&self, spec: &LaunchSpec, id: SessionId, host: HostId) -> AgentSession {
        self.desk.record(spec, id, host)
    }

    fn codex_home(&self) -> &std::path::Path {
        self.desk.codex_home()
    }

    fn version(&self) -> &str {
        self.desk.version()
    }

    fn permission_limit(&self) -> String {
        CodexGate::permission_limit(&self.desk)
    }
}

/// 写しを扱う偽の部品。何も指定しなければ、作業フォルダをそのまま写しとして返す（`git` を使わない）。
#[derive(Default)]
pub(crate) struct Copies {
    /// `Some` なら、この下の会話ごとのフォルダを写しにする。
    apart: Mutex<Option<std::path::PathBuf>>,
    kept: Mutex<BTreeMap<SessionId, End>>,
    removed: Mutex<Vec<SessionId>>,
    /// 空きが少ないことにする。
    low: AtomicBool,
    /// 写しを消せないことにする。
    stuck: AtomicBool,
    /// 起こせた後の記録を書けないことにする。
    unwritable: AtomicBool,
    /// 無視されるものを消している途中で、1回だけ呼ぶ。
    during_prune: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 調べて見つかる変更の数。
    pub(crate) changes: AtomicU64,
    /// 調べるのに失敗することにする。
    pub(crate) unlookable: AtomicBool,
    /// `end.json` を読めないまま捨てた会話。
    dropped: Mutex<BTreeSet<SessionId>>,
    /// `end.json` を読めないことにする。
    pub(crate) unreadable: AtomicBool,
}

impl Copies {
    /// 写しを、作業フォルダと別の場所（`dir` の下）にする。
    pub(crate) fn set_apart(&self, dir: &Path) {
        *self.apart.lock().unwrap() = Some(dir.into());
    }
}

impl CodexWorkshop for Copies {
    fn copies(&self) -> Option<&CodexCopies> {
        None
    }

    fn look(&self, _: &SessionId, _: &Path, _: &RepoRef, _: &Path) -> Result<u64, String> {
        match self.unlookable.load(Ordering::SeqCst) {
            true => Err("読めない".into()),
            false => Ok(self.changes.load(Ordering::SeqCst)),
        }
    }

    fn uncommitted(&self, _: &Path, _: &RepoRef) -> Result<usize, CopyError> {
        Ok(2)
    }

    fn make(&self, id: &SessionId, worktree: &Path, _: &RepoRef) -> Result<PathBuf, CopyError> {
        self.kept.lock().unwrap().insert(id.clone(), End::default());
        let apart = self.apart.lock().unwrap().clone();
        let Some(dir) = apart else {
            return Ok(worktree.into());
        };
        let tree = dir.join(&id.0);
        std::fs::create_dir_all(&tree).unwrap();
        Ok(std::fs::canonicalize(tree).unwrap())
    }

    fn free_mib(&self, _: &Path) -> Result<u64, String> {
        Ok(match self.low.load(Ordering::SeqCst) {
            true => 19 * 1024,
            false => 100 * 1024,
        })
    }

    fn kept(&self) -> Result<BTreeSet<SessionId>, CopyError> {
        Ok(self.kept.lock().unwrap().keys().cloned().collect())
    }

    fn remove_unfinished(&self) -> Result<(), CopyError> {
        Ok(())
    }

    fn remove(&self, id: &SessionId) -> Result<(), CopyError> {
        if self.stuck.load(Ordering::SeqCst) {
            return Err(CopyError::Failed("消せない".into()));
        }
        self.kept.lock().unwrap().remove(id);
        self.removed.lock().unwrap().push(id.clone());
        Ok(())
    }

    fn end(&self, id: &SessionId) -> Result<End, CopyError> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(CopyError::UnknownVersion(9));
        }
        Ok(self
            .kept
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default())
    }

    fn set_end(&self, id: &SessionId, end: &End) -> Result<(), CopyError> {
        if end.outcome.is_none() && self.unwritable.load(Ordering::SeqCst) {
            return Err(CopyError::Failed("書けない".into()));
        }
        if let Some(kept) = self.kept.lock().unwrap().get_mut(id) {
            *kept = end.clone();
        }
        Ok(())
    }

    fn is_dropped(&self, id: &SessionId) -> bool {
        self.dropped.lock().unwrap().contains(id)
    }

    fn set_dropped(&self, id: &SessionId) -> Result<(), CopyError> {
        self.dropped.lock().unwrap().insert(id.clone());
        Ok(())
    }

    fn prune_ignored(&self, _: &SessionId) -> Result<u64, CopyError> {
        let during = self.during_prune.lock().unwrap().take();
        if let Some(during) = during {
            during();
        }
        Ok(3)
    }
}

/// 試験の企画だけで使えるようにする。
fn allowed() -> std::collections::BTreeSet<ProjectId> {
    [ProjectId("p".into())].into()
}

/// 使えて、何も残っていない時の見え方。
pub(crate) fn ready() -> CodexView {
    CodexView {
        projects: allowed().into_iter().collect(),
        ..CodexView::default()
    }
}

/// 保存先と、Codex の置き場所。開き直すと、サービスを起動し直した形になる。
pub(crate) struct Disk {
    pub(crate) data: tempfile::TempDir,
    files: Place,
    /// サービスを止めるとき、Codex が消えるのを待つ長さ。
    reap: Duration,
    /// 閉じるとき、自分で終わるのを待つ長さ。
    pub(crate) grace: Duration,
    /// 準備の1段と、`turn/start` の応答を待つ長さ。
    pub(crate) rpc: Duration,
    /// 確認への返信を書き終えるのを待つ長さ。
    pub(crate) write: Duration,
    /// 開き直した後も、同じ写しの部品を使う。
    pub(crate) reuse: Mutex<Option<Arc<Copies>>>,
}

pub(crate) struct Deck {
    pub(crate) h: Harness,
    gate: Arc<Gate>,
    pub(crate) copies: Arc<Copies>,
    pub(crate) codex: Launcher,
    pub(crate) claude: OpenCli,
    /// プールの時計。
    pub(crate) time: Arc<AtomicI64>,
    pub(crate) port: StopPort,
}

impl Disk {
    pub(crate) fn new(name: &str) -> Self {
        for folder in ["/tmp/ws", "/tmp/ws-work", "/tmp/ws-work-other"] {
            std::fs::create_dir_all(folder).unwrap();
        }
        Self {
            data: tempfile::tempdir().unwrap(),
            files: Place::new(name),
            reap: Duration::from_millis(200),
            grace: Duration::from_millis(100),
            rpc: Duration::from_secs(30),
            write: deck_agent::WRITE_LIMIT,
            reuse: Mutex::default(),
        }
    }

    pub(crate) fn store(&self) -> SqliteStore {
        store_in(self.data.path())
    }

    /// 保存先を直に書き換える（書けない場合を作る）。
    pub(crate) fn raw(&self, sql: &str) {
        let c = rusqlite::Connection::open(self.data.path().join("deck.sqlite3")).unwrap();
        c.execute_batch(sql).unwrap();
    }

    fn row(&self, id: &SessionId) -> Option<ExecutorBinding> {
        self.store().executor_binding(id).unwrap()
    }

    pub(crate) fn generation(&self, id: &SessionId) -> String {
        self.row(id).unwrap().binding.generation
    }

    pub(crate) fn guard(&self, id: &SessionId) -> ExecutorGuard {
        self.row(id).unwrap().guard
    }

    pub(crate) fn open(&self) -> Deck {
        self.open_with(None, |_| {})
    }

    pub(crate) fn open_with(
        &self,
        max_live_processes: Option<u32>,
        set: impl Fn(&mut Launcher),
    ) -> Deck {
        self.open_through(max_live_processes, set, |pool| Box::new(pool))
    }

    /// プールを `wrap` で包んで動かす。
    pub(crate) fn open_through(
        &self,
        max_live_processes: Option<u32>,
        set: impl Fn(&mut Launcher),
        wrap: impl FnOnce(ProcessPool<RoutedRuntime>) -> Box<dyn AgentRuntime>,
    ) -> Deck {
        let gate = Arc::new(Gate::new(&self.files));
        let opts = Opts {
            rpc_timeout: self.rpc,
            write_limit: self.write,
            // 短いと、「止める」のあとを確かめている間に、終わらないターンの Codex が止まる。
            interrupt_timeout: Duration::from_secs(30),
            ..Opts::default()
        };
        let mut codex = launcher(&opts);
        codex.executor = Arc::new(gate.desk.executor());
        set(&mut codex);
        let (time, port) = (Arc::new(AtomicI64::new(T0)), StopPort::new(0));
        let reap = self.reap;
        let host = || HostId("deck-server".into());
        let claude = OpenCli::default();
        let both = RoutedRuntime::new(
            Box::new(
                ClaudeRuntime::new(claude.clone(), host())
                    .with_stop_port(port.clone())
                    .with_close_grace(Duration::from_millis(10)),
            ),
            Box::new(
                runtime_for(&codex, &time, &Arc::default(), &opts)
                    .with_stop_port(port.clone())
                    .with_init_timeouts(self.rpc, self.rpc)
                    .with_close_grace(self.grace)
                    .with_reap_limit(reap)
                    .with_close_all_limit(reap),
            ),
        );
        let limits = PoolLimits {
            max_live_processes,
            idle_stop_secs: Some(IDLE as u32),
        };
        let clock = time.clone();
        let pool = ProcessPool::new(both, limits, host())
            .with_clock(move || at(clock.load(Ordering::SeqCst)))
            .with_codex_max_live(1);
        let h = harness_kept_on(self.store(), self.data.path().join("data"), wrap(pool));
        let h = with_token(h);
        h.service.set_bot_stop_port(port.clone());
        h.service.poll_works().unwrap();
        h.service
            .enable_codex(CodexPort::Ready(gate.clone(), allowed()));
        let copies = self.reuse.lock().unwrap().clone().unwrap_or_default();
        h.service.enable_codex_workshop(copies.clone());
        Deck {
            h,
            gate,
            copies,
            codex,
            claude,
            time,
            port,
        }
    }
}

/// API のトークンを求める Deck にする。だれとも名乗らない要求は、トークンを持つものとして送る。
fn with_token(mut h: Harness) -> Harness {
    lock_api(&h.service);
    let name = async |mut request: Request<Body>| {
        let headers = request.headers_mut();
        let named = ["authorization", "cookie", "tailscale-user-login"];
        if !named.iter().any(|name| headers.contains_key(*name)) {
            let value = format!("Bearer {}", token()).parse().unwrap();
            headers.insert(header::AUTHORIZATION, value);
        }
        request
    };
    h.app = h.app.layer(axum::middleware::map_request(name));
    h
}

fn store_in(data: &std::path::Path) -> SqliteStore {
    SqliteStore::open(StoreLocation {
        database: data.join("deck.sqlite3"),
        backup_dir: data.join("backups"),
    })
    .unwrap()
}

fn request(k: &str, issue: u32, provider: Option<Provider>) -> StartSessionRequest {
    StartSessionRequest {
        target: BindingTarget::Work(work_ref(issue)),
        prompt: Some("実装して".into()),
        provider,
        ..start_request(SessionRole::Work, k)
    }
}

pub(crate) fn on_codex(k: &str) -> StartSessionRequest {
    request(k, 1, Some(Provider::Codex))
}

/// 最初の発言なしで始める。準備が済むと、手が空く。
pub(crate) fn idle_codex(k: &str) -> StartSessionRequest {
    StartSessionRequest {
        prompt: None,
        ..on_codex(k)
    }
}

impl Deck {
    pub(crate) fn start(&self, request: StartSessionRequest) -> Result<AgentSession, ApiError> {
        let started = self.h.service.start_session(request, true);
        started.map(|response| response.session)
    }

    /// 準備が済んで、手の空いた Codex と、その子。
    pub(crate) async fn codex(&self, k: &str) -> (SessionId, World) {
        let id = self.start(idle_codex(k)).unwrap().id;
        self.until(&id, SessionState::Idle).await;
        (id, self.world())
    }

    pub(crate) fn world(&self) -> World {
        self.codex.worlds.lock().unwrap().last().unwrap().clone()
    }

    pub(crate) fn codex_starts(&self) -> usize {
        self.codex.launches.load(Ordering::SeqCst)
    }

    pub(crate) fn claude_starts(&self) -> usize {
        self.claude.opened.lock().unwrap().len()
    }

    pub(crate) async fn session(&self, id: &SessionId) -> AgentSession {
        let sessions = self.h.state().await.sessions;
        sessions.into_iter().find(|s| s.id == *id).unwrap()
    }

    pub(crate) async fn until(&self, id: &SessionId, state: SessionState) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.h.service.pump_runtime();
            let now = self.session(id).await.state;
            if now == state {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{state:?} にならない（{now:?}）: {:?}",
                self.notes(id).await
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 守りが解けるまで待つ。
    pub(crate) fn until_free(&self, disk: &Disk, id: &SessionId) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while disk.guard(id) == ExecutorGuard::Live {
            assert!(Instant::now() < deadline, "守りが解けない");
            self.time.fetch_add(1, Ordering::SeqCst);
            self.h.service.pump_runtime();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(disk.guard(id), ExecutorGuard::Reclaimed);
    }

    /// 会話に残った、Deck からの知らせ。
    async fn notes(&self, id: &SessionId) -> Vec<String> {
        let path = format!("/v2/sessions/{id}/messages?limit=50");
        let page: MessagePage = read(self.h.get(&path).await).await;
        let notes = page.messages.into_iter();
        let notes = notes.filter(|message| message.role == MessageRole::System);
        notes
            .flat_map(|message| message.blocks)
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.to_string()),
                _ => None,
            })
            .collect()
    }

    /// 始めなかった：何も起こさず、何も残さない。
    async fn assert_untouched(&self, what: &str) {
        assert_eq!(self.codex_starts(), 0, "{what}");
        let state = self.h.state().await;
        assert!(state.sessions.is_empty(), "{what}");
        assert!(state.bindings.is_empty(), "{what}");
    }
}

/// 終わらせている途中の断りか。
pub(crate) fn assert_reclaiming(refused: Result<AgentSession, ApiError>) {
    let error = refused.unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::Conflict);
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater), "{error:?}");
    assert_eq!(error.approval_kind.as_deref(), Some(kinds::RECLAIMING));
}

/// 起こす前に、セッション・紐づけ・守り・最初の発言・鍵がそろって残る。準備が済むと会話の ID も残り、終わらせると守りが
/// 解ける。
#[tokio::test]
async fn a_start_is_reserved_before_the_process() {
    let disk = Disk::new("svc-start");
    let d = disk.open();
    let seen = Arc::new(Mutex::new(None));
    let (put, data) = (seen.clone(), disk.data.path().to_path_buf());
    *d.gate.before_configure.lock().unwrap() = Some(Box::new(move || {
        let store = store_in(&data);
        let state = store.state().unwrap();
        *put.lock().unwrap() = Some((state, store.live_executors().unwrap()));
        Ok(())
    }));
    let started = d.start(on_codex("k")).unwrap();
    let (state, rows) = seen.lock().unwrap().take().unwrap();
    let [reserved] = &state.sessions[..] else {
        panic!("{:?}", state.sessions)
    };
    assert_eq!(reserved.id, started.id);
    assert_eq!(
        (reserved.provider, reserved.state),
        (Provider::Codex, SessionState::Working)
    );
    assert_eq!(state.bindings.len(), 1);
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!(
        (&row.binding.session, row.guard),
        (&started.id, ExecutorGuard::Live)
    );
    assert_eq!(row.binding.workdir, "/tmp/ws-work");
    assert_eq!(row.thread, None);
    assert_eq!(
        row.binding.permission_limit,
        r#"{"approval_policy":"on-request","sandbox":"read-only"}"#
    );

    // 最初の発言は、準備が済むまで渡さずに見せる。
    assert_eq!(d.h.session_queue(&started.id).await, ["実装して"]);
    assert_eq!(d.world().count_method("turn/start"), 0);
    d.until(&started.id, SessionState::Idle).await;
    assert_eq!(d.codex_starts(), 1);
    // 世代が違えば、会話の ID は残らない。
    assert_eq!(
        disk.row(&started.id).unwrap().thread.as_deref(),
        Some("th1")
    );
    let path = format!("/v2/sessions/{}", started.id);
    let shown: SessionResponse = read(d.h.get(&path).await).await;
    let [stamp] = &shown.launches[..] else {
        panic!("{:?}", shown.launches)
    };
    assert_eq!(
        (stamp.executor.as_str(), &stamp.model),
        ("codex_app_server", &None)
    );

    d.h.service.close_session(&started.id).unwrap();
    d.until(&started.id, SessionState::Done).await;
    assert_eq!(disk.guard(&started.id), ExecutorGuard::Reclaimed);
    assert!(d.notes(&started.id).await.is_empty());
}

/// 設定がないか、検査に通らなければ始められない。
#[tokio::test]
async fn codex_starts_only_where_it_is_enabled() {
    let refused = CodexPort::Refused {
        why: "隔離の確認がない".into(),
        kind: kinds::APPROVAL_POLICY_REJECTED,
    };
    for (port, kind, approval) in [
        (None, ApiErrorKind::Invalid, None),
        (Some(CodexPort::Off), ApiErrorKind::Invalid, None),
        (
            Some(refused),
            ApiErrorKind::Conflict,
            Some(kinds::APPROVAL_POLICY_REJECTED),
        ),
    ] {
        let h = with_token(harness_built(MemoryStore::default(), None, true, None));
        h.service.poll_works().unwrap();
        if let Some(port) = port {
            h.service.enable_codex(port);
            h.service.enable_codex_workshop(Arc::new(Copies::default()));
        }
        let error = h.service.start_session(on_codex("k"), true).unwrap_err();
        assert_eq!(
            (error.kind, error.approval_kind.as_deref()),
            (kind, approval)
        );
        assert!(h.launched().is_empty());
        assert!(h.state().await.sessions.is_empty());
        // Claude は今までどおり始められる。
        let claude = request("c", 1, Some(Provider::ClaudeCode));
        h.service.start_session(claude, true).unwrap();
    }
}

/// `projects` に書いた企画でだけ始められる。Claude は、どの企画でも今までどおり。
#[tokio::test]
async fn codex_starts_only_in_a_listed_project() {
    let files = Place::new("svc-projects");
    let h = with_token(harness_built(MemoryStore::default(), None, true, None));
    h.service.poll_works().unwrap();
    let gate = Arc::new(Gate::new(&files));
    let other = [ProjectId("other".into())].into();
    h.service.enable_codex(CodexPort::Ready(gate, other));
    h.service.enable_codex_workshop(Arc::new(Copies::default()));
    let shown = h.state().await.codex.unwrap();
    assert_eq!(shown.projects, [ProjectId("other".into())]);
    let error = h.service.start_session(on_codex("k"), true).unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::Conflict);
    assert!(error.message.contains("projects"), "{error:?}");
    let kind = error.approval_kind.as_deref();
    assert_eq!(kind, Some(kinds::APPROVAL_POLICY_REJECTED));
    assert!(h.launched().is_empty());
    assert!(h.state().await.sessions.is_empty());
    h.service
        .start_session(request("c", 1, None), true)
        .unwrap();
}

/// 画面の前の人の要求でなければ、API のトークンがあっても始めない。Claude は今までどおり始められる。
#[tokio::test]
async fn only_a_person_at_the_screen_starts_codex() {
    for who in [cookie(), tailscale()] {
        let disk = Disk::new("svc-person");
        let d = disk.open();
        let post = async |headers, request| {
            let request = asked("POST", "/v2/sessions", headers, &request);
            d.h.raw(request).await
        };
        for (what, headers) in [
            ("トークン", bearer()),
            ("トークンで画面を名乗る", [bearer(), screen()].concat()),
            ("画面の印がない", who.clone()),
        ] {
            let told = error(post(headers, on_codex("k")).await, ApiErrorKind::Forbidden).await;
            assert!(told.message.contains("画面を開いている人だけ"), "{told:?}");
            d.assert_untouched(what).await;
        }
        read::<SessionResponse>(post(bearer(), request("c", 1, None)).await).await;
        assert_eq!(d.codex_starts(), 0);
        // 断った後に、画面から同じ鍵で始められる。
        let person = [who, screen()].concat();
        let started: SessionResponse = read(post(person, on_codex("k")).await).await;
        assert_eq!(started.session.provider, Provider::Codex);
        assert_eq!(d.codex_starts(), 1);
    }
}

/// API のトークンがなければ、画面を開いていても始められない。画面にも同じわけを出す。
#[tokio::test]
async fn codex_needs_an_api_token() {
    let files = Place::new("svc-no-token");
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    h.service
        .enable_codex(CodexPort::Ready(Arc::new(Gate::new(&files)), allowed()));
    let why = "この Deck には API のトークンがないので、Codex は使えない（設定の api_token_file）";
    let refused = h.state().await.codex.unwrap().refused;
    assert_eq!(refused.as_deref(), Some(why));
    for who in [cookie(), tailscale()] {
        let person = [who, screen()].concat();
        let request = asked("POST", "/v2/sessions", person, &on_codex("k"));
        let told = error(h.raw(request).await, ApiErrorKind::Forbidden).await;
        assert_eq!(told.message, why);
    }
    let told = h.service.start_session(on_codex("k"), true).unwrap_err();
    assert_eq!((told.kind, &*told.message), (ApiErrorKind::Forbidden, why));
    assert!(h.launched().is_empty());
    assert!(h.state().await.sessions.is_empty());
    let h = with_token(h);
    assert_eq!(h.state().await.codex, Some(ready()));
}

/// 予約の前の断りは、何も残さず、わけに合う名前を付ける。直したら、同じ鍵で始められる。
#[tokio::test]
async fn a_refused_start_leaves_nothing() {
    use LaunchPreparationError as E;
    let disk = Disk::new("svc-refused");
    let d = disk.open();
    let refuse = |request: StartSessionRequest| d.start(request).unwrap_err();
    for (what, wrong) in [
        (
            "会話",
            StartSessionRequest {
                role: SessionRole::Chat,
                ..on_codex("k")
            },
        ),
        (
            "モデル",
            StartSessionRequest {
                model: Some("opus".into()),
                ..on_codex("k")
            },
        ),
        (
            "推論の強さ",
            StartSessionRequest {
                effort: Some(Effort::High),
                ..on_codex("k")
            },
        ),
    ] {
        assert_eq!(refuse(wrong).kind, ApiErrorKind::Invalid, "{what}");
        d.assert_untouched(what).await;
    }
    refuse(request("k", 99, Some(Provider::Codex)));
    d.assert_untouched("知らない作業").await;
    for (why, kind, approval) in [
        (
            E::BinaryUnverified,
            ApiErrorKind::Conflict,
            Some(kinds::BINARY_UNVERIFIED),
        ),
        (
            E::UnsupportedVersion,
            ApiErrorKind::Conflict,
            Some(kinds::BINARY_UNVERIFIED),
        ),
        (
            E::ApprovalPolicyRejected,
            ApiErrorKind::Conflict,
            Some(kinds::APPROVAL_POLICY_REJECTED),
        ),
        (
            E::HostIsolationUnverified,
            ApiErrorKind::Conflict,
            Some(kinds::APPROVAL_POLICY_REJECTED),
        ),
        (E::InvalidLaunchSpec, ApiErrorKind::Internal, None),
    ] {
        *d.gate.deny.lock().unwrap() = Some(why);
        let error = refuse(on_codex("k"));
        assert_eq!(
            (error.kind, error.approval_kind.as_deref()),
            (kind, approval),
            "{why:?}"
        );
        assert_eq!(error.hint, None, "{why:?}");
        d.assert_untouched("検査").await;
    }
    *d.gate.deny.lock().unwrap() = None;
    d.h.service.start_drain(600, false).unwrap();
    assert_eq!(refuse(on_codex("k")).kind, ApiErrorKind::Conflict);
    d.assert_untouched("ドレイン").await;
    read::<serde_json::Value>(d.h.delete(deck_service::DRAIN_PATH).await).await;
    // 画面の人が始めるので、bot の停止中でも始められる。
    pause(&d.h.service);
    d.h.service.bot_drive().unwrap();
    let id = d.start(on_codex("k")).unwrap().id;
    d.until(&id, SessionState::Idle).await;
}

/// 企画の作業を別の端末で動かすと決めていれば、サービスの PC で勝手に始めない。
#[tokio::test]
async fn codex_does_not_ignore_the_chosen_device() {
    let (h, _app) = open_queue(devices()).await;
    let h = with_token(h);
    let files = Place::new("svc-device");
    let gate = Arc::new(Gate::new(&files));
    h.service.enable_codex(CodexPort::Ready(gate, allowed()));
    h.service.enable_codex_workshop(Arc::new(Copies::default()));
    choose_mac(&h).await;
    let refused = |k: &str| h.service.start_session(on_codex(k), true).unwrap_err();
    let error = refused("k1");
    let told = error.message.contains("MacBook") && error.message.contains("サービスの PC でだけ");
    assert!(told, "{}", error.message);
    let here = SetProjectHostsRequest {
        work: Some(WorkHostChoice::Service),
        data: None,
    };
    let _: ProjectHosts = read(h.post("/v2/projects/p/hosts", &here).await).await;
    // ここまで進めば、偽の runtime が Codex を持たないので断る。
    let error = refused("k2");
    assert!(!error.message.contains("MacBook"), "{}", error.message);
    assert!(h.launched().is_empty());
}

/// 応答が届かずに同じ鍵で送り直しても、起こすのは1回。同じ鍵で違う中身は断る。
#[tokio::test]
async fn a_repeated_request_starts_one_process() {
    let disk = Disk::new("svc-repeat");
    let d = disk.open();
    let first = d.start(on_codex("k")).unwrap();
    assert_eq!(d.start(on_codex("k")).unwrap().id, first.id);
    let other = StartSessionRequest {
        prompt: Some("違うこと".into()),
        ..on_codex("k")
    };
    assert_eq!(d.start(other).unwrap_err().kind, ApiErrorKind::Conflict);
    assert_eq!(d.codex_starts(), 1);
    assert_eq!(d.h.state().await.sessions.len(), 1);
}

/// 枠が空いていなければ、待てばよいのか、どの会話を終わらせればよいのかを返す。
#[tokio::test]
async fn a_second_codex_is_told_what_holds_the_slot() {
    let disk = Disk::new("svc-busy");
    let d = disk.open_with(None, |codex| {
        codex.script.lock().unwrap().no_init_reply = true;
    });
    // まだ準備している。
    d.start(on_codex("k1")).unwrap();
    let error = d.start(on_codex("k2")).unwrap_err();
    assert_eq!(error.approval_kind.as_deref(), Some(kinds::NO_SLOT));
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));

    let disk = Disk::new("svc-slot");
    let d = disk.open();
    let (first, _) = d.codex("k1").await;
    let error = d.start(on_codex("k2")).unwrap_err();
    assert_eq!(error.approval_kind.as_deref(), Some(kinds::SLOT_HELD_IDLE));
    assert_eq!(error.hint, None);
    assert_eq!(d.h.state().await.sessions.len(), 1);
    d.h.service.close_session(&first).unwrap();
    d.until(&first, SessionState::Done).await;
    d.start(on_codex("k2")).unwrap();
    assert_eq!(d.codex_starts(), 2);
}

/// 予約を書けなければ、起こさず、何も残さない。書けるようになれば、同じ鍵で始められる。
#[tokio::test]
async fn nothing_starts_when_the_reservation_cannot_be_saved() {
    let disk = Disk::new("svc-unsaved");
    let d = disk.open();
    disk.raw(
        "CREATE TRIGGER full BEFORE INSERT ON executor_bindings
         BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;",
    );
    assert_eq!(
        d.start(on_codex("k")).unwrap_err().kind,
        ApiErrorKind::Internal
    );
    d.assert_untouched("保存の失敗").await;
    disk.raw("DROP TRIGGER full;");
    d.h.service.pump_runtime();
    let id = d.start(on_codex("k")).unwrap().id;
    d.until(&id, SessionState::Idle).await;
}

/// 予約の後に子を起こせなければ、わけを会話に残して終わりにする。フォルダはすぐ使える。
#[tokio::test]
async fn a_start_that_fails_without_a_process_ends_at_once() {
    let disk = Disk::new("svc-failed");
    let d = disk.open();
    let rules = disk.files.clone();
    let steps: [(&str, Step); 2] = [
        (
            "設定を書けない",
            Box::new(|| Err(std::io::Error::other("いっぱい"))),
        ),
        // 検査の後に、許していないものが増えた。
        (
            "approval_policy_rejected",
            Box::new(move || {
                rules.put("root/default/rules/x", "x");
                Ok(())
            }),
        ),
    ];
    for (n, (why, step)) in steps.into_iter().enumerate() {
        *d.gate.before_configure.lock().unwrap() = Some(step);
        let session = d.start(on_codex(&format!("k{n}"))).unwrap();
        assert_eq!(session.state, SessionState::Failed, "{why}");
        assert_eq!(disk.guard(&session.id), ExecutorGuard::Reclaimed);
        let notes = d.notes(&session.id).await;
        assert!(notes.len() == 1 && notes[0].contains(why), "{notes:?}");
        assert!(!notes[0].contains("claude"), "{notes:?}");
        assert_eq!(d.h.session_queue(&session.id).await, ["実装して"]);
        d.start(request(&format!("c{n}"), 1, None)).unwrap();
    }
    assert_eq!(d.codex_starts(), 0);
}

/// 起こすのに失敗した子が残っている間は、フォルダを使わせない。消えたら終わりになる。
#[tokio::test]
async fn a_failed_start_holds_the_folder_until_the_process_is_gone() {
    for closes in [false, true] {
        let disk = Disk::new(&format!("svc-left-{closes}"));
        let d = disk.open_with(None, |codex| {
            codex.fails_after_launch = true;
            codex.script.lock().unwrap().leaves = true;
        });
        let id = d.start(on_codex("k")).unwrap().id;
        for _ in 0..3 {
            d.time.fetch_add(60, Ordering::SeqCst);
            d.h.service.pump_runtime();
        }
        if closes {
            let _ = d.h.service.close_session(&id);
        }
        assert_eq!(disk.guard(&id), ExecutorGuard::Live);
        assert_reclaiming(d.start(request("c1", 1, None)));
        assert_reclaiming(d.start(on_codex("k2")));
        assert_eq!(d.claude_starts(), 0);
        d.world().descendants_alive.store(false, Ordering::SeqCst);
        d.until_free(&disk, &id);
        assert_eq!(d.session(&id).await.state, SessionState::Failed);
        let notes = d.notes(&id).await;
        assert!(
            notes.len() == 1 && notes[0].contains("準備の失敗"),
            "{notes:?}"
        );
        d.start(request("c1", 1, None)).unwrap();
    }
}

/// 準備で断られたら、わけを会話に残して終わる。
#[tokio::test]
async fn a_refused_preparation_is_told_in_the_conversation() {
    let disk = Disk::new("svc-unready");
    let d = disk.open_with(None, |codex| {
        codex.script.lock().unwrap().policy = Some("never".into());
    });
    let id = d.start(on_codex("k")).unwrap().id;
    d.until(&id, SessionState::Failed).await;
    d.until_free(&disk, &id);
    let notes = d.notes(&id).await;
    assert!(
        notes.len() == 1 && notes[0].contains("Codex を始められなかった"),
        "{notes:?}"
    );
    assert_eq!(disk.row(&id).unwrap().thread, None);
}

/// 終わらせている途中は、そのフォルダの作業も、次の Codex も始めず、止めてある会話も起こさない。消えたらどれも始まる。
/// 別のフォルダの作業は待たせない。
#[tokio::test]
async fn an_ending_codex_holds_only_its_folder() {
    let disk = Disk::new("svc-ending");
    let d = disk.open();
    let parked = d.start(StartSessionRequest {
        prompt: None,
        ..request("c0", 1, None)
    });
    let parked = parked.unwrap().id;
    d.time.fetch_add(IDLE + 1, Ordering::SeqCst);
    d.h.service.pump_runtime();
    // 動いている間は、同じフォルダで別の会話を始められる。
    let (codex, world) = d.codex("k").await;
    d.start(StartSessionRequest {
        prompt: None,
        ..request("c1", 1, None)
    })
    .unwrap();
    let before = d.claude_starts();

    world.descendants_alive.store(true, Ordering::SeqCst);
    let _ = d.h.service.close_session(&codex);
    assert_reclaiming(d.start(request("c2", 1, None)));
    assert_reclaiming(d.start(on_codex("k2")));
    let resume = || d.h.service.send_message(&parked, say("続けて", "m"), true);
    let error = resume().unwrap_err();
    assert_eq!(error.approval_kind.as_deref(), Some(kinds::RECLAIMING));
    assert_eq!(error.hint, Some(ApiErrorHint::RetryLater));
    for _ in 0..5 {
        d.h.service.pump_runtime();
        d.h.advance(60);
    }
    assert_eq!(d.claude_starts(), before);
    d.start(request("c3", 2, None)).unwrap();
    assert_eq!(d.claude_starts(), before + 1);

    world.descendants_alive.store(false, Ordering::SeqCst);
    d.until_free(&disk, &codex);
    let before = d.claude_starts();
    resume().unwrap();
    assert_eq!(d.claude_starts(), before + 1);
    d.start(request("c2", 1, None)).unwrap();
    d.start(on_codex("k2")).unwrap();
}

/// Codex が自分で落ちて、起こした子が残っている間も、フォルダを守る。
#[tokio::test]
async fn a_crashed_codex_holds_its_folder_until_its_children_are_gone() {
    let disk = Disk::new("svc-crash");
    let d = disk.open();
    let (codex, world) = d.codex("k").await;
    world.descendants_alive.store(true, Ordering::SeqCst);
    world.crash();
    d.until(&codex, SessionState::Interrupted).await;
    assert_eq!(disk.guard(&codex), ExecutorGuard::Live);
    // プールも同じ文で断るので、サービスの守りを先に見る。
    assert!(d.h.service.is_guarded(std::path::Path::new("/tmp/ws-work")));
    assert_reclaiming(d.start(request("c", 1, None)));
    world.descendants_alive.store(false, Ordering::SeqCst);
    d.until_free(&disk, &codex);
    d.start(request("c", 1, None)).unwrap();
}

/// 終わりか、守りの終わりを書けない間は、フォルダを守ったままにする。書けたときには、セッションは終わっている。
#[tokio::test]
async fn an_unsaved_end_keeps_the_folder_guarded() {
    for (n, table) in ["UPDATE ON executor_bindings", "INSERT ON session_versions"]
        .into_iter()
        .enumerate()
    {
        let disk = Disk::new(&format!("svc-unended-{n}"));
        let d = disk.open();
        let (codex, _) = d.codex("k").await;
        disk.raw(&format!(
            "CREATE TRIGGER full BEFORE {table} BEGIN SELECT RAISE(ABORT, 'いっぱい'); END;"
        ));
        let _ = d.h.service.close_session(&codex);
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            d.h.service.pump_runtime();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(disk.guard(&codex), ExecutorGuard::Live, "{table}");
        assert_reclaiming(d.start(request("c", 1, None)));
        disk.raw("DROP TRIGGER full;");
        d.until_free(&disk, &codex);
        assert_eq!(d.session(&codex).await.state, SessionState::Done, "{table}");
        d.start(request("c", 1, None)).unwrap();
    }
}

/// サービスを止めるとき、消えたと確かめられた Codex の守りは解く。確かめられなければ、次の起動まで守る。次の起動は、
/// Codex を起こし直さず、残っているうちは次の Codex を始めない。
#[tokio::test]
async fn the_next_service_takes_over_what_is_left() {
    for left in [false, true] {
        let disk = Disk::new(&format!("svc-shutdown-{left}"));
        let d = disk.open();
        let (codex, world) = d.codex("k").await;
        put(&mut disk.store(), &codex, MessageQueue::User, "残り");
        world.descendants_alive.store(left, Ordering::SeqCst);
        d.h.service.shutdown();
        let guard = match left {
            true => ExecutorGuard::Live,
            false => ExecutorGuard::Reclaimed,
        };
        assert_eq!(disk.guard(&codex), guard);
        drop(d);
        let d = disk.open();
        assert_eq!(disk.guard(&codex), guard);
        assert_eq!(d.h.session_queue(&codex).await, ["残り の文"]);
        let next = d.start(on_codex("k2"));
        if left {
            let error = next.unwrap_err();
            assert_eq!(error.approval_kind.as_deref(), Some(kinds::UNRECLAIMED));
            assert_eq!(error.hint, None, "{error:?}");
            assert_eq!(d.codex_starts(), 0);
            d.start(request("c", 2, None)).unwrap();
        } else {
            next.unwrap();
            assert_eq!(d.codex_starts(), 1);
        }
    }
}

/// サービスを止める前に利用者が閉じた Codex は、止めている間に消えても、再起動で終わったことにしない。手が空いて
/// いたものには、わけを残す（#90）。
#[tokio::test]
async fn an_ending_codex_keeps_its_own_ending_at_shutdown() {
    for closed in [true, false] {
        let mut disk = Disk::new(&format!("svc-end-{closed}"));
        disk.reap = Duration::from_secs(10);
        let d = disk.open();
        let (codex, world) = d.codex("k").await;
        world.descendants_alive.store(true, Ordering::SeqCst);
        if closed {
            let _ = d.h.service.close_session(&codex);
        }
        let left = world.descendants_alive.clone();
        let reaper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            left.store(false, Ordering::SeqCst);
        });
        d.h.service.shutdown();
        reaper.join().unwrap();
        let ended = d.session(&codex).await;
        assert_eq!(ended.state, SessionState::Done, "{closed}");
        assert_eq!(ended.restart_handling.is_none(), closed);
    }
}

/// 頼まれていないのに会話が終わったら、わけが会話に残る。利用者が終わらせたときは残さない（#2173）。
#[tokio::test]
async fn a_conversation_that_breaks_says_why() {
    for closed in [false, true] {
        let disk = Disk::new(&format!("svc-broken-{closed}"));
        let d = disk.open();
        let (id, world) = d.working().await;
        if closed {
            let _ = d.h.service.close_session(&id);
            d.until(&id, SessionState::Done).await;
            assert!(d.notes(&id).await.is_empty());
            continue;
        }
        world.crash();
        d.until(&id, SessionState::Failed).await;
        let notes = d.notes(&id).await;
        let told = "Codex のプロセスが終わったので、この会話は終わりました。続きはできません。";
        assert_eq!(notes, [told]);
    }
}

/// 手の空いた利用者の Codex は、bot を止めても残り、停止を待たせない。分けて続けることはできない。
#[tokio::test]
async fn a_codex_of_the_user_outlives_a_bot_pause() {
    let disk = Disk::new("svc-pause");
    let d = disk.open();
    let (codex, _) = d.codex("k").await;
    pause(&d.h.service);
    d.h.service.bot_drive().unwrap();
    let status = d.h.service.bot_status().unwrap();
    assert!(status.unresolved.is_empty(), "{:?}", status.unresolved);
    d.h.service.pump_runtime();
    assert_eq!(d.session(&codex).await.state, SessionState::Idle);
    let fork = ForkSessionRequest {
        prompt: None,
        idempotency_key: key("f"),
    };
    let error = d.h.service.fork_session(&codex, fork, true).unwrap_err();
    assert_eq!(error.kind, ApiErrorKind::Forbidden, "{error:?}");
    assert_eq!(d.claude_starts(), 0);
}

/// bot の仕事を受けた利用者の Codex は、停止の間も Deck からは終わらせず、終わらせると進むことを伝える。終わる途中は前と
/// 同じ項目に戻り、消えると、ひとりでに停止中になる。
#[tokio::test]
async fn a_codex_with_bot_work_is_left_to_the_user_during_a_pause() {
    let disk = Disk::new("svc-pause-work");
    let d = disk.open();
    let (id, world) = d.codex("k").await;
    let run = &d.port.registered()[0].0;
    assert!(d.port.mark_bot_work(&id.0, run.execution_generation));
    pause(&d.h.service);
    let code = || {
        assert_eq!(d.h.service.bot_drive().unwrap(), BotPhase::Pausing);
        let status = d.h.service.bot_status().unwrap();
        let [item] = &status.unresolved[..] else {
            panic!("{:?}", status.unresolved)
        };
        assert_eq!(item.sessions, std::slice::from_ref(&id));
        item.code.clone()
    };
    for _ in 0..3 {
        assert_eq!(code(), BOT_PAUSE_CODEX_OPEN);
        d.time.fetch_add(IDLE + 1, Ordering::SeqCst);
        d.h.service.tick_coordinators();
        d.h.service.pump_runtime();
        assert_eq!(d.session(&id).await.state, SessionState::Idle);
    }
    world.descendants_alive.store(true, Ordering::SeqCst);
    let _ = d.h.service.close_session(&id);
    assert_eq!(code(), "bot_pause_stop_evidence_timeout");
    world.descendants_alive.store(false, Ordering::SeqCst);
    d.until_free(&disk, &id);
    assert_eq!(d.h.service.bot_drive().unwrap(), BotPhase::Paused);
}

/// 停止を取り消したあと、開いたままの Codex で残った保護は、どの会話を終わらせるかを伝え、そのとおりにすると解ける（#2174）。
#[tokio::test]
async fn a_hold_left_by_an_open_codex_tells_what_to_end() {
    let disk = Disk::new("svc-pause-hold");
    let d = disk.open();
    let (id, _world) = d.codex("k").await;
    let run = &d.port.registered()[0].0;
    assert!(d.port.mark_bot_work(&id.0, run.execution_generation));
    pause(&d.h.service);
    cancel_bot_pause(&d.h);
    let hold = || {
        let status = d.h.service.bot_status().unwrap();
        let [item] = &status.unresolved[..] else {
            panic!("{:?}", status.unresolved)
        };
        assert!(item.is_hold(), "{item:?}");
        item.clone()
    };
    let told = |text: &str| text.contains(&id.0) && text.contains("終わらせてから");
    // 待っても解けず、案内も変わらない。
    for _ in 0..2 {
        assert!(told(&hold().remedy().unwrap()), "{:?}", hold().remedy());
        let refused = resolve_bot_holds(&d.h).unwrap_err();
        assert!(
            refused
                .message
                .starts_with("bot_pause_manual_hold_required: ")
        );
        assert!(told(&refused.message), "{}", refused.message);
        assert!(!refused.message.contains("再起動"), "{}", refused.message);
        d.time.fetch_add(IDLE + 1, Ordering::SeqCst);
        d.h.service.pump_runtime();
        assert_eq!(d.session(&id).await.state, SessionState::Idle);
    }
    let _ = d.h.service.close_session(&id);
    d.until_free(&disk, &id);
    assert_eq!(hold().code, "bot_pause_manual_hold_required");
    resolve_bot_holds(&d.h).unwrap();
    assert!(d.h.service.bot_status().unwrap().unresolved.is_empty());
}

/// 終わると決まった Codex と、版の切り替えを待っている間の Codex には、「もう一度送る」も書き直しも断り、印を残す。閉じた
/// 直後は、会話がまだ「作業中」に見える。
#[tokio::test]
async fn a_marked_message_stays_marked_while_codex_is_going_away() {
    let cases = [(false, 0), (false, 1), (true, 0), (true, 1)];
    for (draining, at_row) in cases {
        let mut disk = Disk::new(&format!("svc-marks-{draining}-{at_row}"));
        disk.grace = Duration::from_secs(30);
        let d = disk.open();
        let (id, world) = d.codex("k").await;
        world.push_json(serde_json::json!({
            "method": "turn/started",
            "params": { "threadId": "th1", "turn": { "id": "tu1" } },
        }));
        d.until(&id, SessionState::Working).await;
        let target = QueueTarget::Session(id.clone());
        let mut store = disk.store();
        let user = put(&mut store, &id, MessageQueue::User, "user");
        let bot = put(&mut store, &id, MessageQueue::Bot, "bot");
        let row = [user, bot][at_row].clone();
        mark_in(&mut store, &row, "g", MarkState::Rejected);
        let marks = store.message_marks(&target).unwrap();
        assert_eq!(marks.len(), 1);

        if draining {
            d.h.service.start_drain(600, false).unwrap();
        } else {
            // 閉じるように言われても、すぐには終わらない。
            world.stuck.store(true, Ordering::SeqCst);
            let _ = d.h.service.close_session(&id);
            assert_eq!(d.session(&id).await.state, SessionState::Working);
        }
        let again = || {
            let request = ResendQueuedMessageRequest {
                idempotency_key: key("again"),
            };
            d.h.service.resend_queued_message(&row.id, &request)
        };
        let request = UpdateQueuedMessageRequest {
            text: "直した".into(),
        };
        let edited = d.h.service.update_queued_message(&row.id, request, true);
        let hint = if draining {
            ApiErrorHint::RetryLater
        } else {
            ApiErrorHint::NewSession
        };
        for refused in [again(), edited] {
            let error = refused.unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Conflict, "{row:?}");
            assert_eq!(error.hint, Some(hint), "{row:?}");
        }
        assert_eq!(store.message_marks(&target).unwrap(), marks);
        if draining {
            d.h.service.stop_drain().unwrap();
            again().unwrap();
            assert!(store.message_marks(&target).unwrap().is_empty());
        } else {
            // 終わった後は、利用者の発言だけが残る。断られた bot の発言は片付ける（`codex_undelivered.rs`）。
            world.stuck.store(false, Ordering::SeqCst);
            world.crash();
            d.until(&id, SessionState::Done).await;
            d.h.service.tick_coordinators();
            let left = if at_row == 0 { marks } else { Vec::new() };
            assert_eq!(store.message_marks(&target).unwrap(), left);
        }
    }
}

// ---- bot が始める道 ----

impl Deck {
    /// これまでに起きたのが、`claude` だけの `starts` 個で、Codex の行もない。
    fn assert_only_claude(&self, disk: &Disk, starts: usize, what: &str) {
        assert_eq!(
            (self.codex_starts(), self.claude_starts()),
            (0, starts),
            "{what}"
        );
        let store = rusqlite::Connection::open(disk.data.path().join("deck.sqlite3")).unwrap();
        let count = "SELECT count(*) FROM executor_bindings";
        let rows: u32 = store.query_row(count, [], |row| row.get(0)).unwrap();
        assert_eq!(rows, 0, "{what}");
        let sessions = self.h.service.snapshot().unwrap().sessions;
        assert!(
            sessions.iter().all(|s| s.provider == Provider::ClaudeCode),
            "{what}"
        );
    }

    /// bot の道具で頼む。断られたら、その文。
    pub(crate) async fn bot_asks(
        &self,
        app: &Router,
        extra: serde_json::Value,
    ) -> Result<String, String> {
        let track = track_id(&self.h, 1).await;
        let mut arguments = serde_json::json!({ "track": track, "prompt": "Codex で実装して" });
        let extra = extra.as_object().unwrap().clone();
        arguments.as_object_mut().unwrap().extend(extra);
        let (failed, text) = tool(app, "project-p", "start_track_session", arguments).await;
        if failed { Err(text) } else { Ok(text) }
    }
}

/// bot の道具と、空きを待った後の開始は、いつも Claude。Codex を指す引数は、黙って Claude で始めずに断る。
#[tokio::test]
async fn work_the_bot_asks_for_runs_on_claude() {
    let disk = Disk::new("bot-tool");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    let one = serde_json::json!({ "projects": [{ "project": "p", "max_running": 1 }] });
    let policy = disk.data.path().join("data/start-policy.json");
    std::fs::write(policy, one.to_string()).unwrap();

    let refused = d.bot_asks(&app, serde_json::json!({ "provider": "codex" }));
    let refused = refused.await.unwrap_err();
    assert!(refused.contains("provider"), "{refused}");
    d.assert_only_claude(&disk, 0, "provider");

    d.bot_asks(&app, serde_json::json!({})).await.unwrap();
    d.assert_only_claude(&disk, 1, "道具");
    let held = start(&d.h, &app, 2).await;
    assert_eq!(held["status"], "waiting", "{held}");
    d.claude.finish_turn(0);
    d.h.service.pump_runtime();
    d.h.service.start_ready_tracks().unwrap();
    d.assert_only_claude(&disk, 2, "待ち行列");
}

/// 前の Track が終わった後の、自動の開始。
#[tokio::test]
async fn an_automatic_start_runs_on_claude() {
    let disk = Disk::new("bot-auto");
    let d = disk.open();
    adopt(&d.h, &track_id(&d.h, 1).await, "adopt").await;
    wait_after_done(&d.h, 1).await;
    d.h.service.start_ready_tracks().unwrap();
    let auto = card_of(&d.h.state().await, 1).track.auto_start.unwrap();
    assert_eq!(auto.started.unwrap().error, None);
    d.assert_only_claude(&disk, 1, "自動の開始");
}

/// 利用枠が切れて止まった作業の続きは、次のアカウントの Claude で始まる。
#[tokio::test]
async fn work_moved_by_a_limit_stays_on_claude() {
    let disk = Disk::new("bot-limit");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    let team = disk.data.path().join("team");
    std::fs::create_dir_all(&team).unwrap();
    let accounts = format!(
        r#"{{"accounts": {{"team": {{"config_dir": "{}"}}}}, "order": {TEAM_FIRST}}}"#,
        team.display()
    );
    let accounts = deck_service::ClaudeAccounts::read(&accounts, &[], &["p"]).unwrap();
    let login = Arc::new(Login(deck_agent::LoginState::Ready));
    d.h.service.enable_claude_accounts(accounts, login).unwrap();
    let first = started_session(&start(&d.h, &app, 1).await);
    let limit = serde_json::json!({
        "status": "rejected", "rateLimitType": "five_hour", "resetsAt": T0 + 3_600,
    });
    d.claude.tell(0, [
        serde_json::json!({ "type": "system", "subtype": "init", "model": "claude-opus-x" }),
        serde_json::json!({ "type": "rate_limit_event", "rate_limit_info": limit }),
        serde_json::json!({ "type": "result", "subtype": "success", "is_error": true, "result": FULL }),
        serde_json::json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }),
    ]);
    d.wait("引っ越し", || {
        d.h.service.start_ready_tracks().unwrap();
        d.claude_starts() + d.codex_starts() > 1
    });
    d.assert_only_claude(&disk, 2, "枠切れの引っ越し");
    let moved = d.claude.script.launched.lock().unwrap()[1].clone();
    assert_ne!(moved.session_id, Some(SessionId(first)));
    assert!(
        moved
            .prompt
            .unwrap()
            .contains("利用枠が切れて途中で止まりました")
    );
}

/// 予定は bot を起こすだけで、作業は始めない。起きる bot も Claude。
#[tokio::test]
async fn a_schedule_wakes_only_claude() {
    let disk = Disk::new("bot-schedule");
    let d = disk.open();
    add_waking(&d.h, None).await;
    d.h.advance(60);
    assert!(tick(&d.h).await.runs[0].asked_bot);
    d.h.service.tick_coordinators();
    d.assert_only_claude(&disk, 1, "予定");
    let woken = d.claude.script.launched.lock().unwrap()[0].role;
    assert_eq!(woken, SessionRole::Coordinator);
}

/// 窓口には、作業を始める道具がない。bot への頼みで起きるのも Claude。
#[tokio::test]
async fn the_gateways_cannot_start_codex() {
    let disk = Disk::new("bot-gateway");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    let _dir = enable_cloud(&d.h);
    let cloud = cloud_router(d.h.service.clone());
    let agent = agent_token(&d.h, "duet").await;
    let start = serde_json::json!({
        "track": track_id(&d.h, 1).await, "prompt": "実装して", "provider": "codex",
    });
    let (failed, text) = duet_tool(&app, "start_track_session", start.clone()).await;
    assert!(failed, "{text}");
    let (failed, text) = gateway_tool(&cloud, &agent, "start_track_session", start).await;
    assert!(failed, "{text}");
    d.assert_only_claude(&disk, 0, "窓口の道具");
    let say = serde_json::json!({ "dot": "project-p", "text": "Codex で始めて" });
    let (failed, text) = gateway_tool(&cloud, &agent, "send_to_dot", say).await;
    assert!(!failed, "{text}");
    d.h.service.tick_coordinators();
    d.assert_only_claude(&disk, 1, "窓口からの頼み");
}

/// API を直に呼んで分けた会話は、Codex を指しても、元と同じ Claude。始める口は [`only_a_person_at_the_screen_starts_codex`]、
/// 元が Codex のときは [`a_codex_of_the_user_outlives_a_bot_pause`]。
#[tokio::test]
async fn a_fork_stays_on_claude() {
    let disk = Disk::new("bot-fork");
    let d = disk.open();
    let parent = d.start(request("c", 1, None)).unwrap().id;
    let fork = serde_json::json!({
        "prompt": "続けて", "idempotency_key": "f", "provider": "codex",
    });
    let path = format!("/v2/sessions/{parent}/fork");
    let made: SessionResponse = read(d.h.post(&path, &fork).await).await;
    assert_ne!(made.session.id, parent);
    d.assert_only_claude(&disk, 2, "fork");
}

/// 利用者の Codex が枠を持っている間も、bot はほかの作業を Claude で始められる。
#[tokio::test]
async fn a_codex_of_the_user_does_not_hold_the_bot() {
    let disk = Disk::new("bot-beside");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    d.codex("k").await;
    started_session(&start(&d.h, &app, 2).await);
    assert_eq!((d.codex_starts(), d.claude_starts()), (1, 1));
}

/// 始められる Deck でだけ、作業か会話を読んだ bot に、始められるのは利用者だけと伝える。
#[tokio::test]
async fn the_bot_is_told_that_only_the_user_starts_codex() {
    let state = async |app: &Router, sections: Option<&[&str]>| {
        let arguments = match sections {
            Some(sections) => serde_json::json!({ "sections": sections }),
            None => serde_json::json!({}),
        };
        let (failed, text) = tool(app, "project-p", "deck_state", arguments.clone()).await;
        assert!(!failed, "{text}");
        let (failed, duet) = duet_tool(app, "deck_state", arguments).await;
        assert!(!failed, "{duet}");
        [text, duet]
    };
    let told = |text: &String| {
        let shown: serde_json::Value = serde_json::from_str(text).unwrap();
        shown
            .get("codex")
            .map(|note| note.as_str().unwrap().to_owned())
    };
    let disk = Disk::new("bot-told");
    let d = disk.open();
    let app = set_up_dot(&d.h, "").await;
    for sections in [
        None,
        Some(&["tracks"][..]),
        Some(&["sessions"]),
        Some(&["works", "tracks"]),
    ] {
        for text in state(&app, sections).await {
            let note = told(&text).unwrap();
            assert!(
                note.contains("始められるのは利用者だけ"),
                "{sections:?} {note}"
            );
        }
    }
    let others = [
        "sources",
        "projects",
        "works",
        "attention",
        "merge_queue",
        "pr_reviews",
        "hosts",
    ];
    for text in state(&app, Some(&others)).await {
        assert_eq!(told(&text), None);
    }

    // 使えない Deck と、使ってよい企画がこの Deck にない時は、設定のない Deck と1文字も変わらない。
    let files = Place::new("bot-told-other");
    let gate: Arc<dyn CodexGate> = Arc::new(Gate::new(&files));
    let elsewhere = [ProjectId("other".into())].into();
    for port in [
        CodexPort::Ready(gate, elsewhere),
        CodexPort::Off,
        CodexPort::Refused {
            why: "隔離の確認がない".into(),
            kind: kinds::APPROVAL_POLICY_REJECTED,
        },
    ] {
        let h = with_token(harness_built(MemoryStore::default(), None, true, None));
        let app = set_up_dot(&h, "").await;
        crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
        let before = state(&app, None).await;
        assert!(before.iter().all(|text| told(text).is_none()));
        h.service.enable_codex(port);
        h.service.enable_codex_workshop(Arc::new(Copies::default()));
        assert_eq!(state(&app, None).await, before);
    }
    // 設定を外した後に残りだけがある Deck でも、始められない。
    let (_guard, h) = Guarded::on("/tmp/ws-work");
    let app = set_up_dot(&h, "").await;
    assert!(h.state().await.codex.is_some());
    assert!(
        state(&app, None)
            .await
            .iter()
            .all(|text| told(text).is_none())
    );
}

/// Codex は写しで動き、予約に残して守るのも写し。会話の作業フォルダは Issue のもののまま。
#[tokio::test]
async fn codex_runs_in_the_copy_and_the_conversation_stays_in_the_work_folder() {
    let disk = Disk::new("svc-copy");
    let deck = disk.open();
    let apart = tempfile::tempdir().unwrap();
    *deck.copies.apart.lock().unwrap() = Some(apart.path().into());
    let (id, world) = deck.codex("k").await;
    let tree = std::fs::canonicalize(apart.path().join(&id.0)).unwrap();
    let tree = tree.to_str().unwrap();
    assert_eq!(world.cwd, tree);
    let thread = world.sent();
    let thread = thread
        .iter()
        .find(|f| f["method"] == "thread/start")
        .unwrap();
    assert_eq!(thread["params"]["cwd"], tree);
    let row = disk.row(&id).unwrap().binding;
    assert_eq!(row.workdir, tree);
    assert_eq!(row.worktree.as_deref(), Some(tree));
    let sessions = disk.store().state().unwrap().sessions;
    let saved = sessions.iter().find(|s| s.id == id).unwrap();
    assert_eq!(saved.cwd.as_deref(), Some("/tmp/ws-work"));
    assert_eq!(
        deck.h.service.codex_uncommitted(&on_codex("k").target),
        Ok(2)
    );
}

/// 起こせなければ、写しは残らない。
#[tokio::test]
async fn a_refused_start_leaves_no_copy() {
    let disk = Disk::new("svc-copy-refused");
    let deck = disk.open();
    *deck.gate.deny.lock().unwrap() = Some(LaunchPreparationError::ApprovalPolicyRejected);
    deck.start(on_codex("k1")).unwrap_err();
    assert_eq!(deck.copies.removed.lock().unwrap().len(), 1);
    assert!(deck.copies.kept.lock().unwrap().is_empty());

    *deck.gate.deny.lock().unwrap() = None;
    *deck.gate.before_configure.lock().unwrap() =
        Some(Box::new(|| Err(std::io::Error::other("書けない"))));
    let failed = deck.start(on_codex("k2")).unwrap();
    assert_eq!(failed.state, SessionState::Failed);
    assert!(deck.copies.kept.lock().unwrap().is_empty());
}

/// 起こす前は「起こせなかった」と書いてあり、起こせたら外れる。起こせずに写しを消せなくても、残る。
#[tokio::test]
async fn a_copy_is_marked_until_codex_has_started() {
    let outcomes = |copies: &Copies| -> Vec<Option<Outcome>> {
        let kept = copies.kept.lock().unwrap();
        kept.values()
            .map(|end| end.outcome.map(|(o, _)| o))
            .collect()
    };
    let disk = Disk::new("svc-copy-mark");
    let deck = disk.open();
    let (copies, seen) = (deck.copies.clone(), Arc::new(Mutex::new(Vec::new())));
    let record = seen.clone();
    *deck.gate.before_configure.lock().unwrap() = Some(Box::new(move || {
        *record.lock().unwrap() = outcomes(&copies);
        Ok(())
    }));
    deck.codex("k1").await;
    assert_eq!(*seen.lock().unwrap(), [Some(Outcome::NotStarted)]);
    assert_eq!(outcomes(&deck.copies), [None]);

    let disk = Disk::new("svc-copy-stuck");
    let deck = disk.open();
    deck.copies.stuck.store(true, Ordering::SeqCst);
    *deck.gate.before_configure.lock().unwrap() =
        Some(Box::new(|| Err(std::io::Error::other("書けない"))));
    let failed = deck.start(on_codex("k2")).unwrap();
    assert_eq!(failed.state, SessionState::Failed);
    assert_eq!(outcomes(&deck.copies), [Some(Outcome::NotStarted)]);
}

/// 起こした後に印を外せなければ、動かし続けない。
#[tokio::test]
async fn codex_is_not_kept_running_on_a_marked_copy() {
    let disk = Disk::new("svc-copy-unwritable");
    let deck = disk.open();
    deck.copies.unwritable.store(true, Ordering::SeqCst);
    let id = deck.start(on_codex("k")).unwrap().id;
    // 終わるように頼んだだけなので、消えるまでは終わらせている途中に見える。
    deck.until_free(&disk, &id);
    assert_eq!(deck.session(&id).await.state, SessionState::Failed);
    let notes = deck.notes(&id).await;
    assert!(
        notes.len() == 1 && notes[0].contains("写しの記録を書けない"),
        "{notes:?}"
    );
    let sent = deck.world().sent();
    assert!(!sent.iter().any(|frame| frame["method"] == "turn/start"));
}

/// 無視されるものを消している間の片付けは、待たずに次の回にする。
#[tokio::test]
async fn tidying_does_not_wait_for_pruning() {
    let disk = Disk::new("svc-copy-busy");
    let deck = disk.open();
    let (id, _) = deck.codex("k").await;
    deck.copies.low.store(true, Ordering::SeqCst);
    deck.h.service.watch_codex_disk();
    deck.until(&id, SessionState::Done).await;
    let service = deck.h.service.clone();
    let returned = Arc::new(AtomicBool::new(false));
    let record = returned.clone();
    *deck.copies.during_prune.lock().unwrap() = Some(Box::new(move || {
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            service.tidy_codex_copies();
            done.send(()).ok();
        });
        record.store(
            waited.recv_timeout(Duration::from_secs(5)).is_ok(),
            Ordering::SeqCst,
        );
    }));
    deck.h.service.prune_codex_copies();
    assert!(returned.load(Ordering::SeqCst));
}

/// 空きが 20GB を切ったら、会話を終わらせて、わけを出す。
#[tokio::test]
async fn a_full_disk_ends_codex() {
    let disk = Disk::new("svc-copy-full");
    let deck = disk.open();
    let (id, _) = deck.codex("k").await;
    deck.h.service.watch_codex_disk();
    assert_eq!(deck.session(&id).await.state, SessionState::Idle);
    deck.copies.low.store(true, Ordering::SeqCst);
    deck.h.service.watch_codex_disk();
    deck.until(&id, SessionState::Done).await;
    let notes = deck.notes(&id).await;
    assert!(
        notes.iter().any(|note| note.contains("ディスクの空き")),
        "{notes:?}"
    );
}

/// 動いている会話と、まだ調べていない会話の写しは消さない。予約のないもの、変更がなかったもの、取り込んでから
/// 7日たったものは消す。無視されるものは、会話が終わった後に消す。
#[tokio::test]
async fn only_finished_copies_are_removed() {
    let disk = Disk::new("svc-copy-tidy");
    let deck = disk.open();
    let (id, _) = deck.codex("k").await;
    let orphan = SessionId("orphan".into());
    let copies = &deck.copies;
    copies
        .kept
        .lock()
        .unwrap()
        .insert(orphan.clone(), End::default());
    let kept = || copies.kept.lock().unwrap().contains_key(&id);
    let set = |outcome| {
        let mut end = copies.end(&id).unwrap();
        end.outcome = outcome;
        copies.set_end(&id, &end).unwrap();
    };

    deck.h.service.prune_codex_copies();
    assert_eq!(copies.end(&id).unwrap().ignored, None, "動いている");
    deck.h.service.tidy_codex_copies();
    assert!(!copies.kept.lock().unwrap().contains_key(&orphan));
    assert!(kept(), "動いている");

    deck.h.service.close_session(&id).unwrap();
    deck.until(&id, SessionState::Done).await;
    deck.h.service.prune_codex_copies();
    assert_eq!(copies.end(&id).unwrap().ignored, Some(3));
    deck.h.service.tidy_codex_copies();
    assert!(kept(), "まだ調べていない");

    let now = deck.h.clock.now();
    set(Some((Outcome::Applied, now)));
    deck.h
        .clock
        .0
        .fetch_add(7 * 24 * 60 * 60 - 1, Ordering::SeqCst);
    deck.h.service.tidy_codex_copies();
    assert!(kept(), "7日たっていない");
    deck.h.clock.0.fetch_add(1, Ordering::SeqCst);
    deck.h.service.tidy_codex_copies();
    assert!(!kept());
}

/// 待機の起動では、片付けない。
#[tokio::test]
async fn a_standby_removes_no_copy() {
    let data = tempfile::tempdir().unwrap();
    let host: Arc<dyn deck_service::HostObserver> =
        crate::bot_boots::host("b1", deck_agent::ExecMode::Ready, "deck.service", 1);
    for standby in [true, false] {
        let h = harness_in_data_dir_as(data.path(), host.clone(), standby);
        let copies = Arc::new(Copies::default());
        let orphan = SessionId("orphan".into());
        copies.kept.lock().unwrap().insert(orphan, End::default());
        h.service.enable_codex_workshop(copies.clone());
        h.service.tidy_codex_copies();
        h.service.prune_codex_copies();
        assert_eq!(copies.kept.lock().unwrap().len(), usize::from(standby));
    }
}
