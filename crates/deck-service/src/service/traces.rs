//! エージェントの実行の記録（トレース、#160）。
//!
//! deck-agent が CLI の出力から作ったスパン（[`deck_agent::AgentRuntime::drain_spans`]）を、出来事とは
//! 別に保存先（[`deck_store::TraceStore`]）へ書く。アプリへは配らない。保存してから
//! [`RETENTION_DAYS`] 日を過ぎたものは、書くついでに消す。
//!
//! 読むのは Web 版の API（[`deck_api::trace_paths`]）だけ。出さないセッションのスパンは返さない。
//!
//! Claude Code 自身のトレース（#524、`crate::otel`）から分かった細かいことは、別の表に書き、読むときに
//! スパンへ結ぶ（[`Service::record_span_details`]）。
//!
//! セッションの記録を返すときは、LLM の呼び出しの金額の目安を計算して付ける（#98、
//! `host_status/claude_usage/trace_cost.rs`）。

use std::collections::HashSet;

use deck_api::*;
use deck_store::{SpanDetailRecord, SpanFilter};

use super::{Service, invalid, lock};
use crate::activity::project_sessions;
use crate::host_status::HostMonitor;

/// スパンを残す日数。
pub(crate) const RETENTION_DAYS: i64 = 90;
/// 問い合わせで `since` を省いたときに、さかのぼる日数。
const DEFAULT_LOOKBACK_DAYS: i64 = 7;
const DEFAULT_TURNS: u32 = 20;
const MAX_TURNS: u32 = 100;
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 500;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Claude Code のトレースから分かった細かいことのうち、結ぶ先のスパンがないまま残す長さ（#524）。
const ORPHAN_DETAIL_MS: i64 = 60 * 60 * 1000;

/// 起動したときに、前のサービスが閉じられなかったスパンを打ち切る。この時点では、この
/// サービスが起動したエージェントはまだない。書けなくても起動は止めない。
pub(crate) fn interrupt_leftover_spans(store: &mut dyn deck_store::DeckStore) {
    match store.interrupt_running_spans("サービスが止まり、終わりを記録できなかった")
    {
        Ok(0) => {}
        Ok(count) => eprintln!("deck-service: 終わっていなかった実行の記録 {count} 件を打ち切った"),
        Err(error) => {
            eprintln!("deck-service: 終わっていなかった実行の記録を打ち切れない: {error}")
        }
    }
}

impl Service {
    /// deck-agent から取り出したスパンを書き、古いものを消す。書けなくても出来事の記録は止めない。
    pub(crate) fn record_spans(&self, spans: &[TraceSpan]) {
        if spans.is_empty() {
            return;
        }
        // 名前と失敗の説明に鍵らしい文字列があれば、保存する前に伏せる（#228）。
        let mut spans = spans.to_vec();
        let found = crate::redact::redact_spans(&mut spans);
        if !found.is_empty() {
            eprintln!(
                "deck-service: 実行の記録に秘密の形の文字列があったので、保存する前に伏せた（{found}）"
            );
        }
        let spans = spans.as_slice();
        let cutoff = self.clock.now().unix_secs() * 1000 - RETENTION_DAYS * DAY_MS;
        let mut inner = lock(&self.inner);
        if let Err(error) = inner.store.put_spans(spans) {
            eprintln!("deck-service: 実行の記録を書けない: {error}");
            return;
        }
        if let Err(error) = inner.store.prune_spans(cutoff) {
            eprintln!("deck-service: 古い実行の記録を消せない: {error}");
        }
    }

    /// Claude Code 自身のトレースから分かった細かいことを書き、古いものを消す（#524）。
    pub(crate) fn record_span_details(&self, records: &[SpanDetailRecord]) {
        if records.is_empty() {
            return;
        }
        let now = self.now_ms();
        let cutoff = now - RETENTION_DAYS * DAY_MS;
        // 結ぶ先のスパンは、送りより先に記録されている。1時間たっても結ばれないものは、溜めない。
        let orphan_cutoff = now - ORPHAN_DETAIL_MS;
        let mut inner = lock(&self.inner);
        if let Err(error) = inner.store.put_span_details(records) {
            eprintln!("deck-service: Claude Code のトレースを書けない: {error}");
            return;
        }
        if let Err(error) = inner.store.prune_span_details(cutoff, orphan_cutoff) {
            eprintln!("deck-service: 古い Claude Code のトレースを消せない: {error}");
        }
    }

    /// セッションの LLM の呼び出しのうち、`from_ms`〜`to_ms` に始まったもの（#524 の突き合わせ用）。
    pub(crate) fn llm_spans_between(
        &self,
        session: &SessionId,
        from_ms: i64,
        to_ms: i64,
    ) -> Vec<TraceSpan> {
        let filter = SpanFilter {
            sessions: Some(vec![session.clone()]),
            kind: Some(SpanKind::Llm),
            status: None,
            min_ms: 0,
            since_ms: from_ms,
            now_ms: self.now_ms(),
            limit: MAX_LIMIT,
        };
        let inner = lock(&self.inner);
        match inner.store.find_spans(&filter) {
            Ok(spans) => spans
                .into_iter()
                .filter(|span| span.started_ms <= to_ms)
                .collect(),
            Err(error) => {
                eprintln!("deck-service: 実行の記録を読めない: {error}");
                Vec::new()
            }
        }
    }

    /// 今の時刻（UNIX 時刻のミリ秒、秒の単位）。
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now().unix_secs() * 1000
    }

    /// `GET /v2/sessions/{session}/traces`。
    pub fn session_traces(
        &self,
        session: &SessionId,
        query: &SessionTraceQuery,
    ) -> Result<TraceList, ApiError> {
        let inner = lock(&self.inner);
        self.find_session(&inner, session)?;
        let turns = query.turns.unwrap_or(DEFAULT_TURNS).clamp(1, MAX_TURNS);
        let spans = inner
            .store
            .session_spans(session, query.turn.as_ref(), turns)?;
        drop(inner);
        let costs = HostMonitor::llm_costs(self.host_monitor.get(), &spans);
        Ok(TraceList {
            spans,
            llm_cost_micro_usd: Some(costs),
        })
    }

    /// `GET /v2/trace-spans`。条件に合うスパンを、長い順に返す。
    pub fn find_trace_spans(&self, query: &SpanQuery) -> Result<TraceList, ApiError> {
        let now_secs = self.clock.now().unix_secs();
        let since_secs = query
            .since
            .unwrap_or(now_secs - DEFAULT_LOOKBACK_DAYS * 24 * 60 * 60);
        if since_secs > now_secs {
            return Err(invalid("since は今より前にする"));
        }
        // 残す日数より前は消えているので、そこまでにそろえる（大きな負の数であふれない）。
        let since_secs = since_secs.max(now_secs - RETENTION_DAYS * 24 * 60 * 60);
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let visible: HashSet<&SessionId> = state
            .sessions
            .iter()
            .map(|session| &session.id)
            .filter(|id| !hidden.contains(*id))
            .collect();
        let sessions: Vec<SessionId> = match &query.project {
            Some(project) => project_sessions(&state, project)
                .into_iter()
                .filter(|id| visible.contains(id))
                .collect(),
            None => visible.into_iter().cloned().collect(),
        };
        let filter = SpanFilter {
            sessions: Some(sessions),
            kind: query.kind,
            status: query.status,
            min_ms: query.min_ms.unwrap_or(0),
            since_ms: since_secs * 1000,
            now_ms: now_secs * 1000,
            limit: query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
        };
        let spans = inner.store.find_spans(&filter)?;
        Ok(TraceList {
            spans,
            llm_cost_micro_usd: None,
        })
    }
}
