//! 費用の見張り（#229 の③）。週に1回、費用の台帳（[`super::costs`]）の数から次の2つを探し、あれば
//! 携帯の通知（ntfy）で1通にまとめて知らせる。bot には送らない。
//!
//! - 費用の割に進まない Track：直近7日に [`MIN_COST_MICRO_USD`]（$5）以上使ったのに、Track も、
//!   つないだ Issue・PR も7日のあいだ動いていないもの（Track の `updated_at` と、つないだ作業の
//!   `updated_at` で見る。列の移動も Track の更新になる）。Done としまった Track は除く。
//! - 急に増えた実行役：直近7日に $5 以上使い、その前の7日の [`SPIKE_RATIO`]（2）倍以上のもの。前の
//!   7日に使っていなかった実行役も入る。
//!
//! 見たら（知らせることがなくても）、見た時刻を `<dot の記憶のフォルダ>/cost_watch.json` に残し、7日
//! たつまで見ない。通知を切っているときは見ずに待つ。おやすみモードの夜も、夜が明けるまで待つ。送れな
//! ければ次の見回りで送り直し、[`MAX_TRIES`] 回続けて送れなければその週は諦める。数は今は定数にする
//! （設定にするのは後の段）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::*;

/// 見る間隔と、数える期間（7日）。
const WEEK_SECS: i64 = 7 * 86_400;
/// 知らせる目安の金額（$5、100万分の1ドル）。
const MIN_COST_MICRO_USD: i64 = 5_000_000;
/// 前の7日の何倍以上で「急に増えた」とするか。
const SPIKE_RATIO: i64 = 2;
/// 1つの知らせに並べる件数の上限（種類ごと）。
const MAX_LISTED: usize = 5;
/// 続けて送れなかったら、その週を諦める回数。
const MAX_TRIES: u32 = 3;

/// 費用の割に進まない Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdleTrack {
    pub label: String,
    pub cost_micro_usd: i64,
}

/// 急に増えた実行役 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spike {
    pub label: String,
    pub cost_micro_usd: i64,
    pub before_micro_usd: i64,
}

/// 見つけたもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Findings {
    pub idle_tracks: Vec<IdleTrack>,
    pub spikes: Vec<Spike>,
}

impl Findings {
    fn is_empty(&self) -> bool {
        self.idle_tracks.is_empty() && self.spikes.is_empty()
    }
}

/// 直近7日の台帳 `now` と、その前の7日の台帳 `before` から探す。`state` は Track と作業の動きを見るのに使う。
pub(crate) fn findings(now: &CostLedger, before: &CostLedger, state: &StoredState) -> Findings {
    let idle_tracks = now
        .by_track
        .iter()
        .filter(|row| row.tally.cost_micro_usd >= MIN_COST_MICRO_USD)
        .filter(|row| {
            let Some(track) = row
                .track
                .as_ref()
                .and_then(|id| state.tracks.iter().find(|t| &t.id == id))
            else {
                return false;
            };
            track.archived_at.is_none()
                && track.column != Column::Done
                && last_moved(track, state) < now.since
        })
        .map(|row| IdleTrack {
            label: row.label.clone(),
            cost_micro_usd: row.tally.cost_micro_usd,
        })
        .collect();
    let spikes = now
        .by_executor
        .iter()
        .filter(|row| row.tally.cost_micro_usd >= MIN_COST_MICRO_USD)
        .filter_map(|row| {
            let before_micro_usd = before
                .by_executor
                .iter()
                .find(|b| b.role == row.role && b.model == row.model)
                .map_or(0, |b| b.tally.cost_micro_usd);
            (row.tally.cost_micro_usd >= before_micro_usd.saturating_mul(SPIKE_RATIO)).then(|| {
                Spike {
                    label: row.label.clone(),
                    cost_micro_usd: row.tally.cost_micro_usd,
                    before_micro_usd,
                }
            })
        })
        .collect();
    Findings {
        idle_tracks,
        spikes,
    }
}

/// Track と、つないだ Issue・PR の作業が最後に動いた時刻。
fn last_moved(track: &Track, state: &StoredState) -> Timestamp {
    let linked = |work: &WorkSummary| {
        track.links.iter().any(|link| match &link.item {
            TrackItem::Issue(item) => {
                item.repo() == &work.work.repo && item.number() == work.work.issue
            }
            TrackItem::Pr(item) => {
                item.repo() == &work.work.repo
                    && work
                        .pr
                        .as_ref()
                        .is_some_and(|pr| pr.number == item.number().0)
            }
            TrackItem::Doc(_) => false,
        })
    };
    state
        .works
        .iter()
        .filter(|work| work.work.project == track.project && linked(work))
        .filter_map(|work| work.updated_at)
        .fold(track.updated_at, Timestamp::max)
}

/// 知らせの見出しと本文。見つけたものがなければ `None`。
pub(crate) fn message(found: &Findings) -> Option<(String, String)> {
    if found.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    if !found.idle_tracks.is_empty() {
        let listed: Vec<String> = found
            .idle_tracks
            .iter()
            .take(MAX_LISTED)
            .map(|t| format!("・{}（{}）", t.label, usd(t.cost_micro_usd)))
            .collect();
        lines.push(format!(
            "費用の割に7日動いていない Track {} 件",
            found.idle_tracks.len()
        ));
        lines.extend(listed);
        if found.idle_tracks.len() > MAX_LISTED {
            lines.push(format!("ほか {} 件", found.idle_tracks.len() - MAX_LISTED));
        }
    }
    if !found.spikes.is_empty() {
        lines.push(format!(
            "前の7日の2倍以上に増えた実行役 {} 件",
            found.spikes.len()
        ));
        lines.extend(found.spikes.iter().take(MAX_LISTED).map(|s| {
            format!(
                "・{}（{}、前の7日 {}）",
                s.label,
                usd(s.cost_micro_usd),
                usd(s.before_micro_usd)
            )
        }));
        if found.spikes.len() > MAX_LISTED {
            lines.push(format!("ほか {} 件", found.spikes.len() - MAX_LISTED));
        }
    }
    lines.push("金額は API の単価に直した目安です。".into());
    Some(("Deck: 今週の費用の見張り".into(), lines.join("\n")))
}

/// 100万分の1ドルを「$12.30」にする。
fn usd(micro: i64) -> String {
    let cents = (micro.max(0) + 5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// 見た時刻の覚え（`cost_watch.json`）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct WatchFile {
    last_run: Option<Timestamp>,
}

/// 費用の見張りの覚え。見張りだけが取り、持ったまま `inner` を取る。
#[derive(Debug, Default)]
pub(crate) struct CostWatch {
    path: Option<PathBuf>,
    file: WatchFile,
    /// 続けて送れなかった回数（メモリだけ）。
    failures: u32,
}

impl CostWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `cost_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("cost_watch.json");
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
}

impl Service {
    /// 費用の見張り。見回りから1分ごとに呼び、7日に1回だけ見て、あれば携帯に1通知らせる
    /// （決まりはモジュールの説明）。
    pub fn cost_watch_tick(&self) {
        let now = self.clock.now();
        if !lock(&self.cost_watch).due(now) {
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
        let found = match self.cost_findings(now) {
            Ok(found) => found,
            Err(error) => {
                eprintln!(
                    "deck-service: 費用の見張りで台帳を数えられない: {}",
                    error.message
                );
                return;
            }
        };
        let Some((title, text)) = message(&found) else {
            lock(&self.cost_watch).done(now);
            return;
        };
        // 本文の形（topic と押したときに開く先）は送り先の設定に任せ、見出しと本文だけを差し替える
        // （通知の本文を組み立てる push.rs には手を入れない）。
        let mut body = ntfy.test_message();
        body["title"] = text_value(title);
        body["message"] = text_value(text);
        body["tags"] = serde_json::json!(["moneybag"]);
        body["priority"] = serde_json::json!(3);
        let result = ntfy.send(&body);
        if let Err(error) = &result {
            eprintln!("deck-service: 費用の見張りの知らせを ntfy に送れなかった: {error}");
        }
        let sent = result.is_ok();
        notifications.record(now, false, result);
        let mut watch = lock(&self.cost_watch);
        if sent {
            watch.done(now);
        } else {
            watch.failures += 1;
            if watch.failures >= MAX_TRIES {
                watch.done(now);
            }
        }
    }

    /// 直近7日と、その前の7日の台帳から探す。
    fn cost_findings(&self, now: Timestamp) -> Result<Findings, ApiError> {
        let at = |secs: i64| {
            Timestamp::from_unix_secs(now.unix_secs() + secs)
                .ok_or_else(|| invalid("費用の見張りの期間が表せない"))
        };
        let (until, middle, start) = (at(1)?, at(1 - WEEK_SECS)?, at(1 - 2 * WEEK_SECS)?);
        let recent = self.work_cost_ledger(CostLedgerQuery {
            since: Some(middle),
            until: Some(until),
        })?;
        let before = self.work_cost_ledger(CostLedgerQuery {
            since: Some(start),
            until: Some(middle),
        })?;
        let state = lock(&self.inner).store.state()?;
        Ok(findings(&recent, &before, &state))
    }
}

fn text_value(text: String) -> serde_json::Value {
    serde_json::Value::String(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(days: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + days * 86_400).unwrap()
    }

    fn tally(cost_usd: i64) -> CostTally {
        CostTally {
            cost_micro_usd: cost_usd * 1_000_000,
            turns: 1,
            sessions: 1,
            ..CostTally::default()
        }
    }

    fn track_row(id: &str, cost_usd: i64) -> CostLedgerRow {
        CostLedgerRow {
            kind: CostLedgerRowKind::Track,
            label: format!("Track {id}"),
            project: Some(ProjectId("deck".into())),
            track: Some(TrackId(id.into())),
            role: None,
            model: None,
            tally: tally(cost_usd),
        }
    }

    fn executor_row(model: &str, cost_usd: i64) -> CostLedgerRow {
        CostLedgerRow {
            kind: CostLedgerRowKind::Executor,
            label: format!("作業 / {model}"),
            project: None,
            track: None,
            role: Some(SessionRole::Work),
            model: Some(model.into()),
            tally: tally(cost_usd),
        }
    }

    fn ledger(since: i64, tracks: Vec<CostLedgerRow>, executors: Vec<CostLedgerRow>) -> CostLedger {
        CostLedger {
            generated_at: at(14),
            since: at(since),
            until: at(since + 7),
            total: CostTally::default(),
            by_project: Vec::new(),
            by_track: tracks,
            by_executor: executors,
        }
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, column: Column, updated: i64, issue: u32) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("deck".into()),
            title: format!("Track {id}"),
            column,
            priority: None,
            tags: Vec::new(),
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(0),
            updated_at: at(updated),
            archived_at: None,
            after: Vec::new(),
            auto_start: None,
            lanes: Vec::new(),
            model: None,
        }
    }

    fn work(issue: u32, updated: i64) -> WorkSummary {
        WorkSummary {
            work: WorkRef {
                project: ProjectId("deck".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::InProgress,
            priority: None,
            tags: Vec::new(),
            pr: None,
            updated_at: Some(at(updated)),
            outside_author: None,
            triage: None,
        }
    }

    #[test]
    fn idle_tracks_cost_enough_and_did_not_move() {
        let state = StoredState {
            tracks: vec![
                // 7日前より前から動いていない：知らせる。
                track("idle", Column::InProgress, 3, 1),
                // Track は止まっているが、つないだ Issue が動いた：知らせない。
                track("issue-moved", Column::InProgress, 3, 2),
                // 列を動かした：知らせない。
                track("moved", Column::Preview, 10, 3),
                // Done：知らせない。
                track("done", Column::Done, 3, 4),
                // $5 未満：知らせない。
                track("cheap", Column::InProgress, 3, 5),
            ],
            works: vec![work(1, 2), work(2, 9)],
            ..StoredState::default()
        };
        let now = ledger(
            7,
            vec![
                track_row("idle", 12),
                track_row("issue-moved", 12),
                track_row("moved", 12),
                track_row("done", 12),
                track_row("cheap", 4),
            ],
            Vec::new(),
        );
        let found = findings(&now, &ledger(0, Vec::new(), Vec::new()), &state);
        assert_eq!(
            found.idle_tracks,
            vec![IdleTrack {
                label: "Track idle".into(),
                cost_micro_usd: 12_000_000
            }]
        );
        assert!(found.spikes.is_empty());
    }

    #[test]
    fn spikes_are_twice_the_week_before_and_at_least_five_dollars() {
        let now = ledger(
            7,
            Vec::new(),
            vec![
                executor_row("opus", 20),
                executor_row("sonnet", 9),
                executor_row("new", 6),
                executor_row("small", 4),
            ],
        );
        let before = ledger(
            0,
            Vec::new(),
            vec![
                executor_row("opus", 10),
                executor_row("sonnet", 5),
                executor_row("small", 1),
            ],
        );
        let found = findings(&now, &before, &StoredState::default());
        let labels: Vec<_> = found.spikes.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["作業 / opus", "作業 / new"]);
        assert_eq!(found.spikes[1].before_micro_usd, 0);
    }

    #[test]
    fn the_message_lists_both_kinds_or_nothing() {
        assert_eq!(message(&Findings::default()), None);
        let found = Findings {
            idle_tracks: vec![IdleTrack {
                label: "看板の札".into(),
                cost_micro_usd: 12_300_000,
            }],
            spikes: vec![Spike {
                label: "作業 / opus".into(),
                cost_micro_usd: 20_000_000,
                before_micro_usd: 6_000_000,
            }],
        };
        let (title, text) = message(&found).unwrap();
        assert_eq!(title, "Deck: 今週の費用の見張り");
        assert_eq!(
            text,
            "費用の割に7日動いていない Track 1 件\n・看板の札（$12.30）\n\
             前の7日の2倍以上に増えた実行役 1 件\n・作業 / opus（$20.00、前の7日 $6.00）\n\
             金額は API の単価に直した目安です。"
        );
    }

    #[test]
    fn the_watch_runs_once_a_week_and_remembers_it() {
        let dir = std::env::temp_dir().join(format!("deck-cost-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut watch = CostWatch::open(&dir);
        assert!(watch.due(at(0)));
        watch.done(at(0));
        assert!(!watch.due(at(6)));
        let reopened = CostWatch::open(&dir);
        assert!(!reopened.due(at(6)));
        assert!(reopened.due(at(7)));
        let _ = fs::remove_dir_all(&dir);
    }
}
