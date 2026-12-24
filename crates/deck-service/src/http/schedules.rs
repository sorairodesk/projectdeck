//! 予定（[`deck_api::schedule_paths`]、#843）。今は Web 版だけが使い、[`Route`] に入れないので、ここで足す。
//!
//! 確かめのコマンドはサービスの利用者の権限で動くので、書き込みと「試す」は、Deck の画面を開いている人の
//! 要求だけを受ける（[`super::person`]）。読むだけなら、ほかの API と同じ相手に返すが、コマンドは人にだけ見せる。

use super::person::{NotPerson, check_person};
use super::*;
use crate::terminal::access::Ask;

fn refusal(why: NotPerson) -> String {
    match why {
        NotPerson::NoToken => {
            "この Deck には API のトークンがないので、予定は使えない（設定の api_token_file）"
        }
        NotPerson::OtherOrigin => "別のオリジンからは予定を変えられない",
        NotPerson::NotFromScreen => "予定を変えられるのは、Deck の画面を開いている人だけ",
    }
    .into()
}

type Principal = Option<Extension<auth::Authenticated>>;

/// 人の要求の本文を読む。
async fn person_body<T: DeserializeOwned>(
    service: &Service,
    headers: &HeaderMap,
    principal: Principal,
    payload: Body,
) -> Result<T, Response> {
    let principal = principal.map(|Extension(principal)| principal);
    check_person(
        service,
        headers,
        principal.as_ref(),
        SCHEDULES_SCREEN,
        Ask::Write,
    )
    .map_err(|why| {
        error_response(ApiError {
            hint: None,
            kind: ApiErrorKind::Forbidden,
            message: refusal(why),
            approval_kind: None,
        })
    })?;
    let payload = read_limited(payload, headers, JSON_BODY_MAX)
        .await
        .map_err(|error| {
            body_error_response(error, || {
                format!("本文は {} までにする", shown_limit(JSON_BODY_MAX))
            })
        })?;
    body(headers, &payload).map_err(error_response)
}

/// 書いて、書いたあとの一覧を返す。
macro_rules! writes {
    ($name:ident, $request:ty, |$service:ident, $value:ident| $run:expr) => {
        async fn $name(
            State(service): State<Arc<Service>>,
            principal: Principal,
            headers: HeaderMap,
            payload: Body,
        ) -> Response {
            let request = person_body::<$request>(&service, &headers, principal, payload).await;
            let $value = match request {
                Ok(request) => request,
                Err(refused) => return refused,
            };
            blocking(service, move |$service| {
                let project = $value.project.clone();
                $run?;
                json($service.schedules(&project, None)?)
            })
            .await
        }
    };
}

writes!(set, SetScheduleRequest, |s, request| s
    .set_schedule(request));
writes!(remove, ScheduleRef, |s, request| s
    .remove_schedule(&request));
writes!(stop, StopSchedulesRequest, |s, request| s
    .stop_schedules(&request));
writes!(accept, ScheduleQuery, |s, _request| s.accept_schedules());

async fn list(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let principal = principal.map(|Extension(principal)| principal);
    let person = check_person(
        &service,
        &headers,
        principal.as_ref(),
        SCHEDULES_SCREEN,
        Ask::Read,
    );
    blocking(service, move |s| {
        let query: ScheduleQuery = query(&uri)?;
        json(s.schedules(&query.project, person.err().map(refusal))?)
    })
    .await
}

async fn check(
    State(service): State<Arc<Service>>,
    principal: Principal,
    headers: HeaderMap,
    payload: Body,
) -> Response {
    let target: ScheduleRef = match person_body(&service, &headers, principal, payload).await {
        Ok(target) => target,
        Err(refused) => return refused,
    };
    let shared = service.clone();
    blocking(service, move |_| json(shared.try_schedule(&target)?)).await
}

pub(super) fn routes() -> Router<Arc<Service>> {
    use axum::routing::get;
    Router::new()
        .route(schedule_paths::SCHEDULES, get(list).post(set))
        .route(schedule_paths::REMOVE, post(remove))
        .route(schedule_paths::STOP, post(stop))
        .route(schedule_paths::ACCEPT, post(accept))
        .route(schedule_paths::CHECK, post(check))
}
