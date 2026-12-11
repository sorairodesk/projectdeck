//! 書きかけの文（下書き）をブラウザに残すための、純粋な決め事。
//!
//! 会話ごと（セッション・dot・スレッド）の入力欄の文を localStorage に残し、戻ってきたら欄へ戻す。
//! 保存先そのもの（localStorage）は `browser` が [`Store`] として渡す。ここは、保存先の名前、
//! 文字列との行き来、大きさの上限、書くのを待つ間（debounce）の表（[`Pending`]）、古いものを
//! 捨てる決め方、送れたあとの下書きの扱い（[`after_send`]）を持つ。
//!
//! 残すのは文だけで、添える写真は残さない。localStorage は端末ごとなので、同じ会話を別の端末で
//! 開いても下書きは分かれる。iOS の Safari はしばらく開かないサイトの保存を消すことがあるので、
//! 長く残すためのものではない。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 保存先（localStorage）の名前の頭。後ろに会話の鍵（[`crate::composer::DraftKey::key`]、
/// `session:<id>` など）を付ける。会話の種類が名前に入るので、dot とセッションの ID が同じでも重ならない。
pub const PREFIX: &str = "deck-web.draft:";

/// 1つの下書きに残す文の上限（UTF-8 のバイト数）。超えたぶんは残さない（欄の文はそのまま）。
pub const MAX_BYTES: usize = 32 * 1024;

/// 残す下書きの数の上限。超えたら、最後に書いたのが古いものから捨てる。
pub const MAX_DRAFTS: usize = 50;

/// 残す下書き全部の大きさの上限（保存先の名前と保存する文字列の、UTF-16 の単位の数の合計。
/// localStorage はこの単位で数える）。超えたら、最後に書いたのが古いものから捨てる。
/// 状態の保存（`cache`）の場所を下書きが食わないようにする。
pub const MAX_TOTAL_UNITS: usize = 512 * 1024;

/// 最後に書いてからこれだけたった下書きは捨てる（30日、ミリ秒）。
pub const MAX_AGE_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// 打つたびには書かず、打つのが止まってからこれだけ待って書く（ミリ秒）。
pub const DEBOUNCE_MS: i32 = 300;

/// 会話の鍵から、保存先の名前を作る。
pub fn storage_key(draft_key: &str) -> String {
    format!("{PREFIX}{draft_key}")
}

/// 保存先の名前が下書きのものか。
pub fn is_storage_key(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// localStorage が数える大きさ（UTF-16 の単位の数）。
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// 保存する1つの下書き。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stored {
    /// 書きかけの文。
    text: String,
    /// 最後に書いた時刻（ミリ秒）。古いものから捨てるのに使う。
    at: f64,
    /// 長すぎたので、頭の部分（[`MAX_BYTES`] まで）だけを残したか。
    #[serde(default, skip_serializing_if = "is_false")]
    cut: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 欄へ戻す下書き。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub text: String,
    /// 長すぎたので、頭の部分だけを残していた。戻したときに知らせる。
    pub cut: bool,
}

/// 上限（[`MAX_BYTES`]）までの頭の部分。文字の途中では切らない。
pub fn cap(text: &str) -> &str {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let mut end = MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// 保存する文字列。空白だけの文は残さない（`None`：保存先から消す）。
pub fn encode(text: &str, now_ms: f64) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let kept = cap(text);
    let stored = Stored {
        text: kept.to_owned(),
        at: now_ms,
        cut: kept.len() < text.len(),
    };
    serde_json::to_string(&stored).ok()
}

/// 保存した文字列から、欄へ戻す下書き。読めないもの、古すぎるもの、空のものは `None`。
/// 時刻が先（時計を戻した端末など）のものは、書いたばかりとみなして戻す。
pub fn decode(raw: &str, now_ms: f64) -> Option<Restored> {
    let stored: Stored = serde_json::from_str(raw).ok()?;
    let fresh = !is_expired(stored.at, now_ms);
    (fresh && !stored.text.trim().is_empty()).then_some(Restored {
        text: stored.text,
        cut: stored.cut,
    })
}

/// 保存した文字列の、最後に書いた時刻。読めなければ `None`。
pub fn saved_at(raw: &str) -> Option<f64> {
    serde_json::from_str::<Stored>(raw)
        .ok()
        .map(|stored| stored.at)
        .filter(|at| at.is_finite())
}

fn is_expired(at: f64, now_ms: f64) -> bool {
    !at.is_finite() || now_ms - at > MAX_AGE_MS
}

/// 保存先に残っている下書き1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// 保存先の名前。
    pub name: String,
    /// 最後に書いた時刻。読めなければ `None`。
    pub at: Option<f64>,
    /// 大きさ（名前と保存した文字列の、UTF-16 の単位の数）。
    pub units: usize,
}

/// 捨てる下書きの保存先の名前。
///
/// 読めないもの、古すぎるものを捨て、残りが数の上限（[`MAX_DRAFTS`]）か大きさの上限
/// （[`MAX_TOTAL_UNITS`]）を超えるあいだ、または `free` の大きさが空くまで、最後に書いたのが
/// 古いものから捨てる。`keep`（いま書いた・書く下書きの名前と大きさ）は捨てず、その分を空けておく。
/// 時刻が先のものは、いま書いたものとみなす。
pub fn to_evict(
    entries: &[Entry],
    now_ms: f64,
    keep: Option<(&str, usize)>,
    free: usize,
) -> Vec<String> {
    let mut evict = Vec::new();
    let mut freed = 0;
    let mut live: Vec<(&str, f64, usize)> = Vec::new();
    for entry in entries {
        if keep.is_some_and(|(name, _)| name == entry.name) {
            continue;
        }
        match entry.at {
            Some(at) if !is_expired(at, now_ms) => {
                live.push((&entry.name, at.min(now_ms), entry.units))
            }
            _ => {
                evict.push(entry.name.clone());
                freed += entry.units;
            }
        }
    }
    // いま書いたものの分を空けておく。
    let (room, mut total) = match keep {
        Some((_, units)) => (MAX_DRAFTS.saturating_sub(1), units),
        None => (MAX_DRAFTS, 0),
    };
    total += live.iter().map(|(_, _, units)| units).sum::<usize>();
    // 古いものから並べる。
    live.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    let mut left = live.len();
    for (name, _, units) in live {
        if left <= room && total <= MAX_TOTAL_UNITS && freed >= free {
            break;
        }
        evict.push(name.to_owned());
        left -= 1;
        total -= units;
        freed += units;
    }
    evict
}

/// 下書きを置く保存先（localStorage）。試験では手元の表で置き換える。
pub trait Store {
    fn get(&self, name: &str) -> Option<String>;
    /// 書く。書けなかったら（容量切れ、使えないブラウザ）`false`。
    fn set(&self, name: &str, value: &str) -> bool;
    fn remove(&self, name: &str);
    /// 置いてあるものの名前（下書き以外も含む）。
    fn names(&self) -> Vec<String>;
}

/// 保存先に残っている下書き。
pub fn entries(store: &impl Store) -> Vec<Entry> {
    store
        .names()
        .into_iter()
        .filter(|name| is_storage_key(name))
        .map(|name| {
            let raw = store.get(&name);
            let at = raw.as_deref().and_then(saved_at);
            let units = units(&name) + raw.as_deref().map_or(0, units);
            Entry { name, at, units }
        })
        .collect()
}

/// 捨てる下書き（[`to_evict`]）を保存先から消す。何か消したら `true`。
pub fn evict(store: &impl Store, now_ms: f64, keep: Option<(&str, usize)>, free: usize) -> bool {
    let names = to_evict(&entries(store), now_ms, keep, free);
    for name in &names {
        store.remove(name);
    }
    !names.is_empty()
}

/// 1つの下書きを書く。空なら消す。書いたら、古いものと多すぎるもの（数と大きさの上限）を捨てる。
///
/// 書けないとき（容量切れ）は、ほかの下書きを古いものから、書く分だけ空けてもう一度書く。
/// それでも書けなければ、古い文を残さないよう消す（`false`）。
pub fn write(store: &impl Store, name: &str, text: &str, now_ms: f64) -> bool {
    let Some(raw) = encode(text, now_ms) else {
        store.remove(name);
        return true;
    };
    let size = units(name) + units(&raw);
    let keep = Some((name, size));
    let written = store.set(name, &raw) || {
        evict(store, now_ms, keep, size);
        store.set(name, &raw)
    };
    if !written {
        store.remove(name);
        return false;
    }
    evict(store, now_ms, keep, 0);
    true
}

/// 書くのを待っている下書き（保存先の名前 → 文）。打つのが止まってから、まとめて書く。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pending {
    texts: BTreeMap<String, String>,
}

impl Pending {
    /// 書くのを待つ。同じ名前で待っていたものは置き換える。
    pub fn insert(&mut self, name: String, text: String) {
        self.texts.insert(name, text);
    }

    pub fn is_empty(&self) -> bool {
        self.texts.is_empty()
    }

    /// 残した下書き。書くのを待っているものがあれば、そちらを返す。
    /// 読めないもの、古すぎるものは保存先から消して、無いものとして扱う。
    pub fn read(&self, store: &impl Store, name: &str, now_ms: f64) -> Option<Restored> {
        if let Some(text) = self.texts.get(name) {
            return (!text.trim().is_empty()).then(|| Restored {
                text: text.clone(),
                cut: false,
            });
        }
        let raw = store.get(name)?;
        let restored = decode(&raw, now_ms);
        if restored.is_none() {
            store.remove(name);
        }
        restored
    }

    /// 下書きを消す。書くのを待っているものも捨てる。
    pub fn forget(&mut self, store: &impl Store, name: &str) {
        self.texts.remove(name);
        store.remove(name);
    }

    /// 書くのを待っているものを、いますぐ全部書く。
    pub fn flush(&mut self, store: &impl Store, now_ms: f64) {
        for (name, text) in std::mem::take(&mut self.texts) {
            write(store, &name, &text, now_ms);
        }
    }
}

/// 送れたあと、その会話の下書きをどうするか（[`after_send`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterSend {
    /// 欄と残した下書きを空にする（送った文のまま残っていた）。
    Clear,
    /// 欄の文を、送っている間に書き足した部分だけにする。
    Keep(String),
    /// 欄はもう無いので、残した下書きだけを消す。
    Forget,
    /// そのままにする（書き換えた文は、送った文と分けられない）。
    Leave,
}

/// 送れたあと、その会話の下書きをどうするか。
///
/// `live` は、いま開いている、その会話の欄の文（送った欄でも、画面を移って戻ってきたあとの新しい
/// 欄でもよい）。欄が無ければ `stored`（残した下書き）を見る。
///
/// - 欄が送った文（長すぎて頭だけ戻したものを含む）のままなら空にする。戻ってきた欄に、送った文が下書きとして戻っていたときも空にする
///   （そのまま押すと、同じ文をもう一度送ってしまう）
/// - 送った文のあとに、改行をはさんで書き足していれば、書き足した部分だけを残す
/// - それ以外に書き換えていれば、そのままにする
/// - 欄が無く、残した下書きが送った文（長すぎて頭だけ残したものを含む）のままなら消す
pub fn after_send(live: Option<&str>, stored: Option<&str>, body: &str) -> AfterSend {
    match live {
        Some(now) if now == body || now == cap(body) => AfterSend::Clear,
        Some(now) => match now.strip_prefix(body) {
            Some(added) if !body.trim().is_empty() && added.starts_with(['\n', '\r']) => {
                let added = added.trim_start_matches(['\n', '\r']);
                if added.trim().is_empty() {
                    AfterSend::Clear
                } else {
                    AfterSend::Keep(added.to_owned())
                }
            }
            _ => AfterSend::Leave,
        },
        None => match stored {
            Some(stored) if stored == body || stored == cap(body) => AfterSend::Forget,
            _ => AfterSend::Leave,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::RefCell;

    const NOW: f64 = 1_800_000_000_000.0;

    /// 手元の保存先。`quota` を超える書き込みは断る（localStorage と同じく、名前と値の UTF-16 の単位で数える）。
    #[derive(Default)]
    struct Memory {
        items: RefCell<BTreeMap<String, String>>,
        quota: Option<usize>,
    }

    impl Memory {
        fn with_quota(quota: usize) -> Self {
            Self {
                quota: Some(quota),
                ..Self::default()
            }
        }

        fn used(&self) -> usize {
            self.items
                .borrow()
                .iter()
                .map(|(name, value)| units(name) + units(value))
                .sum()
        }

        fn put(&self, name: &str, value: &str) {
            self.items
                .borrow_mut()
                .insert(name.to_owned(), value.to_owned());
        }

        fn has(&self, name: &str) -> bool {
            self.items.borrow().contains_key(name)
        }
    }

    impl Store for Memory {
        fn get(&self, name: &str) -> Option<String> {
            self.items.borrow().get(name).cloned()
        }

        fn set(&self, name: &str, value: &str) -> bool {
            let old = self.get(name).map_or(0, |old| units(name) + units(&old));
            let fits = self
                .quota
                .is_none_or(|quota| self.used() - old + units(name) + units(value) <= quota);
            if fits {
                self.put(name, value);
            }
            fits
        }

        fn remove(&self, name: &str) {
            self.items.borrow_mut().remove(name);
        }

        fn names(&self) -> Vec<String> {
            self.items.borrow().keys().cloned().collect()
        }
    }

    fn text(restored: Option<Restored>) -> Option<String> {
        restored.map(|r| r.text)
    }

    #[test]
    fn names_include_the_kind_of_conversation() {
        assert_eq!(storage_key("session:a"), "deck-web.draft:session:a");
        assert_ne!(storage_key("session:a"), storage_key("dot:a"));
        assert!(is_storage_key(&storage_key("thread:a")));
        assert!(!is_storage_key("deck-web.snapshot.v1"));
        assert!(!is_storage_key("deck-web.data-mode"));
    }

    #[test]
    fn round_trips_text() {
        let raw = encode("書きかけ\n2行目", NOW).expect("残す");
        assert_eq!(
            decode(&raw, NOW + 1000.0),
            Some(Restored {
                text: "書きかけ\n2行目".into(),
                cut: false
            })
        );
        assert_eq!(saved_at(&raw), Some(NOW));
        // 切っていないものは印を書かない（前の形の保存とも同じ）。
        assert!(!raw.contains("cut"));
    }

    #[test]
    fn blank_text_is_not_kept() {
        assert_eq!(encode("", NOW), None);
        assert_eq!(encode(" \n\t", NOW), None);
    }

    #[test]
    fn unreadable_or_old_drafts_are_not_restored() {
        assert_eq!(decode("", NOW), None);
        assert_eq!(decode("not json", NOW), None);
        assert_eq!(decode("{\"text\":\"a\"}", NOW), None);
        assert_eq!(saved_at("not json"), None);
        let raw = encode("古い", NOW).unwrap();
        assert_eq!(
            text(decode(&raw, NOW + MAX_AGE_MS - 1.0)).as_deref(),
            Some("古い")
        );
        assert_eq!(decode(&raw, NOW + MAX_AGE_MS + 1.0), None);
    }

    #[test]
    fn a_draft_from_the_future_is_restored() {
        let raw = encode("先の時刻", NOW + MAX_AGE_MS * 3.0).unwrap();
        assert_eq!(text(decode(&raw, NOW)).as_deref(), Some("先の時刻"));
    }

    #[test]
    fn caps_long_text_without_splitting_a_character() {
        let short = "あ".repeat(10);
        assert_eq!(cap(&short), short);
        // 「あ」は3バイトなので、上限ちょうどでは切れない。
        let long = "あ".repeat(MAX_BYTES);
        let capped = cap(&long);
        assert!(capped.len() <= MAX_BYTES);
        assert!(capped.len() > MAX_BYTES - 3);
        assert!(capped.chars().all(|c| c == 'あ'));
        let raw = encode(&long, NOW).unwrap();
        let restored = decode(&raw, NOW).unwrap();
        assert_eq!(restored.text.len(), capped.len());
        assert!(restored.cut);
    }

    #[test]
    fn text_of_exactly_the_limit_is_kept_whole() {
        let exact = "a".repeat(MAX_BYTES);
        assert_eq!(cap(&exact), exact);
        let restored = decode(&encode(&exact, NOW).unwrap(), NOW).unwrap();
        assert_eq!(restored.text, exact);
        assert!(!restored.cut);
        let over = "a".repeat(MAX_BYTES + 1);
        let restored = decode(&encode(&over, NOW).unwrap(), NOW).unwrap();
        assert_eq!(restored.text, exact);
        assert!(restored.cut);
    }

    #[test]
    fn counts_size_as_localstorage_does() {
        assert_eq!(units("abc"), 3);
        assert_eq!(units("あい"), 2);
        // 絵文字は UTF-16 で2つ分。
        assert_eq!(units("😀"), 2);
    }

    fn entry(name: &str, at: Option<f64>) -> Entry {
        Entry {
            name: name.to_owned(),
            at,
            units: 10,
        }
    }

    fn sorted(mut names: Vec<String>) -> Vec<String> {
        names.sort();
        names
    }

    #[test]
    fn evicts_unreadable_and_old_drafts() {
        let entries = [
            entry("a", Some(NOW)),
            entry("broken", None),
            entry("old", Some(NOW - MAX_AGE_MS - 1.0)),
        ];
        assert_eq!(
            sorted(to_evict(&entries, NOW, Some(("a", 10)), 0)),
            ["broken", "old"]
        );
    }

    #[test]
    fn keeps_at_most_the_newest_drafts() {
        let mut entries: Vec<_> = (0..MAX_DRAFTS + 3)
            .map(|i| entry(&format!("d{i:02}"), Some(NOW - 1000.0 * i as f64)))
            .collect();
        // いま書いたもの。一番古い時刻でも捨てない。
        entries.push(entry("now", Some(NOW - MAX_AGE_MS / 2.0)));
        let evicted = sorted(to_evict(&entries, NOW, Some(("now", 10)), 0));
        // 残すのは、いま書いたものと、新しいほうから MAX_DRAFTS - 1 個。
        let expected: Vec<String> = (MAX_DRAFTS - 1..MAX_DRAFTS + 3)
            .map(|i| format!("d{i:02}"))
            .collect();
        assert_eq!(evicted, expected);
    }

    #[test]
    fn makes_room_for_a_draft_not_yet_written() {
        // 書く前（書けなかったとき）は、`keep` はまだ一覧に無い。それでも1つ分を空ける。
        let entries: Vec<_> = (0..MAX_DRAFTS)
            .map(|i| entry(&format!("d{i:02}"), Some(NOW - 1000.0 * i as f64)))
            .collect();
        let evicted = to_evict(&entries, NOW, Some(("new", 10)), 0);
        assert_eq!(evicted, [format!("d{:02}", MAX_DRAFTS - 1)]);
    }

    #[test]
    fn evicts_nothing_under_the_limit() {
        let entries: Vec<_> = (0..MAX_DRAFTS)
            .map(|i| entry(&format!("d{i}"), Some(NOW)))
            .collect();
        assert!(to_evict(&entries, NOW, Some(("d0", 10)), 0).is_empty());
    }

    #[test]
    fn keeps_the_total_size_under_the_limit() {
        let big = |name: &str, at: f64| Entry {
            name: name.to_owned(),
            at: Some(at),
            units: MAX_TOTAL_UNITS / 4,
        };
        let entries = [
            big("old", NOW - 3000.0),
            big("mid", NOW - 2000.0),
            big("new", NOW - 1000.0),
        ];
        // 3つと、いま書く 1/4 で上限ちょうど。
        assert!(to_evict(&entries, NOW, Some(("now", MAX_TOTAL_UNITS / 4)), 0).is_empty());
        // 1つ分大きければ、一番古いものを捨てる。
        assert_eq!(
            to_evict(&entries, NOW, Some(("now", MAX_TOTAL_UNITS / 4 + 1)), 0),
            ["old"]
        );
    }

    #[test]
    fn frees_the_asked_size_from_the_oldest() {
        let entries = [
            entry("a", Some(NOW - 3000.0)),
            entry("b", Some(NOW - 2000.0)),
            entry("c", Some(NOW - 1000.0)),
        ];
        assert_eq!(to_evict(&entries, NOW, None, 15), ["a", "b"]);
        assert!(to_evict(&entries, NOW, None, 0).is_empty());
    }

    #[test]
    fn a_draft_from_the_future_counts_as_newest() {
        let entries = [
            entry("future", Some(NOW + MAX_AGE_MS * 2.0)),
            entry("older", Some(NOW - 1000.0)),
            entry("newer", Some(NOW - 10.0)),
        ];
        // 先の時刻は「いま」とみなすので、古いものから空けると最後になる。
        assert_eq!(to_evict(&entries, NOW, None, 20), ["older", "newer"]);
    }

    #[test]
    fn a_pending_draft_is_read_before_the_stored_one() {
        let store = Memory::default();
        write(&store, "deck-web.draft:x", "保存した文", NOW);
        let mut pending = Pending::default();
        assert_eq!(
            text(pending.read(&store, "deck-web.draft:x", NOW)).as_deref(),
            Some("保存した文")
        );
        pending.insert("deck-web.draft:x".into(), "待っている文".into());
        assert_eq!(
            text(pending.read(&store, "deck-web.draft:x", NOW)).as_deref(),
            Some("待っている文")
        );
        // 空にして待っているあいだは、保存した文も戻さない。
        pending.insert("deck-web.draft:x".into(), String::new());
        assert_eq!(pending.read(&store, "deck-web.draft:x", NOW), None);
    }

    #[test]
    fn a_forgotten_draft_is_not_written_back_by_a_flush() {
        let store = Memory::default();
        let mut pending = Pending::default();
        pending.insert("deck-web.draft:x".into(), "送る文".into());
        pending.forget(&store, "deck-web.draft:x");
        pending.flush(&store, NOW);
        assert!(!store.has("deck-web.draft:x"));
        assert!(pending.is_empty());
    }

    #[test]
    fn a_flush_writes_and_removes() {
        let store = Memory::default();
        let mut pending = Pending::default();
        pending.insert("deck-web.draft:a".into(), "残す".into());
        pending.flush(&store, NOW);
        assert_eq!(
            text(pending.read(&store, "deck-web.draft:a", NOW)).as_deref(),
            Some("残す")
        );
        pending.insert("deck-web.draft:a".into(), "  ".into());
        pending.flush(&store, NOW);
        assert!(!store.has("deck-web.draft:a"));
    }

    #[test]
    fn unreadable_drafts_are_removed_when_read() {
        let store = Memory::default();
        store.put("deck-web.draft:x", "not json");
        assert_eq!(
            Pending::default().read(&store, "deck-web.draft:x", NOW),
            None
        );
        assert!(!store.has("deck-web.draft:x"));
    }

    #[test]
    fn a_full_store_evicts_older_drafts_and_writes_again() {
        let one = encode(&"a".repeat(100), NOW).unwrap();
        let size = units("deck-web.draft:old") + units(&one);
        // 状態の保存がほとんどを使い、下書き2つ分しか空いていない。
        let store = Memory::with_quota(10_000 + size * 2);
        store.put(
            "deck-web.snapshot.v1",
            &"s".repeat(10_000 - units("deck-web.snapshot.v1")),
        );
        assert!(write(
            &store,
            "deck-web.draft:old",
            &"a".repeat(100),
            NOW - 2000.0
        ));
        assert!(write(
            &store,
            "deck-web.draft:mid",
            &"b".repeat(100),
            NOW - 1000.0
        ));
        assert!(write(&store, "deck-web.draft:new", &"c".repeat(100), NOW));
        // 一番古い下書きを捨てて書いた。状態の保存には触らない。
        assert!(!store.has("deck-web.draft:old"));
        assert!(store.has("deck-web.draft:mid"));
        assert!(store.has("deck-web.draft:new"));
        assert!(store.has("deck-web.snapshot.v1"));
    }

    #[test]
    fn a_draft_that_cannot_be_written_leaves_no_old_text() {
        let store = Memory::with_quota(200);
        assert!(write(&store, "deck-web.draft:x", "短い", NOW));
        assert!(!write(&store, "deck-web.draft:x", &"長い".repeat(500), NOW));
        assert!(!store.has("deck-web.draft:x"));
    }

    #[test]
    fn evicting_for_room_spares_other_items() {
        let store = Memory::default();
        store.put("deck-web.snapshot.v1", "{}");
        write(&store, "deck-web.draft:a", "a", NOW - 1000.0);
        write(&store, "deck-web.draft:b", "b", NOW);
        assert!(evict(&store, NOW, None, 1));
        assert!(!store.has("deck-web.draft:a"));
        assert!(store.has("deck-web.draft:b"));
        assert!(store.has("deck-web.snapshot.v1"));
        assert!(!evict(&store, NOW, None, 0));
    }

    #[test]
    fn after_sending_clears_a_field_that_still_holds_the_sent_text() {
        assert_eq!(after_send(Some("A"), None, "A"), AfterSend::Clear);
        // 戻ってきた欄に、送った文が下書きとして戻っていた（長すぎて頭だけのときも）。
        let long = "a".repeat(MAX_BYTES + 10);
        assert_eq!(after_send(Some(cap(&long)), None, &long), AfterSend::Clear);
    }

    #[test]
    fn after_sending_keeps_what_was_added_on_new_lines() {
        assert_eq!(
            after_send(Some("A\n\n続き"), None, "A"),
            AfterSend::Keep("続き".into())
        );
        assert_eq!(after_send(Some("A\n\n"), None, "A"), AfterSend::Clear);
    }

    #[test]
    fn after_sending_leaves_edited_text() {
        // 同じ行に書き足した（「ok」→「okay」）、書き換えた、消した文は分けられない。
        assert_eq!(after_send(Some("okay"), None, "ok"), AfterSend::Leave);
        assert_eq!(after_send(Some("A ほか"), None, "A"), AfterSend::Leave);
        assert_eq!(after_send(Some("B"), None, "A"), AfterSend::Leave);
        assert_eq!(after_send(Some(""), None, "A"), AfterSend::Leave);
        // 写真だけを送った（文は空）ときは、書いた文に触らない。
        assert_eq!(after_send(Some("\n書いた"), None, ""), AfterSend::Leave);
    }

    #[test]
    fn after_sending_without_a_field_forgets_an_unchanged_draft() {
        assert_eq!(after_send(None, Some("A"), "A"), AfterSend::Forget);
        let long = "a".repeat(MAX_BYTES + 10);
        assert_eq!(after_send(None, Some(cap(&long)), &long), AfterSend::Forget);
        assert_eq!(after_send(None, Some("A\n続き"), "A"), AfterSend::Leave);
        assert_eq!(after_send(None, None, "A"), AfterSend::Leave);
    }
}
