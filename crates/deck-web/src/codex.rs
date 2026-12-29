//! Codex の会話（#90）の見せ方と、できること。文と決まりだけを置く。描くのは `view/codex.rs` と `view/session.rs`。
//!
//! 文は長いので、後から読む会話と作業の画面からだけ使う（最初に読む分を増やさない）。断る・断らないは、いつもサービスが
//! 決め直す。

use deck_api::{
    AgentSession, BindingTarget, CodexView, IdempotencyKey, ProjectId, Provider, SessionId,
    SessionRole, SessionState, StartSessionRequest,
};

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

/// 終わる途中の Codex の状態。
pub const ENDING_LABEL: &str = "終わらせている途中";

/// 会話の状態。Codex の `Interrupted` は、終わる途中だけ（ターンの中断では、手が空いた状態に戻る）。
pub fn state_label(session: &AgentSession) -> &'static str {
    match (session.provider, session.state) {
        (Provider::Codex, SessionState::Interrupted) => ENDING_LABEL,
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
            "前の Deck が動かしていた Codex なので、続きを送れません。終わったと確かめられたら、作業の画面から新しい会話を始められます。長く続くときは、PC を再起動すると確かめられます。"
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
        "今の作業は途中で止まり、開いている確認は閉じます。今のターンだけ止めるなら「中断」を使ってください（すぐに止まらなければ、会話ごと終わります）。",
    );
    let always = [
        "終わらせると、この会話の続きはできません。記録と、作業フォルダの変更は残ります。渡していない文は、渡しません。",
        // 見張りは、利用者が終わらせたのかを見ない。
        // 取り込み待ちの間は、bot の開始を待たせる。
        "Codex の変更があれば、取り込むか捨てるまで（7日まで）待ちます。なければ、bot が Claude で始め直すことがあります。",
    ];
    busy.into_iter().chain(always).collect()
}

/// 終わらせるよう頼んで失敗した時に出す文。`now` は、その後に取り直した会話。前のプロセスが残っていると断られても、
/// 終わる途中に入っていれば、頼んだとおりになっている。応答を受け取れず（`lost`）、取り直せもしないなら、言い切らない。
pub fn close_failure(
    failure: &impl std::fmt::Display,
    lost: bool,
    now: Option<&AgentSession>,
) -> Option<String> {
    match now {
        Some(now) if chat::codex_over(now) => None,
        None if lost => Some(format!(
            "終わらせられたか分かりません。つながると、この会話の状態で分かります：{failure}"
        )),
        _ => Some(format!("終わらせられませんでした：{failure}")),
    }
}

/// 前の Codex が作業フォルダに残っているかもしれないので、起こせない Claude の会話に出す1行。
pub fn held_note(codex: Option<&CodexView>, session: &SessionId) -> Option<&'static str> {
    codex?.held.contains(session).then_some(
        "この会話の作業フォルダを使っていた Codex が、まだ終わったと確かめられないので、続けられません。確かめられたら続けます。長く続くときは、PC を再起動すると確かめられます。",
    )
}

/// Codex で始める前に見せること。
pub const START_NOTES: [&str; 9] = [
    "Codex は専用の写しの中だけで動き、確認のカードは出ません。写しの中では聞かずに書いて動かし、外のことは、聞くこともできません。",
    "差分を見るには、この会話を終わらせます。終わらせた後は、同じ会話で続けて直させられません。直させたいときは、取り込んで commit してから、新しく始めてください。",
    "終わらせた後、取り込むか捨てるまで（最長7日）、この作業は bot が自動では進めません。自分で始めることはできます。",
    "できたものは、差分を見て「取り込む」で受け取ります。commit・push・PR は、その後に Claude か自分でします。",
    "通信がないので、依存の取り寄せが要る企画では、テストやビルドが動かないことがあります。",
    "取り込んだものは、commit するまで、次の Codex には見えません。",
    "同時に動かせる Codex の会話は1つだけです。使い終わったら「この会話を終わらせる」を押してください。",
    "Deck の更新や再起動で、この会話は終わります。続きはできません。",
    "モデルと推論の強さは選べません。企画のハーネスや MCP など、Claude 用の設定は使いません。",
];

/// 写しに入らない（commit していない）変更の数を言う1行。
pub fn uncommitted_note(counted: Result<usize, String>) -> String {
    match counted {
        Ok(0) => "作業フォルダに、commit していない変更はありません。".into(),
        Ok(n) => format!(
            "作業フォルダの commit していない変更 {n} 件は、写しに入りません（Codex には見えません）。"
        ),
        Err(why) => format!("commit していない変更の数は、数えられませんでした：{why}"),
    }
}

/// 作業の画面に出す、Codex で始める口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// 何も出さない（設定で入れていない Deck か、使ってよい企画でない）。
    Hidden,
    /// まだ使えないわけの1行だけ。
    Refused(String),
    /// 「Codex で始める」のボタン。
    Button,
}

/// 始める先の企画。Codex では、作業のほかからは始められない。
pub fn project_of(target: &BindingTarget) -> Option<&ProjectId> {
    match target {
        BindingTarget::Work(work) => Some(&work.project),
        BindingTarget::Project(_) | BindingTarget::Track(_) => None,
    }
}

/// `project` は、始めようとしている作業の企画。
pub fn offer(codex: Option<&CodexView>, project: Option<&ProjectId>) -> Offer {
    match codex {
        None => Offer::Hidden,
        Some(view) => match &view.refused {
            Some(why) => Offer::Refused(format!("Codex は、まだ使えません：{why}")),
            None if project.is_some_and(|project| view.projects.contains(project)) => Offer::Button,
            None => Offer::Hidden,
        },
    }
}

/// 今は始められないわけ。会話への行き先を文の途中に置く。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub before: &'static str,
    /// 行き先の会話と、その名前。
    pub to: Option<(SessionId, String)>,
    pub after: &'static str,
}

/// 押せる口があっても、今は始められないなら、そのわけ。先に当たったもの1つ。
pub fn blocked(codex: Option<&CodexView>, sessions: &[AgentSession]) -> Option<Blocked> {
    let guards = codex.map_or(&[][..], |view| &view.guards);
    if guards.iter().any(|guard| guard.ending) {
        return Some(Blocked {
            before: "前の Codex を終わらせている途中です。少し待つと始められます。",
            to: None,
            after: "",
        });
    }
    let link = |id: &SessionId| {
        let found = sessions.iter().find(|session| session.id == *id);
        let name = found.and_then(|session| session.name.clone());
        Some((id.clone(), name.unwrap_or_else(|| "作業用の会話".into())))
    };
    if let Some(guard) = guards.first() {
        return Some(Blocked {
            before: "前の Codex（",
            to: link(&guard.session),
            after: "）が、まだ終わったと確かめられません。Deck が1分ごとに確かめ直しています。長く続くときは、PC を再起動すると確かめられます。",
        });
    }
    let open = sessions.iter().find(|session| is_open(session))?;
    Some(Blocked {
        before: "Codex の会話（",
        to: link(&open.id),
        after: "）が開いています。そこで続けるか、終わらせてください。",
    })
}

/// 断られた文を、新しい会話で始める口を出すか。Codex の会話の文は、Codex で始められる時だけ。ほかの相手に黙って替えない。
pub fn can_restart(
    from: Provider,
    codex: Option<&CodexView>,
    project: Option<&ProjectId>,
    sessions: &[AgentSession],
) -> bool {
    match from {
        Provider::ClaudeCode => true,
        Provider::Codex => {
            offer(codex, project) == Offer::Button && blocked(codex, sessions).is_none()
        }
    }
}

/// 会話を始める要求。Claude で始める時は、相手を書かない。
pub fn start_request(
    role: SessionRole,
    target: BindingTarget,
    prompt: Option<String>,
    provider: Provider,
    key: IdempotencyKey,
) -> StartSessionRequest {
    StartSessionRequest {
        role,
        target,
        prompt,
        model: None,
        effort: None,
        provider: (provider != Provider::ClaudeCode).then_some(provider),
        idempotency_key: key,
    }
}

/// 失敗や時間切れのあとに押し直しても2つ起動しないように、始められるまで覚えておく鍵。相手が違えば要求の中身も違うので、
/// 役割と相手の組で分ける。
#[derive(Debug, Default)]
pub struct StartKeys(Vec<(SessionRole, Provider, IdempotencyKey)>);

impl StartKeys {
    pub fn key_for(
        &mut self,
        role: SessionRole,
        provider: Provider,
        fresh: impl FnOnce() -> IdempotencyKey,
    ) -> IdempotencyKey {
        let known = self.0.iter().find(|(r, p, _)| (*r, *p) == (role, provider));
        if let Some((_, _, key)) = known {
            return key.clone();
        }
        let key = fresh();
        self.0.push((role, provider, key.clone()));
        key
    }

    pub fn started(&mut self, role: SessionRole, provider: Provider) {
        self.0.retain(|(r, p, _)| (*r, *p) != (role, provider));
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{CodexGuard, IssueNumber, ProjectId, RepoRef, WorkRef};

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
            (SessionState::Unknown, "確かめられたら", true),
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
            for lost in [false, true] {
                let told = close_failure(&failed, lost, Some(&now));
                assert_eq!(told.is_some(), is_open(&now), "{state:?}");
                assert!(told.is_none_or(|told| told.starts_with("終わらせられませんでした")));
            }
        }
        assert_eq!(
            close_failure(&failed, false, None).as_deref(),
            Some("終わらせられませんでした：まだ残っている")
        );
        let unknown = close_failure(&failed, true, None).unwrap();
        assert!(unknown.starts_with("終わらせられたか分かりません。"));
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

    fn named(id: &str, session: AgentSession) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            name: Some(format!("{id} の名前")),
            ..session
        }
    }

    fn guard(id: &str, ending: bool) -> CodexGuard {
        CodexGuard {
            session: SessionId(id.into()),
            ending,
        }
    }

    /// 文と、行き先。
    fn told(view: &CodexView, sessions: &[AgentSession]) -> Option<(String, Option<String>)> {
        let blocked = blocked(Some(view), sessions)?;
        let (to, name) = blocked.to.unzip();
        let text = [blocked.before, &name.unwrap_or_default(), blocked.after].concat();
        Some((text, to.map(|id| id.0)))
    }

    #[test]
    fn codex_is_offered_only_where_the_deck_has_it() {
        let (listed, other) = (ProjectId("p".into()), ProjectId("other".into()));
        assert_eq!(offer(None, Some(&listed)), Offer::Hidden);
        let ready = CodexView {
            projects: vec![listed.clone()],
            ..CodexView::default()
        };
        assert_eq!(offer(Some(&ready), Some(&listed)), Offer::Button);
        assert_eq!(offer(Some(&ready), Some(&other)), Offer::Hidden);
        assert_eq!(offer(Some(&ready), None), Offer::Hidden);
        let nowhere = CodexView::default();
        assert_eq!(offer(Some(&nowhere), Some(&listed)), Offer::Hidden);
        let view = CodexView {
            refused: Some("隔離の確認がない".into()),
            guards: vec![guard("g", false)],
            ..CodexView::default()
        };
        let why = "Codex は、まだ使えません：隔離の確認がない".to_owned();
        assert_eq!(offer(Some(&view), Some(&other)), Offer::Refused(why));
    }

    #[test]
    fn the_first_reason_that_applies_is_told() {
        let open = named("open", codex(SessionState::Idle));
        let left = named("left", codex(SessionState::Unknown));
        let sessions = [left, open];
        let view = |guards| CodexView {
            guards,
            ..CodexView::default()
        };
        let both = view(vec![guard("left", false), guard("x", true)]);
        let (text, to) = told(&both, &sessions).unwrap();
        assert!(
            text.starts_with("前の Codex を終わらせている途中です"),
            "{text}"
        );
        assert_eq!(to, None);

        let (text, to) = told(&view(vec![guard("left", false)]), &sessions).unwrap();
        assert!(text.starts_with("前の Codex（left の名前）が、まだ終わったと"));
        assert_eq!(to.as_deref(), Some("left"));
        // 一覧にない会話でも、行き先は出す。
        let (text, to) = told(&view(vec![guard("gone", false)]), &[]).unwrap();
        assert!(text.starts_with("前の Codex（作業用の会話）が"));
        assert_eq!(to.as_deref(), Some("gone"));

        let (text, to) = told(&view(Vec::new()), &sessions).unwrap();
        assert!(text.starts_with("Codex の会話（open の名前）が開いています。"));
        assert_eq!(to.as_deref(), Some("open"));
    }

    /// 枠を持っていない会話だけなら、始められる。サービスが枠のことで断っても、行き先は添えない。
    #[test]
    fn only_a_codex_that_goes_on_holds_the_slot() {
        let ready = CodexView::default();
        let mut idle = vec![observed(codex(SessionState::Working))];
        idle.extend(STATES.map(claude));
        let over = STATES.map(codex).into_iter();
        idle.extend(over.filter(|session| !is_open(session)));
        assert_eq!(blocked(Some(&ready), &idle), None);
        for state in STATES {
            let open = codex(state);
            let sessions = [open.clone()];
            assert_eq!(blocked(Some(&ready), &sessions).is_some(), is_open(&open));
        }
    }

    #[test]
    fn a_refused_text_starts_again_only_with_the_same_agent() {
        let project = ProjectId("p".into());
        let ready = CodexView {
            projects: vec![project.clone()],
            ..CodexView::default()
        };
        let elsewhere = CodexView::default();
        let refused = CodexView {
            refused: Some("x".into()),
            ..CodexView::default()
        };
        let ending = CodexView {
            guards: vec![guard("g", true)],
            ..ready.clone()
        };
        let open = [codex(SessionState::Working)];
        for (view, sessions, can) in [
            (None, &[][..], false),
            (Some(&refused), &[], false),
            (Some(&ending), &[], false),
            (Some(&elsewhere), &[], false),
            (Some(&ready), &open, false),
            (Some(&ready), &[], true),
        ] {
            assert_eq!(
                can_restart(Provider::Codex, view, Some(&project), sessions),
                can,
                "{view:?}"
            );
            assert!(can_restart(Provider::ClaudeCode, view, None, sessions));
        }
    }

    #[test]
    fn only_codex_is_named_in_a_request() {
        let target = BindingTarget::Work(WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(1),
        });
        let json = |prompt: Option<&str>, provider| {
            let key = IdempotencyKey("k".into());
            let prompt = prompt.map(Into::into);
            let request = start_request(SessionRole::Work, target.clone(), prompt, provider, key);
            serde_json::to_string(&request).unwrap()
        };
        let work = r#""target":{"kind":"work","data":{"project":"p","repo":{"owner":"o","name":"r"},"issue":1}}"#;
        // Codex を足す前と、1バイトも変えない。
        assert_eq!(
            json(None, Provider::ClaudeCode),
            format!(r#"{{"role":"work",{work},"idempotency_key":"k"}}"#)
        );
        let codex = json(Some("続き"), Provider::Codex);
        let codex: serde_json::Value = serde_json::from_str(&codex).unwrap();
        assert_eq!(codex["provider"], "codex");
        assert_eq!(codex["prompt"], "続き");
        assert!(codex.get("model").is_none() && codex.get("effort").is_none());
    }

    #[test]
    fn each_agent_keeps_its_own_key_until_it_starts() {
        let mut keys = StartKeys::default();
        let mut made = 0;
        let mut key = |keys: &mut StartKeys, role, provider| {
            keys.key_for(role, provider, || {
                made += 1;
                IdempotencyKey(format!("k{made}"))
            })
            .0
        };
        let (work, chat) = (SessionRole::Work, SessionRole::Chat);
        let (claude, codex) = (Provider::ClaudeCode, Provider::Codex);
        assert_eq!(key(&mut keys, work, claude), "k1");
        assert_eq!(key(&mut keys, work, codex), "k2");
        assert_eq!(key(&mut keys, chat, claude), "k3");
        assert_eq!(key(&mut keys, work, codex), "k2");
        keys.started(work, codex);
        assert_eq!(key(&mut keys, work, claude), "k1");
        assert_eq!(key(&mut keys, work, codex), "k4");
    }
}
