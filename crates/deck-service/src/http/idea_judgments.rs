//! Idea の一括の判定（[`deck_api::idea_judgment_paths`]、#163）。今は Web 版だけが使い、[`Route`] に
//! 入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post};
    use deck_api::{
        AnswerIdeaRequest, IdeaJudgmentQuery, StartIdeaJudgmentRequest, idea_judgment_paths,
    };

    async fn list(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: IdeaJudgmentQuery = query(&uri)?;
            json(s.idea_judgments(&query.project)?)
        })
        .await
    }
    // 判定は裏で進むので、すぐ返る。
    async fn start(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        let shared = service.clone();
        blocking(service, move |_| {
            let request: StartIdeaJudgmentRequest = body(&headers, &payload)?;
            json(shared.start_idea_judgment(&request)?)
        })
        .await
    }
    async fn answer(
        State(service): State<Arc<Service>>,
        headers: HeaderMap,
        payload: Body,
    ) -> Response {
        let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
            Ok(payload) => payload,
            Err(error) => {
                return body_error_response(error, || {
                    format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
                });
            }
        };
        blocking(service, move |s| {
            let request: AnswerIdeaRequest = body(&headers, &payload)?;
            json(s.answer_idea(&request)?)
        })
        .await
    }

    Router::new()
        .route(idea_judgment_paths::IDEA_JUDGMENTS, get(list).post(start))
        .route(idea_judgment_paths::IDEA_JUDGMENT_ANSWERS, post(answer))
}
