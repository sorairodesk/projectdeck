//! 役割ごとの既定のモデルと推論の強さ（[`ROLE_MODELS_PATH`]、#407）。今は Web 版だけが使い、[`Route`] に
//! 入れないので、ここで足す。
//!
//! 変えられるのは、Deck の画面を開いている人だけ（[`super::person`]）。読むだけなら、ほかの API と同じ相手に返す。

use super::person::{NotPerson, check_person};
use super::*;
use crate::terminal::access::Ask;

fn refusal(why: NotPerson) -> String {
    match why {
        NotPerson::NoToken => {
            "この Deck には API のトークンがないので、画面からは既定を変えられない（設定の api_token_file）"
        }
        NotPerson::OtherOrigin => "別のオリジンからは既定を変えられない",
        NotPerson::NotFromScreen => "既定を変えられるのは、Deck の画面を開いている人だけ",
    }
    .into()
}

type Principal = Option<Extension<auth::Authenticated>>;

fn refused(
    service: &Service,
    headers: &HeaderMap,
    principal: Principal,
    ask: Ask,
) -> Option<String> {
    let principal = principal.map(|Extension(principal)| principal);
    check_person(
        service,
        headers,
        principal.as_ref(),
        ROLE_MODELS_SCREEN,
        ask,
    )
    .err()
    .map(refusal)
}

async fn list(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
) -> Response {
    let read_only = refused(&service, &headers, principal, Ask::Read);
    blocking(service, move |s| json(s.role_models(read_only))).await
}

async fn set(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    if let Some(message) = refused(&service, &headers, principal, Ask::Write) {
        return error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message,
            approval_kind: None,
        });
    }
    let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
        Ok(payload) => payload,
        Err(error) => {
            return body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            });
        }
    };
    blocking(service, move |s| {
        let request: SetRoleModelRequest = body(&headers, &payload)?;
        json(s.set_role_model(request)?)
    })
    .await
}

pub(super) fn routes() -> Router<Arc<Service>> {
    Router::new().route(ROLE_MODELS_PATH, axum::routing::get(list).post(set))
}
