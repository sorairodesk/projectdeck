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
use serde_json::Value;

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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Reading {
    /// 印がない。
    #[default]
    Missing,
    /// 印はあるが、読めない。
    Broken,
    Report(WorkerReport),
}

impl Reading {
    /// `text` に付いた最後の報告を読む。
    pub(crate) fn of(text: &str) -> Self {
        if !text.contains(&format!("```{REPORT_TAG}")) {
            return Self::Missing;
        }
        deck_agent::fenced(text, REPORT_TAG)
            .pop()
            .and_then(|block| serde_json::from_str(block).ok())
            .and_then(|value| WorkerReport::read(&value))
            .map_or(Self::Broken, Self::Report)
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Broken => "broken",
            Self::Report(_) => "ok",
        }
    }

    pub(crate) fn report(&self) -> Option<&WorkerReport> {
        match self {
            Self::Report(report) => Some(report),
            Self::Missing | Self::Broken => None,
        }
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

/// 文か、文の並び。`{"command": …, "result": …}` の並びも受け取る。ほかの形は空にする。
fn texts(value: &Value) -> Vec<String> {
    let one = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => {
            let command = map.get("command")?.as_str()?;
            let result = map.get("result").and_then(Value::as_str).unwrap_or("");
            Some(format!("{command} → {result}"))
        }
        _ => None,
    };
    match value {
        Value::Array(items) => items.iter().filter_map(one).collect(),
        other => one(other).into_iter().collect(),
    }
}

impl WorkerReport {
    fn read(value: &Value) -> Option<Self> {
        let result = match value["result"].as_str()?.trim() {
            "done" => ReportResult::Done,
            "failed" => ReportResult::Failed,
            "question" => ReportResult::Question,
            _ => return None,
        };
        let asked = &value["question"];
        let ask = field(
            &texts(if asked.is_object() {
                &asked["ask"]
            } else {
                asked
            }),
            ASK_CHARS,
        );
        let none = ["", "なし", "特になし", "none"].contains(&ask.as_str());
        let question = (!none).then(|| Question {
            ask,
            options: field(&texts(&asked["options"]), OPTIONS_CHARS),
            recommended: field(&texts(&asked["recommended"]), RECOMMENDED_CHARS),
        });
        Some(Self {
            result,
            did: field(&texts(&value["did"]), DID_CHARS),
            checks: field(&texts(&value["checks"]), CHECKS_CHARS),
            left: field(&texts(&value["left"]), LEFT_CHARS),
            question,
        })
    }

    /// 開いた PR の結果を待っていても、bot に知らせるか。
    pub(crate) fn needs_dot(&self) -> bool {
        self.result != ReportResult::Done || self.question.is_some()
    }

    /// bot への知らせに載せる要点。結果のほかに何も書いていないか、質問の中身がなければ `None`
    /// （最後の返答を渡す）。
    pub(crate) fn points(&self) -> Option<String> {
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
struct Line<'a> {
    /// ターンが終わった時刻（UNIX 時刻の秒）。
    at: i64,
    session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<&'a TurnId>,
    tracks: &'a [TrackId],
    format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'a WorkerReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<NoticeChars>,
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
        let reading = self.current.remove(&turn.session).unwrap_or_default();
        let cut = matches!(
            turn.stop_reason.as_deref(),
            Some("interrupted" | "process_exited")
        );
        (!turn.is_error && !cut).then_some(reading)
    }

    /// 1ターンの結果を残す。残せなくても、知らせは止めない。
    pub(crate) fn record(
        &self,
        at: Timestamp,
        turn: &TurnFinished,
        tracks: &[TrackId],
        reading: &Reading,
        notice: Option<NoticeChars>,
    ) {
        let line = Line {
            at: at.unix_secs(),
            session: &turn.session,
            turn: turn.turn_id.as_ref(),
            tracks,
            format: reading.name(),
            report: reading.report(),
            notice,
        };
        if let Err(error) = append(&self.file, &line, MAX_BYTES) {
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
        .append(true)
        .open(file)?;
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

    fn read(json: &str) -> Reading {
        Reading::of(&format!("説明\n```{REPORT_TAG}\n{json}\n```"))
    }

    fn report(json: &str) -> WorkerReport {
        read(json).report().expect(json).clone()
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
        assert!(!report.needs_dot());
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
            assert_eq!(read(broken), Reading::Broken, "{broken}");
        }
        // 閉じていない囲み。
        let open = format!("```{REPORT_TAG}\n{{\"result\":\"done\"}}");
        assert_eq!(Reading::of(&open), Reading::Broken);
    }

    #[test]
    fn a_question_or_a_failure_needs_the_bot_and_an_empty_report_gives_no_points() {
        // 「できた」でも、質問があれば知らせる。空の質問は質問に数えない。
        assert!(report(r#"{"result":"done","did":"x","question":{"ask":"出す？"}}"#).needs_dot());
        assert!(report(r#"{"result":"done","did":"x","question":"出す？"}"#).needs_dot());
        for none in [" ", "なし", "none"] {
            let json = format!(r#"{{"result":"done","did":"x","question":{{"ask":"{none}"}}}}"#);
            assert!(!report(&json).needs_dot(), "{none}");
        }
        assert!(report(r#"{"result":"failed","left":"x"}"#).needs_dot());
        // 中身がなければ、要点でなく最後の返答を渡す。
        let bare = report(r#"{"result":"question","did":"x"}"#);
        assert!(bare.needs_dot());
        assert_eq!(bare.points(), None);
        assert_eq!(report(r#"{"result":"done"}"#).points(), None);
        assert_eq!(report(r#"{"result":"failed","did":""}"#).points(), None);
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
        for at in 0..100 {
            let line = Line {
                at,
                session: &session,
                turn: None,
                tracks: &[],
                format: "missing",
                report: None,
                notice: None,
            };
            append(&file, &line, 1_000).unwrap();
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
