//! Codex の確認（#90）への答えが、届いたかの見せ方。届いたかは、答えた後に決まる（応答は、渡している途中で返る）。
//!
//! 文はサービスの要約（[`deck_api::AttentionDisplay::answer_summary`]）をそのまま使う。ここは、成功と見せてよいか、いつ
//! 取り直すか、いつまで残すかだけを決める。

use deck_api::{
    ApprovalDelivery, AttentionId, AttentionItem, Rev, Timestamp, delivery_reasons, delivery_states,
};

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
    going: Vec<(AttentionId, String)>,
    undelivered: Vec<Undelivered>,
}

impl Sends {
    /// 答えた応答か、取り直した一覧の中身を当てる。`ask` は知らせに出す問い。
    pub fn note(&mut self, item: &AttentionItem, ask: &str) {
        self.going.retain(|(id, _)| *id != item.id);
        self.undelivered.retain(|told| told.id != item.id);
        match sent(item) {
            Sent::Going => self.going.push((item.id.clone(), ask.into())),
            Sent::Done => {}
            Sent::Trouble => self.undelivered.push(Undelivered {
                id: item.id.clone(),
                text: receipt_text(ask, item),
            }),
        }
    }

    /// 追っているものがあるか。
    pub fn any_going(&self) -> bool {
        !self.going.is_empty()
    }

    /// 取り直した「回答済み」の一覧を当てる。送り終わったものと、その問いを返す。
    pub fn settle(&mut self, resolved: &[AttentionItem]) -> Vec<(AttentionItem, String)> {
        let ended: Vec<_> = self
            .going
            .iter()
            .filter_map(|(id, ask)| {
                let item = resolved.iter().find(|item| item.id == *id)?;
                (sent(item) != Sent::Going).then(|| (item.clone(), ask.clone()))
            })
            .collect();
        for (item, ask) in &ended {
            self.note(item, ask);
        }
        ended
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
        assert!(sends.any_going() && sends.undelivered().is_empty());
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
        assert!(sends.any_going(), "閉じても、ほかの答えは追い続ける");
        sends.settle(&[answered("c", NOT_SENT, None)]);
        assert_eq!(told(&sends), ["e", "c"]);
        assert!(!sends.any_going());
    }
}
