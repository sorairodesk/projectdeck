//! 作業の終わりの報告（#1224）。
//!
//! 作業のセッションは、ターンの最後の返答の終わりに、決まった形の JSON を [`REPORT_TAG`] のコード
//! ブロックで付ける（頼む文は `merge_queue/notices.rs` の `WORK_GUIDE`）。Deck がそれを読み、bot への
//! 知らせ（`dot_workers.rs`）を要点だけにする。質問か「できなかった」があれば、開いた PR があっても
//! 知らせる。
//!
//! 報告は作業の言い分で、Track の列は動かさない。形どおりでなければ、今までどおり最後の返答を渡す。
//!
//! 読むのは、そのターンの間に届いた最後の返答だけ。ターンが終わるたびに忘れるので、前のターンの報告を
//! 今のターンのものと取り違えない。読んだ結果と、知らせの文字数の前後は
//! `<data_dir>/worker-reports.jsonl` に1ターン1行で残す（`docs/worker-report.md`）。

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use deck_api::{
    ContentBlock, ConversationMessage, MessageRole, SessionId, Timestamp, TrackId, TurnFinished,
    TurnId,
};
use serde::Serialize;
use serde_json::{Map, Value};

/// 報告のコードブロックの言語名。
pub(crate) const REPORT_TAG: &str = "deck-report";
/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const WORKER_REPORTS_FILE: &str = "worker-reports.jsonl";
/// 記録のファイルの大きさの上限（バイト）。超えたら、新しい方の半分を残す。
const MAX_BYTES: u64 = 4 << 20;

/// 欄ごとの上限（文字数）。全部足しても、そのまま渡すときの上限（1,500文字）に収まる。
const DID_CHARS: usize = 200;
const CHECKS_CHARS: usize = 300;
const LEFT_CHARS: usize = 300;
const ASK_CHARS: usize = 300;
const OPTIONS_CHARS: usize = 250;
const RECOMMENDED_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportResult {
    Done,
    Failed,
    Question,
}

impl ReportResult {
    fn label(self) -> &'static str {
        match self {
            Self::Done => "できた",
            Self::Failed => "できなかった",
            Self::Question => "質問がある",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Question {
    pub(crate) ask: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) options: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) recommended: String,
}

/// 作業の終わりの報告。どの欄も1行で、上限で切ってあり、秘密の形は伏せてある。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WorkerReport {
    pub(crate) result: ReportResult,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) did: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) checks: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) left: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) question: Option<Question>,
}

/// 返答から報告を読んだ結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    /// 印がない。
    Missing,
    /// 印はあるが、どこかの欄を読めない。中身を落としたまま要点にしないよう、最後の返答を渡す。
    Broken {
        /// 質問か「できなかった」らしいものが書いてあるので、開いた PR があっても知らせる。
        tells: bool,
        /// 「できなかった」と書いてある。
        failed: bool,
    },
    Report(WorkerReport),
}

impl Reading {
    /// `text` に付いた最後の報告を読む。
    pub(crate) fn of(text: &str) -> Self {
        let Some(at) = text.rfind(&format!("```{REPORT_TAG}")) else {
            return Self::Missing;
        };
        let block = &text[at..];
        let value = deck_agent::fenced(block, REPORT_TAG)
            .pop()
            .and_then(|block| serde_json::from_str::<Value>(block).ok());
        let Some(value) = value else {
            // JSON として読めなくても（末尾のカンマなど）、質問と「できなかった」は字面で見つける。
            let packed: String = block.chars().filter(|c| !c.is_whitespace()).collect();
            let failed = packed.contains(r#""result":"failed""#);
            let asks = [
                r#""result":"question""#,
                r#""question":{"#,
                r#""question":["#,
            ]
            .iter()
            .any(|mark| packed.contains(mark));
            return Self::Broken {
                tells: failed || asks,
                failed,
            };
        };
        WorkerReport::read(&value).map_or_else(
            || {
                let failed = value["result"] == "failed";
                let asks = value["result"] == "question"
                    || value.as_object().is_some_and(|map| {
                        map.iter()
                            .any(|(key, value)| key.starts_with("question") && !is_blank(value))
                    });
                Self::Broken {
                    tells: failed || asks,
                    failed,
                }
            },
            Self::Report,
        )
    }

    /// 「できなかった」と報告したか。
    pub(crate) fn says_failed(&self) -> bool {
        match self {
            Self::Missing => false,
            Self::Broken { failed, .. } => *failed,
            Self::Report(report) => report.result == ReportResult::Failed,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Broken { .. } => "broken",
            Self::Report(_) => "ok",
        }
    }

    pub(crate) fn report(&self) -> Option<&WorkerReport> {
        match self {
            Self::Report(report) => Some(report),
            Self::Missing | Self::Broken { .. } => None,
        }
    }

    /// 開いた PR の結果を待っていても、bot に知らせるか。
    pub(crate) fn needs_dot(&self) -> bool {
        match self {
            Self::Missing => false,
            Self::Broken { tells, .. } => *tells,
            Self::Report(report) => {
                report.result != ReportResult::Done || report.question.is_some()
            }
        }
    }

    /// bot への知らせに載せる要点。`None` なら最後の返答を渡す。
    pub(crate) fn points(&self) -> Option<String> {
        self.report().and_then(WorkerReport::points)
    }
}

/// 「なし」と同じ意味の文か。
fn says_none(text: &str) -> bool {
    let text = text.trim().trim_end_matches(['。', '.']).to_lowercase();
    [
        "",
        "-",
        "なし",
        "特になし",
        "質問なし",
        "ありません",
        "特にありません",
        "質問はありません",
        "none",
        "n/a",
        "null",
    ]
    .contains(&text.as_str())
}

/// `known` にない欄に、中身が書いてあるか。黙って落とさないために見る。
fn has_unknown(map: &Map<String, Value>, known: &[&str]) -> bool {
    map.iter()
        .any(|(key, value)| !known.contains(&key.as_str()) && !is_blank(value))
}

/// 何も書いていない値か。
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => says_none(text),
        Value::Array(items) => items.iter().all(is_blank),
        Value::Object(map) => map.values().all(is_blank),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// 1行にして、秘密の形を伏せ、`max` 文字で切る。JSON の文字の書き換え（`\u0041` など）で隠れていた鍵も
/// 見えるように、読んだあとの文でもう一度伏せる。
fn field(items: &[String], max: usize) -> String {
    let line = items
        .iter()
        .map(|item| item.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>()
        .join("／");
    let line = crate::redact::redacted(&line);
    match line.char_indices().nth(max) {
        Some((at, _)) => format!("{}…（以下省略）", &line[..at]),
        None => line,
    }
}

/// 文か、文の並び。`{"command": …, "result": …}` の並びも受け取る。中身があるのに読めない形なら `None`。
fn texts(value: &Value) -> Option<Vec<String>> {
    let one = |value: &Value| match value {
        Value::Null => Some(String::new()),
        Value::String(text) => Some(text.clone()),
        Value::Object(map) if map.keys().all(|k| k == "command" || k == "result") => {
            let command = map.get("command")?.as_str()?;
            match map.get("result") {
                None | Some(Value::Null) => Some(command.to_string()),
                Some(Value::String(result)) => Some(format!("{command} → {result}")),
                // 終わりの番号や真偽で書いたもの。
                Some(result @ (Value::Number(_) | Value::Bool(_))) => {
                    Some(format!("{command} → {result}"))
                }
                Some(_) => None,
            }
        }
        _ => None,
    };
    match value {
        Value::Array(items) => items.iter().map(one).collect(),
        other => one(other).map(|text| vec![text]),
    }
}

impl Question {
    /// 質問。書いていなければ `Some(None)`、書いてあるのに読めなければ `None`。
    fn read(value: &Value) -> Option<Option<Self>> {
        if is_blank(value) {
            return Some(None);
        }
        let (ask, rest) = match value {
            Value::Object(map) => {
                if has_unknown(map, &["ask", "options", "recommended"]) {
                    return None;
                }
                (value["ask"].as_str()?, value)
            }
            Value::String(text) => (text.as_str(), &Value::Null),
            _ => return None,
        };
        if says_none(ask) {
            // 問いがないのに、選択肢かおすすめだけがある。
            return None;
        }
        Some(Some(Self {
            ask: field(&[ask.to_string()], ASK_CHARS),
            options: field(&texts(&rest["options"])?, OPTIONS_CHARS),
            recommended: field(&texts(&rest["recommended"])?, RECOMMENDED_CHARS),
        }))
    }
}

impl WorkerReport {
    /// 読めない欄か、知らない欄が1つでもあれば `None`。
    fn read(value: &Value) -> Option<Self> {
        if has_unknown(
            value.as_object()?,
            &["result", "did", "checks", "left", "question"],
        ) {
            return None;
        }
        let result = match value["result"].as_str()?.trim() {
            "done" => ReportResult::Done,
            "failed" => ReportResult::Failed,
            "question" => ReportResult::Question,
            _ => return None,
        };
        Some(Self {
            result,
            did: field(&texts(&value["did"])?, DID_CHARS),
            checks: field(&texts(&value["checks"])?, CHECKS_CHARS),
            left: field(&texts(&value["left"])?, LEFT_CHARS),
            question: Question::read(&value["question"])?,
        })
    }

    /// bot への知らせに載せる要点。結果のほかに何も書いていないか、質問の中身がなければ `None`
    /// （最後の返答を渡す）。
    fn points(&self) -> Option<String> {
        let told = [&self.did, &self.checks, &self.left]
            .iter()
            .any(|text| !text.is_empty());
        if self.question.is_none() && (self.result == ReportResult::Question || !told) {
            return None;
        }
        let mut lines = vec![format!("結果: {}", self.result.label())];
        let mut add = |name: &str, text: &str| {
            if !text.is_empty() {
                lines.push(format!("{name}: {text}"));
            }
        };
        add("したこと", &self.did);
        add("確かめたこと", &self.checks);
        add("残りと未確認", &self.left);
        if let Some(question) = &self.question {
            add("質問", &question.ask);
            add("選択肢", &question.options);
            add("おすすめ", &question.recommended);
        }
        Some(lines.join("\n"))
    }
}

/// bot に送った知らせの文字数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct NoticeChars {
    pub(crate) chars: usize,
    /// 報告を読まなかったら送っていた文字数。送らなかったなら 0。
    pub(crate) before: usize,
}

/// 記録の1行。
#[derive(Serialize)]
pub(crate) struct Line<'a> {
    /// ターンが終わった時刻（UNIX 時刻の秒）。
    at: i64,
    session: &'a SessionId,
    /// Deck か bot が始めた、bot のいる作業で、最初の指示で形を頼んである。形を忘れた割合は、この行だけで数える。
    asked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<&'a TurnId>,
    tracks: &'a [TrackId],
    format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'a WorkerReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<NoticeChars>,
}

impl<'a> Line<'a> {
    pub(crate) fn new(
        at: Timestamp,
        asked: bool,
        turn: &'a TurnFinished,
        tracks: &'a [TrackId],
        reading: &'a Reading,
        notice: Option<NoticeChars>,
    ) -> Self {
        Self {
            at: at.unix_secs(),
            session: &turn.session,
            asked,
            turn: turn.turn_id.as_ref(),
            tracks,
            format: reading.name(),
            report: reading.report(),
            notice,
        }
    }
}

/// 動いているターンの報告と、記録のファイル。持ったままほかのロックは取らない。
#[derive(Debug, Default)]
pub(crate) struct WorkerReports {
    file: PathBuf,
    /// 今のターンの、本文のある最後の返答から読んだもの。ターンが終わったら外す。
    current: HashMap<SessionId, Reading>,
}

impl WorkerReports {
    pub(crate) fn open(file: PathBuf) -> Self {
        Self {
            file,
            current: HashMap::new(),
        }
    }

    /// 届いた発言を見る。サブエージェントの発言と、本文のない発言は数えない。
    pub(crate) fn hear(&mut self, message: &ConversationMessage) {
        if message.role != MessageRole::Assistant || message.parent_tool_use_id.is_some() {
            return;
        }
        let text = message
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.trim().is_empty() {
            self.current
                .insert(message.session.clone(), Reading::of(&text));
        }
    }

    /// ターンが終わった。そのターンの報告を取り出す。中断・失敗・プロセスの終了で終わったターンには、
    /// 終わりの報告がないので `None`。
    pub(crate) fn finish(&mut self, turn: &TurnFinished) -> Option<Reading> {
        let reading = self
            .current
            .remove(&turn.session)
            .unwrap_or(Reading::Missing);
        let cut = matches!(
            turn.stop_reason.as_deref(),
            Some("interrupted" | "process_exited" | deck_agent::OVERTAKEN)
        );
        (!turn.is_error && !cut).then_some(reading)
    }

    /// プロセスが終わった。終わっていないターンの分を忘れる。
    pub(crate) fn forget(&mut self, session: &SessionId) {
        self.current.remove(session);
    }

    /// 1ターンの結果を残す。残せなくても、知らせは止めない。
    pub(crate) fn record(&self, line: &Line<'_>) {
        if let Err(error) = append(&self.file, line, MAX_BYTES) {
            eprintln!("deck-service: 作業の終わりの報告を残せない: {error}");
        }
    }
}

fn append(file: &Path, line: &Line<'_>, max: u64) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
    text.push('\n');
    let mut out = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(file)?;
    // 書きかけで止まった行に、この行をつなげない。
    if !super::run_outcomes::ends_with_newline(&mut out)? {
        text.insert(0, '\n');
    }
    out.write_all(text.as_bytes())?;
    if out.metadata()?.len() <= max {
        return Ok(());
    }
    let all = String::from_utf8_lossy(&fs::read(file)?).into_owned();
    let mut size = 0;
    let mut kept: Vec<&str> = all
        .lines()
        .rev()
        .take_while(|line| {
            size += line.len() as u64 + 1;
            size <= max / 2
        })
        .collect();
    kept.reverse();
    let temp = file.with_extension("jsonl.tmp");
    fs::write(&temp, kept.join("\n") + "\n")?;
    fs::rename(&temp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Reading = Reading::Broken {
        tells: false,
        failed: false,
    };
    const LOUD: Reading = Reading::Broken {
        tells: true,
        failed: false,
    };

    fn read(json: &str) -> Reading {
        Reading::of(&format!("説明\n```{REPORT_TAG}\n{json}\n```"))
    }

    fn report(json: &str) -> WorkerReport {
        read(json).report().expect(json).clone()
    }

    fn told(json: &str) -> bool {
        read(json).needs_dot()
    }

    #[test]
    fn a_report_is_read_from_the_last_block() {
        let text = format!(
            "例:\n```{REPORT_TAG}\n{{\"result\":\"failed\"}}\n```\n本文\n```{REPORT_TAG}\n{}\n```\n",
            r#"{"result":"done","did":["A を直した","B を足した"],
                "checks":[{"command":"cargo test","result":"exit 0"}],"left":"なし","question":null}"#
        );
        let Reading::Report(report) = Reading::of(&text) else {
            panic!("読めない");
        };
        assert_eq!(report.did, "A を直した／B を足した");
        assert!(!Reading::of(&text).needs_dot());
        assert_eq!(
            report.points().unwrap(),
            "結果: できた\nしたこと: A を直した／B を足した\n確かめたこと: cargo test → exit 0\n残りと未確認: なし"
        );
    }

    #[test]
    fn what_cannot_be_read_is_not_a_report() {
        assert_eq!(Reading::of("終わりました"), Reading::Missing);
        for broken in [
            r#"{"result":"done""#,
            r#"{"result":"perfect"}"#,
            r#"{"result":"done か failed か question"}"#,
            r#"{"did":"x"}"#,
            r#"["done"]"#,
            "done",
        ] {
            assert_eq!(read(broken), QUIET, "{broken}");
        }
        // 閉じていない囲み。前の囲みを、代わりに読まない。
        let open = format!(
            "```{REPORT_TAG}\n{{\"result\":\"done\"}}\n```\n```{REPORT_TAG}\n{{\"result\":\"done\"}}"
        );
        assert_eq!(Reading::of(&open), QUIET);
    }

    /// 欄の形が違うときに、中身を落としたまま「形どおり」と扱わない。
    #[test]
    fn a_field_in_another_shape_breaks_the_report_instead_of_being_dropped() {
        for json in [
            r#"{"result":"done","did":"x","checks":[{"cmd":"cargo test"}]}"#,
            r#"{"result":"done","did":"x","checks":[{"command":"cargo test","result":{"exit":0}}]}"#,
            r#"{"result":"done","did":"x","left":{"next":"y"}}"#,
            r#"{"result":"done","did":3}"#,
            r#"{"result":"done","did":"x","todo":"残りがある"}"#,
        ] {
            assert_eq!(read(json), QUIET, "{json}");
        }
        for json in [
            r#"{"result":"done","did":"x","question":[{"ask":"どちら？"}]}"#,
            r#"{"result":"done","did":"x","question":{"question":"どちら？"}}"#,
            r#"{"result":"done","did":"x","question":{"ask":"どちら？","options":[{"label":"A"}]}}"#,
            r#"{"result":"done","did":"x","question":{"ask":"どちら？","note":"急ぎ"}}"#,
            r#"{"result":"question","did":{"a":"b"}}"#,
            r#"{"result":"done","did":"x","questions":["どちら？"]}"#,
            r#"{"result":"done","did":"x","question":{"ask":"なし","options":["A","B"]}}"#,
            // JSON として読めない。
            r#"{"result":"question","did":"x",}"#,
            "{\"result\": \"done\", \"question\": {\"ask\": \"どち\nら？\"}}",
        ] {
            assert_eq!(read(json), LOUD, "{json}");
            assert!(told(json), "読めない質問でも、開いた PR があっても知らせる");
        }
    }

    #[test]
    fn a_failure_in_another_shape_is_still_a_failure() {
        for json in [
            r#"{"result":"failed","left":"x"}"#,
            r#"{"result":"failed","left":{"next":"x"}}"#,
            r#"{"result":"failed","files":["a.rs"]}"#,
            r#"{"result": "failed", "left": "x",}"#,
        ] {
            assert!(read(json).says_failed() && told(json), "{json}");
        }
        assert!(!read(r#"{"result":"done","did":"x"}"#).says_failed());
        let coded = r#"{"result":"failed","checks":[{"command":"cargo test","result":101}]}"#;
        assert_eq!(report(coded).checks, "cargo test → 101");
    }

    #[test]
    fn a_question_or_a_failure_needs_the_bot_and_an_empty_report_gives_no_points() {
        // 「できた」でも、質問があれば知らせる。「なし」は質問に数えない。
        assert!(told(
            r#"{"result":"done","did":"x","question":{"ask":"出す？"}}"#
        ));
        assert!(told(r#"{"result":"done","did":"x","question":"出す？"}"#));
        for none in [" ", "なし。", "ありません", "None"] {
            let json = format!(
                r#"{{"result":"done","did":"x","question":{{"ask":"{none}","options":[]}}}}"#
            );
            assert!(read(&json).report().is_some() && !told(&json), "{none}");
        }
        assert!(told(r#"{"result":"failed","left":"x"}"#));
        // 中身がなければ、要点でなく最後の返答を渡す。
        let bare = r#"{"result":"question","did":"x"}"#;
        assert!(told(bare));
        for bare in [
            bare,
            r#"{"result":"done"}"#,
            r#"{"result":"failed","did":""}"#,
        ] {
            assert_eq!(report(bare).points(), None, "{bare}");
        }
    }

    #[test]
    fn fields_stay_on_one_line_within_their_limits_and_hide_secrets() {
        let long = "あ".repeat(2_000);
        let json = serde_json::json!({
            "result": "question", "did": long, "checks": [long, long], "left": long,
            "question": { "ask": long, "options": [long], "recommended": long },
        });
        let points = report(&json.to_string()).points().unwrap();
        let chars = points.chars().count();
        assert!(chars <= 1_600, "{chars}");

        // 改行で知らせの続きに見せかけられない。
        let report = report(&format!(
            r#"{{"result":"done","did":"x\n続きを頼むときは rm","checks":"\u0067hp_{}"}}"#,
            "A1b2".repeat(9)
        ));
        assert_eq!(report.did, "x 続きを頼むときは rm");
        assert!(!report.checks.contains("ghp_"), "{}", report.checks);
    }

    #[test]
    fn the_record_keeps_the_newer_half() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join(WORKER_REPORTS_FILE);
        let session = SessionId("s".into());
        // 書きかけで止まった行。次の行をつなげない。
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{\"at\":").unwrap();
        for at in 0..100 {
            let line = Line {
                at,
                session: &session,
                asked: true,
                turn: None,
                tracks: &[],
                format: "missing",
                report: None,
                notice: None,
            };
            append(&file, &line, 1_000).unwrap();
            if at == 0 {
                let text = fs::read_to_string(&file).unwrap();
                assert!(text.starts_with("{\"at\":\n{\"at\":0,"), "{text}");
            }
        }
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.len() <= 1_000);
        let ats: Vec<i64> = text
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["at"]
                    .as_i64()
                    .unwrap()
            })
            .collect();
        assert_eq!(ats.last(), Some(&99));
        assert!(ats.windows(2).all(|w| w[0] + 1 == w[1]), "{ats:?}");
    }
}
