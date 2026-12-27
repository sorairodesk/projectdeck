//! 最後に受けた状態をブラウザに残す。
//!
//! 開き直したとき、つながる前（つながらないとき）にも前回の状態を出す。
//!
//! 状態を型から書き出さない。型ごとの書き出し（Serialize）が、最初に読む WASM を大きくするためである
//! （#746、docs/wasm-size.md）。代わりに、サービスから届いた文字列をそのまま残す。
//!
//! - [`STORAGE_KEY`]：最後に取った全体の応答。
//! - [`EVENTS_KEY`]：そのあとに当てた出来事。読み戻すときに、同じ当て方（[`deck::apply`]）で当て直す。
//!
//! 前の版は [`STORAGE_KEY`] だけを読み書きする。中身の形は同じなので、どちらの版が書いたものも読める。
//! 前の版が書いたあとに残った出来事は、頭の行が合わないので使わない。

use deck_api::{DeckEvent, Rev, StateSnapshot, Timestamp};

use crate::deck::{self, Applied};
use crate::draft_store::{self, Store, units};

/// 全体の応答の保存先（localStorage）の名前。形を変えたら番号を上げて、古いものを読まないようにする。
pub const STORAGE_KEY: &str = "deck-web.snapshot.v1";

/// 出来事の列の保存先の名前。1行目は頭の行（[`Stash::events_text`]）で、2行目から1行に1件。
pub const EVENTS_KEY: &str = "deck-web.snapshot-events.v1";

/// 保存する大きさの上限（文字数。2つの保存先の合計）。localStorage はおおむね5MB（UTF-16）までなので、
/// 余裕を残す。
pub const MAX_CHARS: usize = 2_000_000;

/// 状態を書けなかったときに、下書きから空けるゆとり（UTF-16 の単位の数）。
const SLACK_UNITS: usize = 64 * 1024;

/// ブラウザに残すもの。届いた文字列のまま持つ。
#[derive(Debug, Default)]
pub struct Stash {
    /// 最後に取った全体の応答と、その版。
    base: String,
    base_rev: Rev,
    /// そのあとに当てた出来事。1件ごとに、前に改行を付けて並べる。
    events: String,
    /// 上限（[`MAX_CHARS`]）を超えた。次に全体を取るまで何も残せないので、文字列は手放してある。
    too_big: bool,
}

impl Stash {
    /// 全体を取った。それまでの出来事は、応答に入っているので捨てる。
    pub fn restart(&mut self, base: String, rev: Rev) {
        self.base = base;
        self.base_rev = rev;
        self.events.clear();
        self.too_big = false;
        self.check_size();
    }

    /// 出来事を1件当てた（[`changes_state`] のものだけを渡す）。
    pub fn push(&mut self, event: &str) {
        if self.too_big {
            return;
        }
        self.events.push('\n');
        self.events.push_str(event);
        self.check_size();
    }

    /// 上限を超えたら手放す。全体を取り直せない間に、使えない文字列が伸び続けないようにする。
    fn check_size(&mut self) {
        if self.base.len() + self.events.len() > MAX_CHARS {
            self.base = String::new();
            self.events = String::new();
            self.too_big = true;
        }
    }

    /// 保存する出来事の列。頭の行は「全体の応答の版、その長さ、今の版、今の時刻（UNIX 時刻の秒）」。
    /// 前の2つで、どの応答に続く列かを見分ける。後の2つは、残していない出来事で進んだ分である。
    fn events_text(&self, rev: Rev, at: Timestamp) -> String {
        format!(
            "{} {} {} {}{}",
            self.base_rev.0,
            self.base.len(),
            rev.0,
            at.unix_secs(),
            self.events
        )
    }

    /// 保存する。`rev` と `at` は、今の状態の版と時刻。
    ///
    /// 書けないとき（容量切れ）は、まず下書きを古いものから空けて書き直し、それでも書けなければ前の状態を
    /// 消してから書き直す（下書きのせいで前の状態を失わない）。大きすぎるときと、それでも書けないときは、
    /// 古いものを残さず消す。
    pub fn save(&self, store: &impl Store, rev: Rev, at: Timestamp, now_ms: f64) {
        let events = self.events_text(rev, at);
        if self.too_big || self.base.len() + events.len() > MAX_CHARS {
            return clear(store);
        }
        // `write` は途中で列を消すことがあるので、先に測る。
        let old = stored_units(store);
        let write = || {
            // ほかのタブや前の版が書き換えているかもしれないので、置いてあるものと比べる。
            if store.get(STORAGE_KEY).as_deref() != Some(&self.base) {
                store.remove(EVENTS_KEY);
                if !store.set(STORAGE_KEY, &self.base) {
                    return false;
                }
            }
            store.set(EVENTS_KEY, &events)
        };
        if write() {
            return;
        }
        // 前の状態より大きくなった分に、ゆとりを足して空ける。
        let new = [(STORAGE_KEY, &self.base), (EVENTS_KEY, &events)]
            .map(|(key, text)| units(key) + units(text));
        let need = (new[0] + new[1]).saturating_sub(old) + SLACK_UNITS;
        if draft_store::evict(store, now_ms, None, need) && write() {
            return;
        }
        clear(store);
        if !write() {
            clear(store);
        }
    }
}

/// 残してあるものの大きさ（名前も入れた、UTF-16 の単位の数）。
pub fn stored_units(store: &impl Store) -> usize {
    [STORAGE_KEY, EVENTS_KEY]
        .into_iter()
        .filter_map(|key| Some(units(key) + units(&store.get(key)?)))
        .sum()
}

/// 残してあるものを消す。
pub fn clear(store: &impl Store) {
    store.remove(STORAGE_KEY);
    store.remove(EVENTS_KEY);
}

/// 残しておく出来事か。版と時刻しか進めないもの（[`deck::apply`]）は、本文が大きいので残さない。
/// 種類が増えたときに忘れても、余分に残すだけで済むよう、残さないほうを並べる。
pub fn changes_state(event: &DeckEvent) -> bool {
    !matches!(
        event,
        DeckEvent::MessageAppended(_)
            | DeckEvent::MessageDelta(_)
            | DeckEvent::TurnFinished(_)
            | DeckEvent::TimelineAppended(_)
            | DeckEvent::ReportPosted(_)
            | DeckEvent::ThreadCreated(_)
            | DeckEvent::ThreadPostAdded(_)
            | DeckEvent::ThreadPostDraftUpdated(_)
            | DeckEvent::ThreadSessionStarted(_)
    )
}

/// 前回保存した状態。読めないもの（形が変わったなど）と、全体が無いのに残った列は消して、無いものとして扱う。
pub fn load(store: &impl Store) -> Option<StateSnapshot> {
    let base = store.get(STORAGE_KEY).unwrap_or_default();
    let Ok(mut snapshot) = serde_json::from_str(&base) else {
        clear(store);
        return None;
    };
    if let Some(events) = store.get(EVENTS_KEY) {
        replay(&mut snapshot, base.len(), &events);
    }
    Some(snapshot)
}

/// 残した出来事を当て直す。この応答に続く列でなければ、何もしない。
/// 読めない出来事があれば、そこから先は捨てて、前の分だけを使う。
fn replay(snapshot: &mut StateSnapshot, base_len: usize, events: &str) -> Option<()> {
    let mut lines = events.split('\n');
    let mut head = lines.next()?.split(' ').map(|n| n.parse::<i64>().ok());
    let mut number = || head.next().flatten();
    if number()? != snapshot.rev.0 || number()? != base_len as i64 {
        return None;
    }
    let rev = Rev(number()?);
    let at = Timestamp::from_unix_secs(number()?)?;
    for line in lines {
        if deck::apply(snapshot, deck::parse_event(line)?) != Applied::Changed {
            return None;
        }
    }
    snapshot.rev = rev;
    snapshot.generated_at = at;
    Some(())
}

#[cfg(test)]
mod tests;
