//! 実績表（`GET /v2/run-tally`、#247 の③）と振り分けの提案（`GET /v2/model-suggestion`、#247 の④）。
//! 利用者と MCP の読み取りに使う。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 数えるのは service の [`Service::run_outcome_tally`] で、問い合わせと応答はどちらも deck-api の型
//! （[`RunTallyQuery`]・[`RunTallyTable`]）のまま。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn tally(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: RunTallyQuery = query(&uri)?;
            json(
                s.run_outcome_tally(&query)
                    .map_err(crate::service::internal)?,
            )
        })
        .await
    }

    async fn suggestion(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: ModelSuggestionQuery = query(&uri)?;
            json(s.model_suggestion(&query)?)
        })
        .await
    }

    Router::new()
        .route(RUN_TALLY_PATH, axum::routing::get(tally))
        .route(MODEL_SUGGESTION_PATH, axum::routing::get(suggestion))
}
