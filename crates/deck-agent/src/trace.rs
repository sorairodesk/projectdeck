//! CLI の出力から、ターン・LLM の呼び出し・ツールの実行のスパンを作る（#160）。
//!
//! [`crate::machine::Machine`] が stream-json の行を読むたびに呼ぶ。スパンは始まったときに
//! `running` で1回、終わったときにもう1回出す（同じ `span_id` で書き換える）。途中の更新は出さない。
//!
//! - ターン: Deck から送った発言を CLI が扱い始めてから、`result` まで。順番待ちだった発言は、前の
//!   ターンの `result` から始まったことにする（CLI がそこで次の発言を読む）。
//! - LLM の呼び出し: 応答の ID（`message.id`）ごと。入力がそろった時刻（ターンの始まりか、直前の
//!   ツールの結果）から、同じ応答の最後の行まで。
//! - ツール: `tool_use` の行から、その `tool_result` の行まで。権限の確認で待った長さも持つ。
//!   サブエージェントの中の呼び出しは、呼んだツールのスパンを親にする。

use std::collections::{HashMap, HashSet};

use deck_api::{SessionId, SpanKind, SpanStatus, SpanTokens, Timestamp, TraceSpan, TurnId};

/// サブエージェントの中なら、それを呼んだツールの ID。本体の会話は `None`。
type Context = Option<String>;

/// Claude Code が API を呼ばずに作る応答のモデル名。
const SYNTHETIC_MODEL: &str = "<synthetic>";

#[derive(Debug)]
struct OpenLlm {
    span: TraceSpan,
    /// 同じ応答の最後の行の時刻。
    last_ms: i64,
}

/// ツールの呼び出し1つ（`assistant` の行の `tool_use`）。
#[derive(Debug, Clone)]
pub(crate) struct ToolCall {
    pub id: String,
    pub name: String,
}

/// LLM の応答の行（`assistant`）から読んだもの。
#[derive(Debug, Clone, Default)]
pub(crate) struct LlmLine {
    pub message_id: Option<String>,
    pub model: Option<String>,
    pub tokens: Option<SpanTokens>,
    /// API の失敗を表す行なら、その説明。
    pub error: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

/// ターンの終わり方。
#[derive(Debug, Clone)]
pub(crate) struct TurnEnd {
    pub status: SpanStatus,
    pub error: Option<String>,
    pub tokens: Option<SpanTokens>,
}

#[derive(Debug)]
pub(crate) struct Tracer {
    session: SessionId,
    turn: Option<TraceSpan>,
    llm: HashMap<Context, OpenLlm>,
    /// 次の LLM の呼び出しの入力がそろった時刻。
    ready: HashMap<Context, i64>,
    tools: HashMap<String, TraceSpan>,
    /// 権限の確認を待ち始めた時刻（ツールの呼び出しの ID ごと）。
    waiting: HashMap<String, i64>,
    /// 権限の確認で待った長さの合計（ツールの呼び出しの ID ごと）。
    waited: HashMap<String, i64>,
    /// 最後のターンが終わった時刻。順番待ちの発言は、ここから始まったことにする。
    turn_ended_ms: Option<i64>,
    /// 順番待ちの発言を送った時刻（ターンごと）。
    queued_ms: HashMap<TurnId, i64>,
    /// このターンで閉じた LLM の呼び出し。同じ応答の行が遅れて届いたら、開き直さずに延ばす。
    closed_llm: HashMap<String, TraceSpan>,
    /// このターンで結果の届いたツールの呼び出し。同じ ID を開き直さない。
    closed_tools: HashSet<String>,
}

fn timestamp(ms: i64) -> Timestamp {
    Timestamp::from_unix_secs(ms.div_euclid(1000))
        .unwrap_or_else(|| Timestamp::from_unix_secs(0).expect("UNIX 時刻の 0 は表せる"))
}

fn duration(from: i64, to: i64) -> u32 {
    (to - from).clamp(0, i64::from(u32::MAX)) as u32
}

fn finish(
    mut span: TraceSpan,
    end_ms: i64,
    status: SpanStatus,
    error: Option<String>,
) -> TraceSpan {
    span.duration_ms = Some(duration(span.started_ms, end_ms));
    span.status = status;
    if error.is_some() {
        span.error = error;
    }
    span
}

impl Tracer {
    pub(crate) fn new(session: SessionId) -> Self {
        Self {
            session,
            turn: None,
            llm: HashMap::new(),
            ready: HashMap::new(),
            tools: HashMap::new(),
            waiting: HashMap::new(),
            waited: HashMap::new(),
            turn_ended_ms: None,
            queued_ms: HashMap::new(),
            closed_llm: HashMap::new(),
            closed_tools: HashSet::new(),
        }
    }

    /// 始まって、まだ終わっていないターンがある。
    pub(crate) fn turn_is_open(&self) -> bool {
        self.turn.is_some()
    }

    fn turn_id(&self) -> Option<TurnId> {
        self.turn.as_ref().and_then(|span| span.turn_id.clone())
    }

    fn parent(&self, context: &Context) -> Option<String> {
        match context {
            Some(tool) => Some(tool.clone()),
            None => self.turn.as_ref().map(|span| span.span_id.clone()),
        }
    }

    fn open(
        &self,
        span_id: String,
        parent_id: Option<String>,
        kind: SpanKind,
        name: String,
        started_ms: i64,
    ) -> TraceSpan {
        TraceSpan {
            session: self.session.clone(),
            span_id,
            parent_id,
            turn_id: self.turn_id(),
            kind,
            name,
            status: SpanStatus::Running,
            started_at: timestamp(started_ms),
            started_ms,
            duration_ms: None,
            tokens: None,
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    /// CLI が発言を扱い始めた。
    pub(crate) fn turn_started(&mut self, turn: &TurnId, ms: i64, out: &mut Vec<TraceSpan>) {
        self.closed_llm.clear();
        self.closed_tools.clear();
        if let Some(open) = self.turn.take() {
            // 結果が届かないまま次のターンが始まった。前のターンの LLM とツールの呼び出し（サブエージェント
            // を含む）も同じ時刻に閉じる（閉じないと、次のターンのあいだも動いているように見える、#562）。
            // 閉じたものは「このターンで閉じた」に残し、遅れて届いた行で新しいターンの下に開き直さない。
            let error = "ターンの結果が届かなかった";
            self.close_all(ms, SpanStatus::Error, error, out);
            out.push(finish(open, ms, SpanStatus::Error, Some(error.into())));
        }
        self.queued_ms.remove(turn);
        let mut span = self.open(turn.0.clone(), None, SpanKind::Turn, "turn".into(), ms);
        span.turn_id = Some(turn.clone());
        out.push(span.clone());
        self.turn = Some(span);
        self.ready.insert(None, ms);
    }

    /// 発言を順番待ちで送った。
    pub(crate) fn queued(&mut self, turn: &TurnId, ms: i64) {
        self.queued_ms.insert(turn.clone(), ms);
    }

    /// CLI が行を出した。順番待ちだった発言のターンを、まだ始めていなければ始める。
    /// 始まりは、送った時刻と前のターンが終わった時刻の遅いほう（CLI はそこで次の発言を読む）。
    pub(crate) fn line(&mut self, queued: Option<&TurnId>, ms: i64, out: &mut Vec<TraceSpan>) {
        if self.turn.is_some() {
            return;
        }
        if let Some(turn) = queued {
            let sent = self.queued_ms.get(turn).copied().unwrap_or(ms);
            let started = sent.max(self.turn_ended_ms.unwrap_or(i64::MIN)).min(ms);
            self.turn_started(turn, started, out);
        }
    }

    /// LLM の応答の行。
    pub(crate) fn assistant(
        &mut self,
        context: Context,
        line: LlmLine,
        ms: i64,
        out: &mut Vec<TraceSpan>,
    ) {
        let synthetic = line.model.as_deref() == Some(SYNTHETIC_MODEL);
        if let Some(id) = line.message_id.as_deref()
            && (!synthetic || line.error.is_some())
        {
            let span_id = format!("llm:{id}");
            let same = self
                .llm
                .get(&context)
                .is_some_and(|open| open.span.span_id == span_id);
            if !same && let Some(closed) = self.closed_llm.get_mut(&span_id) {
                // 閉じたあとに同じ応答の行が届いた（並んだツールの結果が先に届いたときなど）。
                // 開き直さず、終わりを延ばして出し直す。
                let end = closed.ended_ms().unwrap_or(ms).max(ms);
                closed.duration_ms = Some(duration(closed.started_ms, end));
                if line.tokens.is_some() {
                    closed.tokens = line.tokens.clone();
                }
                if let Some(error) = line.error.clone() {
                    closed.status = SpanStatus::Error;
                    closed.error = Some(error);
                }
                out.push(closed.clone());
            } else if same {
                if let Some(open) = self.llm.get_mut(&context) {
                    open.last_ms = ms;
                    if line.tokens.is_some() {
                        open.span.tokens = line.tokens.clone();
                    }
                }
            } else {
                let previous_end = self.finish_llm(&context, out);
                let ready = self.ready.get(&context).copied().unwrap_or(ms);
                let started = ready.max(previous_end.unwrap_or(i64::MIN)).min(ms);
                let name = line
                    .model
                    .clone()
                    .filter(|_| !synthetic)
                    .unwrap_or_else(|| "llm".into());
                let mut span =
                    self.open(span_id, self.parent(&context), SpanKind::Llm, name, started);
                span.tokens = line.tokens.clone();
                out.push(span.clone());
                self.llm
                    .insert(context.clone(), OpenLlm { span, last_ms: ms });
            }
            if let Some(error) = line.error {
                if let Some(open) = self.llm.remove(&context) {
                    let span = finish(open.span, ms, SpanStatus::Error, Some(error));
                    self.closed_llm.insert(span.span_id.clone(), span.clone());
                    out.push(span);
                }
                self.ready.insert(context.clone(), ms);
            }
        }
        for call in line.tool_calls {
            if self.tools.contains_key(&call.id) || self.closed_tools.contains(&call.id) {
                continue;
            }
            let span = self.open(
                call.id.clone(),
                self.parent(&context),
                SpanKind::Tool,
                call.name,
                ms,
            );
            out.push(span.clone());
            // サブエージェントの最初の呼び出しは、ツールが始まった時刻から入力がそろっている。
            self.ready.insert(Some(call.id.clone()), ms);
            self.tools.insert(call.id, span);
        }
    }

    /// ツールの結果の行。
    pub(crate) fn tool_result(
        &mut self,
        context: Context,
        tool_use_id: &str,
        is_error: bool,
        ms: i64,
        out: &mut Vec<TraceSpan>,
    ) {
        // ツールが動いたのは、呼び出しを決めた LLM の応答が終わったあと。
        self.finish_llm(&context, out);
        let inner = Some(tool_use_id.to_string());
        self.finish_llm(&inner, out);
        self.ready.remove(&inner);
        self.ready.insert(context, ms);
        if let Some(span) = self.tools.remove(tool_use_id) {
            self.closed_tools.insert(tool_use_id.to_string());
            let (status, error) = if is_error {
                (SpanStatus::Error, Some("ツールが失敗を返した".to_string()))
            } else {
                (SpanStatus::Ok, None)
            };
            let mut span = finish(span, ms, status, error);
            span.waited_ms = self.take_waited(tool_use_id, ms);
            out.push(span);
        }
    }

    /// 権限の確認を利用者に出した。
    pub(crate) fn wait_started(&mut self, tool_use_id: &str, ms: i64) {
        self.waiting.insert(tool_use_id.to_string(), ms);
    }

    /// 権限の確認に答えたか、取り下げた。
    pub(crate) fn wait_ended(&mut self, tool_use_id: &str, ms: i64) {
        if let Some(started) = self.waiting.remove(tool_use_id) {
            *self.waited.entry(tool_use_id.to_string()).or_default() += (ms - started).max(0);
        }
    }

    fn take_waited(&mut self, tool_use_id: &str, ms: i64) -> Option<u32> {
        self.wait_ended(tool_use_id, ms);
        self.waited
            .remove(tool_use_id)
            .filter(|waited| *waited > 0)
            .map(|waited| duration(0, waited))
    }

    /// 文脈の LLM の呼び出しを、最後の行の時刻で閉じる。閉じた時刻を返す。
    fn finish_llm(&mut self, context: &Context, out: &mut Vec<TraceSpan>) -> Option<i64> {
        let open = self.llm.remove(context)?;
        let span = finish(open.span, open.last_ms, SpanStatus::Ok, None);
        self.closed_llm.insert(span.span_id.clone(), span.clone());
        out.push(span);
        Some(open.last_ms)
    }

    /// 開いているスパンを閉じる。LLM の呼び出しは最後の行の時刻で終わったことにし、結果のない
    /// ツールは `tools` の状態にする。
    fn close_all(&mut self, ms: i64, tools: SpanStatus, error: &str, out: &mut Vec<TraceSpan>) {
        let mut contexts: Vec<Context> = self.llm.keys().cloned().collect();
        contexts.sort();
        for context in contexts {
            self.finish_llm(&context, out);
        }
        let mut open: Vec<TraceSpan> = self.tools.drain().map(|(_, span)| span).collect();
        open.sort_by(|a, b| {
            a.started_ms
                .cmp(&b.started_ms)
                .then(a.span_id.cmp(&b.span_id))
        });
        for span in open {
            let id = span.span_id.clone();
            self.closed_tools.insert(id.clone());
            let mut span = finish(span, ms, tools, Some(error.into()));
            span.waited_ms = self.take_waited(&id, ms);
            out.push(span);
        }
        self.ready.clear();
        self.waiting.clear();
        self.waited.clear();
    }

    /// ターンが終わった（`result`）。
    pub(crate) fn turn_finished(&mut self, end: TurnEnd, ms: i64, out: &mut Vec<TraceSpan>) {
        let tools = match end.status {
            SpanStatus::Interrupted => SpanStatus::Interrupted,
            _ => SpanStatus::Error,
        };
        self.close_all(ms, tools, "ターンが終わっても結果が届かなかった", out);
        if let Some(open) = self.turn.take() {
            let mut span = finish(open, ms, end.status, end.error);
            span.tokens = end.tokens;
            out.push(span);
        }
        self.turn_ended_ms = Some(ms);
    }

    /// プロセスが終わった。開いているスパンをすべて打ち切る。
    pub(crate) fn exited(&mut self, ms: i64, out: &mut Vec<TraceSpan>) {
        let error = "プロセスが終わった";
        self.close_all(ms, SpanStatus::Interrupted, error, out);
        if let Some(open) = self.turn.take() {
            out.push(finish(
                open,
                ms,
                SpanStatus::Interrupted,
                Some(error.into()),
            ));
        }
    }
}
