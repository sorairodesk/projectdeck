//! 最後に受けた状態をブラウザに残すための、純粋な変換。
//!
//! 開き直したとき、つながる前（つながらないとき）にも前回の状態を出す（#238 の3）。
//! 保存と読み出しそのものは `browser` が行う。ここは文字列との行き来と、大きさの上限だけを持つ。

use deck_api::StateSnapshot;

/// 保存先（localStorage）の名前。形を変えたら番号を上げて、古いものを読まないようにする。
pub const STORAGE_KEY: &str = "deck-web.snapshot.v1";

/// 保存する大きさの上限（文字数）。localStorage はおおむね5MB（UTF-16）までなので、余裕を残す。
pub const MAX_CHARS: usize = 2_000_000;

/// 保存する文字列。上限を超えるときは `None`（保存しない）。
pub fn encode(snapshot: &StateSnapshot) -> Option<String> {
    let text = serde_json::to_string(snapshot).ok()?;
    (text.len() <= MAX_CHARS).then_some(text)
}

/// 保存した文字列から戻す。形が変わって読めないときは `None`。
pub fn decode(text: &str) -> Option<StateSnapshot> {
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> StateSnapshot {
        serde_json::from_value(serde_json::json!({
            "rev": 42,
            "generated_at": "2026-12-07T03:00:00Z",
            "projects": [],
            "works": [],
            "sessions": [],
            "bindings": [],
            "attention": [],
            "sources": []
        }))
        .expect("最小のスナップショット")
    }

    #[test]
    fn round_trips() {
        let original = snapshot();
        let text = encode(&original).expect("小さいので保存できる");
        assert_eq!(decode(&text), Some(original));
    }

    #[test]
    fn unreadable_text_is_ignored() {
        assert_eq!(decode(""), None);
        assert_eq!(decode("{\"rev\":1}"), None);
        assert_eq!(decode("not json"), None);
    }
}
