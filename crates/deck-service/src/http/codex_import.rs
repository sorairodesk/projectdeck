//! Codex の変更の取り込み（[`deck_api::CODEX_IMPORT_PATH`] ほか、#90）。今は Web 版だけが使い、[`Route`] に入れないので、
//! ここで足す。CLI と MCP には足さない。
//!
//! 読む口は、ほかの API と同じ相手に返す。作業フォルダに書く口（取り込む・続ける・捨てる）と、作業フォルダを用意しうる
//! 数える口は、Deck の画面を開いている人だけ（[`super::person`]）。

use std::collections::BTreeSet;

use axum::extract::Path;

use super::person::{NotPerson, check_person};
use super::*;
use crate::terminal::access::Ask;

type Principal = Option<Extension<auth::Authenticated>>;

fn refusal(why: NotPerson) -> ApiError {
    let message = match why {
        NotPerson::NoToken => {
            "この Deck には API のトークンがないので、画面から取り込みを操作できない（設定の api_token_file）"
        }
        NotPerson::OtherOrigin => "別のオリジンからは取り込みを操作できない",
        NotPerson::NotFromScreen => "取り込みを操作できるのは、Deck の画面を開いている人だけ",
    };
    ApiError {
        hint: None,
        kind: ApiErrorKind::Forbidden,
        message: message.into(),
        approval_kind: None,
    }
}

fn person(service: &Service, headers: &HeaderMap, principal: Principal) -> Result<(), ApiError> {
    let principal = principal.map(|Extension(principal)| principal);
    check_person(
        service,
        headers,
        principal.as_ref(),
        CODEX_IMPORT_SCREEN,
        Ask::Write,
    )
    .map_err(refusal)
}

/// 本文を読んで `T` にする。
async fn read<T: DeserializeOwned>(headers: &HeaderMap, payload: Body) -> Result<T, Response> {
    let payload = read_limited(payload, headers, JSON_BODY_MAX)
        .await
        .map_err(|error| {
            body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            })
        })?;
    body(headers, &payload).map_err(error_response)
}

async fn show(State(service): State<Arc<Service>>, Path(session): Path<String>) -> Response {
    let id = SessionId(session);
    blocking(service, move |s| json(s.codex_import(&id)?)).await
}

async fn take(
    State(service): State<Arc<Service>>,
    Path(session): Path<String>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    if let Err(error) = person(&service, &headers, principal) {
        return error_response(error);
    }
    let request: TakeCodexChangesRequest = match read(&headers, payload).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let id = SessionId(session);
    blocking(service, move |s| {
        let picked: BTreeSet<String> = request.picked.into_iter().collect();
        json(s.take_codex_changes_shown(&id, &request.version, &picked)?)
    })
    .await
}

async fn resume(
    State(service): State<Arc<Service>>,
    Path(session): Path<String>,
    principal: Principal,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = person(&service, &headers, principal) {
        return error_response(error);
    }
    let id = SessionId(session);
    blocking(service, move |s| {
        s.continue_codex_changes(&id)?;
        json(s.codex_import(&id)?)
    })
    .await
}

async fn discard(
    State(service): State<Arc<Service>>,
    Path(session): Path<String>,
    principal: Principal,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = person(&service, &headers, principal) {
        return error_response(error);
    }
    let id = SessionId(session);
    blocking(service, move |s| {
        s.drop_codex_changes(&id)?;
        json(s.codex_import(&id)?)
    })
    .await
}

async fn uncommitted(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    if let Err(error) = person(&service, &headers, principal) {
        return error_response(error);
    }
    let request: CodexTargetRequest = match read(&headers, payload).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    blocking(service, move |s| {
        let uncommitted = s.codex_uncommitted(&request.target)?;
        json(CodexUncommitted { uncommitted })
    })
    .await
}

async fn waits(State(service): State<Arc<Service>>, headers: HeaderMap, payload: Body) -> Response {
    let request: CodexTargetRequest = match read(&headers, payload).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    blocking(service, move |s| {
        let waiting = s.codex_import_waits(&request.target)?;
        json(CodexImportWaits { waiting })
    })
    .await
}

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::{get, post};
    Router::new()
        .route(CODEX_IMPORT_PATH, get(show))
        .route(CODEX_IMPORT_TAKE_PATH, post(take))
        .route(CODEX_IMPORT_CONTINUE_PATH, post(resume))
        .route(CODEX_IMPORT_DROP_PATH, post(discard))
        .route(CODEX_UNCOMMITTED_PATH, post(uncommitted))
        .route(CODEX_IMPORT_WAITS_PATH, post(waits))
}
