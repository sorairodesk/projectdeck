//! Track の出所：作った人と採用の記録（#319）、作業セッションの起動の記録（#225）。Track から引く口
//! （`GET /v2/track-provenance?track=…`）と、PR から引く口（`GET /v2/pr-provenance?repo=…&number=…`）。
//! [`Route`] には入れないのでここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn track(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: TrackProvenanceQuery = query(&uri)?;
            json(s.track_provenance(&query.track)?)
        })
        .await
    }

    async fn pr(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: PrProvenanceQuery = query(&uri)?;
            json(s.pr_provenance(pr_of(&query)?)?)
        })
        .await
    }

    Router::new()
        .route(TRACK_PROVENANCE_PATH, axum::routing::get(track))
        .route(PR_PROVENANCE_PATH, axum::routing::get(pr))
}

fn pr_of(query: &PrProvenanceQuery) -> Result<GitHubItem, ApiError> {
    match query.repo.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
            Ok(GitHubItem::new(
                RepoRef {
                    owner: owner.into(),
                    name: name.into(),
                },
                IssueNumber(query.number),
            ))
        }
        _ => Err(invalid("repo は owner/name の形で書く".into())),
    }
}
