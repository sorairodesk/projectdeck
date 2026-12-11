//! URL のパスの1区切りと、問い合わせ文字列の値に入れる文字列の符号化。

/// 予約されていない文字（ASCII の英数字と `-._~`）だけをそのまま残し、
/// ほかのバイトを大文字の16進の `%XX` にする（RFC 3986 のパーセントエンコード）。
/// UTF-8 の文字は、バイトごとに符号にする。
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unreserved_and_encodes_the_rest() {
        assert_eq!(percent_encode("aZ09-._~"), "aZ09-._~");
        assert_eq!(
            percent_encode("a b/c?d&e=f#g%"),
            "a%20b%2Fc%3Fd%26e%3Df%23g%25"
        );
        assert_eq!(percent_encode("企画"), "%E4%BC%81%E7%94%BB");
        assert_eq!(percent_encode(""), "");
    }
}
