//! `UiPick` の区画の HTTP の振り分け。

use super::*;

/// 上限を超える画像は、読み切る前に断る。
pub(super) fn body_limit(route: UiPickRoute) -> Option<usize> {
    match route {
        UiPickRoute::UploadPickImage => Some(MAX_IMAGE_BYTES as usize),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: UiPickRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        uri,
        headers,
        payload,
        mod_origin_only,
        ..
    } = *req;
    // トークンなしで通した要求には、送れなかった理由を決まった文にして返す（#108）。
    let note = |note: UiNote| {
        json(if mod_origin_only {
            hide_delivery_error(note)
        } else {
            note
        })
    };
    // 本文を待つ間に許さなくなっていないかを、書く前にもう一度見るためのオリジン。
    let origin = match mod_origin_only {
        true => {
            let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
            Some(origin.ok_or_else(other_site)?)
        }
        false => None,
    };
    // `Content-Type` は本文を読む前に `unsupported_pick_content_type` で確かめた。
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        UiPickRoute::GetPickContext => {
            let query: PickContextQuery = query(uri)?;
            // トークンなしで通した要求（`check_token` が `url` と `Origin` を確かめた）には、
            // その `Origin` を mod に持つ企画の文脈だけを返す（#108）。
            json(match origin {
                Some(origin) => service.pick_context_for_origin(&query.url, origin)?,
                None => service.pick_context(&query.url)?,
            })
        }
        UiPickRoute::UploadPickImage => json(service.upload_pick_image(
            &ProjectId(param(0)),
            query(uri)?,
            media_type(headers),
            payload,
            origin,
        )?),
        UiPickRoute::GetPickImage => pick_image_response(service, &PickImageId(param(0))),
        UiPickRoute::ListUiNotes => json(service.ui_notes(&ProjectId(param(0)))?),
        UiPickRoute::CreateUiNote => {
            let request: CreateUiNoteRequest = body(headers, payload)?;
            check_page_origin(headers, &request.pick.page.url)?;
            note(service.create_ui_note(&ProjectId(param(0)), request)?)
        }
        UiPickRoute::ResendUiNote => {
            let id = UiNoteId(param(0));
            note(service.resend_ui_note(&id, body(headers, payload)?, origin)?)
        }
        UiPickRoute::CreateUiNoteIssue => {
            let id = UiNoteId(param(0));
            let created = service
                .create_ui_note_issue(&id, body(headers, payload)?, origin)
                .map_err(|error| hide_issue_target(error, mod_origin_only))?;
            note(created)
        }
        UiPickRoute::ListProjectMods => json(service.project_mods(&ProjectId(param(0)))?),
        UiPickRoute::SetProjectMod => {
            let request = body(headers, payload)?;
            json(service.set_project_mod(&ProjectId(param(0)), request)?)
        }
    }
}

/// Issue を作る先が決まらない理由（企画とリポジトリの設定）は、トークンなしで通した要求には
/// 見せず、決まった始めの文だけにする（#108）。元の文はログに残す。
fn hide_issue_target(error: ApiError, mod_origin_only: bool) -> ApiError {
    if !mod_origin_only
        || error.kind != ApiErrorKind::Invalid
        || !error.message.starts_with(NOTE_ISSUE_NO_TARGET)
    {
        return error;
    }
    eprintln!(
        "deck-service: トークンのない UI pick の要求で Issue を作れない（応答では伏せた）: {}",
        error.message
    );
    invalid(NOTE_ISSUE_NO_TARGET.into())
}

/// 別のオリジンのページが作る指示メモは、そのページと同じオリジンの画面のものに限る。本文を読んで
/// から分かるので、[`check_origin`] のあとで確かめる。
fn check_page_origin(headers: &HeaderMap, page_url: &str) -> Result<(), ApiError> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if origin_allowed(headers) || url_origin(page_url).as_deref() == origin {
        Ok(())
    } else {
        Err(other_site())
    }
}

/// `Content-Type` の、`;` より前。
fn media_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map_or("", str::trim)
}

/// UI pick の書き込みで受けない `Content-Type` なら、415 の応答。本文を読む前に確かめる。ブラウザが事前の確認（CORS
/// preflight）なしに別のサイトへ送れる `text/plain` などを断る。
pub(super) fn unsupported_pick_content_type(
    route: UiPickRoute,
    headers: &HeaderMap,
) -> Option<Response> {
    let accepted: &[&str] = match route {
        UiPickRoute::CreateUiNote | UiPickRoute::ResendUiNote | UiPickRoute::CreateUiNoteIssue => {
            &["application/json"]
        }
        UiPickRoute::UploadPickImage => &PICK_IMAGE_CONTENT_TYPES,
        _ => return None,
    };
    if accepted.contains(&media_type(headers)) {
        return None;
    }
    let error = invalid(format!("Content-Type は {} にする", accepted.join(" か ")));
    Some((StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(error)).into_response())
}

/// UI pick の画像。ID ごとの中身は変わらない。
fn pick_image_response(service: &Service, id: &PickImageId) -> Result<Response, ApiError> {
    let image = service.pick_image(id)?;
    let content_type = HeaderValue::from_static(image.content_type());
    let mut response = (
        [(header::CONTENT_TYPE, content_type)],
        image.bytes().to_vec(),
    )
        .into_response();
    let out = response.headers_mut();
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    guard_image(out);
    Ok(response)
}

/// 別のオリジンの画面が使うルート。CORS はこれと [`PICK_FILES`] の下だけに開ける。
const CORS_ROUTES: [UiPickRoute; 5] = [
    UiPickRoute::GetPickContext,
    UiPickRoute::UploadPickImage,
    UiPickRoute::CreateUiNote,
    UiPickRoute::ResendUiNote,
    UiPickRoute::CreateUiNoteIssue,
];

/// 別のオリジンの画面が読む UI pick の配り物（loader.js と単体の bundle）の置き場所。
const PICK_FILES: &str = "/web/pick/";

/// 事前の確認（preflight）の結果をブラウザが覚えておく秒数。
const PREFLIGHT_MAX_AGE: &str = "600";

/// 別のオリジンの画面から UI pick を使うための CORS。企画の有効な mod の画面の指定にある
/// オリジンにだけ開ける。開けるのは読み書きの許しだけで、書き込みを通すかは [`check_origin`]
/// がルートごとに決める。`check_origin` で断ったときもページが理由を読めるよう、その外側に置く。
///
/// 当てはまらない要求は手を付けずに通す。ブラウザは `Access-Control-Allow-Origin` のない応答を
/// ページに渡さない。
pub(super) async fn pick_cors(
    State(service): State<Arc<Service>>,
    request: Request,
    next: Next,
) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Some(origin) = origin else {
        return next.run(request).await;
    };
    let preflight = request.method() == HttpMethod::OPTIONS;
    if origin_allowed(request.headers()) || !cors_target(&request, preflight) {
        return next.run(request).await;
    }
    let lookup = {
        let origin = origin.clone();
        spawn_blocking(move || service.pick_cors_origin(&origin)).await
    };
    match lookup {
        Ok(Ok(true)) => {}
        // 事前の確認はトークンなしで来るので、内部の文は見せない。元の文はログに残す。
        Ok(Err(error)) => {
            eprintln!("deck-service: UI pick の CORS のオリジンを確かめられない: {error:?}");
            return error_response(internal(ORIGIN_CHECK_FAILED.into()));
        }
        _ => return next.run(request).await,
    }
    let Ok(allow_origin) = HeaderValue::from_str(&origin) else {
        return next.run(request).await;
    };
    if preflight {
        // 公開のページから手元のネットワークのアドレスを呼ぶときの確認（Private Network Access）。
        let private_network = request
            .headers()
            .get("access-control-request-private-network")
            .is_some_and(|value| value == "true");
        let mut response = StatusCode::NO_CONTENT.into_response();
        let out = response.headers_mut();
        out.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST"),
        );
        out.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type"),
        );
        out.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static(PREFLIGHT_MAX_AGE),
        );
        if private_network {
            out.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
        }
        allow(out, allow_origin);
        return response;
    }
    let mut response = next.run(request).await;
    allow(response.headers_mut(), allow_origin);
    response
}

/// CORS を開ける相手か。API はルートとメソッドで（事前の確認では、これから送るメソッドで）、
/// 配り物はパスで見る。同じパスの一覧（`GET …/ui-notes`）は開けない。
fn cors_target(request: &Request, preflight: bool) -> bool {
    let method = if preflight {
        request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    } else {
        request.method().as_str()
    };
    if request.uri().path().starts_with(PICK_FILES) {
        return !preflight && matches!(method, "GET" | "HEAD");
    }
    request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| {
            CORS_ROUTES.iter().any(|route| {
                let route = Route::UiPick(*route);
                let name = match route.method() {
                    Method::Get => "GET",
                    Method::Post => "POST",
                    Method::Put => "PUT",
                };
                route.path() == path.as_str() && name == method
            })
        })
}

fn allow(headers: &mut HeaderMap, origin: HeaderValue) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    // 許すオリジンは要求ごとに変わるので、キャッシュは `Origin` ごとに分けてもらう。
    headers.append(header::VARY, HeaderValue::from_static("origin"));
}
