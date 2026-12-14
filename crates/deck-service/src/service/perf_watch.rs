//! 表示の速さの見張り（#243 の残り）。週に1回、表示時間の記録（[`crate::perf`]）の直近7日を読み、
//! p95 が目標を超えた操作だけを携帯の通知（ntfy）で1通にまとめて知らせる。超えたものがなければ送らない。
//! CI では落とさない（知らせるだけ）。
//!
//! - 目標は p95 で、起動 [`STARTUP_BUDGET_MS`]（2 秒）、探す [`SEARCH_BUDGET_MS`]（200 ミリ秒）、
//!   画面を開く [`PAGE_BUDGET_MS`]（1 秒）。決めた理由は Web の `deck-web/src/perf_budget.rs` の説明。
//! - 記録が [`MIN_COUNT`]（20 回）未満の操作は、p95 が当てにならないので判定しない。
//!
//! 目標の表は3か所にある：Web の `deck-web/src/perf_budget.rs`、CLI の `deck-cli/src/perf.rs`、
//! ここ。変えるときは3つとも変える（deck-api の定数にまとめる段は #689）。
//!
//! 見たら（知らせることがなくても）、見た時刻を `<dot の記憶のフォルダ>/perf_watch.json` に残し、7日
//! たつまで見ない。通知を切っているときは見ずに待つ。おやすみモードの夜も、夜が明けるまで待つ。送れな
//! ければ次の見回りで送り直し、[`MAX_TRIES`] 回続けて送れなければその週は諦める（費用の見張り
//! `cost_watch.rs` と同じ決まり）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{PerfOp, PerfQuery, PerfReport};
use serde::{Deserialize, Serialize};

use super::*;

/// 見る間隔と、数える期間（7日）。
const WEEK_SECS: i64 = 7 * 86_400;
/// 数える日数。
const WEEK_DAYS: u32 = 7;
/// 起動の目標（ミリ秒）。Web・CLI の表と同じ値。
const STARTUP_BUDGET_MS: u32 = 2_000;
/// 探す（打ってから結果が描かれるまで）の目標（ミリ秒）。
const SEARCH_BUDGET_MS: u32 = 200;
/// 画面を開くときの目標（ミリ秒）。
const PAGE_BUDGET_MS: u32 = 1_000;
/// これより少ない回数しか記録がない操作は判定しない。
const MIN_COUNT: u32 = 20;
/// 1つの知らせに並べる件数の上限。
const MAX_LISTED: usize = 8;
/// 続けて送れなかったら、その週を諦める回数。
const MAX_TRIES: u32 = 3;

/// 操作の p95 の目標（ミリ秒）。
fn budget_ms(op: PerfOp) -> u32 {
    match op {
        PerfOp::Startup => STARTUP_BUDGET_MS,
        PerfOp::SearchResults => SEARCH_BUDGET_MS,
        _ => PAGE_BUDGET_MS,
    }
}

/// 操作の表示名（Web・CLI の表と同じ）。
fn label(op: PerfOp) -> &'static str {
    match op {
        PerfOp::Startup => "起動",
        PerfOp::SearchResults => "探す（結果が出るまで）",
        PerfOp::Home => "企画の一覧",
        PerfOp::Attention => "判断待ち",
        PerfOp::AttentionItem => "判断待ち1件",
        PerfOp::Works => "作業の看板",
        PerfOp::Reading => "Issue と PR の一覧",
        PerfOp::Work => "Issue と PR",
        PerfOp::Threads => "スレッドの一覧",
        PerfOp::Thread => "スレッド",
        PerfOp::Agents => "Agent",
        PerfOp::Session => "セッションの会話",
        PerfOp::Ideas => "Idea",
        PerfOp::Timeline => "全体の流れ",
        PerfOp::ProjectSettings => "企画の設定",
        PerfOp::Dot => "dot との会話",
        PerfOp::Activity => "動き",
        PerfOp::History => "進捗",
        PerfOp::Load => "稼働状況",
        PerfOp::Models => "モデルと推論",
        PerfOp::Notifications => "通知",
        PerfOp::Docs => "書類",
        PerfOp::Search => "探す（画面を開く）",
        PerfOp::QuickReplies => "定型文",
    }
}

/// 目標を超えた操作 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Over {
    pub op: PerfOp,
    pub count: u32,
    pub p95_ms: u32,
    pub budget_ms: u32,
}

/// 読み出しから、記録が [`MIN_COUNT`] 回以上で p95 が目標を超えた操作を、超えた割合の大きい順に拾う。
pub(crate) fn over_budget(report: &PerfReport) -> Vec<Over> {
    let mut over: Vec<Over> = report
        .ops
        .iter()
        .filter(|stats| stats.count >= MIN_COUNT)
        .filter_map(|stats| {
            let budget_ms = budget_ms(stats.op);
            (stats.p95_ms > budget_ms).then_some(Over {
                op: stats.op,
                count: stats.count,
                p95_ms: stats.p95_ms,
                budget_ms,
            })
        })
        .collect();
    // 超えた割合（p95 ÷ 目標）の大きい順。掛け算で比べて割り算の丸めを避ける。
    over.sort_by(|a, b| {
        (u64::from(b.p95_ms) * u64::from(a.budget_ms))
            .cmp(&(u64::from(a.p95_ms) * u64::from(b.budget_ms)))
    });
    over
}

/// 知らせの見出しと本文。超えたものがなければ `None`。
pub(crate) fn message(over: &[Over]) -> Option<(String, String)> {
    if over.is_empty() {
        return None;
    }
    let mut lines = vec![format!(
        "直近7日で p95 が目標を超えた操作 {} 件",
        over.len()
    )];
    lines.extend(over.iter().take(MAX_LISTED).map(|o| {
        format!(
            "・{}：p95 {}（目標 {}、{} 回）",
            label(o.op),
            ms(o.p95_ms),
            ms(o.budget_ms),
            o.count
        )
    }));
    if over.len() > MAX_LISTED {
        lines.push(format!("ほか {} 件", over.len() - MAX_LISTED));
    }
    lines.push("詳しくは Deck の「表示の速さ」の画面か `deck perf` で見られます。".into());
    Some(("Deck: 今週の表示の速さ".into(), lines.join("\n")))
}

/// ミリ秒を「1.23秒」か「850ms」にする（CLI の表示と同じ形）。
fn ms(value: u32) -> String {
    if value >= 1000 {
        format!("{}.{:02}秒", value / 1000, value % 1000 / 10)
    } else {
        format!("{value}ms")
    }
}

/// 見た時刻の覚え（`perf_watch.json`）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct WatchFile {
    last_run: Option<Timestamp>,
}

/// 速さの見張りの覚え。見張りだけが取り、持ったままほかのロックは取らない。
#[derive(Debug, Default)]
pub(crate) struct PerfWatch {
    path: Option<PathBuf>,
    file: WatchFile,
    /// 続けて送れなかった回数（メモリだけ）。
    failures: u32,
}

impl PerfWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `perf_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("perf_watch.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => WatchFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            failures: 0,
        }
    }

    /// 今、見る番か。前に見てから7日たったか、まだ一度も見ていなければ。
    fn due(&self, now: Timestamp) -> bool {
        self.file
            .last_run
            .is_none_or(|last| last.secs_until(now) >= WEEK_SECS)
    }

    /// 見終えた（送れた、知らせることがなかった、諦めた）。
    fn done(&mut self, now: Timestamp) {
        self.file.last_run = Some(now);
        self.failures = 0;
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_string_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 送れなかった。[`MAX_TRIES`] 回続いたら、その週は諦める。
    fn failed(&mut self, now: Timestamp) {
        self.failures += 1;
        if self.failures >= MAX_TRIES {
            self.done(now);
        }
    }
}

impl Service {
    /// 表示の速さの見張り。見回りから1分ごとに呼び、7日に1回だけ見て、目標を超えた操作があれば携帯に
    /// 1通知らせる（決まりはモジュールの説明）。
    pub fn perf_watch_tick(&self) {
        let now = self.clock.now();
        if !lock(&self.perf_watch).due(now) {
            return;
        }
        let Some(notifications) = self.notifications.get() else {
            return;
        };
        let Some(ntfy) = notifications.sender() else {
            return;
        };
        if self.is_overnight() {
            return;
        }
        let report = self.perf_report(&PerfQuery {
            days: Some(WEEK_DAYS),
        });
        let Some((title, text)) = message(&over_budget(&report)) else {
            lock(&self.perf_watch).done(now);
            return;
        };
        // 本文の形（topic と押したときに開く先）は送り先の設定に任せ、見出しと本文だけを差し替える。
        let mut body = ntfy.test_message();
        body["title"] = serde_json::Value::String(title);
        body["message"] = serde_json::Value::String(text);
        body["tags"] = serde_json::json!(["hourglass"]);
        body["priority"] = serde_json::json!(3);
        let result = ntfy.send(&body);
        if let Err(error) = &result {
            eprintln!("deck-service: 表示の速さの見張りの知らせを ntfy に送れなかった: {error}");
        }
        let sent = result.is_ok();
        notifications.record(now, false, result);
        let mut watch = lock(&self.perf_watch);
        if sent {
            watch.done(now);
        } else {
            watch.failed(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::PerfOpStats;

    use super::*;

    fn at(days: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + days * 86_400).unwrap()
    }

    fn stats(op: PerfOp, count: u32, p95_ms: u32) -> PerfOpStats {
        PerfOpStats {
            op,
            count,
            p50_ms: p95_ms / 2,
            p95_ms,
            max_ms: p95_ms + 100,
            narrow: 0,
        }
    }

    fn report(ops: Vec<PerfOpStats>) -> PerfReport {
        PerfReport {
            generated_at: at(7),
            days: WEEK_DAYS,
            ops,
        }
    }

    #[test]
    fn only_operations_over_budget_are_listed() {
        let over = over_budget(&report(vec![
            // 起動 2 秒の目標を超えた。
            stats(PerfOp::Startup, 30, 2_400),
            // 探す 200ms の目標を超えた（超えた割合が一番大きい）。
            stats(PerfOp::SearchResults, 50, 450),
            // 画面 1 秒の中。
            stats(PerfOp::Home, 40, 900),
            // ちょうど目標：超えていない。
            stats(PerfOp::Thread, 40, 1_000),
            // 探す（画面を開く）は画面の目標 1 秒で見る：300ms は中。
            stats(PerfOp::Search, 40, 300),
        ]));
        let ops: Vec<PerfOp> = over.iter().map(|o| o.op).collect();
        assert_eq!(ops, [PerfOp::SearchResults, PerfOp::Startup]);
        let (title, text) = message(&over).unwrap();
        assert_eq!(title, "Deck: 今週の表示の速さ");
        assert_eq!(
            text,
            "直近7日で p95 が目標を超えた操作 2 件\n\
             ・探す（結果が出るまで）：p95 450ms（目標 200ms、50 回）\n\
             ・起動：p95 2.40秒（目標 2.00秒、30 回）\n\
             詳しくは Deck の「表示の速さ」の画面か `deck perf` で見られます。"
        );
        assert!(!text.contains("企画の一覧"));
        assert!(!text.contains("スレッド"));
    }

    #[test]
    fn operations_with_fewer_than_twenty_samples_are_not_judged() {
        let over = over_budget(&report(vec![
            stats(PerfOp::Home, 19, 5_000),
            stats(PerfOp::Thread, 20, 1_500),
        ]));
        let ops: Vec<PerfOp> = over.iter().map(|o| o.op).collect();
        assert_eq!(ops, [PerfOp::Thread]);
    }

    #[test]
    fn nothing_is_sent_when_nothing_is_over() {
        assert_eq!(message(&over_budget(&report(Vec::new()))), None);
        assert_eq!(
            message(&over_budget(&report(vec![
                stats(PerfOp::Startup, 100, 1_900),
                stats(PerfOp::Home, 3, 9_000),
            ]))),
            None
        );
    }

    #[test]
    fn the_list_is_cut_after_eight_operations() {
        let ops: Vec<PerfOpStats> = PerfOp::ALL[2..12]
            .iter()
            .map(|op| stats(*op, 20, 1_500))
            .collect();
        let over = over_budget(&report(ops));
        assert_eq!(over.len(), 10);
        let (_, text) = message(&over).unwrap();
        assert_eq!(text.matches('・').count(), MAX_LISTED);
        assert!(text.contains("ほか 2 件"));
    }

    #[test]
    fn the_watch_waits_seven_days_and_remembers_it() {
        let dir = std::env::temp_dir().join(format!("deck-perf-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut watch = PerfWatch::open(&dir);
        assert!(watch.due(at(0)));
        watch.done(at(0));
        assert!(!watch.due(at(6)));
        let reopened = PerfWatch::open(&dir);
        assert!(!reopened.due(at(6)));
        assert!(reopened.due(at(7)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_send_is_retried_until_the_third_try() {
        let mut watch = PerfWatch::default();
        watch.failed(at(0));
        watch.failed(at(0));
        assert!(watch.due(at(0)));
        watch.failed(at(0));
        assert!(!watch.due(at(1)));
    }
}
