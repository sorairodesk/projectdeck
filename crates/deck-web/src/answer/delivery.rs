//! Codex の確認（#90）への答えが、届いたかの見せ方。届いたかは、答えた後に決まる（応答は、渡している途中で返る）。
//!
//! 文はサービスの要約（[`deck_api::AttentionDisplay::answer_summary`]）をそのまま使う。ここは、成功と見せてよいか、いつ
//! 取り直すか、いつまで残すかだけを決める。

use deck_api::{
    AnswerRequest, ApiErrorKind, ApprovalDelivery, AttentionAnswer, AttentionId, AttentionItem,
    AttentionResolution, AttentionStatus, Rev, Timestamp, delivery_reasons, delivery_states,
};

use crate::base::ClientError;

/// 確定した答えの行き先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// 渡している途中。
    Going,
    /// 届いた。送達のない判断待ち（Codex の確認でないもの）も、サービスが答えを受け取れば届いている。
    Done,
    /// 届いていないか、届いたか分からない。知らない値も、届いたとは言わない。
    Trouble,
}

fn delivery(item: &AttentionItem) -> Option<&ApprovalDelivery> {
    let permission = item.permission.as_ref()?;
    permission.approval.as_ref()?.delivery.as_ref()
}

pub fn sent(item: &AttentionItem) -> Sent {
    let Some(delivery) = delivery(item) else {
        return Sent::Done;
    };
    match (delivery.state.as_str(), delivery.reason.as_deref()) {
        (delivery_states::PENDING, _) => Sent::Going,
        // 返信の代わりに作業を止めたので、頼んだとおりに断れている。
        (delivery_states::WRITTEN, _)
        | (
            delivery_states::NOT_SENT,
            Some(
                delivery_reasons::CANCEL_UNREPRESENTABLE
                | delivery_reasons::DECLINE_UNREPRESENTABLE,
            ),
        ) => Sent::Done,
        _ => Sent::Trouble,
    }
}

/// 送達の段階と、わけ。
type Progress = (String, Option<String>);

/// 渡している途中の答えがあるか。
pub fn any_going(items: &[AttentionItem]) -> bool {
    items.iter().any(|item| sent(item) == Sent::Going)
}

/// 「回答済み」の行が同じかを決めるキー。行は作ったときの答えを持ち続けるので、送達が進んだら作り直す。
pub fn resolved_key(item: &AttentionItem) -> (AttentionId, Option<Timestamp>, Option<Progress>) {
    let progress = delivery(item).map(|d| (d.state.clone(), d.reason.clone()));
    (item.id.clone(), item.resolved_at, progress)
}

/// 送り終わりを待つ間に、状態が変わったかを見る版。渡している途中のものがなければ `None`（変わっても取り直さない）。
/// 送り終わりは、判断待ちの出来事としては届かず、全体の版だけが進む。
pub fn awaited(going: bool, rev: Option<Rev>) -> Option<Rev> {
    rev.filter(|_| going)
}

/// 答えた後の知らせの文。要約は切らない（渡っていないことが、切れた先にあることがある）。
pub fn receipt_text(ask: &str, item: &AttentionItem) -> String {
    let summary = item
        .display
        .as_ref()
        .and_then(|d| d.answer_summary.as_deref());
    let Some(summary) = summary.filter(|_| delivery(item).is_some()) else {
        return super::receipt_text(ask, summary);
    };
    match sent(item) {
        Sent::Trouble => format!("「{ask}」への答え：{summary}"),
        Sent::Going | Sent::Done => format!("「{ask}」に回答しました：{summary}"),
    }
}

/// 答えの要約から、届いたかを除いたもの。送達のない判断待ちは、要約のまま。
pub fn answer_only(item: &AttentionItem) -> Option<String> {
    let verb = match (delivery(item), &item.answer) {
        (Some(_), Some(AttentionAnswer::Allow(_))) => "許可",
        (Some(_), Some(AttentionAnswer::Deny(_))) => "拒否",
        _ => return item.display.as_ref()?.answer_summary.clone(),
    };
    Some(match item.resolution {
        Some(AttentionResolution::Expired) => format!("{verb}（期限切れで既定）"),
        _ => verb.into(),
    })
}

/// 版を確かめる確認への答えが、使われたか分からないか。応答を受け取れなかったときと、もう閉じていたとき（409）。閉じたのが、
/// 応答の切れた前の同じ答えのことがある。ほかの、わけの名前がある断りは、確定する前のもの。
pub fn needs_check(request: &AnswerRequest, failure: &ClientError) -> bool {
    request.approval.is_some()
        && match failure {
            ClientError::Offline(_) | ClientError::Decode(_) => true,
            ClientError::Api(error) => {
                error.kind == ApiErrorKind::Conflict
                    || (error.kind == ApiErrorKind::Internal && error.approval_kind.is_none())
            }
        }
}

/// 確かめた答えが使われず、確認がほかの答えか期限で閉じていたときの知らせの文。閉じた答えが届いていないか分からなければ、
/// それも言う（先に送ったのも、この画面のことがある）。
fn unused_text(ask: &str, item: &AttentionItem) -> String {
    let closed = match sent(item) {
        Sent::Trouble => item.display.as_ref().and_then(|d| d.answer_summary.clone()),
        Sent::Going | Sent::Done => answer_only(item),
    };
    let closed = closed.map(|answer| format!("確認は「{answer}」で閉じています。"));
    let closed = closed.unwrap_or_default();
    format!("「{ask}」への答えは届いていません。{closed}")
}

/// 使われたか分からない答えの、確かめている間の知らせの文。
pub fn checking_text(ask: &str) -> String {
    format!("「{ask}」への答えが届いたか、確かめています。")
}

/// 届かなかったか、届いたか分からない答えの知らせ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undelivered {
    pub id: AttentionId,
    pub text: String,
}

/// この画面で答えた確認のうち、送り終わりを追っているものと、届かなかったもの。知らせは、後の答えの知らせで消えず、
/// 利用者が閉じるまで残す。
#[derive(Debug, Default)]
pub struct Sends {
    going: Vec<Going>,
    undelivered: Vec<Undelivered>,
}

#[derive(Debug)]
struct Going {
    id: AttentionId,
    ask: String,
    /// 使われたか分からない答え。確認が閉じたら、この答えで閉じたかを比べる。
    unheard: Option<AttentionAnswer>,
}

impl Going {
    /// 閉じた確認が、この答えで閉じたものか。
    fn closed(&self, item: &AttentionItem) -> bool {
        self.unheard.is_none()
            || (item.status == AttentionStatus::Answered
                && item.resolution.is_none()
                && item.answer == self.unheard)
    }
}

impl Sends {
    /// 答えた応答か、取り直した一覧の中身を当てる。`ask` は知らせに出す問い。
    pub fn note(&mut self, item: &AttentionItem, ask: &str) {
        self.forget(&item.id);
        match sent(item) {
            Sent::Going => self.going.push(Going {
                id: item.id.clone(),
                ask: ask.into(),
                unheard: None,
            }),
            Sent::Done => {}
            Sent::Trouble => self.tell(&item.id, receipt_text(ask, item)),
        }
    }

    /// 答えが使われたか分からない（[`needs_check`]）。確認が閉じるのを待って、届いたかを確かめる。
    pub fn lose(&mut self, id: &AttentionId, ask: &str, answer: AttentionAnswer) {
        self.forget(id);
        self.going.push(Going {
            id: id.clone(),
            ask: ask.into(),
            unheard: Some(answer),
        });
    }

    fn forget(&mut self, id: &AttentionId) {
        self.going.retain(|going| going.id != *id);
        self.dismiss(id);
    }

    fn tell(&mut self, id: &AttentionId, text: String) {
        let id = id.clone();
        self.undelivered.push(Undelivered { id, text });
    }

    /// 一覧を取り直して確かめるものがあるか。使われたか分からない答えの確認は、開いている間は一覧に出ない。
    pub fn any_going(&self, is_open: impl Fn(&AttentionId) -> bool) -> bool {
        self.going
            .iter()
            .any(|going| going.unheard.is_none() || !is_open(&going.id))
    }

    /// 取り直した「回答済み」の一覧を当てる。送り終わったものと、使われたと一覧で分かったものを、その問いと返す。使われて
    /// いなければ、閉じた答えが送り終わるまで待つ（届かなかったら、それも知らせるため）。
    pub fn settle(&mut self, resolved: &[AttentionItem]) -> Vec<(AttentionItem, String)> {
        let mut moved = Vec::new();
        for going in std::mem::take(&mut self.going) {
            let found = resolved.iter().find(|item| item.id == going.id);
            // 使われたと分かれば、途中でも、ふつうの答えに戻して追う。
            let used = |i: &AttentionItem| going.unheard.is_some() && going.closed(i);
            let found = found.filter(|i| sent(i) != Sent::Going || used(i));
            let Some(item) = found else {
                self.going.push(going);
                continue;
            };
            if going.closed(item) {
                self.note(item, &going.ask);
            } else {
                self.tell(&item.id, unused_text(&going.ask, item));
            }
            moved.push((item.clone(), going.ask));
        }
        moved
    }

    /// 届かなかったか、届いたか分からないと知らせているか。
    pub fn tells(&self, id: &AttentionId) -> bool {
        self.undelivered.iter().any(|told| told.id == *id)
    }

    pub fn undelivered(&self) -> &[Undelivered] {
        &self.undelivered
    }

    /// 知らせを閉じる。
    pub fn dismiss(&mut self, id: &AttentionId) {
        self.undelivered.retain(|told| told.id != *id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 許可と答えた確認。`state` がなければ、送達がない（Claude の確認）。
    fn answered(id: &str, state: Option<&str>, reason: Option<&str>) -> AttentionItem {
        let mut item = serde_json::json!({
            "id": id, "kind": "permission", "ask": "x", "options": [], "multi_select": false,
            "status": "answered", "created_at": "2026-12-24T00:00:00Z",
            "resolved_at": "2026-12-24T00:01:00Z",
            "answer": { "kind": "allow", "data": { "remember": false } },
            "permission": { "request_id": "r", "tool_name": "commandExecution", "input_preview": "ls" },
            "display": { "kind_label": "権限の確認", "title": "実行してよいですか",
                "answer_summary": "許可（渡ったか）", "can_remember": false },
        });
        if let Some(state) = state {
            item["permission"]["approval"] = serde_json::json!({
                "generation": "g", "fingerprint": "f", "choices": ["allow_once", "deny"],
                "delivery": { "state": state, "reason": reason },
            });
        }
        serde_json::from_value(item).unwrap()
    }

    const GOING: Option<&str> = Some(delivery_states::PENDING);
    const WRITTEN: Option<&str> = Some(delivery_states::WRITTEN);
    const NOT_SENT: Option<&str> = Some(delivery_states::NOT_SENT);
    const UNKNOWN: Option<&str> = Some(delivery_states::UNKNOWN);

    #[test]
    fn only_a_delivered_answer_counts_as_done() {
        for (state, reason, want) in [
            (None, None, Sent::Done),
            (GOING, None, Sent::Going),
            (WRITTEN, None, Sent::Done),
            (NOT_SENT, None, Sent::Trouble),
            (NOT_SENT, Some("writer_rejected"), Sent::Trouble),
            (NOT_SENT, Some(delivery_reasons::STORE_ERROR), Sent::Trouble),
            // 作業を止めることで断れた。
            (
                NOT_SENT,
                Some(delivery_reasons::CANCEL_UNREPRESENTABLE),
                Sent::Done,
            ),
            (
                NOT_SENT,
                Some(delivery_reasons::DECLINE_UNREPRESENTABLE),
                Sent::Done,
            ),
            (UNKNOWN, Some("delivery_uncertain"), Sent::Trouble),
            (
                UNKNOWN,
                Some(delivery_reasons::CANCEL_UNREPRESENTABLE),
                Sent::Trouble,
            ),
            (Some("something_new"), None, Sent::Trouble),
        ] {
            assert_eq!(sent(&answered("a", state, reason)), want, "{state:?}");
        }
    }

    #[test]
    fn a_resolved_row_is_rebuilt_when_its_delivery_moves() {
        let going = answered("a", GOING, None);
        assert_eq!(
            resolved_key(&going),
            resolved_key(&answered("a", GOING, None))
        );
        for ended in [
            answered("a", WRITTEN, None),
            answered("a", UNKNOWN, None),
            answered("a", NOT_SENT, Some("writer_rejected")),
        ] {
            assert_ne!(resolved_key(&going), resolved_key(&ended));
        }
    }

    #[test]
    fn the_list_is_read_again_only_while_something_is_on_its_way() {
        assert_eq!(awaited(true, Some(Rev(3))), Some(Rev(3)));
        assert_eq!(awaited(true, None), None);
        assert_eq!(awaited(false, Some(Rev(3))), None);
        let list = [answered("a", None, None), answered("b", GOING, None)];
        assert!(any_going(&list) && !any_going(&list[..1]));
        assert!(!any_going(&[
            answered("a", WRITTEN, None),
            answered("b", UNKNOWN, None)
        ]));
    }

    #[test]
    fn a_receipt_claims_no_more_than_the_summary() {
        let text = |state| receipt_text("問い", &answered("a", state, None));
        assert_eq!(text(GOING), "「問い」に回答しました：許可（渡ったか）");
        assert_eq!(text(WRITTEN), "「問い」に回答しました：許可（渡ったか）");
        assert_eq!(text(UNKNOWN), "「問い」への答え：許可（渡ったか）");
        // Codex の確認でなければ、今までと同じ文。
        assert_eq!(text(None), "「問い」に回答しました（許可（渡ったか））。");
        // 長い要約を切らない。
        let mut long = answered("a", UNKNOWN, None);
        let summary = "あ".repeat(80);
        long.display.as_mut().unwrap().answer_summary = Some(summary.clone());
        assert!(receipt_text("問い", &long).contains(&summary));
    }

    /// 送り終わりまで追い、届かなかったものは、後の答えで消えず、閉じるまで残る。
    #[test]
    fn an_answer_that_did_not_arrive_stays_until_it_is_closed() {
        let mut sends = Sends::default();
        for id in ["a", "b", "c"] {
            sends.note(&answered(id, GOING, None), &format!("問い{id}"));
        }
        assert!(sends.any_going(|_| false) && sends.undelivered().is_empty());
        // まだ途中のものと、一覧にないものは、そのまま追う。
        assert_eq!(sends.settle(&[answered("a", GOING, None)]), []);
        let list = [
            answered("a", WRITTEN, None),
            answered("b", UNKNOWN, None),
            answered("other", UNKNOWN, None),
        ];
        let ended = sends.settle(&list);
        let ended: Vec<_> = ended
            .iter()
            .map(|(item, ask)| (&*item.id.0, &**ask))
            .collect();
        assert_eq!(ended, [("a", "問いa"), ("b", "問いb")]);
        let told = |sends: &Sends| -> Vec<String> {
            let told = sends.undelivered().iter();
            told.map(|told| told.id.0.clone()).collect()
        };
        assert_eq!(told(&sends), ["b"]);
        assert!(sends.undelivered()[0].text.contains("問いb"));
        // 2回目の取り直しでは、もう知らせない。
        assert_eq!(sends.settle(&list), []);
        assert_eq!(told(&sends), ["b"]);

        sends.note(&answered("d", None, None), "問いd");
        sends.note(&answered("e", NOT_SENT, None), "問いe");
        assert_eq!(told(&sends), ["b", "e"]);
        // 同じ答えをもう一度送っても、知らせは1つ。
        sends.note(&answered("b", UNKNOWN, None), "問いb");
        assert_eq!(told(&sends), ["e", "b"]);
        sends.dismiss(&AttentionId("b".into()));
        assert_eq!(told(&sends), ["e"]);
        assert!(
            sends.any_going(|_| false),
            "閉じても、ほかの答えは追い続ける"
        );
        sends.settle(&[answered("c", NOT_SENT, None)]);
        assert_eq!(told(&sends), ["e", "c"]);
        assert!(!sends.any_going(|_| false));
    }
    fn answer_of(item: &AttentionItem) -> AttentionAnswer {
        item.answer.clone().unwrap()
    }

    fn denied(id: &str, state: Option<&str>) -> AttentionItem {
        let mut item = answered(id, state, None);
        item.answer = serde_json::from_str(r#"{"kind":"deny","data":{"message":""}}"#).ok();
        item
    }

    #[test]
    fn the_answer_alone_does_not_say_whether_it_arrived() {
        let only = |item: &AttentionItem| answer_only(item).unwrap();
        for state in [GOING, WRITTEN, UNKNOWN] {
            assert_eq!(only(&answered("a", state, None)), "許可");
            assert_eq!(only(&denied("a", state)), "拒否");
        }
        let mut expired = denied("a", WRITTEN);
        expired.resolution = Some(AttentionResolution::Expired);
        assert_eq!(only(&expired), "拒否（期限切れで既定）");
        // Codex の確認でなければ、要約のまま。
        assert_eq!(only(&answered("a", None, None)), "許可（渡ったか）");
    }

    #[test]
    fn only_a_versioned_answer_that_may_have_been_used_is_followed() {
        use deck_api::{ApiError, IdempotencyKey, approval_kinds};
        let request = |state| {
            let item = answered("a", state, None);
            item.answer_request(answer_of(&item), IdempotencyKey("k".into()))
                .unwrap()
        };
        let api = |kind| ClientError::Api(ApiError::new(kind, "だめ"));
        let lost = [
            ClientError::Offline("切れた".into()),
            ClientError::Decode("途中まで".into()),
            api(ApiErrorKind::Internal),
            // もう閉じている。
            ClientError::Api(
                ApiError::new(ApiErrorKind::Conflict, "閉じた")
                    .with_approval_kind(approval_kinds::ALREADY_CONSUMED),
            ),
        ];
        for failure in &lost {
            assert!(needs_check(&request(GOING), failure), "{failure:?}");
            assert!(!needs_check(&request(None), failure), "Claude の確認");
        }
        for clear in [
            api(ApiErrorKind::Invalid),
            api(ApiErrorKind::Forbidden),
            api(ApiErrorKind::NotFetched),
            ClientError::Api(
                ApiError::new(ApiErrorKind::Internal, "だめ")
                    .with_approval_kind(approval_kinds::VALIDATION_UNAVAILABLE),
            ),
        ] {
            assert!(!needs_check(&request(GOING), &clear), "{clear:?}");
        }
    }

    /// 応答を受け取れなかった答えは、確認が閉じてから、その答えで閉じたかを一覧で確かめる。
    #[test]
    fn a_lost_reply_is_settled_by_the_list() {
        let id = AttentionId("a".into());
        let allow = answer_of(&answered("a", None, None));
        let lost = || {
            let mut sends = Sends::default();
            sends.lose(&id, "問い", allow.clone());
            sends
        };
        // 開いている間は、取り直さない。
        assert!(!lost().any_going(|open| *open == id) && lost().any_going(|_| false));

        // 渡している途中と分かれば、ふつうの答えと同じに追う。
        let mut sends = lost();
        assert_eq!(sends.settle(&[]), []);
        let going = answered("a", GOING, None);
        assert_eq!(
            sends.settle(std::slice::from_ref(&going)),
            [(going.clone(), "問い".into())]
        );
        assert!(sends.any_going(|_| true) && !sends.tells(&id));
        assert_eq!(sends.settle(&[going]), []);
        assert_eq!(sends.settle(&[answered("a", WRITTEN, None)]).len(), 1);
        assert!(!sends.any_going(|_| false) && !sends.tells(&id));

        let mut sends = lost();
        sends.settle(&[answered("a", UNKNOWN, None)]);
        assert_eq!(
            sends.undelivered()[0].text,
            "「問い」への答え：許可（渡ったか）"
        );

        // ほかの答えか期限で閉じていれば、届いたとは言わない。
        let mut expired = answered("a", WRITTEN, None);
        expired.resolution = Some(AttentionResolution::Expired);
        let mut withdrawn = answered("a", None, None);
        withdrawn.status = AttentionStatus::Dismissed;
        for (closed, how) in [
            (denied("a", WRITTEN), "拒否"),
            (expired, "許可（期限切れで既定）"),
            (withdrawn, "許可（渡ったか）"),
        ] {
            let mut sends = lost();
            assert_eq!(sends.settle(&[closed]).len(), 1);
            assert!(sends.tells(&id) && !sends.any_going(|_| false));
            let want = format!("「問い」への答えは届いていません。確認は「{how}」で閉じています。");
            assert_eq!(sends.undelivered()[0].text, want);
        }

        // 閉じた答えが送り終わるまで待ち、届いていないか分からなければ、それも言う。
        for (state, how) in [
            (WRITTEN, "拒否"),
            (NOT_SENT, "許可（渡ったか）"),
            (UNKNOWN, "許可（渡ったか）"),
        ] {
            let mut sends = lost();
            // 先の答えの知らせは、後の答えを確かめる間だけ消える。
            sends.note(&denied("a", UNKNOWN), "問い");
            sends.lose(&id, "問い", allow.clone());
            assert!(!sends.tells(&id));
            assert_eq!(sends.settle(&[denied("a", GOING)]), []);
            assert!(sends.any_going(|_| false) && !sends.tells(&id));
            assert_eq!(sends.settle(&[denied("a", state)]).len(), 1);
            assert!(!sends.any_going(|_| false));
            let want = format!("「問い」への答えは届いていません。確認は「{how}」で閉じています。");
            assert_eq!(sends.undelivered().len(), 1, "{state:?}");
            assert_eq!(sends.undelivered()[0].text, want);
        }

        // 送り直して応答が来れば、もう確かめない。
        let mut sends = lost();
        sends.note(&answered("a", WRITTEN, None), "問い");
        assert!(!sends.any_going(|_| false));
    }
}
