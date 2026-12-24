//! 画面から企画を足す・外す（[`project_registry_paths`]、#419）。今は Web 版だけが使うので、[`Route`] に入れずに
//! ここで足す。
//!
//! 確かめる・足す・clone を用意する・外すのは、Deck の画面を開いている人だけ（[`super::person`]）。企画を足すと、Deck の `gh` で
//! そのリポジトリを読み書きし、中のコードを動かせるようになるため。一覧は、ほかの API と同じ相手に返す。

use super::person::{NotPerson, check_person};
use super::*;
use crate::terminal::access::Ask;

fn refusal(why: NotPerson) -> String {
    match why {
        NotPerson::NoToken => {
            "この Deck には API のトークンがないので、画面からは企画を足すのも外すのもできない（設定の api_token_file）"
        }
        NotPerson::OtherOrigin => "別のオリジンからは、企画を足すのも外すのもできない",
        NotPerson::NotFromScreen => "企画を足す・外すのは、Deck の画面を開いている人だけ",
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
    let screen = PROJECT_REGISTRY_SCREEN;
    check_person(service, headers, principal.as_ref(), screen, ask)
        .err()
        .map(refusal)
}

async fn list(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
) -> Response {
    let read_only = refused(&service, &headers, principal, Ask::Read);
    blocking(service, move |s| json(s.project_registry(read_only)?)).await
}

/// 人からの要求の本文を読む。人でなければ断る応答を返す。
async fn person_body<T: serde::de::DeserializeOwned>(
    service: &Service,
    principal: Principal,
    headers: &HeaderMap,
    payload: Body,
) -> Result<T, Response> {
    if let Some(message) = refused(service, headers, principal, Ask::Write) {
        return Err(error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message,
            approval_kind: None,
        }));
    }
    let payload = read_limited(payload, headers, JSON_BODY_MAX)
        .await
        .map_err(|error| {
            body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            })
        })?;
    body(headers, &payload).map_err(error_response)
}

async fn check(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    match person_body(&service, principal, &headers, payload).await {
        Ok(request) => blocking(service, move |s| json(s.check_new_project(request)?)).await,
        Err(response) => response,
    }
}

async fn add(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    match person_body(&service, principal, &headers, payload).await {
        Ok(request) => blocking(service, move |s| json(s.add_project(request)?)).await,
        Err(response) => response,
    }
}

async fn prepare_clone(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    match person_body(&service, principal, &headers, payload).await {
        Ok(request) => blocking(service, move |s| json(s.prepare_project_clone(request)?)).await,
        Err(response) => response,
    }
}

async fn remove(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    match person_body(&service, principal, &headers, payload).await {
        Ok(request) => blocking(service, move |s| json(s.remove_project(request)?)).await,
        Err(response) => response,
    }
}

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    use project_registry_paths::*;
    Router::new()
        .route(PROJECT_REGISTRY, get(list).post(add))
        .route(CHECK, post(check))
        .route(CLONE, post(prepare_clone))
        .route(REMOVE, post(remove))
}
