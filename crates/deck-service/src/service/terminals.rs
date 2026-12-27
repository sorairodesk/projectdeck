//! 作業場所で開くターミナル（#170）の本体：だれに、どこで開かせ、いつ閉じるか。
//!
//! 部品（擬似端末、時間の決まり、同時の数、記録）は [`crate::terminal`]、要求がだれのものかを見出しから
//! 読むのと WebSocket は `http/terminals.rs`。端末の中身（打った文字と出力）は、つないだ画面のほかへ渡さない。
//! 保存・出来事・通知・記録のどれにも入れない。
//!
//! MCP の道具にはしない。要求を通す前に、いつも [`Rules::allow`] で今のスイッチを読む。
//!
//! ロックは2つ。[`Terminals::open`]（一覧）を持ったまま [`Open::link`]（つながり）を取ってよい。どちらを
//! 持ったままでも、[`Service`] のほかのロックは取らない。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use deck_api::*;
use deck_sources::{Exclusions, GH_CONFIG_DIR};
use tokio::sync::watch;

use super::claude_account::RecordedAccount;
use super::{Service, api_error, conflict, lock, not_found, project_of};
use crate::Clock;
use crate::terminal::access::Actor;
use crate::terminal::env::{Accounts, shell_env};
use crate::terminal::lifecycle::{Lifecycle, Verdict};
use crate::terminal::limits::{self, room};
use crate::terminal::log::{
    CloseReason, Event, Place, RefuseReason, TERMINAL_LOG_FILE, TerminalLog, Who,
};
use crate::terminal::pty::{Closed, Ended, Size, Spawn, Terminal, View};
use crate::terminal::ring::{CAPACITY, Replay};
use crate::terminal::settings::{self, Settings, TERMINAL_SETTINGS_FILE};

/// 時間とスイッチを見る間隔。
const TICK: Duration = Duration::from_secs(1);
/// サービスを止めるとき、端末が片付くのを待つ時間。閉じるのにかかる時間（`pty` の `GRACE` と `GIVE_UP`）より
/// 長くする。
const STOP_WAIT: Duration = Duration::from_secs(10);
/// 描き直させるために窓の大きさを変えてから、戻すまで。
const REDRAW: Duration = Duration::from_millis(50);

/// `--standby` で起こしたとき。
const NOT_HERE: &str = "この起動では端末を使えない（待機の起動）";

/// 要求してきた相手。見出しから読むのは `http/terminals.rs`。
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    pub actor: Actor,
    /// Tailscale の login（見出しを信じてよいときだけ）。
    pub login: Option<String>,
    /// 相手のアドレス。
    pub from: Option<String>,
}

impl Caller {
    fn who(&self) -> Who<'_> {
        Who {
            actor: Some(self.actor),
            login: self.login.as_deref(),
            from: self.from.as_deref(),
        }
    }
}

/// 断る。わけは記録に、文は相手に出す。
struct Refused {
    why: RefuseReason,
    error: ApiError,
}

impl Refused {
    fn new(why: RefuseReason, kind: ApiErrorKind, message: impl Into<String>) -> Self {
        Self {
            why,
            error: api_error(kind, message),
        }
    }
}

/// スイッチと記録。端末ごとにも持つ。
struct Rules {
    switch: PathBuf,
    log: TerminalLog,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl Rules {
    /// 今のスイッチで `actor` に使わせてよいか。
    fn allow(&self, actor: Actor) -> Result<(), Refused> {
        let off = |message: String| {
            Refused::new(RefuseReason::SwitchedOff, ApiErrorKind::Forbidden, message)
        };
        let now = settings::load(&self.switch).map_err(off)?;
        if now.allows(actor) {
            Ok(())
        } else if now.enabled {
            Err(off(
                "エージェントには端末を使わせない設定になっている".into()
            ))
        } else {
            Err(off("端末は使わない設定になっている（画面で入れる）".into()))
        }
    }

    /// 1行足す。小さな追記なので、その場で書く。書けなくても端末は止めない。
    fn record(&self, who: Option<Who<'_>>, place: Place<'_>, event: Event) {
        if let Err(error) = self.log.record(self.clock.now(), who, place, event) {
            eprintln!("deck-service: 端末の記録を書けない: {error}");
        }
    }
}

/// 端末の置き場。`--standby` では作らない。
pub(super) struct Terminals {
    rules: Arc<Rules>,
    /// この中では開かない（設定の `exclude_dirs` など）。
    excluded: Exclusions,
    /// 開いているもの（開いた順）。数えてから起こすまでと、スイッチを変えて閉じ始めるまでは、この鍵の中で
    /// 行う。
    open: Mutex<Vec<Arc<Open>>>,
}

/// 開いている端末1つ。
pub(crate) struct Open {
    about: TerminalSummary,
    owner: Actor,
    terminal: Terminal,
    link: Mutex<Link>,
    /// つないだ回数。最後につないだ画面の番号になる。[`Self::link`] を持ったまま変える。
    turn: watch::Sender<u64>,
    /// 閉じるよう頼まれたわけと、頼んだもの。最初の1つだけ。
    asked: OnceLock<(CloseReason, Option<Caller>)>,
    /// つながっている画面への、もうすぐ閉じる知らせ（わけと残りの秒）。
    notice: watch::Sender<Option<(TerminalCloseReason, u64)>>,
    /// 片付いて、一覧からも外れた。
    gone: watch::Sender<bool>,
    rules: Arc<Rules>,
}

/// つながりの様子。
struct Link {
    life: Lifecycle,
    connected: bool,
    size: Size,
}

/// つないでいる画面。捨てると切れたことになる。
pub(crate) struct Connection {
    open: Arc<Open>,
    turn: u64,
    caller: Caller,
}

impl Drop for Connection {
    fn drop(&mut self) {
        {
            let mut link = lock(&self.open.link);
            // ほかの画面が取ったあとなら、つながったまま。
            if self.is_current() {
                link.connected = false;
                link.life.disconnect(Instant::now());
            }
        }
        self.open
            .record(Some(self.caller.who()), Event::Disconnected);
    }
}

impl Connection {
    /// まだほかの画面に取られていない。
    fn is_current(&self) -> bool {
        *self.open.turn.borrow() == self.turn
    }

    /// ほかの画面に取られるまで待つ。
    pub(crate) async fn taken(&self) {
        let mut turn = self.open.turn.subscribe();
        let _ = turn.wait_for(|turn| *turn != self.turn).await;
    }

    /// 打つ。シェルの側が読まなければ待つ。取られたあとは打てない。
    pub(crate) async fn type_in(&self, typed: &[u8]) -> Result<(), Closed> {
        if !self.is_current() || !self.open.keep_allowed() {
            return Err(Closed);
        }
        lock(&self.open.link).life.typed(Instant::now());
        tokio::select! {
            biased;
            () = self.taken() => Err(Closed),
            written = self.open.terminal.write(typed) => written,
        }
    }

    /// 全画面のプログラムに描き直させる。取られたあとは何もしない（次の画面の大きさを揺らさない）。
    pub(crate) async fn redraw(&self) {
        if self.is_current() {
            self.open.redraw().await;
        }
    }

    /// 窓の大きさを変える。取られたあとは変えられない。
    pub(crate) fn resize(&self, cols: u16, rows: u16) {
        let mut link = lock(&self.open.link);
        if self.is_current() {
            link.size = Size { cols, rows };
            // もう閉じていれば、することはない。
            let _ = self.open.terminal.resize(link.size);
        }
    }
}

impl Open {
    fn record(&self, who: Option<Who<'_>>, event: Event) {
        let about = &self.about;
        let place = Place {
            terminal: Some(&about.id),
            host: Some(&about.host.0),
            project: about.project.as_ref().map(|id| id.0.as_str()),
            track: about.track.as_ref().map(|id| id.0.as_str()),
            session: Some(&about.session.0),
        };
        self.rules.record(who, place, event);
    }

    pub(crate) fn summary(&self) -> TerminalSummary {
        TerminalSummary {
            connected: lock(&self.link).connected,
            ..self.about.clone()
        }
    }

    /// 画面をつなぐ。前の画面は `Taken` を受け取る。もう閉じる所なら、溜めた出力も渡さずに、わけを返す。
    pub(crate) fn attach(
        self: &Arc<Self>,
        caller: Caller,
        after: Option<u64>,
        max_bytes: Option<u32>,
    ) -> Result<(Replay, View, Connection), TerminalCloseReason> {
        // 探してから、ここへ来るまでに変わっていることがある。
        self.keep_allowed();
        if let Some((reason, _)) = self.asked.get() {
            return Err(shown(*reason));
        }
        if *self.gone.borrow() {
            return Err(TerminalCloseReason::Shell);
        }
        let max = max_bytes.map_or(CAPACITY, |max| max as usize);
        let (replay, view, turn) = {
            // 番号の順と、端末が見ている「今の画面」の順をそろえるため、同じ鍵の中でつなぐ。
            let mut link = lock(&self.link);
            let (replay, view) = self.terminal.attach(after, max);
            // 前の画面が描き直しの途中（[`Self::redraw`]）で切れていると、行が1つ少ないまま残っている。
            let _ = self.terminal.resize(link.size);
            link.connected = true;
            link.life.connect(Instant::now());
            let turn = *self.turn.borrow() + 1;
            self.turn.send_replace(turn);
            (replay, view, turn)
        };
        self.record(Some(caller.who()), Event::Connected);
        let connection = Connection {
            open: self.clone(),
            turn,
            caller,
        };
        Ok((replay, view, connection))
    }

    /// 全画面のプログラムに描き直させる。流し直しが途中から始まったときに使う。
    async fn redraw(&self) {
        let Size { cols, rows } = lock(&self.link).size;
        let other = if rows > 1 { rows - 1 } else { rows + 1 };
        let _ = self.terminal.resize(Size { cols, rows: other });
        tokio::time::sleep(REDRAW).await;
        // 待っている間に画面が大きさを変えていれば、そちらにする。
        let size = lock(&self.link).size;
        let _ = self.terminal.resize(size);
    }

    pub(crate) fn notices(&self) -> watch::Receiver<Option<(TerminalCloseReason, u64)>> {
        self.notice.subscribe()
    }

    /// 閉じたわけ。
    pub(crate) fn why_closed(&self, ended: Ended) -> TerminalCloseReason {
        shown(self.reason(ended))
    }

    fn reason(&self, ended: Ended) -> CloseReason {
        if ended.by_shell {
            return CloseReason::Shell;
        }
        // 頼まれていないのに閉じるのは、実行環境ごと止まったときだけ。
        self.asked
            .get()
            .map_or(CloseReason::ServiceStopped, |(reason, _)| *reason)
    }

    /// 閉じ始める。片付くのは [`Self::gone`] で待つ。
    fn close(&self, reason: CloseReason, caller: Option<&Caller>) {
        let _ = self.asked.set((reason, caller.cloned()));
        self.terminal.close();
    }

    /// 片付いて、一覧から外れるまで待つ。
    pub(crate) async fn gone(&self) {
        let _ = self.gone.subscribe().wait_for(|gone| *gone).await;
    }

    /// スイッチがまだ許しているか。許していなければ閉じ始める。
    fn keep_allowed(&self) -> bool {
        let allowed = self.rules.allow(self.owner).is_ok();
        if !allowed {
            self.close(CloseReason::SwitchedOff, None);
        }
        allowed
    }

    /// 時間とスイッチを見る。
    fn tick(&self, now: Instant) {
        if !self.keep_allowed() {
            return;
        }
        let running = self.terminal.running();
        let verdict = {
            let mut link = lock(&self.link);
            link.life.foreground(running, now);
            link.life.check(now)
        };
        match verdict {
            Verdict::Keep => {}
            Verdict::Notice(reason, left) => {
                self.notice
                    .send_replace(Some((shown(reason.into()), left.as_secs())));
            }
            Verdict::Close(reason) => self.close(reason.into(), None),
        }
    }
}

fn shown(reason: CloseReason) -> TerminalCloseReason {
    match reason {
        CloseReason::Shell => TerminalCloseReason::Shell,
        CloseReason::Asked => TerminalCloseReason::Asked,
        CloseReason::AskedAll => TerminalCloseReason::AskedAll,
        CloseReason::SwitchedOff => TerminalCloseReason::SwitchedOff,
        CloseReason::Idle => TerminalCloseReason::Idle,
        CloseReason::Detached => TerminalCloseReason::Detached,
        CloseReason::Longest => TerminalCloseReason::Longest,
        CloseReason::ServiceStopped => TerminalCloseReason::ServiceStopped,
    }
}

/// 終わるまで見張り、片付いたら記録して一覧から外す。
async fn watch_over(terminals: Arc<Terminals>, open: Arc<Open>) {
    let mut ticks = tokio::time::interval(TICK);
    let ended = loop {
        tokio::select! {
            ended = open.terminal.ended() => break ended,
            _ = ticks.tick() => open.tick(Instant::now()),
        }
    };
    let reason = open.reason(ended);
    let caller = match open.asked.get() {
        Some((asked, caller)) if *asked == reason => caller.as_ref(),
        _ => None,
    };
    open.record(
        caller.map(Caller::who),
        Event::Closed {
            reason,
            ended,
            bytes: open.terminal.output_bytes(),
        },
    );
    lock(&terminals.open).retain(|other| !Arc::ptr_eq(other, &open));
    open.gone.send_replace(true);
}

impl Terminals {
    /// `actor` が触れてよい端末。ないものと、触れてはいけないものは、同じ答えにする。
    fn find(&self, caller: &Caller, id: &str) -> Result<Arc<Open>, ApiError> {
        self.rules
            .allow(caller.actor)
            .map_err(|refused| refused.error)?;
        let found = lock(&self.open)
            .iter()
            .find(|open| open.about.id == id)
            .cloned();
        match found {
            Some(open) if caller.actor.can_touch(open.owner) => Ok(open),
            Some(open) => {
                open.record(Some(caller.who()), Event::Refused(RefuseReason::NotAllowed));
                Err(not_found("その端末"))
            }
            None => Err(not_found("その端末")),
        }
    }

    fn manage(&self, caller: &Caller, what: &str) -> Result<(), ApiError> {
        if caller.actor.can_manage() {
            return Ok(());
        }
        self.rules.record(
            Some(caller.who()),
            Place::default(),
            Event::Refused(RefuseReason::NotAllowed),
        );
        Err(api_error(
            ApiErrorKind::Forbidden,
            format!("{what}のは Deck の画面からだけ"),
        ))
    }
}

/// 開く場所。
struct Where {
    dir: PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    shell: PathBuf,
    project: Option<ProjectId>,
    track: Option<TrackId>,
}

impl Service {
    /// 端末を使えるようにする（スイッチは別。既定は切れている）。`excluded` の中では開かない。
    pub fn enable_terminals(&self, data_dir: &Path, excluded: Exclusions) -> Result<(), String> {
        self.terminals
            .set(Arc::new(Terminals {
                rules: Arc::new(Rules {
                    switch: data_dir.join(TERMINAL_SETTINGS_FILE),
                    log: TerminalLog::new(data_dir.join(TERMINAL_LOG_FILE)),
                    clock: self.clock.clone(),
                }),
                excluded,
                open: Mutex::default(),
            }))
            .map_err(|_| "端末はもう使えるようにしてある".to_string())
    }

    fn terminals(&self) -> Result<&Arc<Terminals>, ApiError> {
        self.terminals
            .get()
            .ok_or_else(|| api_error(ApiErrorKind::Forbidden, NOT_HERE))
    }

    /// 要求がだれのものか決まらずに断ったことを残す。トークンのない Deck では端末を使えないので残さない。
    pub(crate) fn note_terminal_refusal(&self, from: Option<&str>, why: RefuseReason) {
        if why == RefuseReason::TokenNotConfigured {
            return;
        }
        if let Some(terminals) = self.terminals.get() {
            let who = Who {
                actor: None,
                login: None,
                from,
            };
            terminals
                .rules
                .record(Some(who), Place::default(), Event::Refused(why));
        }
    }

    /// 使えるか・上限・開いている端末。使えないときも答える。
    pub(crate) fn terminal_list(&self, actor: Actor) -> TerminalList {
        let Ok(terminals) = self.terminals() else {
            return no_terminals(NOT_HERE.to_string());
        };
        let refused = terminals.rules.allow(actor).err();
        let switch = settings::load(&terminals.rules.switch).unwrap_or(Settings::OFF);
        TerminalList {
            available: refused.is_none(),
            settings: actor.can_manage().then_some(TerminalSettings {
                enabled: switch.enabled,
                agents: switch.agents,
            }),
            terminals: lock(&terminals.open)
                .iter()
                .filter(|open| actor.can_touch(open.owner))
                .map(|open| open.summary())
                .collect(),
            ..no_terminals(refused.map(|refused| refused.error.message))
        }
    }

    /// スイッチを変える。使わせなくした端末は閉じ始めるので、呼ぶ側が [`Open::gone`] で待つ。残せなかった
    /// ときも、閉じるほうは行う。
    pub(crate) fn switch_terminals(
        &self,
        caller: &Caller,
        to: TerminalSettings,
    ) -> Result<Vec<Arc<Open>>, ApiError> {
        let terminals = self.terminals()?;
        terminals.manage(caller, "端末のスイッチを変える")?;
        let to = Settings {
            enabled: to.enabled,
            agents: to.agents,
        };
        let open = lock(&terminals.open);
        let saved = settings::save(&terminals.rules.switch, to);
        let closing: Vec<_> = open
            .iter()
            .filter(|open| !to.allows(open.owner))
            .cloned()
            .collect();
        for open in &closing {
            open.close(CloseReason::SwitchedOff, Some(caller));
        }
        saved.map_err(|error| {
            api_error(
                ApiErrorKind::Internal,
                format!("端末のスイッチを残せない: {error}"),
            )
        })?;
        terminals
            .rules
            .record(Some(caller.who()), Place::default(), Event::Switched(to));
        Ok(closing)
    }

    /// 開く。ほかの処理を待つことがあるので、実行環境のスレッドの外で呼ぶ（tokio の中ではある）。
    pub(crate) fn open_terminal(
        self: &Arc<Self>,
        caller: &Caller,
        request: &OpenTerminalRequest,
    ) -> Result<TerminalSummary, ApiError> {
        let terminals = self.terminals()?;
        let summary = self
            .try_open_terminal(terminals, caller, request)
            .map_err(|refused| {
                // 確かめていない文字列は記録に入れない。
                let session = self.owned_session(&request.session).ok().map(|s| s.id);
                let place = Place {
                    session: session.as_ref().map(|id| id.0.as_str()),
                    ..Place::default()
                };
                terminals
                    .rules
                    .record(Some(caller.who()), place, Event::Refused(refused.why));
                refused.error
            })?;
        if caller.actor == Actor::Token {
            // 送るのを待たせない。
            let (service, summary) = (self.clone(), summary.clone());
            tokio::task::spawn_blocking(move || service.notify_terminal_opened(&summary));
        }
        Ok(summary)
    }

    fn try_open_terminal(
        &self,
        terminals: &Arc<Terminals>,
        caller: &Caller,
        request: &OpenTerminalRequest,
    ) -> Result<TerminalSummary, Refused> {
        terminals.rules.allow(caller.actor)?;
        let not_now = |error| Refused {
            why: RefuseReason::NotNow,
            error,
        };
        self.refuse_while_draining().map_err(not_now)?;
        let place = self
            .terminal_place(terminals, &request.session)
            .map_err(|error| Refused {
                why: RefuseReason::Place,
                error,
            })?;
        // 見てから開き終わるまでに、ファイルの書き換えが始まらないように持っておく。
        let _runtime = lock(&self.runtime);
        self.ensure_dir_free(&place.dir.to_string_lossy())
            .map_err(not_now)?;

        let mut open = lock(&terminals.open);
        // 待っている間に、スイッチが切れたり、サービスが止まり始めたりしたかもしれない。止めるほうは、印を
        // 付けてからこの鍵を取る。
        terminals.rules.allow(caller.actor)?;
        if self.stopping.load(Ordering::SeqCst) {
            return Err(not_now(conflict("サービスを止めている途中")));
        }
        let host = self.devices.service_host().clone();
        room(
            open.iter()
                .map(|open| (open.about.host.0.as_str(), open.owner)),
            &host.0,
            caller.actor,
        )
        .map_err(|full| {
            let message = match caller.actor {
                Actor::Person => full.to_string(),
                // どちらの上限かを言うと、見せていない人の端末の数が分かる。
                Actor::Token => "この PC では、今はこれ以上端末を開けない".into(),
            };
            Refused::new(full.into(), ApiErrorKind::Conflict, message)
        })?;
        let failed =
            |message: String| Refused::new(RefuseReason::Failed, ApiErrorKind::Internal, message);
        let id = new_id().map_err(|error| failed(format!("端末の ID を作れない: {error}")))?;
        let size = Size {
            cols: request.cols,
            rows: request.rows,
        };
        let terminal = Terminal::open(&Spawn {
            shell: place.shell,
            dir: place.dir,
            env: place.env,
            size,
        })
        .map_err(|error| {
            Refused::new((&error).into(), ApiErrorKind::Internal, error.to_string())
        })?;
        let opened = Arc::new(Open {
            about: TerminalSummary {
                id,
                owner: match caller.actor {
                    Actor::Person => TerminalOwner::Person,
                    Actor::Token => TerminalOwner::Token,
                },
                host,
                session: request.session.clone(),
                project: place.project,
                track: place.track,
                opened_at: self.clock.now(),
                connected: false,
            },
            owner: caller.actor,
            terminal,
            link: Mutex::new(Link {
                life: Lifecycle::new(Instant::now()),
                connected: false,
                size,
            }),
            turn: watch::Sender::new(0),
            asked: OnceLock::new(),
            notice: watch::Sender::new(None),
            gone: watch::Sender::new(false),
            rules: terminals.rules.clone(),
        });
        opened.record(Some(caller.who()), Event::Opened);
        open.push(opened.clone());
        drop(open);
        let summary = opened.summary();
        tokio::spawn(watch_over(terminals.clone(), opened));
        Ok(summary)
    }

    /// セッションから、開く場所と渡す環境を決める。変更（diff）を見られる worktree だけ。
    ///
    /// 終わった PR の worktree の片付けが、使っているかを確かめ終えてから外すまでの短い間に開くと、外されて
    /// いく worktree で開くことがある（作業は失わない。シェルのいるフォルダがなくなるだけ）。
    fn terminal_place(&self, terminals: &Terminals, id: &SessionId) -> Result<Where, ApiError> {
        let (dir, _) = self.work_dir(id, "端末を開ける")?;
        let session = self.owned_session(id)?;
        let named = session.cwd.as_deref().map(Path::new);
        if terminals.excluded.excludes(&dir)
            || named.is_some_and(|cwd| terminals.excluded.excludes(cwd))
        {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "Deck に出さないと決めたフォルダなので、端末を開けない",
            ));
        }
        let targets = self.targets_of_session(id);
        let track = targets.iter().find_map(|target| match target {
            BindingTarget::Track(id) => Some(id.clone()),
            _ => None,
        });
        let tracks = lock(&self.inner).store.state()?.tracks;
        let project = targets
            .iter()
            .find_map(|target| project_of(target, &tracks))
            .cloned();
        let gh = self
            .gh_env_of_session(id)
            .into_iter()
            .find(|(name, _)| name == GH_CONFIG_DIR)
            .map(|(_, dir)| dir);
        let claude = self.terminal_claude_dir(id, project.as_ref())?;
        let shell = std::env::var_os("SHELL")
            .filter(|shell| !shell.is_empty())
            .map_or_else(|| PathBuf::from("/bin/sh"), PathBuf::from);
        let slot = crate::workspace::slot_of(&dir).map(|slot| slot.env());
        let env = shell_env(
            std::env::vars_os(),
            shell.as_os_str(),
            slot.unwrap_or_default(),
            Accounts {
                gh: gh.as_deref().map(AsRef::as_ref),
                claude: claude.as_deref().map(Path::as_os_str),
            },
        );
        Ok(Where {
            dir,
            env,
            shell,
            project,
            track,
        })
    }

    /// このセッションの Claude のアカウントのフォルダ。起こし直すとき（`session_account`）と同じ名前を使う。
    /// ログインしているかは確かめない（端末の中でログインし直せるように）。フォルダが分からなければ、黙って
    /// 既定のログインに回さずに断る。
    fn terminal_claude_dir(
        &self,
        id: &SessionId,
        project: Option<&ProjectId>,
    ) -> Result<Option<PathBuf>, ApiError> {
        let name = match self.recorded_account(id)? {
            RecordedAccount::Named(name) => Some(name),
            RecordedAccount::DefaultLogin => None,
            RecordedAccount::Unknown => self
                .claude_accounts()?
                .selected
                .into_iter()
                .find(|selected| Some(&selected.project) == project)
                .and_then(|selected| selected.account),
        };
        let Some(name) = name else { return Ok(None) };
        let account = self
            .claude_accounts
            .get()
            .and_then(|set| set.accounts.for_account(&name, self.devices.service_host()));
        let dir = match account {
            None => Err("claude-accounts.json にない".to_string()),
            Some(Err(reason)) => Err(reason),
            Some(Ok(account)) => account.local_dir(std::env::var_os("HOME").as_deref()),
        };
        dir.map(Some).map_err(|reason| {
            conflict(format!(
                "この作業の Claude のアカウント {name} のフォルダが分からないので、端末を開けない（{reason}）"
            ))
        })
    }

    /// つなぐ相手を探す。
    pub(crate) fn find_terminal(&self, caller: &Caller, id: &str) -> Result<Arc<Open>, ApiError> {
        self.terminals()?.find(caller, id)
    }

    /// 1つ閉じ始める。
    pub(crate) fn close_terminal(&self, caller: &Caller, id: &str) -> Result<Arc<Open>, ApiError> {
        let open = self.find_terminal(caller, id)?;
        open.close(CloseReason::Asked, Some(caller));
        Ok(open)
    }

    /// 全部閉じ始める。
    pub(crate) fn close_all_terminals(&self, caller: &Caller) -> Result<Vec<Arc<Open>>, ApiError> {
        let terminals = self.terminals()?;
        terminals.manage(caller, "全部の端末を閉じる")?;
        let closing = lock(&terminals.open).clone();
        for open in &closing {
            open.close(CloseReason::AskedAll, Some(caller));
        }
        Ok(closing)
    }

    /// worktree の片付けに見せるセッション。端末を開いている間は、作業中として扱わせて、その worktree に
    /// 触らせない。
    pub(super) fn hold_for_terminals(&self, mut sessions: Vec<AgentSession>) -> Vec<AgentSession> {
        if let Some(terminals) = self.terminals.get() {
            let open = lock(&terminals.open);
            for session in &mut sessions {
                if open.iter().any(|open| open.about.session == session.id) {
                    session.state = SessionState::Working;
                }
            }
        }
        sessions
    }

    /// サービスを止めるときに全部閉じて、片付くまで待つ。`stopping` を立ててから、同期の処理として呼ぶ。
    pub(super) fn stop_terminals(&self) {
        let Some(terminals) = self.terminals.get() else {
            return;
        };
        let closing = lock(&terminals.open).clone();
        for open in &closing {
            open.close(CloseReason::ServiceStopped, None);
        }
        let started = Instant::now();
        while closing.iter().any(|open| !*open.gone.borrow()) {
            if started.elapsed() > STOP_WAIT {
                eprintln!("deck-service: 端末が片付くのを待たずに止める");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// 端末のない一覧。
pub(crate) fn no_terminals(reason: impl Into<Option<String>>) -> TerminalList {
    TerminalList {
        available: false,
        reason: reason.into(),
        settings: None,
        limits: TerminalLimits {
            per_host: limits::PER_HOST as u32,
            tokens_per_host: limits::TOKENS_PER_HOST as u32,
        },
        terminals: Vec::new(),
    }
}

/// 端末の ID。当てられない値にする。
fn new_id() -> std::io::Result<String> {
    use std::fmt::Write;
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().fold(String::from("t-"), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    }))
}

// macOS には `setpriv` がないので、端末は開かない。
#[cfg(all(test, target_os = "linux"))]
mod tests;
