//! 週ごとの振り返り（#230 の最初の段、[`deck_api::weekly_review_paths`]）。
//!
//! 呼ばれたときに、今の記録から1週間分を集める。書くのは、その週の写し（[`snapshots`]）だけ。
//!
//! - 判断：閉じた判断待ちのうち、期間の中で閉じたもの（権限の確認を除く）。期間の終わりは含まない。読む範囲は
//!   判断にかかった時間（[`super::attention_seen`]）と同じ [`STATS_CLOSED_LIMIT`] 件までで、数をそろえる。利用者の答えで閉じたのではないもの
//!   （設定・期限・おやすみモードで答えた、失効させた、答えのないまま閉じた）には `by_deck` を付けて分ける。
//! - 判断待ち：まだ開いているもの（権限の確認を除く）。
//! - Track：期間の中で Done に入ったものと、作業中・Preview のまま止まっているもの。
//! - 失敗：`<data_dir>/incidents.jsonl`（#150）の、期間の中の行。記録を始めたときに残っていた失敗
//!   （`before_start`）は、起きた時刻が分からないので入れない。
//! - 費用：稼働状況と同じ Claude の使った量（#526）。数える範囲は稼働状況のまま（今は直近3日）。
//! - 時間の使い方：Track ごとの列にいた時間と判断待ちが開いていた時間（#254、[`super::time_use`]）。
//!   同じ行を期間を決めて読む口が `GET /v2/time-use`（[`Service::time_use`]、#254 の②）。
//! - 前の週から：前の週の写しに残っていたものの、今の状態（[`snapshots`]、#230 の次の段）。
//! - 来週の材料：頼まれたときだけ AI が根拠つきで選び、その週の写しに残す（[`picks`]、#230 の残り）。

use std::collections::{HashMap, HashSet};

use deck_api::*;
use deck_store::StoredState;
use serde::Deserialize;

use super::attention_seen::decided_by_person;
use super::attention_stats::STATS_CLOSED_LIMIT;
use super::{Service, invalid, lock};
use crate::attention;

mod picks;
mod snapshots;

const DAY_SECS: i64 = 24 * 60 * 60;
/// 画面に出す理由の長さの上限（文字数）。
const REASON_CHARS: usize = 300;
/// 独立レビューの記録の末尾に付くテストの対応表の見出し（#251）。振り返りには理由だけを出す。
const TEST_MAP_SECTION: &str = "［テストの対応］";

impl Service {
    /// 週ごとの振り返り（`GET /v2/weekly-review`）。
    pub fn weekly_review(&self, query: &WeeklyReviewQuery) -> Result<WeeklyReview, ApiError> {
        let days = query.days.unwrap_or(WEEKLY_REVIEW_DAYS);
        if !(1..=WEEKLY_REVIEW_MAX_DAYS).contains(&days) {
            return Err(invalid(format!(
                "days は 1 から {WEEKLY_REVIEW_MAX_DAYS} までにしてください"
            )));
        }
        let until = self.clock.now();
        let since = Timestamp::from_unix_secs(until.unix_secs() - i64::from(days) * DAY_SECS)
            .ok_or_else(|| invalid("期間の始まりを計算できません"))?;
        let project = query.project.clone();
        let (state, closed_all) = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            // 設定で Deck が答えたもの（権限の確認）は出さないので、数える範囲を押し出さないように除いて読む。
            let closed = inner
                .store
                .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)?;
            (state, closed)
        };
        let hidden = self.hidden_ids(&state);
        let projects = session_projects(&state);
        let overnight = lock(&self.decision_packs).overnight().clone();
        let shown = |item: &AttentionItem| {
            item.kind != AttentionKind::Permission
                && item.session.as_ref().is_none_or(|id| !hidden.contains(id))
        };
        let in_project = |p: &Option<ProjectId>| project.is_none() || p == &project;

        let mut decisions: Vec<WeeklyDecision> = closed_all
            .iter()
            .filter(|item| shown(item))
            .filter(|item| item.resolved_at.is_some_and(|at| at >= since && at < until))
            .map(|item| decision(item.clone(), &projects, &overnight))
            .filter(|d| in_project(&d.project))
            .collect();
        decisions.sort_by_key(|d| std::cmp::Reverse(d.resolved_at));
        let mut pending: Vec<WeeklyDecision> = state
            .open_attention
            .iter()
            .filter(|item| shown(item))
            .cloned()
            .map(|item| decision(item, &projects, &overnight))
            .filter(|d| in_project(&d.project))
            .collect();
        pending.sort_by_key(|d| d.created_at);

        let (tracks_done, tracks_stalled) = tracks(&state, project.as_ref(), since, until);
        let (incidents, incidents_error) = match self.read_incidents() {
            Ok(text) => (incidents_in(&text, project.as_ref(), since, until), None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let cost = self
            .host_status()
            .ok()
            .and_then(|status| status.claude_usage)
            .map(|usage| WeeklyCost {
                counted_since: usage.counted_since,
                usage: usage_for(usage.range, project.as_ref()),
            });

        let time_use = self.weekly_time_use(&state, since, until, project.as_ref())?;

        let mut review = WeeklyReview {
            since,
            until,
            project,
            decisions,
            pending,
            tracks_done,
            tracks_stalled,
            incidents,
            incidents_error,
            cost,
            time_use,
            follow_up: None,
            picks: None,
        };
        if let Some(file) = self.weekly_reviews_file() {
            let now = snapshots::Now::new(&state, &closed_all, &review.tracks_stalled);
            let saved =
                snapshots::follow_up_and_save(&file, snapshots::Snapshot::of(&review, days), &now);
            review.follow_up = saved.follow_up;
            review.picks = saved.picks;
        }
        Ok(review)
    }

    /// 週の振り返りの写しの置き場（失敗の記録と同じデータの置き場）。記録を持たないときは残さない。
    fn weekly_reviews_file(&self) -> Option<std::path::PathBuf> {
        let incidents = lock(&self.incidents);
        Some(snapshots::file_in(incidents.file()?.parent()?))
    }

    /// Track ごとの時間の使い方（`GET /v2/time-use`、#254 の②）。週の振り返りと同じ行を、期間を決めて
    /// 返す。期間を省けば直近 [`TIME_USE_DAYS`] 日で、[`TIME_USE_MAX_DAYS`] 日より長い期間と、
    /// 始まりが終わりより後の期間は断る。
    pub fn time_use(&self, query: &TimeUseQuery) -> Result<TimeUseReport, ApiError> {
        let until = query.until.unwrap_or_else(|| self.clock.now());
        let since = match query.since {
            Some(since) => since,
            None => {
                Timestamp::from_unix_secs(until.unix_secs() - i64::from(TIME_USE_DAYS) * DAY_SECS)
                    .ok_or_else(|| invalid("期間の始まりを計算できません"))?
            }
        };
        if since >= until {
            return Err(invalid("since は until より前にしてください"));
        }
        if until.unix_secs() - since.unix_secs() > i64::from(TIME_USE_MAX_DAYS) * DAY_SECS {
            return Err(invalid(format!(
                "期間は {TIME_USE_MAX_DAYS} 日までにしてください"
            )));
        }
        let state = lock(&self.inner).store.state()?;
        let rows = self.weekly_time_use(&state, since, until, query.project.as_ref())?;
        let (decisions, decisions_unknown) =
            self.decision_times(&state, since, until, query.project.as_ref())?;
        Ok(TimeUseReport {
            since,
            until,
            project: query.project.clone(),
            rows,
            decisions,
            decisions_unknown,
        })
    }

    /// 期間の Track ごとの時間の使い方に、今の Track の題を添える（週の振り返りと `GET /v2/time-use`）。
    fn weekly_time_use(
        &self,
        state: &StoredState,
        since: Timestamp,
        until: Timestamp,
        project: Option<&ProjectId>,
    ) -> Result<Vec<WeeklyTimeUse>, ApiError> {
        let titles: HashMap<&TrackId, &str> = state
            .tracks
            .iter()
            .map(|track| (&track.id, track.title.as_str()))
            .collect();
        Ok(self
            .track_time_use(since, until, project)?
            .into_iter()
            .map(|row| WeeklyTimeUse {
                title: titles.get(&row.track).map(|title| (*title).to_string()),
                track: row.track,
                project: row.project,
                todo_secs: row.todo_secs,
                in_progress_secs: row.in_progress_secs,
                preview_secs: row.preview_secs,
                blocked_secs: row.blocked_secs,
                waiting_secs: row.waiting_secs,
                attention_opened: row.attention_opened,
            })
            .collect())
    }

    /// 失敗の記録の中身。ファイルがまだない（記録を始めていない）ときは空。
    fn read_incidents(&self) -> Result<String, String> {
        let Some(file) = lock(&self.incidents).file().map(std::path::Path::to_owned) else {
            return Ok(String::new());
        };
        match std::fs::read_to_string(&file) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(format!("失敗の記録を読めません: {error}")),
        }
    }
}

/// セッションが紐づいている企画（最初に見つかった紐づけ）。
pub(super) fn session_projects(state: &StoredState) -> HashMap<SessionId, ProjectId> {
    let track_projects: HashMap<&TrackId, &ProjectId> =
        state.tracks.iter().map(|t| (&t.id, &t.project)).collect();
    let mut map = HashMap::new();
    for binding in &state.bindings {
        let project = match &binding.target {
            BindingTarget::Project(project) => Some(project.clone()),
            BindingTarget::Work(work) => Some(work.project.clone()),
            BindingTarget::Track(track) => track_projects.get(track).map(|p| (*p).clone()),
        };
        if let Some(project) = project {
            map.entry(binding.session.clone()).or_insert(project);
        }
    }
    map
}

/// 判断待ちの企画。作業のもの、なければセッションが紐づいているもの（`projects`、[`session_projects`]）。
pub(super) fn project_of(
    item: &AttentionItem,
    projects: &HashMap<SessionId, ProjectId>,
) -> Option<ProjectId> {
    let of_work = item.work.as_ref().map(|work| &work.project);
    let of_session = || item.session.as_ref().and_then(|s| projects.get(s));
    of_work.or_else(of_session).cloned()
}

fn decision(
    mut item: AttentionItem,
    projects: &HashMap<SessionId, ProjectId>,
    overnight: &HashSet<AttentionId>,
) -> WeeklyDecision {
    attention::decorate(&mut item);
    let project = project_of(&item, projects);
    let display = item.display.take();
    WeeklyDecision {
        title: display
            .as_ref()
            .map_or_else(|| item.ask.clone(), |d| d.title.clone()),
        kind_label: display
            .as_ref()
            .map(|d| d.kind_label.clone())
            .unwrap_or_default(),
        answer: display.and_then(|d| d.answer_summary),
        by_deck: item.status != AttentionStatus::Open && !decided_by_person(&item, overnight),
        id: item.id,
        project,
        created_at: item.created_at,
        resolved_at: item.resolved_at,
        session: item.session,
    }
}

/// 期間の中で Done に入った Track（新しい順）と、止まっている Track（古い順）。
fn tracks(
    state: &StoredState,
    project: Option<&ProjectId>,
    since: Timestamp,
    until: Timestamp,
) -> (Vec<WeeklyTrack>, Vec<WeeklyTrack>) {
    let stalled_before = until.unix_secs() - i64::from(WEEKLY_REVIEW_STALL_DAYS) * DAY_SECS;
    let row = |t: &Track| WeeklyTrack {
        id: t.id.clone(),
        project: t.project.clone(),
        title: t.title.clone(),
        column: t.column,
        updated_at: t.updated_at,
    };
    let mine = state
        .tracks
        .iter()
        .filter(|t| project.is_none_or(|p| &t.project == p));
    let mut done: Vec<WeeklyTrack> = mine
        .clone()
        .filter(|t| t.column == Column::Done && t.updated_at >= since && t.updated_at <= until)
        .map(row)
        .collect();
    done.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    let mut stalled: Vec<WeeklyTrack> = mine
        .filter(|t| t.archived_at.is_none())
        .filter(|t| matches!(t.column, Column::InProgress | Column::Preview))
        .filter(|t| t.updated_at.unix_secs() < stalled_before)
        .map(row)
        .collect();
    stalled.sort_by_key(|t| t.updated_at);
    (done, stalled)
}

/// `incidents.jsonl` の1行のうち、振り返りで使う欄。形は `merge_queue/incidents.rs` の `Incident`。
#[derive(Deserialize)]
struct IncidentLine {
    at: String,
    kind: WeeklyIncidentKind,
    project: String,
    repo: String,
    pr: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    failed_checks: Vec<String>,
    #[serde(default)]
    issues: Vec<u32>,
    #[serde(default)]
    before_start: bool,
}

/// 記録のうち、期間の中の失敗（新しい順）。読めない行は飛ばす。
fn incidents_in(
    text: &str,
    project: Option<&ProjectId>,
    since: Timestamp,
    until: Timestamp,
) -> Vec<WeeklyIncident> {
    let mut found: Vec<WeeklyIncident> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<IncidentLine>(line).ok())
        .filter(|line| !line.before_start)
        .filter(|line| project.is_none_or(|p| p.0 == line.project))
        .filter_map(|line| {
            let at = Timestamp::parse_rfc3339(&line.at).ok()?;
            if at < since || at > until {
                return None;
            }
            let (owner, name) = line.repo.split_once('/')?;
            Some(WeeklyIncident {
                at,
                kind: line.kind,
                project: ProjectId(line.project),
                repo: RepoRef {
                    owner: owner.to_owned(),
                    name: name.to_owned(),
                },
                pr: IssueNumber(line.pr),
                title: line.title,
                reason: line.reason.as_deref().and_then(short_reason),
                failed_checks: line.failed_checks,
                issues: line.issues.into_iter().map(IssueNumber).collect(),
            })
        })
        .collect();
    found.sort_by_key(|i| std::cmp::Reverse(i.at));
    found
}

/// 理由の初めの部分。テストの対応表は除き、長いものは切る。
fn short_reason(text: &str) -> Option<String> {
    let reason = text.split(TEST_MAP_SECTION).next().unwrap_or(text).trim();
    if reason.is_empty() {
        return None;
    }
    let mut chars = reason.chars();
    let head: String = chars.by_ref().take(REASON_CHARS).collect();
    Some(if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    })
}

/// 企画で絞った使った量。セッションの行だけを残し、合計をその和にする。モデルの内訳は企画で
/// 分けられないので外す。
fn usage_for(range: ClaudeUsageBreakdown, project: Option<&ProjectId>) -> ClaudeUsageBreakdown {
    let Some(project) = project else {
        return range;
    };
    let by_session: Vec<ClaudeUsageShare> = range
        .by_session
        .into_iter()
        .filter(|share| share.project.as_ref() == Some(project))
        .collect();
    let mut usage = ClaudeUsageBreakdown {
        by_session,
        ..ClaudeUsageBreakdown::default()
    };
    for share in &usage.by_session {
        usage.tokens.add(&share.tokens);
        usage.cost_micro_usd = usage.cost_micro_usd.saturating_add(share.cost_micro_usd);
        usage.requests = usage.requests.saturating_add(share.requests);
        usage.unpriced_requests = usage
            .unpriced_requests
            .saturating_add(share.unpriced_requests);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn incidents_keep_the_period_and_project_and_skip_what_was_already_failing() {
        let text = [
            r#"{"v":1,"key":"a","at":"2026-12-10T00:00:00Z","kind":"ci_failed","project":"p","repo":"o/r","pr":1,"head":"h","title":"一","failed_checks":["test"],"issues":[9]}"#,
            r#"{"v":1,"key":"b","at":"2026-12-12T00:00:00Z","kind":"review_declined","project":"p","repo":"o/r","pr":2,"head":"h","title":"二","reason":"直す点\n\n［テストの対応］表"}"#,
            r#"{"v":1,"key":"c","at":"2026-12-12T00:00:00Z","kind":"queue_failed","project":"q","repo":"o/r","pr":3,"head":"h","title":"三"}"#,
            r#"{"v":1,"key":"d","at":"2026-12-12T00:00:00Z","kind":"merge_conflict","project":"p","repo":"o/r","pr":4,"head":"h","title":"四","before_start":true}"#,
            r#"{"v":1,"key":"e","at":"2026-12-01T00:00:00Z","kind":"ci_failed","project":"p","repo":"o/r","pr":5,"head":"h","title":"五"}"#,
            r#"{"v":1,"key":"f","at":"2026-12-12T01:00:00Z","kind":"new_kind","project":"p","repo":"o/r","pr":6,"head":"h","title":"六"}"#,
            "壊れた行",
        ]
        .join("\n");
        let since = Timestamp::parse_rfc3339("2026-12-06T00:00:00Z").unwrap();
        let until = Timestamp::parse_rfc3339("2026-12-13T00:00:00Z").unwrap();
        let found = incidents_in(&text, Some(&ProjectId("p".into())), since, until);
        let prs: Vec<u32> = found.iter().map(|i| i.pr.0).collect();
        assert_eq!(prs, [6, 2, 1]);
        assert_eq!(found[0].kind, WeeklyIncidentKind::Other);
        assert_eq!(found[1].reason.as_deref(), Some("直す点"));
        assert_eq!(found[2].failed_checks, ["test"]);
        assert_eq!(found[2].issues, [IssueNumber(9)]);
        assert_eq!(found[2].repo.name, "r");
        let all = incidents_in(&text, None, since, until);
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn long_reasons_are_cut() {
        let long = "あ".repeat(REASON_CHARS + 5);
        let cut = short_reason(&long).unwrap();
        assert_eq!(cut.chars().count(), REASON_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(short_reason("  "), None);
    }

    fn share(project: Option<&str>, cost: i64) -> ClaudeUsageShare {
        ClaudeUsageShare {
            kind: ClaudeUsageShareKind::Session,
            label: "s".into(),
            session: None,
            project: project.map(|p| ProjectId(p.into())),
            track: None,
            tokens: ClaudeTokens {
                input: 10,
                ..ClaudeTokens::default()
            },
            cost_micro_usd: cost,
            requests: 2,
            unpriced_requests: 1,
        }
    }

    #[test]
    fn usage_for_a_project_sums_only_its_sessions() {
        let range = ClaudeUsageBreakdown {
            cost_micro_usd: 600,
            by_session: vec![
                share(Some("p"), 100),
                share(Some("q"), 200),
                share(Some("p"), 300),
            ],
            by_model: vec![share(None, 600)],
            ..ClaudeUsageBreakdown::default()
        };
        let all = usage_for(range.clone(), None);
        assert_eq!(all, range);
        let mine = usage_for(range, Some(&ProjectId("p".into())));
        assert_eq!(mine.cost_micro_usd, 400);
        assert_eq!(mine.tokens.input, 20);
        assert_eq!((mine.requests, mine.unpriced_requests), (4, 2));
        assert_eq!(mine.by_session.len(), 2);
        assert!(mine.by_model.is_empty());
    }

    #[test]
    fn tracks_split_into_done_and_stalled() {
        let track = |id: &str, column: Column, updated: i64| Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(0),
            updated_at: at(updated),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let state = StoredState {
            tracks: vec![
                track("done-new", Column::Done, 9 * DAY_SECS),
                track("done-old", Column::Done, DAY_SECS),
                track("wip-stuck", Column::InProgress, 5 * DAY_SECS),
                track("wip-fresh", Column::InProgress, 9 * DAY_SECS),
                track("preview-stuck", Column::Preview, 4 * DAY_SECS),
                track("todo-old", Column::Todo, DAY_SECS),
            ],
            ..StoredState::default()
        };
        let (done, stalled) = tracks(&state, None, at(3 * DAY_SECS), at(10 * DAY_SECS));
        let names = |rows: &[WeeklyTrack]| rows.iter().map(|t| t.title.clone()).collect::<Vec<_>>();
        assert_eq!(names(&done), ["done-new"]);
        assert_eq!(names(&stalled), ["preview-stuck", "wip-stuck"]);
        let (done, _) = tracks(
            &state,
            Some(&ProjectId("q".into())),
            at(0),
            at(10 * DAY_SECS),
        );
        assert!(done.is_empty());
    }
}
