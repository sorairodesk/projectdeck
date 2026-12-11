//! 会話の入力欄に添える写真の、ブラウザなしで試せる決め事。
//!
//! 大きい写真は、上げる前にブラウザで縮める（通信と Claude への入力を軽くするため）。小さいものは
//! そのまま上げる。

use deck_api::ATTACHMENT_CONTENT_TYPES;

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

#[cfg(test)]
mod tests {
    use super::*;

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
