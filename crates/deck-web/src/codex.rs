//! Codex の会話（#90）の見せ方と、できること。文と決まりだけを置く。描くのは `view/codex.rs` と `view/session.rs`。
//!
//! 文は長いので、後から読む会話と作業の画面からだけ使う（最初に読む分を増やさない）。断る・断らないは、いつもサービスが
//! 決め直す。

use deck_api::{AgentSession, CodexView, Provider, SessionId, SessionState};

use crate::chat;

/// 会話の相手の名前。
pub fn agent_name(provider: Provider) -> &'static str {
    match provider {
        Provider::ClaudeCode => "Claude",
        Provider::Codex => "Codex",
    }
}

/// 会話の事柄の先頭に足す印。Claude には足さない。
pub fn tag(provider: Provider) -> Option<&'static str> {
    (provider == Provider::Codex).then(|| agent_name(provider))
}

/// 会話の状態。Codex の `Interrupted` は、終わる途中だけ（ターンの中断では、手が空いた状態に戻る）。
pub fn state_label(session: &AgentSession) -> &'static str {
    match (session.provider, session.state) {
        (Provider::Codex, SessionState::Interrupted) => "終わらせている途中",
        (_, state) => chat::state_label(state),
    }
}

/// 続きを送れて、使い終わったら終わらせる Codex の会話か。観測しているだけのものは、Deck の Codex ではない。
pub fn is_open(session: &AgentSession) -> bool {
    session.provider == Provider::Codex && chat::can_operate(session) && !chat::codex_over(session)
}

/// 会話の見出しの下に、いつも出しておく1行。
pub fn standing_note(session: &AgentSession) -> Option<&'static str> {
    is_open(session).then_some("Codex の会話です。Deck の更新や再起動で終わり、続きはできません。")
}

/// 入力欄を閉じるわけ。書けるなら `None`。
pub fn closed_note(session: &AgentSession) -> Option<&'static str> {
    let over = match session.provider {
        Provider::ClaudeCode => chat::is_ended(session.state),
        Provider::Codex => chat::codex_over(session),
    };
    over.then_some(match (session.provider, session.state) {
        (Provider::ClaudeCode, _) => {
            "このセッションは終わっているので、送れません。続けるときは fork してください。"
        }
        (Provider::Codex, SessionState::Interrupted) => {
            "この会話は、終わらせている途中なので、送れません。"
        }
        (Provider::Codex, SessionState::Unknown) => {
            "前の Deck が動かしていた Codex なので、続きを送れません。続けるときは、作業の画面から新しい会話を始めてください。"
        }
        (Provider::Codex, _) => {
            "このセッションは終わっているので、送れません。続けるときは、作業の画面から新しい会話を始めてください。"
        }
    })
}

/// 溜めたレビューを送れないわけ。
pub fn review_closed_note(session: &AgentSession) -> Option<&'static str> {
    let note = closed_note(session)?;
    Some(match session.provider {
        Provider::ClaudeCode => "このセッションは終わっているので送れません。",
        Provider::Codex => note,
    })
}

/// 入力欄の読み上げ名と、空のときに出す文。
pub fn field_text(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::ClaudeCode => (
            "Claude に送る文",
            "Claude に送る文（Markdown。Ctrl+Enter で送信）",
        ),
        Provider::Codex => (
            "Codex に送る文",
            "Codex に送る文（Markdown。Ctrl+Enter で送信）",
        ),
    }
}

/// 「今すぐ伝える」を出すか。Codex には割り込む渡し方がなく、ふつうに並ぶだけ。
pub fn can_tell_now(session: &AgentSession) -> bool {
    session.provider != Provider::Codex && chat::can_tell_now(session.state)
}

/// 「この会話を終わらせる」の確かめに出す文。
pub fn close_notes(state: SessionState) -> Vec<&'static str> {
    let busy = chat::is_busy(state).then_some(
        "今の作業は途中で止まり、開いている確認は閉じます。今のターンだけ止めるなら「中断」を使ってください。",
    );
    let always = [
        "終わらせると、この会話の続きはできません。記録と、作業フォルダの変更は残ります。渡していない文は、渡しません。",
        // 見張りは、利用者が終わらせたのかを見ない。
        "Track が作業中のままなら、bot が Claude で始め直すことがあります。",
    ];
    busy.into_iter().chain(always).collect()
}

/// 終わらせるよう頼んで失敗した時に出す文。`now` は、その後に取り直した会話。前のプロセスが残っていると断られても、
/// 終わる途中に入っていれば、頼んだとおりになっている。
pub fn close_failure(
    failure: &impl std::fmt::Display,
    now: Option<&AgentSession>,
) -> Option<String> {
    (!now.is_some_and(chat::codex_over)).then(|| format!("終わらせられませんでした：{failure}"))
}

/// 前の Codex が作業フォルダに残っているかもしれないので、起こせない Claude の会話に出す1行。
pub fn held_note(codex: Option<&CodexView>, session: &SessionId) -> Option<&'static str> {
    codex?.held.contains(session).then_some(
        "この会話の作業フォルダを使っていた Codex が、まだ終わったと確かめられないので、続けられません。確かめられたら続けます。長く続くときは、PC を再起動すると確かめられます。",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [SessionState; 9] = [
        SessionState::Queued,
        SessionState::Working,
        SessionState::WaitingPermission,
        SessionState::WaitingInput,
        SessionState::Idle,
        SessionState::Interrupted,
        SessionState::Done,
        SessionState::Failed,
        SessionState::Unknown,
    ];

    fn session(provider: Provider, state: SessionState) -> AgentSession {
        serde_json::from_value(serde_json::json!({
            "id": "s", "provider": provider, "state": state, "freshness": "fresh", "role": "work",
            "ownership": { "kind": "owned", "data": { "pid": 1 } }, "host": "h",
        }))
        .unwrap()
    }

    fn observed(mut session: AgentSession) -> AgentSession {
        let ownership = serde_json::json!({ "kind": "external", "data": { "source": "hook" } });
        session.ownership = serde_json::from_value(ownership).unwrap();
        session
    }

    fn claude(state: SessionState) -> AgentSession {
        session(Provider::ClaudeCode, state)
    }

    fn codex(state: SessionState) -> AgentSession {
        session(Provider::Codex, state)
    }

    /// Claude の会話の文と、できることは、Codex を足す前と同じ。
    #[test]
    fn a_claude_conversation_looks_as_before() {
        assert_eq!(agent_name(Provider::ClaudeCode), "Claude");
        assert_eq!(tag(Provider::ClaudeCode), None);
        assert_eq!(
            field_text(Provider::ClaudeCode),
            (
                "Claude に送る文",
                "Claude に送る文（Markdown。Ctrl+Enter で送信）"
            )
        );
        for state in STATES {
            let session = claude(state);
            assert_eq!(state_label(&session), chat::state_label(state));
            assert_eq!(can_tell_now(&session), state == SessionState::Working);
            assert!(!is_open(&session), "{state:?}");
            assert_eq!(standing_note(&session), None);
            let ended = matches!(state, SessionState::Done | SessionState::Failed);
            assert_eq!(
                closed_note(&session),
                ended.then_some(
                    "このセッションは終わっているので、送れません。続けるときは fork してください。"
                ),
                "{state:?}"
            );
            assert_eq!(
                review_closed_note(&session),
                ended.then_some("このセッションは終わっているので送れません。")
            );
        }
        assert_eq!(state_label(&claude(SessionState::Interrupted)), "中断");
    }

    #[test]
    fn a_codex_conversation_names_codex() {
        assert_eq!(agent_name(Provider::Codex), "Codex");
        assert_eq!(tag(Provider::Codex), Some("Codex"));
        let (label, placeholder) = field_text(Provider::Codex);
        assert_eq!(label, "Codex に送る文");
        assert!(placeholder.starts_with(label) && placeholder.contains("Ctrl+Enter で送信"));
        for state in STATES {
            let session = codex(state);
            assert!(!can_tell_now(&session), "{state:?}");
            let ending = state == SessionState::Interrupted;
            let label = chat::state_label(state);
            let label = if ending {
                "終わらせている途中"
            } else {
                label
            };
            assert_eq!(state_label(&session), label);
        }
    }

    /// 終わらせるボタンと、いつもの1行は、続きを送れる間だけ。
    #[test]
    fn only_an_open_codex_can_be_closed() {
        for state in STATES {
            let open = !matches!(
                state,
                SessionState::Interrupted
                    | SessionState::Done
                    | SessionState::Failed
                    | SessionState::Unknown
            );
            let session = codex(state);
            assert_eq!(is_open(&session), open, "{state:?}");
            assert_eq!(standing_note(&session).is_some(), open, "{state:?}");
            assert_eq!(closed_note(&session).is_none(), open, "{state:?}");
            assert!(!is_open(&observed(session)), "{state:?}");
        }
    }

    #[test]
    fn a_closed_codex_says_why_nothing_can_be_sent() {
        for (state, why, next) in [
            (SessionState::Interrupted, "終わらせている途中", false),
            (SessionState::Unknown, "前の Deck が動かしていた", true),
            (SessionState::Done, "終わっている", true),
            (SessionState::Failed, "終わっている", true),
        ] {
            let session = codex(state);
            let note = closed_note(&session).unwrap();
            assert!(note.contains(why) && !note.contains("fork"), "{note}");
            assert_eq!(note.contains("作業の画面から新しい会話"), next, "{note}");
            assert_eq!(review_closed_note(&session), Some(note));
        }
    }

    #[test]
    fn closing_warns_about_the_work_in_hand() {
        for state in STATES {
            let notes = close_notes(state);
            let busy = matches!(
                state,
                SessionState::Queued
                    | SessionState::Working
                    | SessionState::WaitingPermission
                    | SessionState::WaitingInput
            );
            assert_eq!(notes.len(), 2 + usize::from(busy), "{state:?}");
            assert_eq!(notes[0].contains("途中で止まり"), busy, "{state:?}");
            let [end, track] = notes[notes.len() - 2..] else {
                unreachable!()
            };
            assert!(end.contains("続きはできません") && end.contains("渡していない文"));
            assert!(track.contains("bot が Claude で始め直す"));
        }
    }

    #[test]
    fn a_close_that_took_effect_is_not_a_failure() {
        let failed = "まだ残っている";
        for state in STATES {
            let now = codex(state);
            let told = close_failure(&failed, Some(&now)).is_some();
            assert_eq!(told, is_open(&now), "{state:?}");
        }
        assert_eq!(
            close_failure(&failed, None).as_deref(),
            Some("終わらせられませんでした：まだ残っている")
        );
    }

    #[test]
    fn only_a_held_conversation_waits_for_codex() {
        let id = |id: &str| SessionId(id.into());
        let view = CodexView {
            held: vec![id("s")],
            ..CodexView::default()
        };
        assert!(held_note(Some(&view), &id("s")).is_some());
        assert_eq!(held_note(Some(&view), &id("other")), None);
        assert_eq!(held_note(Some(&CodexView::default()), &id("s")), None);
        assert_eq!(held_note(None, &id("s")), None);
    }
}
