//! 企画のピン留め（#172）の決め事。ブラウザなしで試せる。
//!
//! ピン留めした企画は、一覧（Deck の企画のプレートと左の欄）で色相の順とは別に最上部へ置く。
//! ピンはこの端末の中（localStorage、[`STORAGE_KEY`]）にだけ持ち、サービスには送らない。
//! 保存の形は `{"v":1,"ids":["企画のID", …]}`（ピンした順、古いものが先）。

use serde::{Deserialize, Serialize};

/// 保存先（localStorage）の名前。
pub const STORAGE_KEY: &str = "deck-web.pinned-projects";

/// 覚えておくピンの数の上限。超えたら、古くピンしたものから捨てる。
pub const MAX_ENTRIES: usize = 100;

/// 覚えておく企画の ID の長さの上限（バイト）。これより長い ID はピンしない。
pub const MAX_ID_BYTES: usize = 200;

/// 保存の形の版。違う版は読まず、空として扱う。
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    #[serde(default)]
    ids: Vec<String>,
}

/// この端末でピン留めした企画。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pins {
    /// ピンした順（古いものが先）。重複はない。
    ids: Vec<String>,
}

impl Pins {
    /// 保存した文字列を読む。形が読めないもの、違う版のものは空にする。長すぎる ID と重複は除き、
    /// 上限を超えた分は古いものから捨てる。
    pub fn decode(raw: &str) -> Self {
        let Ok(stored) = serde_json::from_str::<Stored>(raw) else {
            return Self::default();
        };
        if stored.v != VERSION {
            return Self::default();
        }
        let mut pins = Self::default();
        for id in stored.ids {
            pins.pin(&id);
        }
        pins
    }

    /// 保存する文字列。空なら `None`（保存を消す）。
    pub fn encode(&self) -> Option<String> {
        if self.ids.is_empty() {
            return None;
        }
        serde_json::to_string(&Stored {
            v: VERSION,
            ids: self.ids.clone(),
        })
        .ok()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|pinned| pinned == id)
    }

    /// ピンする。新しくピンしたら `true`。長すぎる ID と、もうピンしてあるものは何もしない。
    pub fn pin(&mut self, id: &str) -> bool {
        if id.is_empty() || id.len() > MAX_ID_BYTES || self.contains(id) {
            return false;
        }
        self.ids.push(id.to_owned());
        if self.ids.len() > MAX_ENTRIES {
            let over = self.ids.len() - MAX_ENTRIES;
            self.ids.drain(..over);
        }
        true
    }

    /// ピンを外す。外したら `true`。
    pub fn unpin(&mut self, id: &str) -> bool {
        let before = self.ids.len();
        self.ids.retain(|pinned| pinned != id);
        self.ids.len() != before
    }

    /// `on` ならピンし、そうでなければ外す。変わったら `true`。
    pub fn set(&mut self, id: &str, on: bool) -> bool {
        if on { self.pin(id) } else { self.unpin(id) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 保存した文字列から読み戻せる() {
        let mut pins = Pins::default();
        assert!(pins.pin("b"));
        assert!(pins.pin("a"));
        assert!(!pins.pin("a"));
        let raw = pins.encode().unwrap();
        assert_eq!(raw, r#"{"v":1,"ids":["b","a"]}"#);
        assert_eq!(Pins::decode(&raw), pins);
    }

    #[test]
    fn 空なら保存を消す() {
        let mut pins = Pins::default();
        assert_eq!(pins.encode(), None);
        pins.pin("a");
        assert!(pins.unpin("a"));
        assert!(!pins.unpin("a"));
        assert_eq!(pins.encode(), None);
    }

    #[test]
    fn 読めないものと違う版は空にする() {
        assert_eq!(Pins::decode("not json"), Pins::default());
        assert_eq!(Pins::decode(r#"{"v":2,"ids":["a"]}"#), Pins::default());
        let read = Pins::decode(r#"{"v":1,"ids":["a","a",""]}"#);
        assert!(read.contains("a"));
        assert_eq!(read.encode().unwrap(), r#"{"v":1,"ids":["a"]}"#);
    }

    #[test]
    fn 長すぎる_id_はピンせず_上限を超えたら古いものから捨てる() {
        let mut pins = Pins::default();
        assert!(!pins.pin(&"x".repeat(MAX_ID_BYTES + 1)));
        for n in 0..=MAX_ENTRIES {
            pins.pin(&format!("p{n}"));
        }
        assert!(!pins.contains("p0"));
        assert!(pins.contains("p1"));
        assert!(pins.contains(&format!("p{MAX_ENTRIES}")));
    }

    #[test]
    fn set_はピンと外すを切り替える() {
        let mut pins = Pins::default();
        assert!(pins.set("a", true));
        assert!(!pins.set("a", true));
        assert!(pins.set("a", false));
        assert!(!pins.contains("a"));
    }
}
