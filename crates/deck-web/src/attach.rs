//! 会話の写真と添付の、ブラウザなしで試せる決め事。
//!
//! 大きい写真は、上げる前にブラウザで縮める（通信と Claude への入力を軽くするため）。小さいものは
//! そのまま上げる。
//!
//! 会話に届いた添付（[`deck_api::ContentBlock::Attachment`]）のうち画像は、ID で
//! [`SessionRoute::GetBlock`] から取って小さく出す。ファイルのパスは使わない。

use deck_api::{ATTACHMENT_CONTENT_TYPES, BlockId, SessionId, SessionRoute};

use crate::chat::size_label;
use crate::route;

/// 会話の添付のうち、画像として出す種類（サービスがその種類のまま返すもの）。
const SHOWN_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 縮めたあとの長い辺の上限（画素）。
pub const MAX_SIDE: u32 = 1600;
/// この大きさまでで、辺も上限以内なら、縮めずにそのまま上げる。
pub const KEEP_AS_IS_BYTES: u64 = 3 * 1024 * 1024;

/// ブラウザが教える種類（空のことがある）か、ファイル名の拡張子から、上げるときの `Content-Type` を決める。
pub fn declared_type(mime: &str, name: &str) -> String {
    let mime = mime.trim().to_ascii_lowercase();
    if !mime.is_empty() {
        return match mime.as_str() {
            "image/jpg" => "image/jpeg".into(),
            "image/heif" => "image/heic".into(),
            _ => mime,
        };
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "heic" | "heif" => "image/heic",
        _ => "",
    }
    .into()
}

/// サービスが受け取れる種類か。
pub fn is_accepted(content_type: &str) -> bool {
    ATTACHMENT_CONTENT_TYPES.contains(&content_type)
}

/// 縮める必要があるか。
pub fn needs_shrink(width: u32, height: u32, bytes: u64) -> bool {
    width.max(height) > MAX_SIDE || bytes > KEEP_AS_IS_BYTES
}

/// 長い辺を [`MAX_SIDE`] に収めた大きさ（小さい画像は広げない）。
pub fn fit(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= MAX_SIDE || longest == 0 {
        return (width.max(1), height.max(1));
    }
    let scale = f64::from(MAX_SIDE) / f64::from(longest);
    let scaled = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    (scaled(width), scaled(height))
}

/// 会話の添付を、画像として出すか。それ以外の種類は「Web では開けません」の案内にする。
pub fn shows_inline(media_type: &str) -> bool {
    let media_type = media_type.trim().to_ascii_lowercase();
    SHOWN_TYPES.contains(&media_type.as_str())
}

/// 会話の添付の本体を取るパス（ID で引く。`<img src>` にそのまま使う）。
pub fn block_path(session: &SessionId, block: &BlockId) -> String {
    route::api_path(SessionRoute::GetBlock, &[&session.0, &block.0])
}

/// 取り直すときのパス。ブラウザが前の失敗を持っていても使わないよう、回数を問い合わせに付ける
/// （サービスは問い合わせを見ない）。`attempt` が 0 ならそのまま。
pub fn retry_src(src: &str, attempt: u32) -> String {
    if attempt == 0 {
        return src.to_string();
    }
    let joint = if src.contains('?') { '&' } else { '?' };
    format!("{src}{joint}retry={attempt}")
}

/// 画像の種類の短い名前（`image/png` なら `PNG`）。分からなければ `None`。
fn kind_label(media_type: &str) -> Option<String> {
    let media_type = media_type.trim().to_ascii_lowercase();
    let sub = media_type.strip_prefix("image/")?;
    Some(match sub {
        "jpeg" | "jpg" => "JPEG".into(),
        "webp" => "WebP".into(),
        "" => return None,
        other => other.to_ascii_uppercase(),
    })
}

/// 画像の読み上げの文。種類と大きさが分かれば添える（「会話の画像（PNG、12KB）」）。
pub fn image_alt(what: &str, media_type: &str, bytes: Option<u32>) -> String {
    let parts: Vec<String> = kind_label(media_type)
        .into_iter()
        .chain(bytes.filter(|&b| b > 0).map(size_label))
        .collect();
    match parts.is_empty() {
        true => what.to_string(),
        false => format!("{what}（{}）", parts.join("、")),
    }
}

/// 出せない添付の案内。
pub fn unavailable_note(media_type: &str, total_bytes: u32) -> String {
    format!(
        "添付（{media_type}、{}）は Web では開けません。",
        size_label(total_bytes)
    )
}

/// 省データの間に、押して取りに行くボタンの文。大きさが分からなければ省く。
pub fn load_label(what: &str, bytes: Option<u32>) -> String {
    match bytes {
        Some(bytes) => format!("{what}を読み込む（{}）", size_label(bytes)),
        None => format!("{what}を読み込む"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_only_images_the_browser_can_draw() {
        for shown in ["image/png", "image/jpeg", "IMAGE/WEBP", " image/gif "] {
            assert!(shows_inline(shown), "{shown}");
        }
        for not_shown in [
            "image/svg+xml",
            "application/pdf",
            "image/heic",
            "",
            "text/html",
        ] {
            assert!(!shows_inline(not_shown), "{not_shown}");
        }
    }

    #[test]
    fn fetches_attachments_by_id_and_never_by_path() {
        let session = SessionId("11111111-1111-4111-8111-111111111111".into());
        assert_eq!(
            block_path(&session, &BlockId("120-0-1".into())),
            "/v2/sessions/11111111-1111-4111-8111-111111111111/blocks/120-0-1"
        );
        // 区切りの `/` は値の中では符号にするので、パスの外へ出られない。
        let path = block_path(&session, &BlockId("../../x".into()));
        assert!(path.ends_with("/blocks/..%2F..%2Fx"), "{path}");
    }

    #[test]
    fn retries_bypass_the_cached_failure() {
        assert_eq!(retry_src("/v2/x", 0), "/v2/x");
        assert_eq!(retry_src("/v2/x", 2), "/v2/x?retry=2");
        assert_eq!(retry_src("/v2/x?a=1", 1), "/v2/x?a=1&retry=1");
    }

    #[test]
    fn alt_text_names_the_kind_and_size() {
        assert_eq!(
            image_alt("会話の画像", "image/png", Some(12_288)),
            "会話の画像（PNG、12KB）"
        );
        assert_eq!(
            image_alt("会話の画像", "image/webp", None),
            "会話の画像（WebP）"
        );
        assert_eq!(image_alt("会話の添付", "", None), "会話の添付");
        assert_eq!(
            image_alt("添えた写真", "application/pdf", Some(2_048)),
            "添えた写真（2KB）"
        );
    }

    #[test]
    fn words_for_attachments() {
        assert_eq!(
            unavailable_note("application/pdf", 2_048),
            "添付（application/pdf、2KB）は Web では開けません。"
        );
        assert_eq!(load_label("画像", Some(1_536)), "画像を読み込む（1KB）");
        assert_eq!(load_label("添付", None), "添付を読み込む");
    }

    #[test]
    fn decides_the_type_from_the_browser_or_the_extension() {
        assert_eq!(declared_type("image/png", "a.png"), "image/png");
        assert_eq!(declared_type("image/jpg", "a"), "image/jpeg");
        assert_eq!(declared_type("image/heif", "a"), "image/heic");
        assert_eq!(declared_type("", "IMG_0001.HEIC"), "image/heic");
        assert_eq!(declared_type("", "memo.txt"), "");
        assert!(is_accepted("image/webp"));
        assert!(!is_accepted("image/gif"));
        assert!(!is_accepted(""));
    }

    #[test]
    fn shrinks_only_big_pictures_and_keeps_the_aspect() {
        assert!(!needs_shrink(1600, 900, 1_000_000));
        assert!(needs_shrink(4032, 3024, 1_000_000));
        assert!(needs_shrink(800, 600, KEEP_AS_IS_BYTES + 1));
        assert_eq!(fit(4032, 3024), (1600, 1200));
        assert_eq!(fit(3024, 4032), (1200, 1600));
        assert_eq!(fit(800, 600), (800, 600));
        assert_eq!(fit(10_000, 1), (1600, 1));
    }
}
