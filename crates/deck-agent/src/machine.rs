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
    SessionState, SpanStatus, SpanTokens, TextBlock, TimeoutDefault, Timestamp, ToolResultBlock,
    ToolUseBlock, Truncation, TurnFinished, TurnId, Usage, UsageTotal,
};
use serde_json::{Value, json};

use crate::autonomy::{Decision, Rephrases};
use crate::trace::{LlmLine, ToolCall, Tracer, TurnEnd};
use crate::{
    AgentError, ImageInput, LaunchSpec, PermissionDecision, RiskPolicy, StartFrom, TierAction,
    WorkAutonomy, Worktree, classify_tool,
};

/// 一覧に出す最後の発言の長さ（文字数）。
const LAST_MESSAGE_CHARS: usize = 120;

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
    /// 中断を送って、`result` を待っている。
    interrupting: bool,
    /// `result` の `total_cost_usd` は累計（再開先と fork 先には元の分も入る）なので、差分を取る。
    /// 元の累計が分からないあいだは `None`。
    cost_seen: Option<f64>,
    /// 最後に `SessionUpdated` で出した値。
    emitted: Option<AgentSession>,
    exited: Option<Option<i32>>,
    /// ターンの外で動いている裏の作業の数（`background_tasks_changed`、#807）。CLI は起動のときには
    /// 何も出さないので、0 から始める。
    background: usize,
    /// Deck が終わらせようとしている。シグナルで終わっても失敗にしない。
    pub closing: bool,
    /// 実行の記録（#160）。
    tracer: Tracer,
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
            },
            turns: VecDeque::new(),
            turns_at_result: 0,
            permissions: HashMap::new(),
            risk_policy: spec.risk_policy,
            autonomy: spec
                .autonomy
                .clone()
                .filter(|_| crate::autonomy::applies(spec))
                .map(|autonomy| autonomy.with_agent_dirs(spec)),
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
            interrupting: false,
            cost_seen: match (&spec.start, &spec.prior_usage) {
                (_, Some(prior)) => Some(prior.cost_usd),
                (StartFrom::New, None) => Some(0.0),
                (StartFrom::Resume(_) | StartFrom::Fork(_), None) => None,
            },
            emitted: None,
            exited: None,
            background: 0,
            closing: false,
            tracer: Tracer::new(id_for_tracer),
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
        !self.turns.is_empty()
            || !self.permissions.is_empty()
            || self.session.state == SessionState::Working
    }

    /// ターンの外で動いている裏の作業（`run_in_background` のコマンド、裏に回ったサブエージェント、
    /// Monitor）の数。終わったプロセスは 0。
    pub fn background_tasks(&self) -> usize {
        match self.exited {
            Some(_) => 0,
            None => self.background,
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
        let message = self.message(
            MessageRole::User,
            blocks,
            Some(turn.0.clone()),
            None,
            Some(turn),
            now,
        );
        out.events.push(DeckEvent::MessageAppended(message));
        if self.permissions.is_empty() {
            self.session.state = SessionState::Working;
        }
        self.session.last_message_preview = Some(preview(text, LAST_MESSAGE_CHARS).0);
        self.refresh(now, &mut out);
        Ok((queued, out))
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
                json!({ "behavior": "deny", "message": message }),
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
        if self.permissions.is_empty() {
            self.session.state = SessionState::Working;
        }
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

    /// 今の CLI の権限のモード。CLI の `init` が言ったものを、なければ起動で渡したものを使う。
    fn permission_mode(&self) -> Option<&str> {
        self.session
            .permission_mode
            .as_deref()
            .or(self.launch_permission_mode.as_deref())
    }

    /// 今のターンを止める。止めるものがなければ何も書かない。
    pub fn interrupt(&mut self, request_id: &str, now: Timestamp) -> Result<Output, AgentError> {
        self.check_running()?;
        let mut out = Output::default();
        if !self.busy() {
            return Ok(out);
        }
        self.interrupting = true;
        out.replies.push(
            json!({
                "type": "control_request",
                "request_id": request_id,
                "request": { "subtype": "interrupt" },
            })
            .to_string(),
        );
        self.dismiss_permissions(now, &mut out);
        self.refresh(now, &mut out);
        Ok(out)
    }

    /// プロセスが終わった。2回目からは何もしない。
    pub fn exit(&mut self, code: Option<i32>, now: Timestamp) -> Output {
        let mut out = Output::default();
        if self.exited.is_some() {
            return out;
        }
        self.exited = Some(code);
        self.dismiss_permissions(now, &mut out);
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
        match str_of(&value, "type") {
            Some("system") => self.system(&value),
            Some("stream_event") => self.stream_event(&value, &mut out),
            Some("assistant") => {
                self.start_queued_turn(now, &mut out);
                self.assistant(&value, now, &mut out);
            }
            Some("user") => {
                self.start_queued_turn(now, &mut out);
                self.tool_results(&value, now, &mut out);
            }
            Some("result") => {
                // 順番待ちの発言が、応答なしで終わることもある（取り込みのコマンドやすぐの失敗）。
                self.start_queued_turn(now, &mut out);
                self.result(&value, now, &mut out);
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
                    if self.permissions.is_empty() {
                        self.session.state = SessionState::Working;
                    }
                }
            }
            _ => {}
        }
        self.refresh(now, &mut out);
        out
    }

    fn system(&mut self, value: &Value) {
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
            }
            Some("session_state_changed") => match str_of(value, "state") {
                Some("running") if self.permissions.is_empty() => {
                    self.session.state = SessionState::Working;
                }
                // `requires_action` は権限の確認より先に届く。判断待ちがないうちは状態を変えない。
                Some("requires_action") if !self.permissions.is_empty() => {
                    self.session.state = SessionState::WaitingPermission;
                }
                Some("idle") => {
                    // 中断の前にターンが終わっていた場合に、次のターンを中断扱いにしない。
                    self.interrupting = false;
                    let absorbed = self.turns_at_result.min(self.turns.len());
                    self.turns.drain(..absorbed);
                    self.turns_at_result = 0;
                    if self.session.state != SessionState::Interrupted {
                        self.session.state = SessionState::Idle;
                    }
                }
                _ => {}
            },
            // 動いている裏の作業の、変わったあとの全部。始まりと終わりの対は数えず、届いた一覧で
            // 置き換える。`ambient` は見張りなどで、作業ではない。
            Some("background_tasks_changed") => {
                if let Some(tasks) = value["tasks"].as_array() {
                    self.background = tasks
                        .iter()
                        .filter(|task| task["ambient"].as_bool() != Some(true))
                        .count();
                }
            }
            _ => {}
        }
    }

    fn stream_event(&mut self, value: &Value, out: &mut Output) {
        if str_of(value, "parent_tool_use_id").is_some() {
            return;
        }
        let delta = &value["event"]["delta"];
        if str_of(delta, "type") == Some("text_delta")
            && let Some(text) = str_of(delta, "text")
        {
            out.events.push(DeckEvent::MessageDelta(MessageDelta {
                session: self.session.id.clone(),
                turn_id: self.turns.front().cloned(),
                text: text.to_string(),
            }));
        }
    }

    fn assistant(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
        let message = &value["message"];
        self.rephrases.message(str_of(message, "id"));
        let parent_tool = str_of(value, "parent_tool_use_id").map(String::from);
        if parent_tool.is_none()
            && let Some(usage) = message.get("usage")
        {
            let total = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            ]
            .iter()
            .map(|key| count(usage, key))
            .sum();
            self.session.context_tokens = Some(clamp_u32(total));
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
        let turn = self.turns.front().cloned();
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
        let turn = self.turns.front().cloned();
        let message = self.message(MessageRole::System, blocks, uuid, parent_tool, turn, now);
        out.events.push(DeckEvent::MessageAppended(message));
    }

    fn result(&mut self, value: &Value, now: Timestamp, out: &mut Output) {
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
        let aborted = str_of(value, "subtype") == Some("error_during_execution")
            || str_of(value, "terminal_reason").is_some_and(|r| r.starts_with("aborted"));
        let interrupted = self.interrupting && aborted;
        if interrupted {
            self.interrupting = false;
        }
        let is_error = !interrupted && value["is_error"].as_bool().unwrap_or(false);
        let stop_reason = if interrupted {
            Some("interrupted".to_string())
        } else {
            str_of(value, "stop_reason")
                .or_else(|| str_of(value, "subtype").filter(|_| is_error))
                .map(String::from)
        };
        let ms = self.ms(now);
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
        out.events.push(DeckEvent::TurnFinished(TurnFinished {
            session: self.session.id.clone(),
            turn_id: self.turns.pop_front(),
            is_error,
            stop_reason,
            duration_ms: clamp_u32(count(value, "duration_ms")),
            usage: Usage {
                input_tokens: clamp_u32(input),
                output_tokens: clamp_u32(output),
                cache_read_tokens: clamp_u32(cache_read),
                cost_usd: cost,
            },
        }));
        self.turns_at_result = self.turns.len();
        if interrupted {
            // 中断の前に送ってキューにある発言は、このあと CLI が続けて処理する。
            self.session.state = if self.turns.is_empty() {
                SessionState::Interrupted
            } else {
                SessionState::Working
            };
        }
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
            out.replies.push(control_success(
                request_id,
                json!({ "behavior": "deny", "message": message }),
            ));
            return;
        }

        let input = request["input"].clone();
        let blocked_path = str_of(request, "blocked_path").map(String::from);
        let Decision {
            action,
            risk,
            message: refusal,
            why,
        } = self.decide(&tool_name, &input, blocked_path.as_deref());
        // この決まりで読むだけの操作は、記録を残さずに許す（すべてのコマンドが届くので、残すと1件の作業で
        // 何百件にもなる。何をしたかは会話の記録に残る）。
        if self.autonomy.is_some() && action == TierAction::Auto && risk == RiskTier::Read {
            out.replies.push(control_success(
                request_id,
                json!({ "behavior": "allow", "updatedInput": input }),
            ));
            return;
        }
        let attention = AttentionId(format!("permission:{}:{request_id}", self.session.id));
        out.events.push(DeckEvent::AttentionOpened(AttentionItem {
            id: attention.clone(),
            kind: AttentionKind::Permission,
            status: AttentionStatus::Open,
            ask: match &why {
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
        }));
        // 設定で聞かないと決めた段階は、その場で答えて閉じる。開いて閉じた記録は残す（監査と集計のため）。
        let decided = match action {
            TierAction::Ask => None,
            TierAction::Auto => Some((
                json!({ "behavior": "allow", "updatedInput": input }),
                AttentionAnswer::Allow(AllowAnswer {
                    remember: false,
                    edited_input: None,
                    edited_risk: None,
                }),
            )),
            TierAction::Deny => {
                let message = refusal.unwrap_or_else(|| {
                    format!(
                        "Deck の設定（risk_policy）で、{}の操作は利用者に聞かずに断っています。",
                        risk.label()
                    )
                });
                Some((
                    json!({ "behavior": "deny", "message": message }),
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
            },
        );
        self.session.state = SessionState::WaitingPermission;
    }

    /// 権限の確認1件の扱いを決める。
    fn decide(&mut self, tool: &str, input: &Value, blocked_path: Option<&str>) -> Decision {
        let mode = self.permission_mode().map(String::from);
        if let Some(autonomy) = &self.autonomy {
            let verdict = autonomy.judge(tool, input, blocked_path, self.worktree.as_ref());
            let mut decision = self.rephrases.decide(verdict, mode.as_deref());
            // 設定で断ると決めた段階は、この決まりでも断る。
            if decision.message.is_none()
                && self.risk_policy.action(decision.risk) == TierAction::Deny
            {
                decision.action = TierAction::Deny;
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
        let turn = self.turns.front().cloned();
        self.tracer.line(turn.as_ref(), ms, &mut out.spans);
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
        let tokens = message
            .get("usage")
            .filter(|u| u.is_object())
            .map(|usage| SpanTokens {
                input: clamp_u32(
                    count(usage, "input_tokens") + count(usage, "cache_creation_input_tokens"),
                ),
                output: clamp_u32(count(usage, "output_tokens")),
                cache_read: clamp_u32(count(usage, "cache_read_input_tokens")),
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

    /// 観測の時刻以外が変わっていたら `SessionUpdated` を足す。
    fn refresh(&mut self, now: Timestamp, out: &mut Output) {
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
mod tests;
#[cfg(test)]
mod trace_tests;
