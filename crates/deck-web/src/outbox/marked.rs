//! 順番待ちの行のうち、渡そうとした発言（`state` のあるもの）の見せ方（#90）。
//!
//! 見せる文と、押せるものだけを決める。断る・断らないは、いつもサービスが決め直す（`resend_queued_message` など）。
//! `state` のない行（今の Claude の行）は、印のなかったころと同じに見せる。

use std::collections::BTreeMap;

use deck_api::{IdempotencyKey, QueuedMessage, QueuedMessageId, queued_reasons, queued_states};

use crate::base::ClientError;

/// 「もう一度送る」の確かめに出す文。
pub const RESEND_NOTE: &str = "もう一度送ると、2回届くことがあります。会話に同じ文か返事が出ていないか見てから決めてください。";

/// 「もう一度送る」の押し方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resend {
    /// 押したらすぐ送る（届いていないと分かっている）。
    AtOnce,
    /// 二重に届くことがあると見せ、確かめてから送る。
    AfterAsking,
}

/// 行の見せ方と、押せるもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// 行の頭の札。
    pub chip: &'static str,
    /// 札の下に出すわけ。相手の文が入るので、文字としてだけ出す。
    pub said: Option<String>,
    pub edit: bool,
    pub cancel: bool,
    pub resend: Option<Resend>,
}

impl Look {
    /// `over` は、もう続きを送れない Codex の会話か（[`crate::chat::codex_over`]）。取り消すほかは、押しても
    /// サービスが断るか、書き直しても渡らない。
    pub fn of(message: &QueuedMessage, over: bool) -> Self {
        let reason = message.reason.as_deref().map(str::trim);
        let reason = reason.filter(|reason| !reason.is_empty());
        let shown = |chip, said: String| Self {
            chip,
            said: Some(said),
            edit: false,
            cancel: true,
            resend: None,
        };
        let mut look = match message.state.as_deref() {
            None => Self {
                chip: "順番待ち",
                said: None,
                edit: true,
                cancel: true,
                resend: None,
            },
            Some(queued_states::SENDING) => Self {
                cancel: false,
                ..shown("返事待ち", "渡しました。相手の返事を待っています。".into())
            },
            Some(queued_states::REJECTED) => {
                let said = reason.map_or("相手に断られました。".into(), |reason| {
                    format!("相手に断られました：{reason}")
                });
                Self {
                    edit: true,
                    resend: Some(Resend::AtOnce),
                    ..shown("断られました", said)
                }
            }
            Some(queued_states::UNKNOWN) => {
                let mut said = lost(reason).to_owned();
                if over {
                    said.push_str("会話に出ていれば届いています。");
                }
                Self {
                    resend: Some(Resend::AfterAsking),
                    ..shown("届いたか不明", said)
                }
            }
            Some(_) => shown(
                "状態が不明",
                "この画面では分からない状態です。画面を開き直すと、分かることがあります。".into(),
            ),
        };
        if over {
            look.edit = false;
            look.resend = None;
        }
        look
    }

    /// 押せるものがあるか。
    pub fn has_actions(&self) -> bool {
        self.edit || self.cancel || self.resend.is_some()
    }
}

/// 届いたか分からないわけ。知らない名前は、そのまま出さない。
fn lost(reason: Option<&str>) -> &'static str {
    match reason {
        Some(queued_reasons::SERVICE_STOPPED) => {
            "返事を待っている間に Deck のサービスが止まったので、届いたか分かりません。"
        }
        Some(queued_reasons::EXECUTOR_GONE) => {
            "返事を待っている間に相手のプロセスがいなくなったので、届いたか分かりません。"
        }
        Some(queued_reasons::EXECUTOR_ELSEWHERE) => {
            "別の PC で動いていた相手に渡していたので、届いたか分かりません。"
        }
        _ => "届いたか分かりません。",
    }
}

/// 印のある文が残っているときと、もう続きを送れない Codex の会話で、順番待ちの下に出す文。どちらでもなければ `None`
/// （いつ渡るかを言う [`crate::chat::queue_note`] を使う）。
pub fn note(messages: &[QueuedMessage], over: bool) -> Option<&'static str> {
    // 1つの送り先に印は1つまで（印のある間は、後ろも前も渡さない）。
    let state = messages.iter().find_map(|m| m.state.as_deref());
    match state {
        Some(queued_states::SENDING) if over => Some(
            "この会話には、もう続きを送れません。返事を待っている文は、届いたかどうかが決まるまで残ります。",
        ),
        _ if over => Some("この会話には、もう続きを送れません。残っている文は取り消してください。"),
        None => None,
        Some(queued_states::SENDING) => Some("返事が来るまで、ほかの文は渡しません。"),
        Some(queued_states::REJECTED) => {
            Some("断られた文を、もう一度送るか、書き直すか、取り消すまで、ほかの文は渡しません。")
        }
        Some(queued_states::UNKNOWN) => {
            Some("届いたか分からない文を、もう一度送るか取り消すまで、ほかの文は渡しません。")
        }
        Some(_) => Some("状態の分からない文が残っている間は、ほかの文を渡さないことがあります。"),
    }
}

/// 「もう一度送る」の鍵。押したときに決め、送れたと分かるまで同じ鍵を使う（結果が分からないまま押し直しても、
/// サービスは1回しか送り直さない）。
#[derive(Debug, Default)]
pub struct ResendKeys(BTreeMap<QueuedMessageId, IdempotencyKey>);

impl ResendKeys {
    pub fn key_for(
        &mut self,
        id: &QueuedMessageId,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) -> IdempotencyKey {
        self.0.entry(id.clone()).or_insert_with(new_key).clone()
    }

    /// 送った結果を当てる。送れなかったときの文を返す。
    pub fn settle<T>(
        &mut self,
        id: &QueuedMessageId,
        result: &Result<T, ClientError>,
    ) -> Option<String> {
        match result {
            Ok(_) => {
                self.0.remove(id);
                None
            }
            Err(failure @ ClientError::Api(_)) => {
                Some(format!("もう一度送れませんでした：{failure}"))
            }
            Err(failure @ (ClientError::Offline(_) | ClientError::Decode(_))) => Some(format!(
                "もう一度送れたか分かりません：{failure}。押し直しても、重ねて送ることはありません。"
            )),
        }
    }

    /// 取り直した一覧で印が外れた行の鍵を忘れる。応答が届かなくても、送り直しは済んでいる。同じ鍵のままだと、
    /// 次にまた断られたときの送り直しが、前の要求の再送と見なされて何も起きない。
    pub fn forget_sent(&mut self, fresh: &[QueuedMessage]) {
        self.0.retain(|id, _| {
            fresh
                .iter()
                .any(|m| m.id == *id && Look::of(m, false).resend.is_some())
        });
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        ApiError, ApiErrorHint, ApiErrorKind, ResendQueuedMessageRequest, Timestamp, queue_paths,
    };

    use super::*;

    fn message(state: Option<&str>, reason: Option<&str>) -> QueuedMessage {
        QueuedMessage {
            id: QueuedMessageId("q1".into()),
            text: "続けて".into(),
            queued_at: Timestamp::from_unix_secs(1_764_000_000).unwrap(),
            state: state.map(str::to_owned),
            reason: reason.map(str::to_owned),
        }
    }

    fn look(state: &str, reason: Option<&str>, over: bool) -> Look {
        Look::of(&message(Some(state), reason), over)
    }

    /// 書き直す・取り消す・もう一度送る。
    fn buttons(look: &Look) -> (bool, bool, Option<Resend>) {
        (look.edit, look.cancel, look.resend)
    }

    #[test]
    fn a_row_without_a_state_looks_as_before() {
        for reason in [None, Some("わけだけ")] {
            let plain = Look::of(&message(None, reason), false);
            assert_eq!((plain.chip, &plain.said), ("順番待ち", &None));
            assert_eq!(buttons(&plain), (true, true, None));
        }
        assert_eq!(note(&[message(None, None)], false), None);
        assert_eq!(note(&[], false), None);
    }

    #[test]
    fn each_state_offers_only_what_the_service_takes() {
        let sending = look(queued_states::SENDING, None, false);
        assert_eq!(buttons(&sending), (false, false, None));
        assert!(!sending.has_actions());

        let rejected = look(queued_states::REJECTED, Some("上限です"), false);
        assert_eq!(buttons(&rejected), (true, true, Some(Resend::AtOnce)));
        assert_eq!(
            rejected.said.as_deref(),
            Some("相手に断られました：上限です")
        );

        let unknown = look(queued_states::UNKNOWN, None, false);
        assert_eq!(buttons(&unknown), (false, true, Some(Resend::AfterAsking)));

        // 新しい版のサービスが足した状態。
        let newer = look("paused_by_peer", Some("peer_busy"), false);
        assert_eq!(buttons(&newer), (false, true, None));
        assert!(!newer.said.unwrap().contains("peer"));
    }

    #[test]
    fn a_refusal_is_shown_as_the_other_side_wrote_it() {
        let html = "<b>上限</b> & <script>";
        let said = look(queued_states::REJECTED, Some(html), false).said;
        assert_eq!(
            said.unwrap(),
            format!("相手に断られました：{html}"),
            "文字のまま"
        );
        for empty in [None, Some(""), Some("  ")] {
            let said = look(queued_states::REJECTED, empty, false).said;
            assert_eq!(said.as_deref(), Some("相手に断られました。"));
        }
    }

    #[test]
    fn a_lost_message_says_why_only_when_the_name_is_known() {
        let said = |reason| {
            let said = look(queued_states::UNKNOWN, reason, false).said.unwrap();
            assert!(said.ends_with("届いたか分かりません。"), "{said}");
            said
        };
        assert!(said(Some(queued_reasons::SERVICE_STOPPED)).contains("サービスが止まった"));
        assert!(said(Some(queued_reasons::EXECUTOR_GONE)).contains("プロセスがいなくなった"));
        assert!(said(Some(queued_reasons::EXECUTOR_ELSEWHERE)).contains("別の PC"));
        for unnamed in [None, Some(""), Some("moon_phase")] {
            assert_eq!(said(unnamed), "届いたか分かりません。");
        }
    }

    #[test]
    fn only_taking_back_is_left_when_the_conversation_is_over() {
        for state in [
            None,
            Some(queued_states::REJECTED),
            Some(queued_states::UNKNOWN),
            Some("paused_by_peer"),
        ] {
            let left = Look::of(&message(state, None), true);
            assert_eq!(buttons(&left), (false, true, None), "{state:?}");
            let told = left.said.unwrap_or_default();
            assert_eq!(
                told.contains("会話に出ていれば届いています"),
                state == Some(queued_states::UNKNOWN)
            );
            let note = note(&[message(state, None)], true).unwrap();
            assert!(note.contains("取り消してください"), "{note}");
        }
        // 返事を待っている文は、終わった会話でも取り消せない。
        assert!(!look(queued_states::SENDING, None, true).has_actions());
        let note = note(&[message(Some(queued_states::SENDING), None)], true).unwrap();
        assert!(!note.contains("取り消し"), "{note}");
    }

    #[test]
    fn the_note_says_what_the_rest_waits_for() {
        let with = |state| note(&[message(None, None), message(Some(state), None)], false);
        assert!(with(queued_states::SENDING).unwrap().starts_with("返事が"));
        let rejected = with(queued_states::REJECTED).unwrap();
        assert!(rejected.contains("書き直すか"));
        let unknown = with(queued_states::UNKNOWN).unwrap();
        assert!(!unknown.contains("書き直"), "{unknown}");
        assert!(with("paused_by_peer").is_some());
    }

    fn counted() -> impl FnMut() -> IdempotencyKey {
        let mut count = 0;
        move || {
            count += 1;
            IdempotencyKey(format!("k{count}"))
        }
    }

    #[test]
    fn a_press_after_an_unclear_result_uses_the_same_key() {
        let mut next = counted();
        let mut keys = ResendKeys::default();
        let (a, b) = (QueuedMessageId("a".into()), QueuedMessageId("b".into()));
        let unclear = [
            ClientError::Offline("切れた".into()),
            ClientError::Decode("途中まで".into()),
        ];
        for failure in unclear {
            assert_eq!(keys.key_for(&a, &mut next).0, "k1");
            let said = keys.settle(&a, &Err::<(), _>(failure)).unwrap();
            // 届いているかもしれないので、送れなかったとは言わない。
            assert!(said.starts_with("もう一度送れたか分かりません"), "{said}");
        }
        assert_eq!(keys.key_for(&a, &mut next).0, "k1");
        // 別の行は別の鍵。
        assert_eq!(keys.key_for(&b, &mut next).0, "k2");
        assert_eq!(keys.settle(&a, &Ok(())), None);
        assert_eq!(keys.key_for(&a, &mut next).0, "k3");
        assert_eq!(keys.key_for(&b, &mut next).0, "k2");
    }

    #[test]
    fn a_refusal_to_send_again_is_told_as_the_service_wrote_it() {
        let mut keys = ResendKeys::default();
        let id = QueuedMessageId("q1".into());
        for (hint, text) in [
            (ApiErrorHint::RetryLater, "準備中なので、今は送り直せない"),
            (ApiErrorHint::NewSession, "このセッションは再開できない"),
        ] {
            let refused = ApiError::new(ApiErrorKind::Conflict, text).with_hint(hint);
            let said = keys.settle(&id, &Err::<(), _>(ClientError::Api(refused)));
            assert_eq!(said.unwrap(), format!("もう一度送れませんでした：{text}"));
        }
    }

    #[test]
    fn a_key_is_forgotten_once_the_mark_is_gone() {
        let mut next = counted();
        let mut keys = ResendKeys::default();
        let id = QueuedMessageId("q1".into());
        keys.key_for(&id, &mut next);
        // まだ印がある：前の要求は届いていないかもしれない。
        keys.forget_sent(&[message(Some(queued_states::UNKNOWN), None)]);
        assert_eq!(keys.key_for(&id, &mut next).0, "k1");
        // 応答は届かなかったが、送り直しは済んでいた。
        for (n, taken) in [None, Some(queued_states::SENDING)].into_iter().enumerate() {
            keys.forget_sent(&[message(taken, None)]);
            assert_eq!(keys.key_for(&id, &mut next).0, format!("k{}", n + 2));
        }
        keys.forget_sent(&[]);
        assert_eq!(keys.key_for(&id, &mut next).0, "k4");
    }

    /// サービスが読む道のりと本文。
    #[test]
    fn the_request_carries_only_the_key() {
        let id = QueuedMessageId("q 1".into());
        assert_eq!(queue_paths::resend(&id), "/v2/queued-messages/q%201/resend");
        let idempotency_key = ResendKeys::default().key_for(&id, counted());
        let body = serde_json::to_string(&ResendQueuedMessageRequest { idempotency_key });
        assert_eq!(body.unwrap(), r#"{"idempotency_key":"k1"}"#);
    }
}
