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
//! 本文の受け取りには、途中で止まったとき（[`BODY_IDLE`]）のほかに、全体の期限（[`body_total`]）も
//! 付ける。少しずつ送り続けて接続を持ち続けることはできない。期限は上限に比例させ、4 KiB の
//! ログインなら約 30 秒、1 MiB の JSON なら 1 分半、2 MiB の MCP なら 2 分半にする。
//!
//! トークンを設定したサービスでは、トークンの検査（`http::auth::check_token`）が本文を読む前に
//! 断るので、トークンのない要求の本文は読まない。

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use deck_api::VAULT_TEXT_MAX_BYTES;
use tokio::time::{Instant, timeout};
use tokio_stream::StreamExt;

/// JSON の本文の既定の上限。Idea の Issue の本文（65,000 文字）なども十分に入る。
pub(crate) const JSON_BODY_MAX: usize = 1024 * 1024;
/// Vault の書類の作成・保存の上限。本文（[`VAULT_TEXT_MAX_BYTES`]）を JSON の文字列にすると、
/// 書き換えで長くなるので、その分を見込む。いちばん長くなるのは制御文字で、1 バイトが `\u0001`
/// の 6 バイトになる。読んだ後で本文の長さを測り直すより簡単なので、本文が全部制御文字でも入る
/// 6 倍に、ほかの欄の分（64 KiB）を足す。本文そのものの上限は、読んだ後にサービスが確かめる。
pub(crate) const VAULT_BODY_MAX: usize = 6 * VAULT_TEXT_MAX_BYTES + 64 * 1024;
/// スレッドの文字だけの作成・投稿の上限。
pub(crate) const THREAD_TEXT_BODY_MAX: usize = 64 * 1024;
/// トークンを渡すログイン（`deck_api::AUTH_SESSION_PATH`）の上限。トークンなしで呼べるので小さくする。
pub(crate) const LOGIN_BODY_MAX: usize = 4 * 1024;
/// MCP（dot・Duet・クラウド）の要求の上限。書類の書き込み（512 KiB）に、JSON の分を足す。
pub(crate) const MCP_BODY_MAX: usize = 2 * 1024 * 1024;
/// 本文がこの時間届かなければ打ち切る。
pub(crate) const BODY_IDLE: Duration = Duration::from_secs(60);
/// 本文の受け取り全体の期限の、上限によらない分。
const BODY_TOTAL_BASE: Duration = Duration::from_secs(30);
/// 本文の受け取り全体の期限に、上限 1 MiB ごとに足す分（約 17 KiB/秒より遅い送り方は断る）。
const BODY_TOTAL_PER_MIB: Duration = Duration::from_secs(60);

/// `limit` バイトまでの本文の受け取り全体にかけてよい時間。
pub(crate) fn body_total(limit: usize) -> Duration {
    let per_mib = BODY_TOTAL_PER_MIB.as_millis() as u64;
    let extra = (limit as u64).saturating_mul(per_mib) / (1024 * 1024);
    BODY_TOTAL_BASE + Duration::from_millis(extra)
}

/// 本文を読めなかったわけ。
#[derive(Debug)]
pub(crate) enum BodyError {
    /// 上限を超えた（申告か、受け取った量で）。
    TooLarge,
    /// [`BODY_IDLE`] の間、何も届かなかった。
    Stalled,
    /// 全体の期限（[`body_total`]）までに読み終わらなかった。
    TimedOut,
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
/// 全体で [`body_total`] を過ぎたら [`BodyError::TimedOut`] を返す。
pub(crate) async fn read_limited(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
) -> Result<Bytes, BodyError> {
    read_limited_within(body, headers, limit, body_total(limit)).await
}

/// [`read_limited`] の、全体の期限を `total` にしたもの。
async fn read_limited_within(
    body: Body,
    headers: &HeaderMap,
    limit: usize,
    total: Duration,
) -> Result<Bytes, BodyError> {
    if announced_length(headers).is_some_and(|length| length > limit as u64) {
        return Err(BodyError::TooLarge);
    }
    let deadline = Instant::now() + total;
    let mut stream = body.into_data_stream();
    let mut data = Vec::new();
    loop {
        // `receive_thread_media` と同じく、止まったときの待ちも全体の期限で切る。
        let wait = BODY_IDLE.min(deadline.saturating_duration_since(Instant::now()));
        let next = timeout(wait, stream.next()).await;
        if Instant::now() >= deadline {
            return Err(BodyError::TimedOut);
        }
        let Some(chunk) = next.map_err(|_| BodyError::Stalled)? else {
            break;
        };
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
        assert_eq!(shown_limit(VAULT_BODY_MAX), "6208 KiB");
    }

    #[test]
    fn the_total_deadline_grows_with_the_limit() {
        assert_eq!(body_total(0), Duration::from_secs(30));
        assert!(body_total(LOGIN_BODY_MAX) < Duration::from_secs(31));
        assert_eq!(body_total(JSON_BODY_MAX), Duration::from_secs(90));
        assert_eq!(body_total(MCP_BODY_MAX), Duration::from_secs(150));
    }

    /// `every` ごとに 1 バイトずつ、いつまでも届く本文。
    fn trickle(every: Duration) -> Body {
        let ticks = tokio_stream::wrappers::IntervalStream::new(tokio::time::interval(every));
        Body::from_stream(ticks.map(|_| Ok::<_, std::io::Error>(Bytes::from_static(b"a"))))
    }

    // 時計を止めて進めるので、実際には待たない。
    #[tokio::test(start_paused = true)]
    async fn a_body_that_keeps_trickling_is_cut_off_at_the_total_deadline() {
        let headers = HeaderMap::new();
        let started = Instant::now();
        // 止まった判定（60 秒）より短い間隔で届き続けても、全体の期限（約 30 秒）で打ち切る。
        let result = read_limited(trickle(Duration::from_secs(10)), &headers, LOGIN_BODY_MAX).await;
        assert!(matches!(result, Err(BodyError::TimedOut)), "{result:?}");
        let spent = started.elapsed();
        assert!(spent >= body_total(LOGIN_BODY_MAX), "{spent:?}");
        assert!(spent < Duration::from_secs(41), "{spent:?}");
        // 期限を短くしても同じ。
        let result = read_limited_within(
            trickle(Duration::from_secs(1)),
            &headers,
            JSON_BODY_MAX,
            Duration::from_secs(5),
        )
        .await;
        assert!(matches!(result, Err(BodyError::TimedOut)), "{result:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_stops_is_cut_off_after_the_idle_time() {
        let headers = HeaderMap::new();
        let stream = tokio_stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"a"))])
            .chain(tokio_stream::pending());
        let result = read_limited(Body::from_stream(stream), &headers, JSON_BODY_MAX).await;
        assert!(matches!(result, Err(BodyError::Stalled)), "{result:?}");
    }
}
