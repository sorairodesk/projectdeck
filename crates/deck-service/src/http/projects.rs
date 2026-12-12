//! `Projects` の区画の HTTP の振り分け。

use super::*;

/// 上限を超える画像は、読み切る前に断る。
pub(super) fn body_limit(route: ProjectRoute) -> Option<usize> {
    match route {
        ProjectRoute::SetProjectIcon => Some(PROJECT_ICON_MAX_BYTES),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: ProjectRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        uri,
        headers,
        payload,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        ProjectRoute::SetProjectActive => {
            let request: SetProjectActiveRequest = body(headers, payload)?;
            json(service.set_project_active(&ProjectId(param(0)), request.active)?)
        }
        ProjectRoute::SetProjectKinds => {
            let request: SetProjectKindsRequest = body(headers, payload)?;
            json(service.set_project_kinds(&ProjectId(param(0)), &request.kinds)?)
        }
        ProjectRoute::GetProjectIcon => icon_response(service, &ProjectId(param(0)), uri, headers),
        ProjectRoute::SetProjectIcon => {
            // `image/*` はブラウザの別のサイトからは事前の確認なしに送れない。
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            json(service.set_project_icon(&ProjectId(param(0)), content_type, payload)?)
        }
        ProjectRoute::RemoveProjectIcon => json(service.remove_project_icon(&ProjectId(param(0)))?),
        ProjectRoute::GetBoardDrift => json(service.board_drift()?),
    }
}

/// アイコンの画像。版を `ETag` にする。
fn icon_response(
    service: &Service,
    project: &ProjectId,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let requested: ProjectIconQuery = query(uri)?;
    let (version, format, bytes) = service.project_icon(project)?;
    let tag = format!("\"{version}\"");
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|t| t.trim().trim_start_matches("W/") == tag)
        });
    let mut response = if unchanged {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        response
    } else {
        let content_type = HeaderValue::from_static(format.content_type());
        ([(header::CONTENT_TYPE, content_type)], bytes).into_response()
    };
    // 版を指定した URL の中身は変わらない。版のない URL は、毎回 ETag で確かめさせる。
    let cache = if requested.v.as_deref() == Some(version.as_str()) {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    let etag = HeaderValue::from_str(&tag).map_err(|error| internal(error.to_string()))?;
    let out = response.headers_mut();
    out.insert(header::ETAG, etag);
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    guard_image(out);
    Ok(response)
}
