//! 企画ごとの「動き」と、dot の報告欄。どちらも読み取りだけで、保存から組み立てる。

use std::collections::HashSet;

use deck_api::*;
use deck_store::{StoredState, TimelineScope};

use super::{Inner, Service, lock, not_found, page_limit};
use crate::activity;

/// 企画と、出さないセッションを除いた保存の中身。
struct ProjectState {
    project: ProjectSummary,
    /// 出さないセッションの紐づけと判断待ちを除いてある。
    state: StoredState,
    hidden: HashSet<SessionId>,
}

impl Service {
    fn project_state(&self, inner: &Inner, project: &ProjectId) -> Result<ProjectState, ApiError> {
        let mut state = inner.store.state()?;
        let found = state
            .projects
            .iter()
            .find(|p| &p.id == project)
            .cloned()
            .ok_or_else(|| not_found(format!("企画 {project}")))?;
        let hidden = self.hidden_ids(&state);
        state.bindings.retain(|b| !hidden.contains(&b.session));
        state
            .open_attention
            .retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        Ok(ProjectState {
            project: found,
            state,
            hidden,
        })
    }

    /// 企画の出来事を、枝 → 項目 → 出来事の木で返す。
    pub fn project_activity(
        &self,
        project: &ProjectId,
        query: ProjectActivityQuery,
    ) -> Result<ProjectActivity, ApiError> {
        let limit = page_limit(query.limit.unwrap_or(ACTIVITY_DEFAULT_LIMIT))?;
        let now = self.clock.now();
        let inner = lock(&self.inner);
        let ProjectState {
            project: found,
            state,
            hidden,
        } = self.project_state(&inner, project)?;
        let scope = TimelineScope {
            project: project.clone(),
            sessions: activity::project_sessions(&state, project),
        };
        let query = TimelineQuery {
            before: query.before,
            limit,
        };
        let mut page = inner.store.project_timeline(&scope, &query)?;
        // 続きの位置は、出さない行を除く前の最後の行で決める。
        let next_before = page
            .entries
            .last()
            .filter(|_| page.has_more)
            .map(|entry| entry.rev);
        // 作業がこの企画のものでも、出さないセッションの出来事は出さない。
        page.entries
            .retain(|e| e.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        Ok(ProjectActivity {
            generated_at: now,
            project: project.clone(),
            branches: activity::tree(&state, &found, page.entries),
            name: found.name,
            has_more: page.has_more,
            next_before,
        })
    }

    /// 企画の dot の最新の引き継ぎと、企画の開いている判断待ち。
    pub fn dot_report(&self, project: &ProjectId) -> Result<DotReport, ApiError> {
        let now = self.clock.now();
        let (mut attention, attention_total) = {
            let inner = lock(&self.inner);
            let found = self.project_state(&inner, project)?;
            activity::dot_attention(found.state, project)
        };
        attention.iter_mut().for_each(crate::attention::decorate);
        self.mark_explained(&mut attention)?;
        // 引き継ぎのファイルは、ロックを放してから読む。
        let progress = self
            .last_project_handoff(project)?
            .and_then(activity::dot_progress);
        Ok(DotReport {
            generated_at: now,
            project: project.clone(),
            progress,
            attention,
            attention_total,
        })
    }
}
