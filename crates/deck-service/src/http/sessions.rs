//! `Sessions` の区画の HTTP の振り分け。

use super::*;

/// 上限を超える画像は、読み切る前に断る。
pub(super) fn body_limit(route: SessionRoute) -> Option<usize> {
    match route {
        SessionRoute::UploadAttachment => Some(MAX_IMAGE_BYTES as usize),
        _ => None,
    }
}

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: SessionRoute,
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
    let session = || SessionId(param(0));
    match route {
        SessionRoute::UploadAttachment => {
            if !ATTACHMENT_CONTENT_TYPES.contains(&media_type(headers)) {
                let error = invalid(format!(
                    "Content-Type は {} のどれかにする",
                    ATTACHMENT_CONTENT_TYPES.join("・")
                ));
                return Ok((StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(error)).into_response());
            }
            json(service.upload_attachment(query(uri)?, media_type(headers), payload)?)
        }
        SessionRoute::GetAttachment => {
            let image = service.attachment(&AttachmentId(param(0)))?;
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
        SessionRoute::ListAgents => json(service.agents()?),
        SessionRoute::StartSession => json(service.start_session(body(headers, payload)?)?),
        SessionRoute::GetSession => json(service.session(&session())?),
        SessionRoute::ListMessages => {
            with_etag(headers, &service.messages(&session(), query(uri)?)?)
        }
        SessionRoute::ListChat => {
            let page = service.messages(&session(), query(uri)?)?;
            with_etag(headers, &ChatPage::from_messages(&page))
        }
        SessionRoute::SendMessage => {
            json(service.send_message(&session(), body(headers, payload)?)?)
        }
        SessionRoute::GetBlock => json(service.block(&session(), &BlockId(param(1)))?),
        SessionRoute::InterruptSession => json(service.interrupt_session(&session())?),
        SessionRoute::ForkSession => {
            json(service.fork_session(&session(), body(headers, payload)?)?)
        }
        SessionRoute::CloseSession => json(service.close_session(&session())?),
        SessionRoute::AddBinding => json(service.add_binding(body(headers, payload)?)?),
        SessionRoute::RemoveBinding => json(service.remove_binding(body(headers, payload)?)?),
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
