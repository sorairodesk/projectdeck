//! 実行の経過時間と「遅い」（#1769）：カードの `running_since`・`slow_at`、企画ごとのしきい値、遅かった
//! 実行の記録。
//!
//! 数えるのは、作業セッションが「作業中」になり、そのまま続いている時間。始まりは保存の版の履歴から
//! 出すので、サービスを起動し直してもずれない。
//!
//! 同じ所で、カードの実行の費用とモデル（[`super::costs::run_cost`]）も埋める。

use std::collections::HashMap;

use deck_api::*;
use deck_store::{DeckStore, StoreError, StoredState, WorkingRun};

use super::merge_queue::review_costs;
use super::tracks::track_session_ids;
use super::{Inner, Service, invalid, lock, not_found};

/// 企画ごとの、「遅い」にするまでの分。
struct Thresholds(HashMap<ProjectId, SlowRunThreshold>);

impl Thresholds {
    fn read(store: &dyn DeckStore) -> Result<Self, StoreError> {
        Ok(Self(store.slow_run_thresholds()?.into_iter().collect()))
    }

    /// 企画の分。警告しない企画は `None`。
    fn minutes(&self, project: &ProjectId) -> Option<u32> {
        match self.0.get(project) {
            None => Some(DEFAULT_SLOW_RUN_MINUTES),
            Some(SlowRunThreshold::Minutes(minutes)) => Some(*minutes),
            Some(SlowRunThreshold::Off) => None,
        }
    }
}

fn slow_at(since: Timestamp, minutes: u32) -> Option<Timestamp> {
    Timestamp::from_unix_secs(since.unix_secs() + i64::from(minutes) * 60)
}

/// 作業中の作業セッションか。
fn is_working_session(session: &AgentSession) -> bool {
    session.role == Some(SessionRole::Work) && session.state == SessionState::Working
}

/// Track の作業セッションのうち、作業中で観測が新しいものと、その作業中の並び。
fn working_runs(
    store: &dyn DeckStore,
    state: &StoredState,
    track: &Track,
    now: Timestamp,
) -> Result<Vec<(SessionId, WorkingRun)>, StoreError> {
    let ids = track_session_ids(track, &state.bindings);
    let mut runs = Vec::new();
    for session in &state.sessions {
        let observed_at = session.observed.as_ref().map(|o| o.at);
        if !ids.contains(&session.id)
            || !is_working_session(session)
            || Freshness::classify(observed_at, now) != Freshness::Fresh
        {
            continue;
        }
        if let Some(run) = store.working_run(&session.id)? {
            runs.push((session.id.clone(), run));
        }
    }
    Ok(runs)
}

/// 起動のときに「作業中」を閉じた版か。落ちたサービスが残した実行は、いつ終わったか分からないのに、版の
/// 時刻は起動の時刻になる。起動のときの扱い（[`AgentSession::restart_handling`]）が同じ時刻に載った版で
/// 見分ける。
fn closed_at_startup(session: &AgentSession, at: Timestamp) -> bool {
    session
        .restart_handling
        .as_ref()
        .is_some_and(|handling| handling.at == at)
}

impl Service {
    /// 看板のカードの [`TrackCard::running_since`] と [`TrackCard::slow_at`] を埋める。作業中のセッションが
    /// 複数ある Track は、いちばん早く始まったものを出す。読めなければ省く。
    pub(super) fn fill_running(
        &self,
        inner: &Inner,
        state: &StoredState,
        now: Timestamp,
        cards: &mut [TrackCard],
    ) {
        let fill = |cards: &mut [TrackCard]| -> Result<(), StoreError> {
            let thresholds = Thresholds::read(inner.store.as_ref())?;
            for card in cards {
                let runs = working_runs(inner.store.as_ref(), state, &card.track, now)?;
                card.running_since = runs.iter().map(|(_, run)| run.since).min();
                card.slow_at = card
                    .running_since
                    .zip(thresholds.minutes(&card.track.project))
                    .and_then(|(since, minutes)| slow_at(since, minutes));
            }
            Ok(())
        };
        if let Err(error) = fill(cards) {
            eprintln!("deck-service: 実行の経過時間を読めない: {error}");
        }
        self.fill_run_costs(inner, state, cards);
    }

    /// 看板のカードの [`CardDisplay::run`]（実行の費用とモデルの累計、#2832）を埋める。読めなければ省く。
    fn fill_run_costs(&self, inner: &Inner, state: &StoredState, cards: &mut [TrackCard]) {
        let findings = lock(&self.review_findings).path();
        let file = findings.map(|path| review_costs::file_beside(&path));
        let memo = &mut lock(&self.run_outcomes).run_costs;
        let cards = cards
            .iter_mut()
            .map(|card| (&card.track, &mut card.display.run));
        if let Err(error) = memo.fill(inner.store.as_ref(), state, file, cards) {
            eprintln!("deck-service: 実行の費用を読めない: {error}");
        }
    }

    /// 「遅い」になった実行を記録し、作業中でなくなった記録に終わりの時刻を入れる。画面を開いて
    /// いなくても記録するよう、定期の処理から呼ぶ。
    pub(super) fn record_slow_runs(&self) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        for open in inner.store.open_slow_runs()? {
            if let Some((session, at)) = inner.store.working_run_end(&open.session, open.first)? {
                let ended_at = (!closed_at_startup(&session, at)).then_some(at);
                inner.store.end_slow_run(&open, ended_at)?;
            }
        }
        let mut state = inner.store.state()?;
        // 看板と同じく、出さないセッションは数えない。調べるのは、数え得るものだけにする。
        state.sessions.retain(is_working_session);
        let hidden = self.hidden_ids(&state);
        state.sessions.retain(|s| !hidden.contains(&s.id));
        let thresholds = Thresholds::read(inner.store.as_ref())?;
        for track in state.tracks.iter().filter(|t| t.archived_at.is_none()) {
            let Some(minutes) = thresholds.minutes(&track.project) else {
                continue;
            };
            for (session, run) in working_runs(inner.store.as_ref(), &state, track, now)? {
                if slow_at(run.since, minutes).is_none_or(|slow| now < slow) {
                    continue;
                }
                let slow = SlowRun {
                    track: track.id.clone(),
                    session,
                    running_since: run.since,
                    threshold_minutes: minutes,
                    noticed_at: now,
                    ended_at: None,
                };
                inner.store.record_slow_run(&slow, run.first)?;
            }
        }
        Ok(())
    }

    /// 保存してあるしきい値（`GET /v2/slow-run-settings`）。
    pub fn slow_run_settings(&self) -> Result<SlowRunSettingList, ApiError> {
        let saved = lock(&self.inner).store.slow_run_thresholds()?;
        Ok(SlowRunSettingList {
            default_minutes: DEFAULT_SLOW_RUN_MINUTES,
            settings: saved
                .into_iter()
                .map(|(project, threshold)| SlowRunSetting {
                    project,
                    threshold: Some(threshold),
                })
                .collect(),
        })
    }

    /// 企画のしきい値を保存する（`POST /v2/slow-run-settings`）。省くと保存を消して既定に戻す。
    pub fn set_slow_run_setting(
        &self,
        request: &SetSlowRunSettingRequest,
    ) -> Result<SlowRunSetting, ApiError> {
        if request.threshold == Some(SlowRunThreshold::Minutes(0)) {
            return Err(invalid("「遅い」のしきい値は1分以上にする"));
        }
        let print = Self::fingerprint(TrackRoute::SetSlowRunSetting, "", request);
        let (setting, _) = self.once(&request.idempotency_key, print, || {
            let mut inner = lock(&self.inner);
            let project = &request.project;
            if !inner
                .store
                .state()?
                .projects
                .iter()
                .any(|p| &p.id == project)
            {
                return Err(not_found(format!("企画 {project}")));
            }
            inner
                .store
                .set_slow_run_threshold(project, request.threshold)?;
            Ok((
                SlowRunSetting {
                    project: project.clone(),
                    threshold: request.threshold,
                },
                Vec::new(),
            ))
        })?;
        Ok(setting)
    }

    /// 遅かった実行の記録（`GET /v2/slow-runs`）。
    pub fn slow_runs(&self, query: &SlowRunQuery) -> Result<SlowRunList, ApiError> {
        let runs = lock(&self.inner).store.slow_runs(query.track.as_ref())?;
        Ok(SlowRunList { runs })
    }
}
