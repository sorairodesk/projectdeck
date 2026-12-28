//! 実行の記録（`trace_spans`、#160）の LLM の呼び出しの金額の目安（#98）。
//!
//! 利用枠の金額（#526）と同じ単価表（組み込みの表に `claude-prices.json` を重ねたもの）を使う。記録には
//! 金額を保存せず、読むたびに計算する（単価表を直せば、前の記録の金額も変わる）。
//!
//! # 目安のずれ
//!
//! サブエージェントの分は、普段は実際の額よりかなり低く出る（そのサブエージェントを呼んだターンの合計も、
//! その分だけ低い）。CLI の出力（stream-json）に、次の分が出ないため（2.1.358 で、偽の API につないで
//! 確かめた。直すのは #825）。
//!
//! - 出力のほとんど。`assistant` の行の `output_tokens` は応答の始まりの値で、終わりの値は `stream_event` の
//!   `message_delta` にだけ来るが、サブエージェントには `stream_event` が出ない。
//! - ツールを呼ばない応答（最後の報告など）。行が出ないので、呼び出しそのものが記録になく、「単価の
//!   分からない呼び出し」にも数えられない。
//!
//! 本体の分は、`message_delta` の終わりの値を記録するので、出力も入る。ただし、次の分は低く出る。
//!
//! - まだ終わっていない呼び出し。終わりの値を保存するのは呼び出しを閉じるときなので、その応答の
//!   ツールの結果（ツールを呼ばない応答ではターンの終わり）が届くまでは始まりの値。その前にサービスが
//!   止まると、始まりの値のまま残る。
//! - 途中で切れた応答。`message_delta` が届かなければ始まりの値のままで、`assistant` の行が出る前に
//!   切れれば、呼び出しそのものが記録にない。
//! - 会話の圧縮。要約を作る呼び出しは、どの行にも出ない（2.1.358 で `/compact` を偽の API につないで
//!   確かめた）。
//! - #825 の前に保存した記録。始まりの値のまま。
//!
//! ターンの記録は `result` の行のトークン数を持つが、本体の分だけで、モデルごとにも分かれていないので、
//! 金額には使わない。
//!
//! 入力のトークン数（[`deck_api::SpanTokens::input`]）は、普通の入力とキャッシュに書いた分の合計で、
//! 分けられない。Claude Code の入力はほとんどがキャッシュへの書き込みなので、全部を5分の書き込み（普通の
//! 入力の 1.25 倍）として数える。ずれは次のとおり。
//!
//! - 低く出る：1時間のキャッシュに書いた分（本当は普通の入力の 2 倍）、高速モードの応答（記録に
//!   ないので、通常の単価で数える）。
//! - 高く出る：入力のうち、キャッシュに書かなかった普通の入力の分（最大で 1.25 倍）。

use std::collections::BTreeMap;

use deck_api::{SpanKind, SpanTokens, TraceSpan};

use crate::host_status::HostMonitor;
use crate::host_status::claude_prices::{Billable, PriceTable};

impl HostMonitor {
    /// LLM の呼び出しごとの金額の目安（スパンの ID から、100万分の1ドル）。`monitor` がないか、利用枠を
    /// 数えない設定なら、組み込みの単価表を使う。単価かトークン数の分からない呼び出しは入れない。
    pub(crate) fn llm_costs(
        monitor: Option<&HostMonitor>,
        spans: &[TraceSpan],
    ) -> BTreeMap<String, i64> {
        match monitor.and_then(|monitor| monitor.claude_usage.as_ref()) {
            Some(reader) => costs(&reader.prices, spans),
            None => costs(&PriceTable::default(), spans),
        }
    }
}

fn costs(prices: &PriceTable, spans: &[TraceSpan]) -> BTreeMap<String, i64> {
    spans
        .iter()
        .filter(|span| span.kind == SpanKind::Llm)
        .filter_map(|span| {
            let nano = cost_nano(prices, &span.name, span.tokens.as_ref()?)?;
            Some((span.span_id.clone(), nano.saturating_add(500) / 1000))
        })
        .collect()
}

/// 呼び出し1つの金額（10億分の1ドル）。単価が分からなければ `None`。
fn cost_nano(prices: &PriceTable, model: &str, tokens: &SpanTokens) -> Option<i64> {
    // API が応答する前に失敗した呼び出しなど。モデルが分からなくても 0。
    if *tokens == SpanTokens::default() {
        return Some(0);
    }
    let usage = Billable {
        input: 0,
        output: i64::from(tokens.output),
        cache_write_1h: 0,
        cache_write: i64::from(tokens.input),
        cache_read: i64::from(tokens.cache_read),
        fast: false,
    };
    prices.cost_nano_usd(model, &usage)
}

#[cfg(test)]
mod tests {
    use deck_api::{SessionId, SpanStatus, Timestamp};

    use super::*;
    use crate::host_status::{ClaudePrice, HostProbe, HostSample};

    struct NoProbe;

    impl HostProbe for NoProbe {
        fn sample(&mut self, _fresh_cpu: bool) -> HostSample {
            HostSample::default()
        }
    }

    fn span(id: &str, kind: SpanKind, name: &str, tokens: Option<SpanTokens>) -> TraceSpan {
        TraceSpan {
            session: SessionId("s".into()),
            span_id: id.into(),
            parent_id: None,
            turn_id: None,
            kind,
            name: name.into(),
            status: SpanStatus::Ok,
            started_at: Timestamp::from_unix_secs(1_764_581_400).unwrap(),
            started_ms: 1_764_581_400_000,
            duration_ms: Some(1),
            tokens,
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    fn tokens(input: u32, output: u32, cache_read: u32) -> Option<SpanTokens> {
        Some(SpanTokens {
            input,
            output,
            cache_read,
        })
    }

    #[test]
    fn prices_only_the_llm_calls_whose_model_and_tokens_are_known() {
        let spans = [
            // ターンのトークンは中の呼び出しの合計なので、金額にしない。
            span("turn", SpanKind::Turn, "turn", tokens(9, 9, 9)),
            // Opus 5.5：入力 1万を5分の書き込み（$5）で $0.05、読み 10万（$0.2）で $0.02、
            // 出力 1000（$20）で $0.02。
            span(
                "llm:opus",
                SpanKind::Llm,
                "claude-opus-5-5",
                tokens(10_000, 1_000, 100_000),
            ),
            span(
                "llm:new",
                SpanKind::Llm,
                "claude-unknown-9",
                tokens(1, 1, 1),
            ),
            span("llm:none", SpanKind::Llm, "claude-opus-5-5", None),
            // API が応答する前に失敗した呼び出し（モデルの名前がない）。
            span("llm:failed", SpanKind::Llm, "llm", tokens(0, 0, 0)),
            span("toolu_1", SpanKind::Tool, "Bash", None),
        ];
        assert_eq!(
            HostMonitor::llm_costs(None, &spans),
            BTreeMap::from([("llm:failed".into(), 0), ("llm:opus".into(), 90_000)])
        );
    }

    #[test]
    fn the_configured_prices_apply_to_traces_too() {
        let price = ClaudePrice {
            input: 1_000,
            output: 2_000,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_read: None,
            fast: None,
        };
        let monitor = HostMonitor::new(Box::new(NoProbe), None)
            .with_claude_usage_roots(Vec::new())
            .with_claude_prices(vec![("claude-private-1".into(), price)]);
        let spans = [span(
            "llm:1",
            SpanKind::Llm,
            "claude-private-1",
            tokens(1_000, 1_000, 0),
        )];
        // 書き込みは入力の 1.25 倍：1000 × $1.25/M ＋ 1000 × $2/M。
        assert_eq!(
            HostMonitor::llm_costs(Some(&monitor), &spans),
            BTreeMap::from([("llm:1".into(), 3_250)])
        );
        assert!(HostMonitor::llm_costs(None, &spans).is_empty());
    }
}
