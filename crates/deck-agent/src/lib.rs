//! コーディングエージェントのセッションを子プロセスとして起動・送信・中断する。呼ぶのは deck-service だけ。
//!
//! 移植中の骨格。実装はモジュール単位で移していく。

/// 骨格がビルドできることの確認用。
pub fn placeholder() -> &'static str {
    "deck-agent"
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_returns_crate_name() {
        assert_eq!(super::placeholder(), "deck-agent");
    }
}
