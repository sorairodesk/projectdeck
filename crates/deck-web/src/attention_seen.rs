//! 判断待ちを「見た」と知らせるか（#237・#254）の、純粋な決め事。
//!
//! 見たと数えるのは、利用者が1件を開いて、その中身が画面に出たときだけ。
//!
//! - 一覧に並んだだけ、裏のタブにあるだけ、中身が画面の外にあるだけ（狭い画面では一覧の下に出る）では数えない。
//! - 画面が自分で選んだもの（判断待ちの画面を開いたときの先頭の1件）は、利用者がそのあと何か操作するまで
//!   数えない。開いたままの画面に届いた判断待ちが、誰も見ていないのに「見た」にならないようにする。
//! - 開いてから [`DWELL_MS`] の間とどまったものだけを数える。矢印を押しっぱなしにして通り過ぎただけの
//!   判断待ちは、読んでいない。
//! - 1回開いたら1回だけ。同じ判断待ちを開き直しても、[`RESEND_MS`] の間は送らない（覚えはページを
//!   読み込み直すまで。サービスは最初に見た時刻を変えないので、送り直しても害はない）。
//!
//! 送れなくても画面には出さず、次に開いたときにまた送る。

use std::collections::HashMap;

use deck_api::AttentionId;

/// 同じ判断待ちを開き直しても、送らない間（ミリ秒）。過ぎてから開き直せば、最後に見た時刻を進めるために送る。
pub const RESEND_MS: i64 = 10 * 60 * 1_000;

/// 開いてから見たと数えるまでの間（ミリ秒）。
pub const DWELL_MS: i64 = 500;

/// 開いたが、まだ見たと数えていない判断待ち。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opening {
    id: AttentionId,
    /// 利用者が選んだか、開いたあとに操作したか。
    by_hand: bool,
    /// 開いた時刻（ミリ秒）。
    at: i64,
}

/// 最近送った判断待ちと、その時刻（ミリ秒）。[`RESEND_MS`] を過ぎたら捨てる。
#[derive(Debug, Default)]
pub struct SeenSent(HashMap<AttentionId, i64>);

impl SeenSent {
    /// 送ってよければ覚えて `true`。
    fn claim(&mut self, id: &AttentionId, now: i64) -> bool {
        self.0.retain(|_, at| now - *at < RESEND_MS);
        if self.0.contains_key(id) {
            return false;
        }
        self.0.insert(id.clone(), now);
        true
    }

    /// 送れなかった。次に開いたときにまた送る。
    pub fn failed(&mut self, id: &AttentionId) {
        self.0.remove(id);
    }
}

/// 開いている1件。判断待ちの画面と右の欄が1つずつ持ち、送った覚え（[`SeenSent`]）は分け合う。
#[derive(Debug, Default)]
pub struct SeenGate {
    opening: Option<Opening>,
}

impl SeenGate {
    /// 右に出す1件が替わった。`by_hand` は利用者が選んだもの（画面が自分で選んだものは `false`）。
    pub fn open(&mut self, id: Option<AttentionId>, by_hand: bool, now: i64) {
        self.opening = id.map(|id| Opening {
            id,
            by_hand,
            at: now,
        });
    }

    /// まだ数えていない1件があるか。なければ、画面の様子を調べなくてよい。
    pub fn waiting(&self) -> bool {
        self.opening.is_some()
    }

    /// 利用者がこの画面で何か操作した。
    pub fn touched(&mut self) {
        if let Some(opening) = &mut self.opening {
            opening.by_hand = true;
        }
    }

    /// 見たと知らせる判断待ち。`visible` はタブが前にあるか、`on_screen` は中身が画面の中に出ているか。
    /// 返したら（送りすぎないために送らないと決めたときも）、開き直すまで二度と返さない。
    pub fn take(
        &mut self,
        sent: &mut SeenSent,
        visible: bool,
        on_screen: bool,
        now: i64,
    ) -> Option<AttentionId> {
        if !visible || !on_screen {
            return None;
        }
        let id = self
            .opening
            .take_if(|opening| opening.by_hand && now - opening.at >= DWELL_MS)?
            .id;
        sent.claim(&id, now).then_some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    /// 開いてから、数えるのに十分たった時刻。
    const READ: i64 = NOW + DWELL_MS;

    fn id(name: &str) -> AttentionId {
        AttentionId(name.into())
    }

    fn opened(name: &str) -> SeenGate {
        let mut gate = SeenGate::default();
        gate.open(Some(id(name)), true, NOW);
        gate
    }

    #[test]
    fn opening_one_sends_once() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, true, true, READ), Some(id("a")));
        assert!(!gate.waiting());
        assert_eq!(gate.take(&mut sent, true, true, READ + RESEND_MS * 2), None);
    }

    #[test]
    fn a_list_without_an_opened_one_sends_nothing() {
        let mut sent = SeenSent::default();
        let mut gate = SeenGate::default();
        assert!(!gate.waiting());
        gate.touched();
        assert_eq!(gate.take(&mut sent, true, true, READ), None);
    }

    #[test]
    fn a_hidden_tab_waits_until_it_is_shown() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, false, true, READ), None);
        assert!(gate.waiting());
        assert_eq!(gate.take(&mut sent, true, true, READ + 60), Some(id("a")));
    }

    #[test]
    fn content_outside_the_screen_waits_until_it_is_scrolled_in() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, true, false, READ), None);
        assert_eq!(gate.take(&mut sent, true, true, READ + 5), Some(id("a")));
    }

    #[test]
    fn one_chosen_by_the_page_waits_for_the_person() {
        let mut sent = SeenSent::default();
        let mut gate = SeenGate::default();
        gate.open(Some(id("a")), false, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ), None);
        gate.touched();
        assert_eq!(gate.take(&mut sent, true, true, READ + 1), Some(id("a")));
    }

    #[test]
    fn touching_before_the_page_chooses_does_not_count() {
        let mut sent = SeenSent::default();
        let mut gate = SeenGate::default();
        gate.touched();
        gate.open(Some(id("a")), false, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ), None);
    }

    #[test]
    fn reopening_soon_does_not_send_again() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, true, true, READ), Some(id("a")));
        gate.open(Some(id("b")), true, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ + 1), Some(id("b")));
        gate.open(Some(id("a")), true, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ + RESEND_MS - 1), None);
        // 送らないと決めた1回は使い切る。開いたままで時間が過ぎても、あとから送らない。
        assert_eq!(gate.take(&mut sent, true, true, READ + RESEND_MS * 3), None);
        gate.open(Some(id("a")), true, NOW);
        assert_eq!(
            gate.take(&mut sent, true, true, READ + RESEND_MS * 3),
            Some(id("a"))
        );
    }

    #[test]
    fn a_failed_one_is_sent_on_the_next_opening() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, true, true, READ), Some(id("a")));
        sent.failed(&id("a"));
        assert_eq!(gate.take(&mut sent, true, true, READ + 1), None);
        gate.open(Some(id("a")), true, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ + 2), Some(id("a")));
    }

    #[test]
    fn closing_before_it_is_shown_sends_nothing() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        gate.open(None, false, NOW);
        assert_eq!(gate.take(&mut sent, true, true, READ), None);
    }

    #[test]
    fn the_page_and_the_side_column_share_what_was_sent() {
        let mut sent = SeenSent::default();
        let mut page = opened("a");
        let mut rail = opened("a");
        assert_eq!(page.take(&mut sent, true, true, READ), Some(id("a")));
        assert_eq!(rail.take(&mut sent, true, true, READ + 1), None);
        rail.open(Some(id("b")), true, NOW);
        assert_eq!(rail.take(&mut sent, true, true, READ + 2), Some(id("b")));
    }

    #[test]
    fn one_passed_by_is_not_seen() {
        let mut sent = SeenSent::default();
        let mut gate = opened("a");
        assert_eq!(gate.take(&mut sent, true, true, READ - 1), None);
        gate.open(Some(id("b")), true, READ - 1);
        assert_eq!(gate.take(&mut sent, true, true, READ), None);
        assert_eq!(
            gate.take(&mut sent, true, true, READ - 1 + DWELL_MS),
            Some(id("b"))
        );
    }
}
