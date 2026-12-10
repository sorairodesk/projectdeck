//! 要求の本文の大きさの上限（#19）。
//!
//! 本文はまとめて読まずに少しずつ受け取り、上限を超えたところで読むのをやめて断る（413）。
//! `Content-Length` の申告が上限を超えていれば、読み始める前に断る。申告のない本文（chunked）も
//! 受け取りながら数えるので、同じ上限で止まる。
//!
//! | 本文 | 上限 |
//! |---|---|
//! | JSON（下の表にないルートの既定） | [`JSON_BODY_MAX`] |
//! | Vault の書類の作成・保存 | [`VAULT_BODY_MAX`] |
//! | スレッドの文字だけの作成・投稿 | [`THREAD_TEXT_BODY_MAX`] |
//! | トークンを渡すログイン（トークンなしで呼べる） | [`LOGIN_BODY_MAX`] |
//! | dot・Duet・クラウドの MCP | [`MCP_BODY_MAX`] |
//! | 企画のアイコン | `deck_api::PROJECT_ICON_MAX_BYTES` |
//! | 写真の添付・UI pick の画像 | `deck_api::MAX_IMAGE_BYTES` |
//! | スレッドと報告の画像・動画 | 形式ごと（`media::Format::max_bytes`） |
//!
//! トークンを設定したサービスでは、トークンの検査（`http::auth::check_token`）が本文を読む前に
//! 断るので、トークンのない要求の本文は読まない。

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use deck_api::VAULT_TEXT_MAX_BYTES;
use tokio::time::timeout;
use tokio_stream::StreamExt;

/// JSON の本文の既定の上限。Idea の Issue の本文（65,000 文字）なども十分に入る。
pub(crate) const JSON_BODY_MAX: usize = 1024 * 1024;
/// Vault の書類の作成・保存の上限。本文（[`VAULT_TEXT_MAX_BYTES`]）を JSON の文字列にすると、
/// 改行などの書き換えで長くなるので、その分を見込む。
pub(crate) const VAULT_BODY_MAX: usize = 2 * VAULT_TEXT_MAX_BYTES + 64 * 1024;
/// スレッドの文字だけの作成・投稿の上限。
pub(crate) const THREAD_TEXT_BODY_MAX: usize = 64 * 1024;
/// トークンを渡すログイン（`deck_api::AUTH_SESSION_PATH`）の上限。トークンなしで呼べるので小さくする。
pub(crate) const LOGIN_BODY_MAX: usize = 4 * 1024;
/// MCP（dot・Duet・クラウド）の要求の上限。書類の書き込み（512 KiB）に、JSON の分を足す。
pub(crate) const MCP_BODY_MAX: usize = 2 * 1024 * 1024;
/// 本文がこの時間届かなければ打ち切る。
pub(crate) const BODY_IDLE: Duration = Duration::from_secs(60);

/// 本文を読めなかったわけ。
#[derive(Debug)]
pub(crate) enum BodyError {
    /// 上限を超えた（申告か、受け取った量で）。
    TooLarge,
    /// [`BODY_IDLE`] の間、何も届かなかった。
    Stalled,
    /// 途中で読めなくなった。
    Broken(String),
}

/// `Content-Length` の申告。
pub(crate) fn announced_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// 本文を `limit` バイトまで読む。超えたら、その先は読まずに [`BodyError::TooLarge`] を返す。
pub(crate) async fn read_limited(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
) -> Result<Bytes, BodyError> {
    if announced_length(headers).is_some_and(|length| length > limit as u64) {
        return Err(BodyError::TooLarge);
    }
    let mut stream = body.into_data_stream();
    let mut data = Vec::new();
    loop {
        let next = timeout(BODY_IDLE, stream.next())
            .await
            .map_err(|_| BodyError::Stalled)?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|error| BodyError::Broken(error.to_string()))?;
        if data.len() + chunk.len() > limit {
            return Err(BodyError::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(data))
}

/// 断るときに見せる上限（KiB か MiB）。
pub(crate) fn shown_limit(limit: usize) -> String {
    if limit >= 1024 * 1024 && limit.is_multiple_of(1024 * 1024) {
        format!("{} MiB", limit / (1024 * 1024))
    } else {
        format!("{} KiB", limit.div_ceil(1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunked(chunks: Vec<&'static [u8]>) -> Body {
        let stream = tokio_stream::iter(
            chunks
                .into_iter()
                .map(|chunk| Ok::<_, std::io::Error>(Bytes::from_static(chunk))),
        );
        Body::from_stream(stream)
    }

    #[tokio::test]
    async fn reads_up_to_the_limit_and_stops_after_it() {
        let headers = HeaderMap::new();
        let body = read_limited(chunked(vec![b"ab", b"cd"]), &headers, 4)
            .await
            .unwrap();
        assert_eq!(&body[..], b"abcd");
        assert!(matches!(
            read_limited(chunked(vec![b"ab", b"cd", b"e"]), &headers, 4).await,
            Err(BodyError::TooLarge)
        ));
    }

    #[tokio::test]
    async fn refuses_an_announced_length_over_the_limit_before_reading() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, 5.into());
        assert!(matches!(
            read_limited(Body::empty(), &headers, 4).await,
            Err(BodyError::TooLarge)
        ));
    }

    #[test]
    fn shows_the_limit_in_round_units() {
        assert_eq!(shown_limit(JSON_BODY_MAX), "1 MiB");
        assert_eq!(shown_limit(LOGIN_BODY_MAX), "4 KiB");
        assert_eq!(shown_limit(VAULT_BODY_MAX), "2112 KiB");
    }
}
