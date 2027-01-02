//! Claude Code の1つのセッションの状態（[`crate::ExecutorSession`] の実装）。stream-json の行と Deck からの操作を受けて、[`DeckEvent`] と
//! CLI に返す行を作る。子プロセスやスレッドは持たない。

use std::collections::{HashMap, VecDeque};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use deck_api::{
    AgentSession, AllowAnswer, AttachmentBlock, AttentionAnswer, AttentionId, AttentionItem,
    AttentionKind, AttentionResolution, AttentionResolved, AttentionStatus, BlockId, ContentBlock,
    ConversationMessage, DeckEvent, DenyAnswer, Freshness, HostId, MessageDelta, MessageRole,
    ObservationSource, OmitReason, OmittedBlock, OwnedProcess, Ownership, PERMISSION_WAIT_SECS,
    PermissionRequest, Provider, RiskTier, SessionId, SessionObservation, SessionRole,
    SessionSkill, SessionState, SpanStatus, SpanTokens, TextBlock, TimeoutDefault, Timestamp,
    ToolResultBlock, ToolUseBlock, Truncation, TurnFinished, TurnId, Usage, UsageTotal,
};
use serde_json::{Value, json};

use crate::autonomy::{Decision, Rephrases};
use crate::pause::{self, Interrupting, KillWatch, StoppedBy};
use crate::trace::{LlmLine, ToolCall, Tracer, TurnEnd};
use crate::{
    AgentError, BackgroundTask, ImageInput, LaunchSpec, LimitSeen, PauseKind, PauseStop, PauseView,
    PermissionDecision, RiskPolicy, RunningTool, StartFrom, TierAction, WorkAutonomy, Worktree,
    classify_tool, limit_signal,
};

/// 一覧に出す最後の発言の長さ（文字数）。
const LAST_MESSAGE_CHARS: usize = 120;

/// 裏のサブエージェントが終わってから、CLI が続きのターンを始めるのを待つ秒数。この間は「作業中」のまま
/// 見せる。待機に見せると、結果を受け取るターンが始まる前に、プロセスを止めてしまう。
const FOLLOW_UP_SECS: i64 = 10;

/// 状態を変えた結果（[`crate::SessionOutput`]）。
pub(crate) type Output = crate::SessionOutput;

#[derive(Debug)]
struct PendingPermission {
    attention: AttentionId,
    input: Value,
    suggestions: Vec<Value>,
    /// 段階を決め直すための道具の名前と、CLI が言った作業フォルダの外のパス（修正して許可したとき、
    /// 直した入力の段階を同じ決め方で決める）。
    tool_name: String,
    blocked_path: Option<String>,
    /// 見せた入力の段階。
    risk: RiskTier,
    /// 確認したツールの呼び出しの ID（待った長さを、そのツールのスパンに付ける）。
    tool_use_id: Option<String>,
    /// 答えがなければ保留にしてよい（#841）。
    may_hold: bool,
}

/// 今のターンは、だれの発言に答えているか。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    Deck(TurnId),
    /// CLI が自分で始めたターン（裏の作業の知らせなど）。
    Cli,
}

/// いちばん外側で受けている（最後に受けた）LLM の応答のトークン数（#825）。
///
/// `assistant` の行の `usage` は応答の始まりの値で、終わりの値は `stream_event` の `message_delta` にだけ
/// 来る。サブエージェントの応答は `stream_event` が出ないので、ここには入らない。
#[derive(Debug)]
struct Streamed {
    message_id: String,
    model: Option<String>,
    /// `message_start` の `usage`。`message_delta` にない欄はこの値を使う。
    start: Value,
    /// 終わりの値。`message_delta` が届くまでは `None`。
    tokens: Option<SpanTokens>,
}

/// 1つのターンで動いたモデル。
#[derive(Debug, Default)]
struct TurnModels(Vec<ModelReplies>);

#[derive(Debug)]
struct ModelReplies {
    model: String,
    /// いちばん外側の応答の数と、サブエージェントの応答の数。
    outer: u32,
    inner: u32,
}

impl TurnModels {
    fn note(&mut self, model: &str, outer: bool) {
        // CLI が自分で作る知らせ（API のエラーなど）は、`<synthetic>` という名前で届く。
        if model.is_empty() || model.starts_with('<') {
            return;
        }
        let at = match self.0.iter().position(|seen| seen.model == model) {
            Some(at) => at,
            None => {
                self.0.push(ModelReplies {
                    model: model.to_string(),
                    outer: 0,
                    inner: 0,
                });
                self.0.len() - 1
            }
        };
        match outer {
            true => self.0[at].outer += 1,
            false => self.0[at].inner += 1,
        }
    }

    /// 主なモデル（いちばん外側の応答が多いもの）を先頭にして取り出し、空に戻す。
    fn take(&mut self) -> Vec<String> {
        let mut seen = std::mem::take(&mut self.0);
        seen.sort_by_key(|m| std::cmp::Reverse((m.outer, m.inner)));
        seen.into_iter().map(|m| m.model).collect()
    }
}

#[derive(Debug)]
pub(crate) struct Machine {
    session: AgentSession,
    /// 送ったがまだ `result` が来ていないターン。先頭が今のターン。
    turns: VecDeque<TurnId>,
    /// 最後の `result` の時点で残っていたターンの数。`idle` になっても残っていれば、
    /// 今のターンに取り込まれて単独の `result` が出なかった発言なので捨てる。
    turns_at_result: usize,
    permissions: HashMap<String, PendingPermission>,
    /// 権限の確認をリスクの段階ごとにどう扱うか。
    risk_policy: RiskPolicy,
    /// 戻せる操作を聞かずに進める決まり（#810）。`None` なら `risk_policy` だけで決める。
    autonomy: Option<WorkAutonomy>,
    /// この決まりで言い直させた回数。
    rephrases: Rephrases,
    /// パスを持つ操作の段階を決めるための作業フォルダ。別の端末で動くセッションは `None`（リンクの先を
    /// 確かめられないので、パスを持つ操作はいつも `irreversible`）。
    worktree: Option<Worktree>,
    /// 起動で渡した CLI の権限のモード。CLI の `init` が今のモードを言えば、そちらを使う。
    launch_permission_mode: Option<String>,
    next_seq: u32,
    /// 中断を送って、結果を待っている。
    interrupting: Option<Interrupting>,
    /// 最後に「今すぐ伝える」で割り込んで渡した発言。
    overtaker: Option<TurnId>,
    /// 「今すぐ伝える」で中断を送った時に動いていた、裏のサブエージェント。
    overtaken_agents: Vec<BackgroundTask>,
    /// CLI が文脈をまとめている。
    compacting: bool,
    /// 最後の `running` か発言の送信より後に、`idle` が来た。
    idle_seen: bool,
    /// 最後のターンが中断で終わった。
    interrupted: bool,
    /// CLI が自分で始めたターンの `result` を待っている。
    cli_turn: bool,
    /// CLI が今のターンを扱い始めた。
    turn_live: bool,
    /// 今のターンの持ち主。最初の返事の行で決まり、`result` で消える。
    owner: Option<Owner>,
    /// CLI が返事に発言の ID を付けるのを見た。付けない古い CLI では、先頭の発言への返事と見なす。
    echoes_ids: bool,
    /// このプロセスで、返事を1行でも受けた。
    replied: bool,
    /// 前の `result` のあとに、いちばん外側の返事を受けた。
    turn_replied: bool,
    /// 前の `result` のあとに受けた応答の `message.model`。`result` の `modelUsage` は、累計か回ごとかを
    /// 確かめられていないうえ、題を付けるなどの小さな仕事のモデルも混ざるので使わない。
    turn_models: TurnModels,
    /// いちばん外側で動いている操作。
    tools: Vec<RunningTool>,
    /// 操作の切れ目で止まるように頼まれている（#1237）。
    pausing: bool,
    /// 最後に Deck が発言を渡したあとに、利用者か bot が止めた。
    stopped_by_other: bool,
    kills: Option<KillWatch>,
    /// まだ取り出されていない、止まった知らせ。
    stops: Vec<PauseStop>,
    turn_ended: Option<Timestamp>,
    /// `result` の `total_cost_usd` は累計（再開先と fork 先には元の分も入る）なので、差分を取る。
    /// 元の累計が分からないあいだは `None`。
    cost_seen: Option<f64>,
    /// 出力中の返事の、入力の側のトークン（キャッシュを含む）。`assistant` の行の出力の数は途中の値なので、
    /// `message_delta` の確定した数と足し直す。
    reply_input: Option<i64>,
    /// 最後に `SessionUpdated` で出した値。
    emitted: Option<AgentSession>,
    exited: Option<Option<i32>>,
    /// ターンの外で動いている裏の作業（`background_tasks_changed`、#807）。CLI は起動のときには
    /// 何も出さないので、空から始める。
    background: Vec<BackgroundTask>,
    /// ターンの外で最後のサブエージェントが終わり、続きのターンが始まるのを待っている（[`FOLLOW_UP_SECS`]）。
    follow_up: Option<Timestamp>,
    /// Deck が終わらせようとしている。シグナルで終わっても失敗にしない。
    pub closing: bool,
    /// 実行の記録（#160）。
    tracer: Tracer,
    /// CLI が `initialize` に返した技能と独自のコマンド（#2431）。答えがまだなら `None`。
    skills: Option<Vec<SessionSkill>>,
    /// いちばん外側で最後に受けた応答の、終わりのトークン数（#825）。
    streamed: Option<Streamed>,
    /// スパンの時刻に使う UNIX 時刻のミリ秒。`None` なら渡された `now` の秒から作る（試験で時刻を決める）。
    ms_clock: Option<fn() -> i64>,
}

impl Machine {
    /// 起動する前に読んだ CLI の版（#225 の③）。`init` の `claude_code_version` が届いたら置き換わる。
    pub(crate) fn note_cli_version(&mut self, version: String) {
        self.session.cli_version = Some(version);
    }

    pub fn new(spec: &LaunchSpec, id: SessionId, host: HostId, pid: u32) -> Self {
        let parent = match &spec.start {
            StartFrom::Fork(from) => Some(from.clone()),
            StartFrom::New | StartFrom::Resume(_) => None,
        };
        let id_for_tracer = id.clone();
        Self {
            session: AgentSession {
                id,
                provider: Provider::ClaudeCode,
                role: Some(spec.role),
                ownership: Ownership::Owned(OwnedProcess { pid }),
                state: SessionState::Idle,
                observed: None,
                freshness: Freshness::Fresh,
                host,
                cwd: Some(spec.cwd.display().to_string()),
                name: None,
                model: spec.model.clone(),
                effort: spec.effort,
                permission_mode: None,
                cli_version: None,
                parent,
                usage: spec.prior_usage.clone(),
                context_tokens: None,
                last_message_preview: None,
                started_at: None,
                restart_handling: None,
                paused_for_update: None,
                paused_hold: None,
            },
            turns: VecDeque::new(),
            turns_at_result: 0,
            permissions: HashMap::new(),
            risk_policy: spec.risk_policy,
            autonomy: spec
                .autonomy
                .clone()
                .filter(|_| crate::autonomy::applies(spec))
                .map(|autonomy| autonomy.for_launch(spec)),
            rephrases: Rephrases::default(),
            worktree: spec.remote.is_none().then(|| {
                let tree = Worktree::launched(spec.cwd.clone(), spec.push_branch.as_deref());
                if crate::autonomy::applies(spec) {
                    tree.with_japanese_names()
                } else {
                    tree
                }
            }),
            launch_permission_mode: if crate::autonomy::applies(spec) {
                Some("default".into())
            } else {
                spec.permission_mode.clone()
            },
            next_seq: spec.first_seq,
            interrupting: None,
            overtaker: None,
            overtaken_agents: Vec::new(),
            compacting: false,
            idle_seen: true,
            interrupted: false,
            cli_turn: false,
            turn_live: false,
            owner: None,
            echoes_ids: false,
            replied: false,
            turn_replied: false,
            turn_models: TurnModels::default(),
            tools: Vec::new(),
            pausing: false,
            stopped_by_other: false,
            kills: None,
            stops: Vec::new(),
            turn_ended: None,
            reply_input: None,
            cost_seen: match (&spec.start, &spec.prior_usage) {
                (_, Some(prior)) => Some(prior.cost_usd),
                (StartFrom::New, None) => Some(0.0),
                (StartFrom::Resume(_) | StartFrom::Fork(_), None) => None,
            },
            emitted: None,
            exited: None,
            background: Vec::new(),
            follow_up: None,
            closing: false,
            tracer: Tracer::new(id_for_tracer),
            skills: None,
            streamed: None,
            ms_clock: None,
        }
    }

    /// スパンの時刻を、ミリ秒の時計で取る。
    pub fn with_ms_clock(mut self, clock: fn() -> i64) -> Self {
        self.ms_clock = Some(clock);
        self
    }

    fn ms(&self, now: Timestamp) -> i64 {
        match self.ms_clock {
            Some(clock) => clock(),
            None => now.unix_secs() * 1000,
        }
    }

    /// 今の記録。
    pub fn snapshot(&self) -> AgentSession {
        self.session.clone()
    }

    pub fn exit_code(&self) -> Option<Option<i32>> {
        self.exited
    }

    /// 処理中か、権限の確認を待っている。
    pub fn busy(&self) -> bool {
        self.in_turn() || self.agents_running()
    }

    /// ターンの途中か。裏のサブエージェントだけが動いている間は、途中と数えない。
    fn in_turn(&self) -> bool {
        !self.permissions.is_empty() || !self.turns.is_empty() || !self.idle_seen
    }

    /// 裏のサブエージェントが動いているか、終わったばかりで続きのターンを待っている。
    fn agents_running(&self) -> bool {
        self.background.iter().any(BackgroundTask::is_agent) || self.follow_up.is_some()
    }

    /// 今の状態。プロセスが終わったあとは、終わり方で決まっている。
    fn state(&self) -> SessionState {
        if !self.permissions.is_empty() {
            SessionState::WaitingPermission
        } else if self.in_turn() || self.agents_running() {
            SessionState::Working
        } else if self.interrupted {
            SessionState::Interrupted
        } else {
            SessionState::Idle
        }
    }

    /// ターンの外で動いている裏の作業（`run_in_background` のコマンド、裏に回ったサブエージェント、
    /// Monitor）の数。終わったプロセスは 0。
    pub fn background_tasks(&self) -> usize {
        match self.exited {
            Some(_) => 0,
            None => self.background.iter().filter(|t| !t.ambient).count(),
        }
    }

    fn check_running(&self) -> Result<(), AgentError> {
        match self.exited {
            Some(code) => Err(AgentError::Exited { code }),
            None => Ok(()),
        }
    }

    /// 起動した直後の出来事。
    pub fn started(&mut self, now: Timestamp) -> Output {
        let mut out = Output::default();
        self.refresh(now, &mut out);
        out
    }

    /// 技能の一覧を聞く行（#2431）。一覧を出すのは作業の会話だけなので、ほかの役割は聞かない。
    pub fn ask_skills(&self) -> Option<String> {
        (self.session.role == Some(SessionRole::Work)).then(crate::skills::request)
    }

    /// CLI が返した技能の一覧。聞いていないか、答えがまだか、読めなければ `None`。
    pub fn skills(&self) -> Option<Vec<SessionSkill>> {
        self.skills.clone()
    }

    /// 発言を送る。返す値は (作業中だったので後で処理される, CLI に書く行を含む出力)。
    pub fn send(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        now: Timestamp,
    ) -> Result<(bool, Output), AgentError> {
        self.check_running()?;
        let queued = self.busy();
        let mut out = Output::default();
        let mut blocks = vec![ContentBlock::Text(TextBlock { text: text.into() })];
        let content = if images.is_empty() {
            Value::from(text)
        } else {
            let mut parts = vec![json!({ "type": "text", "text": text })];
            for (index, image) in images.iter().enumerate() {
                parts.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": image.media_type,
                        "data": BASE64.encode(&image.bytes),
                    },
                }));
                // 本体は発言に残さない。画面には種類と大きさだけを出す。
                blocks.push(ContentBlock::Attachment(AttachmentBlock {
                    block_id: BlockId(format!("{}:{index}", turn.0)),
                    media_type: image.media_type.clone(),
                    total_bytes: clamp_u32(image.bytes.len() as i64),
                }));
            }
            Value::Array(parts)
        };
        out.replies.push(
            json!({
                "type": "user",
                "message": { "role": "user", "content": content },
                "parent_tool_use_id": null,
                "session_id": self.session.id.0,
                "uuid": turn.0,
            })
            .to_string(),
        );
        let ms = self.ms(now);
        if queued {
            self.tracer.queued(&turn, ms);
        } else {
            self.tracer.turn_started(&turn, ms, &mut out.spans);
        }
        self.turns.push_back(turn.clone());
        self.idle_seen = false;
        self.interrupted = false;
        self.follow_up = None;
        self.stopped_by_other = false;
        let message = self.message(
            MessageRole::User,
            blocks,
            Some(turn.0.clone()),
            None,
            Some(turn),
            now,
        );
        out.events.push(DeckEvent::MessageAppended(message));
        self.session.last_message_preview = Some(preview(text, LAST_MESSAGE_CHARS).0);
        self.refresh(now, &mut out);
        Ok((queued, out))
    }

    /// 今 [`Self::send_now`] で割り込めるか。
    pub fn can_send_now(&self) -> bool {
        if self.exited.is_some() || self.closing || !self.permissions.is_empty() {
            return false;
        }
        if !self.in_turn() {
            return true;
        }
        // CLI がまだ扱っていないターンは、中断が当たらないか、渡した発言に返事が付かないまま終わる。前の中断が
        // 片付く前にもう1つ送ると、先に割り込んだ発言を止めてしまう。
        self.turn_live
            && self.replied
            && self.awaits_result()
            && self.interrupting.is_none()
            && !self.pausing
            // まとめている途中で止めると、次のターンでまとめ直しになる。
            && !self.compacting
    }

    /// 「今すぐ伝える」（#487）。ターンの途中なら中断を送り、続けて発言を渡す。CLI は今の操作を終わらせて、
    /// この発言に答える。中断は裏のサブエージェントも止めるので、ターンの途中でなければ送らない（空いていれば、
    /// すぐ答える）。
    ///
    /// 割り込めなければ（[`Self::can_send_now`]）、ふつうに送る。返す値は [`Self::send`] と同じ。
    ///
    /// 発言に `priority: "now"` を付けるだけでは、動いている操作が終わるまで待たされる（2.1.357 で確かめた）。
    pub fn send_now(
        &mut self,
        text: &str,
        images: &[ImageInput],
        turn: TurnId,
        request_id: &str,
        now: Timestamp,
    ) -> Result<(bool, Output), AgentError> {
        if !self.can_send_now() {
            return self.send(text, images, turn, now);
        }
        let mut out = Output::default();
        if self.in_turn() {
            let agents = self.background.iter().filter(|task| task.is_agent());
            self.overtaken_agents = agents.cloned().collect();
            self.send_interrupt(StoppedBy::Overtaken, request_id, now, &mut out);
            self.overtaker = Some(turn.clone());
        }
        let (_, sent) = self.send(text, images, turn, now)?;
        out.events.extend(sent.events);
        out.replies.extend(sent.replies);
        out.spans.extend(sent.spans);
        out.limits.extend(sent.limits);
        Ok((false, out))
    }

    /// 「今すぐ伝える」で何を途中で止めたかを、会話に残す。
    fn note_overtaken(
        &mut self,
        mut tools: Vec<String>,
        turn: Option<TurnId>,
        now: Timestamp,
        out: &mut Output,
    ) {
        tools.extend(self.tools.iter().map(|tool| tool.name.clone()));
        let mut agents = std::mem::take(&mut self.overtaken_agents);
        agents.retain(|agent| !self.background.contains(agent));
        let mut text = match tools.is_empty() {
            true => "「今すぐ伝える」で、返事の途中で止めました。".to_string(),
            false => format!(
                "「今すぐ伝える」で、途中の操作を止めました：{}。一部だけ済んでいることがあります。",
                tools.join("、")
            ),
        };
        if !agents.is_empty() {
            text.push_str(&format!(
                "背後のサブエージェント {} 件も止まりました。",
                agents.len()
            ));
        }
        let blocks = vec![ContentBlock::Text(TextBlock { text })];
        let message = self.message(MessageRole::System, blocks, None, None, turn, now);
        out.events.push(DeckEvent::MessageAppended(message));
    }

    /// 答えを待っている確認 `request_id` を、保留にしてよいか（#841）。
    pub fn may_hold(&self, request_id: &str) -> bool {
        self.permissions
            .get(request_id)
            .is_some_and(|pending| pending.may_hold)
    }

    pub fn answer_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        now: Timestamp,
    ) -> Result<Output, AgentError> {
        self.check_running()?;
        let Some(pending) = self.permissions.get(request_id) else {
            return Err(AgentError::UnknownRequest(request_id.to_string()));
        };
        // 修正して許可するときは、直した入力の段階を決め直す。断る段階や、見せた入力より上の段階に
        // なる修正は受けない（判断待ちは開いたまま残す）。
        let edited_risk = match &decision {
            PermissionDecision::Allow {
                updated_input: Some(updated),
                ..
            } => self.check_edited(pending, updated)?,
            _ => None,
        };
        let Some(pending) = self.permissions.remove(request_id) else {
            return Err(AgentError::UnknownRequest(request_id.to_string()));
        };
        if let Some(tool) = &pending.tool_use_id {
            let ms = self.ms(now);
            self.tracer.wait_ended(tool, ms);
        }
        let resolution = matches!(decision, PermissionDecision::Expire { .. })
            .then_some(AttentionResolution::Expired);
        let (response, answer) = match decision {
            PermissionDecision::Allow {
                remember,
                updated_input,
            } => {
                // 修正して許可したときは、利用者が直した入力で行わせ、答えの記録にもそれを残す。
                let edited_input = updated_input.as_ref().map(Value::to_string);
                let input = updated_input.unwrap_or(pending.input);
                let mut response = json!({ "behavior": "allow", "updatedInput": input });
                let rules = session_rules(&pending.suggestions);
                // 返せる規則がなければ覚えないので、答えの記録もそうする。直した入力は元の確認の規則に
                // 当てはまるとは限らないので、以後の許しにしない。
                let remember = remember && !rules.is_empty() && edited_input.is_none();
                if remember {
                    response["updatedPermissions"] = Value::Array(rules);
                }
                (
                    response,
                    AttentionAnswer::Allow(AllowAnswer {
                        remember,
                        edited_input,
                        edited_risk,
                    }),
                )
            }
            PermissionDecision::Deny { message } | PermissionDecision::Expire { message } => (
                deny_response(&message),
                AttentionAnswer::Deny(DenyAnswer { message }),
            ),
        };

        let mut out = Output::default();
        out.replies.push(control_success(request_id, response));
        out.events
            .push(DeckEvent::AttentionResolved(AttentionResolved {
                id: pending.attention,
                status: AttentionStatus::Answered,
                answer: Some(answer),
                resolved_at: now,
                resolution,
            }));
        self.refresh(now, &mut out);
        Ok(out)
    }

    /// 修正して許可する入力を、確認を出したときと同じ決め方で段階分けする。設定で断る段階か、見せた入力
    /// より上の段階なら断る。見せた入力と段階が違えば、実際に行う入力の段階を返す（答えの記録に残す）。
    fn check_edited(
        &self,
        pending: &PendingPermission,
        updated: &Value,
    ) -> Result<Option<RiskTier>, AgentError> {
        let blocked = pending.blocked_path.as_deref();
        let risk = match &self.autonomy {
            Some(autonomy) => autonomy
                .judge(&pending.tool_name, updated, blocked, self.worktree.as_ref())
                .risk(),
            None => classify_tool(&pending.tool_name, updated, blocked, self.worktree.as_ref()),
        };
        if self.risk_policy.action_in(risk, self.permission_mode()) == TierAction::Deny {
            return Err(AgentError::EditRefused(format!(
                "直した入力は{}の操作で、Deck の設定（risk_policy）で断る段階です。拒否して出し直してもらってください",
                risk.label()
            )));
        }
        if risk > pending.risk {
            return Err(AgentError::EditRefused(format!(
                "段階が上がる修正はできません（{}→{}）。拒否して出し直してもらってください",
                pending.risk.label(),
                risk.label()
            )));
        }
        Ok((risk != pending.risk).then_some(risk))
    }

    /// 今の CLI の権限のモード。CLI が `init` か `status` で最後に言ったものを、なければ起動で渡したものを使う。
    fn permission_mode(&self) -> Option<&str> {
        self.session
            .permission_mode
            .as_deref()
            .or(self.launch_permission_mode.as_deref())
    }

    /// 今のターンを止める（利用者か bot）。裏のサブエージェントだけが動いていれば、それを止める。止めるものが
    /// なければ何も書かない。
    pub fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<Output, AgentError> {
        self.check_running()?;
        self.stopped_by_other = true;
        for stop in &mut self.stops {
            stop.stopped_by_other = true;
        }
        let mut out = Output::default();
        if self.busy() {
            self.send_interrupt(StoppedBy::Other, request_id, now, &mut out);
        }
        Ok(out)
    }

    /// プロセスを終わらせる前に、今のターンを止める。だれかが止めたことにはしない。
    pub fn interrupt_to_close(
        &mut self,
        request_id: &str,
        now: Timestamp,
    ) -> Result<Output, AgentError> {
        self.check_running()?;
        let mut out = Output::default();
        if self.busy() {
            // 一時停止で止めている途中でも、必ず送る。先の中断は、もう使い終わっているかもしれない。
            let by = self
                .interrupting
                .as_ref()
                .map(|sent| sent.by)
                .filter(|by| self.pausing && *by == StoppedBy::Pause);
            self.send_interrupt(by.unwrap_or(StoppedBy::Other), request_id, now, &mut out);
        }
        Ok(out)
    }

    fn send_interrupt(
        &mut self,
        by: StoppedBy,
        request_id: &str,
        now: Timestamp,
        out: &mut Output,
    ) {
        let before = self.interrupting.take();
        self.interrupting = Some(Interrupting::new(
            by,
            request_id.to_string(),
            self.awaits_result(),
            self.idle_seen,
            before,
        ));
        out.replies.push(
            json!({
                "type": "control_request",
                "request_id": request_id,
                "request": { "subtype": "interrupt" },
            })
            .to_string(),
        );
        self.dismiss_permissions(now, out);
        self.refresh(now, out);
    }

    /// これから `result` が来るターンがある。
    fn awaits_result(&self) -> bool {
        !self.turns.is_empty() || self.cli_turn
    }

    /// 操作の切れ目で止まるように頼む・やめる（#1237）。何度付けても同じ。
    pub fn set_pausing(&mut self, pausing: bool, now: Timestamp) -> Output {
        let mut out = Output::default();
        self.pausing = pausing;
        // 渡したばかりで CLI がまだ扱っていない発言は、最初の返事で止める。
        if self.turn_live {
            self.pause(now, &mut out);
        }
        out
    }

    /// 一時停止を頼まれていて、いちばん外側の操作が1つも動いていなければ、中断を出す。
    fn pause(&mut self, now: Timestamp, out: &mut Output) {
        if !self.pausing
            || self.exited.is_some()
            || self.closing
            || self.interrupting.is_some()
            // 起こしてすぐ中断すると、渡した発言に返事が付かないまま終わる。
            || !self.replied
            || !self.in_turn()
            || !self.awaits_result()
            || !self.tools.is_empty()
            // 中断すると、確認が取り下がる。
            || !self.permissions.is_empty()
        {
            return;
        }
        let Ok(request_id) = crate::runtime::new_uuid() else {
            return;
        };
        self.kills = Some(KillWatch::new(
            request_id.clone(),
            &self.background,
            self.kills.take(),
        ));
        self.send_interrupt(StoppedBy::Pause, &request_id, now, out);
    }

    pub fn pause_view(&self) -> PauseView {
        if self.exited.is_some() {
            return PauseView {
                stopped_by_other: self.stopped_by_other,
                turn_ended: self.turn_ended,
                ..PauseView::default()
            };
        }
        PauseView {
            in_turn: self.in_turn(),
            tools: self.tools.clone(),
            background: self.background.clone(),
            stopped_by_other: self.stopped_by_other,
            own_turn: self.turns.is_empty() && self.cli_turn,
            turn_ended: self.turn_ended,
        }
    }

    pub fn take_stops(&mut self) -> Vec<PauseStop> {
        std::mem::take(&mut self.stops)
    }

    /// 利用枠の知らせ（`rate_limit_event` か、失敗した `result` の文）なら渡す（#1223）。
    fn note_limit(&self, value: &Value, turn: Option<TurnId>, now: Timestamp, out: &mut Output) {
        if let Some(signal) = limit_signal(value, self.session.model.as_deref(), now) {
            out.limits.push(LimitSeen {
                session: self.session.id.clone(),
                host: self.session.host.clone(),
                model: self.session.model.clone(),
                turn,
                signal,
            });
        }
    }

    /// 普通の終わりとすれ違った一時停止の中断が、裏のサブエージェントだけを止めていたら、知らせにする。
    /// ターンが終わってから決める。それより前だと、普通の一時停止と見分けられない。
    fn settle_kills(&mut self, now: Timestamp) {
        let ended = self.exited.is_some()
            || (self.interrupting.is_none()
                && !self.in_turn()
                && self.kills.as_ref().is_some_and(|watch| watch.answered));
        if ended
            && let Some(watch) = self.kills.take()
            && !watch.killed.is_empty()
        {
            self.stops.push(PauseStop {
                session: self.session.id.clone(),
                at: now,
                kind: PauseKind::AgentsOnly,
                tools: Vec::new(),
                agents: watch.killed,
                own_turn: false,
                stopped_by_other: self.stopped_by_other,
            });
        }
    }

    /// 時間で変わる状態を進める。呼ぶ側が定期に呼ぶ。
    pub fn tick(&mut self, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.exited.is_none()
            && self
                .follow_up
                .is_some_and(|since| since.secs_until(now) >= FOLLOW_UP_SECS)
        {
            self.follow_up = None;
            self.refresh(now, &mut out);
        }
        out
    }

    /// プロセスが終わった。2回目からは何もしない。
    pub fn exit(&mut self, code: Option<i32>, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.exited.is_some() {
            return out;
        }
        self.exited = Some(code);
        self.dismiss_permissions(now, &mut out);
        self.tools.clear();
        self.settle_kills(now);
        let ms = self.ms(now);
        self.tracer.exited(ms, &mut out.spans);
        let ok = self.closing || code == Some(0);
        // 終わっていないターンは、`result` なしで終わったことを知らせる。
        for turn in std::mem::take(&mut self.turns) {
            out.events.push(DeckEvent::TurnFinished(TurnFinished {
                session: self.session.id.clone(),
                turn_id: Some(turn),
                is_error: !self.closing,
                stop_reason: Some("process_exited".into()),
                duration_ms: 0,
                usage: Usage {
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cost_usd: 0.0,
                },
                // 途中まで動いたのは先頭のターンだけなので、モデルはそれにだけ残る。
                models: self.turn_models.take(),
            }));
        }
        self.session.state = if ok {
            SessionState::Done
        } else {
            SessionState::Failed
        };
        self.refresh(now, &mut out);
        out
    }

    /// stdout の1行。解釈できない行と知らない種類は読み飛ばす。
    pub fn line(&mut self, line: &str, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.exited.is_some() {
            return out;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return out;
        };
        let outer = str_of(&value, "parent_tool_use_id").is_none();
        match str_of(&value, "type") {
            Some("system") => self.system(&value, now),
            Some("stream_event") => {
                if outer && value["event"]["type"] != "ping" {
                    self.note_owner(&value);
                }
                self.stream_event(&value, now, &mut out);
            }
            Some("assistant") => {
                if outer {
                    self.note_owner(&value);
                    self.start_queued_turn(now, &mut out);
                }
                self.assistant(&value, now, &mut out);
                if outer && !std::mem::replace(&mut self.turn_replied, true) {
                    self.pause(now, &mut out);
                }
            }
            Some("user") => {
                if outer {
                    self.start_queued_turn(now, &mut out);
                }
                self.tool_results(&value, now, &mut out);
                if outer && self.tools_ended(&value) {
                    self.pause(now, &mut out);
                }
            }
            Some("result") => self.result(&value, now, &mut out),
            Some("rate_limit_event") => {
                self.note_limit(&value, self.current_turn(), now, &mut out);
            }
            Some("control_response") => {
                pause::received(&mut self.interrupting, &value);
                if let Some(watch) = &mut self.kills {
                    watch.control_response(&value);
                }
                if let Some(skills) = crate::skills::read(&value) {
                    self.skills = Some(skills);
                }
            }
            Some("control_request") => self.control_request(&value, now, &mut out),
            Some("control_cancel_request") => {
                if let Some(id) = str_of(&value, "request_id")
                    && let Some(pending) = self.permissions.remove(id)
                {
                    if let Some(tool) = &pending.tool_use_id {
                        let ms = self.ms(now);
                        self.tracer.wait_ended(tool, ms);
                    }
                    out.events.push(dismissed(pending.attention, now));
                }
            }
            _ => {}
        }
        self.settle_kills(now);
        self.refresh(now, &mut out);
        out
    }

    fn system(&mut self, value: &Value, now: Timestamp) {
        if let Some(watch) = &mut self.kills {
            watch.system(value, &self.background);
        }
        match str_of(value, "subtype") {
            Some("init") => {
                let set = |target: &mut Option<String>, key: &str| {
                    if let Some(text) = str_of(value, key) {
                        *target = Some(text.to_string());
                    }
                };
                set(&mut self.session.model, "model");
                set(&mut self.session.permission_mode, "permissionMode");
                set(&mut self.session.cli_version, "claude_code_version");
                // `/context` などの組み込みのコマンドは、返事の行に ID が付かない。
                if let Some(turn) = self.answered_turn(value) {
                    self.owner = Some(Owner::Deck(turn));
                }
            }
            Some("session_state_changed") => match str_of(value, "state") {
                Some("running") => {
                    self.idle_seen = false;
                    self.interrupted = false;
                    self.follow_up = None;
                    self.turn_live = true;
                    self.cli_turn |= self.turns.is_empty();
                    pause::next_turn(&mut self.interrupting);
                }
                Some("idle") => {
                    pause::idle(&mut self.interrupting);
                    self.idle_seen = true;
                    self.follow_up = None;
                    self.turn_live = false;
                    self.compacting = false;
                    self.cli_turn = false;
                    self.drop_absorbed();
                }
                _ => {}
            },
            Some("status") => {
                self.compacting = value["status"] == "compacting";
                // ターンの途中で権限のモードが変わると（`EnterPlanMode` など）、次の `init` を待たずに
                // ここで申告が来る。読まないと、毎回は聞かないモードに移っても `auto` が効き続ける。
                if let Some(mode) = str_of(value, "permissionMode") {
                    self.session.permission_mode = Some(mode.to_string());
                }
            }
            // 動いている裏の作業の、変わったあとの全部。始まりと終わりの対は数えず、届いた一覧で
            // 置き換える。`ambient` は見張りなどで、作業ではない。
            Some("background_tasks_changed") => {
                if let Some(tasks) = value["tasks"].as_array() {
                    let before = self.background.iter().any(BackgroundTask::is_agent);
                    self.background = tasks.iter().map(BackgroundTask::read).collect();
                    let after = self.background.iter().any(BackgroundTask::is_agent);
                    if before && !after && !self.in_turn() {
                        self.follow_up = Some(now);
                    }
                }
            }
            _ => {}
        }
    }

    /// 前の `result` の時点で残っていて、`idle` になっても結果の来なかった発言を捨てる。今のターンに
    /// 取り込まれたか、フックが断ったもの。
    fn drop_absorbed(&mut self) {
        // 前のターンの終わりとすれ違った「今すぐ伝える」の発言は、CLI がまだ読んでいない。
        if pause::unread_overtake(self.interrupting.as_ref()) {
            return;
        }
        let absorbed = self.turns_at_result.min(self.turns.len());
        self.turns.drain(..absorbed);
        self.turns_at_result = 0;
    }

    /// 返事の行（いちばん外側だけ）から、今のターンの持ち主を決める。CLI は、ターンの最初の返事と、答える
    /// 発言が替わったあとの最初の返事にだけ ID を付けるので、付いていない行は前の持ち主を引き継ぐ。
    fn note_owner(&mut self, value: &Value) {
        if !pause::answered(value).is_empty() {
            self.echoes_ids = true;
            let ids = pause::answered(value);
            if self
                .overtaker
                .as_ref()
                .is_some_and(|turn| ids.contains(&turn.0.as_str()))
            {
                pause::replied(&mut self.interrupting);
            }
            self.owner = Some(self.answered_turn(value).map_or(Owner::Cli, Owner::Deck));
        } else if self.owner.is_none() {
            self.owner = Some(match self.turns.front() {
                Some(turn) if !self.echoes_ids => Owner::Deck(turn.clone()),
                _ => Owner::Cli,
            });
        }
        self.replied = true;
        self.turn_live = true;
        self.cli_turn |= self.owner == Some(Owner::Cli);
    }

    /// 行が答えている Deck の発言。いくつかにまとめて答えていれば、先頭の1つ（終わりを伝える発言と同じ）。
    fn answered_turn(&self, value: &Value) -> Option<TurnId> {
        let ids = pause::answered(value);
        let turn = |turn: &&TurnId| ids.contains(&turn.0.as_str());
        self.turns.iter().find(turn).cloned()
    }

    /// 今の行が属する、Deck の発言のターン。
    fn current_turn(&self) -> Option<TurnId> {
        match &self.owner {
            Some(Owner::Deck(turn)) => Some(turn.clone()),
            Some(Owner::Cli) => None,
            None if self.echoes_ids => None,
            None => self.turns.front().cloned(),
        }
    }

    /// 終わった操作を外す。1つでも外れたら `true`。
    fn tools_ended(&mut self, value: &Value) -> bool {
        let mut ended = false;
        for block in value["message"]["content"].as_array().into_iter().flatten() {
            let Some(id) = str_of(block, "tool_use_id") else {
                continue;
            };
            let Some(index) = self.tools.iter().position(|tool| tool.tool_use_id == id) else {
                continue;
            };
            let tool = self.tools.remove(index);
            ended = true;
            if block["is_error"] == true
                && let Some(sent) = &mut self.interrupting
            {
                sent.cut(tool.name);
            }
        }
        ended
    }

    fn stream_event(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        if str_of(value, "parent_tool_use_id").is_some() {
            return;
        }
        self.trace_stream(&value["event"], now, out);
        let event = &value["event"];
        if str_of(event, "type") == Some("message_delta")
            && event["usage"]["output_tokens"].is_i64()
            && let Some(input) = self.reply_input.take()
        {
            let total = input + count(&event["usage"], "output_tokens");
            self.session.context_tokens = Some(clamp_u32(total));
        }
        let delta = &value["event"]["delta"];
        if str_of(delta, "type") == Some("text_delta")
            && let Some(text) = str_of(delta, "text")
        {
            out.events.push(DeckEvent::MessageDelta(MessageDelta {
                session: self.session.id.clone(),
                turn_id: self.current_turn(),
                text: text.to_string(),
            }));
        }
    }

    fn assistant(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        let message = &value["message"];
        self.rephrases.message(str_of(message, "id"));
        let parent_tool = str_of(value, "parent_tool_use_id").map(String::from);
        if let Some(model) = str_of(message, "model") {
            self.turn_models.note(model, parent_tool.is_none());
        }
        if parent_tool.is_none()
            && let Some(usage) = message.get("usage")
        {
            let input = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
            .iter()
            .map(|key| count(usage, key))
            .sum::<i64>();
            self.reply_input = Some(input);
            self.session.context_tokens = Some(clamp_u32(input + count(usage, "output_tokens")));
        }
        let uuid = str_of(value, "uuid").map(String::from);
        let mut blocks = Vec::new();
        for (index, block) in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            match str_of(block, "type") {
                Some("text") => {
                    let text = str_of(block, "text").unwrap_or_default();
                    if parent_tool.is_none() {
                        self.session.last_message_preview =
                            Some(preview(text, LAST_MESSAGE_CHARS).0);
                    }
                    blocks.push(ContentBlock::Text(TextBlock { text: text.into() }));
                }
                Some("tool_use") => {
                    let id = str_of(block, "id").unwrap_or_default();
                    if parent_tool.is_none()
                        && !id.is_empty()
                        && !self.tools.iter().any(|tool| tool.tool_use_id == id)
                    {
                        self.tools.push(RunningTool {
                            tool_use_id: id.to_string(),
                            name: str_of(block, "name").unwrap_or_default().to_string(),
                            since: now,
                        });
                    }
                    blocks.push(ContentBlock::ToolUse(ToolUseBlock {
                        block_id: BlockId(id.to_string()),
                        tool_use_id: id.to_string(),
                        name: str_of(block, "name").unwrap_or_default().to_string(),
                        input_preview: block["input"].to_string(),
                        truncation: None,
                    }));
                }
                Some("thinking" | "redacted_thinking") => {
                    let base = uuid.as_deref().unwrap_or("thinking");
                    blocks.push(ContentBlock::Omitted(OmittedBlock {
                        reason: OmitReason::Thinking,
                        block_id: Some(BlockId(format!("{base}:{index}"))),
                    }));
                }
                _ => {}
            }
        }
        self.trace_assistant(value, parent_tool.clone(), now, out);
        // 思考だけの行は発言にしない。
        if blocks
            .iter()
            .all(|block| matches!(block, ContentBlock::Omitted(_)))
        {
            return;
        }
        let turn = self.current_turn();
        let message = self.message(MessageRole::Assistant, blocks, uuid, parent_tool, turn, now);
        out.events.push(DeckEvent::MessageAppended(message));
    }

    /// CLI が出す `user` の行のうち、ツールの結果だけを発言にする。利用者の発言は送ったときに
    /// 出している。ツールの結果は利用者の発言と区別して `system` にする。
    fn tool_results(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        let mut blocks = Vec::new();
        for block in value["message"]["content"].as_array().into_iter().flatten() {
            if str_of(block, "type") != Some("tool_result") {
                continue;
            }
            let id = str_of(block, "tool_use_id").unwrap_or_default().to_string();
            let ms = self.ms(now);
            self.tracer.tool_result(
                str_of(value, "parent_tool_use_id").map(String::from),
                &id,
                block["is_error"].as_bool().unwrap_or(false),
                ms,
                &mut out.spans,
            );
            let mut texts = Vec::new();
            let mut attachments = Vec::new();
            match &block["content"] {
                Value::String(text) => texts.push(text.clone()),
                Value::Array(parts) => {
                    for (index, part) in parts.iter().enumerate() {
                        if let Some(text) = str_of(part, "text") {
                            texts.push(text.to_string());
                        } else if let Some(data) = str_of(&part["source"], "data") {
                            attachments.push(ContentBlock::Attachment(AttachmentBlock {
                                block_id: BlockId(format!("{id}:{index}")),
                                media_type: str_of(&part["source"], "media_type")
                                    .unwrap_or("application/octet-stream")
                                    .to_string(),
                                total_bytes: clamp_u32(data.len() as i64 / 4 * 3),
                            }));
                        }
                    }
                }
                _ => {}
            }
            blocks.push(ContentBlock::ToolResult(ToolResultBlock {
                block_id: BlockId(format!("{id}:result")),
                tool_use_id: id,
                is_error: block["is_error"].as_bool().unwrap_or(false),
                preview: texts.join("\n"),
                truncation: None,
            }));
            blocks.append(&mut attachments);
        }
        if blocks.is_empty() {
            return;
        }
        let uuid = str_of(value, "uuid").map(String::from);
        let parent_tool = str_of(value, "parent_tool_use_id").map(String::from);
        let turn = self.current_turn();
        let message = self.message(MessageRole::System, blocks, uuid, parent_tool, turn, now);
        out.events.push(DeckEvent::MessageAppended(message));
    }

    /// 終わった発言を `turns` から外す。返す値は、終わった Deck の発言（先頭の1つ）と、CLI がこの結果の出所
    /// （発言の ID か `origin`）を言っているか。発言がなければ、CLI が自分で始めたターンの結果。
    ///
    /// CLI は、答えた発言の ID を結果に付ける。いくつかの発言に1つのターンで答えたときは、全部を外して先頭の
    /// 1つで知らせる。ID のない結果は、CLI が自分で始めたターン（裏の作業の知らせなど）のものがあるので、
    /// 先頭の発言が終わったことにするのは、出所も付かない古い形だけにする。
    fn ended_turn(&mut self, value: &Value) -> (Option<TurnId>, bool) {
        let ids = pause::answered(value);
        let mut ended = None;
        self.turns.retain(|turn| {
            let answered = ids.iter().any(|id| *id == turn.0);
            if answered && ended.is_none() {
                ended = Some(turn.clone());
            }
            !answered
        });
        let origin = str_of(&value["origin"], "kind").filter(|kind| *kind != "human");
        let told = !ids.is_empty() || origin.is_some();
        if !told && self.owner != Some(Owner::Cli) {
            ended = self.turns.pop_front();
        }
        (ended, told)
    }

    fn result(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        let aborted = str_of(value, "subtype") == Some("error_during_execution")
            || str_of(value, "terminal_reason").is_some_and(|r| r.starts_with("aborted"));
        let (turn, told) = self.ended_turn(value);
        self.note_limit(value, turn.clone(), now, out);
        let own_turn = turn.is_none();
        // 再開のすぐあとなどに来る、裏の作業の知らせだけの結果。ターンの終わりと数えない。
        let empty = match value["num_turns"].as_i64() {
            Some(turns) => turns == 0,
            None => !self.turn_replied,
        };
        if own_turn && told && empty && !aborted {
            return;
        }
        // CLI が自分で始めたターンの結果では、渡してあってまだ扱われていない発言のスパンを閉じない。
        let ms = self.ms(now);
        if turn.is_some() {
            // 順番待ちの発言が、応答なしで終わることもある（取り込みのコマンドやすぐの失敗）。
            self.tracer.line(turn.as_ref(), ms, &mut out.spans);
        }
        let closes_span = self.turns.is_empty() || !own_turn || !self.tracer.turn_is_open();
        let usage = &value["usage"];
        let input = count(usage, "input_tokens") + count(usage, "cache_creation_input_tokens");
        let output = count(usage, "output_tokens");
        let cache_read = count(usage, "cache_read_input_tokens");
        let total_cost = value["total_cost_usd"].as_f64();
        let cost = match (total_cost, self.cost_seen) {
            (Some(total), Some(seen)) => (total - seen).max(0.0),
            _ => 0.0,
        };
        self.cost_seen = total_cost.or(self.cost_seen);

        let total = self.session.usage.get_or_insert_with(UsageTotal::default);
        total.input_tokens += input;
        total.output_tokens += output;
        total.cache_read_tokens += cache_read;
        total.cost_usd = self.cost_seen.unwrap_or(total.cost_usd);

        // 中断を送る前に終わっていたターンの `result` は中断にしない。
        let interrupted = aborted && self.interrupting.is_some();
        let mut overtaken = false;
        if interrupted {
            match pause::cut_turn(&mut self.interrupting) {
                Some((StoppedBy::Pause, cut)) => self.paused(cut, own_turn, now),
                Some((StoppedBy::Overtaken, cut)) => {
                    overtaken = true;
                    self.note_overtaken(cut, turn.clone(), now, out);
                }
                Some((StoppedBy::Other, _)) | None => {}
            }
        } else {
            pause::plain_result(&mut self.interrupting);
        }
        let is_error = !interrupted && value["is_error"].as_bool().unwrap_or(false);
        let stop_reason = if overtaken {
            Some(crate::pause::OVERTAKEN.to_string())
        } else if interrupted {
            Some("interrupted".to_string())
        } else {
            str_of(value, "stop_reason")
                .or_else(|| str_of(value, "subtype").filter(|_| is_error))
                .map(String::from)
        };
        if closes_span {
            self.tracer.turn_finished(
                TurnEnd {
                    status: if interrupted {
                        SpanStatus::Interrupted
                    } else if is_error {
                        SpanStatus::Error
                    } else {
                        SpanStatus::Ok
                    },
                    error: if is_error { stop_reason.clone() } else { None },
                    tokens: Some(SpanTokens {
                        input: clamp_u32(input),
                        output: clamp_u32(output),
                        cache_read: clamp_u32(cache_read),
                    }),
                },
                ms,
                &mut out.spans,
            );
        }
        out.events.push(DeckEvent::TurnFinished(TurnFinished {
            session: self.session.id.clone(),
            turn_id: turn,
            is_error,
            stop_reason,
            duration_ms: clamp_u32(count(value, "duration_ms")),
            usage: Usage {
                input_tokens: clamp_u32(input),
                output_tokens: clamp_u32(output),
                cache_read_tokens: clamp_u32(cache_read),
                cost_usd: cost,
            },
            models: self.turn_models.take(),
        }));
        self.tools.clear();
        self.owner = None;
        self.turn_replied = false;
        self.turn_live = false;
        self.cli_turn = false;
        self.turn_ended = Some(now);
        self.interrupted = interrupted;
        self.turns_at_result = self.turns.len();
        if self.idle_seen {
            self.drop_absorbed();
        }
        if interrupted && self.turns.is_empty() {
            // 中断の前に送ってキューにある発言がなければ、`idle` を待たずに止まったとする。
            self.idle_seen = true;
        }
    }

    /// 一時停止の中断で、ターンが止まった。
    fn paused(&mut self, mut tools: Vec<String>, own_turn: bool, now: Timestamp) {
        tools.extend(self.tools.iter().map(|tool| tool.name.clone()));
        self.stops.push(PauseStop {
            session: self.session.id.clone(),
            at: now,
            kind: PauseKind::Turn,
            tools,
            agents: self.kills.take().map(|w| w.killed).unwrap_or_default(),
            own_turn,
            stopped_by_other: self.stopped_by_other,
        });
    }

    fn control_request(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        let Some(request_id) = str_of(value, "request_id") else {
            return;
        };
        let request = &value["request"];
        let subtype = str_of(request, "subtype").unwrap_or_default();
        if subtype != "can_use_tool" {
            // 答えないと CLI が待ち続けるので、対応していないと返す。
            out.replies.push(
                json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": request_id,
                        "error": format!("deck-agent は {subtype} に対応していない"),
                    },
                })
                .to_string(),
            );
            return;
        }
        let tool_name = str_of(request, "tool_name").unwrap_or_default().to_string();
        let refusal = if self.session.role == Some(SessionRole::Chat) {
            Some("会話用のセッションでは、確認が要る操作はできません。")
        } else if self.session.role == Some(SessionRole::Coordinator) {
            Some("統括 dot はこの操作ができません。利用者がする操作として提案してください。")
        } else if tool_name == "AskUserQuestion" {
            Some("選択式の質問にはまだ答えられません。質問は本文に書いてください。")
        } else {
            None
        };
        if let Some(message) = refusal {
            out.replies
                .push(control_success(request_id, deny_response(message)));
            return;
        }

        let input = request["input"].clone();
        let blocked_path = str_of(request, "blocked_path").map(String::from);
        let Decision {
            action,
            risk,
            message: refusal,
            why,
            instead,
            unread,
        } = self.decide(&tool_name, &input, blocked_path.as_deref());
        // 許すときに動かす入力。箱に入れるコマンドでは、頼まれた文に箱の引数を差し込んだもの。
        let (allowed, note) = match instead {
            Some((allowed, note)) => (allowed, Some(note)),
            None => (input.clone(), None),
        };
        // この決まりで読むだけの操作は、記録を残さずに許す（すべてのコマンドが届くので、残すと1件の作業で
        // 何百件にもなる。何をしたかは会話の記録に残る）。
        if self.autonomy.is_some() && action == TierAction::Auto && risk == RiskTier::Read {
            out.replies.push(control_success(
                request_id,
                json!({ "behavior": "allow", "updatedInput": allowed }),
            ));
            return;
        }
        let attention = AttentionId(format!("permission:{}:{request_id}", self.session.id));
        out.events.push(DeckEvent::AttentionOpened(AttentionItem {
            id: attention.clone(),
            kind: AttentionKind::Permission,
            status: AttentionStatus::Open,
            ask: match why.as_deref().or(note) {
                Some(why) => format!("{tool_name} を使ってよいですか（{why}）"),
                None => format!("{tool_name} を使ってよいですか"),
            },
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(self.session.id.clone()),
            permission: Some(PermissionRequest {
                request_id: request_id.to_string(),
                tool_name: tool_name.clone(),
                tool_use_id: str_of(request, "tool_use_id").map(String::from),
                // 直前の `assistant` の発言の `tool_use` と同じ ID（`GET .../blocks/{block}` で全文を取れる）。
                block_id: str_of(request, "tool_use_id").map(|id| BlockId(id.to_string())),
                // 許可すると入力の全体が実行されるので、切り詰めずに見せる。
                input_preview: input.to_string(),
                truncation: None,
                blocked_path: blocked_path.clone(),
                approval: None,
            }),
            answer: None,
            created_at: now,
            resolved_at: None,
            // 利用者がいないあいだに何時間も止まらないように、期限が来たら Deck が断る
            // （deck-service の定期整理）。期限で許可することはない。
            deadline: Timestamp::from_unix_secs(now.unix_secs() + PERMISSION_WAIT_SECS),
            on_timeout: TimeoutDefault::Cancel,
            premise: None,
            replaces: None,
            resolution: None,
            risk: Some(risk),
            high_impact: None,
            by_policy: (action != TierAction::Ask).then_some(true),
            reversal: None,
            display: None,
            suggestion: None,
        }));
        // 設定で聞かないと決めた段階は、その場で答えて閉じる。開いて閉じた記録は残す（監査と集計のため）。
        let decided = match action {
            TierAction::Ask => None,
            TierAction::Auto => Some((
                json!({ "behavior": "allow", "updatedInput": allowed }),
                AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: None,
                    edited_risk: None,
                }),
            )),
            TierAction::Deny => {
                let message = refusal.unwrap_or_else(|| denied_by_policy(risk));
                Some((
                    deny_response(&message),
                    AttentionAnswer::Deny(DenyAnswer { message }),
                ))
            }
        };
        if let Some((response, answer)) = decided {
            out.replies.push(control_success(request_id, response));
            out.events
                .push(DeckEvent::AttentionResolved(AttentionResolved {
                    id: attention,
                    status: AttentionStatus::Answered,
                    answer: Some(answer),
                    resolved_at: now,
                    resolution: None,
                }));
            return;
        }
        // CLI が「以後も許可する」を出すなと言う確認では、規則を返さない。
        // この決まりでは、規則を足しても毎回 Deck に届くので、「以後も許可」は効かない。
        let suggestions =
            if request["suppress_always_allow_rule"] == true || self.autonomy.is_some() {
                Vec::new()
            } else {
                request["permission_suggestions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            };
        let tool_use_id = str_of(request, "tool_use_id").map(String::from);
        if let Some(tool) = &tool_use_id {
            let ms = self.ms(now);
            self.tracer.wait_started(tool, ms);
        }
        self.permissions.insert(
            request_id.to_string(),
            PendingPermission {
                attention,
                input,
                suggestions,
                tool_name,
                blocked_path,
                risk,
                tool_use_id,
                // `work-autonomy` の会話だけは、コマンドがいつも作業フォルダから動く。
                may_hold: self.autonomy.is_some() && !unread,
            },
        );
    }

    /// 権限の確認1件の扱いを決める。
    fn decide(&mut self, tool: &str, input: &Value, blocked_path: Option<&str>) -> Decision {
        let mode = self.permission_mode().map(String::from);
        if let Some(autonomy) = &self.autonomy {
            let judged = autonomy.judge_run(tool, input, blocked_path, self.worktree.as_ref());
            let mut decision = self.rephrases.decide(judged.verdict, mode.as_deref());
            decision.instead = judged
                .instead
                .filter(|_| decision.action == TierAction::Auto);
            // 設定で断ると決めた段階は、この決まりでも断る。
            if decision.message.is_none()
                && self.risk_policy.action(decision.risk) == TierAction::Deny
            {
                decision.action = TierAction::Deny;
                // 言い直しの上限で聞くはずだったものは、書き方を直せば通るので、直し方を返す。
                if decision.unread {
                    decision.message = decision.why.as_deref().map(|why| {
                        format!(
                            "Deck: この書き方は実行していません。{why}。直した形でもう一度実行してください。直し方が分からなければ、どの操作が何のために要るかを書いて、ターンを終えてください。"
                        )
                    });
                }
            }
            if let Some(why) = decision.why.as_mut()
                && tool == "Bash"
                && autonomy.has_sandbox()
            {
                why.push_str("。許すと、OS の囲いの外で動きます");
            }
            return decision;
        }
        let risk = classify_tool(tool, input, blocked_path, self.worktree.as_ref());
        Decision {
            // `auto` は、CLI が毎回聞くモード（`default`・`acceptEdits`）のときだけ効かせる。
            action: self.risk_policy.action_in(risk, mode.as_deref()),
            risk,
            message: None,
            why: None,
            instead: None,
            unread: false,
        }
    }

    fn dismiss_permissions(&mut self, now: Timestamp, out: &mut Output) {
        let ms = self.ms(now);
        for tool in self
            .permissions
            .values()
            .filter_map(|p| p.tool_use_id.as_ref())
        {
            self.tracer.wait_ended(tool, ms);
        }
        let mut pending: Vec<_> = self.permissions.drain().map(|(_, p)| p.attention).collect();
        pending.sort();
        out.events
            .extend(pending.into_iter().map(|id| dismissed(id, now)));
    }

    /// 順番待ちだった発言を CLI が扱い始めたら、そのターンのスパンを始める。
    fn start_queued_turn(&mut self, now: Timestamp, out: &mut Output) {
        let ms = self.ms(now);
        let turn = self.current_turn();
        self.tracer.line(turn.as_ref(), ms, &mut out.spans);
    }

    /// いちばん外側の応答の `message_delta` から、LLM の呼び出しのトークン数を終わりの値にする（#825）。
    fn trace_stream(&mut self, event: &Value, now: Timestamp, out: &mut Output) {
        match str_of(event, "type") {
            Some("message_start") => {
                let message = &event["message"];
                self.streamed = str_of(message, "id").map(|id| Streamed {
                    message_id: id.to_string(),
                    model: str_of(message, "model").map(String::from),
                    start: message["usage"].clone(),
                    tokens: None,
                });
            }
            Some("message_delta") if event["usage"].is_object() => {
                let Some(streamed) = &mut self.streamed else {
                    return;
                };
                let usage = &event["usage"];
                let tokens = span_tokens(|key| match count(usage, key) {
                    0 => count(&streamed.start, key),
                    ended => ended,
                });
                streamed.tokens = Some(tokens.clone());
                let line = LlmLine {
                    message_id: Some(streamed.message_id.clone()),
                    model: streamed.model.clone(),
                    tokens: Some(tokens),
                    ..LlmLine::default()
                };
                self.start_queued_turn(now, out);
                let ms = self.ms(now);
                self.tracer.assistant(None, line, ms, &mut out.spans);
            }
            _ => {}
        }
    }

    /// `assistant` の行から、LLM の呼び出しとツールの実行のスパンを作る。
    fn trace_assistant(
        &mut self,
        value: &Value,
        context: Option<String>,
        now: Timestamp,
        out: &mut Output,
    ) {
        let message = &value["message"];
        // 終わりの値が先に届いていれば、あとから届いた行の始まりの値で戻さない。
        let ended = self
            .streamed
            .as_ref()
            .filter(|s| context.is_none() && str_of(message, "id") == Some(&s.message_id))
            .and_then(|s| s.tokens.clone());
        let tokens = ended.or_else(|| {
            message
                .get("usage")
                .filter(|u| u.is_object())
                .map(|usage| span_tokens(|key| count(usage, key)))
        });
        let tool_calls = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| str_of(block, "type") == Some("tool_use"))
            .filter_map(|block| {
                Some(ToolCall {
                    id: str_of(block, "id")?.to_string(),
                    name: str_of(block, "name").unwrap_or_default().to_string(),
                })
            })
            .collect();
        let line = LlmLine {
            message_id: str_of(message, "id").map(String::from),
            model: str_of(message, "model").map(String::from),
            tokens,
            error: str_of(value, "error").map(String::from),
            tool_calls,
        };
        let ms = self.ms(now);
        self.tracer.assistant(context, line, ms, &mut out.spans);
    }

    fn message(
        &mut self,
        role: MessageRole,
        blocks: Vec<ContentBlock>,
        uuid: Option<String>,
        parent_tool_use_id: Option<String>,
        turn_id: Option<TurnId>,
        at: Timestamp,
    ) -> ConversationMessage {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        ConversationMessage {
            attachments: Vec::new(),
            session: self.session.id.clone(),
            seq,
            role,
            blocks,
            at,
            turn_id,
            uuid,
            parent_uuid: None,
            parent_tool_use_id,
        }
    }

    /// 今の状態を決め直し、観測の時刻以外が変わっていたら `SessionUpdated` を足す。
    fn refresh(&mut self, now: Timestamp, out: &mut Output) {
        if self.exited.is_none() {
            self.session.state = self.state();
        }
        if self.emitted.as_ref() == Some(&self.session) {
            return;
        }
        self.emitted = Some(self.session.clone());
        let mut session = self.session.clone();
        session.observed = Some(SessionObservation {
            at: now,
            source: ObservationSource::StreamJson,
        });
        out.events.push(DeckEvent::SessionUpdated(session));
    }
}

/// 「以後も許可する」で CLI に返す規則。CLI の提案のうち、操作を許可する規則だけを使う。
/// 権限のモードの切り替え（`acceptEdits` など）と作業フォルダの追加は、利用者に見えないまま
/// 許可を大きく広げるので返さない。保存先は必ずこのセッションにする（利用者やリポジトリの
/// 設定ファイルは書き換えない）。
fn session_rules(suggestions: &[Value]) -> Vec<Value> {
    suggestions
        .iter()
        .filter(|rule| {
            str_of(rule, "type") == Some("addRules") && str_of(rule, "behavior") == Some("allow")
        })
        .map(|rule| {
            let mut rule = rule.clone();
            rule["destination"] = json!("session");
            rule
        })
        .collect()
}

/// 理由を書かずに断ったときに、CLI へ返す文。
const DENIED_WITHOUT_REASON: &str = "利用者がこの操作を断りました（理由は書かれていません）。書き方や道具を変えて同じことをするのも避けてください。この操作が要るときは、何のために要るかを書いて、ターンを終えてください。";

/// 設定で聞かずに断ったときに、CLI へ返す文。人が断ったときと違って、続きの指示はだれからも来ないので、
/// 次にどうすればよいかも書く（#1845）。
fn denied_by_policy(risk: RiskTier) -> String {
    // 例に出す操作は「元に戻せる書き込み」までなので、断ったのがその段階か読み取りなら、例を書かない。
    let example = match risk {
        RiskTier::Irreversible => {
            "（ファイルの直しは Edit、push は自分のブランチの名前を書いた形など）"
        }
        RiskTier::Read | RiskTier::ReversibleWrite => "",
    };
    format!(
        "Deck の設定（risk_policy）で、「{}」の段階の操作は利用者に聞かずに断っています。同じ操作をもう一度出しても断ります。断られた操作を、別の書き方やスクリプトを通して実行しようとするのは避けてください。許されている操作で足りるとき{example}は、それで進めてください。この操作がなくても進められる作業は続けてください。どうしても要るときは、どの操作が何のために要るかを書いて、ターンを終えてください。",
        risk.label()
    )
}

/// 権限の確認を断る答え。CLI は `message` をそのまま失敗の `tool_result` の中身にして会話に残す。空だと、API が
/// 「`is_error` の `tool_result` は空にできない」と断り、その会話は以後どの発言にも同じエラーしか返さない。
/// 理由がなければ、ここで文を入れる（答えの記録は、利用者が送ったまま残す）。
fn deny_response(message: &str) -> Value {
    let message = match message.trim() {
        "" => DENIED_WITHOUT_REASON,
        _ => message,
    };
    json!({ "behavior": "deny", "message": message })
}

fn control_success(request_id: &str, response: Value) -> String {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
    .to_string()
}

fn dismissed(id: AttentionId, now: Timestamp) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id,
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: now,
        resolution: None,
    })
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn count(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0).max(0)
}

/// CLI の `usage` の欄を引く `count` から、スパンのトークン数を作る。
fn span_tokens(count: impl Fn(&str) -> i64) -> SpanTokens {
    SpanTokens {
        input: clamp_u32(count("input_tokens") + count("cache_creation_input_tokens")),
        output: clamp_u32(count("output_tokens")),
        cache_read: clamp_u32(count("cache_read_input_tokens")),
    }
}

fn clamp_u32(value: i64) -> u32 {
    value.clamp(0, i64::from(u32::MAX)) as u32
}

fn preview(text: &str, max_chars: usize) -> (String, Option<Truncation>) {
    match text.char_indices().nth(max_chars) {
        None => (text.to_string(), None),
        Some((end, _)) => (
            text[..end].to_string(),
            Some(Truncation {
                shown_chars: clamp_u32(max_chars as i64),
                total_bytes: clamp_u32(text.len() as i64),
            }),
        ),
    }
}

#[cfg(test)]
mod pause_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trace_tests;
