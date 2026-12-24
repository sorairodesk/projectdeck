//! Deck の MCP の窓口で呼ばれた道具の履歴（#244 の最初の段）。
//!
//! 統括 bot・Duet の窓口（`crate::mcp`）とクラウドのエージェント（`crate::cloud`）の `tools/call` を、
//! 1回ずつ `<data_dir>/mcp-calls.jsonl` に1件1行（JSON）で足す。読むのは `GET /v2/mcp-calls`
//! （[`deck_api::McpCallPage`]）。誰が・いつ・どの道具を・どんな引数で呼び、どうなって・どれだけ
//! かかったかを、後から辿るため（OWASP の Logging Cheat Sheet の when・where・who・what）。
//!
//! 残すのは要約だけ（[`summarize_arguments`]）：
//!
//! - 返却の中身は残さず、文字数だけを残す。
//! - 引数の名前に [`SECRET_WORDS`] のどれかを含む値は伏せる（大文字と小文字を区別しない、部分一致）。
//!   値の形にかかわらず伏せるので、`idempotency_key` なども伏せる（伏せすぎは安全な側）。
//! - 文字の中の鍵らしい文字列と個人情報の形は、名前にかかわらず伏せる（`crate::redact`、#829）。切る前に
//!   伏せるので、途中で切れて形が分からなくなった鍵は残らない。失敗の文も同じ。
//! - 長い文字は先頭だけにして全体の文字数を添え、長い配列は先頭の何件かにする。全体も
//!   [`MCP_CALL_ARGUMENTS_CHARS`] 文字で切る。失敗の文は [`MCP_CALL_ERROR_CHARS`] 文字で切る。
//!
//! ファイルが [`MAX_BYTES`] を超えたら、新しい方から半分を残して書き直す（失敗の記録と同じ形）。
//! 読めない行（前の版や先の版の知らない形）は飛ばす。前の版はこのファイルを知らないので、
//! 版を戻しても困らない。
//!
//! 道具ごとの権限の範囲（`crate::mcp_scopes`）の外だった呼び出しは、実行せずに `out_of_scope` を立てて
//! 残す。前の版の行にはこの欄がなく、偽として読む。

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use deck_api::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::redact::redacted;

/// 履歴のファイル（`<data_dir>` の下）。
pub(crate) const MCP_CALLS_FILE: &str = "mcp-calls.jsonl";

/// 1行の形の版。
const VERSION: u32 = 1;

/// ファイルの大きさの上限（バイト）。超えたら新しい方から半分を残す。
const MAX_BYTES: u64 = 8 << 20;

/// 値を伏せる引数の名前に含まれる語。
pub(crate) const SECRET_WORDS: [&str; 6] = [
    "password",
    "secret",
    "token",
    "key",
    "credential",
    "authorization",
];

/// 伏せた値の代わりに書く文字。
const HIDDEN: &str = "（伏せた）";
/// 引数の中の1つの文字の長さの上限（文字数）。
const VALUE_CHARS: usize = 120;
/// 引数の中の配列の件数の上限。
const ARRAY_ITEMS: usize = 10;

/// ファイルの1行。
#[derive(Debug, Serialize, Deserialize)]
struct Line {
    v: u32,
    #[serde(flatten)]
    call: McpCall,
}

/// 呼び出し1回の、記録の前の中身。
pub(crate) struct CallRecord<'a> {
    pub server: McpCallServer,
    pub caller: Option<String>,
    pub tool: &'a str,
    pub arguments: &'a Value,
    /// 失敗なら失敗の文。
    pub error: Option<&'a str>,
    /// 返却の本文。
    pub result: &'a str,
    pub started: Instant,
    /// 範囲の外だったので実行しなかったか。
    pub out_of_scope: bool,
}

#[derive(Debug, Default)]
struct Inner {
    /// 同じミリ秒の中の順番。
    last_ms: i64,
    seq: u32,
}

/// 履歴の書き手と読み手。
#[derive(Debug)]
pub(crate) struct McpCalls {
    /// `None` なら残さない（試験の一部）。
    file: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl McpCalls {
    pub(crate) fn open(file: PathBuf) -> Self {
        Self {
            file: Some(file),
            inner: Mutex::default(),
        }
    }

    /// 履歴のファイルを置いた場所（`<data_dir>`）。範囲の設定（`mcp-scopes.json`）も同じ場所に置く。
    pub(crate) fn data_dir(&self) -> Option<&std::path::Path> {
        self.file.as_deref().and_then(std::path::Path::parent)
    }

    /// 1回を残す。書けなくても道具の返事は止めない（標準エラーに書くだけ）。
    pub(crate) fn record(&self, now: Timestamp, record: CallRecord<'_>) {
        let Some(file) = &self.file else {
            return;
        };
        let elapsed = record.started.elapsed().as_millis();
        let mut inner = crate::service::lock(&self.inner);
        let ms = now_millis();
        if ms == inner.last_ms {
            inner.seq += 1;
        } else {
            inner.last_ms = ms;
            inner.seq = 0;
        }
        let call = McpCall {
            id: McpCallId(format!("mc-{ms:013}-{:04}", inner.seq)),
            at: now,
            server: record.server,
            caller: record.caller.filter(|caller| !caller.is_empty()),
            tool: clip(&redacted(record.tool), 64),
            arguments: summarize_arguments(record.arguments),
            failed: record.error.is_some(),
            error: record
                .error
                .map(|error| clip(&redacted(error), MCP_CALL_ERROR_CHARS as usize)),
            result_chars: u32::try_from(record.result.chars().count()).unwrap_or(u32::MAX),
            duration_ms: u32::try_from(elapsed).unwrap_or(u32::MAX),
            out_of_scope: record.out_of_scope,
        };
        if let Err(error) = append(file, &call) {
            eprintln!("deck-service: MCP の呼び出しの履歴を書けない: {error}");
        }
    }

    /// 新しい順に、絞り込みに合うものを返す。
    pub(crate) fn page(&self, query: &McpCallQuery, now: Timestamp) -> McpCallPage {
        let text = self
            .file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .unwrap_or_default();
        page_of(&text, query, now)
    }
}

impl crate::Service {
    /// `GET /v2/mcp-calls`。
    pub fn mcp_calls(&self, query: &McpCallQuery) -> McpCallPage {
        self.mcp_calls.page(query, self.clock.now())
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn append(file: &std::path::Path, call: &McpCall) -> std::io::Result<()> {
    let mut line = serde_json::to_string(&Line {
        v: VERSION,
        call: call.clone(),
    })
    .map_err(std::io::Error::other)?;
    line.push('\n');
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    out.write_all(line.as_bytes())?;
    drop(out);
    if std::fs::metadata(file)?.len() > MAX_BYTES {
        trim(file, MAX_BYTES / 2)?;
    }
    Ok(())
}

/// 新しい方から `keep` バイトまでを残して書き直す（一時のファイルに書いてから名前を替える）。
fn trim(file: &std::path::Path, keep: u64) -> std::io::Result<()> {
    let text = std::fs::read_to_string(file)?;
    let mut kept: Vec<&str> = Vec::new();
    let mut size = 0u64;
    for line in text.lines().rev() {
        size += line.len() as u64 + 1;
        if size > keep {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    let mut body = kept.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    let tmp = file.with_extension("jsonl.tmp");
    std::fs::write(&tmp, &body)?;
    std::fs::rename(&tmp, file)
}

fn page_of(text: &str, query: &McpCallQuery, now: Timestamp) -> McpCallPage {
    let calls: Vec<McpCall> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .map(|line| line.call)
        .collect();
    let limit = query
        .limit
        .unwrap_or(MCP_CALL_DEFAULT_LIMIT)
        .clamp(1, MCP_CALL_MAX_LIMIT) as usize;
    let callers: BTreeSet<String> = calls.iter().filter_map(|c| c.caller.clone()).collect();
    let tools: BTreeSet<String> = calls.iter().map(|c| c.tool.clone()).collect();
    let kept_since = calls.first().map(|call| call.at);
    // `before` の ID より後ろ（新しい方）は飛ばす。ID が見つからなければ（消えた古いもの）何も返さない。
    let end = match &query.before {
        Some(before) => calls
            .iter()
            .position(|call| &call.id == before)
            .unwrap_or(0),
        None => calls.len(),
    };
    let fits = |call: &&McpCall| {
        query.server.is_none_or(|server| call.server == server)
            && query
                .caller
                .as_ref()
                .is_none_or(|caller| call.caller.as_ref() == Some(caller))
            && query.tool.as_ref().is_none_or(|tool| &call.tool == tool)
            && query.failed.is_none_or(|failed| !failed || call.failed)
            && query
                .out_of_scope
                .is_none_or(|outside| !outside || call.out_of_scope)
    };
    let mut picked: Vec<McpCall> = calls[..end]
        .iter()
        .rev()
        .filter(fits)
        .take(limit + 1)
        .cloned()
        .collect();
    let has_more = picked.len() > limit;
    picked.truncate(limit);
    McpCallPage {
        generated_at: now,
        next_before: has_more
            .then(|| picked.last().map(|call| call.id.clone()))
            .flatten(),
        calls: picked,
        has_more,
        kept_since,
        callers: callers.into_iter().collect(),
        tools: tools.into_iter().collect(),
    }
}

/// 文字を `max` 文字までにする。切ったら「…」を足す。
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// 引数の要約。秘密らしい名前の値と、文字の中の鍵らしい文字列は伏せ、長い文字と配列は切り、全体も上限で切る。
pub(crate) fn summarize_arguments(arguments: &Value) -> String {
    match arguments {
        Value::Null => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        value => clip(
            &shrink(value).to_string(),
            MCP_CALL_ARGUMENTS_CHARS as usize,
        ),
    }
}

fn is_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| name.contains(word))
}

fn shrink(value: &Value) -> Value {
    match value {
        Value::String(text) => {
            let text = redacted(text);
            let count = text.chars().count();
            if count > VALUE_CHARS {
                let head: String = text.chars().take(VALUE_CHARS).collect();
                Value::String(format!("{head}…（全 {count} 文字）"))
            } else {
                Value::String(text)
            }
        }
        Value::Array(items) => {
            let mut out: Vec<Value> = items.iter().take(ARRAY_ITEMS).map(shrink).collect();
            if items.len() > ARRAY_ITEMS {
                out.push(Value::String(format!("…（全 {} 件）", items.len())));
            }
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(name, value)| {
                    let value = if is_secret(name) {
                        Value::String(HIDDEN.into())
                    } else {
                        shrink(value)
                    };
                    (redacted(name), value)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(
        calls: &McpCalls,
        server: McpCallServer,
        caller: Option<&str>,
        tool: &str,
        error: Option<&str>,
    ) {
        calls.record(
            at(),
            CallRecord {
                server,
                caller: caller.map(str::to_string),
                tool,
                arguments: &json!({ "project": "p" }),
                error,
                result: "結果",
                started: Instant::now(),
                out_of_scope: false,
            },
        );
    }

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000).unwrap()
    }

    impl McpCalls {
        fn page_at(&self, query: &McpCallQuery) -> McpCallPage {
            self.page(query, at())
        }
    }

    #[test]
    fn secrets_are_hidden_and_long_values_are_cut() {
        let long = "あ".repeat(300);
        let summary = summarize_arguments(&json!({
            "token": "abc",
            "Api_Key": { "nested": "x" },
            "nested": { "password": "pw", "text": long },
            "items": (0..15).collect::<Vec<_>>(),
        }));
        assert!(!summary.contains("abc"), "{summary}");
        assert!(!summary.contains("pw\""), "{summary}");
        assert!(!summary.contains("nested\":\"x"), "{summary}");
        assert!(summary.contains("（伏せた）"), "{summary}");
        assert!(summary.contains("全 300 文字"), "{summary}");
        assert!(summary.contains("全 15 件"), "{summary}");
        assert!(summary.chars().count() <= MCP_CALL_ARGUMENTS_CHARS as usize + 1);
    }

    /// 名前では秘密と分からない欄の中の鍵も残さない（#829）。長くて切られる所にまたがる鍵も同じ。
    #[test]
    fn secrets_inside_ordinary_values_are_hidden() {
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let straddling = format!("{} {secret}", "あ".repeat(110));
        let summary = summarize_arguments(&json!({
            "text": format!("この鍵で入って：{secret}"),
            "edits": straddling,
            "approval": secret,
            "choices": [secret],
            "nested": { "note": secret },
            "env": { secret.as_str(): "x" },
            // JSON を文字にした値では、改行が `\\n` の2文字になる。
            "json": json!({ "command": format!("export A=1\n{secret}") }).to_string(),
        }));
        assert!(!summary.contains("ghp_"), "{summary}");
        assert!(summary.contains("[伏字: GitHub のトークン]"), "{summary}");

        let dir = tempfile::tempdir().unwrap();
        let calls = McpCalls::open(dir.path().join(MCP_CALLS_FILE));
        let error = format!("「{secret}」という選択肢はない");
        record(
            &calls,
            McpCallServer::CloudAgent,
            None,
            "answer_attention",
            Some(&error),
        );
        // 型の違う引数の失敗の文は、値を逃がして写す。
        let error = format!(
            "invalid type: string {:?}, expected",
            format!("A\n{secret}")
        );
        record(
            &calls,
            McpCallServer::CloudAgent,
            None,
            "ask_user",
            Some(&error),
        );
        // 道具の名前は呼ぶ側が書いた文字（#920）。
        let tool = format!("tool {secret}");
        record(&calls, McpCallServer::CloudAgent, None, &tool, None);
        let text = std::fs::read_to_string(dir.path().join(MCP_CALLS_FILE)).unwrap();
        assert!(!text.contains("ghp_"), "{text}");
        assert!(text.contains("という選択肢はない"), "{text}");
        assert!(text.contains("tool [伏字: GitHub のトークン]"), "{text}");
    }

    #[test]
    fn empty_arguments_make_an_empty_summary() {
        assert_eq!(summarize_arguments(&Value::Null), "");
        assert_eq!(summarize_arguments(&json!({})), "");
    }

    #[test]
    fn calls_are_listed_newest_first_with_paging_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let calls = McpCalls::open(dir.path().join(MCP_CALLS_FILE));
        record(
            &calls,
            McpCallServer::Dot,
            Some("dot-a"),
            "deck_state",
            None,
        );
        record(
            &calls,
            McpCallServer::CloudAgent,
            Some("muse"),
            "send_to_dot",
            Some("だめ"),
        );
        record(
            &calls,
            McpCallServer::Dot,
            Some("dot-a"),
            "create_issue",
            None,
        );

        let all = calls.page_at(&McpCallQuery::default());
        let tools: Vec<&str> = all.calls.iter().map(|c| c.tool.as_str()).collect();
        assert_eq!(tools, ["create_issue", "send_to_dot", "deck_state"]);
        assert!(!all.has_more);
        assert_eq!(all.callers, ["dot-a", "muse"]);
        assert_eq!(all.tools, ["create_issue", "deck_state", "send_to_dot"]);
        assert_eq!(all.calls[1].error.as_deref(), Some("だめ"));
        assert!(all.calls[1].failed);
        assert_eq!(all.calls[0].result_chars, 2);
        assert_eq!(all.calls[0].arguments, r#"{"project":"p"}"#);

        let first = calls.page_at(&McpCallQuery {
            limit: Some(2),
            ..McpCallQuery::default()
        });
        assert_eq!(first.calls.len(), 2);
        assert!(first.has_more);
        let rest = calls.page_at(&McpCallQuery {
            before: first.next_before.clone(),
            ..McpCallQuery::default()
        });
        let tools: Vec<&str> = rest.calls.iter().map(|c| c.tool.as_str()).collect();
        assert_eq!(tools, ["deck_state"]);

        let dots = calls.page_at(&McpCallQuery {
            server: Some(McpCallServer::Dot),
            ..McpCallQuery::default()
        });
        assert_eq!(dots.calls.len(), 2);
        let failed = calls.page_at(&McpCallQuery {
            failed: Some(true),
            ..McpCallQuery::default()
        });
        assert_eq!(failed.calls.len(), 1);
        let muse = calls.page_at(&McpCallQuery {
            caller: Some("muse".into()),
            tool: Some("send_to_dot".into()),
            ..McpCallQuery::default()
        });
        assert_eq!(muse.calls.len(), 1);
    }

    #[test]
    fn unreadable_lines_are_skipped_and_ids_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MCP_CALLS_FILE);
        let calls = McpCalls::open(file.clone());
        for _ in 0..5 {
            record(&calls, McpCallServer::Duet, None, "deck_state", None);
        }
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"v\":2,\"server\":\"future\"}\nnot json\n");
        std::fs::write(&file, text).unwrap();
        let page = calls.page_at(&McpCallQuery::default());
        assert_eq!(page.calls.len(), 5);
        let ids: BTreeSet<_> = page.calls.iter().map(|c| c.id.0.clone()).collect();
        assert_eq!(ids.len(), 5);
        assert!(page.calls.iter().all(|c| c.caller.is_none()));
    }

    #[test]
    fn lines_from_before_the_scope_mark_still_read_as_inside() {
        // 範囲の印（#244）を足す前の版が書いた行。
        let old = r#"{"v":1,"id":"mc-0000000000001-0000","at":"2026-12-14T00:00:00Z","server":"dot","caller":"global","tool":"deck_state","arguments":"","failed":false,"result_chars":3,"duration_ms":1}"#;
        let page = page_of(old, &McpCallQuery::default(), at());
        assert_eq!(page.calls.len(), 1, "{page:?}");
        assert!(!page.calls[0].out_of_scope);
        let outside = page_of(
            old,
            &McpCallQuery {
                out_of_scope: Some(true),
                ..McpCallQuery::default()
            },
            at(),
        );
        assert!(outside.calls.is_empty());
    }

    #[test]
    fn a_large_file_keeps_its_newest_half() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MCP_CALLS_FILE);
        let calls = McpCalls::open(file.clone());
        for _ in 0..20 {
            record(
                &calls,
                McpCallServer::Dot,
                Some("dot-a"),
                "deck_state",
                None,
            );
        }
        let before = std::fs::read_to_string(&file).unwrap();
        let newest = before.lines().last().unwrap().to_string();
        let line_len = newest.len() as u64 + 1;
        trim(&file, line_len * 5).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert_eq!(after.lines().count(), 5);
        assert_eq!(after.lines().last().unwrap(), newest);
        assert!(!file.with_extension("jsonl.tmp").exists());
    }
}
