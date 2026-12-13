//! サブエージェントの詰まりと無活動を、実行の記録から見つける（#98 の2段目）。
//!
//! 作業セッションの中で動くサブエージェント（`Task`・`Agent` のツールの呼び出し）は、本体のセッションが
//! 「作業中」のまま動かなくなっても、セッションの状態からは分からない。ここでは、終わっていないサブエージェント
//! の呼び出しを実行の記録（#160）から読み、次のどれかに当たるものを見つける。知らせ方は止まりの見張り
//! （`stall_watch.rs`）に任せる（企画ごとに1つの判断待ち、1つの止まりは1回まで、解けたら失効）。
//!
//! 1. **無活動**：サブエージェントの中で、LLM の呼び出しもツールも [`IDLE_SECS`] 秒以上のあいだ始まりも
//!    終わりもしない（中で動いているツールがあっても、それが始まってから数える）。セッションが権限や入力を
//!    待っていた間は数えない（待ちから作業中に戻った時刻から数え直す）。
//! 2. **長すぎる**：サブエージェントが始まってから [`LONG_SECS`] 秒以上たっても終わらない。
//! 3. **トークンが多い**：サブエージェント自身の LLM の呼び出しの入力と出力の合計が [`TOKENS`] 以上
//!    （キャッシュから読んだ分と、中で呼んだサブエージェントの分は含まない。キャッシュに書いた分は入力に
//!    含む）。
//!
//! 1つのサブエージェントに2つのルールが当たれば、2行で知らせる（ルールごとに1回まで）。
//!
//! 次のものは見ない。
//!
//! - 結果が届かないまま次のターンが始まり、閉じ損ねたサブエージェント（そのターンがもう終わっている）。
//! - バックグラウンドで動くサブエージェント（`run_in_background`）。呼び出しはすぐ終わり、中の動きは
//!   そのあとも続くため、記録からは見分けられない。
//!
//! 先行例の Claude-Code-Agent-Monitor（<https://github.com/hoangsonww/Claude-Code-Agent-Monitor>）は、
//! 無活動・詰まり・トークンをルールで見て、同じセッションとルールの知らせを間をあけて出す。ここでは
//! 間をあける代わりに、1つのサブエージェントとルールの組を1回だけ知らせる。
//!
//! 読むだけで、サブエージェントを止めたり、dot に知らせたりはしない（止めると作業が失われるので、利用者が
//! 決める）。

use std::collections::{HashMap, HashSet};

use deck_api::{ProjectId, SessionId, SpanKind, SpanStatus, TraceSpan};

/// 中で何も始まらず終わらないまま、無活動と見なすまで（20分）。
pub(crate) const IDLE_SECS: i64 = 20 * 60;
/// 終わらないまま、長すぎると見なすまで（90分）。
pub(crate) const LONG_SECS: i64 = 90 * 60;
/// サブエージェント自身の入力と出力のトークンの合計の上限。
pub(crate) const TOKENS: u64 = 1_000_000;
/// 終わっていないツールを探す範囲（1日）。これより前に始まったものは、記録が閉じ損ねたものと見る。
pub(crate) const LOOKBACK_SECS: i64 = 24 * 60 * 60;
/// 1回に読む、終わっていないサブエージェントとターンの数の上限。
pub(crate) const MAX_RUNNING: u32 = 500;
/// 1つのセッションで読むスパンの数の上限。これに当たったら、読み落としがあるので無活動は見ない。
pub(crate) const MAX_SPANS: u32 = 20_000;
/// 知らせた印の鍵の頭。
pub(crate) const KEY_PREFIX: &str = "subagent:";
/// サブエージェントを呼ぶツールの名前（Claude Code）。中の呼び出しは、このツールの呼び出しを親に持つ。
pub(crate) const SUBAGENT_TOOLS: [&str; 2] = ["Task", "Agent"];

/// 見つけたことの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Rule {
    Idle,
    Long,
    Tokens,
}

impl Rule {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Rule::Idle => "idle",
            Rule::Long => "long",
            Rule::Tokens => "tokens",
        }
    }
}

/// 見つけたサブエージェント1つと、当たったルール1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    pub(crate) session: SessionId,
    /// サブエージェントを呼んだツールの呼び出しの ID。
    pub(crate) span_id: String,
    /// 呼んだツールの名前（`Task` など）。
    pub(crate) tool: String,
    pub(crate) rule: Rule,
    /// 無活動の長さか、始まってからの長さ（分）。トークンのルールでは始まってからの長さ。
    pub(crate) minutes: i64,
    /// サブエージェント自身の入力と出力のトークン。
    pub(crate) tokens: u64,
}

impl Finding {
    /// 同じものを2回知らせないための鍵。企画は最後に置く（記録を読めないときに、鍵から企画を戻すため）。
    pub(crate) fn key(&self, project: &ProjectId) -> String {
        format!(
            "{KEY_PREFIX}{}:{}:{}:{}",
            self.session.0,
            self.span_id,
            self.rule.name(),
            project.0
        )
    }

    /// 判断待ちに並べる文（`who` はセッションの呼び名）。
    pub(crate) fn line(&self, who: &str) -> String {
        let what = format!("{who} のサブエージェント（{}）", self.tool);
        match self.rule {
            Rule::Idle => format!("{what}が {}分 何も進めていない", self.minutes),
            Rule::Long => format!("{what}が {}分 たっても終わらない", self.minutes),
            Rule::Tokens => format!(
                "{what}がトークンを {}万 使った（{}分 動いている）",
                self.tokens / 10_000,
                self.minutes
            ),
        }
    }
}

/// [`Finding::key`] の鍵から企画を戻す。セッションとツールの呼び出しの ID には `:` が入らない。
pub(crate) fn key_project(key: &str) -> Option<ProjectId> {
    let rest = key.strip_prefix(KEY_PREFIX)?;
    let project = rest.splitn(4, ':').nth(3)?;
    (!project.is_empty()).then(|| ProjectId(project.to_owned()))
}

/// サブエージェントを呼んだツールか。
pub(crate) fn is_subagent(span: &TraceSpan) -> bool {
    span.kind == SpanKind::Tool && SUBAGENT_TOOLS.contains(&span.name.as_str())
}

/// 1つのセッションを読んだもの。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Read<'a> {
    /// セッションのスパン（始まった順でなくてよい）。終わっていないサブエージェントが始まってから後のもの。
    pub(crate) spans: &'a [TraceSpan],
    /// 読める数の上限に当たらず、全部読めたか。読めていなければ無活動は見ない（読み落としを無活動と
    /// 取り違えないため）。
    pub(crate) complete: bool,
    /// セッションが最後に権限や入力の待ちから作業中に戻った時刻（UNIX 時刻のミリ秒、覚えていれば）。
    pub(crate) resumed_ms: Option<i64>,
    /// 終わっていないターンの ID。ターンの付いたサブエージェントで、そのターンがここにないものは、閉じ
    /// 損ねたものとして見ない。
    pub(crate) open_turns: &'a HashSet<String>,
}

/// スパンのサブエージェントの祖先を、近い順に。先頭がいちばん近い（そのスパンを持つ）サブエージェント。
/// 親が読んだ中にないか、親子が輪になっていれば、そこで止める。
fn ancestors<'a>(span: &'a TraceSpan, by_id: &HashMap<&'a str, &'a TraceSpan>) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut next = span.parent_id.as_deref();
    while let Some(id) = next {
        if !seen.insert(id) {
            break;
        }
        let Some(parent) = by_id.get(id) else { break };
        if is_subagent(parent) {
            found.push(parent.span_id.as_str());
        }
        next = parent.parent_id.as_deref();
    }
    found
}

/// 1つのセッションを読んだものから、終わっていないサブエージェントの当たったルールを返す。`now_ms` は
/// UNIX 時刻のミリ秒。
pub(crate) fn find(read: Read<'_>, now_ms: i64) -> Vec<Finding> {
    let spans = read.spans;
    let by_id: HashMap<&str, &TraceSpan> = spans.iter().map(|s| (s.span_id.as_str(), s)).collect();
    let mut last_ms: HashMap<&str, i64> = HashMap::new();
    let mut tokens: HashMap<&str, u64> = HashMap::new();
    for span in spans {
        let found = ancestors(span, &by_id);
        let moved = match span.duration_ms {
            Some(duration) => span.started_ms + i64::from(duration),
            None => span.started_ms,
        };
        for id in &found {
            let last = last_ms.entry(id).or_insert(i64::MIN);
            *last = (*last).max(moved);
        }
        if span.kind == SpanKind::Llm
            && let (Some(own), Some(used)) = (found.first(), &span.tokens)
        {
            *tokens.entry(own).or_default() += u64::from(used.input) + u64::from(used.output);
        }
    }
    let mut findings = Vec::new();
    let mut seen = HashSet::new();
    for span in spans {
        if span.status != SpanStatus::Running || !is_subagent(span) {
            continue;
        }
        if !seen.insert(span.span_id.as_str()) {
            continue;
        }
        if let Some(turn) = &span.turn_id
            && !read.open_turns.contains(&turn.0)
        {
            continue;
        }
        let id = span.span_id.as_str();
        let last = last_ms
            .get(id)
            .copied()
            .unwrap_or(span.started_ms)
            .max(span.started_ms)
            .max(read.resumed_ms.unwrap_or(i64::MIN));
        let idle_secs = (now_ms - last) / 1000;
        let age_secs = (now_ms - span.started_ms) / 1000;
        let used = tokens.get(id).copied().unwrap_or(0);
        let finding = |rule: Rule, minutes: i64| Finding {
            session: span.session.clone(),
            span_id: span.span_id.clone(),
            tool: span.name.clone(),
            rule,
            minutes,
            tokens: used,
        };
        if read.complete && idle_secs >= IDLE_SECS {
            findings.push(finding(Rule::Idle, idle_secs / 60));
        }
        if age_secs >= LONG_SECS {
            findings.push(finding(Rule::Long, age_secs / 60));
        }
        if used >= TOKENS {
            findings.push(finding(Rule::Tokens, age_secs / 60));
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{SpanTokens, Timestamp};

    const NOW: i64 = 1_796_117_400_000;
    const MIN: i64 = 60_000;

    fn span(id: &str, parent: Option<&str>, kind: SpanKind, name: &str, start: i64) -> TraceSpan {
        TraceSpan {
            session: SessionId("s1".into()),
            span_id: id.into(),
            parent_id: parent.map(String::from),
            turn_id: None,
            kind,
            name: name.into(),
            status: SpanStatus::Running,
            started_at: Timestamp::from_unix_secs(start / 1000).unwrap(),
            started_ms: start,
            duration_ms: None,
            tokens: None,
            waited_ms: None,
            error: None,
            detail: None,
        }
    }

    fn done(mut span: TraceSpan, minutes: i64) -> TraceSpan {
        span.status = SpanStatus::Ok;
        span.duration_ms = Some((minutes * MIN) as u32);
        span
    }

    fn llm(id: &str, parent: &str, start: i64, input: u32, output: u32) -> TraceSpan {
        let mut span = done(span(id, Some(parent), SpanKind::Llm, "opus", start), 1);
        span.tokens = Some(SpanTokens {
            input,
            output,
            cache_read: 5_000_000,
        });
        span
    }

    fn run(spans: &[TraceSpan]) -> Vec<Finding> {
        find(
            Read {
                spans,
                complete: true,
                resumed_ms: None,
                open_turns: &HashSet::new(),
            },
            NOW,
        )
    }

    fn rules(findings: &[Finding]) -> Vec<(&str, Rule)> {
        findings
            .iter()
            .map(|f| (f.span_id.as_str(), f.rule))
            .collect()
    }

    #[test]
    fn a_subagent_that_keeps_moving_is_not_reported() {
        let spans = [
            span("turn", None, SpanKind::Turn, "turn", NOW - 60 * MIN),
            span("t1", Some("turn"), SpanKind::Tool, "Task", NOW - 30 * MIN),
            done(
                span("b1", Some("t1"), SpanKind::Tool, "Bash", NOW - 25 * MIN),
                2,
            ),
            span("l1", Some("t1"), SpanKind::Llm, "opus", NOW - 5 * MIN),
        ];
        assert!(run(&spans).is_empty());
    }

    #[test]
    fn an_idle_subagent_is_reported_by_its_last_move() {
        let spans = [
            span("turn", None, SpanKind::Turn, "turn", NOW - 60 * MIN),
            span("t1", Some("turn"), SpanKind::Tool, "Agent", NOW - 40 * MIN),
            // 30分前に始まって28分前に終わったのが最後の動き。
            done(
                span("b1", Some("t1"), SpanKind::Tool, "Bash", NOW - 30 * MIN),
                2,
            ),
        ];
        let found = run(&spans);
        assert_eq!(rules(&found), [("t1", Rule::Idle)]);
        assert_eq!(found[0].minutes, 28);
        assert_eq!(
            found[0].line("Track A"),
            "Track A のサブエージェント（Agent）が 28分 何も進めていない"
        );
        assert_eq!(
            found[0].key(&ProjectId("p:1".into())),
            "subagent:s1:t1:idle:p:1"
        );
        assert_eq!(
            key_project("subagent:s1:t1:idle:p:1"),
            Some(ProjectId("p:1".into()))
        );
        // 中で動いているツールは、始まったときを最後の動きにする（終わらないコマンドも見つける）。
        let hung = [
            span("t1", None, SpanKind::Tool, "Task", NOW - 40 * MIN),
            span("b1", Some("t1"), SpanKind::Tool, "Bash", NOW - 21 * MIN),
        ];
        assert_eq!(rules(&run(&hung)), [("t1", Rule::Idle)]);
        // 始まったばかりで中に何もないものは、始まりから数える。
        let fresh = [span("t1", None, SpanKind::Tool, "Task", NOW - 5 * MIN)];
        assert!(run(&fresh).is_empty());
    }

    #[test]
    fn a_nested_subagent_keeps_its_parent_active_and_is_judged_alone() {
        let spans = [
            span("outer", None, SpanKind::Tool, "Task", NOW - 50 * MIN),
            span(
                "inner",
                Some("outer"),
                SpanKind::Tool,
                "Task",
                NOW - 45 * MIN,
            ),
            span("l2", Some("inner"), SpanKind::Llm, "opus", NOW - 2 * MIN),
        ];
        assert!(run(&spans).is_empty());
        // Task・Agent でないツールの中の呼び出しは、サブエージェントとして見ない。
        let spans = [
            span("x", None, SpanKind::Tool, "custom_agent", NOW - 30 * MIN),
            done(
                span("l1", Some("x"), SpanKind::Llm, "opus", NOW - 29 * MIN),
                1,
            ),
        ];
        assert!(run(&spans).is_empty());
    }

    #[test]
    fn long_and_finished_subagents() {
        let spans = [
            span("t1", None, SpanKind::Tool, "Task", NOW - 95 * MIN),
            span("l1", Some("t1"), SpanKind::Llm, "opus", NOW - MIN),
            // 終わったサブエージェントは、長くても無活動でも知らせない。
            done(
                span("t2", None, SpanKind::Tool, "Task", NOW - 200 * MIN),
                150,
            ),
            // ふつうの長いツールはサブエージェントではない。
            span("b1", None, SpanKind::Tool, "Bash", NOW - 120 * MIN),
        ];
        let found = run(&spans);
        assert_eq!(rules(&found), [("t1", Rule::Long)]);
        assert_eq!(
            found[0].line("s1"),
            "s1 のサブエージェント（Task）が 95分 たっても終わらない"
        );
    }

    #[test]
    fn tokens_count_only_the_subagents_own_calls_without_cache_reads() {
        let spans = [
            span("t1", None, SpanKind::Tool, "Task", NOW - 10 * MIN),
            llm("l1", "t1", NOW - 9 * MIN, 600_000, 10_000),
            span("inner", Some("t1"), SpanKind::Tool, "Task", NOW - 8 * MIN),
            llm("l2", "inner", NOW - 7 * MIN, 900_000, 0),
            llm("l3", "t1", NOW - MIN, 390_000, 0),
            // 本体の呼び出しは数えない。
            llm("l4", "turn", NOW - MIN, 2_000_000, 0),
        ];
        let found = run(&spans);
        assert_eq!(rules(&found), [("t1", Rule::Tokens)]);
        assert_eq!(found[0].tokens, 1_000_000);
        assert_eq!(
            found[0].line("s1"),
            "s1 のサブエージェント（Task）がトークンを 100万 使った（10分 動いている）"
        );
    }

    #[test]
    fn missing_parents_and_loops_do_not_break_the_walk() {
        let spans = [
            span("t1", None, SpanKind::Tool, "Task", NOW - 30 * MIN),
            // 親が読んだ中にないものは、どのサブエージェントの動きにも数えない。
            span("l1", Some("gone"), SpanKind::Llm, "opus", NOW - MIN),
            // 親子が輪になっていても止まる。
            span("a", Some("b"), SpanKind::Tool, "Bash", NOW - MIN),
            span("b", Some("a"), SpanKind::Tool, "Bash", NOW - MIN),
        ];
        assert_eq!(rules(&run(&spans)), [("t1", Rule::Idle)]);
    }

    #[test]
    fn leftovers_of_an_ended_turn_waits_and_partial_reads_are_not_idle() {
        let mut old = span("t1", None, SpanKind::Tool, "Task", NOW - 30 * MIN);
        old.turn_id = Some(deck_api::TurnId("turn-1".into()));
        let mut live = span("t2", None, SpanKind::Tool, "Task", NOW - 30 * MIN);
        live.turn_id = Some(deck_api::TurnId("turn-2".into()));
        let spans = [old, live];
        let open = HashSet::from(["turn-2".to_string()]);
        let read = Read {
            spans: &spans,
            complete: true,
            resumed_ms: None,
            open_turns: &open,
        };
        // 終わったターンに残ったものは見ない。
        assert_eq!(rules(&find(read, NOW)), [("t2", Rule::Idle)]);
        // 権限の待ちから5分前に戻ったなら、そこから数える。
        let resumed = Read {
            resumed_ms: Some(NOW - 5 * MIN),
            ..read
        };
        assert!(find(resumed, NOW).is_empty());
        // 全部読めなかったときは、無活動を見ない（長すぎるのは見る）。
        let partial = Read {
            complete: false,
            ..read
        };
        assert!(find(partial, NOW).is_empty());
        let mut long = spans.clone();
        long[1].started_ms = NOW - 100 * MIN;
        assert_eq!(
            rules(&find(
                Read {
                    spans: &long,
                    ..partial
                },
                NOW
            )),
            [("t2", Rule::Long)]
        );
    }
}
