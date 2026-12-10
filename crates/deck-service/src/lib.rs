//! HTTP API の本体。書き込むのはこの crate だけで、deck-store・deck-sources・deck-agent を束ねる実行の窓口になる。
//!
//! 移植中の骨格。実装はモジュール単位で移していく。

/// 骨格がビルドできることの確認用。
pub fn placeholder() -> &'static str {
    "deck-service"
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_returns_crate_name() {
        assert_eq!(super::placeholder(), "deck-service");
    }
}
