//! 利用枠が切れて止まった会話の続き（#1223、`service/limit_resume.rs`）の一覧と操作。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 全体の設定は利用枠の使い方に響くので、変えられるのは Deck の画面を開いている人だけ（[`super::person`]、
//! #1711）。会話ごとの「続けない」は減らす側なので、ほかの API と同じ相手から受ける。

use super::person::{NotPerson, check_person};
use super::*;
use crate::terminal::access::Ask;

/// 全体の設定を変えられない相手に返す文。トークンのない Deck では、だれなのかを決められないので、ほかの
/// API と同じく受ける（断ると、画面からも切にできなくなる）。
fn refusal(why: NotPerson) -> Option<&'static str> {
    match why {
        NotPerson::NoToken => None,
        NotPerson::OtherOrigin => Some("別のオリジンからは、この設定を変えられない"),
        NotPerson::NotFromScreen => Some(
            "この設定を変えられるのは、Deck の画面を開いている人だけ（画面から変えて出たときは、画面を読み込み直す）",
        ),
    }
}

async fn list(State(service): State<Arc<Service>>) -> Response {
    blocking(service, move |s| json(s.limit_resumes()?)).await
}

/// 本文を読んで、書いたあとの一覧を返す。
async fn write<T: DeserializeOwned + Send + 'static>(
    service: Arc<Service>,
    headers: HeaderMap,
    payload: Body,
    run: fn(&Service, T) -> Result<LimitResumeList, ApiError>,
) -> Response {
    let payload = match read_limited(payload, &headers, JSON_BODY_MAX).await {
        Ok(payload) => payload,
        Err(error) => {
            return body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            });
        }
    };
    blocking(service, move |s| json(run(s, body(&headers, &payload)?)?)).await
}

async fn set(
    State(service): State<Arc<Service>>,
    principal: Option<Extension<auth::Authenticated>>,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    let principal = principal.map(|Extension(principal)| principal);
    let person = check_person(
        &service,
        &headers,
        principal.as_ref(),
        LIMIT_RESUME_SCREEN,
        Ask::Write,
    );
    if let Some(message) = person.err().and_then(refusal) {
        return error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message: message.into(),
            approval_kind: None,
        });
    }
    write(service, headers, payload, Service::set_limit_resume).await
}

async fn cancel(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    write(
        service,
        headers,
        payload,
        |s, request: CancelLimitResumeRequest| s.cancel_limit_resume(&request),
    )
    .await
}

pub(super) fn routes() -> Router<Arc<Service>> {
    Router::new()
        .route(LIMIT_RESUME_PATH, axum::routing::get(list).post(set))
        .route(LIMIT_RESUME_CANCEL_PATH, post(cancel))
}
