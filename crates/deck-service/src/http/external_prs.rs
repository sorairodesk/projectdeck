//! 外部 PR の一覧（`GET /v2/external-prs`、#319）。利用者の画面のための口（画面はまだない）。
//! 外の人が書いた文字（題・作者・ブランチ）を返すので、[`Route`] にも MCP にも入れない。
//! ほかの API と同じく、Host・トークン・Origin の確かめを通る。

use tokio::sync::Semaphore;

use super::*;

/// 同時に引く数。GitHub を読むあいだ待つので、ほかの要求の枠を使わない。
static READS: Semaphore = Semaphore::const_new(2);

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn list(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        let slot = match READS.acquire().await {
            Ok(slot) => slot,
            Err(error) => return error_response(internal(error.to_string())),
        };
        blocking(service, move |s| {
            let _slot = slot;
            let query: ExternalPrQuery = query(&uri)?;
            json(s.external_prs(&query)?)
        })
        .await
    }

    Router::new().route(EXTERNAL_PRS_PATH, axum::routing::get(list))
}
