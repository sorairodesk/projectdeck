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

    /// 書き直している間に一覧から消えた、Codex の会話の文（[`left_behind`]）。`last` は最後に見た行。返事を待っていた
    /// 文なら渡し終わっている。そうでなければ、間に渡ったのか、ほかの画面で取り消したのかは分からない。
    fn left(last: &QueuedMessage) -> Self {
        let (chip, said) = match last.state.as_deref() {
            Some(queued_states::SENDING) => (
                "渡しました",
                "もう渡しました。この書き直しは保存できません。",
            ),
            _ => (
                "順番待ちにない",
                "もう渡したか、ほかの画面で取り消しました。この書き直しは保存できません。",
            ),
        };
        Self {
            chip,
            said: Some(said.into()),
            edit: false,
            cancel: false,
            resend: None,
        }
    }

    /// 出している行 `id` の、今の見せ方。`left` は [`left_behind`] の答え。一覧になければ `None`（行はもうすぐ消える）。
    pub fn now(
        shown: &[QueuedMessage],
        id: &QueuedMessageId,
        over: bool,
        left: Option<&QueuedMessageId>,
    ) -> Option<Self> {
        let message = shown.iter().find(|m| m.id == *id)?;
        Some(if left == Some(id) {
            Self::left(message)
        } else {
            Self::of(message, over)
        })
    }

    /// 押せるものがあるか。
    pub fn has_actions(&self) -> bool {
        self.edit || self.cancel || self.resend.is_some()
    }
}

/// 行が同じかを決めるキー。印とわけは入れない。入れると、書き直している間に渡ったときに欄が作り直され、焦点と
/// 変換中の文字が落ちる。印の見せ方は、[`Look::now`] が行の中で変える。
pub fn row_key(message: &QueuedMessage) -> (QueuedMessageId, String) {
    (message.id.clone(), message.text.clone())
}

/// 書き直している間に、取り直した一覧から消えた文（画面には [`crate::outbox::keep_editing`] が残す）。Claude の会話では、
/// 残した行を今までどおりに見せるので、いつも `None`。
pub fn left_behind(
    fresh: &[QueuedMessage],
    editing: Option<&QueuedMessageId>,
    codex: bool,
) -> Option<QueuedMessageId> {
    editing
        .filter(|id| codex && !fresh.iter().any(|m| m.id == **id))
        .cloned()
}

/// 出している行のうち、まだ順番待ちにある文。
pub fn waiting<'a>(
    shown: &'a [QueuedMessage],
    left: Option<&'a QueuedMessageId>,
) -> impl Iterator<Item = &'a QueuedMessage> {
    shown.iter().filter(move |m| left != Some(&m.id))
}

/// 全体の版が進んだときに、一覧を取り直すか。空の一覧は、続きを送れる Codex の会話でだけ取り直す。ほかの画面から
/// 送って断られた文は、利用者が決めるまで残って後ろを止めるので、見せないと気づけない。
pub fn rereads(empty: bool, codex: bool, over: bool) -> bool {
    !empty || (codex && !over)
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
pub fn note<'a>(
    messages: impl IntoIterator<Item = &'a QueuedMessage>,
    over: bool,
) -> Option<&'static str> {
    // 1つの送り先に印は1つまで（印のある間は、後ろも前も渡さない）。
    let state = messages.into_iter().find_map(|m| m.state.as_deref());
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
    /// 次にまた断られたときの送り直しが、前の要求の再送と見なされて何も起きない。印が外れた間を見られなければ、二重に
    /// 送らないよう鍵を残し、何も起きなかったことは [`Resent`] が知らせる。
    pub fn forget_sent(&mut self, fresh: &[QueuedMessage]) {
        self.0.retain(|id, _| {
            fresh
                .iter()
                .any(|m| m.id == *id && Look::of(m, false).resend.is_some())
        });
    }
}

/// 「もう一度送る」が受け付けられた後の確かめ。後に頼んだ一覧でも同じ印のままなら、また断られたか、前の要求の再送と
/// 見なされて何も起きていないので、うまくいったように見せない。
#[derive(Debug, Default)]
pub struct Resent(Option<(QueuedMessage, u64)>);

impl Resent {
    /// 受け付けられた。`before` は押したときの行、`from` はこれから頼む一覧の番号（[`crate::outbox::Fetches::upcoming`]）。
    pub fn accepted(&mut self, before: Option<QueuedMessage>, from: u64) {
        self.0 = before.map(|before| (before, from));
    }

    /// 番号 `ticket` の一覧を当てるときに呼ぶ。同じ印のままなら、知らせる文を返す。受け付けられる前に頼んだ一覧では
    /// 決めない。
    pub fn check(&mut self, ticket: u64, fresh: &[QueuedMessage]) -> Option<&'static str> {
        let (before, _) = self.0.take_if(|(_, from)| ticket >= *from)?;
        let now = fresh.iter().find(|m| m.id == before.id)?;
        if now.state != before.state {
            return None;
        }
        match now.state.as_deref()? {
            queued_states::REJECTED => Some(
                "もう一度送りましたが、まだ断られたままです。送るなら、もう一度押してください。",
            ),
            queued_states::UNKNOWN => Some(
                "もう一度送りましたが、まだ届いたか分からないままです。会話を見てから決めてください。",
            ),
            _ => None,
        }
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

    #[test]
    fn a_row_stays_the_same_while_its_mark_changes() {
        let plain = message(None, None);
        let now = |shown: &[QueuedMessage]| Look::now(shown, &plain.id, false, None);
        assert_eq!(
            now(std::slice::from_ref(&plain)),
            Some(Look::of(&plain, false))
        );
        for (state, reason) in [
            (queued_states::SENDING, None),
            (queued_states::REJECTED, Some("上限です")),
            (
                queued_states::UNKNOWN,
                Some(queued_reasons::SERVICE_STOPPED),
            ),
        ] {
            let marked = message(Some(state), reason);
            assert_eq!(row_key(&marked), row_key(&plain), "{state}");
            // 行は同じまま、見せ方だけが今の印になる。
            assert_eq!(now(&[marked]), Some(look(state, reason, false)), "{state}");
        }
        assert_eq!(now(&[]), None);
        let mut rewritten = plain.clone();
        rewritten.text = "直した".into();
        assert_ne!(row_key(&rewritten), row_key(&plain));
    }

    #[test]
    fn a_message_handed_over_while_rewritten_is_not_shown_as_waiting() {
        let id = QueuedMessageId("q1".into());
        let left = left_behind(&[], Some(&id), true);
        assert_eq!(left.as_ref(), Some(&id));
        for state in [
            None,
            Some(queued_states::SENDING),
            Some(queued_states::REJECTED),
        ] {
            let kept = crate::outbox::keep_editing(&[message(state, None)], vec![], Some(&id));
            for over in [false, true] {
                let look = Look::now(&kept, &id, over, left.as_ref()).unwrap();
                assert_eq!(buttons(&look), (false, false, None));
                let said = look.said.unwrap();
                assert!(said.starts_with("もう渡し"), "{said}");
                assert!(!said.contains("返事を待って"), "{said}");
                // 取り消されたのかもしれないときは、渡したと言い切らない。
                let sure = state == Some(queued_states::SENDING);
                assert_eq!(said.starts_with("もう渡しました。"), sure, "{said}");
            }
            // 残した行を数えず、「返事が来るまで」とも言わない。
            assert_eq!(waiting(&kept, left.as_ref()).count(), 0);
            assert_eq!(note(waiting(&kept, left.as_ref()), false), None);
        }
        // 一覧にまだある文と、書き直していない文。
        let shown = [message(Some(queued_states::SENDING), None)];
        assert_eq!(left_behind(&shown, Some(&id), true), None);
        assert_eq!(left_behind(&[], None, true), None);
        assert_eq!(waiting(&shown, None).count(), 1);
        // Claude の会話では、残した行を今までどおりに見せる。
        assert_eq!(left_behind(&[], Some(&id), false), None);
    }

    #[test]
    fn an_empty_list_is_read_again_only_for_a_live_codex() {
        let read: Vec<_> = [(false, false), (true, false), (true, true), (false, true)]
            .map(|(codex, over)| rereads(true, codex, over))
            .into();
        assert_eq!(read, [false, true, false, false]);
        for (codex, over) in [(false, false), (true, false), (true, true)] {
            assert!(rereads(false, codex, over));
        }
    }

    #[test]
    fn a_resend_that_changed_nothing_is_told() {
        let rejected = || message(Some(queued_states::REJECTED), Some("上限です"));
        let unknown = || message(Some(queued_states::UNKNOWN), None);
        let after = |before: QueuedMessage, fresh: &[QueuedMessage]| {
            let mut resent = Resent::default();
            resent.accepted(Some(before), 4);
            // 受け付けられる前に頼んだ一覧には、印がまだ付いている。
            assert_eq!(resent.check(3, &[rejected()]), None);
            let said = resent.check(5, fresh);
            assert_eq!(resent.check(6, fresh), None, "1度だけ言う");
            said
        };
        let said = after(rejected(), &[rejected()]).unwrap();
        assert!(said.contains("断られたまま"), "{said}");
        let said = after(unknown(), &[unknown()]).unwrap();
        assert!(said.contains("届いたか分からないまま"), "{said}");
        for moved in [
            &[][..],
            &[message(None, None)],
            &[message(Some(queued_states::SENDING), None)],
            &[unknown()],
        ] {
            assert_eq!(after(rejected(), moved), None);
        }
        assert_eq!(Resent::default().check(1, &[rejected()]), None);
        // これから頼む一覧から見る。
        let mut fetches = crate::outbox::Fetches::default();
        let before = fetches.ask();
        let from = fetches.upcoming();
        assert!(before < from);
        assert_eq!(fetches.ask(), from);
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
