//! Codex app-server の偽の子プロセス（外部通信なし）。`CliRuntime`・`ExecutorSession` を通して動かす。
//! 試験用の時計・書込みの故障・writer 直前の仕掛けを持つ。`deck-service` の `tests/api/codex_start.rs` も使う。

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentError, AgentRuntime, ApprovalAnswer, ApprovalChoice, ApprovalExpiry, ApprovalSender,
    Approvals, BinaryIdentity, CliChild, CliInput, CliLauncher, CliReader, CliRuntime, CliWriter,
    CodexAppServerExecutor, CodexFaults, CodexProfile, Executor, ExecutorRoute, ExecutorSession,
    ExecutorSignal, FrameWrite, HeldChild, HomeItem, InputDirs, KnownVersion, LaunchFailure,
    LaunchGeneration, LaunchSpec, PreparedLaunch, ProcessExit, REQUIRED_CAPABILITIES, Setting,
    StartedSession, StopPort, Supervision, VerifiedBinary, render_config,
};
use deck_api::{AttentionKind, DeckEvent, HostId, SessionId, SessionState, Timestamp};
use serde_json::{Value, json};

pub const T0: i64 = 1_000_000;
pub const DEADLINE: i64 = T0 + 600;

/// 偽の app-server の応答の設定。
#[derive(Clone)]
pub struct Script {
    pub user_agent: Option<String>,
    pub no_init_reply: bool,
    pub account: Value,
    pub thread_id: String,
    pub policy: Option<String>,
    /// 応答の sandbox の `type`（実 Codex は型付きオブジェクト）。`Some("read-only")` のような文字列形は `sandbox_raw` で試す。
    pub sandbox: Option<String>,
    /// 指定すると、sandbox をこの JSON そのままで返す（形の違いの試験用）。
    pub sandbox_raw: Option<Value>,
    pub reviewer: Option<String>,
    /// 応答の実効 cwd。`None` なら、要求の cwd をそのまま返す。`Some(Value::Null)` は欠落。
    pub cwd: Option<Value>,
    /// thread の応答の、効いている権限の型。
    pub permissions: Option<Value>,
    /// `turn/interrupt` を受けたら `turn/completed (interrupted)` を返す。
    pub ack_interrupt: bool,
    /// `list` が返す、裏の端末の item の ID。
    pub terminals: Vec<String>,
    /// `turn/start` に、応答も開始も返さない。
    pub silent_start: bool,
    /// 親が終わっても、子孫が残る（[`World::descendants_alive`] の初めの値）。
    pub leaves: bool,
    /// 設定の読み返しの応答を書き換える（呼び方、何回目か（0から）、応答）。
    pub settings: SettingsHook,
}

pub type SettingsHook = Arc<dyn Fn(&str, usize, &mut Value) + Send + Sync>;

/// 決めた値のとおりの、設定の読み返しの応答。読み返しでない呼び方なら `None`。
pub fn settings_result(method: &str, cwd: &str) -> Option<Value> {
    Some(match method {
        "config/read" => json!({ "config": {
            "approval_policy": "on-request",
            "features": { "hooks": false, "unified_exec": true },
            "mcp_servers": {},
            "notify": [],
            "projects": { cwd: { "trust_level": "untrusted" } },
        } }),
        "configRequirements/read" => json!({ "requirements": null }),
        "hooks/list" => json!({ "data": [{ "cwd": cwd, "hooks": [], "errors": [] }] }),
        _ => return None,
    })
}

impl Default for Script {
    fn default() -> Self {
        Self {
            user_agent: Some("codex/0.177.4".into()),
            no_init_reply: false,
            account: json!({ "type": "chatgpt" }),
            thread_id: "th1".into(),
            policy: Some("on-request".into()),
            sandbox: Some("readOnly".into()),
            sandbox_raw: None,
            reviewer: Some("user".into()),
            cwd: None,
            permissions: None,
            ack_interrupt: false,
            terminals: Vec::new(),
            silent_start: false,
            leaves: false,
            settings: Arc::new(|_, _, _| {}),
        }
    }
}

/// 書込みの故障（承認の返信フレームにだけ効く）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    ZeroBytes,
    Partial,
    Unknown,
    /// 相手が標準入力を読まず、子が終わるまで書き込みが戻らない。
    Stuck,
}

/// writer 直前の仕掛け。
#[derive(Clone, Default)]
pub enum Hook {
    #[default]
    None,
    AdvanceClockTo(i64),
    BumpGeneration,
    RevokeScope(String),
    /// 回答を組み立てて ID を消費した後、writer の検査の直前に、この通知の行を受信する（差分の更新の注入）。
    Line(String),
    Call(Arc<dyn Fn() + Send + Sync>),
    /// writer の検査の前ではなく、出さなかった要求の後始末を決める前に行う。
    AtRecovery(Box<Hook>),
    Many(Vec<Hook>),
}

/// 偽の子プロセスを外から操作する口。
#[derive(Clone)]
pub struct World {
    /// 起こした作業フォルダ。
    pub cwd: String,
    pub script: Arc<Mutex<Script>>,
    stdout: Arc<Mutex<Option<Sender<String>>>>,
    pub frames: Arc<Mutex<Vec<Value>>>,
    pub gone: Arc<AtomicBool>,
    /// 親が終わっても残っている子孫（同じ監督単位）。立てている間は `descendants_gone` が偽。
    pub descendants_alive: Arc<AtomicBool>,
    /// 止める信号でも終わらない。
    pub stuck: Arc<AtomicBool>,
    /// 終わったかを確かめるのに失敗する。
    pub unseen: Arc<AtomicBool>,
    /// グループが空かが分からない。
    pub group_unknown: Arc<AtomicBool>,
    pub kills: Arc<AtomicUsize>,
    pub closes: Arc<AtomicUsize>,
    pub fault: Arc<Mutex<Option<Fault>>>,
    /// この文字列を含む行を、消すまで読まない（書き込みが戻らない）。
    pub unread: Arc<Mutex<Option<&'static str>>>,
    /// 読まないので止まっている書き込みがある。
    pub blocked: Arc<AtomicBool>,
    /// 反応（応答と通知）まで済ませた行の数。
    pub reacted: Arc<AtomicUsize>,
    /// 標準出力に流した行の数と、読む側が次の行を求めた回数。求めた回数のほうが多ければ、流した行は処理し終えている。
    pushed: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
}

impl World {
    pub fn push(&self, line: impl ToString) {
        if let Some(tx) = self.stdout.lock().unwrap().as_ref() {
            self.pushed.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(line.to_string());
        }
    }

    pub fn push_json(&self, value: Value) {
        self.push(value.to_string());
    }

    /// EOF（クラッシュ）。
    pub fn crash(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.stdout.lock().unwrap().take();
    }

    fn react(&self, frame: &Value) {
        let id = frame.get("id").cloned();
        let script = self.script.lock().unwrap().clone();
        match frame.get("method").and_then(Value::as_str) {
            Some("initialize") if !script.no_init_reply => {
                let result = match &script.user_agent {
                    Some(agent) => json!({ "userAgent": agent }),
                    None => json!({}),
                };
                self.push_json(json!({ "id": id, "result": result }));
            }
            Some("account/read") => {
                self.push_json(json!({ "id": id, "result": { "account": script.account } }));
            }
            Some("thread/start" | "thread/resume") => {
                let mut result = json!({ "thread": { "id": script.thread_id } });
                match &script.cwd {
                    None => {
                        result["cwd"] = frame.pointer("/params/cwd").cloned().unwrap_or(Value::Null)
                    }
                    Some(Value::Null) => {}
                    Some(cwd) => result["cwd"] = cwd.clone(),
                }
                if let Some(policy) = &script.policy {
                    result["approvalPolicy"] = json!(policy);
                }
                if let Some(raw) = &script.sandbox_raw {
                    result["sandbox"] = raw.clone();
                } else if let Some(sandbox) = &script.sandbox {
                    result["sandbox"] = if sandbox == "workspaceWrite" {
                        json!({ "type": sandbox, "networkAccess": false, "writableRoots": [],
                            "excludeSlashTmp": true, "excludeTmpdirEnvVar": true })
                    } else {
                        json!({ "type": sandbox, "networkAccess": false })
                    };
                }
                if let Some(reviewer) = &script.reviewer {
                    result["approvalsReviewer"] = json!(reviewer);
                }
                if let Some(permissions) = &script.permissions {
                    result["activePermissionProfile"] = permissions.clone();
                }
                self.push_json(json!({ "id": id, "result": result }));
            }
            Some("turn/start") => {
                // 1つ目は tu1、次は tu2。
                let turn = format!("tu{}", self.count_method("turn/start"));
                if !script.silent_start {
                    self.push_json(json!({ "id": id, "result": { "turn": { "id": turn } } }));
                    self.push_json(json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": turn } } }));
                }
            }
            Some(method) if settings_result(method, "").is_some() => {
                let mut result = settings_result(method, &self.cwd).unwrap();
                (script.settings)(method, self.count_method(method) - 1, &mut result);
                self.push_json(json!({ "id": id, "result": result }));
            }
            Some("thread/backgroundTerminals/clean") => {
                self.push_json(json!({ "id": id, "result": {} }));
            }
            Some("thread/backgroundTerminals/list") => {
                let data = script.terminals.iter().map(|id| json!({ "itemId": id }));
                let data: Vec<Value> = data.collect();
                self.push_json(json!({ "id": id, "result": { "data": data, "nextCursor": null } }));
            }
            Some("turn/interrupt") if script.ack_interrupt => {
                let turn = &frame["params"]["turnId"];
                self.push_json(json!({ "method": "turn/completed", "params": { "threadId": "th1", "turn": { "id": turn, "status": "interrupted" } } }));
            }
            _ => {}
        }
    }

    pub fn sent(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    pub fn methods(&self) -> Vec<String> {
        self.sent()
            .iter()
            .filter_map(|f| f.get("method").and_then(Value::as_str).map(String::from))
            .collect()
    }

    /// 承認の返信（`result.decision` を持つフレーム）の (id, decision)。
    pub fn decisions(&self) -> Vec<(Value, String)> {
        self.sent()
            .iter()
            .filter_map(|f| {
                let decision = f.pointer("/result/decision")?.as_str()?.to_string();
                Some((f.get("id")?.clone(), decision))
            })
            .collect()
    }

    pub fn count_method(&self, method: &str) -> usize {
        self.methods().iter().filter(|m| *m == method).count()
    }

    /// 流した行を、実行側が処理し終えるまで待つ。
    pub fn read_all(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.asked.load(Ordering::SeqCst) <= self.pushed.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "読み終わらない");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// `method` の行を受けて反応し、その反応を実行側が処理し終えるまで待つ。
    pub fn settle(&self, method: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.count_method(method) == 0
            || self.reacted.load(Ordering::SeqCst) < self.total_frames()
            || self.asked.load(Ordering::SeqCst) <= self.pushed.load(Ordering::SeqCst)
        {
            assert!(Instant::now() < deadline, "待ちきれなかった: {method}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn total_frames(&self) -> usize {
        self.sent().len()
    }
}

pub struct Writer(World);
pub struct Reader(Receiver<String>, World);
/// 標準入力。捨てると閉じる。
struct Input(World);

impl Drop for Input {
    fn drop(&mut self) {
        self.0.closes.fetch_add(1, Ordering::SeqCst);
        if !self.0.stuck.load(Ordering::SeqCst) {
            self.0.crash();
        }
    }
}

impl CliInput for Input {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        let unread = || {
            let unread = *self.0.unread.lock().unwrap();
            unread.is_some_and(|text| line.contains(text)) && !self.0.gone.load(Ordering::SeqCst)
        };
        while unread() {
            self.0.blocked.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.0.blocked.store(false, Ordering::SeqCst);
        if self.0.gone.load(Ordering::SeqCst) {
            return Err(AgentError::Exited { code: None });
        }
        let frame: Value = serde_json::from_str(line).unwrap();
        self.0.frames.lock().unwrap().push(frame.clone());
        self.0.react(&frame);
        self.0.reacted.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn write_frame(&mut self, line: &str) -> FrameWrite {
        let fault = self.0.fault.lock().unwrap().take();
        match fault {
            Some(Fault::ZeroBytes) => FrameWrite::ZeroBytes,
            Some(Fault::Partial) => FrameWrite::Partial,
            Some(Fault::Unknown) => FrameWrite::Unknown,
            Some(Fault::Stuck) => {
                while !self.0.gone.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                FrameWrite::Unknown
            }
            None => match self.write_line(line) {
                Ok(()) => FrameWrite::Complete,
                Err(_) => FrameWrite::Unknown,
            },
        }
    }
}

impl CliWriter for Writer {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        Some(Box::new(Input(self.0.clone())))
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        self.0.kills.fetch_add(1, Ordering::SeqCst);
        if !self.0.stuck.load(Ordering::SeqCst) {
            self.0.crash();
        }
        Ok(())
    }

    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        if self.0.unseen.load(Ordering::SeqCst) {
            return Err(AgentError::Io("確かめられない".into()));
        }
        Ok(self
            .0
            .gone
            .load(Ordering::SeqCst)
            .then_some(ProcessExit { code: Some(0) }))
    }

    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        Ok(ProcessExit { code: Some(0) })
    }

    fn descendants_gone(&mut self) -> bool {
        !self.0.descendants_alive.load(Ordering::SeqCst)
    }

    fn process_group(&self) -> Option<u32> {
        Some(4242)
    }

    fn group_empty(&self) -> Option<bool> {
        if self.0.group_unknown.load(Ordering::SeqCst) {
            return None;
        }
        let gone = self.0.gone.load(Ordering::SeqCst);
        Some(gone && !self.0.descendants_alive.load(Ordering::SeqCst))
    }
}

impl CliReader for Reader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        self.1.asked.fetch_add(1, Ordering::SeqCst);
        Ok(self.0.recv().ok())
    }
}

#[derive(Clone)]
pub struct Launcher {
    pub executor: Arc<CodexAppServerExecutor>,
    pub script: Arc<Mutex<Script>>,
    pub worlds: Arc<Mutex<Vec<World>>>,
    pub launches: Arc<AtomicUsize>,
    pub supervision: Supervision,
    /// 登録のあと、子を起こす直前（2回目の検査の前）に呼ぶ。
    pub before_launch: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 起こした子の準備に失敗し、子を残したまま返す。
    pub fails_after_launch: bool,
    /// 子を起こした直後に、このポートのフェンスを閉じる。
    pub fences_after_launch: Option<StopPort>,
}

impl CliLauncher for Launcher {
    type Writer = Writer;
    type Reader = Reader;

    fn executor(&self) -> &dyn Executor {
        self.executor.as_ref()
    }

    fn supervision(&self, _spec: &LaunchSpec) -> Supervision {
        self.supervision
    }

    fn can_hold(&self, _spec: &LaunchSpec) -> bool {
        if let Some(hook) = &self.before_launch {
            hook();
        }
        true
    }

    fn cli_version(&self, _spec: &LaunchSpec) -> Option<String> {
        panic!("Codex では --version を動かさない");
    }

    fn launch(&self, _spec: &LaunchSpec) -> Result<CliChild<Writer, Reader>, AgentError> {
        panic!("検査を通った内容からだけ起こす");
    }

    fn launch_prepared(
        &self,
        _spec: &LaunchSpec,
        prepared: &PreparedLaunch,
    ) -> HeldChild<Writer, Reader> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let world = World {
            cwd: prepared.cwd.to_str().unwrap().to_string(),
            script: Arc::clone(&self.script),
            stdout: Arc::new(Mutex::new(Some(tx))),
            frames: Arc::default(),
            gone: Arc::default(),
            descendants_alive: Arc::new(AtomicBool::new(self.script.lock().unwrap().leaves)),
            stuck: Arc::default(),
            unseen: Arc::default(),
            group_unknown: Arc::default(),
            kills: Arc::default(),
            closes: Arc::default(),
            fault: Arc::default(),
            unread: Arc::default(),
            blocked: Arc::default(),
            reacted: Arc::default(),
            pushed: Arc::default(),
            asked: Arc::default(),
        };
        self.worlds.lock().unwrap().push(world.clone());
        if let Some(port) = &self.fences_after_launch {
            port.set_fence(deck_agent::Fence::Paused);
        }
        if self.fails_after_launch {
            return Err(LaunchFailure {
                error: AgentError::LaunchedThenFailed {
                    reason: "準備の失敗".into(),
                    group: Some(4242),
                    reaped: false,
                },
                child: Some(Box::new(Writer(world))),
            });
        }
        Ok(CliChild {
            pid: 4242,
            stdin: Writer(world.clone()),
            stdout: Reader(rx, world),
        })
    }
}

/// 試験用の隔離確認。`true` を返すものだけを「確認できたホスト」として使う。
#[derive(Debug)]
pub struct StubIsolation(pub bool);

impl deck_agent::HostIsolationCheck for StubIsolation {
    fn verified(&self, _cwd: &std::path::Path) -> bool {
        self.0
    }
}

/// 仮の版。ハッシュ・名前・値は、固定した版で確かめたものではない。
pub static KNOWN: [KnownVersion; 1] = [KnownVersion {
    version: "0.177.4",
    sha256: "test-binary",
    codex_home: &[
        ("config.toml", HomeItem::Settings),
        ("auth.json", HomeItem::Record),
        ("sessions", HomeItem::Record),
    ],
    settings: &[
        ("approval_policy", Setting::Text("on-request")),
        ("features.hooks", Setting::Bool(false)),
        ("mcp_servers", Setting::EmptyTable),
        ("notify", Setting::EmptyArray),
    ],
    ignored: &["features.unified_exec"],
    approvals: Approvals::Asked,
}];

/// 検査を通る置き場所の一式。作業フォルダは `work`。
#[derive(Clone, Debug)]
pub struct Place(pub PathBuf);

impl Place {
    pub fn new(name: &str) -> Self {
        let name = format!("place-{name}-{}", std::process::id());
        let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let place = Self(tmp.canonicalize().unwrap().join(name));
        let _ = std::fs::remove_dir_all(&place.0);
        for dir in ["work", "codex-home", "home", "etc"] {
            std::fs::create_dir_all(place.0.join(dir)).unwrap();
        }
        place.configure(&KNOWN[0], place.work().to_str().unwrap());
        place.put("codex", "binary");
        // 企画の一番上をここにして、試験を動かすリポジトリの中身を見ないようにする。
        place.put(".git/HEAD", "ref: refs/heads/main");
        place
    }

    pub fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    /// 上のフォルダも作って書く。
    pub fn put(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// `cwd` で動かす時の `config.toml` を書く。
    pub fn configure(&self, known: &KnownVersion, cwd: &str) {
        let config = render_config(known, &self.dirs(), &[cwd]).unwrap();
        self.put("codex-home/config.toml", &config);
    }

    fn dirs(&self) -> InputDirs {
        InputDirs {
            codex_home: self.0.join("codex-home"),
            home: self.0.join("home"),
            etc_codex: self.0.join("etc/codex"),
            etc_codex_sha256: None,
        }
    }

    pub fn profile(&self) -> CodexProfile {
        CodexProfile {
            binary: Some(verified(&self.0.join("codex"))),
            dirs: Some(self.dirs()),
            ..base_profile()
        }
    }

    pub fn spec(&self) -> LaunchSpec {
        let mut spec = LaunchSpec::work(self.work());
        spec.generation = Some(new_generation());
        spec.session_id = Some(SessionId(new_generation()));
        spec.route = ExecutorRoute::CodexAppServer;
        spec
    }
}

/// 検査を通ったことにした実行ファイル（試験の置き場所は自分で書けるので、本物の検査は通らない）。
pub fn verified(path: &Path) -> VerifiedBinary {
    VerifiedBinary {
        path: path.to_path_buf(),
        version: KNOWN[0].version,
        sha256: KNOWN[0].sha256.into(),
        identity: BinaryIdentity::from(&std::fs::metadata(path).unwrap()),
    }
}

/// 中身を変えない試験が、いっしょに使う置き場所。
fn shared() -> &'static Place {
    static SHARED: OnceLock<Place> = OnceLock::new();
    SHARED.get_or_init(|| Place::new("shared"))
}

/// [`spec`] の作業フォルダ。
pub fn work() -> &'static str {
    static WORK: OnceLock<String> = OnceLock::new();
    WORK.get_or_init(|| shared().work().to_str().unwrap().to_string())
}

pub fn test_profile() -> CodexProfile {
    shared().profile()
}

fn base_profile() -> CodexProfile {
    CodexProfile {
        known_versions: &KNOWN,
        verified_capabilities: REQUIRED_CAPABILITIES.map(String::from).to_vec(),
        host_isolation: Some(std::sync::Arc::new(StubIsolation(true))),
        ..CodexProfile::default()
    }
}

pub fn ts(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs).unwrap()
}

/// 1つのセッションを動かす試験の一式。
pub struct Harness {
    pub runtime: CliRuntime<Launcher>,
    pub launcher: Launcher,
    pub clock: Arc<AtomicI64>,
    pub hook: Arc<Mutex<Hook>>,
    pub events: Vec<DeckEvent>,
    pub session: SessionId,
    pub generation: LaunchGeneration,
}

pub struct Opts {
    pub profile: CodexProfile,
    pub script: Script,
    pub faults: CodexFaults,
    pub prompt: Option<&'static str>,
    pub interrupt_timeout: Duration,
    /// 準備の1段と、`turn/start` の応答を待つ長さ。
    pub rpc_timeout: Duration,
    pub write_limit: Duration,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            profile: test_profile(),
            script: Script::default(),
            faults: CodexFaults::default(),
            prompt: Some("go"),
            interrupt_timeout: Duration::from_millis(150),
            rpc_timeout: Duration::from_millis(400),
            write_limit: deck_agent::WRITE_LIMIT,
        }
    }
}

pub fn launcher(opts: &Opts) -> Launcher {
    Launcher {
        executor: Arc::new(
            CodexAppServerExecutor::new(opts.profile.clone()).with_faults(opts.faults),
        ),
        script: Arc::new(Mutex::new(opts.script.clone())),
        worlds: Arc::default(),
        launches: Arc::default(),
        supervision: Supervision::ExecutionUnit,
        before_launch: None,
        fails_after_launch: false,
        fences_after_launch: None,
    }
}

pub fn spec(prompt: Option<&str>) -> LaunchSpec {
    let mut spec = shared().spec();
    spec.prompt = prompt.map(String::from);
    spec
}

/// 起動ごとに違う世代。
pub fn new_generation() -> String {
    deck_agent::new_session_id().unwrap().0
}

pub fn runtime_for(
    launcher: &Launcher,
    clock: &Arc<AtomicI64>,
    hook: &Arc<Mutex<Hook>>,
    opts: &Opts,
) -> CliRuntime<Launcher> {
    let clock_for_runtime = Arc::clone(clock);
    let run = |at_recovery: bool| {
        let (clock, hook) = (Arc::clone(clock), Arc::clone(hook));
        move |generation: &Mutex<Option<LaunchGeneration>>, session: &mut dyn ExecutorSession| {
            let hook = hook.lock().unwrap().clone();
            hook.run(at_recovery, &clock, generation, session);
        }
    };
    CliRuntime::new(launcher.clone(), HostId("host".into()))
        .with_stop_port(StopPort::new(1))
        .with_close_grace(Duration::from_millis(100))
        .with_init_timeouts(Duration::from_millis(400), opts.rpc_timeout)
        .with_interrupt_timeout(opts.interrupt_timeout)
        .with_write_limit(opts.write_limit)
        .with_clock(move || ts(clock_for_runtime.load(Ordering::SeqCst)))
        .with_pre_writer_hook(run(false))
        .with_pre_recovery_hook(run(true))
}

impl Hook {
    fn run(
        &self,
        at_recovery: bool,
        clock: &AtomicI64,
        generation: &Mutex<Option<LaunchGeneration>>,
        session: &mut dyn ExecutorSession,
    ) {
        match self {
            Hook::Many(hooks) => {
                for hook in hooks {
                    hook.run(at_recovery, clock, generation, session);
                }
            }
            Hook::AtRecovery(hook) if at_recovery => hook.run(false, clock, generation, session),
            _ if at_recovery => {}
            Hook::None | Hook::AtRecovery(_) => {}
            Hook::AdvanceClockTo(secs) => clock.store(*secs, Ordering::SeqCst),
            Hook::BumpGeneration => {
                let mut generation = generation.lock().unwrap();
                *generation = generation.map(|now| LaunchGeneration(now.0 + 1));
            }
            Hook::RevokeScope(id) => session.revoke_send(id),
            Hook::Call(act) => act(),
            Hook::Line(line) => {
                let _ = session.line(line, ts(T0));
            }
        }
    }
}

/// 起こして、準備ができるまで待つ。断られたら、終わるまで待って理由を返す。取り出した出来事も返す。
pub fn start_ready(
    runtime: &mut dyn AgentRuntime,
    spec: LaunchSpec,
) -> Result<(StartedSession, Vec<DeckEvent>), AgentError> {
    let started = runtime.start(spec)?;
    let (mut events, mut refused) = (Vec::new(), None);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        events.extend(runtime.drain_events());
        for signal in runtime.drain_signals() {
            match signal {
                ExecutorSignal::Ready { session, .. } if session == started.id => {
                    return Ok((started, events));
                }
                ExecutorSignal::Refused {
                    session, reason, ..
                } if session == started.id => {
                    refused = Some(AgentError::Spawn(format!("起動を断った: {reason}")));
                }
                _ => {}
            }
        }
        let over = |event: &DeckEvent| matches!(event, DeckEvent::SessionUpdated(s) if s.id == started.id && s.state == SessionState::Failed);
        if events.iter().any(over) {
            return Err(refused.expect("理由は、終わりより前に出る"));
        }
        assert!(Instant::now() < deadline, "準備が終わらない");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 手が空くのを待って、次のターンを始める。試行の ID は `attempt`。
pub fn start_turn(runtime: &mut dyn AgentRuntime, id: &SessionId, attempt: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !runtime.can_start_turn(id) {
        assert!(Instant::now() < deadline, "手が空かない");
        std::thread::sleep(Duration::from_millis(1));
    }
    runtime.start_turn(id, attempt, attempt).unwrap();
}

impl Harness {
    pub fn try_new(opts: Opts) -> Result<Self, AgentError> {
        let launcher = launcher(&opts);
        let clock = Arc::new(AtomicI64::new(T0));
        let hook = Arc::new(Mutex::new(Hook::None));
        let mut runtime = runtime_for(&launcher, &clock, &hook, &opts);
        let (started, events) = start_ready(&mut runtime, spec(opts.prompt))?;
        let generation = runtime.generation(&started.id).expect("起動世代");
        if opts.prompt.is_some() {
            // 最初の発言は積むだけなので、相手がターンを始めるまで待つ。試験が流す行が、その前に届かないようにする。
            let world = launcher.worlds.lock().unwrap().last().unwrap().clone();
            world.settle("turn/start");
        }
        Ok(Self {
            runtime,
            launcher,
            clock,
            hook,
            events,
            session: started.id,
            generation,
        })
    }

    pub fn new() -> Self {
        Self::try_new(Opts::default()).expect("起動できる")
    }

    pub fn world(&self) -> World {
        self.launcher.worlds.lock().unwrap().last().unwrap().clone()
    }

    pub fn drain(&mut self) -> &[DeckEvent] {
        let new = self.runtime.drain_events();
        self.events.extend(new);
        &self.events
    }

    pub fn wait_until(&mut self, what: &str, cond: impl Fn(&Harness) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.drain();
            if cond(self) {
                return;
            }
            assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn sender(&mut self) -> Box<dyn ApprovalSender> {
        let (route, generation) = (ExecutorRoute::CodexAppServer, self.generation);
        let sender = self
            .runtime
            .approval_sender(route, &self.session, generation);
        sender.expect("送り口")
    }

    /// 答えたか期限になった要求が、`AttentionResolved` を出さずに閉じた（記録するのは、答えを保存した側）。
    pub fn assert_closed(&mut self, request_id: &str) {
        // 答えが戻る前に閉じている。待って見ると、会話ごと回収されて消えたものと見分けられない。
        self.drain();
        assert_ne!(self.last_state(), Some(SessionState::WaitingPermission));
        assert!(self.resolved().is_empty(), "{:?}", self.resolved());
        assert_eq!(self.sender().choices(request_id), Ok(Vec::new()));
    }

    /// 判断待ち（権限）の Deck 要求 ID のうち、n 件目。
    pub fn card(&mut self, n: usize) -> (String, String) {
        self.wait_until("判断待ち", |h| h.cards().len() > n);
        let id = self.cards()[n].clone();
        let fingerprint = self
            .runtime
            .approval_fingerprint(&self.session, &id)
            .expect("指紋");
        (id, fingerprint)
    }

    pub fn cards(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|e| match e {
                DeckEvent::AttentionOpened(item) if item.kind == AttentionKind::Permission => {
                    item.permission.as_ref().map(|p| p.request_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn resolved(&self) -> Vec<&deck_api::AttentionResolved> {
        self.events
            .iter()
            .filter_map(|e| match e {
                DeckEvent::AttentionResolved(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    pub fn last_state(&self) -> Option<SessionState> {
        self.events.iter().rev().find_map(|e| match e {
            DeckEvent::SessionUpdated(s) => Some(s.state),
            _ => None,
        })
    }

    pub fn answer(
        &self,
        request_id: &str,
        fingerprint: &str,
        choice: ApprovalChoice,
    ) -> ApprovalAnswer {
        ApprovalAnswer {
            route: ExecutorRoute::CodexAppServer,
            session: self.session.clone(),
            generation: self.generation,
            request_id: request_id.into(),
            fingerprint: fingerprint.into(),
            decided_by: "user".into(),
            decided_at: ts(T0 + 1),
            choice,
            deadline: ts(DEADLINE),
            stamp: None,
        }
    }

    pub fn expiry(&self, request_id: &str, fingerprint: &str) -> ApprovalExpiry {
        ApprovalExpiry {
            route: ExecutorRoute::CodexAppServer,
            session: self.session.clone(),
            generation: self.generation,
            request_id: request_id.into(),
            fingerprint: fingerprint.into(),
            deadline: ts(DEADLINE),
            expired_at: ts(DEADLINE),
        }
    }

    /// server 発の command 承認要求を流す。
    pub fn command_request(&self, rpc: Value, command: &str, cwd: &str, decisions: Option<Value>) {
        let mut params = json!({
            "threadId": "th1", "turnId": "tu1", "itemId": "it1", "command": command, "cwd": cwd,
        });
        if let Some(decisions) = decisions {
            params["availableDecisions"] = decisions;
        }
        self.world().push_json(json!({
            "id": rpc, "method": "item/commandExecution/requestApproval", "params": params,
        }));
    }
}

/// [`make_ready`] の途中：thread が決まり、2回目の読み返しの応答を待つ所まで。
pub fn make_ready_until_thread(session: &mut dyn ExecutorSession, cwd: &str) {
    drive(session, cwd, true);
}

/// セッションを直接動かして、起動の入力の最後の検査を待つ所まで進める。
pub fn make_ready_until_inputs(session: &mut dyn ExecutorSession, cwd: &str) {
    drive(session, cwd, false);
}

/// セッションを直接動かして、準備ができた所まで進める。
pub fn make_ready(session: &mut dyn ExecutorSession, cwd: &str) {
    make_ready_until_inputs(session, cwd);
    session.admit(None, ts(T0)).expect("入力の検査の段");
    assert_eq!(session.readiness(), deck_agent::Readiness::Ready);
}

fn drive(session: &mut dyn ExecutorSession, cwd: &str, until_thread: bool) {
    let mut frames = session.started(ts(T0)).replies;
    while let Some(frame) = frames.pop() {
        let frame: Value = serde_json::from_str(&frame).unwrap();
        let result = match frame["method"].as_str().unwrap() {
            "initialized" => continue,
            "initialize" => json!({ "userAgent": "codex/0.177.4" }),
            "account/read" => json!({ "account": { "type": "chatgpt" } }),
            "thread/start" => json!({
                "thread": { "id": "th1" }, "cwd": cwd, "approvalPolicy": "on-request",
                "sandbox": { "type": "readOnly", "networkAccess": false },
                "approvalsReviewer": "user",
            }),
            method => settings_result(method, cwd).unwrap(),
        };
        let line = json!({ "id": frame["id"], "result": result }).to_string();
        frames.extend(session.line(&line, ts(T0)).replies);
        if until_thread && frame["method"] == "thread/start" {
            return;
        }
    }
}

/// 起動して、1件の command 承認が開くところまで進める。
pub fn with_command_card(rpc: Value) -> (Harness, String, String) {
    let mut h = Harness::new();
    h.command_request(rpc, "ls", work(), None);
    let (id, fp) = h.card(0);
    (h, id, fp)
}
