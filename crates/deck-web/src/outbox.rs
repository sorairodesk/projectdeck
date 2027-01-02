//! 送る欄で押した文を、押した順に1つずつサービスへ送るための待ち行列。
//!
//! 送っている途中でも、次の文を書いて押せる。並行して送ると届く順が入れ替わることがあるので、
//! 前の文の結果を待ってから次を送る。鍵（`idempotency_key`）は押したときに決め、送り直しでも
//! 同じ鍵を使うので、結果が分からないまま送り直してもサービスは二重に受け取らない。
//!
//! サービスに届かない（[`ClientError::Offline`]）ときは「つながるのを待っている」に入れ、つながったら
//! 押した順に同じ鍵で送り直す（#219）。つながったあとに断られたものは失敗として欄に残し、理由を出す。
//! 待っている文は手元（ページ）にだけ置き、端末には保存しない。ページを閉じると消える。

pub mod marked;

use std::collections::VecDeque;

use deck_api::{AttachmentId, IdempotencyKey, QueuedMessage, QueuedMessageId};

use crate::base::ClientError;

/// まだサービスが受け取っていない文1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub text: String,
    /// 添える画像（上げ済みのもの）。
    pub attachments: Vec<AttachmentId>,
    pub key: IdempotencyKey,
    /// 溜めたレビューのコメントをまとめた文。取りやめても送る欄には書き戻さない（コメントは
    /// レビューの一覧に残っていて、そこから送り直せるので、書き戻すと二重に送れてしまう）。
    pub review: bool,
    /// 「今すぐ伝える」で押した文（#487）。送り直すときも、同じ鍵と同じ頼み方で送る。
    pub interrupt: bool,
}

/// 出来事のたびに取り直す一覧（順番待ち・進捗・動きのマップなど）で、どの応答を画面に当てるかを決める番号。
///
/// 当てた応答より後に頼んだものは、さらに後の要求が出ていても当てる。最後の要求の応答だけを使うと、
/// 出来事が応答より短い間隔で続くあいだは一度も当たらず、渡した発言が欄に残る。
#[derive(Debug, Clone, Copy, Default)]
pub struct Fetches {
    asked: u64,
    applied: u64,
}

impl Fetches {
    /// 要求を出すときに呼び、返った番号を [`Fetches::accept`] に渡す。
    pub fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    /// 次に出す要求の番号。今より後に頼んだ応答かを見分けるのに使う。
    pub fn upcoming(&self) -> u64 {
        self.asked + 1
    }

    /// 応答を当ててよいか。当てた応答より古い要求のものは当てない。
    pub fn accept(&mut self, ticket: u64) -> bool {
        let newer = ticket > self.applied;
        if newer {
            self.applied = ticket;
        }
        newer
    }

    /// 持ち主が替わったときに呼ぶ。それまでの要求の応答は当てない。
    pub fn forget(&mut self) {
        self.applied = self.asked;
    }
}

/// 続けて届く変化を、間を空けてまとめる。最初の変化はすぐ知らせ、続く変化は間ごとに1回にする。
/// 最後の変化は取りこぼさない。間を計るのは使う側（`view/load.rs` の `paced`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Pace {
    waiting: bool,
    changed: bool,
}

impl Pace {
    /// 変わったときに呼ぶ。今知らせるなら真（使う側は、知らせてから間を計り始める）。
    pub fn change(&mut self) -> bool {
        self.changed = self.waiting;
        !std::mem::replace(&mut self.waiting, true)
    }

    /// 間が過ぎたときに呼ぶ。その間に変わっていれば真（知らせて、もう一度間を計る）。偽なら計り終える。
    pub fn elapsed(&mut self) -> bool {
        self.waiting = std::mem::take(&mut self.changed);
        self.waiting
    }
}

/// 取り直した順番待ちの一覧。書き直している文がもう渡されて一覧にないときは、その行を先頭に残す。
/// 行ごと消すと、打っている文が黙って失われる。保存すればサービスが断り、理由が出る。
pub fn keep_editing(
    shown: &[QueuedMessage],
    mut fresh: Vec<QueuedMessage>,
    editing: Option<&QueuedMessageId>,
) -> Vec<QueuedMessage> {
    if let Some(id) = editing
        && !fresh.iter().any(|m| m.id == *id)
        && let Some(kept) = shown.iter().find(|m| m.id == *id)
    {
        fresh.insert(0, kept.clone());
    }
    fresh
}

/// 先に届いているかもしれない文を欄へ戻したときに、欄の下に出す文（#1639）。
pub const MAYBE_SENT_NOTE: &str = "届いたか分からない文が入っています。もう一度送ると、2回届くことがあります。会話に同じ文か返事が出ていないか見てから決めてください。";

/// つながらずに待っている文の下に出す文。「今すぐ送る」は同じ鍵で送るので、重ねては届かない。
pub const WAITING_NOTE: &str =
    "先頭の文は、届いたか分かりません。取りやめてもう一度送ると、2回届くことがあります。";

/// 欄や下書きへ戻す、まだ送っていない文（[`Outbox::discard`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsent {
    pub text: String,
    /// 先に届いているかもしれない文が入っている。戻した文は新しい鍵で送るので、送ると2回届くことがある（#1639）。
    pub maybe_sent: bool,
}

impl Unsent {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outbox {
    items: VecDeque<Pending>,
    /// 先頭の文を送れなかった理由。あるあいだは、送り直すまで次を送らない。
    failed: Option<String>,
    /// 送れなかったのが、サービスが今の状態では受けられないと断ったため（`conflict`）か。
    /// 再開できないセッションなら、画面は「新しいセッションで始める」を出す（#342）。
    refused: bool,
    /// 先頭の文は、サービスが相手へ書いたが、届いたか分からない（[`Outbox::unconfirmed`]）。
    unconfirmed: bool,
    /// 先頭の文は、サービスが受けたが、応答を読めなかった。送り直しは同じ鍵なので、重ねては届かない。
    unread: bool,
    /// サービスに届かず、つながるのを待っている。あるあいだは次を送らない（押した順を守る）。
    /// 中身は届かなかった理由。
    offline: Option<String>,
    /// 先頭の文は、一度送って受け取られなかった。待ちにも失敗にもなっていなければ、送り直している途中（#2343）。
    tried: bool,
}

/// 送った結果をどう扱うか（[`Outbox::settle`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// 受け取られた。
    Sent,
    /// つながらないので待つ。つながったら同じ鍵で送り直す。
    Waiting,
    /// つながったうえで断られた。欄に残し、送り直すか取りやめるかを待つ。
    Failed,
}

impl Outbox {
    pub fn push(&mut self, text: String, key: IdempotencyKey) {
        self.push_with(text, Vec::new(), key);
    }

    /// 画像を添えた文を並べる。
    pub fn push_with(&mut self, text: String, attachments: Vec<AttachmentId>, key: IdempotencyKey) {
        self.items.push_back(Pending {
            text,
            attachments,
            key,
            review: false,
            interrupt: false,
        });
    }

    /// 「今すぐ伝える」で押した文を並べる（[`Pending::interrupt`]）。
    pub fn push_now(&mut self, text: String, attachments: Vec<AttachmentId>, key: IdempotencyKey) {
        self.items.push_back(Pending {
            text,
            attachments,
            key,
            review: false,
            interrupt: true,
        });
    }

    /// 溜めたレビューのコメントをまとめた文を並べる（[`Pending::review`]）。
    pub fn push_review(&mut self, text: String, key: IdempotencyKey) {
        self.items.push_back(Pending {
            text,
            attachments: Vec::new(),
            key,
            review: true,
            interrupt: false,
        });
    }

    /// 次に送る文。送れなかった文か、つながるのを待っている文があれば `None`。
    pub fn next(&self) -> Option<Pending> {
        if self.failed.is_some() || self.offline.is_some() {
            return None;
        }
        self.items.front().cloned()
    }

    /// 先頭の文をサービスが受け取った。届いたか分からない文を、届いていたと見て外すときも同じ。
    pub fn sent(&mut self) {
        self.items.pop_front();
        self.tried = false;
        self.retry();
    }

    /// 先頭の文を送った結果を当てる。届かなければ待ち、断られたら失敗で止める（サービスが、このセッションは
    /// もう再開できないと断ったときは [`Outbox::refuse`]）。
    pub fn settle<T>(&mut self, result: &Result<T, ClientError>) -> Settled {
        match result {
            Ok(_) => {
                self.sent();
                Settled::Sent
            }
            Err(ClientError::Offline(reason)) => {
                self.wait(reason.clone());
                Settled::Waiting
            }
            Err(failure) => {
                if failure.delivery_unknown() {
                    self.fail(failure.to_string());
                    self.unconfirmed = true;
                    return Settled::Failed;
                }
                let reason = format!("送れませんでした：{failure}");
                if failure.needs_new_session() {
                    self.refuse(reason);
                } else {
                    self.fail(reason);
                    self.unread = matches!(failure, ClientError::Decode(_));
                }
                Settled::Failed
            }
        }
    }

    /// 先頭の文がサービスに届かなかった。つながるまで、残りも待たせる。
    pub fn wait(&mut self, reason: String) {
        self.offline = Some(reason);
        self.tried = true;
    }

    /// つながったので、待っていた文を押した順に送り直す（同じ鍵）。待っていなければ何もしない。
    /// 断られた文（[`Outbox::failed`]）は、送り直すを押すまで止めたまま。「今すぐ伝える」で押した文は、つながる
    /// までに会話が別のことを始めていて、それを止めてしまうかもしれないので、ひとりでには送らない
    /// （[`Outbox::needs_press`]）。待ちを解いたら `true`。
    pub fn resume(&mut self) -> bool {
        !self.needs_press() && self.offline.take().is_some()
    }

    /// つながっても、「今すぐ送る」を押すまで待つ文が先頭にあるか。
    pub fn needs_press(&self) -> bool {
        self.waiting() && self.items.front().is_some_and(|p| p.interrupt)
    }

    /// つながるのを待っているか。
    pub fn waiting(&self) -> bool {
        self.offline.is_some() && self.failed.is_none()
    }

    /// 先頭の文を送れなかった。残りも止める。
    pub fn fail(&mut self, reason: String) {
        self.failed = Some(reason);
        self.refused = false;
        self.unconfirmed = false;
        self.unread = false;
        self.tried = true;
    }

    /// 先頭の文を、サービスが今の状態では受けられないと断った。残りも止める。
    pub fn refuse(&mut self, reason: String) {
        self.fail(reason);
        self.refused = true;
    }

    /// 止めた文を、同じ鍵で送り直す。つながるのを待っている文も、今すぐ試す。
    pub fn retry(&mut self) {
        self.failed = None;
        self.refused = false;
        self.unconfirmed = false;
        self.unread = false;
        self.offline = None;
    }

    /// 送るのをやめる。残っていた文を、押した順に空行でつないで返す（送る欄に書き戻す）。レビューの
    /// 文は返さない（コメントはレビューの一覧に残っている）。
    pub fn discard(&mut self) -> Unsent {
        let maybe_sent = self.maybe_sent();
        self.retry();
        self.tried = false;
        let texts: Vec<String> = self
            .items
            .drain(..)
            .filter(|p| !p.review)
            .map(|p| p.text)
            .collect();
        Unsent {
            text: texts.join("\n\n"),
            maybe_sent,
        }
    }

    /// 欄や下書きへ戻す文に、先に届いているかもしれないものがあるか（#1639）。
    ///
    /// 応答を待つ間に切れた文、届いたか分からない文、応答を読めなかった文、送り直している途中の文がそう。
    /// 送ってみたのは先頭だけで、断られて止まっている文は届いていない。レビューの文と写真だけの文は、
    /// 欄へ戻さないので数えない。
    pub fn maybe_sent(&self) -> bool {
        let doubtful = self.waiting()
            || self.unconfirmed()
            || self.failed.is_some() && self.unread
            || self.resending();
        doubtful
            && self
                .items
                .front()
                .is_some_and(|p| !p.review && !p.text.trim().is_empty())
    }

    /// 先頭の文を送り直している途中か。前に送った分も、いま送っている分も、届くかもしれない。
    fn resending(&self) -> bool {
        self.tried && self.failed.is_none() && self.offline.is_none()
    }

    /// 文に付ける札。`first` は先頭の文か。後ろの文はまだ送っていない。
    pub fn chip(&self, first: bool) -> &'static str {
        if first && self.unconfirmed() {
            "届いたか不明"
        } else if first && self.waiting() {
            // 下に出す [`WAITING_NOTE`] とそろえる（#2343）。
            "届いたか未確認"
        } else if self.failed.is_some() || self.offline.is_some() {
            "未送信"
        } else {
            "送信中"
        }
    }

    /// まだ送っていない文を、押した順に空行でつないで返す（画面を移るときに、下書きとして残す）。
    /// `in_flight` で初めて送っている途中の先頭は含めない（届いたかどうかは送りの結果で決まり、下書きに戻すと
    /// 二重に送るおそれがある）。送り直している途中の先頭は、届かなければ文が消えるので含める（#2343。注意は
    /// [`Outbox::maybe_sent`]）。空の文（写真だけ）とレビューの文は含めない。残す文が無ければ `None`。
    pub fn unsent(&self, in_flight: bool) -> Option<String> {
        let held = self.failed.is_some() || self.offline.is_some();
        let skip = usize::from(in_flight && !held && !self.tried);
        let texts: Vec<&str> = self
            .items
            .iter()
            .skip(skip)
            .filter(|p| !p.review)
            .map(|p| p.text.as_str())
            .filter(|text| !text.trim().is_empty())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// 送る待ちの文。
    pub fn items(&self) -> Vec<Pending> {
        self.items.iter().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// まだサービスが受け取っていない文の数。
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// 先頭の文が、相手に届いたか分からないか。同じ鍵の送り直しではもう渡らないので、画面は「送り直す」を出さない。
    pub fn unconfirmed(&self) -> bool {
        self.failed.is_some() && self.unconfirmed
    }

    /// 文だけか（レビューの文も写真もない）。新しいセッションには文しか渡せない（#342）。
    pub fn text_only(&self) -> bool {
        self.items
            .iter()
            .all(|p| !p.review && p.attachments.is_empty())
    }

    /// 送れなかったのが、このセッションはもう再開できないと断られたためか（[`Outbox::refuse`]、#449）。
    pub fn refused(&self) -> bool {
        self.failed.is_some() && self.refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> IdempotencyKey {
        IdempotencyKey(text.into())
    }

    #[test]
    fn a_response_is_applied_even_while_newer_requests_are_out() {
        let mut fetches = Fetches::default();
        let first = fetches.ask();
        let second = fetches.ask();
        // 後の要求が出ていても、届いた順に当てる。
        assert!(fetches.accept(first));
        let third = fetches.ask();
        assert!(fetches.accept(third));
        // 追い越された古い応答は当てない。
        assert!(!fetches.accept(second));
    }

    #[test]
    fn a_burst_of_changes_is_told_once_now_and_once_per_interval() {
        let mut pace = Pace::default();
        // 300件続けて届き、100件ごとに間が過ぎる。
        let mut told = 0;
        for n in 1..=300 {
            told += u32::from(pace.change());
            if n % 100 == 0 {
                told += u32::from(pace.elapsed());
            }
        }
        assert_eq!(told, 4);
        // 止んだら計り終え、次の変化はまたすぐ知らせる。
        assert!(!pace.elapsed());
        assert!(pace.change());
        // 間の最後の変化も知らせる。
        assert!(!pace.change());
        assert!(pace.elapsed());
        assert!(!pace.elapsed());
    }

    #[test]
    fn a_message_being_rewritten_stays_after_it_was_delivered() {
        let message = |id: &str| QueuedMessage {
            id: QueuedMessageId(id.into()),
            text: format!("{id} の文"),
            queued_at: deck_api::Timestamp::from_unix_secs(1_764_000_000).unwrap(),
            state: None,
            reason: None,
        };
        let ids = |list: Vec<QueuedMessage>| list.into_iter().map(|m| m.id.0).collect::<Vec<_>>();
        let shown = [message("a"), message("b")];
        let a = QueuedMessageId("a".into());
        let fresh = vec![message("b")];
        assert_eq!(
            ids(keep_editing(&shown, fresh.clone(), Some(&a))),
            ["a", "b"]
        );
        assert_eq!(ids(keep_editing(&shown, fresh.clone(), None)), ["b"]);
        assert_eq!(
            ids(keep_editing(&shown, shown.to_vec(), Some(&a))),
            ["a", "b"]
        );
        // 持ち主が替わって、前の一覧を捨てたあと。
        assert_eq!(ids(keep_editing(&[], fresh, Some(&a))), ["b"]);
    }

    #[test]
    fn responses_for_the_previous_owner_are_dropped() {
        let mut fetches = Fetches::default();
        let old = fetches.ask();
        fetches.forget();
        let new = fetches.ask();
        assert!(!fetches.accept(old));
        assert!(fetches.accept(new));
    }

    #[test]
    fn sends_in_the_order_pressed() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        assert_eq!(outbox.next().unwrap().text, "一つ目");
        // 結果を待っているあいだに押した文は、後ろに並ぶ。
        outbox.push("三つ目".into(), key("k3"));
        outbox.sent();
        assert_eq!(outbox.next().unwrap().text, "二つ目");
        outbox.sent();
        outbox.sent();
        assert!(outbox.is_empty());
        assert_eq!(outbox.next(), None);
    }

    #[test]
    fn keeps_the_images_with_their_text() {
        let mut outbox = Outbox::default();
        outbox.push_with("見て".into(), vec![AttachmentId("a1".into())], key("k1"));
        assert_eq!(outbox.next().unwrap().text, "見て");
        assert_eq!(outbox.next().unwrap().attachments.len(), 1);
    }

    #[test]
    fn a_message_sent_at_once_stays_so_when_it_is_sent_again() {
        let mut outbox = Outbox::default();
        outbox.push_now("止まって".into(), Vec::new(), key("k1"));
        outbox.push("ついでに".into(), key("k2"));
        outbox.fail("届いたか分からない".into());
        outbox.retry();
        let next = outbox.next().unwrap();
        assert!(next.interrupt);
        assert_eq!(next.key, key("k1"));
        outbox.sent();
        assert!(!outbox.next().unwrap().interrupt);
    }

    #[test]
    fn a_failure_holds_the_rest_and_retries_with_the_same_key() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        outbox.fail("つながらない".into());
        assert_eq!(outbox.next(), None);
        assert_eq!(outbox.failed(), Some("つながらない"));
        outbox.retry();
        assert_eq!(outbox.next().unwrap().key, key("k1"));
        outbox.fail("つながらない".into());
        assert_eq!(outbox.discard().text, "一つ目\n\n二つ目");
        assert!(outbox.is_empty());
        assert_eq!(outbox.failed(), None);
    }

    #[test]
    fn a_refusal_is_told_apart_until_the_text_is_retried_or_sent() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.refuse("再開できない".into());
        assert!(outbox.refused());
        assert_eq!(outbox.next(), None);
        outbox.retry();
        assert!(!outbox.refused());
        outbox.fail("つながらない".into());
        assert!(!outbox.refused());
        outbox.refuse("再開できない".into());
        outbox.discard();
        assert!(!outbox.refused());
    }

    #[test]
    fn only_plain_texts_can_move_to_a_new_session() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        assert!(outbox.text_only());
        outbox.push_with("見て".into(), vec![AttachmentId("a1".into())], key("k2"));
        assert!(!outbox.text_only());
        outbox.discard();
        outbox.push_review("レビュー".into(), key("k3"));
        assert!(!outbox.text_only());
    }

    #[test]
    fn unsent_texts_skip_the_one_in_flight() {
        let mut outbox = Outbox::default();
        assert_eq!(outbox.unsent(false), None);
        outbox.push("一".into(), key("1"));
        outbox.push(String::new(), key("2"));
        outbox.push("三".into(), key("3"));
        assert_eq!(outbox.unsent(false).as_deref(), Some("一\n\n三"));
        // 先頭は送っている途中。
        assert_eq!(outbox.unsent(true).as_deref(), Some("三"));
        // 先頭が送れずに止まっていれば、送っている途中のものは無い。
        outbox.fail("x".into());
        assert_eq!(outbox.unsent(true).as_deref(), Some("一\n\n三"));
        outbox.sent();
        outbox.sent();
        outbox.sent();
        assert_eq!(outbox.unsent(false), None);
    }

    #[test]
    fn review_texts_are_never_written_back() {
        let mut outbox = Outbox::default();
        outbox.push("一".into(), key("1"));
        outbox.push_review("レビューのコメント（1件）".into(), key("2"));
        outbox.push("三".into(), key("3"));
        assert_eq!(outbox.unsent(false).as_deref(), Some("一\n\n三"));
        outbox.fail("x".into());
        assert_eq!(outbox.discard().text, "一\n\n三");
        let mut only = Outbox::default();
        only.push_review("レビュー".into(), key("r"));
        assert_eq!(only.unsent(false), None);
        assert_eq!(only.discard().text, "");
    }

    fn offline() -> Result<(), ClientError> {
        Err(ClientError::Offline("切れた".into()))
    }

    fn refused() -> Result<(), ClientError> {
        Err(ClientError::Api(deck_api::ApiError::new(
            deck_api::ApiErrorKind::Conflict,
            "このセッションは終わっています",
        )))
    }

    #[test]
    fn offline_texts_wait_and_go_in_order_with_the_same_keys() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        assert_eq!(outbox.settle(&offline()), Settled::Waiting);
        assert!(outbox.waiting());
        assert_eq!(outbox.failed(), None);
        // 待っている間は送らない。待っている間に押した文も後ろに並ぶ。
        assert_eq!(outbox.next(), None);
        outbox.push("三つ目".into(), key("k3"));
        assert_eq!(outbox.len(), 3);
        assert_eq!(outbox.next(), None);
        // つながったら、押した順に同じ鍵で送る。
        assert!(outbox.resume());
        assert!(!outbox.resume());
        let sent: Vec<IdempotencyKey> = std::iter::from_fn(|| {
            let next = outbox.next()?;
            outbox.settle(&Ok::<(), ClientError>(()));
            Some(next.key)
        })
        .collect();
        assert_eq!(sent, [key("k1"), key("k2"), key("k3")]);
        assert!(outbox.is_empty());
    }

    #[test]
    fn a_message_sent_at_once_waits_for_a_press_after_reconnecting() {
        let mut outbox = Outbox::default();
        outbox.push_now("止まって".into(), Vec::new(), key("k1"));
        outbox.push("ついでに".into(), key("k2"));
        outbox.settle(&offline());
        assert!(outbox.needs_press());
        // つながっても、ひとりでには送らない。後ろの文も先に送らない。
        assert!(!outbox.resume());
        assert!(outbox.waiting());
        assert_eq!(outbox.next(), None);
        // 押したら、同じ鍵で送る。
        outbox.retry();
        assert_eq!(outbox.next().unwrap().key, key("k1"));
        outbox.sent();
        outbox.settle(&offline());
        assert!(!outbox.needs_press());
        assert!(outbox.resume());
    }

    #[test]
    fn an_unconfirmed_text_is_told_apart_until_it_is_taken_out() {
        let unknown = deck_api::ApiError::new(deck_api::ApiErrorKind::Internal, "分からない")
            .with_approval_kind(deck_api::approval_kinds::DELIVERY_UNKNOWN);
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        let failed = Err::<(), _>(ClientError::Api(unknown));
        assert_eq!(outbox.settle(&failed), Settled::Failed);
        assert!(outbox.unconfirmed());
        assert_eq!(outbox.next(), None);
        // 届いていたと見て外せば、残りを送る。
        outbox.sent();
        assert!(!outbox.unconfirmed());
        assert_eq!(outbox.next().unwrap().key, key("k2"));
        outbox.fail("つながらない".into());
        assert!(!outbox.unconfirmed());
    }

    #[test]
    fn going_offline_again_keeps_the_same_text_at_the_head() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.settle(&offline());
        outbox.resume();
        assert_eq!(outbox.next().unwrap().key, key("k1"));
        outbox.settle(&offline());
        outbox.resume();
        // 二度届かなくても、先頭は同じ文・同じ鍵（サービスは二重に受け取らない）。
        assert_eq!(outbox.next().unwrap().key, key("k1"));
    }

    #[test]
    fn a_refusal_after_reconnecting_stays_as_a_failure() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        outbox.settle(&offline());
        outbox.resume();
        assert_eq!(outbox.settle(&refused()), Settled::Failed);
        // 消さずに欄に残し、理由を出す。つながっても勝手には送り直さない。
        assert_eq!(outbox.len(), 2);
        assert!(!outbox.waiting());
        assert!(
            outbox
                .failed()
                .unwrap()
                .contains("このセッションは終わっています")
        );
        assert!(!outbox.resume());
        assert_eq!(outbox.next(), None);
        // 送り直すときも同じ鍵。
        outbox.retry();
        assert_eq!(outbox.next().unwrap().key, key("k1"));
    }

    #[test]
    fn a_refusal_that_needs_a_new_session_is_told_apart() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        let result: Result<(), ClientError> = Err(ClientError::Api(
            deck_api::ApiError::new(deck_api::ApiErrorKind::Conflict, "再開できない")
                .with_hint(deck_api::ApiErrorHint::NewSession),
        ));
        assert_eq!(outbox.settle(&result), Settled::Failed);
        assert!(outbox.refused());
    }

    #[test]
    fn discarding_waiting_texts_writes_them_back() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push_review("レビューのコメント（1件）".into(), key("k2"));
        outbox.push("三つ目".into(), key("k3"));
        outbox.settle(&offline());
        // 待っている間は、送っている途中の文は無い。全部を下書きに戻せる。
        assert_eq!(outbox.unsent(true).as_deref(), Some("一つ目\n\n三つ目"));
        assert_eq!(outbox.discard().text, "一つ目\n\n三つ目");
        assert!(outbox.is_empty());
        assert!(!outbox.waiting());
        // 取りやめたあとの文は、待たずに送る。
        outbox.push("四つ目".into(), key("k4"));
        assert_eq!(outbox.next().unwrap().key, key("k4"));
    }

    #[test]
    fn a_text_that_may_have_arrived_is_marked_when_it_goes_back() {
        let unknown = deck_api::ApiError::new(deck_api::ApiErrorKind::Internal, "分からない")
            .with_approval_kind(deck_api::approval_kinds::DELIVERY_UNKNOWN);
        let ok = || Ok::<(), ClientError>(());
        let results = [
            // 応答を待つ間に切れた文と、サービスが受けたのに応答を読めなかった文も、届いているかもしれない。
            (offline(), true),
            (Err(ClientError::Decode("形が違う".into())), true),
            (Err(ClientError::Api(unknown)), true),
            // 断られた文は届いていない。
            (refused(), false),
        ];
        for (result, marked) in results {
            let mut outbox = Outbox::default();
            outbox.push("一つ目".into(), key("k1"));
            outbox.push("二つ目".into(), key("k2"));
            assert!(!outbox.maybe_sent(), "まだ送っていない");
            outbox.settle(&result);
            assert_eq!(outbox.maybe_sent(), marked, "{result:?}");
            // 送り直している間は、いま送っている分が届くかもしれない（断られたあとの送り直しも）。
            let mut again = outbox.clone();
            again.retry();
            assert!(again.maybe_sent());
            // 先に届いているかもしれないのは先頭だけ。届いたか、届いていたと見て外せば、残りに印は付かない。
            again.settle(&ok());
            again.fail("x".into());
            assert!(!again.maybe_sent());
            assert_eq!(again.discard().text, "二つ目");
            let back = outbox.discard();
            assert_eq!(back.text, "一つ目\n\n二つ目");
            assert_eq!(back.maybe_sent, marked);
            // 取りやめたあとの文へ、印は残らない。
            assert!(!outbox.maybe_sent());
            outbox.push("三つ目".into(), key("k3"));
            outbox.fail("x".into());
            assert!(!outbox.discard().maybe_sent);
        }
    }

    #[test]
    fn a_text_being_sent_again_is_kept_when_leaving() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        // 初めて送っている途中の先頭は残さない。
        assert_eq!(outbox.unsent(true).as_deref(), Some("二つ目"));
        outbox.settle(&offline());
        outbox.resume();
        assert_eq!(outbox.unsent(true).as_deref(), Some("一つ目\n\n二つ目"));
        assert!(outbox.maybe_sent());
        // 受け取られたら、次の文は初めて送る文。
        outbox.settle(&Ok::<(), ClientError>(()));
        assert_eq!(outbox.unsent(true), None);
        assert!(!outbox.maybe_sent());
        // 取りやめたあとの文にも、送り直しの印は残らない。
        outbox.settle(&offline());
        outbox.discard();
        outbox.push("三つ目".into(), key("k3"));
        assert_eq!(outbox.unsent(true), None);
        assert!(!outbox.maybe_sent());
    }

    #[test]
    fn the_chip_of_a_waiting_head_does_not_say_it_was_never_sent() {
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), key("k1"));
        outbox.push("二つ目".into(), key("k2"));
        assert_eq!(outbox.chip(true), "送信中");
        outbox.settle(&offline());
        assert_eq!(outbox.chip(true), "届いたか未確認");
        assert_eq!(outbox.chip(false), "未送信");
        outbox.resume();
        assert_eq!(outbox.chip(true), "送信中");
        outbox.settle(&refused());
        assert_eq!(outbox.chip(true), "未送信");
    }

    #[test]
    fn what_never_goes_back_to_the_field_leaves_no_mark() {
        let mut review = Outbox::default();
        review.push_review("レビューのコメント（1件）".into(), key("k1"));
        review.push("二つ目".into(), key("k2"));
        review.settle(&offline());
        assert!(!review.maybe_sent());
        let mut photo = Outbox::default();
        photo.push_with(String::new(), vec![AttachmentId("a1".into())], key("k1"));
        photo.settle(&offline());
        assert!(!photo.maybe_sent());
    }
}
