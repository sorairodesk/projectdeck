//! 開いている会話の状態と、画面に出す判断。ブラウザに触れないので、そのまま試験できる。

use crate::cards::ago;
use crate::sort::SmallSort;
use std::collections::BTreeMap;
use std::sync::Arc;

use deck_api::{
    AgentConfigUse, AgentSession, AttentionItem, BindingTarget, ContentBlock, ConversationMessage,
    DeckEvent, Freshness, LaunchStamp, LimitWaiting, MessagePage, PausedHold, Provider, SessionId,
    SessionRole, SessionState, StateSnapshot, Timestamp, WaitHold, WorkBinding, WorkRef,
};

/// 一度に取る発言の数。
pub const PAGE_LIMIT: u32 = 50;

/// 返答の途中経過。届いた分をつないで出し、発言が届いたら消す。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Partial {
    turn: Option<String>,
    text: String,
}

/// 開いている1つの会話。画面を開いていないときは、何も持たない。
#[derive(Debug, Default)]
pub struct Chat {
    session: Option<SessionId>,
    /// `seq` の順の発言。
    messages: BTreeMap<u32, Arc<ConversationMessage>>,
    has_older: bool,
    loaded: bool,
    partial: Option<Partial>,
    /// 取り直しが要る回数。増えたら、画面が最新のページを取り直す。
    stale: u32,
}

impl Chat {
    /// この会話を開く。前の会話の中身は捨てる。
    pub fn open(&mut self, session: SessionId) {
        *self = Self {
            session: Some(session),
            stale: self.stale,
            ..Self::default()
        };
    }

    pub fn is(&self, session: &SessionId) -> bool {
        self.session.as_ref() == Some(session)
    }

    pub fn messages(&self) -> impl Iterator<Item = &Arc<ConversationMessage>> {
        self.messages.values()
    }

    /// 最初のページを受け取ったか。
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn has_older(&self) -> bool {
        self.has_older
    }

    /// 前のページを取るときのカーソル。
    pub fn oldest(&self) -> Option<u32> {
        self.messages.keys().next().copied()
    }

    pub fn partial(&self) -> Option<&str> {
        self.partial.as_ref().map(|p| p.text.as_str())
    }

    /// 省データへ切り替えると途中経過が届かなくなるので、出している分を消す。
    pub fn drop_partial(&mut self) {
        self.partial = None;
    }

    pub fn stale(&self) -> u32 {
        self.stale
    }

    /// 出来事が抜けたかもしれないので、最新のページを取り直す。
    pub fn mark_stale(&mut self) {
        self.partial = None;
        self.stale = self.stale.wrapping_add(1);
    }

    /// 最新のページを取り込む。持っている発言と重ならないほど増えていたら、
    /// 間が抜けないように持ち直す。
    pub fn put_latest(&mut self, page: MessagePage) {
        if !self.is(&page.session) {
            return;
        }
        let newest = self.messages.keys().next_back().copied();
        let gap = self.loaded
            && page.has_more
            && matches!(
                (newest, page.messages.first()),
                (Some(newest), Some(first)) if first.seq > newest
            );
        if gap {
            self.messages.clear();
        }
        if gap || !self.loaded {
            self.has_older = page.has_more;
            self.loaded = true;
        }
        self.insert(page.messages);
    }

    /// 「これより前」のページを取り込む。
    pub fn put_older(&mut self, page: MessagePage) {
        if !self.is(&page.session) {
            return;
        }
        self.has_older = page.has_more;
        self.insert(page.messages);
    }

    fn insert(&mut self, messages: Vec<ConversationMessage>) {
        for message in messages {
            self.messages.insert(message.seq, Arc::new(message));
        }
    }

    /// ストリームの出来事を当てる。この会話が変わったら `true`。
    /// 途中経過の文字は版を進めずに届くので、版を見る前に呼ぶ。
    pub fn apply(&mut self, event: &DeckEvent) -> bool {
        match event {
            DeckEvent::MessageAppended(message) if self.is(&message.session) => {
                if message.role == deck_api::MessageRole::Assistant
                    && message.parent_tool_use_id.is_none()
                {
                    self.partial = None;
                }
                self.messages.insert(message.seq, Arc::new(message.clone()));
                true
            }
            DeckEvent::MessageDelta(delta) if self.is(&delta.session) => {
                let turn = delta.turn_id.as_ref().map(|t| t.0.clone());
                match &mut self.partial {
                    Some(partial) if partial.turn == turn => partial.text.push_str(&delta.text),
                    _ => {
                        self.partial = Some(Partial {
                            turn,
                            text: delta.text.clone(),
                        });
                    }
                }
                true
            }
            DeckEvent::TurnFinished(turn) if self.is(&turn.session) => {
                self.partial = None;
                true
            }
            // 観測しているだけのセッションは発言の出来事が出ないので、状態の変化で取り直す。
            DeckEvent::SessionUpdated(session)
                if self.is(&session.id) && !session.ownership.accepts_send() =>
            {
                self.stale = self.stale.wrapping_add(1);
                true
            }
            _ => false,
        }
    }
}

/// 送信欄と中断の操作を出すか。サービスが断るセッション（観測しているだけのもの、統括 dot）には出さない。
pub fn can_operate(session: &AgentSession) -> bool {
    session.ownership.accepts_send() && session.role != Some(SessionRole::Coordinator)
}

/// 処理の途中か順番待ちで、中断できる状態か。順番待ちの中断は、ためた発言を取り消す。
pub fn is_busy(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Queued
            | SessionState::Working
            | SessionState::WaitingPermission
            | SessionState::WaitingInput
    )
}

/// 「今すぐ伝える」（#487）を押せる状態か。割り込めるのは手を動かしている間だけで、許可や答えを待っている
/// 間と起こす順番を待っている間は、今までどおり順番待ちに入れる。
pub fn can_tell_now(state: SessionState) -> bool {
    state == SessionState::Working
}

/// 「今すぐ伝える」を押したあとの確かめに出す文。
pub const TELL_NOW_NOTE: &str = "今の手を止めて、この文を先に伝えます。作業の途中なら、書き込みや\
     コマンドを中断し、背後で動いているサブエージェントも止まります。順番待ちの文は消えず、このあとに渡します。";

/// 「今すぐ伝える」で押したのに、割り込めずに順番待ちに入ったときの知らせ。
pub const TELL_NOW_QUEUED: &str = "今は割り込めない状態だったので、順番待ちに入れました。今のターンの\
     あとに渡します。許可や答えを待っているときは、先にそれに答えてください。";

/// プロセスが終わっていて、続きを送れない状態か。
pub fn is_ended(state: SessionState) -> bool {
    matches!(state, SessionState::Done | SessionState::Failed)
}

/// もう続きを送れない Codex の会話か（終わった・中断した・前の実行のもの。#90）。サービスは、ここへの送り直しと
/// 断られた文の書き直しを断る。Claude の会話は、ためた文で起こし直せるので、いつも偽。
pub fn codex_over(session: &AgentSession) -> bool {
    session.provider == Provider::Codex
        && (is_ended(session.state)
            || matches!(
                session.state,
                SessionState::Interrupted | SessionState::Unknown
            ))
}

/// 再開できないセッションの代わりに始める新しいセッション（#342）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restart {
    pub role: SessionRole,
    /// 起動に渡す紐づけ先。作業フォルダはここから決まる。
    pub target: BindingTarget,
    /// 起動のあとで足す、元のセッションのほかの紐づけ先（Track の画面や bot から同じように見えるように）。
    pub also: Vec<BindingTarget>,
}

/// 送った文をサービスが断ったとき（`conflict`）に、代わりに始める新しいセッション（#342）。
/// 前の実行のセッション（`unknown`）か終わったセッションで、Deck が起動した作業用か会話用のものだけ。
/// 作業用は作業（Issue）に紐づけて始める（サービスは Track・企画だけの作業用を断る）。会話用は Track、
/// 作業、企画の順に選ぶ。紐づけがなければ `None`。
pub fn restart_target(session: &AgentSession, bindings: &[WorkBinding]) -> Option<Restart> {
    let role = session
        .role
        .filter(|role| *role != SessionRole::Coordinator)?;
    if !session.ownership.accepts_send() {
        return None;
    }
    if session.state != SessionState::Unknown && !is_ended(session.state) {
        return None;
    }
    let mut targets: Vec<&BindingTarget> = Vec::new();
    for binding in bindings
        .iter()
        .filter(|binding| binding.session == session.id)
    {
        if !targets.contains(&&binding.target) {
            targets.push(&binding.target);
        }
    }
    let rank = |target: &BindingTarget| match (role, target) {
        (SessionRole::Work, BindingTarget::Work(_)) => Some(0),
        (SessionRole::Work, _) => None,
        (_, BindingTarget::Track(_)) => Some(0),
        (_, BindingTarget::Work(_)) => Some(1),
        (_, BindingTarget::Project(_)) => Some(2),
    };
    let target = targets
        .iter()
        .filter_map(|target| rank(target).map(|rank| (rank, *target)))
        .min_by_key(|(rank, _)| *rank)?
        .1
        .clone();
    let also = targets
        .into_iter()
        .filter(|other| **other != target)
        .cloned()
        .collect();
    Some(Restart { role, target, also })
}

pub fn state_label(state: SessionState) -> &'static str {
    match state {
        SessionState::Queued => "順番待ち",
        SessionState::Working => "作業中",
        SessionState::WaitingPermission => "許可待ち",
        SessionState::WaitingInput => "回答待ち",
        SessionState::Idle => "次の送信待ち",
        SessionState::Interrupted => "中断",
        SessionState::Done => "終了",
        SessionState::Failed => "失敗",
        _ => "未確認",
    }
}

/// Deck の更新のために一時停止しているセッションの、一時停止した時刻（#1237）。続きがもう動いているときと、
/// 失敗したときは、その状態のほうを出すので `None`。
pub fn paused_since(session: &AgentSession) -> Option<Timestamp> {
    session
        .paused_for_update
        .filter(|_| !session.state.in_turn() && session.state != SessionState::Failed)
}

/// 一時停止しているあいだ、「中断」などのかわりに出す状態。
pub const PAUSED_LABEL: &str = "更新のため一時停止中";

/// 会話の画面に出す、一時停止した時刻。止めたことはサービスの記録で分かっているので、観測が古くなっても出す。
/// サービスとつながっていない（`online` が偽）あいだは、応答が古くなったら出さない（看板と同じ決まり）。
pub fn paused_shown(
    session: &AgentSession,
    generated_at: Timestamp,
    now: Timestamp,
    online: bool,
) -> Option<Timestamp> {
    paused_since(session)
        .filter(|_| online || Freshness::Fresh.for_display(generated_at, now).is_fresh())
}

/// 利用枠が切れて止まり、枠が戻るのを待っている会話か（#1223）。続きがもう動いていれば `None`。
pub fn limit_wait<'a>(
    snapshot: &'a StateSnapshot,
    session: &AgentSession,
) -> Option<&'a LimitWaiting> {
    let waits = &snapshot.limit_waits;
    waits
        .iter()
        .find(|waiting| waiting.session == session.id && !session.state.in_turn())
}

/// 枠が戻るのを待っている間、「次の送信待ち」などのかわりに出す状態。
pub const LIMIT_LABEL: &str = "利用枠の戻り待ち";

/// 枠が戻っても、すぐには続けられない会話を、いつ・どうすれば続けられるか。
pub fn limit_after(hold: WaitHold) -> &'static str {
    match hold {
        WaitHold::BotStopped => "枠が戻っても、続けるのは bot を再開したあとです。",
        WaitHold::RepoProtected => {
            "枠が戻っても、続けるのはリポジトリの保護を解いたあとです。保護は「bot の一時停止」の欄で解けます。"
        }
        WaitHold::TrackStopped => LIMIT_TRACK_STOPPED,
        // 知らせの順番待ちにだけ付く。
        WaitHold::UsageLimit | WaitHold::ProjectIdle => LIMIT_GOES_ON,
        WaitHold::TrackAndBotStopped => {
            "bot を止めていて、この Track も作業の失敗が続いて止めています。枠が戻っても続けません。先に bot を再開してください。判断待ちが開いていれば、そこで再開も選びます。"
        }
    }
}

/// 枠が戻れば続く会話。
const LIMIT_GOES_ON: &str = "枠が戻ったら、同じ会話で続けます。";

/// 失敗が続いて止めている Track の会話。判断待ちは、答えるか閉じるともう出ないので、どちらのときも言う。
pub const LIMIT_TRACK_STOPPED: &str = "Track の作業の失敗が続いて止めているので、枠が戻っても続けません。判断待ちが開いていれば、そこで再開を選びます。閉じていれば、この会話に話しかけるか、画面からこの Track の作業を始めます。";

/// 枠が戻るのを待っている会話の画面に出す1行。
pub fn limit_note(hold: Option<WaitHold>) -> String {
    let after = hold.map_or(LIMIT_GOES_ON, limit_after);
    format!("Claude の利用枠が切れて、途中で止まっています。{after}")
}

/// 順番待ちの文が、いつ渡るか。
///
/// `hold` は、相手の手が空いても渡せないわけ。`paused` は、相手を Deck の更新のために止めているなら、続きをまだ頼めない
/// わけ。`stuck` は、相手がもう受け取れないか。`waiting` は待っている数。
pub fn queue_note(
    hold: Option<WaitHold>,
    paused: Option<Option<PausedHold>>,
    stuck: bool,
    waiting: usize,
) -> String {
    match (hold, paused) {
        (Some(WaitHold::TrackStopped), _) => {
            "この Track は作業の失敗が続いて止めているので、bot からの文は渡しません。判断待ちが開いていれば、そこで再開を選びます。閉じていれば、画面からこの Track の作業を始めます。"
                .into()
        }
        (Some(WaitHold::TrackAndBotStopped), _) => {
            "bot を止めていて、この Track も作業の失敗が続いて止めています。このままでは、bot からの文は渡しません。先に bot を再開してください。判断待ちが開いていれば、そこで再開も選びます。"
                .into()
        }
        (Some(WaitHold::UsageLimit), _) => {
            "bot の Claude の利用枠が切れているので、bot への知らせは、枠が戻ってからまとめて渡します。あなたが送る文は、待たせずに渡します。"
                .into()
        }
        (Some(WaitHold::ProjectIdle), _) => {
            "この企画は今は使っていないか、企画のファイルを読めないので、bot への知らせは、企画が戻ってから渡します。わけは企画の設定に出ます。あなたが送る文は、待たせずに渡します。"
                .into()
        }
        // 一時停止した会話のわけは、続きを頼む回が来るまで付かない。先に分かっているほうで補う。
        (Some(WaitHold::BotStopped), Some(None)) => {
            paused_queue_note(Some(PausedHold::BotStopped), waiting)
        }
        (Some(WaitHold::RepoProtected), Some(None)) => {
            paused_queue_note(Some(PausedHold::RepoProtected), waiting)
        }
        (_, Some(hold)) => paused_queue_note(hold, waiting),
        (Some(WaitHold::BotStopped), None) => "bot を再開したら、渡せるものから順に、1つずつ渡します。".into(),
        (Some(WaitHold::RepoProtected), None) => {
            "リポジトリの保護を解いたら、渡せるものから順に、1つずつ渡します。保護は「bot の一時停止」の欄で解けます。".into()
        }
        (None, None) if stuck => {
            "相手がもう受け取れないので、この文は渡せません。取り消してください。".into()
        }
        // bot の文だけが止まっていると、後ろの利用者の文が先に渡る（#1764）。
        (None, None) => "相手のターンが終わったら、渡せるものから順に、1つずつ渡します。".into(),
    }
}

/// 一時停止しているセッションの続きを、いつ頼むか。わけ（`hold`）がなくても、更新のあとに、枠・起動の空き・前のプロセス・
/// 失敗が続いて止めた Track の再開を待つことがあるので、更新が済めばすぐ頼むとは言わない（#1690）。
pub fn paused_until(hold: Option<PausedHold>) -> &'static str {
    match hold {
        None => "更新が済んで、続けられるようになったら",
        Some(PausedHold::BotStopped) => "bot を再開したら",
        Some(PausedHold::RepoProtected) => "リポジトリの保護を解いたら",
    }
}

/// 一時停止しているセッションの画面に出す1行。
pub fn paused_note(since: Timestamp, hold: Option<PausedHold>, now: Timestamp) -> String {
    let how = match hold {
        Some(PausedHold::RepoProtected) => "保護は「bot の一時停止」の欄で解けます。",
        Some(PausedHold::BotStopped) | None => "",
    };
    format!(
        "Deck の更新のために一時停止しました（{}）。{}、Deck が続きを頼みます。{how}",
        ago(since, now),
        paused_until(hold)
    )
}

/// 一時停止しているセッションの、順番待ちの文の渡し方。続きと一緒に渡るのは1つだけ（保護中は、bot の発言を飛ばすので、先頭とは限らない）。
pub fn paused_queue_note(hold: Option<PausedHold>, waiting: usize) -> String {
    let when = paused_until(hold);
    if waiting > 1 {
        format!(
            "{when}、まず1つを続きと一緒に渡します。残りは、相手のターンが終わるたびに1つずつ渡します。"
        )
    } else {
        format!("{when}、続きと一緒に渡します。")
    }
}

pub fn role_label(role: Option<SessionRole>) -> &'static str {
    match role {
        Some(SessionRole::Work) => "作業用",
        Some(SessionRole::Chat) => "会話用",
        Some(SessionRole::Coordinator) => "統括 bot",
        None => "観測",
    }
}

/// セッションの起動に使った AI の構成の一行（名前ごとに最後の起動の commit の先頭12文字）。起動のたびに
/// commit が変わったものは、何回の起動で何種類の commit を使ったかを添える。使っていなければ `None`。
pub fn agent_config_label(uses: &[AgentConfigUse]) -> Option<String> {
    let mut names: Vec<&str> = Vec::new();
    for used in uses {
        if !names.contains(&used.name.as_str()) {
            names.push(&used.name);
        }
    }
    let parts: Vec<String> = names
        .iter()
        .filter_map(|name| {
            let mine: Vec<&AgentConfigUse> = uses.iter().filter(|u| u.name == *name).collect();
            let last = mine.last()?;
            let short: String = last.commit.chars().take(12).collect();
            let mut kinds: Vec<&str> = mine.iter().map(|u| u.commit.as_str()).collect();
            kinds.small_sort();
            kinds.dedup();
            Some(if kinds.len() > 1 {
                format!(
                    "{name}@{short}（{}回の起動で{}種類）",
                    mine.len(),
                    kinds.len()
                )
            } else {
                format!("{name}@{short}")
            })
        })
        .collect();
    (!parts.is_empty()).then(|| format!("AI の構成 {}", parts.join("、")))
}

/// セッションの実行役の CLI の版の一行（#671）。今の版はセッションの記録（最後の実行が知らせた版）を、
/// なければ版の読めた最後の起動の記録を使う。起動の記録に版が2つ以上あれば、何回の起動で何種類の版を
/// 使ったかを添える。どちらにも版がなければ `None`。
pub fn cli_version_label(launches: &[LaunchStamp], current: Option<&str>) -> Option<String> {
    let read: Vec<&str> = launches
        .iter()
        .filter_map(|l| l.cli_version.as_deref())
        .collect();
    let now = current.or_else(|| read.last().copied())?;
    let mut kinds = read.clone();
    kinds.small_sort();
    kinds.dedup();
    Some(if kinds.len() > 1 {
        format!(
            "CLI {now}（{}回の起動で{}種類の版）",
            launches.len(),
            kinds.len()
        )
    } else {
        format!("CLI {now}")
    })
}

/// セッションの見出しの下の、起動の出所の一行（最後の起動で予算の決まりがモデルを下げたこと（#721）、CLI の版、
/// AI の構成）。どれもなければ `None`。
pub fn launch_label(
    launches: &[LaunchStamp],
    current: Option<&str>,
    uses: &[AgentConfigUse],
) -> Option<String> {
    let lowered = launches
        .last()
        .and_then(|l| l.budget_downgraded_from.as_ref());
    let parts: Vec<String> = [
        lowered.map(|from| format!("予算で {from} から下げた")),
        cli_version_label(launches, current),
        agent_config_label(uses),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join("・"))
}

/// 作業に紐づくセッション。新しく紐づけたものを先に出す。
pub fn work_sessions<'a>(snapshot: &'a StateSnapshot, work: &WorkRef) -> Vec<&'a AgentSession> {
    let mut ids: Vec<&SessionId> = Vec::new();
    for binding in snapshot.bindings.iter().rev() {
        let bound = matches!(&binding.target, deck_api::BindingTarget::Work(w) if w == work);
        if bound && !ids.contains(&&binding.session) {
            ids.push(&binding.session);
        }
    }
    ids.into_iter()
        .filter_map(|id| snapshot.sessions.iter().find(|s| &s.id == id))
        .collect()
}

/// このセッションが答えを待っているもの。
pub fn waiting<'a>(snapshot: &'a StateSnapshot, session: &SessionId) -> Vec<&'a AttentionItem> {
    snapshot
        .attention
        .iter()
        .filter(|item| item.session.as_ref() == Some(session))
        .collect()
}

/// 画面に出す発言か。サブエージェントの中のやり取りと、出すものがない発言は省く。
pub fn is_shown(message: &ConversationMessage) -> bool {
    message.parent_tool_use_id.is_none()
        && (!message.attachments.is_empty()
            || message.blocks.iter().any(|block| match block {
                ContentBlock::Omitted(omitted) => omitted.reason == deck_api::OmitReason::Detail,
                ContentBlock::Text(text) => !text.text.trim().is_empty(),
                _ => true,
            }))
}

/// 既定でたたむ発言か。ツールの呼び出しと結果だけの発言と、本文のない system の発言。
/// 添付（取得していない添付を含む）がある発言は畳まない。
pub fn is_quiet(message: &ConversationMessage) -> bool {
    let has_attachment = !message.attachments.is_empty()
        || message.blocks.iter().any(|b| match b {
            ContentBlock::Attachment(_) => true,
            ContentBlock::Omitted(o) => o.reason == deck_api::OmitReason::Detail,
            _ => false,
        });
    if has_attachment {
        return false;
    }
    let tools = message
        .blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse(_) | ContentBlock::ToolResult(_)));
    let only_tools = tools
        && message.blocks.iter().all(|b| {
            matches!(
                b,
                ContentBlock::ToolUse(_) | ContentBlock::ToolResult(_) | ContentBlock::Omitted(_)
            )
        });
    only_tools
        || (message.role == deck_api::MessageRole::System && message.text().trim().is_empty())
}

/// 並べて出す1行。続けて並んだ畳む発言は、1つの `Quiet` にまとめる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row<T> {
    One(T),
    Quiet(Vec<T>),
}

/// 続けて並んだ畳む発言を1つにまとめる。
pub fn group_rows<T>(items: Vec<T>, quiet: impl Fn(&T) -> bool) -> Vec<Row<T>> {
    let mut rows: Vec<Row<T>> = Vec::new();
    for item in items {
        if quiet(&item) {
            if let Some(Row::Quiet(list)) = rows.last_mut() {
                list.push(item);
                continue;
            }
            rows.push(Row::Quiet(vec![item]));
        } else {
            rows.push(Row::One(item));
        }
    }
    rows
}

/// まとめた行の見出しに出すツールの件数。呼び出しの数で数え、なければ結果の数。
pub fn tool_count<'a>(messages: impl Iterator<Item = &'a ConversationMessage> + Clone) -> usize {
    let count = |want_use: bool| {
        messages
            .clone()
            .flat_map(|m| m.blocks.iter())
            .filter(|b| match b {
                ContentBlock::ToolUse(_) => want_use,
                ContentBlock::ToolResult(_) => !want_use,
                _ => false,
            })
            .count()
    };
    match count(true) {
        0 => count(false),
        n => n,
    }
}

/// 結果がまだ届いていない呼び出しがあるか。
pub fn has_pending_tool<'a>(
    messages: impl Iterator<Item = &'a ConversationMessage> + Clone,
) -> bool {
    let n = |use_: bool| {
        messages
            .clone()
            .flat_map(|m| m.blocks.iter())
            .filter(|b| {
                matches!(
                    (b, use_),
                    (ContentBlock::ToolUse(_), true) | (ContentBlock::ToolResult(_), false)
                )
            })
            .count()
    };
    n(true) > n(false)
}

/// ツールの入出力を畳んだ行に出す、先頭の1行。
pub fn head_line(text: &str) -> String {
    const HEAD_CHARS: usize = 80;
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(HEAD_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None if line.len() < text.trim_end().len() => format!("{line}…"),
        None => line.to_string(),
    }
}

pub fn size_label(bytes: u32) -> String {
    match bytes {
        0..1_024 => format!("{bytes}B"),
        1_024..1_048_576 => format!("{}KB", bytes / 1_024),
        _ => format!("{:.1}MB", f64::from(bytes) / 1_048_576.0),
    }
}

/// 発言の履歴が空のときの文。サービスが最後の発言の先頭（`last_message_preview`、Agent の一覧に出すもの）を
/// 持っていれば、発言はあるのに履歴を読めていないので、そう言って最後の発言を添える。
pub fn empty_history_text(preview: Option<&str>) -> String {
    match preview.map(str::trim).filter(|p| !p.is_empty()) {
        Some(preview) => format!("発言の履歴を読み込めていません。最後の発言：「{preview}」"),
        None => "まだ発言はありません。".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queue_says_what_it_really_waits_for() {
        let note = |hold, paused, stuck| queue_note(hold, paused, stuck, 1);
        assert!(note(None, None, false).starts_with("相手のターンが終わったら"));
        assert!(note(None, None, true).starts_with("相手がもう受け取れない"));
        let bot = Some(WaitHold::BotStopped);
        assert!(note(bot, None, false).starts_with("bot を再開したら"));
        // 前の実行の会話は「未確認」だが、再開すれば起こし直して渡す。
        assert!(note(bot, None, true).starts_with("bot を再開したら"));
        // 後ろの文が先に渡ることがあるので、「古い順」とは言わない。
        let note_now = note(None, None, false);
        assert!(note_now.contains("渡せるものから") && !note_now.contains("古い順"));
        for paused in [None, Some(None)] {
            let limited = note(Some(WaitHold::UsageLimit), paused, false);
            assert!(limited.contains("枠が戻ってからまとめて"), "{limited}");
            assert!(limited.contains("あなたが送る文は、待たせず"), "{limited}");
        }
        let idle = note(Some(WaitHold::ProjectIdle), None, false);
        assert!(idle.contains("企画が戻ってから"), "{idle}");
        let kept = note(Some(WaitHold::RepoProtected), None, false);
        assert!(kept.contains("保護を解いたら") && kept.contains("の欄で解けます"));
        // 更新のために止めた会話には続きと一緒に渡すが、止めた Track の作業には、更新が済んでも渡さない。
        assert_eq!(
            note(None, Some(None), false),
            "更新が済んで、続けられるようになったら、続きと一緒に渡します。"
        );
        let track = note(Some(WaitHold::TrackStopped), Some(None), true);
        assert!(track.contains("失敗が続いて止めている"), "{track}");
        assert!(!track.contains("更新") && !track.contains("ターンが終わったら"));
        // bot も止めていれば、画面から作業は始められない。先に要るのは bot の再開。
        let both = note(Some(WaitHold::TrackAndBotStopped), None, false);
        assert!(both.contains("先に bot を再開してください") && !both.contains("画面から"));
        // 一時停止の側にわけがまだ付いていなければ、順番待ちのわけで補う。
        let paused = note(bot, Some(None), false);
        assert_eq!(paused, "bot を再開したら、続きと一緒に渡します。");
        for text in [track, both, limit_note(Some(WaitHold::TrackStopped))] {
            assert!(!text.contains("  "), "{text}");
        }
    }

    #[test]
    fn only_a_codex_conversation_can_be_over_for_its_queue() {
        let with = |provider: &str, state| -> AgentSession {
            serde_json::from_value(serde_json::json!({
                "id": "s", "provider": provider, "state": state, "freshness": "fresh",
                "ownership": {"kind": "owned", "data": {"pid": 1}}, "host": "h",
            }))
            .unwrap()
        };
        for state in ["done", "failed", "interrupted", "unknown"] {
            assert!(codex_over(&with("codex", state)), "{state}");
            assert!(!codex_over(&with("claude_code", state)), "{state}");
        }
        for state in [
            "queued",
            "working",
            "waiting_permission",
            "waiting_input",
            "idle",
        ] {
            assert!(!codex_over(&with("codex", state)), "{state}");
        }
    }

    #[test]
    fn a_limited_session_says_when_it_goes_on() {
        assert!(limit_note(None).ends_with("枠が戻ったら、同じ会話で続けます。"));
        let held = limit_note(Some(WaitHold::BotStopped));
        assert!(held.contains("bot を再開したあと") && !held.contains("同じ会話で続けます"));
    }

    #[test]
    fn agent_config_label_names_the_last_commit_of_each_repo() {
        let used = |name: &str, commit: &str| AgentConfigUse {
            name: name.into(),
            commit: commit.into(),
            at: Timestamp::from_unix_secs(1).unwrap(),
        };
        assert_eq!(agent_config_label(&[]), None);
        let a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert_eq!(
            agent_config_label(&[used("skills", a)]).as_deref(),
            Some("AI の構成 skills@aaaaaaaaaaaa")
        );
        assert_eq!(
            agent_config_label(&[used("skills", a), used("rules", b), used("skills", b)])
                .as_deref(),
            Some("AI の構成 skills@bbbbbbbbbbbb（2回の起動で2種類）、rules@bbbbbbbbbbbb")
        );
        assert_eq!(
            agent_config_label(&[used("skills", a), used("skills", a)]).as_deref(),
            Some("AI の構成 skills@aaaaaaaaaaaa")
        );
    }

    #[test]
    fn the_cli_version_line_names_the_current_version_and_counts_changes() {
        let stamp = |version: Option<&str>| LaunchStamp {
            executor: "claude_code".into(),
            model: None,
            effort: None,
            permission_mode: None,
            settings_hash: "0000000000000000".into(),
            at: Timestamp::from_unix_secs(1).unwrap(),
            model_source: None,
            role_model_saved: false,
            budget_downgraded_from: None,
            cli_version: version.map(Into::into),
            claude_account: None,
            claude_default_login: false,
        };
        assert_eq!(cli_version_label(&[], None), None);
        assert_eq!(cli_version_label(&[stamp(None)], None), None);
        // 起動の記録のない古いセッションでも、セッションの記録の版は出す。
        assert_eq!(
            cli_version_label(&[], Some("2.1.33")).as_deref(),
            Some("CLI 2.1.33")
        );
        assert_eq!(
            cli_version_label(&[stamp(Some("2.1.33"))], None).as_deref(),
            Some("CLI 2.1.33")
        );
        let upgraded = [stamp(None), stamp(Some("2.1.33")), stamp(Some("2.1.34"))];
        assert_eq!(
            cli_version_label(&upgraded, Some("2.1.34")).as_deref(),
            Some("CLI 2.1.34（3回の起動で2種類の版）")
        );
        let used = AgentConfigUse {
            name: "skills".into(),
            commit: "aaaaaaaaaaaaaaaa".into(),
            at: Timestamp::from_unix_secs(1).unwrap(),
        };
        assert_eq!(
            launch_label(&[], Some("2.1.33"), &[used]).as_deref(),
            Some("CLI 2.1.33・AI の構成 skills@aaaaaaaaaaaa")
        );
        assert_eq!(launch_label(&[], None, &[]), None);
        // 予算で下げたことは、最後の起動の分だけを出す。
        let lowered = LaunchStamp {
            budget_downgraded_from: Some("opus".into()),
            ..stamp(None)
        };
        assert_eq!(
            launch_label(&[stamp(None), lowered.clone()], Some("2.1.33"), &[]).as_deref(),
            Some("予算で opus から下げた・CLI 2.1.33")
        );
        assert_eq!(launch_label(&[lowered, stamp(None)], None, &[]), None);
    }

    #[test]
    fn an_empty_history_with_a_preview_does_not_say_there_is_nothing() {
        assert_eq!(empty_history_text(None), "まだ発言はありません。");
        assert_eq!(empty_history_text(Some("  ")), "まだ発言はありません。");
        assert_eq!(
            empty_history_text(Some("Cargo.toml を書き換えてよいか確認します")),
            "発言の履歴を読み込めていません。最後の発言：「Cargo.toml を書き換えてよいか確認します」"
        );
    }
    use deck_api::{MessageDelta, MessageRole, TextBlock, Timestamp, TurnId};

    #[test]
    fn a_refused_session_offers_a_new_one_bound_the_same_way() {
        use deck_api::{IssueNumber, ProjectId, RepoRef, TrackId};

        let session = |role: Option<SessionRole>, state: &str| -> AgentSession {
            serde_json::from_value(serde_json::json!({
                "id": "s1",
                "provider": "claude_code",
                "role": role,
                "ownership": { "kind": "owned", "data": { "pid": 1 } },
                "state": state,
                "freshness": "fresh",
                "host": "h",
            }))
            .unwrap()
        };
        let work = BindingTarget::Work(WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(1),
        });
        let track = BindingTarget::Track(TrackId("t".into()));
        let project = BindingTarget::Project(ProjectId("p".into()));
        let bind = |target: &BindingTarget, session: &str| WorkBinding {
            target: target.clone(),
            session: SessionId(session.into()),
        };
        // bot や Track が始めた作業用は、作業と Track の両方に紐づく。
        let bindings = vec![
            bind(&track, "s1"),
            bind(&work, "s1"),
            bind(&project, "other"),
        ];
        let unknown = session(Some(SessionRole::Work), "unknown");
        assert_eq!(
            restart_target(&unknown, &bindings),
            Some(Restart {
                role: SessionRole::Work,
                target: work.clone(),
                also: vec![track.clone()],
            })
        );
        // 作業用は作業の紐づけがなければ始められない。
        assert_eq!(restart_target(&unknown, &bindings[..1]), None);
        // 会話用は Track を先に選び、ほかの紐づけはあとで足す。
        let done = session(Some(SessionRole::Chat), "done");
        assert_eq!(
            restart_target(&done, &bindings),
            Some(Restart {
                role: SessionRole::Chat,
                target: track,
                also: vec![work.clone()],
            })
        );
        assert_eq!(
            restart_target(&done, &[bind(&project, "s1")]).map(|r| r.target),
            Some(project)
        );
        // 動いているセッション、統括 dot、外から見ているだけのセッション、紐づけのないセッションは出さない。
        assert_eq!(
            restart_target(&session(Some(SessionRole::Work), "idle"), &bindings),
            None
        );
        assert_eq!(
            restart_target(
                &session(Some(SessionRole::Coordinator), "unknown"),
                &bindings
            ),
            None
        );
        assert_eq!(restart_target(&session(None, "unknown"), &bindings), None);
        assert_eq!(restart_target(&unknown, &[]), None);
    }

    fn id() -> SessionId {
        SessionId("s1".into())
    }

    fn message(seq: u32, role: MessageRole) -> ConversationMessage {
        ConversationMessage {
            attachments: Vec::new(),
            session: id(),
            seq,
            role,
            blocks: vec![ContentBlock::Text(TextBlock {
                text: format!("発言{seq}"),
            })],
            at: Timestamp::from_unix_secs(0).expect("0 は有効な時刻"),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        }
    }

    fn page(seqs: &[u32], has_more: bool) -> MessagePage {
        MessagePage {
            session: id(),
            messages: seqs
                .iter()
                .map(|seq| message(*seq, MessageRole::User))
                .collect(),
            has_more,
        }
    }

    fn seqs(chat: &Chat) -> Vec<u32> {
        chat.messages().map(|m| m.seq).collect()
    }

    fn opened() -> Chat {
        let mut chat = Chat::default();
        chat.open(id());
        chat
    }

    fn delta(turn: &str, text: &str) -> DeckEvent {
        DeckEvent::MessageDelta(MessageDelta {
            session: id(),
            turn_id: Some(TurnId(turn.into())),
            text: text.into(),
        })
    }

    #[test]
    fn groups_consecutive_quiet_messages() {
        let rows = group_rows(vec![1, 2, 3, 4, 5, 6], |n| n % 3 != 1 && *n != 6);
        assert_eq!(
            rows,
            vec![
                Row::One(1),
                Row::Quiet(vec![2, 3]),
                Row::One(4),
                Row::Quiet(vec![5]),
                Row::One(6)
            ]
        );
    }

    #[test]
    fn text_messages_are_not_quiet_and_empty_system_is() {
        assert!(!is_quiet(&message(1, MessageRole::User)));
        let mut system = message(2, MessageRole::System);
        system.blocks.clear();
        assert!(is_quiet(&system));
    }

    #[test]
    fn a_paused_session_says_so_until_it_moves_again_or_fails() {
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        let mut paused: AgentSession = serde_json::from_value(serde_json::json!({
            "id": "s", "provider": "claude_code", "state": "unknown", "freshness": "stale",
            "ownership": {"kind": "owned", "data": {"pid": 1}}, "host": "h",
        }))
        .unwrap();
        paused.paused_for_update = Some(at(1_000));
        for (state, shown) in [
            (SessionState::Interrupted, true),
            (SessionState::Idle, true),
            (SessionState::Unknown, true),
            (SessionState::Working, false),
            (SessionState::Failed, false),
        ] {
            paused.state = state;
            assert_eq!(paused_since(&paused).is_some(), shown, "{state:?}");
        }
        // つながっていれば、静かなまま時間がたっても出す。つながっていなければ、応答が古くなるまで。
        paused.state = SessionState::Unknown;
        let shown = |now, online| paused_shown(&paused, at(1_000), at(now), online).is_some();
        assert!(shown(5_000, true) && shown(1_010, false) && !shown(5_000, false));
        for (hold, when) in [
            (None, "更新が済んで、続けられるようになったら"),
            (Some(PausedHold::BotStopped), "bot を再開したら"),
            (
                Some(PausedHold::RepoProtected),
                "リポジトリの保護を解いたら",
            ),
        ] {
            let note = paused_note(at(1_000), hold, at(1_180));
            let head = "Deck の更新のために一時停止しました（3分前）。";
            let start = format!("{head}{when}、Deck が続きを頼みます。");
            assert!(note.starts_with(&start), "{note}");
            assert_eq!(
                note.contains("の欄で解けます"),
                hold == Some(PausedHold::RepoProtected)
            );
            // 続きと一緒に渡るのは1つだけ。
            let one = format!("{when}、続きと一緒に渡します。");
            assert_eq!(paused_queue_note(hold, 1), one);
            let many = paused_queue_note(hold, 2);
            assert!(many.starts_with(&format!("{when}、まず1つを")), "{many}");
        }
    }

    #[test]
    fn only_a_working_session_can_be_told_at_once() {
        assert!(can_tell_now(SessionState::Working));
        for state in [
            SessionState::Queued,
            SessionState::WaitingPermission,
            SessionState::WaitingInput,
            SessionState::Idle,
            SessionState::Done,
            SessionState::Unknown,
        ] {
            assert!(!can_tell_now(state), "{state:?}");
        }
    }

    #[test]
    fn a_queued_session_can_be_interrupted() {
        assert!(is_busy(SessionState::Queued));
        assert_eq!(state_label(SessionState::Queued), "順番待ち");
    }

    #[test]
    fn merges_pages_in_seq_order() {
        let mut chat = opened();
        chat.put_latest(page(&[5, 6], true));
        chat.put_older(page(&[1, 3], false));
        chat.put_latest(page(&[6, 7], true));
        assert_eq!(seqs(&chat), vec![1, 3, 5, 6, 7]);
        assert!(!chat.has_older());
        assert_eq!(chat.oldest(), Some(1));
    }

    #[test]
    fn starts_over_when_the_latest_page_leaves_a_gap() {
        let mut chat = opened();
        chat.put_latest(page(&[1, 2], false));
        chat.put_latest(page(&[80, 81], true));
        assert_eq!(seqs(&chat), vec![80, 81]);
        assert!(chat.has_older());
    }

    #[test]
    fn keeps_events_that_arrive_before_the_first_page() {
        let mut chat = opened();
        assert!(chat.apply(&DeckEvent::MessageAppended(message(9, MessageRole::User))));
        chat.put_latest(page(&[7, 8], true));
        assert_eq!(seqs(&chat), vec![7, 8, 9]);
        assert!(chat.has_older());
    }

    #[test]
    fn joins_deltas_until_the_message_arrives() {
        let mut chat = opened();
        chat.apply(&delta("t1", "こん"));
        chat.apply(&delta("t1", "にちは"));
        assert_eq!(chat.partial(), Some("こんにちは"));
        chat.apply(&delta("t2", "次"));
        assert_eq!(chat.partial(), Some("次"));
        chat.apply(&DeckEvent::MessageAppended(message(
            1,
            MessageRole::Assistant,
        )));
        assert_eq!(chat.partial(), None);
    }

    #[test]
    fn ignores_other_sessions() {
        let mut chat = Chat::default();
        chat.open(SessionId("other".into()));
        assert!(!chat.apply(&delta("t1", "x")));
        chat.put_latest(page(&[1], false));
        assert!(!chat.loaded());
    }

    #[test]
    fn shortens_the_head_line() {
        assert_eq!(head_line("ls -la"), "ls -la");
        assert_eq!(head_line("a\nb"), "a…");
        assert_eq!(
            head_line(&"あ".repeat(100)),
            format!("{}…", "あ".repeat(80))
        );
        assert_eq!(size_label(2048), "2KB");
    }
}
