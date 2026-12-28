//! エージェントの実行の記録（トレース、#160）。
//!
//! Deck が起動したセッションの1ターンを1つのトレースにし、その中の LLM の呼び出しとツールの実行を
//! 子のスパンとして持つ。どの呼び出しが遅いか・失敗したかを、あとから並べて見るために使う。
//!
//! ```text
//! turn（ターン。利用者の発言から結果まで）
//! ├── llm（LLM の呼び出し1回。応答の ID ごと）
//! └── tool（ツールの実行1回。権限の確認で待った時間を含む）
//!     └── （サブエージェントのツールなら）その中の llm / tool
//! ```
//!
//! 名前と階層は Claude Code のトレース（`claude_code.interaction` / `llm_request` / `tool`）と
//! OpenTelemetry の GenAI の決まり（`invoke_agent` / `chat` / `execute_tool`）に合わせてあり、
//! 外の道具へ書き出すときは [`SpanKind::otel_operation`] で読み替える。
//!
//! 今は Web 版だけが使うので、型は Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に
//! 入れない。パスは [`trace_paths`] に置く。Swift のアプリで使うときに、typeshare と `Route` に移す。

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ProjectId, SessionId, Timestamp, TurnId};

/// スパンの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    /// ターン全体。トレースの根。
    Turn,
    /// LLM の呼び出し1回。
    Llm,
    /// ツールの実行1回。
    Tool,
}

impl SpanKind {
    /// 保存と問い合わせに使う名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Llm => "llm",
            Self::Tool => "tool",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "turn" => Some(Self::Turn),
            "llm" => Some(Self::Llm),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }

    /// OpenTelemetry の GenAI の決まりの `gen_ai.operation.name`。
    pub fn otel_operation(self) -> &'static str {
        match self {
            Self::Turn => "invoke_agent",
            Self::Llm => "chat",
            Self::Tool => "execute_tool",
        }
    }
}

/// スパンの今の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpanStatus {
    /// まだ終わっていない。
    Running,
    Ok,
    Error,
    /// 利用者が止めたか、プロセスが終わって打ち切った。
    Interrupted,
}

impl SpanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "running" => Some(Self::Running),
            "ok" => Some(Self::Ok),
            "error" => Some(Self::Error),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// LLM の呼び出しかターンのトークン。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpanTokens {
    /// 入力（キャッシュに書いた分を含み、読んだ分は含まない）。
    pub input: u32,
    pub output: u32,
    pub cache_read: u32,
}

/// スパン1つ。始まったときに `running` で記録し、終わったときに同じ `span_id` で書き換える。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TraceSpan {
    pub session: SessionId,
    /// セッションの中で一意。ターンはターンの ID、LLM の呼び出しは `llm:` と応答の ID、
    /// ツールはツールの呼び出しの ID。
    pub span_id: String,
    /// 親のスパン。ターンと、ターンの外で届いた呼び出しにはない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// 属するターン。Deck から送らずに始まったターンでは分からない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    pub kind: SpanKind,
    /// ターンは `turn`、LLM の呼び出しはモデル、ツールはツールの名前。
    pub name: String,
    pub status: SpanStatus,
    pub started_at: Timestamp,
    /// 始まった時刻（UNIX 時刻のミリ秒）。並べ替えと長さの計算に使う。
    pub started_ms: i64,
    /// 終わっていれば、その長さ（ミリ秒）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u32>,
    /// LLM の呼び出しとターンのトークン。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SpanTokens>,
    /// ツールの実行のうち、権限の確認で利用者の答えを待った長さ（ミリ秒）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waited_ms: Option<u32>,
    /// 失敗の短い説明（ターンの終わり方など）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Claude Code 自身のトレース（OpenTelemetry）から分かった細かいこと（#524）。届いていなければない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<SpanDetail>,
}

/// Claude Code 自身のトレースから分かった、1つの呼び出しの細かいこと（#524）。
///
/// Claude Code がお試し版のトレース（`claude_code.llm_request`・`claude_code.tool` など）を Deck へ
/// 送ったときだけある。権限の確認で待った長さは、届けば [`TraceSpan::waited_ms`] をこちらの値にする。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpanDetail {
    /// LLM の呼び出しで、要求を出してから最初の応答が届くまで（ミリ秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u32>,
    /// LLM の呼び出しで、再試行を含めて要求を出した回数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    /// 失敗の種類（`server_overload`・`api_timeout`・`ShellError` など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    /// ツールが実際に動いた長さ（権限の確認の待ちを除く、ミリ秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u32>,
}

impl TraceSpan {
    /// 終わった時刻（UNIX 時刻のミリ秒）。終わっていなければ `None`。
    pub fn ended_ms(&self) -> Option<i64> {
        self.duration_ms
            .map(|duration| self.started_ms + i64::from(duration))
    }
}

/// セッションのトレース。スパンを始まった順に並べる（木は `parent_id` で組む）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TraceList {
    pub spans: Vec<TraceSpan>,
    /// LLM の呼び出しごとの金額の目安（スパンの ID から、100万分の1ドル、#98）。読むときに、記録の
    /// モデルとトークン数を API の単価に直した額で、サブスクリプションで払う額ではない。
    ///
    /// 単価の分からないモデルの呼び出しは入らない（0 ではない）。欄そのものがなければ、金額を計算して
    /// いない：前の版のサービスか、セッションをまたぐ [`trace_paths::SPANS`]（スパンの ID はセッションの
    /// 中でだけ一意なので、入れない）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_cost_micro_usd: Option<BTreeMap<String, i64>>,
}

/// [`trace_paths::session`] の問い合わせ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionTraceQuery {
    /// このターンだけ。ないときは新しいターンから `turns` 個。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnId>,
    /// 返すターンの数（既定 20、上限 100）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u32>,
}

/// [`trace_paths::SPANS`] の問い合わせ。遅い呼び出しや失敗した呼び出しを、企画をまたいで探す。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpanQuery {
    /// この企画のセッションだけ。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// この種類だけ（`turn`・`llm`・`tool`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SpanKind>,
    /// この状態だけ。`running` なら、今も終わっていないもの。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<SpanStatus>,
    /// この長さ（ミリ秒）以上のものだけ。終わっていないものは、今までの長さで比べる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ms: Option<u32>,
    /// この時刻（UNIX 時刻の秒）以降に始まったものだけ。ないときは直近の7日。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    /// 返す数（既定 50、上限 500）。長い順に返す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// トレースの API のパス。
///
/// - `GET` [`trace_paths::session`]（[`SessionTraceQuery`]）→ [`TraceList`]。セッションのトレース。
/// - `GET` [`trace_paths::SPANS`]（[`SpanQuery`]）→ [`TraceList`]。条件に合うスパンを長い順に。
pub mod trace_paths {
    use super::SessionId;
    use crate::percent_encode;

    /// サービスの router に書くひな形。
    pub const SESSION_TEMPLATE: &str = "/v2/sessions/{session}/traces";
    pub const SPANS: &str = "/v2/trace-spans";

    pub fn session(id: &SessionId) -> String {
        format!("/v2/sessions/{}/traces", percent_encode(&id.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_statuses_round_trip_through_their_names() {
        for kind in [SpanKind::Turn, SpanKind::Llm, SpanKind::Tool] {
            assert_eq!(SpanKind::parse(kind.as_str()), Some(kind));
        }
        for status in [
            SpanStatus::Running,
            SpanStatus::Ok,
            SpanStatus::Error,
            SpanStatus::Interrupted,
        ] {
            assert_eq!(SpanStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(SpanKind::Tool.otel_operation(), "execute_tool");
    }

    /// Web 版だけが使う型なので、見本（fixtures）と Swift の型は作らない。JSON の形はここで確かめる。
    #[test]
    fn a_span_and_a_query_keep_their_shape_in_json() {
        let span = TraceSpan {
            session: SessionId("s1".into()),
            span_id: "toolu_01".into(),
            parent_id: Some("turn-1".into()),
            turn_id: Some(TurnId("turn-1".into())),
            kind: SpanKind::Tool,
            name: "Bash".into(),
            status: SpanStatus::Error,
            started_at: Timestamp::from_unix_secs(1_764_581_400).unwrap(),
            started_ms: 1_764_581_400_250,
            duration_ms: Some(6_300),
            tokens: None,
            waited_ms: Some(5_100),
            error: Some("ツールが失敗を返した".into()),
            detail: Some(SpanDetail {
                run_ms: Some(1_200),
                error_class: Some("ShellError".into()),
                ..SpanDetail::default()
            }),
        };
        let value = serde_json::to_value(&span).unwrap();
        assert_eq!(value["kind"], "tool");
        assert_eq!(value["status"], "error");
        assert_eq!(value["waited_ms"], 5_100);
        assert!(value.get("tokens").is_none());
        assert_eq!(value["detail"]["run_ms"], 1_200);
        assert!(value["detail"].get("ttft_ms").is_none());
        assert_eq!(serde_json::from_value::<TraceSpan>(value).unwrap(), span);

        let query: SpanQuery =
            serde_json::from_str(r#"{"kind":"tool","status":"running","min_ms":600000}"#).unwrap();
        assert_eq!(query.kind, Some(SpanKind::Tool));
        assert_eq!(query.status, Some(SpanStatus::Running));
        assert_eq!(query.project, None);
    }

    /// 金額の欄は省ける。前の版の応答（欄なし）も読め、ないときは書き出さない。
    #[test]
    fn a_trace_list_without_costs_still_reads() {
        let old: TraceList = serde_json::from_str(r#"{"spans":[]}"#).unwrap();
        assert_eq!(old, TraceList::default());
        assert_eq!(old.llm_cost_micro_usd, None);
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"spans":[]}"#);

        let list = TraceList {
            spans: Vec::new(),
            llm_cost_micro_usd: Some(BTreeMap::from([("llm:msg_1".into(), 90_000)])),
        };
        let value = serde_json::to_value(&list).unwrap();
        assert_eq!(value["llm_cost_micro_usd"]["llm:msg_1"], 90_000);
        assert_eq!(serde_json::from_value::<TraceList>(value).unwrap(), list);
    }
}
