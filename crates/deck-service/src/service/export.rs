//! 判断の記録の書き出し（`GET /v2/export`、#207 の最初の段）。形は [`deck_api::DeckExport`]。
//!
//! 読むだけで、何も書き換えない。出さないセッションの判断待ちは、ほかの読み出しと同じく除く。
//!
//! 会話の本文は頼んだときだけ入れる（#207 の②）。発言は画面と同じ読み方（[`Service::messages`]、
//! Claude Code の会話の記録から読むセッションも同じ）で、省かずに（`full`）読み、念のため伏字（#228）を
//! もう一度通す。セッションごとに [`EXPORT_SESSION_MESSAGES_MAX`]、全体で [`EXPORT_MESSAGES_MAX`] まで。

use std::collections::HashMap;

use deck_api::{
    ApiError, AttentionItem, AttentionKind, ConversationMessage, DeckExport, Detail,
    EXPORT_DECISIONS_MAX, EXPORT_FORMAT, EXPORT_MESSAGES_MAX, EXPORT_SESSION_MESSAGES_MAX,
    ExportConversation, ExportQuery, ExportTrack, Idea, MeasurementResultsQuery, MeasurementTarget,
    MessagePageQuery, ProjectId, REVIEW_SCORES_MAX_DAYS, ReviewScoresQuery, SessionId,
};
use deck_store::StoredState;

use super::{MAX_PAGE, Service, lock, not_found, project_of};
use crate::redact;

/// 閉じた判断待ちを読む数の上限。権限の確認も混ざって読まれるので、書き出す上限より多めに読む。
pub(super) const DECISIONS_SCAN: u32 = EXPORT_DECISIONS_MAX * 4;

impl Service {
    pub fn export(&self, query: &ExportQuery) -> Result<DeckExport, ApiError> {
        let project = query.project.as_ref();
        let snapshot = self.snapshot()?;
        if let Some(project) = project
            && !snapshot.projects.iter().any(|p| &p.id == project)
        {
            return Err(not_found(format!("企画 {}", project.0)));
        }
        let ideas: Vec<Idea> = self
            .ideas()?
            .ideas
            .into_iter()
            .filter(|idea| in_project(idea_project(idea), project))
            .collect();
        let (decisions, decisions_truncated) = {
            let inner = lock(&self.inner);
            let hidden = self.hidden_ids(&inner.store.state()?);
            let closed = inner.store.closed_attention(DECISIONS_SCAN)?;
            let scanned_all = (closed.len() as u32) < DECISIONS_SCAN;
            let kept: Vec<AttentionItem> = closed
                .into_iter()
                .filter(|a| a.kind != AttentionKind::Permission)
                .filter(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)))
                .filter(|a| in_project(a.work.as_ref().map(|w| &w.project), project))
                .collect();
            decisions(kept, scanned_all)
        };
        let tracks: Vec<ExportTrack> = snapshot
            .tracks
            .into_iter()
            .filter(|card| in_project(Some(&card.track.project), project))
            .map(|card| ExportTrack {
                track: card.track,
                pr: card.pr,
            })
            .collect();
        // 企画を絞ったときは、書き出す Idea と Track に付いた契約と結果だけ。
        let measured = |target: &MeasurementTarget| {
            project.is_none()
                || match target {
                    MeasurementTarget::Idea(id) => ideas.iter().any(|i| &i.id == id),
                    MeasurementTarget::Track(id) => tracks.iter().any(|t| &t.track.id == id),
                }
        };
        let mut measurements = self.measurement_contracts().items;
        measurements.retain(|m| measured(&m.target));
        let mut measurement_results =
            self.measurement_results(&MeasurementResultsQuery::default())?;
        measurement_results
            .items
            .retain(|result| measured(&result.target));
        let (conversations, conversations_truncated) = match query.conversations {
            true => self.export_conversations(project)?,
            false => (Vec::new(), false),
        };
        let review_scores = self.review_scores(&ReviewScoresQuery {
            project: query.project.clone(),
            days: Some(REVIEW_SCORES_MAX_DAYS),
        })?;
        let decision_explanation_packs = match query.decision_packs {
            true => self.export_decision_packs(project)?,
            false => Vec::new(),
        };
        Ok(DeckExport {
            decision_explanation_packs,
            format: EXPORT_FORMAT,
            exported_at: self.clock.now(),
            project: query.project.clone(),
            ideas,
            decisions,
            decisions_truncated,
            tracks,
            review_scores,
            measurements,
            measurement_results: Some(measurement_results),
            conversations,
            conversations_truncated,
        })
    }

    /// 会話の本文。2つめは、全体の上限で書き出さなかった発言があるか。
    fn export_conversations(
        &self,
        project: Option<&ProjectId>,
    ) -> Result<(Vec<ExportConversation>, bool), ApiError> {
        let mut sessions: Vec<ExportConversation> = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            let hidden = self.hidden_ids(&state);
            let projects = session_projects(&state);
            state
                .sessions
                .into_iter()
                .filter(|s| !hidden.contains(&s.id))
                .map(|s| ExportConversation {
                    project: projects.get(&s.id).cloned(),
                    session: s.id,
                    name: s.name,
                    role: s.role,
                    started_at: s.started_at,
                    messages: Vec::new(),
                    truncated: false,
                })
                .filter(|c| in_project(c.project.as_ref(), project))
                .collect()
        };
        sessions.sort_by(|a, b| a.session.0.cmp(&b.session.0));
        let mut left = EXPORT_MESSAGES_MAX;
        let mut cut = false;
        for conversation in &mut sessions {
            let limit = left.min(EXPORT_SESSION_MESSAGES_MAX);
            let (messages, more) = self.export_messages(&conversation.session, limit)?;
            left -= messages.len() as u32;
            conversation.messages = messages;
            conversation.truncated = more;
            // 全体の上限で読まなかった分があるか（セッションごとの上限だけなら、全体は切れていない）。
            cut |= more && limit < EXPORT_SESSION_MESSAGES_MAX;
        }
        Ok((sessions, cut))
    }

    /// 1つのセッションの、新しいものから `limit` 件までの発言（`seq` の昇順）。2つめは、もっと古い発言が
    /// 残っているか。
    fn export_messages(
        &self,
        session: &SessionId,
        limit: u32,
    ) -> Result<(Vec<ConversationMessage>, bool), ApiError> {
        let mut messages: Vec<ConversationMessage> = Vec::new();
        let mut before = None;
        loop {
            let want = limit - messages.len() as u32;
            if want == 0 {
                // 上限ちょうどで止めたときに、まだ古い発言があるかを1件だけ見る。
                let rest = self.messages(
                    session,
                    MessagePageQuery {
                        before,
                        after: None,
                        limit: 1,
                        detail: Detail::Summary,
                    },
                )?;
                return Ok((messages, !rest.messages.is_empty()));
            }
            let page = self.messages(
                session,
                MessagePageQuery {
                    before,
                    after: None,
                    limit: want.min(MAX_PAGE),
                    detail: Detail::Full,
                },
            )?;
            let Some(first) = page.messages.first().map(|m| m.seq) else {
                return Ok((messages, false));
            };
            let mut page_messages = page.messages;
            for message in &mut page_messages {
                redact::redact_message(message);
            }
            page_messages.append(&mut messages);
            messages = page_messages;
            if !page.has_more {
                return Ok((messages, false));
            }
            before = Some(first);
        }
    }
}

/// セッションが紐づいている企画（最初に見つかった紐づけ）。
fn session_projects(state: &StoredState) -> HashMap<SessionId, ProjectId> {
    let mut map = HashMap::new();
    for binding in &state.bindings {
        if let Some(project) = project_of(&binding.target, &state.tracks) {
            map.entry(binding.session.clone())
                .or_insert_with(|| project.clone());
        }
    }
    map
}

fn idea_project(idea: &Idea) -> Option<&ProjectId> {
    idea.target.as_ref().map(|t| &t.project)
}

/// 企画を絞っていなければすべて、絞っていればその企画のものだけ。企画の分からないものは、絞ったときは
/// 除く。
fn in_project(of: Option<&ProjectId>, project: Option<&ProjectId>) -> bool {
    match project {
        None => true,
        Some(project) => of == Some(project),
    }
}

/// 書き出す上限で切り、画面の文言を外す。読み切れなかったか上限で切ったら `true` を添える。
fn decisions(mut kept: Vec<AttentionItem>, scanned_all: bool) -> (Vec<AttentionItem>, bool) {
    let max = EXPORT_DECISIONS_MAX as usize;
    let truncated = !scanned_all || kept.len() > max;
    kept.truncate(max);
    for item in &mut kept {
        item.display = None;
    }
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_by_project_only_when_asked() {
        let deck = ProjectId("deck".into());
        let other = ProjectId("other".into());
        assert!(in_project(None, None));
        assert!(in_project(Some(&other), None));
        assert!(in_project(Some(&deck), Some(&deck)));
        assert!(!in_project(Some(&other), Some(&deck)));
        assert!(!in_project(None, Some(&deck)));
    }
}
