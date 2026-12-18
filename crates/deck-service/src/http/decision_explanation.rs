//! 判断の説明パック（#246）の HTTP。[`Route`] には入れないのでここで足す（`export.rs` と同じ）。
//! ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 認証は単一のトークン（か Tailscale の見出し）で、個人を識別できないので、パックの操作者は利用者の
//! 種別（`user`）だけにして、本人名や主体参照は推測しない。許可リスト外の区分の有効化は 422。

use deck_api::{
    ExplainedAnswerRequest, ProjectId, SetDecisionScopeRequest, decision_explanation_paths as paths,
};

use super::*;

/// `422` にする失敗（許可リスト外・未対応ビルド）を、それ以外の失敗と分ける。
fn respond(error: ApiError) -> Response {
    if crate::is_unprocessable(&error) {
        return (StatusCode::UNPROCESSABLE_ENTITY, axum::Json(error)).into_response();
    }
    error_response(error)
}

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::extract::Path;
    use axum::routing::{get, post};

    async fn scopes(State(service): State<Arc<Service>>, Path(project): Path<String>) -> Response {
        blocking(service, move |s| {
            json(s.decision_scopes(&ProjectId(project))?)
        })
        .await
    }

    async fn set_scopes(
        State(service): State<Arc<Service>>,
        Path(project): Path<String>,
        headers: HeaderMap,
        payload: axum::body::Bytes,
    ) -> Response {
        let request: SetDecisionScopeRequest = match body(&headers, &payload) {
            Ok(request) => request,
            Err(error) => return respond(error),
        };
        let done = tokio::task::spawn_blocking(move || {
            service.set_decision_scopes(&ProjectId(project), request)
        })
        .await;
        match done {
            Ok(Ok(list)) => axum::Json(list).into_response(),
            Ok(Err(error)) => respond(error),
            Err(error) => respond(internal(error.to_string())),
        }
    }

    async fn presentation(State(service): State<Arc<Service>>, Path(id): Path<String>) -> Response {
        blocking(service, move |s| {
            json(s.decision_presentation(&AttentionId(id))?)
        })
        .await
    }

    async fn explained_answer(
        State(service): State<Arc<Service>>,
        Path(id): Path<String>,
        headers: HeaderMap,
        payload: axum::body::Bytes,
    ) -> Response {
        blocking(service, move |s| {
            let request: ExplainedAnswerRequest = body(&headers, &payload)?;
            json(s.explained_answer(&AttentionId(id), request, None)?)
        })
        .await
    }

    async fn explanation(State(service): State<Arc<Service>>, Path(id): Path<String>) -> Response {
        blocking(service, move |s| {
            json(s.decision_explanation(&AttentionId(id))?)
        })
        .await
    }

    Router::new()
        .route(paths::SCOPES, get(scopes).put(set_scopes))
        .route(paths::PRESENTATION, post(presentation))
        .route(paths::EXPLAINED_ANSWER, post(explained_answer))
        .route(paths::EXPLANATION, get(explanation))
}
