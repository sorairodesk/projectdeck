//! 週の振り返りの写し（#230 の次の段）。
//!
//! 振り返りを集めるたびに、その週の「残っていたもの」（答えていない判断待ち・止まった Track・失敗の
//! PR）の ID と題だけを `<data_dir>/weekly-reviews.json` に残す。次に集めるとき、前の週の写しを探し、
//! それぞれが今どうなったかを記録だけで決めて [`WeeklyFollowUp`] にする。AI は使わない。
//!
//! - 鍵：期間の始まりの日（UTC の日の番号）・企画・日数。同じ鍵はいちばん新しい写しで上書きする。
//! - 前の週：同じ企画・同じ日数で、集めた時刻が今の期間の始まりの近く（始まりから [`GRACE_SECS`] 後
//!   まで、期間の長さだけ前から）のもののうち、いちばん新しいもの。
//! - 残す長さ：集めた時刻が [`KEEP_DAYS`] 日より古い写しは消す。ファイルが [`MAX_BYTES`] を超えたら
//!   古い方から消す。
//! - 書き方：一時ファイルに書いてから置き換える。読めない写しは飛ばす。残せなくても振り返りは返す。
//! - AI が選んだ来週の材料（[`super::picks`]）も同じ週の写しに残し、同じ週を集め直しても引き継ぐ。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};

use super::DAY_SECS;

/// 写しのファイルの名前（データの置き場の中）。
pub(super) const FILE_NAME: &str = "weekly-reviews.json";
/// 写しを残す日数（12週）。
const KEEP_DAYS: i64 = 12 * 7;
/// ファイルの大きさの上限。超えたら古い写しから消す。
const MAX_BYTES: usize = 1 << 20;
/// 前の週の写しを、今の期間の始まりからどれだけ後まで認めるか（集める時刻の揺れ）。
const GRACE_SECS: i64 = 12 * 60 * 60;

/// 読んで書き直すあいだ、ほかの呼び出しを待たせる。
static WRITE: Mutex<()> = Mutex::new(());

/// 1週分の写し。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    /// 期間の始まりの日（UTC の日の番号）。
    day: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<ProjectId>,
    days: u32,
    since: Timestamp,
    until: Timestamp,
    #[serde(default)]
    pending: Vec<SnapDecision>,
    #[serde(default)]
    stalled: Vec<SnapTrack>,
    #[serde(default)]
    incidents: Vec<SnapIncident>,
    /// AI が選んだ来週の材料（頼まれて選べたときだけ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picks: Option<WeeklyPicks>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SnapDecision {
    id: AttentionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<ProjectId>,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SnapTrack {
    id: TrackId,
    project: ProjectId,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SnapIncident {
    project: ProjectId,
    repo: RepoRef,
    pr: IssueNumber,
    title: String,
}

/// ファイルの形。写しは1つずつ読み、読めないものは飛ばす。
#[derive(Default, Serialize, Deserialize)]
struct SnapshotFile {
    #[serde(default)]
    weeks: Vec<serde_json::Value>,
}

impl Snapshot {
    /// 集めた振り返りの写し。失敗は PR ごとに1つ（新しい方）にする。
    pub(super) fn of(review: &WeeklyReview, days: u32) -> Self {
        let mut seen = HashSet::new();
        let incidents = review
            .incidents
            .iter()
            .filter(|i| seen.insert(pr_key(&i.repo, i.pr)))
            .map(|i| SnapIncident {
                project: i.project.clone(),
                repo: i.repo.clone(),
                pr: i.pr,
                title: i.title.clone(),
            })
            .collect();
        Self {
            day: review.since.unix_secs().div_euclid(DAY_SECS),
            project: review.project.clone(),
            days,
            since: review.since,
            until: review.until,
            pending: review
                .pending
                .iter()
                .map(|d| SnapDecision {
                    id: d.id.clone(),
                    project: d.project.clone(),
                    title: d.title.clone(),
                })
                .collect(),
            stalled: review
                .tracks_stalled
                .iter()
                .map(|t| SnapTrack {
                    id: t.id.clone(),
                    project: t.project.clone(),
                    title: t.title.clone(),
                })
                .collect(),
            incidents,
            picks: None,
        }
    }

    fn same_key(&self, other: &Self) -> bool {
        self.day == other.day && self.project == other.project && self.days == other.days
    }

    /// `self` から見て、`other` が前の週の写しか。
    fn is_previous(&self, other: &Self) -> bool {
        let since = self.since.unix_secs();
        let until = other.until.unix_secs();
        !self.same_key(other)
            && other.project == self.project
            && other.days == self.days
            && until <= since + GRACE_SECS
            && until >= since - i64::from(self.days) * DAY_SECS
    }
}

/// 写しの置き場。データの置き場（失敗の記録と同じフォルダ）の中。
pub(super) fn file_in(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// 写しを残したあとに返すもの。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Saved {
    /// 前の週から（前の週の写しがなければ `None`）。
    pub(super) follow_up: Option<WeeklyFollowUp>,
    /// 同じ週の写しに残っていた、AI が選んだ材料。
    pub(super) picks: Option<WeeklyPicks>,
}

/// 前の週の写しを探して今と照らし、今の写しを残す。同じ週の写しに選んだ材料があれば引き継ぐ。
/// ファイルを読めない・書けないときも振り返りは返すので、残せなかったことは呼び手に返さない。
pub(super) fn follow_up_and_save(file: &Path, mut current: Snapshot, now: &Now<'_>) -> Saved {
    let _guard = WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut weeks = load(file);
    let follow_up = previous(&weeks, &current).map(|prev| judge(prev, now));
    current.picks = weeks
        .iter()
        .filter(|w| w.same_key(&current))
        .find_map(|w| w.picks.clone());
    let picks = current.picks.clone();
    let keep_after = current.until.unix_secs() - KEEP_DAYS * DAY_SECS;
    weeks.retain(|w| !w.same_key(&current) && w.until.unix_secs() >= keep_after);
    weeks.push(current);
    write(file, weeks);
    Saved { follow_up, picks }
}

/// 同じ週の写しに、選んだ材料を残す（前のものは置き換える）。写しがなければ何もしない。
pub(super) fn save_picks(file: &Path, week: &Snapshot, picks: WeeklyPicks) {
    let _guard = WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut weeks = load(file);
    let Some(found) = weeks.iter_mut().find(|w| w.same_key(week)) else {
        return;
    };
    found.picks = Some(picks);
    write(file, weeks);
}

fn write(file: &Path, weeks: Vec<Snapshot>) {
    if let Err(error) = save(file, weeks) {
        eprintln!(
            "deck-service: 週の振り返りの写しを {} に残せません: {error}",
            file.display()
        );
    }
}

fn load(file: &Path) -> Vec<Snapshot> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    serde_json::from_str::<SnapshotFile>(&text)
        .map(|f| {
            f.weeks
                .into_iter()
                .filter_map(|w| serde_json::from_value(w).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn save(file: &Path, mut weeks: Vec<Snapshot>) -> std::io::Result<()> {
    weeks.sort_by_key(|w| w.until);
    let mut text = encode(&weeks)?;
    while text.len() > MAX_BYTES && weeks.len() > 1 {
        weeks.remove(0);
        text = encode(&weeks)?;
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)
}

fn encode(weeks: &[Snapshot]) -> std::io::Result<String> {
    let file = SnapshotFile {
        weeks: weeks
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?,
    };
    Ok(serde_json::to_string(&file)?)
}

fn previous<'a>(weeks: &'a [Snapshot], current: &Snapshot) -> Option<&'a Snapshot> {
    weeks
        .iter()
        .filter(|w| current.is_previous(w))
        .max_by_key(|w| w.until)
}

/// 照らすときの今の記録。
pub(super) struct Now<'a> {
    open: HashSet<&'a AttentionId>,
    closed: HashMap<&'a AttentionId, AttentionStatus>,
    tracks: HashMap<&'a TrackId, &'a Track>,
    stalled: HashSet<&'a TrackId>,
    prs: HashMap<String, PrState>,
}

impl<'a> Now<'a> {
    /// 開いている判断待ち・読めた閉じた判断待ち・Track・今止まっている Track・作業の PR の状態。
    pub(super) fn new(
        state: &'a StoredState,
        closed: &'a [AttentionItem],
        stalled: &'a [WeeklyTrack],
    ) -> Self {
        Self {
            open: state.open_attention.iter().map(|a| &a.id).collect(),
            closed: closed.iter().map(|a| (&a.id, a.status)).collect(),
            tracks: state.tracks.iter().map(|t| (&t.id, t)).collect(),
            stalled: stalled.iter().map(|t| &t.id).collect(),
            prs: state
                .works
                .iter()
                .filter_map(|w| {
                    let pr = w.pr.as_ref()?;
                    Some((pr_key(&w.work.repo, IssueNumber(pr.number)), pr.state))
                })
                .collect(),
        }
    }
}

fn pr_key(repo: &RepoRef, pr: IssueNumber) -> String {
    format!("{}/{}#{}", repo.owner, repo.name, pr.0).to_lowercase()
}

/// 前の週の写しの項目ごとに、今の状態を決める。
fn judge(prev: &Snapshot, now: &Now<'_>) -> WeeklyFollowUp {
    let decisions = prev
        .pending
        .iter()
        .map(|d| FollowUpDecision {
            id: d.id.clone(),
            project: d.project.clone(),
            title: d.title.clone(),
            state: if now.open.contains(&d.id) {
                FollowUpDecisionState::Open
            } else {
                match now.closed.get(&d.id) {
                    Some(AttentionStatus::Answered) => FollowUpDecisionState::Answered,
                    Some(AttentionStatus::Dismissed) => FollowUpDecisionState::Dismissed,
                    Some(AttentionStatus::Open) => FollowUpDecisionState::Open,
                    None => FollowUpDecisionState::Closed,
                }
            },
        })
        .collect();
    let tracks = prev
        .stalled
        .iter()
        .map(|t| {
            let found = now.tracks.get(&t.id).filter(|t| t.archived_at.is_none());
            let (state, column) = match found {
                None => (FollowUpTrackState::Gone, None),
                Some(_) if now.stalled.contains(&t.id) => (FollowUpTrackState::Stalled, None),
                Some(track) if track.column == Column::Done => {
                    (FollowUpTrackState::Done, Some(Column::Done))
                }
                Some(track) => (FollowUpTrackState::Moved, Some(track.column)),
            };
            let column = column.or_else(|| found.map(|track| track.column));
            FollowUpTrack {
                id: t.id.clone(),
                project: t.project.clone(),
                title: t.title.clone(),
                state,
                column,
            }
        })
        .collect();
    let incidents = prev
        .incidents
        .iter()
        .map(|i| FollowUpIncident {
            project: i.project.clone(),
            repo: i.repo.clone(),
            pr: i.pr,
            title: i.title.clone(),
            state: match now.prs.get(&pr_key(&i.repo, i.pr)) {
                Some(PrState::Merged) => FollowUpIncidentState::Merged,
                Some(PrState::Closed) => FollowUpIncidentState::Closed,
                Some(PrState::Open | PrState::Draft) => FollowUpIncidentState::Open,
                None => FollowUpIncidentState::Unknown,
            },
        })
        .collect();
    WeeklyFollowUp {
        since: prev.since,
        until: prev.until,
        decisions,
        tracks,
        incidents,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    const WEEK: i64 = 7 * DAY_SECS;
    /// 2026-12-14T00:00:00Z。
    const T0: i64 = 1_797_206_400;

    fn snap(until: i64, project: Option<&str>) -> Snapshot {
        let since = until - WEEK;
        Snapshot {
            day: since.div_euclid(DAY_SECS),
            project: project.map(|p| ProjectId(p.into())),
            days: 7,
            since: at(since),
            until: at(until),
            pending: Vec::new(),
            stalled: Vec::new(),
            incidents: Vec::new(),
            picks: None,
        }
    }

    fn empty_now(state: &StoredState) -> Now<'_> {
        Now::new(state, &[], &[])
    }

    fn track(id: &str, column: Column) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: Vec::new(),
            links: Vec::new(),
            created_at: at(T0 - 3 * WEEK),
            updated_at: at(T0 - 2 * WEEK),
            archived_at: None,
            after: Vec::new(),
            auto_start: None,
            lanes: Vec::new(),
            model: None,
        }
    }

    #[test]
    fn the_first_week_has_no_follow_up_and_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        let state = StoredState::default();
        let found = follow_up_and_save(&file, snap(T0, None), &empty_now(&state));
        assert_eq!(found, Saved::default());
        assert_eq!(load(&file), [snap(T0, None)]);
    }

    #[test]
    fn the_same_week_is_overwritten_and_the_week_before_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        let state = StoredState::default();
        let now = empty_now(&state);
        let mut last_week = snap(T0 - WEEK, None);
        last_week.pending.push(SnapDecision {
            id: AttentionId("a".into()),
            project: None,
            title: "前の問い".into(),
        });
        follow_up_and_save(&file, last_week.clone(), &now);
        // 同じ日のうちに集め直すと上書きし、前の週はそのまま見つかる。
        let first = follow_up_and_save(&file, snap(T0, None), &now)
            .follow_up
            .unwrap();
        assert_eq!(first.decisions.len(), 1);
        let again = follow_up_and_save(&file, snap(T0 + 3600, None), &now)
            .follow_up
            .unwrap();
        assert_eq!(again.since, last_week.since);
        assert_eq!(again.decisions[0].title, "前の問い");
        assert_eq!(again.decisions[0].state, FollowUpDecisionState::Closed);
        let kept = load(&file);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1].until, at(T0 + 3600));
    }

    #[test]
    fn other_projects_lengths_and_too_old_weeks_are_not_the_week_before() {
        let current = snap(T0, Some("p"));
        let mut other_days = snap(T0 - WEEK, Some("p"));
        other_days.days = 14;
        let weeks = [
            snap(T0 - WEEK, Some("q")),
            snap(T0 - WEEK, None),
            other_days,
            snap(T0 - 3 * WEEK, Some("p")),
            snap(T0 - WEEK + GRACE_SECS + 60, Some("p")),
        ];
        assert_eq!(previous(&weeks, &current), None);
        let close = snap(T0 - WEEK + GRACE_SECS - 60, Some("p"));
        let weeks = [snap(T0 - WEEK - DAY_SECS, Some("p")), close.clone()];
        assert_eq!(previous(&weeks, &current), Some(&close));
    }

    #[test]
    fn weeks_older_than_twelve_weeks_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        let state = StoredState::default();
        let now = empty_now(&state);
        follow_up_and_save(&file, snap(T0 - 13 * WEEK, None), &now);
        follow_up_and_save(&file, snap(T0 - 11 * WEEK, None), &now);
        follow_up_and_save(&file, snap(T0, None), &now);
        let untils: Vec<Timestamp> = load(&file).iter().map(|w| w.until).collect();
        assert_eq!(untils, [at(T0 - 11 * WEEK), at(T0)]);
    }

    #[test]
    fn unreadable_weeks_and_files_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        let good = serde_json::to_value(snap(T0 - WEEK, None)).unwrap();
        let text = serde_json::json!({ "weeks": [good, { "day": "壊れた" }] }).to_string();
        std::fs::write(&file, text).unwrap();
        assert_eq!(load(&file), [snap(T0 - WEEK, None)]);
        std::fs::write(&file, "壊れたファイル").unwrap();
        assert_eq!(load(&file), []);
    }

    #[test]
    fn decisions_are_answered_dismissed_or_still_open() {
        let item = |id: &str, status: &str| -> AttentionItem {
            serde_json::from_value(serde_json::json!({
                "id": id, "kind": "decision", "status": status, "ask": id,
                "created_at": "2026-12-01T00:00:00Z",
            }))
            .unwrap()
        };
        let state = StoredState {
            open_attention: vec![item("open", "open")],
            ..StoredState::default()
        };
        let closed = [item("answered", "answered"), item("dismissed", "dismissed")];
        let now = Now::new(&state, &closed, &[]);
        let mut prev = snap(T0 - WEEK, None);
        for id in ["answered", "dismissed", "open", "old"] {
            prev.pending.push(SnapDecision {
                id: AttentionId(id.into()),
                project: None,
                title: id.into(),
            });
        }
        let states: Vec<FollowUpDecisionState> = judge(&prev, &now)
            .decisions
            .iter()
            .map(|d| d.state)
            .collect();
        assert_eq!(
            states,
            [
                FollowUpDecisionState::Answered,
                FollowUpDecisionState::Dismissed,
                FollowUpDecisionState::Open,
                FollowUpDecisionState::Closed,
            ]
        );
    }

    #[test]
    fn tracks_are_done_still_stalled_moved_or_gone() {
        let mut state = StoredState {
            tracks: vec![
                track("done", Column::Done),
                track("stalled", Column::InProgress),
                track("moved", Column::Preview),
            ],
            ..StoredState::default()
        };
        let mut archived = track("archived", Column::InProgress);
        archived.archived_at = Some(at(T0));
        state.tracks.push(archived);
        let stalled = [WeeklyTrack {
            id: TrackId("stalled".into()),
            project: ProjectId("p".into()),
            title: "stalled".into(),
            column: Column::InProgress,
            updated_at: at(T0 - 2 * WEEK),
        }];
        let now = Now::new(&state, &[], &stalled);
        let mut prev = snap(T0 - WEEK, None);
        for id in ["done", "stalled", "moved", "archived", "missing"] {
            prev.stalled.push(SnapTrack {
                id: TrackId(id.into()),
                project: ProjectId("p".into()),
                title: id.into(),
            });
        }
        let found: Vec<(FollowUpTrackState, Option<Column>)> = judge(&prev, &now)
            .tracks
            .iter()
            .map(|t| (t.state, t.column))
            .collect();
        assert_eq!(
            found,
            [
                (FollowUpTrackState::Done, Some(Column::Done)),
                (FollowUpTrackState::Stalled, Some(Column::InProgress)),
                (FollowUpTrackState::Moved, Some(Column::Preview)),
                (FollowUpTrackState::Gone, None),
                (FollowUpTrackState::Gone, None),
            ]
        );
    }

    #[test]
    fn incidents_follow_the_pr_state_and_are_one_per_pr() {
        let repo = RepoRef {
            owner: "O".into(),
            name: "R".into(),
        };
        let work = |issue: u32, pr: u32, state: &str| -> WorkSummary {
            serde_json::from_value(serde_json::json!({
                "work": { "project": "p", "repo": { "owner": "o", "name": "r" }, "issue": issue },
                "title": "作業", "column": "in_progress",
                "pr": { "number": pr, "url": "u", "state": state },
            }))
            .unwrap()
        };
        let state = StoredState {
            works: vec![
                work(1, 11, "merged"),
                work(2, 12, "closed"),
                work(3, 13, "draft"),
            ],
            ..StoredState::default()
        };
        let now = Now::new(&state, &[], &[]);
        let incident = |pr: u32| WeeklyIncident {
            at: at(T0 - WEEK - i64::from(pr)),
            kind: WeeklyIncidentKind::CiFailed,
            project: ProjectId("p".into()),
            repo: repo.clone(),
            pr: IssueNumber(pr),
            title: format!("#{pr}"),
            reason: None,
            failed_checks: Vec::new(),
            issues: Vec::new(),
        };
        let review = WeeklyReview {
            since: at(T0 - 2 * WEEK),
            until: at(T0 - WEEK),
            project: None,
            decisions: Vec::new(),
            pending: Vec::new(),
            tracks_done: Vec::new(),
            tracks_stalled: Vec::new(),
            incidents: vec![
                incident(11),
                incident(11),
                incident(12),
                incident(13),
                incident(14),
            ],
            incidents_error: None,
            cost: None,
            time_use: Vec::new(),
            follow_up: None,
            picks: None,
        };
        let prev = Snapshot::of(&review, 7);
        assert_eq!(prev.incidents.len(), 4);
        let found = judge(&prev, &now);
        let states: Vec<FollowUpIncidentState> = found.incidents.iter().map(|i| i.state).collect();
        assert_eq!(
            states,
            [
                FollowUpIncidentState::Merged,
                FollowUpIncidentState::Closed,
                FollowUpIncidentState::Open,
                FollowUpIncidentState::Unknown,
            ]
        );
        assert_eq!(found.counts(), (2, 2));
    }

    #[test]
    fn picks_stay_with_the_week_when_it_is_collected_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_in(dir.path());
        let state = StoredState::default();
        let now = empty_now(&state);
        follow_up_and_save(&file, snap(T0, None), &now);
        let picks = WeeklyPicks {
            at: at(T0),
            picks: Vec::new(),
            error: None,
        };
        save_picks(&file, &snap(T0, None), picks.clone());
        // 別の週には付かない。
        save_picks(&file, &snap(T0 + WEEK, None), picks.clone());
        assert_eq!(load(&file).len(), 1);
        let again = follow_up_and_save(&file, snap(T0 + 3600, None), &now);
        assert_eq!(again.picks, Some(picks));
        assert_eq!(load(&file)[0].picks, again.picks);
    }
}
