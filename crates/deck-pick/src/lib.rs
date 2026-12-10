//! 画面の要素を選んで修正の指示を出す部品。host 要素の shadow DOM に描く。
//!
//! 移植中の骨格。実装はモジュール単位で移していく。

/// 骨格がビルドできることの確認用。
pub fn placeholder() -> &'static str {
    "deck-pick"
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_returns_crate_name() {
        assert_eq!(super::placeholder(), "deck-pick");
    }
}
