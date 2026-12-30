//! MCP の道具が、エージェントの文脈にどれだけ入れているかの見積もり（#144）。
//!
//! MCP のコード実行モード（#65）が要るかを決めるための計測。道具の定義（`tools/list` で送る1件）と、
//! 道具を呼んだ結果（`tools/call` で返す本文）の大きさを、トークンの数に見積もって持つ。
//!
//! - 定義：`tools/list` で返す道具1件の JSON（名前・説明・`inputSchema`・`annotations`）。
//!   読み出すたびに今の定義から作る。文字の数・バイトの数・トークンの見積もりを、全体と、名前・説明・
//!   `inputSchema` の内訳で出す（#65）。
//! - 返却：`tools/call` の `content` の本文（成功なら結果の JSON、失敗なら失敗の文）。呼ぶたびに
//!   サーバーと道具の名前ごとに、回数・失敗の回数・見積もりの合計と最大・元の文字の数を足す。中身は持たない。
//!   画面の道具の写真（`image`）は数えず、文の分だけを数える。
//! - instructions：`initialize` で返す `instructions`（クラウドの MCP だけ）。定義とは別に見積もる。
//! - 定義の大きさは、サービスを起こさずに単体の試験 `definition_sizes_of_every_surface` でも数え、面ごとの表を
//!   標準エラーに出す。
//!
//! 数はサービスを起動してからのもので、メモリにだけ持つ（再起動で 0 に戻る）。読むのは
//! `GET` [`MCP_USAGE_PATH`]（読み取りだけ）。
//!
//! 見積もりは [`estimate_tokens`] の1つの式で、本物のトークナイザーではない。比べる（どの道具が
//! 大きいか、定義と返却のどちらが大きいか）ための目安にする。

use std::collections::BTreeMap;
use std::sync::Mutex;

use deck_api::Timestamp;
use serde::Serialize;
use serde_json::Value;

use crate::Service;
use crate::redact::redacted;
use crate::service::lock;

/// 使い方の読み出しの入口。
pub const MCP_USAGE_PATH: &str = "/v2/mcp-usage";
/// ASCII の文字は、この数で1トークンと見積もる。
pub(crate) const ASCII_CHARS_PER_TOKEN: u64 = 4;
/// 見積もりの式の説明。読み出しの結果にも入れる。
const ESTIMATOR: &str = "ASCII の文字は4文字で1トークン（端数は切り上げ）、ASCII 以外の文字（日本語など）は1文字で1トークンと見積もる。本物のトークナイザーではなく、比べるための目安。記号の多い JSON はやや少なめに出る";
/// 今の定義にない名前（ない道具を呼んだものなど）を、サーバーごとに自分の名前で数える数の上限。
/// 超えた分は [`OTHER_TOOLS`] にまとめる。今の定義にある名前は、上限にかかわらず自分の名前で数える。
const MAX_UNKNOWN_NAMES: usize = 16;
/// 定義にない名前として持つ長さの上限（文字数）。
const MAX_NAME_CHARS: usize = 64;
/// 上限を超えた名前をまとめる名前。
const OTHER_TOOLS: &str = "（その他）";

/// 文字列の ASCII の文字の数と、ASCII 以外の文字の数。
fn char_counts(text: &str) -> (u64, u64) {
    text.chars().fold((0u64, 0u64), |(ascii, other), c| {
        if c.is_ascii() {
            (ascii + 1, other)
        } else {
            (ascii, other + 1)
        }
    })
}

/// 文字の数からのトークンの数の見積もり。式は [`estimate_tokens`]。
fn tokens_of(ascii: u64, other: u64) -> u64 {
    ascii.div_ceil(ASCII_CHARS_PER_TOKEN) + other
}

/// 文字列のトークンの数の見積もり。
///
/// ASCII の文字は [`ASCII_CHARS_PER_TOKEN`] 文字で1トークン（端数は切り上げ）、ASCII 以外の文字は
/// 1文字で1トークンと数える。英語と JSON の記号はおよそ4文字で1トークン、日本語はおよそ1文字で
/// 1トークンになることからの目安で、日本語の多い本文はやや多めに、記号の多い JSON はやや少なめに出る。
pub(crate) fn estimate_tokens(text: &str) -> u64 {
    let (ascii, other) = char_counts(text);
    tokens_of(ascii, other)
}

/// 文の大きさ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct TextSize {
    /// 文字（Unicode のスカラー値）の数。
    pub chars: u64,
    /// UTF-8 のバイトの数。
    pub bytes: u64,
    /// [`estimate_tokens`] の見積もり。
    pub tokens: u64,
}

impl TextSize {
    fn of(text: &str) -> Self {
        Self {
            chars: text.chars().count() as u64,
            bytes: text.len() as u64,
            tokens: estimate_tokens(text),
        }
    }

    fn add(&mut self, other: Self) {
        self.chars += other.chars;
        self.bytes += other.bytes;
        self.tokens += other.tokens;
    }
}

/// 道具の定義の大きさ。内訳の合計は、JSON の記号・キーと `annotations` の分だけ `total` より小さい。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct DefinitionSize {
    /// `tools/list` で送る道具1件の JSON の全体。
    pub total: TextSize,
    /// 名前の文。
    pub name: TextSize,
    /// 説明の文（引数の説明は `input_schema` に入る）。
    pub description: TextSize,
    /// `inputSchema` の JSON（引数の名前・型・説明）。
    pub input_schema: TextSize,
}

impl DefinitionSize {
    fn of(tool: &Value) -> Self {
        let text = |key: &str| TextSize::of(tool[key].as_str().unwrap_or_default());
        Self {
            total: TextSize::of(&tool.to_string()),
            name: text("name"),
            description: text("description"),
            input_schema: tool
                .get("inputSchema")
                .map(|schema| TextSize::of(&schema.to_string()))
                .unwrap_or_default(),
        }
    }

    fn add(&mut self, other: Self) {
        self.total.add(other.total);
        self.name.add(other.name);
        self.description.add(other.description);
        self.input_schema.add(other.input_schema);
    }
}

/// `tools`（`tools/list` の `tools` の配列）に、名前が `name` の道具があるか。
fn defines(tools: &Value, name: &str) -> bool {
    tools
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
}

/// MCP のサーバー（入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum McpServer {
    /// 統括 dot と企画の dot（`/mcp/{coordinator}`、loopback）。dot ごとには分けない。
    Dot,
    /// Claude Duet の窓口（`/mcp-duet`、loopback）。
    Duet,
    /// クラウドのエージェント（`/mcp-cloud`、Track のトークン）。
    Cloud,
    /// クラウドのエージェントの掲示板（`/mcp-cloud`、掲示板のトークン）。
    CloudBoard,
    /// ほかのエージェントの窓口（`/mcp-cloud`、窓口のトークンか OAuth）。
    CloudAgent,
    /// 作業のセッションに渡す画面の道具（`/mcp-screen/{合言葉}`、loopback）。
    Screen,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ToolTotals {
    calls: u64,
    errors: u64,
    result_tokens_total: u64,
    result_tokens_max: u64,
    /// 返却の ASCII の文字の数の合計。
    result_ascii_chars: u64,
    /// 返却の ASCII 以外の文字の数の合計。
    result_other_chars: u64,
}

#[derive(Debug, Clone, Default)]
struct ServerTotals {
    /// `tools/list` に答えた回数。
    lists: u64,
    tools: BTreeMap<String, ToolTotals>,
    /// `tools` のうち、数え始めたときに定義になかった名前の数（[`MAX_UNKNOWN_NAMES`] まで）。
    unknown_names: usize,
}

/// 起動してからの使い方の合計。[`Service`] が持つ。ほかのロックを持ったまま取ってよい。
pub(crate) struct McpUsage {
    since: Timestamp,
    totals: Mutex<BTreeMap<McpServer, ServerTotals>>,
}

impl McpUsage {
    pub(crate) fn new(since: Timestamp) -> Self {
        Self {
            since,
            totals: Mutex::default(),
        }
    }

    /// `tools/list` に答えた。
    pub(crate) fn listed(&self, server: McpServer) {
        lock(&self.totals).entry(server).or_default().lists += 1;
    }

    /// `tools/call` に答えた。`defined` はそのサーバーの今の定義（`tools/list` の `tools`）、
    /// `text` は返した本文。返却の見積もりを返す。
    ///
    /// 定義にある名前は、いつも自分の名前で数える。定義にない名前は、伏字に通してから [`MAX_NAME_CHARS`] 文字に切り、
    /// [`MAX_UNKNOWN_NAMES`] 個までは自分の名前で、超えた分は [`OTHER_TOOLS`] で数える。
    pub(crate) fn called(
        &self,
        server: McpServer,
        tool: &str,
        defined: &Value,
        text: &str,
        is_error: bool,
    ) -> u64 {
        let (ascii, other) = char_counts(text);
        let tokens = tokens_of(ascii, other);
        let known = defines(defined, tool);
        let mut totals = lock(&self.totals);
        let server = totals.entry(server).or_default();
        let name = if known {
            tool.to_string()
        } else {
            // 呼ぶ側が書いた文字なので、鍵が入っていても外に出さない（#920）。切ると形が崩れるので、先に伏せる。
            let name: String = redacted(tool).chars().take(MAX_NAME_CHARS).collect();
            if server.tools.contains_key(&name) {
                name
            } else if server.unknown_names < MAX_UNKNOWN_NAMES {
                server.unknown_names += 1;
                name
            } else {
                OTHER_TOOLS.into()
            }
        };
        let entry = server.tools.entry(name).or_default();
        entry.calls += 1;
        entry.errors += u64::from(is_error);
        entry.result_tokens_total += tokens;
        entry.result_tokens_max = entry.result_tokens_max.max(tokens);
        entry.result_ascii_chars += ascii;
        entry.result_other_chars += other;
        tokens
    }

    /// 読み出しの結果。`definitions` はサーバーごとの今の定義。
    pub(crate) fn report(&self, now: Timestamp, definitions: &[Definitions]) -> McpUsageReport {
        // ロックは数を写すあいだだけ持ち、定義の見積もりと並べ替えはロックの外でする。
        let mut totals = lock(&self.totals).clone();
        let servers = definitions
            .iter()
            .map(|definitions| {
                server_usage(
                    definitions,
                    totals.remove(&definitions.server).unwrap_or_default(),
                )
            })
            .collect();
        McpUsageReport {
            generated_at: now,
            since: self.since,
            estimator: ESTIMATOR,
            ascii_chars_per_token: ASCII_CHARS_PER_TOKEN,
            servers,
        }
    }
}

/// サーバー1つの今の定義。
pub(crate) struct Definitions {
    pub server: McpServer,
    /// `tools/list` の `tools`（配列）。
    pub tools: Value,
    /// `initialize` で返す `instructions`。返さないサーバーは空。
    pub instructions: &'static str,
}

fn server_usage(definitions: &Definitions, totals: ServerTotals) -> ServerUsage {
    let ServerTotals {
        lists,
        tools: mut called,
        ..
    } = totals;
    let mut tools: Vec<ToolUsage> = definitions
        .tools
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            let name = tool["name"].as_str().unwrap_or_default().to_string();
            let totals = called.remove(&name).unwrap_or_default();
            ToolUsage::new(name, Some(DefinitionSize::of(tool)), totals)
        })
        .collect();
    // 定義にない名前（今は出していない道具、ない道具を呼んだもの）も、呼ばれた分は出す。
    tools.extend(
        called
            .into_iter()
            .map(|(name, totals)| ToolUsage::new(name, None, totals)),
    );
    // 返却の合計の大きい順。同じなら定義の大きい順、名前の順。
    tools.sort_by(|a, b| {
        b.result_tokens_total
            .cmp(&a.result_tokens_total)
            .then(b.definition_tokens.cmp(&a.definition_tokens))
            .then(a.name.cmp(&b.name))
    });
    let mut definition = DefinitionSize::default();
    let mut tool_count = 0;
    for size in tools.iter().filter_map(|t| t.definition) {
        definition.add(size);
        tool_count += 1;
    }
    let definition_tokens = definition.total.tokens;
    let instructions = TextSize::of(definitions.instructions);
    ServerUsage {
        server: definitions.server,
        tool_count,
        definition,
        definition_tokens,
        instructions,
        instructions_tokens: instructions.tokens,
        lists,
        definition_tokens_listed: definition_tokens.saturating_mul(lists),
        calls: tools.iter().map(|t| t.calls).sum(),
        result_tokens_total: tools.iter().map(|t| t.result_tokens_total).sum(),
        tools,
    }
}

/// `GET` [`MCP_USAGE_PATH`] の結果。画面のクライアントは読まないので、`deck_api` には置かない。
#[derive(Debug, Serialize)]
pub(crate) struct McpUsageReport {
    pub generated_at: Timestamp,
    /// 数え始めた時刻（サービスの起動）。
    pub since: Timestamp,
    /// 見積もりの式の説明。
    pub estimator: &'static str,
    pub ascii_chars_per_token: u64,
    /// dot、Duet、クラウド、掲示板、窓口、画面の順。使っていないサーバーも、定義の見積もりは出す。
    pub servers: Vec<ServerUsage>,
}

/// サーバー1つ分。
#[derive(Debug, Serialize)]
pub(crate) struct ServerUsage {
    pub server: McpServer,
    /// 今の定義にある道具の数。
    pub tool_count: u64,
    /// `tools/list` 1回分（今の定義の全部）の大きさ。
    pub definition: DefinitionSize,
    /// `definition` の全体のトークンの見積もり。
    pub definition_tokens: u64,
    /// `initialize` で返す `instructions` の大きさ。返さないサーバーは 0。
    pub instructions: TextSize,
    /// `initialize` で返す `instructions` の見積もり。返さないサーバーは 0。定義とは別に、
    /// セッションごとに文脈に入る。
    pub instructions_tokens: u64,
    /// `tools/list` に答えた回数。ふつうはセッション（会話）を始めた数に近い。
    pub lists: u64,
    /// `definition_tokens` × `lists`。定義が文脈に入った量の目安（定義が途中で変わった分は考えない）。
    pub definition_tokens_listed: u64,
    /// `tools/call` に答えた回数。
    pub calls: u64,
    /// 返却の見積もりの合計。
    pub result_tokens_total: u64,
    /// 返却の合計の大きい順。
    pub tools: Vec<ToolUsage>,
}

/// 道具1つ分。
#[derive(Debug, Serialize)]
pub(crate) struct ToolUsage {
    pub name: String,
    /// 定義1件の見積もり。今の定義にない名前は持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition_tokens: Option<u64>,
    /// 定義1件の大きさ。今の定義にない名前は持たない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<DefinitionSize>,
    pub calls: u64,
    /// 失敗を返した回数（失敗の文も返却に数える）。
    pub errors: u64,
    pub result_tokens_total: u64,
    pub result_tokens_max: u64,
    /// 1回あたり（切り捨て）。呼ばれていなければ 0。
    pub result_tokens_mean: u64,
    /// 返却の ASCII の文字の数の合計。見積もりの式を本物の数と比べて直すための元の数。
    pub result_ascii_chars: u64,
    /// 返却の ASCII 以外の文字の数の合計。
    pub result_other_chars: u64,
}

impl ToolUsage {
    fn new(name: String, definition: Option<DefinitionSize>, totals: ToolTotals) -> Self {
        Self {
            name,
            definition_tokens: definition.map(|size| size.total.tokens),
            definition,
            calls: totals.calls,
            errors: totals.errors,
            result_tokens_total: totals.result_tokens_total,
            result_tokens_max: totals.result_tokens_max,
            result_tokens_mean: totals
                .result_tokens_total
                .checked_div(totals.calls)
                .unwrap_or_default(),
            result_ascii_chars: totals.result_ascii_chars,
            result_other_chars: totals.result_other_chars,
        }
    }
}

/// 面ごとの今の定義。`dot` は統括 dot の道具（設定で増えるので、呼ぶ側が渡す）。
fn surfaces(dot: Value) -> [Definitions; 6] {
    let surface = |server, tools, instructions| Definitions {
        server,
        tools,
        instructions,
    };
    [
        surface(McpServer::Dot, dot, ""),
        surface(McpServer::Duet, crate::mcp::duet_tools(), ""),
        surface(
            McpServer::Cloud,
            crate::cloud::tools(),
            crate::cloud::INSTRUCTIONS,
        ),
        surface(
            McpServer::CloudBoard,
            crate::cloud::board_tools(),
            crate::cloud::BOARD_INSTRUCTIONS,
        ),
        surface(
            McpServer::CloudAgent,
            crate::cloud::agent_tools(),
            crate::cloud::AGENT_INSTRUCTIONS,
        ),
        surface(McpServer::Screen, crate::mcp::screen_tools(), ""),
    ]
}

/// 今の定義と、起動してからの使い方。
pub(crate) fn usage_report(service: &Service) -> McpUsageReport {
    let definitions = surfaces(crate::mcp::dot_tools(service));
    service.mcp_usage.report(service.clock.now(), &definitions)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ascii_counts_four_characters_per_token_rounded_up() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens(r#"{"a":1}"#), 2);
    }

    #[test]
    fn non_ascii_counts_one_token_per_character() {
        assert_eq!(estimate_tokens("日本語"), 3);
        // 全角の記号と絵文字も1文字で1トークン。
        assert_eq!(estimate_tokens("（）🙂"), 3);
        // 混ざっていれば、それぞれで数えて足す。ASCII の端数は全体で1回だけ切り上げる。
        assert_eq!(estimate_tokens("Track を動かす"), 2 + 4);
        assert_eq!(estimate_tokens("ab日cd"), 1 + 1);
    }

    #[test]
    fn definition_counts_the_whole_tool_json_and_its_parts() {
        let tool =
            json!({ "name": "x", "description": "読む", "inputSchema": { "type": "object" } });
        let size = DefinitionSize::of(&tool);
        let sent = r#"{"description":"読む","inputSchema":{"type":"object"},"name":"x"}"#;
        assert_eq!(size.total, TextSize::of(sent));
        assert_eq!(
            (size.description.chars, size.description.bytes),
            (2, "読む".len() as u64)
        );
        assert_eq!(size.name.chars, 1);
        assert_eq!(size.input_schema, TextSize::of(r#"{"type":"object"}"#));
        let bare = DefinitionSize::of(&json!({ "name": "x" }));
        assert_eq!(bare.input_schema, TextSize::default());
    }

    /// 全部の面の定義を数え、表を標準エラーに出す（#65 の実測）。モデルも外の API も呼ばない。
    /// dot は、設定で増える道具も全部足した一番大きい形で数える。
    ///
    /// `eprintln!` は試験の実行が隠すので、標準エラーに直接書く。nextest は通った試験の出力を出さないので、
    /// CI では `cargo test -p deck-service --lib` を回す job のログに表が出る。
    #[test]
    fn definition_sizes_of_every_surface() {
        use std::fmt::Write as _;
        use std::io::Write as _;

        let definitions = surfaces(crate::mcp::all_dot_tools());
        let report = McpUsage::new(at(0)).report(at(0), &definitions);
        let mut table = format!(
            "\nMCP の定義の大きさ（#65）。{ESTIMATOR}\n\
             面\t道具の数\t文字\tバイト\tトークン\t名前\t説明\tinputSchema\tinstructions\n"
        );
        for server in &report.servers {
            assert!(server.tool_count > 0, "{:?}", server.server);
            let size = server.definition;
            assert!(size.total.bytes >= size.total.chars);
            assert!(size.total.chars >= size.description.chars + size.input_schema.chars);
            writeln!(
                table,
                "{:?}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                server.server,
                server.tool_count,
                size.total.chars,
                size.total.bytes,
                size.total.tokens,
                size.name.tokens,
                size.description.tokens,
                size.input_schema.tokens,
                server.instructions.tokens,
            )
            .unwrap();
        }
        table.push_str("面\t道具\tトークン\t文字\tバイト\t説明の文字\n");
        for server in &report.servers {
            let mut tools: Vec<_> = server.tools.iter().collect();
            tools.sort_by_key(|tool| std::cmp::Reverse(tool.definition_tokens));
            for tool in tools {
                let size = tool.definition.unwrap();
                assert!(size.total.tokens > 0 && size.description.chars > 0);
                writeln!(
                    table,
                    "{:?}\t{}\t{}\t{}\t{}\t{}",
                    server.server,
                    tool.name,
                    size.total.tokens,
                    size.total.chars,
                    size.total.bytes,
                    size.description.chars,
                )
                .unwrap();
            }
        }
        std::io::stderr().write_all(table.as_bytes()).unwrap();
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn definitions(server: McpServer, tools: Value) -> Definitions {
        Definitions {
            server,
            tools,
            instructions: "",
        }
    }

    #[test]
    fn totals_add_up_per_server_and_tool() {
        let usage = McpUsage::new(at(0));
        let dot_tools = json!([{ "name": "a" }, { "name": "b", "description": "長い説明" }]);
        let duet_tools = json!([{ "name": "a" }]);
        usage.listed(McpServer::Dot);
        usage.listed(McpServer::Dot);
        assert_eq!(
            usage.called(McpServer::Dot, "a", &dot_tools, "abcdefgh", false),
            2
        );
        assert_eq!(
            usage.called(McpServer::Dot, "a", &dot_tools, "日本", true),
            2
        );
        assert_eq!(
            usage.called(McpServer::Dot, "a", &dot_tools, "abcd", false),
            1
        );
        usage.called(McpServer::Dot, "gone", &dot_tools, "x", true);
        usage.called(McpServer::Duet, "a", &duet_tools, "abcdabcdabcd", false);
        let definitions = [
            definitions(McpServer::Dot, dot_tools),
            definitions(McpServer::Duet, duet_tools),
            Definitions {
                server: McpServer::Cloud,
                tools: json!([]),
                instructions: "使い方abcd",
            },
        ];
        let report = usage.report(at(10), &definitions);
        assert_eq!(report.since, at(0));
        assert_eq!(report.generated_at, at(10));
        let dot = &report.servers[0];
        assert_eq!(dot.server, McpServer::Dot);
        assert_eq!(dot.lists, 2);
        assert_eq!(dot.calls, 4);
        assert_eq!(dot.result_tokens_total, 6);
        assert_eq!(dot.instructions_tokens, 0);
        let names: Vec<_> = dot.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["a", "gone", "b"]);
        let a = &dot.tools[0];
        assert_eq!((a.calls, a.errors), (3, 1));
        assert_eq!((a.result_tokens_total, a.result_tokens_max), (5, 2));
        assert_eq!(a.result_tokens_mean, 1);
        // 見積もりを直すための元の文字の数も足す。
        assert_eq!((a.result_ascii_chars, a.result_other_chars), (12, 2));
        assert_eq!(
            a.definition_tokens,
            Some(estimate_tokens(r#"{"name":"a"}"#))
        );
        // 定義にない名前は定義の見積もりを持たない。
        assert_eq!(dot.tools[1].definition_tokens, None);
        let b = &dot.tools[2];
        assert_eq!((b.calls, b.result_tokens_mean), (0, 0));
        assert_eq!(
            dot.definition_tokens,
            a.definition_tokens.unwrap() + b.definition_tokens.unwrap()
        );
        assert_eq!(dot.definition_tokens_listed, dot.definition_tokens * 2);
        // サーバーごとに分けて数える。
        let duet = &report.servers[1];
        assert_eq!(
            (duet.lists, duet.calls, duet.result_tokens_total),
            (0, 1, 3)
        );
        let cloud = &report.servers[2];
        assert_eq!((cloud.definition_tokens, cloud.calls), (0, 0));
        assert!(cloud.tools.is_empty());
        // instructions は定義とは別に見積もる。
        assert_eq!(cloud.instructions_tokens, estimate_tokens("使い方abcd"));
    }

    #[test]
    fn unknown_names_are_bounded_but_defined_names_are_not() {
        let usage = McpUsage::new(at(0));
        let defined = json!([{ "name": "real" }]);
        for n in 0..64 + 5 {
            usage.called(McpServer::Cloud, &format!("t{n}"), &defined, "x", true);
        }
        // 定義にない名前があふれたあとも、定義にある道具は自分の名前で数える。
        usage.called(McpServer::Cloud, "real", &defined, "abcd", false);
        // 前からある定義にない名前は、上限を超えたあとも自分の名前で数える。
        usage.called(McpServer::Cloud, "t0", &defined, "x", true);
        let report = usage.report(at(1), &[definitions(McpServer::Cloud, defined)]);
        let tools = &report.servers[0].tools;
        // 定義の1件、定義にない名前の上限まで、まとめた1件。
        assert_eq!(tools.len(), 1 + MAX_UNKNOWN_NAMES + 1);
        let real = tools.iter().find(|t| t.name == "real").unwrap();
        assert_eq!((real.calls, real.errors), (1, 0));
        assert!(real.definition_tokens.is_some());
        let other = tools.iter().find(|t| t.name == OTHER_TOOLS).unwrap();
        assert_eq!(other.calls, 64 + 5 - MAX_UNKNOWN_NAMES as u64);
        let t0 = tools.iter().find(|t| t.name == "t0").unwrap();
        assert_eq!(t0.calls, 2);
    }

    /// ない道具の名前に入った鍵は、切られる所にまたがっていても出さない（#920）。
    #[test]
    fn secrets_in_unknown_names_are_hidden() {
        let usage = McpUsage::new(at(0));
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let straddling = format!("{} {secret}", "x".repeat(MAX_NAME_CHARS - 20));
        for name in [&secret, &straddling] {
            usage.called(McpServer::Cloud, name, &json!([]), "x", true);
        }
        let report = usage.report(at(1), &[definitions(McpServer::Cloud, json!([]))]);
        assert_eq!(report.servers[0].tools.len(), 2);
        let text = serde_json::to_string(&report).unwrap();
        assert!(!text.contains("ghp_"), "{text}");
        assert!(text.contains("[伏字: GitHub のトークン]"), "{text}");
    }

    #[test]
    fn long_unknown_names_are_cut() {
        let usage = McpUsage::new(at(0));
        let defined = json!([]);
        let long = "x".repeat(MAX_NAME_CHARS * 2);
        let wide = "あ".repeat(100);
        usage.called(McpServer::Dot, &long, &defined, "x", true);
        usage.called(McpServer::Dot, &wide, &defined, "x", true);
        // 切ったあとの名前が同じなら、同じ名前で数える。
        let longer = format!("{long}y");
        usage.called(McpServer::Dot, &longer, &defined, "x", true);
        let report = usage.report(at(1), &[definitions(McpServer::Dot, defined)]);
        let tools = &report.servers[0].tools;
        let names: Vec<_> = tools.iter().map(|t| t.name.clone()).collect();
        assert_eq!(
            names,
            ["x".repeat(MAX_NAME_CHARS), "あ".repeat(MAX_NAME_CHARS)]
        );
        assert_eq!(tools[0].calls, 2);
        assert_eq!(tools[1].calls, 1);
    }
}
