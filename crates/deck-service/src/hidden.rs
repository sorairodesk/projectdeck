//! 見えない文字と、向きを変える文字の表。見た目で別の物に見せられないよう、人に見せる前に使う。

/// 制御文字、見えない文字、向きを変える文字か。
pub(crate) fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c as u32,
            0xad | 0x34f
                | 0x61c
                | 0x115f..=0x1160
                | 0x17b4..=0x17b5
                | 0x180b..=0x180f
                | 0x200b..=0x200f
                | 0x2028..=0x202e
                | 0x2060..=0x206f
                | 0x2800
                | 0x3164
                | 0xfe00..=0xfe0e
                | 0xfeff
                | 0xffa0
                | 0xfff0..=0xfffb
                | 0x1bca0..=0x1bca3
                | 0x1d173..=0x1d17a
                | 0xe0000..=0xe0fff
        )
}

/// 見えない文字を `\u{202e}` の形にする。`keep` は、そのまま残す文字。
pub(crate) fn visible(text: &str, keep: &[char]) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match is_hidden(c) && !keep.contains(&c) {
            true => out.extend(c.escape_unicode()),
            false => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_are_written_out() {
        assert_eq!(
            visible("a\u{202e}b\tc\u{1b}", &['\t']),
            "a\\u{202e}b\tc\\u{1b}"
        );
        assert_eq!(visible("日本\t", &[]), "日本\\u{9}");
        // 絵文字の見た目を決める字は、そのまま。
        assert_eq!(visible("⚠\u{fe0f}", &[]), "⚠\u{fe0f}");
    }
}
