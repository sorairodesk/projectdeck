//! 窓口の `list_sessions` と `read_events`（#646）。Duet などが、端末と Claude のアカウントをまたいで
//! Deck のセッションを見るための道具。
//!
//! # list_sessions
//!
//! 端末・アカウント・企画・状態・開いている判断待ちの数を返す。会話の中身（発言・最後の発言の先頭）は
//! 返さない。既定でないアカウントの企画のセッションは、利用者が窓口から読んでよいにしていなければ
//! 名前も出さない（[`super::reads`]）。
//!
//! # read_events
//!
//! セッションの状態の変化（入力待ち・権限待ち・終わり・失敗）と、bot が窓口に残した便りを、1本の
//! カーソルで古い順に返す。形は MCP の events 拡張（SEP-3415）の `events/poll` の結果に合わせる
//! （`events`・`cursor`・`truncated`・`hasMore`・`nextPollMs`、出来事は `eventId`・`name`・`timestamp`・
//! `data`）。クライアントが events 拡張に対応したら、同じ中身をそのまま渡せる。
//!
//! 状態の変化は、Deck の保存の出来事（`rev` の順で消さない）から作る。見るたびに前の状態と比べ、
//! 同じ状態の書き直し（観測の時刻や新しさの更新）は出来事にしない。控えは
//! `<data_dir>/gateway-events.json`（本人だけが読める）に、新しいものから [`CHANGES_KEPT`] 件を残す。
//! 古い版はこのファイルを読まないので、戻しても窓口の道具が減るだけで、ほかは変わらない。
//!
//! カーソルは `v1-<rev>-<便りの番号>`。中身は決まりではなく、受け取ったものをそのまま返してもらう。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use deck_store::EventsSince;

use super::*;
use crate::service::claude_account::RecordedAccount;

/// 残す状態の変化の数。
pub(super) const CHANGES_KEPT: usize = 500;
/// 1回に保存から読む出来事の数。
const SCAN_BATCH: u32 = 500;
/// 1回の呼び出しで読む回数の上限（追いつかなければ `hasMore`）。
const SCAN_ROUNDS: usize = 20;
/// 次に読むまで待つ目安。
const POLL_MS: u64 = 30_000;
/// `read_events` の1回の上限と既定。
const EVENTS_MAX: usize = 100;
const EVENTS_DEFAULT: usize = 50;
/// `list_sessions` の1回の上限と既定。
const LIST_MAX: usize = 200;
const LIST_DEFAULT: usize = 50;
/// カーソルの頭。
const CURSOR_HEAD: &str = "v1-";

/// セッションの状態の変化1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StateChange {
    /// 保存の出来事の番号。
    pub rev: i64,
    pub at: Timestamp,
    pub session: SessionId,
    pub state: SessionState,
    /// 前の状態（初めて見たセッションは持たない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<SessionState>,
}

/// `gateway-events.json` の中身。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct LogState {
    /// 始めたか（ファイルがなければ、今の状態から始める）。
    #[serde(default)]
    pub started: bool,
    /// 保存の出来事を、どの rev まで見たか。
    #[serde(default)]
    pub seen: i64,
    /// これより前の rev からは続けられない（始めた・保存を戻した・古い変化を捨てた位置）。
    #[serde(default)]
    pub floor: i64,
    /// 終わっていないセッションの、最後に見た状態。
    #[serde(default)]
    pub states: BTreeMap<SessionId, SessionState>,
    /// 状態の変化（rev の順、新しい [`CHANGES_KEPT`] 件）。
    #[serde(default)]
    pub changes: Vec<StateChange>,
    /// 送り手ごとに、`cursor` を省いたときに続ける位置。
    #[serde(default)]
    pub cursors: BTreeMap<String, String>,
}

/// 出来事にする状態。
fn notable(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::WaitingInput
            | SessionState::WaitingPermission
            | SessionState::Done
            | SessionState::Failed
    )
}

/// 終わった状態（控えの `states` から外す）。
fn finished(state: SessionState) -> bool {
    matches!(state, SessionState::Done | SessionState::Failed)
}

impl LogState {
    /// 今の状態から始め直す。前の変化は捨て、ここより前のカーソルは続けられない。
    fn restart(&mut self, state: &StoredState) {
        self.started = true;
        self.seen = state.rev.0;
        self.floor = state.rev.0;
        self.changes.clear();
        self.states = state
            .sessions
            .iter()
            .filter(|s| !finished(s.state))
            .map(|s| (s.id.clone(), s.state))
            .collect();
    }

    /// セッションの書き直し1つを見る。状態が変わって出来事にするものなら、変化を足して `true`。
    ///
    /// 前の状態を知らないセッション（初めて見た・終わったあとに見た）は、待っている状態のときだけ
    /// 出来事にする。終わったセッションの書き直し（新しさの更新など）を、もう一度「終わった」にしない。
    fn note(&mut self, session: &AgentSession, rev: i64, at: Timestamp) -> bool {
        let from = self.states.get(&session.id).copied();
        let changed = match from {
            Some(before) => before != session.state,
            None => matches!(
                session.state,
                SessionState::WaitingInput | SessionState::WaitingPermission
            ),
        };
        if finished(session.state) {
            self.states.remove(&session.id);
        } else {
            self.states.insert(session.id.clone(), session.state);
        }
        if !(changed && notable(session.state)) {
            return false;
        }
        self.changes.push(StateChange {
            rev,
            at,
            session: session.id.clone(),
            state: session.state,
            from,
        });
        let over = self.changes.len().saturating_sub(CHANGES_KEPT);
        if over > 0 {
            // 捨てた変化より前からは続けられない。
            self.floor = self.floor.max(self.changes[over - 1].rev);
            self.changes.drain(..over);
        }
        true
    }
}

/// 窓口の出来事の控え。
pub(super) struct SessionLog {
    file: PathBuf,
    pub(super) state: Mutex<LogState>,
}

impl SessionLog {
    pub(super) fn open(file: PathBuf) -> io::Result<Self> {
        let state = match fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => state,
                // 読めない控えで Deck ごと起動しないことはしない。脇へ寄せ、今の状態から始め直す。
                Err(error) => {
                    let aside = file.with_extension("json.bad");
                    eprintln!(
                        "deck-service: 窓口の出来事: {} が読めないので {} へ寄せ、今の状態から始める: {error}",
                        file.display(),
                        aside.display()
                    );
                    fs::rename(&file, &aside)?;
                    LogState::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => LogState::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            file,
            state: Mutex::new(state),
        })
    }

    fn save(&self, state: &LogState) -> Result<(), ApiError> {
        let mut text = serde_json::to_string(state).map_err(internal)?;
        text.push('\n');
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        let tmp = self.file.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes()).map_err(internal)?;
        fs::rename(&tmp, &self.file).map_err(internal)
    }
}

/// カーソルの中身。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Cursor {
    /// 状態の変化をどの rev まで返したか。
    rev: i64,
    /// 便りをどの番号まで返したか。
    mail: u64,
}

impl Cursor {
    fn text(self) -> String {
        format!("{CURSOR_HEAD}{}-{}", self.rev, self.mail)
    }

    fn parse(text: &str) -> Option<Self> {
        let (rev, mail) = text.strip_prefix(CURSOR_HEAD)?.split_once('-')?;
        Some(Self {
            rev: rev.parse().ok().filter(|rev: &i64| *rev >= 0)?,
            mail: mail.parse().ok()?,
        })
    }
}

/// `cursor` の引数。
enum CursorArg {
    /// 省いた：この送り手が前に続けた位置から（なければ今から）。
    Saved,
    /// `null`：今から（events 拡張と同じ）。
    Now,
    Given(Cursor),
}

fn cursor_argument(arguments: &Value) -> Result<CursorArg, ApiError> {
    match arguments.get("cursor") {
        None => Ok(CursorArg::Saved),
        Some(Value::Null) => Ok(CursorArg::Now),
        Some(Value::String(text)) => Cursor::parse(text)
            .map(CursorArg::Given)
            .ok_or_else(|| invalid("cursor は前の read_events が返したものをそのまま渡す")),
        Some(_) => Err(invalid("cursor は文字列か null")),
    }
}

/// 返す1件（並べるために、時刻と種類で比べる）。
enum Item<'a> {
    Change(&'a StateChange),
    Mail(&'a super::gateway::MailItem),
}

impl Item<'_> {
    fn at(&self) -> Timestamp {
        match self {
            Item::Change(change) => change.at,
            Item::Mail(mail) => mail.at,
        }
    }
}

fn state_name(state: SessionState) -> Value {
    serde_json::to_value(state).unwrap_or(Value::Null)
}

/// 出来事の名前。
fn change_name(state: SessionState) -> &'static str {
    match state {
        SessionState::WaitingInput => "session.waiting_input",
        SessionState::WaitingPermission => "session.waiting_permission",
        SessionState::Done => "session.done",
        _ => "session.failed",
    }
}

/// セッションについて窓口に出すこと（中身は入れない）。
pub(super) struct SessionFacts {
    account: Option<String>,
    projects: Vec<ProjectId>,
    /// 中身を窓口に出さない（既定でないアカウントで、利用者が読んでよいにしていない）。
    pub(super) withheld: bool,
}

/// 窓口に中身を出すかを決める材料：企画ごとの今のアカウントと、利用者が窓口から読んでよいにした企画
/// （[`super::reads`]）。
pub(super) struct Visibility {
    /// 企画ごとの今のアカウント（`None` は既定のログインを選んだ）。書いていない企画は入らない。
    pub chosen: HashMap<ProjectId, Option<String>>,
    readable: BTreeSet<ProjectId>,
}

impl Visibility {
    /// 企画が既定でないアカウントで動く。
    fn other_account(&self, project: &ProjectId) -> bool {
        self.chosen.get(project).is_some_and(Option::is_some)
    }

    /// 企画の bot が残した便りの本文を伏せるか。送った bot の企画のどれかが既定でないアカウントで、
    /// 読んでよいにしていなければ伏せる。
    pub(super) fn mail_withheld(&self, scope: &[ProjectId]) -> bool {
        scope
            .iter()
            .any(|project| self.other_account(project) && !self.readable.contains(project))
    }

    /// 中身を伏せる企画が1つでもあるか。どの企画のものか分からない中身は、あれば伏せる。
    pub(super) fn any_withheld(&self) -> bool {
        self.chosen
            .keys()
            .any(|project| self.other_account(project) && !self.readable.contains(project))
    }

    /// セッションの中身を伏せるか。セッションのアカウントか、つないだ企画のアカウントが既定でなければ
    /// 伏せる。ただし、つないだ企画がどれも「読んでよい」か、どれも既定のアカウント（セッション自身も
    /// 既定）なら出す。企画につないでいない既定でないアカウントのセッションは、許す企画がないので伏せる。
    fn session_withheld(&self, own_account: bool, projects: &[ProjectId]) -> bool {
        let needs = own_account || projects.iter().any(|p| self.other_account(p));
        if !needs {
            return false;
        }
        let allowed = !projects.is_empty()
            && projects.iter().all(|project| {
                self.readable.contains(project) || (!own_account && !self.other_account(project))
            });
        !allowed
    }
}

impl Service {
    /// 企画ごとの今のアカウント（画面の選択を先に、なければファイルの対応）。書いていない企画は入らない。
    pub(super) fn chosen_accounts(&self) -> HashMap<ProjectId, Option<String>> {
        self.claude_accounts()
            .map(|response| {
                response
                    .selected
                    .into_iter()
                    .map(|choice| (choice.project, choice.account))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 窓口に中身を出すかを決める材料。
    pub(super) fn gateway_visibility(&self) -> Visibility {
        Visibility {
            chosen: self.chosen_accounts(),
            readable: self.gateway_readable_projects(),
        }
    }

    /// セッションのアカウントと企画。アカウントは、起こしたときの記録・観測した記録のフォルダ・今の企画の
    /// 対応の順に決める（作業用でない Deck のセッションは既定のログインで起こす）。中身を出さないのは、
    /// セッションのアカウントか、つないだ企画の今のアカウントが既定でなく、読んでよいにしていないとき
    /// （[`Visibility::session_withheld`]）。
    pub(super) fn session_facts(
        &self,
        session: &AgentSession,
        state: &StoredState,
        seen: &Visibility,
    ) -> SessionFacts {
        let mut projects: Vec<ProjectId> = state
            .bindings
            .iter()
            .filter(|b| b.session == session.id)
            .filter_map(|b| project_of(&b.target, &state.tracks).cloned())
            .collect();
        projects.sort();
        projects.dedup();
        let project_account = projects
            .iter()
            .find_map(|project| seen.chosen.get(project).cloned().flatten());
        let owned = matches!(session.ownership, Ownership::Owned(_));
        let account = if session.provider == Provider::Codex {
            // Codex は Claude のアカウントを使わない。
            None
        } else if owned {
            match self.recorded_account(&session.id) {
                Ok(RecordedAccount::Named(name)) => Some(name),
                Ok(RecordedAccount::DefaultLogin) => None,
                // 記録がなければ、今の企画の対応（作業用だけがアカウントで起こす）。読めないときも同じ。
                Ok(RecordedAccount::Unknown) | Err(_) => match session.role {
                    Some(SessionRole::Work) => project_account.clone(),
                    _ => None,
                },
            }
        } else {
            self.agent_source.account_of(&session.id)
        };
        let withheld = seen.session_withheld(account.is_some(), &projects);
        SessionFacts {
            account,
            projects,
            withheld,
        }
    }

    /// 窓口の守り：セッションの会話を窓口に出してよいか（#646 の決まったこと 2）。既定でないアカウントの
    /// セッションと、既定でないアカウントの企画につないだセッションは、利用者がその企画を窓口から読んでよい
    /// にしていなければ断る（[`Visibility`]）。
    pub(super) fn refuse_withheld_session(&self, session: &SessionId) -> Result<(), ApiError> {
        if self.claude_accounts.get().is_none() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let Some(found) = state.sessions.iter().find(|s| &s.id == session) else {
            return Ok(());
        };
        let seen = self.gateway_visibility();
        let facts = self.session_facts(found, &state, &seen);
        if !facts.withheld {
            return Ok(());
        }
        let hidden = facts.projects.iter().find(|p| seen.other_account(p));
        let whose = match (&facts.account, hidden) {
            (Some(account), _) => format!("既定でない Claude のアカウント {account} のセッション"),
            (None, Some(project)) => format!(
                "企画 {} は既定でない Claude のアカウント {} で動く",
                project.0,
                seen.chosen
                    .get(project)
                    .cloned()
                    .flatten()
                    .unwrap_or_default()
            ),
            (None, None) => "既定でない Claude のアカウントのセッション".to_owned(),
        };
        Err(api_error(
            ApiErrorKind::Forbidden,
            format!(
                "{whose}なので、窓口からは会話を読めない（利用者が企画を窓口から読んでよいにしたときだけ読める）。企画の bot の返事も伏せるので、中身は Deck の画面で読む"
            ),
        ))
    }

    /// 窓口の `list_sessions`：端末とアカウントをまたいだセッションの一覧。会話の中身は返さない。
    pub(crate) fn cloud_agent_list_sessions(&self, arguments: &Value) -> Result<Value, ApiError> {
        self.cloud_access()?;
        let text = |key: &str| arguments[key].as_str().filter(|s| !s.is_empty());
        let host = text("host");
        let account = text("account");
        let project = text("project");
        let default_login = arguments["default_login"].as_bool().unwrap_or(false);
        if default_login && account.is_some() {
            return Err(invalid("account と default_login は一緒に指定しない"));
        }
        let wanted_state: Option<SessionState> = match text("state") {
            None => None,
            Some(name) => Some(
                serde_json::from_value(json!(name))
                    .map_err(|_| invalid(format!("state が分からない: {name}")))?,
            ),
        };
        let include_finished =
            arguments["include_finished"].as_bool().unwrap_or(false) || wanted_state.is_some();
        let limit = arguments["limit"]
            .as_u64()
            .map_or(LIST_DEFAULT, |n| usize::try_from(n).unwrap_or(LIST_MAX))
            .clamp(1, LIST_MAX);
        let state = lock(&self.inner).store.state()?;
        let hidden = self.hidden_ids(&state);
        let seen = self.gateway_visibility();
        let mut asks: HashMap<&SessionId, (u32, u32)> = HashMap::new();
        for item in &state.open_attention {
            if let Some(session) = &item.session {
                let entry = asks.entry(session).or_default();
                match item.kind {
                    AttentionKind::Permission if !is_held_permission(&item.id) => entry.1 += 1,
                    _ => entry.0 += 1,
                }
            }
        }
        let mut rows: Vec<(Option<Timestamp>, Value)> = Vec::new();
        for session in &state.sessions {
            if hidden.contains(&session.id) {
                continue;
            }
            if !include_finished && finished(session.state) {
                continue;
            }
            if wanted_state.is_some_and(|wanted| wanted != session.state) {
                continue;
            }
            if host.is_some_and(|host| host != session.host.0) {
                continue;
            }
            let facts = self.session_facts(session, &state, &seen);
            if account.is_some_and(|name| facts.account.as_deref() != Some(name)) {
                continue;
            }
            if default_login && facts.account.is_some() {
                continue;
            }
            if project.is_some_and(|wanted| !facts.projects.iter().any(|p| p.0 == wanted)) {
                continue;
            }
            let (questions, permissions) = asks.get(&session.id).copied().unwrap_or_default();
            let observed_at = session.observed.as_ref().map(|o| o.at);
            let last = observed_at.or(session.started_at);
            rows.push((
                last,
                json!({
                    "session": session.id,
                    "host": session.host,
                    "account": facts.account,
                    "projects": facts.projects,
                    "role": session.role,
                    "owned": matches!(session.ownership, Ownership::Owned(_)),
                    "state": session.state,
                    "freshness": session.freshness,
                    "waiting_question": questions > 0 || session.state == SessionState::WaitingInput,
                    "open_questions": questions,
                    "open_permissions": permissions,
                    "observed_at": observed_at,
                    "started_at": session.started_at,
                    // 名前は会話の題になることがあるので、既定でないアカウントのものは出さない。
                    "name": if facts.withheld { None } else { session.name.as_deref() },
                    "content_withheld": facts.withheld,
                }),
            ));
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.0));
        let more = rows.len() > limit;
        let sessions: Vec<Value> = rows.into_iter().take(limit).map(|(_, row)| row).collect();
        Ok(json!({
            "sessions": sessions,
            "more": more,
            "note": "最近動いた順。終わったセッション（done・failed）は include_finished か state を指定したときだけ。account が null は端末の既定のログイン。content_withheld のセッションは、既定でない Claude のアカウントで、利用者が企画を窓口から読んでよいにしていないので、会話を窓口から読めない（read_session も断る）。状態の変化は read_events で追う。",
        }))
    }

    /// 保存の出来事を、控えの続きから読み、状態の変化を足す。追いついたら `true`。
    fn advance_session_log(&self, log: &SessionLog) -> Result<bool, ApiError> {
        let mut current = lock(&log.state);
        let mut next = current.clone();
        let mut touched = false;
        if !next.started {
            next.restart(&lock(&self.inner).store.state()?);
            touched = true;
        }
        let mut caught_up = false;
        for _ in 0..SCAN_ROUNDS {
            let read = lock(&self.inner)
                .store
                .events_since(Rev(next.seen), SCAN_BATCH)?;
            match read {
                // 保存を戻したなど。今の状態から始め直す（前のカーソルは truncated になる）。
                EventsSince::Gap { .. } => {
                    next.restart(&lock(&self.inner).store.state()?);
                    touched = true;
                    caught_up = true;
                    break;
                }
                EventsSince::Events(events) => {
                    let full = events.len() == SCAN_BATCH as usize;
                    for envelope in &events {
                        next.seen = envelope.rev.0;
                        if let DeckEvent::SessionUpdated(session) = &envelope.event {
                            touched |= next.note(session, envelope.rev.0, envelope.at);
                        }
                    }
                    if !full {
                        caught_up = true;
                        break;
                    }
                }
            }
        }
        // 変化がなければ書かない（見た位置は覚えておくだけ。再起動のあとは書いた位置から読み直す）。
        if touched {
            log.save(&next)?;
        }
        *current = next;
        Ok(caught_up)
    }

    /// 窓口の `read_events`：状態の変化と便りを、1本のカーソルで古い順に返す。
    pub(crate) fn cloud_agent_read_events(
        &self,
        agent: &str,
        arguments: &Value,
    ) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let log = &access.session_log;
        let argument = cursor_argument(arguments)?;
        let max_events = arguments["maxEvents"]
            .as_u64()
            .map_or(EVENTS_DEFAULT, |n| usize::try_from(n).unwrap_or(EVENTS_MAX))
            .clamp(1, EVENTS_MAX);
        let max_age_ms = arguments["maxAgeMs"].as_u64();
        let caught_up = self.advance_session_log(log)?;
        let now = self.clock.now();
        let changes = lock(&log.state).clone();
        let mail = lock(&access.gateway.state).clone();
        let head = Cursor {
            rev: changes.seen,
            mail: mail.next_mail,
        };
        let start = match argument {
            CursorArg::Given(cursor) => Some(cursor),
            CursorArg::Now => None,
            CursorArg::Saved => changes
                .cursors
                .get(agent)
                .and_then(|text| Cursor::parse(text)),
        };
        let Some(start) = start else {
            // 今から：出来事は返さず、今の位置を返す。null で読む送り手の控えは動かさない。
            if matches!(argument, CursorArg::Saved) {
                self.remember_cursor(log, agent, head)?;
            }
            return Ok(poll_result(Vec::new(), head, false, !caught_up));
        };
        let mut truncated = false;
        let mut from_rev = start.rev;
        // 控えを始めたより前、捨てた変化より前、保存を戻したあとの先の位置からは続けられない。
        if from_rev < changes.floor || from_rev > changes.seen {
            truncated = true;
            from_rev = changes.floor;
        }
        let mut from_mail = start.mail;
        if from_mail > mail.next_mail {
            truncated = true;
            from_mail = 0;
        }
        if mail.mailbox.first().is_some_and(|m| m.id > from_mail + 1) {
            truncated = true;
        }
        let oldest = max_age_ms.map(|ms| {
            let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
            Timestamp::from_unix_secs(now.unix_secs().saturating_sub(secs)).unwrap_or(now)
        });
        let state = lock(&self.inner).store.state()?;
        let hidden = self.hidden_ids(&state);
        let mut items: Vec<Item> = Vec::new();
        for change in changes.changes.iter().filter(|c| c.rev > from_rev) {
            if hidden.contains(&change.session) {
                continue;
            }
            if oldest.is_some_and(|oldest| change.at < oldest) {
                truncated = true;
                continue;
            }
            items.push(Item::Change(change));
        }
        for item in mail.mailbox.iter().filter(|m| m.id > from_mail) {
            if oldest.is_some_and(|oldest| item.at < oldest) {
                truncated = true;
                continue;
            }
            items.push(Item::Mail(item));
        }
        // 時刻の順（同じ時刻なら状態の変化を先に、それぞれの番号の順）。並べ替えは安定なので、同じ
        // 種類の中の順は保つ。
        items.sort_by_key(|item| (item.at(), matches!(item, Item::Mail(_))));
        let more = items.len() > max_events || !caught_up;
        items.truncate(max_events);
        let taken_all_changes = items
            .iter()
            .filter(|i| matches!(i, Item::Change(_)))
            .count()
            == changes
                .changes
                .iter()
                .filter(|c| c.rev > from_rev && !hidden.contains(&c.session))
                .filter(|c| oldest.is_none_or(|oldest| c.at >= oldest))
                .count();
        let taken_all_mail = items.iter().filter(|i| matches!(i, Item::Mail(_))).count()
            == mail
                .mailbox
                .iter()
                .filter(|m| m.id > from_mail)
                .filter(|m| oldest.is_none_or(|oldest| m.at >= oldest))
                .count();
        let next = Cursor {
            rev: if taken_all_changes {
                changes.seen
            } else {
                items
                    .iter()
                    .filter_map(|i| match i {
                        Item::Change(change) => Some(change.rev),
                        Item::Mail(_) => None,
                    })
                    .max()
                    .unwrap_or(from_rev)
            },
            mail: if taken_all_mail {
                mail.next_mail
            } else {
                items
                    .iter()
                    .filter_map(|i| match i {
                        Item::Mail(item) => Some(item.id),
                        Item::Change(_) => None,
                    })
                    .max()
                    .unwrap_or(from_mail)
            },
        };
        let seen = self.gateway_visibility();
        let dots: HashMap<String, Vec<ProjectId>> = self
            .coordinators()
            .map(|list| {
                list.coordinators
                    .into_iter()
                    .map(|dot| (dot.id.0, dot.scope))
                    .collect()
            })
            .unwrap_or_default();
        let sessions: HashMap<&SessionId, &AgentSession> =
            state.sessions.iter().map(|s| (&s.id, s)).collect();
        let events: Vec<Value> = items
            .iter()
            .map(|item| match item {
                Item::Change(change) => {
                    let found = sessions.get(&change.session);
                    let facts = found.map(|s| self.session_facts(s, &state, &seen));
                    json!({
                        "eventId": format!("session-{}", change.rev),
                        "name": change_name(change.state),
                        "timestamp": change.at,
                        "data": {
                            "session": change.session,
                            "state": state_name(change.state),
                            "previous": change.from.map(state_name),
                            "host": found.map(|s| &s.host),
                            "account": facts.as_ref().and_then(|f| f.account.clone()),
                            "projects": facts.as_ref().map(|f| f.projects.clone()).unwrap_or_default(),
                            "role": found.and_then(|s| s.role),
                            "content_withheld": facts.as_ref().is_some_and(|f| f.withheld),
                        },
                    })
                }
                Item::Mail(item) => {
                    // 既定でないアカウントの企画の bot が残した便りは、読んでよいにしていなければ本文を出さない。
                    let scope = dots.get(&item.dot).map(Vec::as_slice).unwrap_or_default();
                    let withheld = seen.mail_withheld(scope);
                    json!({
                        "eventId": format!("mail-{}", item.id),
                        "name": format!("mail.{}", item.kind),
                        "timestamp": item.at,
                        "data": {
                            "id": item.id,
                            "dot": item.dot,
                            "kind": item.kind,
                            "projects": scope,
                            "issue": item.issue,
                            "text": if withheld { None } else { Some(&item.text) },
                            "content_withheld": withheld,
                        },
                    })
                }
            })
            .collect();
        if matches!(argument, CursorArg::Saved) {
            self.remember_cursor(log, agent, next)?;
        }
        Ok(poll_result(events, next, truncated, more))
    }

    /// `cursor` を省いて読んだ送り手の、次に続ける位置を覚える。
    fn remember_cursor(
        &self,
        log: &SessionLog,
        agent: &str,
        cursor: Cursor,
    ) -> Result<(), ApiError> {
        let mut current = lock(&log.state);
        let text = cursor.text();
        if current.cursors.get(agent) == Some(&text) {
            return Ok(());
        }
        let mut next = current.clone();
        next.cursors.insert(agent.to_owned(), text);
        log.save(&next)?;
        *current = next;
        Ok(())
    }
}

/// events 拡張の `events/poll` の結果の形。
fn poll_result(events: Vec<Value>, cursor: Cursor, truncated: bool, more: bool) -> Value {
    json!({
        "events": events,
        "cursor": cursor.text(),
        "truncated": truncated,
        "hasMore": more,
        "nextPollMs": POLL_MS,
        "note": "古い順。返った cursor を次に渡す（hasMore が true ならすぐ、false なら nextPollMs ほど待って）。cursor を null にすると今から、省くとこの送り手が前に省いて読んだ続きから。truncated が true なら取りこぼしがあるので、list_sessions と read_mailbox で今を確かめる。eventId で重なりを除く。content_withheld のものは、既定でない Claude のアカウントで、利用者が企画を窓口から読んでよいにしていないので中身を出さない。",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("server".into()),
            cwd: None,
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
        }
    }

    #[test]
    fn only_real_changes_to_a_notable_state_are_kept() {
        let mut log = LogState::default();
        let a = |state| session("a", state);
        assert!(!log.note(&a(SessionState::Working), 1, at(1)));
        assert!(log.note(&a(SessionState::WaitingInput), 2, at(2)));
        // 同じ状態の書き直しは出来事にしない。
        assert!(!log.note(&a(SessionState::WaitingInput), 3, at(3)));
        assert!(!log.note(&a(SessionState::Working), 4, at(4)));
        assert!(log.note(&a(SessionState::Done), 5, at(5)));
        // 終わったあとの書き直しも、もう一度「終わった」にしない。
        assert!(!log.note(&a(SessionState::Done), 6, at(6)));
        // 起こし直して、また終われば出来事にする。
        assert!(!log.note(&a(SessionState::Working), 7, at(7)));
        assert!(log.note(&a(SessionState::Failed), 8, at(8)));
        // 初めて見たセッションは、待っているときだけ。
        assert!(log.note(&session("b", SessionState::WaitingPermission), 9, at(9)));
        assert!(!log.note(&session("c", SessionState::Done), 10, at(10)));
        let kept: Vec<(i64, SessionState, Option<SessionState>)> = log
            .changes
            .iter()
            .map(|c| (c.rev, c.state, c.from))
            .collect();
        assert_eq!(
            kept,
            [
                (2, SessionState::WaitingInput, Some(SessionState::Working)),
                (5, SessionState::Done, Some(SessionState::Working)),
                (8, SessionState::Failed, Some(SessionState::Working)),
                (9, SessionState::WaitingPermission, None),
            ]
        );
    }

    #[test]
    fn dropping_old_changes_raises_the_floor() {
        let mut log = LogState::default();
        for n in 0..(CHANGES_KEPT as i64 + 3) {
            let id = format!("s{n}");
            log.note(&session(&id, SessionState::WaitingInput), n + 1, at(n));
        }
        assert_eq!(log.changes.len(), CHANGES_KEPT);
        assert_eq!(log.changes[0].rev, 4);
        assert_eq!(log.floor, 3);
    }

    #[test]
    fn cursors_round_trip_and_reject_other_text() {
        let cursor = Cursor { rev: 42, mail: 7 };
        assert_eq!(cursor.text(), "v1-42-7");
        assert_eq!(Cursor::parse("v1-42-7"), Some(cursor));
        for bad in ["", "v1-", "v1-1", "v2-1-2", "v1--1-2", "v1-a-2", "v1-1-b"] {
            assert_eq!(Cursor::parse(bad), None, "{bad}");
        }
        assert!(matches!(
            cursor_argument(&json!({})).unwrap(),
            CursorArg::Saved
        ));
        assert!(matches!(
            cursor_argument(&json!({ "cursor": null })).unwrap(),
            CursorArg::Now
        ));
        assert!(cursor_argument(&json!({ "cursor": 3 })).is_err());
        assert!(cursor_argument(&json!({ "cursor": "x" })).is_err());
    }
}
