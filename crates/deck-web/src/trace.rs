//! 実行の記録（トレース、#160・#523）の表示。ブラウザなしで試験できる。
//!
//! セッションの画面では、ターンごとに木（ターンの下に LLM の呼び出しとツール、サブエージェントの
//! 呼び出しは呼んだツールの下）を組み、長さをターンの中の横棒の位置と幅で出す。Agent の画面では、
//! 遅い・失敗した・止まったままの呼び出しを長い順に並べる。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::{
    ProjectId, SessionId, SpanKind, SpanQuery, SpanStatus, SpanTokens, Timestamp, TraceSpan,
    percent_encode,
};

use crate::cards::clock;
use crate::route;
use crate::sort::SmallSort;

/// 木の深さの上限。これより深い呼び出しは、この深さで字下げをやめる（表示が横に流れないように）。
const MAX_DEPTH: usize = 6;

/// 横棒の幅の下限（%）。短い呼び出しも見えるようにする。
const MIN_WIDTH: f64 = 0.6;

/// 木の1行。
#[derive(Debug, Clone, PartialEq)]
pub struct TraceRow {
    /// スパンの ID。画面の部品の印に使う。
    pub key: String,
    /// 字下げの深さ（ターンが 0）。
    pub depth: usize,
    /// 「ターン」「LLM」「ツール」。
    pub kind: &'static str,
    /// モデルやツールの名前。
    pub name: String,
    /// 色を選ぶクラス。
    pub class: &'static str,
    pub status: &'static str,
    /// ターンの始まりから、この呼び出しが始まるまで（ターンの長さに対する %）。
    pub left: f64,
    /// この呼び出しの長さ（ターンの長さに対する %）。
    pub width: f64,
    /// 横棒のうち、権限の確認で待った分（横棒の幅に対する %）。
    pub wait: f64,
    /// 長さ（終わっていなければ今までの長さ）。
    pub duration: String,
    /// トークン、待った長さ、失敗の説明を「・」でつないだもの。
    pub detail: Option<String>,
    /// Claude Code 自身のトレースから分かった細かいこと（[`more_lines`]、#524）。届いていなければ空。
    pub more: Vec<String>,
}

/// ターン1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct TurnView {
    pub key: String,
    /// 「9:12 のターン・2分05秒・済」のような見出し。
    pub title: String,
    pub class: &'static str,
    pub rows: Vec<TraceRow>,
}

/// LLM の呼び出しの金額の目安（[`deck_api::TraceList::llm_cost_micro_usd`]）。前の版のサービスでは `None`。
pub type LlmCosts = BTreeMap<String, i64>;

/// 金額の目安の合計（#98）。分からない金額は足さず、数だけ覚える。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CostSum {
    micro_usd: i64,
    known: usize,
    unknown: usize,
}

impl CostSum {
    /// LLM の呼び出し1つを足す。`cost` が `None` なら、金額の分からない呼び出し。
    pub fn add(&mut self, cost: Option<i64>) {
        match cost {
            Some(cost) => {
                self.micro_usd = self.micro_usd.saturating_add(cost);
                self.known += 1;
            }
            None => self.unknown += 1,
        }
    }

    /// 「約$0.12」「約$0.12（一部不明）」「金額は不明」。呼び出しがなければ `None`。
    pub fn text(&self) -> Option<String> {
        let sum = || format!("約{}", crate::claude_usage::usd(self.micro_usd));
        match (self.known, self.unknown) {
            (0, 0) => None,
            (0, _) => Some("金額は不明".into()),
            (_, 0) => Some(sum()),
            _ => Some(format!("{}（一部不明）", sum())),
        }
    }
}

/// スパンを、新しいターンが上になるように、ターンごとの木にする。`now_ms` は終わっていない呼び出しの
/// 今までの長さを測るための今の時刻（UNIX 時刻のミリ秒）。`costs` があれば、ターンの中の LLM の呼び出し
/// （サブエージェントの分を含む）の金額の合計を見出しに出す。
pub fn turns(
    spans: &[TraceSpan],
    costs: Option<&LlmCosts>,
    now_ms: i64,
    now: Timestamp,
    offset: i64,
) -> Vec<TurnView> {
    let ids: HashSet<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&TraceSpan>> = HashMap::new();
    let mut roots = Vec::new();
    for span in spans {
        match span.parent_id.as_deref() {
            Some(parent) if parent != span.span_id && ids.contains(parent) => {
                children.entry(parent).or_default().push(span);
            }
            _ => roots.push(span),
        }
    }
    for list in children.values_mut() {
        list.small_sort_by_key(|s| s.started_ms);
    }
    roots.small_sort_by_key(|s| s.started_ms);
    roots
        .into_iter()
        .rev()
        .map(|root| turn_view(root, &children, costs, now_ms, now, offset))
        .collect()
}

fn turn_view(
    root: &TraceSpan,
    children: &HashMap<&str, Vec<&TraceSpan>>,
    costs: Option<&LlmCosts>,
    now_ms: i64,
    now: Timestamp,
    offset: i64,
) -> TurnView {
    // 木の中の呼び出しを、深さつきで上から順に集める（同じ ID がまた出てきても回らない）。
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((span, depth)) = stack.pop() {
        if !seen.insert(span.span_id.as_str()) {
            continue;
        }
        ordered.push((span, depth));
        if let Some(list) = children.get(span.span_id.as_str()) {
            for child in list.iter().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
    let mut cost = CostSum::default();
    if let Some(costs) = costs {
        for (span, _) in ordered.iter().filter(|(s, _)| s.kind == SpanKind::Llm) {
            cost.add(costs.get(&span.span_id).copied());
        }
    }
    let start = root.started_ms;
    let end = ordered
        .iter()
        .map(|(s, _)| end_ms(s, now_ms))
        .max()
        .unwrap_or(start);
    let total = (end - start).max(1) as f64;
    let rows = ordered
        .into_iter()
        .map(|(span, depth)| {
            let length = length_ms(span, now_ms);
            let left = ((span.started_ms - start) as f64 / total * 100.0).clamp(0.0, 100.0);
            let width = (length as f64 / total * 100.0)
                .max(MIN_WIDTH)
                .min(100.0 - left)
                .max(0.0);
            let wait = match span.waited_ms {
                Some(waited) if length > 0 => {
                    (f64::from(waited) / length as f64 * 100.0).clamp(0.0, 100.0)
                }
                _ => 0.0,
            };
            let (status, class) = status_label(span.status);
            TraceRow {
                key: span.span_id.clone(),
                depth: depth.min(MAX_DEPTH),
                kind: kind_label(span.kind),
                name: span.name.clone(),
                class,
                status,
                left,
                width,
                wait,
                duration: duration_text(length),
                detail: detail(span),
                more: more_lines(span),
            }
        })
        .collect();
    let (status, class) = status_label(root.status);
    let what = if root.kind == SpanKind::Turn {
        "のターン".to_owned()
    } else {
        // ターンの外で届いた呼び出し（Deck から送らずに始まったものなど）。
        format!("の{}（ターンの外）", kind_label(root.kind))
    };
    let mut title = format!(
        "{}{what}・{}・{status}",
        clock(root.started_at, now, offset),
        duration_text(length_ms(root, now_ms))
    );
    if let Some(tokens) = &root.tokens {
        title.push('・');
        title.push_str(&tokens_text(tokens));
    }
    if let Some(cost) = cost.text() {
        title.push('・');
        title.push_str(&cost);
    }
    TurnView {
        key: root.span_id.clone(),
        title,
        class,
        rows,
    }
}

/// 終わった時刻。終わっていなければ今。
fn end_ms(span: &TraceSpan, now_ms: i64) -> i64 {
    span.ended_ms().unwrap_or(now_ms).max(span.started_ms)
}

/// 長さ。終わっていなければ今までの長さ。
fn length_ms(span: &TraceSpan, now_ms: i64) -> i64 {
    end_ms(span, now_ms) - span.started_ms
}

pub fn kind_label(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Turn => "ターン",
        SpanKind::Llm => "LLM",
        SpanKind::Tool => "ツール",
    }
}

/// 状態の文字と、色を選ぶクラス。
pub fn status_label(status: SpanStatus) -> (&'static str, &'static str) {
    match status {
        SpanStatus::Running => ("実行中", "trace-running"),
        SpanStatus::Ok => ("済", "trace-ok"),
        SpanStatus::Error => ("失敗", "trace-error"),
        SpanStatus::Interrupted => ("打ち切り", "trace-interrupted"),
    }
}

/// 長さを読める形にする：`850ms`、`12.3秒`、`4分05秒`、`1時間02分`。
pub fn duration_text(ms: i64) -> String {
    let ms = ms.max(0);
    match ms {
        ms if ms < 1_000 => format!("{ms}ms"),
        ms if ms < 60_000 => format!("{:.1}秒", ms as f64 / 1_000.0),
        ms if ms < 3_600_000 => format!("{}分{:02}秒", ms / 60_000, ms / 1_000 % 60),
        ms => format!("{}時間{:02}分", ms / 3_600_000, ms / 60_000 % 60),
    }
}

fn tokens_text(tokens: &SpanTokens) -> String {
    let mut text = format!(
        "入力 {}・出力 {}",
        crate::agent_list::tokens(i64::from(tokens.input)),
        crate::agent_list::tokens(i64::from(tokens.output))
    );
    if tokens.cache_read > 0 {
        text.push_str(&format!(
            "・キャッシュ {}",
            crate::agent_list::tokens(i64::from(tokens.cache_read))
        ));
    }
    text
}

fn detail(span: &TraceSpan) -> Option<String> {
    // 実際に動いた長さが分かるときは、待った長さを内訳（[`more_lines`]）で出す。
    let split = span.detail.as_ref().is_some_and(|d| d.run_ms.is_some());
    let parts: Vec<String> = [
        span.tokens.as_ref().map(tokens_text),
        span.waited_ms
            .filter(|w| *w > 0 && !split)
            .map(|w| format!("権限の確認で待った {}", duration_text(i64::from(w)))),
        span.error.clone().filter(|e| !e.trim().is_empty()),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join("・"))
}

/// Claude Code 自身のトレースから分かった細かいこと（#524）を、行の下に出す文にする。
///
/// - LLM：最初の応答までの時間と、再試行の回数（要求を2回以上出したとき）。
/// - ツール：実際に動いた長さと、権限の確認の待ち、どちらでもない残りの内訳。
/// - どちらも：失敗の種類（読める言い方と、記録のままの名前）。
pub fn more_lines(span: &TraceSpan) -> Vec<String> {
    let Some(more) = &span.detail else {
        return Vec::new();
    };
    let mut first = Vec::new();
    if let Some(ttft) = more.ttft_ms {
        first.push(format!("最初の応答まで {}", duration_text(i64::from(ttft))));
    }
    if let Some(attempts) = more.attempts.filter(|a| *a > 1) {
        first.push(format!("再試行 {}回（要求 {attempts}回）", attempts - 1));
    }
    if let Some(run) = more.run_ms {
        let waited = span.waited_ms.unwrap_or(0);
        let mut split = format!("内訳：実際に動いた {}", duration_text(i64::from(run)));
        if waited > 0 {
            split.push_str(&format!(
                "・権限の確認で待った {}",
                duration_text(i64::from(waited))
            ));
        }
        // 呼び出しの長さのうち、動いた分と待った分のどちらでもない残り（受け渡しなど）。
        if let Some(length) = span.duration_ms {
            let rest = i64::from(length) - i64::from(run) - i64::from(waited);
            if rest >= REST_MIN_MS {
                split.push_str(&format!("・そのほか {}", duration_text(rest)));
            }
        }
        first.push(split);
    }
    let mut lines = Vec::new();
    if !first.is_empty() {
        lines.push(first.join("・"));
    }
    if let Some(class) = more.error_class.as_deref().filter(|c| !c.trim().is_empty()) {
        lines.push(match error_label(span.kind, class) {
            Some(label) => format!("失敗の種類：{label}（{class}）"),
            None => format!("失敗の種類：{class}"),
        });
    }
    lines
}

/// 内訳の「そのほか」を出す下限（ミリ秒）。これより短い差は測り方の揺れとして出さない。
const REST_MIN_MS: i64 = 500;

/// 失敗の種類の読める言い方。知らない種類は `None`（記録のままの名前だけを出す）。
fn error_label(kind: SpanKind, class: &str) -> Option<&'static str> {
    let label = match class {
        "server_overload" | "overloaded_error" => "API が混み合っていた",
        "rate_limit" | "rate_limit_error" => "API の回数の上限",
        "api_timeout" | "timeout" => "API の時間切れ",
        "connection_error" | "network_error" => "API につながらない",
        "authentication_error" | "permission_error" => "API の認証",
        "invalid_request_error" | "invalid_request" => "API への要求の誤り",
        "api_error" | "server_error" => "API の中の失敗",
        "ShellError" => "コマンドの失敗",
        "AbortError" | "aborted" => "途中で止めた",
        _ => return None,
    };
    // ツールの失敗に API の言い方は合わないので、ツールでは記録のままの名前にする。
    (kind != SpanKind::Tool || !label.starts_with("API")).then_some(label)
}

/// 呼び出しの一覧の絞り方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanFilter {
    /// 1分以上かかった（かかっている）もの。
    Slow,
    /// 失敗したもの。
    Failed,
    /// 10分以上終わっていないもの。
    Stuck,
}

impl SpanFilter {
    pub const ALL: [Self; 3] = [Self::Slow, Self::Failed, Self::Stuck];

    pub fn label(self) -> &'static str {
        match self {
            Self::Slow => "遅い（1分以上）",
            Self::Failed => "失敗した",
            Self::Stuck => "止まったまま（10分以上）",
        }
    }

    /// サービスへの問い合わせ。
    pub fn query(self, project: Option<ProjectId>) -> SpanQuery {
        let base = SpanQuery {
            project,
            ..SpanQuery::default()
        };
        match self {
            Self::Slow => SpanQuery {
                min_ms: Some(60_000),
                ..base
            },
            Self::Failed => SpanQuery {
                status: Some(SpanStatus::Error),
                ..base
            },
            Self::Stuck => SpanQuery {
                status: Some(SpanStatus::Running),
                min_ms: Some(600_000),
                ..base
            },
        }
    }
}

/// 問い合わせを URL の後ろに付ける形にする（先頭の `?` を含む。条件がなければ空）。
pub fn query_string(query: &SpanQuery) -> String {
    let parts: Vec<String> = [
        query
            .project
            .as_ref()
            .map(|p| format!("project={}", percent_encode(&p.0))),
        query.kind.map(|k| format!("kind={}", k.as_str())),
        query.status.map(|s| format!("status={}", s.as_str())),
        query.min_ms.map(|m| format!("min_ms={m}")),
        query.since.map(|s| format!("since={s}")),
        query.limit.map(|l| format!("limit={l}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// 呼び出しの一覧の1行。
#[derive(Debug, Clone, PartialEq)]
pub struct SpanRow {
    pub key: String,
    /// そのセッションの画面へ。
    pub href: String,
    /// 「ツール Bash」のような、何の呼び出しか。
    pub what: String,
    /// どのセッションの呼び出しか。
    pub session: String,
    pub class: &'static str,
    pub status: &'static str,
    pub duration: String,
    /// 「開始 9:12」と、失敗の説明。
    pub meta: String,
}

/// サービスが長い順に返した呼び出しを、その順のまま行にする。`session_name` はセッションの名前を引く。
pub fn span_rows(
    spans: &[TraceSpan],
    session_name: &dyn Fn(&SessionId) -> String,
    now_ms: i64,
    now: Timestamp,
    offset: i64,
) -> Vec<SpanRow> {
    spans
        .iter()
        .map(|span| {
            let (status, class) = status_label(span.status);
            let mut meta = format!("開始 {}", clock(span.started_at, now, offset));
            if let Some(error) = span.error.as_deref().filter(|e| !e.trim().is_empty()) {
                meta.push('・');
                meta.push_str(error);
            }
            SpanRow {
                key: format!("{}/{}", span.session.0, span.span_id),
                href: route::session_href(&span.session),
                what: format!("{} {}", kind_label(span.kind), span.name),
                session: session_name(&span.session),
                class,
                status,
                duration: duration_text(length_ms(span, now_ms)),
                meta,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use deck_api::{SpanDetail, TurnId};

    use super::*;

    const T0: i64 = 1_764_581_400_000;

    fn span(
        id: &str,
        parent: Option<&str>,
        kind: SpanKind,
        start: i64,
        length: Option<u32>,
    ) -> TraceSpan {
        TraceSpan {
            session: SessionId("s1".into()),
            span_id: id.into(),
            parent_id: parent.map(Into::into),
            turn_id: Some(TurnId("t".into())),
            kind,
            name: match kind {
                SpanKind::Turn => "turn".into(),
                SpanKind::Llm => "claude-opus".into(),
                SpanKind::Tool => "Bash".into(),
            },
            status: if length.is_some() {
                SpanStatus::Ok
            } else {
                SpanStatus::Running
            },
            started_at: Timestamp::from_unix_secs((T0 + start) / 1000).unwrap(),
            started_ms: T0 + start,
            duration_ms: length,
            tokens: None,
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    fn now() -> Timestamp {
        Timestamp::from_unix_secs(T0 / 1000 + 3600).unwrap()
    }

    #[test]
    fn builds_a_tree_per_turn_newest_first() {
        let mut tool = span("tool", Some("turn-1"), SpanKind::Tool, 2_000, Some(6_000));
        tool.waited_ms = Some(3_000);
        let spans = vec![
            span("turn-1", None, SpanKind::Turn, 0, Some(10_000)),
            span("llm:a", Some("turn-1"), SpanKind::Llm, 0, Some(2_000)),
            tool,
            // サブエージェントの呼び出しは、呼んだツールの下。
            span("llm:sub", Some("tool"), SpanKind::Llm, 3_000, Some(1_000)),
            span("llm:b", Some("turn-1"), SpanKind::Llm, 8_000, Some(2_000)),
            span("turn-2", None, SpanKind::Turn, 20_000, Some(1_000)),
        ];
        let shown = turns(&spans, None, T0 + 60_000, now(), 0);
        assert_eq!(
            shown.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(),
            ["turn-2", "turn-1"]
        );
        let rows = &shown[1].rows;
        assert_eq!(
            rows.iter()
                .map(|r| (r.key.as_str(), r.depth))
                .collect::<Vec<_>>(),
            [
                ("turn-1", 0),
                ("llm:a", 1),
                ("tool", 1),
                ("llm:sub", 2),
                ("llm:b", 1)
            ]
        );
        // 横棒はターンの長さに対する位置と幅。待った分は棒の幅に対して。
        let tool = &rows[2];
        assert_eq!((tool.left, tool.width, tool.wait), (20.0, 60.0, 50.0));
        assert_eq!(tool.detail.as_deref(), Some("権限の確認で待った 3.0秒"));
        assert_eq!(rows[0].width, 100.0);
        assert!(shown[1].title.ends_with("のターン・10.0秒・済"));
    }

    #[test]
    fn a_running_call_is_measured_until_now_and_shown_as_running() {
        let mut failed = span("llm:x", Some("turn"), SpanKind::Llm, 1_000, Some(500));
        failed.status = SpanStatus::Error;
        failed.error = Some("応答がエラーだった".into());
        failed.tokens = Some(SpanTokens {
            input: 1_500,
            output: 20,
            cache_read: 0,
        });
        let spans = vec![
            span("turn", None, SpanKind::Turn, 0, None),
            failed,
            span("tool", Some("turn"), SpanKind::Tool, 2_000, None),
        ];
        let shown = turns(&spans, None, T0 + 10_000, now(), 0);
        let rows = &shown[0].rows;
        assert_eq!(rows[0].status, "実行中");
        assert_eq!(rows[0].duration, "10.0秒");
        assert_eq!(rows[2].duration, "8.0秒");
        assert_eq!(rows[2].left + rows[2].width, 100.0);
        assert_eq!((rows[1].status, rows[1].class), ("失敗", "trace-error"));
        assert_eq!(
            rows[1].detail.as_deref(),
            Some("入力 1.5k・出力 20・応答がエラーだった")
        );
        // ごく短い呼び出しも、見える幅にする。
        assert_eq!(rows[1].width, 5.0);
    }

    #[test]
    fn orphans_and_loops_do_not_get_lost_or_hang() {
        let spans = vec![
            span(
                "tool:alone",
                Some("missing"),
                SpanKind::Tool,
                0,
                Some(1_000),
            ),
            span("self", Some("self"), SpanKind::Llm, 5_000, Some(1_000)),
        ];
        let shown = turns(&spans, None, T0 + 10_000, now(), 0);
        assert_eq!(shown.len(), 2);
        assert!(shown[1].title.contains("のツール（ターンの外）"));
        assert!(turns(&[], None, T0, now(), 0).is_empty());
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(850), "850ms");
        assert_eq!(duration_text(12_345), "12.3秒");
        assert_eq!(duration_text(245_000), "4分05秒");
        assert_eq!(duration_text(3_720_000), "1時間02分");
        assert_eq!(duration_text(-5), "0ms");
    }

    #[test]
    fn filters_become_queries() {
        let project = Some(ProjectId("p 1".into()));
        assert_eq!(
            query_string(&SpanFilter::Stuck.query(project.clone())),
            "?project=p%201&status=running&min_ms=600000"
        );
        assert_eq!(
            query_string(&SpanFilter::Failed.query(None)),
            "?status=error"
        );
        assert_eq!(query_string(&SpanFilter::Slow.query(None)), "?min_ms=60000");
        assert_eq!(query_string(&SpanQuery::default()), "");
    }

    #[test]
    fn rows_link_to_the_session_and_keep_the_service_order() {
        let mut slow = span("toolu_1", Some("turn"), SpanKind::Tool, 0, None);
        slow.error = Some("".into());
        let mut other = span("llm:a", Some("turn"), SpanKind::Llm, 0, Some(70_000));
        other.session = SessionId("s 2".into());
        other.status = SpanStatus::Error;
        other.error = Some("止められた".into());
        let rows = span_rows(
            &[slow, other],
            &|id| format!("会話 {}", id.0),
            T0 + 900_000,
            now(),
            0,
        );
        assert_eq!(rows[0].what, "ツール Bash");
        assert_eq!(rows[0].duration, "15分00秒");
        assert_eq!(rows[0].status, "実行中");
        assert!(!rows[0].meta.contains('・'));
        assert_eq!(rows[1].href, "#/sessions/s%202");
        assert_eq!(rows[1].session, "会話 s 2");
        assert!(rows[1].meta.ends_with("・止められた"));
    }

    #[test]
    fn calls_without_details_add_nothing() {
        let mut llm = span("l", None, SpanKind::Llm, 0, Some(1_000));
        assert!(more_lines(&llm).is_empty());
        llm.detail = Some(SpanDetail {
            attempts: Some(1),
            ..SpanDetail::default()
        });
        assert!(
            more_lines(&llm).is_empty(),
            "1回で済んだ要求は再試行として出さない"
        );
    }

    #[test]
    fn llm_calls_show_first_response_retries_and_the_failure() {
        let mut llm = span("l", None, SpanKind::Llm, 0, Some(40_000));
        llm.detail = Some(SpanDetail {
            ttft_ms: Some(1_250),
            attempts: Some(3),
            error_class: Some("server_overload".into()),
            ..SpanDetail::default()
        });
        assert_eq!(
            more_lines(&llm),
            [
                "最初の応答まで 1.2秒・再試行 2回（要求 3回）",
                "失敗の種類：API が混み合っていた（server_overload）",
            ]
        );
    }

    #[test]
    fn tools_split_the_wait_from_the_run() {
        let mut tool = span("b", None, SpanKind::Tool, 0, Some(9_000));
        tool.waited_ms = Some(5_000);
        tool.detail = Some(SpanDetail {
            run_ms: Some(1_200),
            error_class: Some("ShellError".into()),
            ..SpanDetail::default()
        });
        assert_eq!(
            more_lines(&tool),
            [
                "内訳：実際に動いた 1.2秒・権限の確認で待った 5.0秒・そのほか 2.8秒",
                "失敗の種類：コマンドの失敗（ShellError）",
            ]
        );
        // 内訳に出す待ちは、上の行に重ねて出さない。
        assert_eq!(detail(&tool), None);
        // 待ちがなく、残りが短ければ、動いた長さだけ。
        let mut quick = span("q", None, SpanKind::Tool, 0, Some(1_300));
        quick.detail = Some(SpanDetail {
            run_ms: Some(1_200),
            ..SpanDetail::default()
        });
        assert_eq!(more_lines(&quick), ["内訳：実際に動いた 1.2秒"]);
        // 終わっていない呼び出しは残りを出さない。
        let mut running = span("r", None, SpanKind::Tool, 0, None);
        running.waited_ms = Some(3_000);
        running.detail = quick.detail.clone();
        assert_eq!(
            more_lines(&running),
            ["内訳：実際に動いた 1.2秒・権限の確認で待った 3.0秒"]
        );
    }

    #[test]
    fn unknown_failures_and_api_words_on_tools_keep_the_recorded_name() {
        assert_eq!(error_label(SpanKind::Llm, "new_kind"), None);
        assert_eq!(error_label(SpanKind::Tool, "api_timeout"), None);
        assert_eq!(
            error_label(SpanKind::Tool, "AbortError"),
            Some("途中で止めた")
        );
        let mut tool = span("b", None, SpanKind::Tool, 0, Some(1_000));
        tool.detail = Some(SpanDetail {
            error_class: Some("EnoentError".into()),
            ..SpanDetail::default()
        });
        assert_eq!(more_lines(&tool), ["失敗の種類：EnoentError"]);
    }

    #[test]
    fn rows_carry_the_details() {
        let turn = span("t", None, SpanKind::Turn, 0, Some(5_000));
        let mut llm = span("l", Some("t"), SpanKind::Llm, 100, Some(2_000));
        llm.detail = Some(SpanDetail {
            ttft_ms: Some(800),
            ..SpanDetail::default()
        });
        let turns = turns(&[turn, llm], None, T0 + 10_000, now(), 0);
        let rows = &turns[0].rows;
        assert!(rows[0].more.is_empty());
        assert_eq!(rows[1].more, ["最初の応答まで 800ms"]);
    }

    #[test]
    fn a_turn_adds_up_the_costs_of_its_calls_and_subagents() {
        let spans = vec![
            span("turn-1", None, SpanKind::Turn, 0, Some(9_000)),
            span("llm:a", Some("turn-1"), SpanKind::Llm, 0, Some(1_000)),
            span("tool", Some("turn-1"), SpanKind::Tool, 1_000, Some(5_000)),
            span("llm:sub", Some("tool"), SpanKind::Llm, 2_000, Some(1_000)),
            // 次のターンは、金額の分かる呼び出しと分からない呼び出しが混ざる。
            span("turn-2", None, SpanKind::Turn, 10_000, Some(9_000)),
            span("llm:b", Some("turn-2"), SpanKind::Llm, 10_000, Some(1_000)),
            span("llm:c", Some("turn-2"), SpanKind::Llm, 12_000, Some(1_000)),
            // 金額の分からない呼び出しだけのターンと、呼び出しのないターン。
            span("turn-3", None, SpanKind::Turn, 20_000, Some(9_000)),
            span("llm:d", Some("turn-3"), SpanKind::Llm, 20_000, Some(1_000)),
            span("turn-4", None, SpanKind::Turn, 30_000, Some(9_000)),
        ];
        let costs = LlmCosts::from([
            ("llm:a".into(), 1_000_000),
            ("llm:sub".into(), 250_000),
            ("llm:b".into(), 30_000),
        ]);
        let titles = |costs| -> Vec<String> {
            turns(&spans, costs, T0 + 60_000, now(), 0)
                .into_iter()
                .rev()
                .map(|turn| turn.title)
                .collect()
        };
        let shown = titles(Some(&costs));
        assert!(shown[0].ends_with("・済・約$1.25"), "{}", shown[0]);
        assert!(
            shown[1].ends_with("・済・約$0.03（一部不明）"),
            "{}",
            shown[1]
        );
        assert!(shown[2].ends_with("・済・金額は不明"), "{}", shown[2]);
        assert!(shown[3].ends_with("・済"), "{}", shown[3]);
        // 金額の欄のない前の版の応答では、金額について何も書かない。
        for title in titles(None) {
            assert!(title.ends_with("・済"), "{title}");
        }
    }
}
