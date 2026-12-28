//! セッションの中のサブエージェントの木（#98 の最初の段）。ブラウザなしで試験できる。
//!
//! 実行の記録（#160・#524）では、サブエージェントの中の LLM の呼び出しとツールは、そのサブエージェントを
//! 呼んだツール（`Task`・`Agent`）のスパンの子になっている。ここでは、子を持つツールのスパンを
//! サブエージェントとみなし、本体を根にした親子の木を組む。それぞれのエージェントについて、
//! そのエージェント自身の呼び出し（中のサブエージェントの分は除く）を数える。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::{ContentBlock, ConversationMessage, SpanKind, SpanStatus, SpanTokens, TraceSpan};

use crate::agent_list;
use crate::sort::SmallSort;
use crate::trace::{CostSum, LlmCosts, duration_text, status_label};

/// 字下げの深さの上限。
const MAX_DEPTH: usize = 6;

/// 道具の内訳に名前を出す数。残りは「ほか N 回」にまとめる。
const TOOLS_SHOWN: usize = 4;

/// サブエージェントの説明の長さの上限（文字）。
const LABEL_CHARS: usize = 60;

/// 木の1行（エージェント1つ）。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentNode {
    /// 本体は `main`、サブエージェントは呼んだツールのスパンの ID。
    pub key: String,
    /// 字下げの深さ（本体が 0）。
    pub depth: usize,
    /// 「本体」、またはサブエージェントの種類と説明。
    pub label: String,
    /// 長さと状態（本体にはない）。
    pub state: Option<AgentState>,
    /// 「LLM 3回・入力 1.2k / 出力 340・約$0.12」のような、このエージェント自身の呼び出しのまとめ。
    pub usage: String,
    /// 「Bash 4・Read 2・ほか 3回」のような、このエージェント自身の道具の内訳。
    pub tools: Option<String>,
}

/// サブエージェントの長さと状態。
#[derive(Debug, Clone, PartialEq)]
pub struct AgentState {
    pub duration: String,
    pub status: &'static str,
    /// 色を選ぶクラス（[`status_label`] と同じ）。
    pub class: &'static str,
}

/// スパンからサブエージェントの木を組み、上から順の行にする。サブエージェントが1つもなければ空。
/// `labels` は呼んだツールの ID からその説明（[`labels`] で作る）。`now_ms` は終わっていない
/// サブエージェントの今までの長さを測るための今の時刻（UNIX 時刻のミリ秒）。`costs` があれば、それぞれの
/// エージェント自身の LLM の呼び出しの金額の合計も出す。
pub fn tree(
    spans: &[TraceSpan],
    costs: Option<&LlmCosts>,
    labels: &HashMap<String, String>,
    now_ms: i64,
) -> Vec<AgentNode> {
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
    let is_agent = |span: &TraceSpan| {
        span.kind == SpanKind::Tool && children.contains_key(span.span_id.as_str())
    };
    if !spans.iter().any(is_agent) {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    // 本体：根から、サブエージェントの中には入らずにたどる。
    let main = own_calls(&roots, &children, costs, &is_agent, &mut seen);
    let turns = roots.iter().filter(|s| s.kind == SpanKind::Turn).count();
    let mut usage = main.usage();
    if turns > 0 {
        usage = format!("ターン {turns}・{usage}");
    }
    rows.push(AgentNode {
        key: "main".into(),
        depth: 0,
        label: "本体".into(),
        state: None,
        usage,
        tools: main.tools(),
    });
    let mut stack: Vec<(&TraceSpan, usize)> =
        main.agents.iter().rev().map(|span| (*span, 1)).collect();
    while let Some((agent, depth)) = stack.pop() {
        let inner = children
            .get(agent.span_id.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let calls = own_calls(inner, &children, costs, &is_agent, &mut seen);
        let (status, class) = status_label(agent.status);
        rows.push(AgentNode {
            key: agent.span_id.clone(),
            depth: depth.min(MAX_DEPTH),
            label: labels
                .get(&agent.span_id)
                .cloned()
                .unwrap_or_else(|| format!("サブエージェント（{}）", agent.name)),
            state: Some(AgentState {
                duration: duration_text(length_ms(agent, now_ms)),
                status,
                class,
            }),
            usage: calls.usage(),
            tools: calls.tools(),
        });
        for child in calls.agents.iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    rows
}

/// 1つのエージェント自身の呼び出し。
#[derive(Default)]
struct Calls<'a> {
    llm: usize,
    tokens: SpanTokens,
    /// 金額の目安。金額の届かない前の版のサービスでは、何も足さない。
    cost: CostSum,
    tools: BTreeMap<String, usize>,
    /// この中で呼んだサブエージェント（始まった順）。
    agents: Vec<&'a TraceSpan>,
}

impl Calls<'_> {
    fn usage(&self) -> String {
        if self.llm == 0 {
            return "LLM の呼び出しなし".into();
        }
        let mut text = format!(
            "LLM {}回・入力 {} / 出力 {}",
            self.llm,
            agent_list::tokens(i64::from(self.tokens.input)),
            agent_list::tokens(i64::from(self.tokens.output))
        );
        if self.tokens.cache_read > 0 {
            text.push_str(&format!(
                "・キャッシュ {}",
                agent_list::tokens(i64::from(self.tokens.cache_read))
            ));
        }
        if let Some(cost) = self.cost.text() {
            text.push('・');
            text.push_str(&cost);
        }
        text
    }

    fn tools(&self) -> Option<String> {
        if self.tools.is_empty() {
            return None;
        }
        let mut counts: Vec<(&String, &usize)> = self.tools.iter().collect();
        counts.small_sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let mut parts: Vec<String> = counts
            .iter()
            .take(TOOLS_SHOWN)
            .map(|(name, count)| format!("{name} {count}"))
            .collect();
        let rest: usize = counts
            .iter()
            .skip(TOOLS_SHOWN)
            .map(|(_, count)| **count)
            .sum();
        if rest > 0 {
            parts.push(format!("ほか {rest}回"));
        }
        Some(parts.join("・"))
    }
}

/// `start` から下をたどり、サブエージェントの中には入らずに呼び出しを数える。サブエージェントを呼んだ
/// ツールそのものは、呼んだ側の道具として数える。
fn own_calls<'a>(
    start: &[&'a TraceSpan],
    children: &HashMap<&str, Vec<&'a TraceSpan>>,
    costs: Option<&LlmCosts>,
    is_agent: &dyn Fn(&TraceSpan) -> bool,
    seen: &mut HashSet<&'a str>,
) -> Calls<'a> {
    let mut calls = Calls::default();
    let mut stack: Vec<&TraceSpan> = start.iter().rev().copied().collect();
    while let Some(span) = stack.pop() {
        if !seen.insert(span.span_id.as_str()) {
            continue;
        }
        match span.kind {
            SpanKind::Turn => {}
            SpanKind::Llm => {
                calls.llm += 1;
                if let Some(costs) = costs {
                    calls.cost.add(costs.get(&span.span_id).copied());
                }
                if let Some(tokens) = &span.tokens {
                    calls.tokens.input += tokens.input;
                    calls.tokens.output += tokens.output;
                    calls.tokens.cache_read += tokens.cache_read;
                }
            }
            SpanKind::Tool => {
                *calls.tools.entry(span.name.clone()).or_default() += 1;
            }
        }
        if is_agent(span) {
            calls.agents.push(span);
            continue;
        }
        if let Some(list) = children.get(span.span_id.as_str()) {
            stack.extend(list.iter().rev().copied());
        }
    }
    calls.agents.small_sort_by_key(|s| s.started_ms);
    calls
}

fn length_ms(span: &TraceSpan, now_ms: i64) -> i64 {
    match span.duration_ms {
        Some(duration) => i64::from(duration),
        None if span.status == SpanStatus::Running => (now_ms - span.started_ms).max(0),
        None => 0,
    }
}

/// 会話に残っている `Task`・`Agent` の呼び出しから、呼んだツールの ID ごとの説明を作る。
/// 「{種類}：{説明}」（どちらかしかなければそれだけ）。読み込んでいない古い発言の分はない。
pub fn labels<'a>(
    messages: impl IntoIterator<Item = &'a ConversationMessage>,
) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    for message in messages {
        for block in &message.blocks {
            if let ContentBlock::ToolUse(tool) = block
                && matches!(tool.name.as_str(), "Task" | "Agent")
                && let Some(label) = agent_label(&tool.input_preview)
            {
                labels.insert(tool.tool_use_id.clone(), label);
            }
        }
    }
    labels
}

/// サブエージェントを呼んだツールの入力（JSON）から、「{種類}：{説明}」を作る。
pub fn agent_label(input: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(input).ok()?;
    let text = |key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| shorten(text, LABEL_CHARS))
    };
    match (text("subagent_type"), text("description")) {
        (Some(kind), Some(description)) => Some(format!("{kind}：{description}")),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

fn shorten(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= max && line.len() == text.len() {
        return line.to_string();
    }
    let mut short: String = line.chars().take(max).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use deck_api::{SessionId, Timestamp, TurnId};

    use super::*;

    const T0: i64 = 1_765_000_000_000;

    fn span(id: &str, parent: Option<&str>, kind: SpanKind, name: &str, start: i64) -> TraceSpan {
        TraceSpan {
            session: SessionId("s1".into()),
            span_id: id.into(),
            parent_id: parent.map(Into::into),
            turn_id: Some(TurnId("t".into())),
            kind,
            name: name.into(),
            status: SpanStatus::Ok,
            started_at: Timestamp::from_unix_secs((T0 + start) / 1000).unwrap(),
            started_ms: T0 + start,
            duration_ms: Some(1000),
            tokens: (kind == SpanKind::Llm).then_some(SpanTokens {
                input: 1000,
                output: 200,
                cache_read: 0,
            }),
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    fn sample() -> Vec<TraceSpan> {
        vec![
            span("turn", None, SpanKind::Turn, "turn", 0),
            span("llm:1", Some("turn"), SpanKind::Llm, "opus", 10),
            span("toolu_a", Some("turn"), SpanKind::Tool, "Task", 20),
            span("llm:a1", Some("toolu_a"), SpanKind::Llm, "sonnet", 30),
            span("toolu_a_bash", Some("toolu_a"), SpanKind::Tool, "Bash", 40),
            span("toolu_a_read", Some("toolu_a"), SpanKind::Tool, "Read", 45),
            span("toolu_a_bash2", Some("toolu_a"), SpanKind::Tool, "Bash", 46),
            span("toolu_b", Some("toolu_a"), SpanKind::Tool, "Agent", 50),
            span("llm:b1", Some("toolu_b"), SpanKind::Llm, "haiku", 60),
            span("toolu_c", Some("turn"), SpanKind::Tool, "Task", 70),
            span("llm:c1", Some("toolu_c"), SpanKind::Llm, "sonnet", 80),
            span("toolu_main_bash", Some("turn"), SpanKind::Tool, "Bash", 90),
        ]
    }

    #[test]
    fn nothing_when_no_tool_has_children() {
        let spans = vec![
            span("turn", None, SpanKind::Turn, "turn", 0),
            span("llm:1", Some("turn"), SpanKind::Llm, "opus", 10),
            span("toolu_1", Some("turn"), SpanKind::Tool, "Bash", 20),
        ];
        assert!(tree(&spans, None, &HashMap::new(), T0).is_empty());
    }

    #[test]
    fn subagents_nest_under_the_agent_that_called_them() {
        let labels = HashMap::from([("toolu_a".to_string(), "Explore：設定を探す".to_string())]);
        let rows = tree(&sample(), None, &labels, T0);
        let shape: Vec<(&str, usize)> = rows.iter().map(|r| (r.key.as_str(), r.depth)).collect();
        assert_eq!(
            shape,
            [("main", 0), ("toolu_a", 1), ("toolu_b", 2), ("toolu_c", 1)]
        );
        assert_eq!(rows[0].label, "本体");
        assert!(rows[0].state.is_none());
        assert_eq!(rows[1].label, "Explore：設定を探す");
        assert_eq!(rows[2].label, "サブエージェント（Agent）");
        assert_eq!(rows[1].state.as_ref().unwrap().duration, "1.0秒");
    }

    #[test]
    fn each_agent_counts_only_its_own_calls() {
        let rows = tree(&sample(), None, &HashMap::new(), T0);
        // 本体：LLM 1回、道具は Task 2回と Bash 1回（サブエージェントの中の Bash は数えない）。
        assert_eq!(rows[0].usage, "ターン 1・LLM 1回・入力 1.0k / 出力 200");
        assert_eq!(rows[0].tools.as_deref(), Some("Task 2・Bash 1"));
        // サブエージェント a：中の Agent（b）は a の道具、b の LLM は数えない。
        assert_eq!(rows[1].usage, "LLM 1回・入力 1.0k / 出力 200");
        assert_eq!(rows[1].tools.as_deref(), Some("Bash 2・Agent 1・Read 1"));
        assert_eq!(rows[2].tools, None);
    }

    #[test]
    fn each_agent_adds_up_its_own_costs_and_says_when_some_are_unknown() {
        let mut spans = sample();
        spans.push(span("llm:a2", Some("toolu_a"), SpanKind::Llm, "sonnet", 55));
        spans.push(span("llm:c2", Some("toolu_c"), SpanKind::Llm, "new", 85));
        // 本体 1、a は 2回とも、c は 2回のうち 1回だけ金額が分かる。b は分からない。
        let costs = LlmCosts::from([
            ("llm:1".into(), 500_000),
            ("llm:a1".into(), 120_000),
            ("llm:a2".into(), 30_000),
            ("llm:c1".into(), 70_000),
        ]);
        let rows = tree(&spans, Some(&costs), &HashMap::new(), T0);
        let usage: Vec<&str> = rows.iter().map(|r| r.usage.as_str()).collect();
        assert_eq!(
            usage,
            [
                "ターン 1・LLM 1回・入力 1.0k / 出力 200・約$0.50",
                "LLM 2回・入力 2.0k / 出力 400・約$0.15",
                "LLM 1回・入力 1.0k / 出力 200・金額は不明",
                "LLM 2回・入力 2.0k / 出力 400・約$0.07（一部不明）",
            ]
        );
    }

    #[test]
    fn a_running_subagent_measures_until_now() {
        let mut spans = sample();
        let a = spans.iter_mut().find(|s| s.span_id == "toolu_c").unwrap();
        a.status = SpanStatus::Running;
        a.duration_ms = None;
        let rows = tree(&spans, None, &HashMap::new(), T0 + 70 + 65_000);
        let state = rows[3].state.as_ref().unwrap();
        assert_eq!(state.duration, "1分05秒");
        assert_eq!(state.class, "trace-running");
    }

    #[test]
    fn many_tools_fold_into_the_rest() {
        let mut spans = vec![
            span("turn", None, SpanKind::Turn, "turn", 0),
            span("toolu_a", Some("turn"), SpanKind::Tool, "Task", 1),
        ];
        for (i, name) in ["A", "B", "C", "D", "E", "E", "F"].iter().enumerate() {
            spans.push(span(
                &format!("t{i}"),
                Some("toolu_a"),
                SpanKind::Tool,
                name,
                2 + i as i64,
            ));
        }
        let rows = tree(&spans, None, &HashMap::new(), T0);
        assert_eq!(
            rows[1].tools.as_deref(),
            Some("E 2・A 1・B 1・C 1・ほか 2回")
        );
        assert_eq!(rows[1].usage, "LLM の呼び出しなし");
    }

    #[test]
    fn labels_come_from_the_tool_input() {
        assert_eq!(
            agent_label(r#"{"subagent_type":"Explore","description":"設定を探す","prompt":"…"}"#)
                .as_deref(),
            Some("Explore：設定を探す")
        );
        assert_eq!(
            agent_label(r#"{"description":"テストを直す"}"#).as_deref(),
            Some("テストを直す")
        );
        assert_eq!(agent_label(r#"{"prompt":"x"}"#), None);
        assert_eq!(agent_label("not json"), None);
        let long = "あ".repeat(80);
        let label = agent_label(&format!(r#"{{"description":"{long}"}}"#)).unwrap();
        assert_eq!(label.chars().count(), LABEL_CHARS + 1);
    }
}
