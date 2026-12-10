//! egui の Web 閲覧窓口。サービスの API を呼ぶだけで、依存してよい workspace の crate は deck-api だけ。
//!
//! 移植中の骨格。実装はモジュール単位で移していく。

/// 骨格がビルドできることの確認用。
pub fn placeholder() -> &'static str {
    "deck-ui"
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_returns_crate_name() {
        assert_eq!(super::placeholder(), "deck-ui");
    }
}
