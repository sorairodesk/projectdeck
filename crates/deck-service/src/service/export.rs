//! 判断の記録の書き出し（`GET /v2/export`、#207 の最初の段）。形は [`deck_api::DeckExport`]。
//!
//! 読むだけで、何も書き換えない。出さないセッションの判断待ちは、ほかの読み出しと同じく除く。

use deck_api::{
    ApiError, AttentionItem, AttentionKind, DeckExport, EXPORT_DECISIONS_MAX, EXPORT_FORMAT,
    ExportQuery, ExportTrack, Idea, MeasurementTarget, ProjectId, REVIEW_SCORES_MAX_DAYS,
    ReviewScoresQuery,
};

use super::{Service, lock, not_found};

/// 閉じた判断待ちを読む数の上限。権限の確認も混ざって読まれるので、書き出す上限より多めに読む。
const DECISIONS_SCAN: u32 = EXPORT_DECISIONS_MAX * 4;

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
        // 企画を絞ったときは、書き出す Idea と Track に付いた契約だけ。
        let measurements = self
            .measurement_contracts()
            .items
            .into_iter()
            .filter(|m| {
                project.is_none()
                    || match &m.target {
                        MeasurementTarget::Idea(id) => ideas.iter().any(|i| &i.id == id),
                        MeasurementTarget::Track(id) => tracks.iter().any(|t| &t.track.id == id),
                    }
            })
            .collect();
        let review_scores = self.review_scores(&ReviewScoresQuery {
            project: query.project.clone(),
            days: Some(REVIEW_SCORES_MAX_DAYS),
        })?;
        Ok(DeckExport {
            format: EXPORT_FORMAT,
            exported_at: self.clock.now(),
            project: query.project.clone(),
            ideas,
            decisions,
            decisions_truncated,
            tracks,
            review_scores,
            measurements,
        })
    }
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
