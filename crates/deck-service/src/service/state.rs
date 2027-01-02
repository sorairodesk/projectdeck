//! 状態の読み取り：スナップショット、全体の流れ、作業の詳細、出来事の購読。

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use deck_api::*;
use deck_store::EventsSince;

use super::{
    HeldDetail, HeldWorkColumns, Inner, MAX_REPLAY, REPLAY_PAGE, Service, Subscription,
    WorkColumns, api_error, lock, merge_queue, page_limit, session_of, start_queue, tracks,
    upstream,
};
use crate::{attention, view};

/// 持っている作業の詳細がこの秒数より古ければ、返したうえで裏で取り直す。[`STALE_AFTER_SECS`] 以上
/// 古ければ返さない。
const DETAIL_FRESH_SECS: i64 = 60;

/// 状態を1回返すのにかかった時間の内訳。起動した直後の1回目は、覚えのない所から全部を読むので、ほかより重い。
/// どこが重いかを本番の記録で見分けるために、その1回だけ出す。ほかの処理が鍵を持ったまま会話の記録を調べて
/// いれば、その時間は待つ側の「手順と待ち」に出る。
struct Laps {
    last: Instant,
    laps: Vec<(&'static str, Duration)>,
}

impl Laps {
    fn start() -> Self {
        Self {
            last: Instant::now(),
            laps: Vec::new(),
        }
    }

    fn lap(&mut self, name: &'static str) {
        self.laps.push((name, self.last.elapsed()));
        self.last = Instant::now();
    }

    fn report(&self) {
        let total: Duration = self.laps.iter().map(|(_, took)| *took).sum();
        let parts: Vec<String> = self
            .laps
            .iter()
            .map(|(name, took)| format!("{name} {:.2}", took.as_secs_f64()))
            .collect();
        // 書けなくても、状態は返す（`eprintln!` は、書けないと panic する）。
        let _ = writeln!(
            std::io::stderr(),
            "deck-service: 起動して最初の状態に {:.2} 秒（{}）",
            total.as_secs_f64(),
            parts.join("、")
        );
    }
}

impl Service {
    pub fn snapshot(&self) -> Result<StateSnapshot, ApiError> {
        let now = self.clock.now();
        let mut laps = Laps::start();
        self.read_steps(now)?;
        let mut inner = lock(&self.inner);
        laps.lap("手順と待ち");
        self.refresh_locked(&mut inner, now)?;
        let mut state = inner.store.state()?;
        laps.lap("保存");
        let hidden = self.hidden_ids(&state);
        laps.lap("会話の記録");
        state.sessions.retain(|s| !hidden.contains(&s.id));
        state.bindings.retain(|b| !hidden.contains(&b.session));
        state
            .open_attention
            .retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        state
            .agent_settings
            .retain(|s| session_of(&s.target).is_none_or(|id| !hidden.contains(id)));
        state
            .open_attention
            .iter_mut()
            .for_each(attention::decorate);
        state.sessions.iter_mut().for_each(|s| self.show_paused(s));
        self.mark_explained_in(&inner, &mut state.open_attention)?;
        // 看板のバッジは処理が続いている件だけから作る。
        let (active, finished) = self.visible_queue(std::mem::take(&mut state.merge_queue));
        state.merge_queue = active;
        let queueable =
            |project: &ProjectId, pr: &GitHubItem| self.queue_config(project, pr).is_ok();
        // 動いた時刻は、版が進んだセッションだけ保存に聞き直す（同じ看板の中で同じセッションも1回）。
        let round = RefCell::new(inner.moved.round());
        let left = lock(&self.left_tracks).clone();
        let from_body = self.planned_from_body();
        // 順番待ちは、始められるようになれば Deck が始めるので、作業が止まっているとは言わない。
        let queued = lock(&self.start_queue).tracks();
        let mut tracks = tracks::track_cards(
            &state,
            now,
            &queueable,
            &|id| queued.contains(id) || self.cloud_thread(id).is_some(),
            &|id| round.borrow_mut().get(&*inner.store, id),
            &|id| left.contains(id) && !queued.contains(id),
            &from_body,
        );
        let blocks = self.start_blocks(&state);
        start_queue::fill_cards(
            &lock(&self.start_queue),
            &lock(&self.start_waits),
            &blocks,
            &state,
            &mut tracks,
        );
        let codex = self.codex_view();
        if let Some(codex) = &codex {
            super::codex_view::fill_cards(&state, &codex.guards, &mut tracks);
        }
        {
            let queue = lock(&self.start_queue);
            super::limit_resume::fill_cards(
                &queue,
                &lock(&self.limit_resumes),
                &state,
                &mut tracks,
            );
        }
        let limit_waits = self.limit_waiting(&state);
        super::waiting::fill_cards(&state, &limit_waits, &mut tracks);
        super::track_attempts::fill_cards(&lock(&self.track_attempts), &mut tracks);
        self.before_problems(&state, &HashSet::new())
            .fill_cards(&mut tracks);
        let vetted = self.vetted_ideas(&state);
        for card in tracks.iter_mut().filter(|c| vetted.contains(&c.track.id)) {
            let idea = card.display.idea.get_or_insert(CardIdea {
                recommend: None,
                held_until: None,
                confidence: None,
                vetted: false,
            });
            idea.vetted = true;
        }
        round.into_inner().finish(&mut inner.moved);
        inner.fill_done_at(&mut tracks);
        self.fill_running(&inner, &state, now, &mut tracks);
        laps.lap("看板");
        let mut merge_queue = std::mem::take(&mut state.merge_queue);
        merge_queue.extend(finished);
        let pr_reviews =
            merge_queue::visible_reviews(std::mem::take(&mut state.pr_reviews), |pr| {
                self.merge_queue
                    .get()
                    .is_some_and(|queue| queue.is_open_pr(pr))
            });
        let Inner {
            store, said, steps, ..
        } = &mut *inner;
        let said = said.said(&**store, &state.sessions);
        let steps = steps.steps(&**store, &state.sessions, now);
        laps.lap("発言");
        let columns = WorkColumns::of(&state.tracks);
        state.works.iter_mut().for_each(|work| columns.show(work));
        if !self.first_state_told.swap(true, Ordering::Relaxed) {
            laps.report();
        }
        let idle_projects = self.projects_not_in_use(&state.projects);
        Ok(StateSnapshot {
            rev: state.rev,
            generated_at: now,
            projects: state.projects,
            works: state.works,
            sessions: state.sessions,
            bindings: state.bindings,
            attention: state.open_attention,
            sources: inner.sources.to_vec(),
            agent_settings: state.agent_settings,
            tracks,
            dot_approvals: state.dot_approvals,
            idea_issue_settings: state.idea_issue_settings,
            merge_queue,
            pr_reviews,
            said,
            steps,
            limit_waits,
            codex,
            idle_projects,
        })
    }

    /// `freshness` を判定し直したうえで、版番号が `known` のどれかのままかを確かめる。304 を返すときに、
    /// 保存の全体を読み、出さないセッションを調べる手間を省く。版番号を返せば変わっていない。
    pub fn unchanged_rev(&self, known: &[Rev]) -> Result<Option<Rev>, ApiError> {
        if known.is_empty() {
            return Ok(None);
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        self.refresh_locked(&mut inner, now)?;
        let rev = self.rev();
        Ok(known.contains(&rev).then_some(rev))
    }

    pub fn timeline(&self, mut query: TimelineQuery) -> Result<TimelinePage, ApiError> {
        query.limit = page_limit(query.limit)?;
        let inner = lock(&self.inner);
        let mut page = inner.store.timeline(&query)?;
        let hidden = self.hidden_ids(&inner.store.state()?);
        page.entries
            .retain(|e| e.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        Ok(page)
    }

    /// 作業の詳細。同じ作業の取得済みの値が [`STALE_AFTER_SECS`] 秒より新しく、保存している作業が
    /// 変わっていなければ、それをすぐ返す。取得した時刻は `fetched_at` に入ったままになる。
    pub fn work_detail(
        self: &Arc<Self>,
        work: &WorkRef,
        detail: Detail,
    ) -> Result<WorkDetail, ApiError> {
        let stored = lock(&self.inner)
            .store
            .state()?
            .works
            .into_iter()
            .find(|w| &w.work == work)
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, "作業が見つからない"))?;
        let now = self.clock.now();
        let held = lock(&self.details)
            .get(work)
            .filter(|held| held.stored == stored && held.at.secs_until(now) < STALE_AFTER_SECS)
            .map(|held| (held.at.secs_until(now), held.detail.clone()));
        let mut fetched = match held {
            Some((age, held)) => {
                if age >= DETAIL_FRESH_SECS {
                    self.refresh_detail_later(work.clone(), stored);
                }
                held
            }
            None => self.fetch_detail(work, stored)?,
        };
        // 持っている詳細は看板の値のままにし、返す分だけ置き換える。
        self.show_work_column(&mut HeldWorkColumns::default(), &mut fetched.summary)?;
        view::work_detail(&mut fetched, detail);
        Ok(fetched)
    }

    /// 取得して持つ。失敗したら持っている値を捨てるので、次の要求が取り直して失敗を返す。
    fn fetch_detail(&self, work: &WorkRef, stored: WorkSummary) -> Result<WorkDetail, ApiError> {
        let at = self.clock.now();
        // 取得には時間がかかるので、ロックを持たずに呼ぶ。
        let fetched = self.work_source.fetch_work_detail(work);
        let mut details = lock(&self.details);
        details.retain(|_, held| held.at.secs_until(at) < STALE_AFTER_SECS);
        match fetched {
            Ok(detail) => {
                let held = HeldDetail {
                    at,
                    stored,
                    detail: detail.clone(),
                };
                details.insert(work.clone(), held);
                Ok(detail)
            }
            Err(error) => {
                details.remove(work);
                Err(upstream(error))
            }
        }
    }

    fn refresh_detail_later(self: &Arc<Self>, work: WorkRef, stored: WorkSummary) {
        if !lock(&self.refreshing_details).insert(work.clone()) {
            return;
        }
        let service = self.clone();
        std::thread::spawn(move || {
            if let Err(error) = service.fetch_detail(&work, stored) {
                eprintln!("deck-service: 作業の詳細を取り直せない: {}", error.message);
            }
            lock(&service.refreshing_details).remove(&work);
        });
    }

    /// `since` より後の出来事と、以後の出来事を受け取る。`since` がなければ以後の分だけ。`since` のあとに
    /// 判断の説明パックの区分が変わっていれば、続きの代わりに `Gap` を1件だけ返す。
    pub fn subscribe(&self, since: Option<Rev>) -> Result<Subscription, ApiError> {
        let inner = lock(&self.inner);
        // 記録は inner を持って行うので、ここで購読すると backlog と重ならない。
        let live = self.live.subscribe();
        let mut backlog = Vec::new();
        let Some(since) = since else {
            return Ok(Subscription { backlog, live });
        };
        let gap = |reason: String| EventEnvelope {
            rev: self.rev(),
            at: self.clock.now(),
            event: DeckEvent::Gap(Gap { since, reason }),
        };
        // 区分の変更で変わる印（`explained`）は、記録した出来事（企画の更新）を当てても直らない。続きを
        // 送ると画面の版だけが進んで古い印が残るので、変更より前の版からの再購読には状態を取り直させる。
        if inner
            .store
            .decision_scopes_changed_rev()?
            .is_some_and(|changed| since < changed)
        {
            backlog.push(gap("判断の説明パックの区分が変わった".into()));
            return Ok(Subscription { backlog, live });
        }
        let mut cursor = since;
        loop {
            match inner.store.events_since(cursor, REPLAY_PAGE)? {
                EventsSince::Gap { .. } => {
                    backlog = vec![gap(format!("rev {since} の続きは送れない"))];
                    break;
                }
                EventsSince::Events(events) => {
                    let Some(last) = events.last() else { break };
                    cursor = last.rev;
                    backlog.extend(events);
                    if backlog.len() > MAX_REPLAY {
                        backlog = vec![gap(format!("rev {since} からの出来事が多すぎる"))];
                        break;
                    }
                }
            }
        }
        let hidden = self.hidden_ids(&inner.store.state()?);
        backlog.retain(|envelope| !self.hidden_event(&envelope.event, &hidden));
        for envelope in &mut backlog {
            self.show_paused_in(&mut envelope.event);
        }
        Ok(Subscription { backlog, live })
    }
}
