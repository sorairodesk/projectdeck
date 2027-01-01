//! `Sessions` の区画の HTTP の振り分け。

use super::person::sessions_person;
use super::*;
use crate::service::{BlockAttachment, BlockReply};
use sha2::{Digest, Sha256};

/// 上限を超える画像は、読み切る前に断る。
pub(super) fn body_limit(route: SessionRoute) -> Option<usize> {
    match route {
        SessionRoute::UploadAttachment => Some(MAX_IMAGE_BYTES as usize),
        _ => None,
    }
}

/// 本文を読む前に断る応答。写真の添付は、受けない種類なら 20 MiB を受け取る前に 415 で断る。
pub(super) fn refused_before_body(route: SessionRoute, headers: &HeaderMap) -> Option<Response> {
    if route != SessionRoute::UploadAttachment
        || ATTACHMENT_CONTENT_TYPES.contains(&media_type(headers))
    {
        return None;
    }
    let error = invalid(format!(
        "Content-Type は {} のどれかにする",
        ATTACHMENT_CONTENT_TYPES.join("・")
    ));
    Some((StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(error)).into_response())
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
        authenticated,
        ..
    } = *req;
    let person = || sessions_person(service, headers, authenticated);
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    let session = || SessionId(param(0));
    match route {
        SessionRoute::UploadAttachment => {
            // 種類は本文を読む前に `refused_before_body` で確かめた。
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
        SessionRoute::StartSession => json(view::session_response(
            service.start_session(body(headers, payload)?, person())?,
        )),
        SessionRoute::GetSession => json(view::session_response(service.session(&session())?)),
        SessionRoute::ListMessages => {
            with_etag(headers, &service.messages(&session(), query(uri)?)?)
        }
        SessionRoute::ListChat => {
            let page = service.messages(&session(), query(uri)?)?;
            with_etag(headers, &ChatPage::from_messages(&page))
        }
        SessionRoute::SendMessage => {
            json(service.send_message(&session(), body(headers, payload)?, person())?)
        }
        SessionRoute::GetBlock => {
            // 添付は本体をそのまま返す（JSON にしない）。添付でなければ省いた本文を返す。
            match service.block_reply(&session(), &BlockId(param(1)))? {
                BlockReply::Attachment(attachment) => {
                    Ok(block_attachment_response(attachment, headers))
                }
                BlockReply::Body(body) => json(body),
            }
        }
        SessionRoute::InterruptSession => json(view::session_response(
            service.interrupt_session(&session())?,
        )),
        SessionRoute::ForkSession => json(view::session_response(service.fork_session(
            &session(),
            body(headers, payload)?,
            person(),
        )?)),
        SessionRoute::CloseSession => {
            json(view::session_response(service.close_session(&session())?))
        }
        SessionRoute::GetSessionDiff => json(service.session_diff(&session())?),
        SessionRoute::ListCheckpoints => json(service.checkpoints(&session())?),
        SessionRoute::CreateCheckpoint => {
            json(service.create_checkpoint(&session(), body(headers, payload)?)?)
        }
        SessionRoute::RestoreCheckpoint => {
            json(service.restore_checkpoint(&session(), &param(1), body(headers, payload)?)?)
        }
        // 仮の受け手。CLI から一覧を取る処理を入れるまで（#2431）。
        SessionRoute::GetSessionSkills => {
            let id = session();
            service.session(&id)?;
            json(SessionSkillList {
                session: id,
                state: SkillListState::NotYet,
                skills: Vec::new(),
            })
        }
        SessionRoute::GetCheckpointDiff => {
            json(service.checkpoint_diff(&session(), &param(1), query(uri)?)?)
        }
        SessionRoute::AddBinding => json(service.add_binding(body(headers, payload)?)?),
        SessionRoute::RemoveBinding => json(service.remove_binding(body(headers, payload)?)?),
    }
}

/// 会話に出した添付の本体を、ブラウザに持たせておく秒数。観測しているだけのセッションの ID は
/// 記録の中の位置なので、記録が書き直されると同じ ID が別の添付を指しうる。immutable にはせず、
/// 中身の ETag で確かめ直させる。
const BLOCK_ATTACHMENT_MAX_AGE: &str = "private, max-age=300";

/// 会話に出した添付の本体の応答。中身が同じなら（`If-None-Match` が ETag と同じなら）304。
fn block_attachment_response(attachment: BlockAttachment, headers: &HeaderMap) -> Response {
    let content_type = attachment.content_type;
    let digest = Sha256::digest(&attachment.bytes);
    let etag = format!("\"{}\"", hex(&digest[..16]));
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|tags| {
            tags.split(',')
                .any(|tag| tag.trim().trim_start_matches("W/") == etag || tag.trim() == "*")
        });
    let mut response = match fresh {
        true => StatusCode::NOT_MODIFIED.into_response(),
        false => (
            [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
            attachment.bytes,
        )
            .into_response(),
    };
    let out = response.headers_mut();
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(BLOCK_ATTACHMENT_MAX_AGE),
    );
    if let Ok(etag) = HeaderValue::from_str(&etag) {
        out.insert(header::ETAG, etag);
    }
    // 画像として出せない種類は、開かずに保存させる。
    if !content_type.starts_with("image/") {
        out.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    guard_image(out);
    response
}

/// バイト列の16進。
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `Content-Type` の、`;` より前。
fn media_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map_or("", str::trim)
}
