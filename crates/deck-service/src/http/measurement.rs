//! Idea と Track に付けた計測の契約（[`deck_api::measurement_paths`]、#205）。今は Web 版と CLI
//! だけが使い、[`Route`] に入れないので、ここで足す。ほかの API と同じく、Host・トークン・Origin の
//! 確かめを通る。

use super::*;

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post};
    use deck_api::{
        RemoveMeasurementContractRequest, SetMeasurementContractRequest, measurement_paths,
    };

    async fn list(State(service): State<Arc<Service>>) -> Response {
        blocking(service, move |s| json(s.measurement_contracts())).await
    }
    async fn set(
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
            let request: SetMeasurementContractRequest = body(&headers, &payload)?;
            json(s.set_measurement_contract(request)?)
        })
        .await
    }
    async fn remove(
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
            let request: RemoveMeasurementContractRequest = body(&headers, &payload)?;
            s.remove_measurement_contract(&request)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
        .await
    }

    Router::new()
        .route(measurement_paths::MEASUREMENT_CONTRACTS, get(list).put(set))
        .route(
            measurement_paths::MEASUREMENT_CONTRACTS_REMOVE,
            post(remove),
        )
}
