//! Deck と bot が作業を始めた・待たせた・やめた記録（`<data_dir>/start-log.jsonl`）と、その集計
//! （`GET /v2/start-stats`、#484）。
//!
//! - 1件1行。**変わり目だけ**を書く：待ち始めたかわけが変わった（`waited`）、始めた（`started`。待たずに始めたものも）、
//!   始めずにやめた（`dropped`）。指示の本文と、断りの文は書かない。
//! - [`MAX_BYTES`] を超えたら、新しいほうの半分を残す。読めない行は飛ばす（行の形を変えても、前の版が止まらない
//!   ように）。
//! - 待った時間は、始めたかやめた行にわけごとの内訳で書く。集計はその行だけを数えるので、期間の前に待ち始めた分も、
//!   始めた日に入る。
//!
//! 書くのは `start_round.rs`。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use deck_api::*;
use serde::{Deserialize, Deserializer, Serialize};

use super::pause_record::Blocked;
use super::start_gate::{count_by_project, running, start_order};
use super::start_round::waits_auto;
use super::start_waits::{WaitedBy, known};
use super::{Service, internal, invalid, lock};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const START_LOG_FILE: &str = "start-log.jsonl";

/// ファイルの大きさの上限（バイト）。
const MAX_BYTES: u64 = 4 << 20;

/// 行の形の版。
const VERSION: u32 = 1;

const DAY_SECS: i64 = 24 * 60 * 60;

/// どの道で始めたか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StartVia {
    /// 前の Track か区画を待つ、自動の開始。
    Auto,
    /// bot の頼み。
    Bot,
    /// 利用枠が切れて止まった作業を、次のアカウントで続けた（#683）。
    Move,
}

/// 記録の1行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    v: u32,
    at: Timestamp,
    project: ProjectId,
    track: TrackId,
    #[serde(flatten)]
    what: StartEvent,
}

/// 変わり目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum StartEvent {
    /// 待ち始めたか、わけが変わった。
    Waited {
        reason: StartWait,
        /// 企画の上限で待たせたときの、動いている数と上限。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_running: Option<u32>,
        /// 利用枠が戻る時刻。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        back_at: Option<Timestamp>,
    },
    Started {
        #[serde(
            default,
            deserialize_with = "known",
            skip_serializing_if = "Option::is_none"
        )]
        via: Option<StartVia>,
        session: SessionId,
        /// わけごとの、待った秒数。待たなければ空。
        #[serde(
            default,
            deserialize_with = "known_reasons",
            skip_serializing_if = "BTreeMap::is_empty"
        )]
        waited: WaitedBy,
    },
    Dropped {
        #[serde(
            default,
            deserialize_with = "known",
            skip_serializing_if = "Option::is_none"
        )]
        reason: Option<StartDrop>,
        #[serde(
            default,
            deserialize_with = "known_reasons",
            skip_serializing_if = "BTreeMap::is_empty"
        )]
        waited: WaitedBy,
    },
}

/// あとの版が足したわけは、その分だけ落とす。行ごと落とすと、始めた数が減る。
fn known_reasons<'de, D: Deserializer<'de>>(input: D) -> Result<WaitedBy, D::Error> {
    let raw = BTreeMap::<String, u64>::deserialize(input)?;
    let known = |(name, secs)| {
        let reason = serde_json::from_value(serde_json::Value::String(name)).ok()?;
        Some((reason, secs))
    };
    Ok(raw.into_iter().filter_map(known).collect())
}

/// 1行足す。`max` を超えたら、新しいほうの半分を残す。
pub(super) fn append(file: &Path, line: &impl Serialize, max: u64) -> io::Result<()> {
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

/// 1つの企画の、期間の中の数。
#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    started: u32,
    waited: u32,
    dropped: u32,
    /// わけごとの、待った作業の数と秒数。
    reasons: BTreeMap<StartWait, (u32, u64)>,
}

impl Counts {
    fn add_waited(&mut self, waited: &WaitedBy) {
        for (reason, secs) in waited {
            let (count, total) = self.reasons.entry(*reason).or_default();
            *count += 1;
            *total = total.saturating_add(*secs);
        }
    }
}

/// 読んだ記録の集計。
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    oldest: Option<Timestamp>,
    projects: BTreeMap<ProjectId, Counts>,
}

/// `since` 以後（含む）で `until` まで（含む）の行を数える。
fn tally(text: &str, since: Timestamp, until: Timestamp) -> Tally {
    let mut tally = Tally::default();
    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        tally.oldest = Some(tally.oldest.map_or(line.at, |oldest| oldest.min(line.at)));
        if line.at < since || line.at > until {
            continue;
        }
        let counts = tally.projects.entry(line.project).or_default();
        match line.what {
            // 終わっていない待ちは、始めたかやめたときに数える。
            StartEvent::Waited { .. } => {}
            StartEvent::Started { waited, .. } => {
                counts.started += 1;
                counts.waited += u32::from(waited.keys().any(|reason| !reason.preparing()));
                counts.add_waited(&waited);
            }
            StartEvent::Dropped { waited, .. } => {
                counts.dropped += 1;
                counts.add_waited(&waited);
            }
        }
    }
    tally
}

impl Service {
    /// 変わり目を1行残す。書けなくても、始める処理は止めない。切り詰めと追記が重なると行を失うので、`runtime` を
    /// 持って呼ぶ。
    pub(super) fn log_start(&self, project: &ProjectId, track: &TrackId, what: StartEvent) {
        let line = Line {
            v: VERSION,
            at: self.clock.now(),
            project: project.clone(),
            track: track.clone(),
            what,
        };
        if let Err(error) = append(&self.start_log_file, &line, MAX_BYTES) {
            eprintln!("deck-service: 作業を始めた記録を書けない: {error}");
        }
    }

    /// 記録に残っている、この記録を書く版が始めた会話。前の版が始めた会話は載らない。読めなければ `None`。
    pub(super) fn logged_starts(&self) -> Option<HashSet<SessionId>> {
        let bytes = match fs::read(&self.start_log_file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(HashSet::new()),
            Err(error) => {
                eprintln!("deck-service: 作業を始めた記録を読めなかった: {error}");
                return None;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok());
        let started = lines.filter_map(|line: Line| match line.what {
            StartEvent::Started { session, .. } => Some(session),
            StartEvent::Waited { .. } | StartEvent::Dropped { .. } => None,
        });
        Some(started.collect())
    }

    /// 作業を始めるのを待たせているわけと、始めた・待った数の集計（`GET /v2/start-stats`）。
    pub fn start_stats(&self, query: &StartStatsQuery) -> Result<StartStats, ApiError> {
        let days = query.days.unwrap_or(START_STATS_DEFAULT_DAYS);
        if days == 0 || days > START_STATS_MAX_DAYS {
            return Err(invalid(format!(
                "days は 1〜{START_STATS_MAX_DAYS} で指定する"
            )));
        }
        let until = self.clock.now();
        let since = Timestamp::from_unix_secs(until.unix_secs() - i64::from(days) * DAY_SECS)
            .ok_or_else(|| internal("集計する期間の始まりを決められない"))?;
        let text = match fs::read(&self.start_log_file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(internal(format!("作業を始めた記録を読めなかった: {error}")));
            }
        };
        let Tally {
            oldest,
            projects: mut counted,
        } = tally(&text, since, until);
        let state = lock(&self.inner).store.state()?;
        let policy = self.start_policy(&state);
        let running = self.running_works(&state);

        let ids = counted
            .keys()
            .chain(running.keys())
            .chain(policy.named())
            .cloned()
            .collect::<std::collections::BTreeSet<ProjectId>>();
        let projects = ids
            .into_iter()
            .map(|project| {
                let counts = counted.remove(&project).unwrap_or_default();
                let reasons = counts.reasons.into_iter();
                StartProject {
                    max_running: policy.cap(&project),
                    running: running.get(&project).copied().unwrap_or(0),
                    started: counts.started,
                    waited: counts.waited,
                    dropped: counts.dropped,
                    reasons: reasons
                        .map(|(reason, (count, secs))| StartReasonTally {
                            reason,
                            count,
                            secs,
                        })
                        .collect(),
                    project,
                }
            })
            .collect();

        Ok(StartStats {
            days,
            since,
            until,
            oldest,
            waiting: self.waiting_starts(&state),
            projects,
            policy_problems: policy.problems,
        })
    }

    /// 企画ごとの、動いている作業の数。`inner` を持たずに呼ぶ。
    pub(super) fn running_works(
        &self,
        state: &deck_store::StoredState,
    ) -> BTreeMap<ProjectId, u32> {
        count_by_project(&self.running_sessions(state))
    }

    /// 動いている作業の会話と、その企画。`inner` を持たずに呼ぶ。
    pub(super) fn running_sessions<'a>(
        &self,
        state: &'a deck_store::StoredState,
    ) -> Vec<(&'a AgentSession, HashSet<&'a ProjectId>)> {
        let background = self.background_in_slots();
        // 続きを頼めないわけのあるもの（リポジトリの保護、枠の戻り待ちなど）は、長く残るので数えない。起動の直後だけは、
        // 頼めるかをまだ見ていないので、全部数える。
        let looked = lock(&self.update_pause).reported;
        let to_continue = {
            let workers = lock(&self.dot_workers);
            let soon = |id: &SessionId| {
                workers.paused(id).is_some_and(|entry| {
                    let short = |why| matches!(why, Blocked::Busy | Blocked::Process);
                    entry.ask && entry.blocked.is_none_or(short)
                })
            };
            let blocked = |id: &SessionId| workers.paused(id).is_some_and(|e| e.blocked.is_some());
            let sessions = state.sessions.iter().map(|session| &session.id);
            sessions
                .filter(|id| soon(id) || (!looked && workers.is_interrupted(id) && !blocked(id)))
                .cloned()
                .collect()
        };
        running(state, &background, &to_continue, self.clock.now())
    }

    /// 今待っている作業。始める番のものを始める順に、準備中のものを後ろに並べる。
    fn waiting_starts(&self, state: &deck_store::StoredState) -> Vec<StartWaiting> {
        // bot の停止中は見回らないので、その間に待つのをやめたものが控えに残っている。
        let queued = lock(&self.start_queue).tracks();
        let mut found: Vec<(&Track, StartWait, Timestamp)> = {
            let waits = lock(&self.start_waits);
            let waits = waits.waits();
            waits
                .filter_map(|(id, wait)| {
                    let track = state.tracks.iter().find(|t| &t.id == id)?;
                    (queued.contains(id) || waits_auto(track)).then_some(())?;
                    Some((track, wait.reason, wait.since))
                })
                .collect()
        };
        // 枠切れで止まった会話の続きは、先に始める。
        let first = |track: &Track| lock(&self.start_queue).moves_track(&track.id);
        found.sort_by_cached_key(|(track, reason, _)| {
            (reason.preparing(), !first(track), start_order(track))
        });
        (1..)
            .zip(found)
            .map(|(place, (track, reason, since))| StartWaiting {
                track: track.id.clone(),
                title: track.title.clone(),
                project: track.project.clone(),
                reason,
                since,
                place: (!reason.preparing()).then_some(place),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn line(secs: i64, project: &str, what: StartEvent) -> Line {
        Line {
            v: VERSION,
            at: at(secs),
            project: ProjectId(project.into()),
            track: TrackId("t".into()),
            what,
        }
    }

    fn started(waited: &[(StartWait, u64)]) -> StartEvent {
        StartEvent::Started {
            via: Some(StartVia::Bot),
            session: SessionId("s".into()),
            waited: waited.iter().copied().collect(),
        }
    }

    fn waited(reason: StartWait) -> StartEvent {
        StartEvent::Waited {
            reason,
            running: Some(3),
            max_running: Some(3),
            back_at: None,
        }
    }

    #[test]
    fn a_line_reads_back_and_holds_only_what_is_known() {
        let line = line(0, "p", started(&[(StartWait::ProjectCap, 40)]));
        let text = serde_json::to_string(&line).unwrap();
        assert_eq!(serde_json::from_str::<Line>(&text).unwrap(), line);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["kind"], "started");
        assert_eq!(value["waited"]["project_cap"], 40);
        let bare = serde_json::to_value(super::Line {
            what: started(&[]),
            ..line
        });
        assert_eq!(bare.unwrap().get("waited"), None);
    }

    #[test]
    fn preparing_and_waiting_are_told_apart() {
        let lines = [
            line(-10, "p", started(&[(StartWait::Host, 999)])),
            line(0, "p", waited(StartWait::ProjectCap)),
            line(1, "p", started(&[])),
            line(2, "p", started(&[(StartWait::Lane, 500)])),
            line(
                3,
                "p",
                started(&[(StartWait::Lane, 10), (StartWait::ProjectCap, 40)]),
            ),
            line(
                4,
                "p",
                StartEvent::Dropped {
                    reason: Some(StartDrop::Unadopted),
                    waited: WaitedBy::from([(StartWait::ProjectCap, 2)]),
                },
            ),
            line(11, "q", started(&[])),
            line(5, "q", started(&[(StartWait::Usage, 7)])),
            line(6, "r", started(&[])),
        ];
        let mut text = String::new();
        for line in &lines {
            text.push_str(&serde_json::to_string(line).unwrap());
            text.push('\n');
        }
        // あとの版が足したわけは、その分だけ飛ばす。
        text.push_str(&text.lines().last().unwrap().replace(
            "\"kind\":\"started\"",
            "\"kind\":\"started\",\"waited\":{\"later\":3}",
        ));
        text.push('\n');
        // 知らない形の行と、書きかけの行は飛ばす。
        text.push_str("{\"v\":9,\"kind\":\"later\"}\n\n{\"v\":1,\"at\":");
        let found = tally(&text, at(0), at(10));
        assert_eq!(found.oldest, Some(at(-10)));
        let p = &found.projects[&ProjectId("p".into())];
        // 準備だけの分は、待たせた数に入れない。
        assert_eq!((p.started, p.waited, p.dropped), (3, 1, 1));
        assert_eq!(
            p.reasons,
            BTreeMap::from([
                (StartWait::Lane, (2, 510)),
                (StartWait::ProjectCap, (2, 42))
            ])
        );
        let q = &found.projects[&ProjectId("q".into())];
        assert_eq!((q.started, q.waited), (1, 1));
        let r = &found.projects[&ProjectId("r".into())];
        assert_eq!((r.started, r.waited), (2, 0));
        assert_eq!(tally("", at(0), at(10)), Tally::default());
    }

    #[test]
    fn the_file_keeps_the_newer_half_and_never_joins_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join(START_LOG_FILE);
        append(&file, &line(0, "p", started(&[])), 1_000).unwrap();
        // 書きかけで止まった行。
        let mut cut = fs::read_to_string(&file).unwrap();
        cut.push_str("{\"v\":1,\"at\":");
        fs::write(&file, cut).unwrap();
        append(&file, &line(1, "p", started(&[])), 1_000).unwrap();
        let count = || {
            let text = fs::read_to_string(&file).unwrap();
            let found = tally(&text, at(-1), at(1_000));
            (found.projects[&ProjectId("p".into())].started, found.oldest)
        };
        assert_eq!(count(), (2, Some(at(0))));
        for secs in 2..100 {
            append(&file, &line(secs, "p", started(&[])), 1_000).unwrap();
            assert!(fs::metadata(&file).unwrap().len() <= 1_000);
        }
        let (kept, oldest) = count();
        assert!(kept > 1 && oldest > Some(at(80)), "{kept} {oldest:?}");
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            text.lines()
                .last()
                .unwrap()
                .contains(&serde_json::to_string(&at(99)).unwrap())
        );
    }
}
