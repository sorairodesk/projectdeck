//! セッションごとの、人に向けた最新の発言（[`StateSnapshot::said`](deck_api::StateSnapshot::said)）の覚え。
//!
//! 決め方は [`deck_api::SaidTally`]（bot の返答と節目の知らせだけを数える）。数えは発言を古い順に足して
//! いけるので、セッションごとに数えの途中（最後の区切り、そのあとの最後の本文かツール、それまでに
//! 数えた最新の発言）と、読んだ最新の発言の `seq` を覚え、次からは新しく届いた発言だけを読んで足す。
//! ターンの途中か（`busy`）は数えの途中から答えを引くときに当てるだけなので、作業中のまま新しい発言が
//! 届かなければ、保存は最新の `seq` を1回の問い合わせで確かめるだけで、発言を読まない。
//!
//! 初めて引くセッションは、新しいほうから区切りまでさかのぼって数えの途中を作る（[`SAID_LOOKBACK`] 件
//! まで）。読むのは発言の種類だけ（[`DeckStore::said_gists`]）で、区切りの中身は読まない。
//!
//! 覚えるのは前のスナップショットで引いたセッションだけにし、覚えが増え続けないようにする。保存の発言は
//! 書き換わらず、`seq` は増えていくものとして扱う（小さい `seq` があとから届いたときは、次にその
//! セッションを初めから引き直すまで数えに入らない）。
//!
//! 観測しているだけのセッション（`external`）は、発言が保存になく会話の記録のファイルにあるので、
//! スナップショットのたびには読まない（入れない）。

use std::collections::{HashMap, HashSet};

use deck_api::{
    AgentSession, Detail, MessagePageQuery, SaidTally, SessionId, SessionSaid, Timestamp,
};
use deck_store::{DeckStore, SaidGistPage, StoreError};

/// 初めて引くセッションで、区切りを探してさかのぼる発言の数の上限。作業のツールの発言がこれより続けば、
/// そこまでで数える（それより前の返答は印に出ない）。新しく届いた発言がこれより多いときも、足さずに
/// 引き直す。
pub(crate) const SAID_LOOKBACK: u32 = 400;

/// 1回に読む発言の数。
const PAGE: u32 = 100;

/// 発言を読む先。サービスでは保存（[`DeckStore`]）。
pub(crate) trait SaidSource {
    /// `sessions` のそれぞれの、最新の発言の `seq`。発言のないセッションは入れない。
    fn latest_seqs(&self, sessions: &[SessionId]) -> Result<HashMap<SessionId, u32>, StoreError>;
    /// 発言の種類のページ（[`DeckStore::said_gists`]）。`after` があれば古いほうから、なければ
    /// `before` より前を新しいほうから `limit` 件（並びは `seq` の昇順）。
    fn gists(
        &self,
        session: &SessionId,
        before: Option<u32>,
        after: Option<u32>,
        limit: u32,
    ) -> Result<SaidGistPage, StoreError>;
}

impl SaidSource for dyn DeckStore {
    fn latest_seqs(&self, sessions: &[SessionId]) -> Result<HashMap<SessionId, u32>, StoreError> {
        let latest = self.latest_messages(sessions)?;
        Ok(latest.into_iter().map(|(id, (seq, _))| (id, seq)).collect())
    }

    fn gists(
        &self,
        session: &SessionId,
        before: Option<u32>,
        after: Option<u32>,
        limit: u32,
    ) -> Result<SaidGistPage, StoreError> {
        self.said_gists(
            session,
            &MessagePageQuery {
                before,
                after,
                limit,
                detail: Detail::Summary,
            },
        )
    }
}

/// 数える発言（`seq` と時刻）。
type Said = (u32, Timestamp);

/// 1つのセッションについて覚えた数えの途中。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Known {
    /// 数えに足した最新の発言の `seq`。
    newest: u32,
    tally: SaidTally<Said>,
}

/// 前のスナップショットで引いたセッションの数えの途中。
#[derive(Debug, Default)]
pub(crate) struct SaidMemo {
    known: HashMap<SessionId, Known>,
}

impl SaidMemo {
    /// `sessions` のうち、人に向けた発言があるものの最新の発言。読めないセッションは省く（印は出ない）。
    pub(crate) fn said<S: SaidSource + ?Sized>(
        &mut self,
        source: &S,
        sessions: &[AgentSession],
    ) -> Vec<SessionSaid> {
        let mut seen = HashSet::new();
        let owned: Vec<&AgentSession> = sessions
            .iter()
            .filter(|s| s.ownership.accepts_send() && seen.insert(&s.id))
            .collect();
        let ids: Vec<SessionId> = owned.iter().map(|s| s.id.clone()).collect();
        let latest = match source.latest_seqs(&ids) {
            Ok(latest) => latest,
            Err(error) => {
                // 読めなければ、覚えた数えのまま答える（覚えも捨てない）。
                eprintln!("deck-service: セッションの最新の発言を読めない: {error}");
                return owned
                    .iter()
                    .filter_map(|s| {
                        let known = self.known.get(&s.id)?;
                        answer(s, known)
                    })
                    .collect();
            }
        };
        let mut next = HashMap::new();
        let mut out = Vec::new();
        for session in owned {
            let Some(&newest) = latest.get(&session.id) else {
                continue;
            };
            match self.look_up(source, &session.id, newest) {
                Ok(known) => {
                    out.extend(answer(session, &known));
                    next.insert(session.id.clone(), known);
                }
                Err(error) => {
                    eprintln!(
                        "deck-service: セッション {} の人に向けた発言を読めない: {error}",
                        session.id
                    );
                }
            }
        }
        self.known = next;
        out
    }

    /// 覚えた数えに新しい発言を足したものか、引き直したもの。
    fn look_up<S: SaidSource + ?Sized>(
        &self,
        source: &S,
        id: &SessionId,
        newest: u32,
    ) -> Result<Known, StoreError> {
        match self.known.get(id) {
            Some(known) if known.newest == newest => Ok(*known),
            Some(known) if known.newest < newest => match advance(source, id, *known)? {
                Some(known) => Ok(known),
                None => scan(source, id),
            },
            _ => scan(source, id),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.known.len()
    }
}

/// 覚えた数えから引く、セッションの答え。
fn answer(session: &AgentSession, known: &Known) -> Option<SessionSaid> {
    let (seq, at) = known.tally.latest(session.state.in_turn())?;
    Some(SessionSaid {
        session: session.id.clone(),
        seq,
        at,
    })
}

/// 覚えた数えに、それより新しい発言を古い順に足す。新しい発言が [`SAID_LOOKBACK`] 件より多ければ
/// `None`（引き直す）。
fn advance<S: SaidSource + ?Sized>(
    source: &S,
    id: &SessionId,
    mut known: Known,
) -> Result<Option<Known>, StoreError> {
    let mut read = 0;
    loop {
        if read >= SAID_LOOKBACK {
            return Ok(None);
        }
        let page = source.gists(id, None, Some(known.newest), PAGE)?;
        read += PAGE;
        for gist in &page.gists {
            known.tally.push(gist.kind, (gist.seq, gist.at));
            known.newest = known.newest.max(gist.seq);
        }
        if !page.has_more || page.gists.is_empty() {
            return Ok(Some(known));
        }
    }
}

/// 新しい発言からさかのぼって、数えの途中を作る。最後の区切りより後ろと、それまでに数えた最新の発言が
/// 決まるまで（区切りの前の間は、その間を開いた区切りが分からないと決まらない）、古いページを読む。
fn scan<S: SaidSource + ?Sized>(source: &S, id: &SessionId) -> Result<Known, StoreError> {
    // 読んだ発言（seq の昇順）。
    let mut window = Vec::new();
    let mut before = None;
    loop {
        let page = source.gists(id, before, None, PAGE)?;
        let oldest = page.gists.first().map(|g| g.seq);
        let mut older = page.gists;
        older.append(&mut window);
        window = older;
        let mut tally = SaidTally::default();
        for gist in &window {
            tally.push(gist.kind, (gist.seq, gist.at));
        }
        let first_boundary = window.iter().find(|g| g.kind.is_boundary()).map(|g| g.seq);
        // 読んだ中の最初の区切りより後ろで数えた発言は、それより前の発言で変わらない。
        let settled = first_boundary.is_some_and(|first| {
            tally
                .latest(true)
                .is_some_and(|(seq, _): Said| seq >= first)
        });
        let more = page.has_more && (window.len() as u32) < SAID_LOOKBACK;
        match oldest {
            Some(oldest) if more && !settled => before = Some(oldest),
            _ => {
                return Ok(Known {
                    newest: window.last().map(|g| g.seq).unwrap_or_default(),
                    tally,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use deck_api::{
        ContentBlock, ConversationMessage, DeckEvent, ExternalSession, Freshness, HostId,
        MessageRole, OwnedProcess, Ownership, Provider, SaidKind, SessionState, TextBlock,
        ToolUseBlock, said_seqs,
    };
    use deck_store::fake::MemoryStore;

    use super::*;

    /// 保存を包み、問い合わせの数と読んだ発言の数を数える。
    struct Counting {
        store: MemoryStore,
        latest: Cell<usize>,
        pages: Cell<usize>,
        read: Cell<usize>,
    }

    impl Counting {
        fn new() -> Self {
            Self {
                store: MemoryStore::default(),
                latest: Cell::new(0),
                pages: Cell::new(0),
                read: Cell::new(0),
            }
        }

        fn store(&self) -> &(dyn DeckStore + 'static) {
            &self.store
        }

        /// 数えを0に戻し、それまでの（ページ、発言）の数を返す。
        fn take(&self) -> (usize, usize) {
            self.latest.set(0);
            (self.pages.replace(0), self.read.replace(0))
        }
    }

    impl SaidSource for Counting {
        fn latest_seqs(
            &self,
            sessions: &[SessionId],
        ) -> Result<HashMap<SessionId, u32>, StoreError> {
            self.latest.set(self.latest.get() + 1);
            self.store().latest_seqs(sessions)
        }

        fn gists(
            &self,
            session: &SessionId,
            before: Option<u32>,
            after: Option<u32>,
            limit: u32,
        ) -> Result<SaidGistPage, StoreError> {
            let page = self.store().gists(session, before, after, limit)?;
            self.pages.set(self.pages.get() + 1);
            self.read.set(self.read.get() + page.gists.len());
            Ok(page)
        }
    }

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
    }

    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: None,
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }

    /// 種類から作る発言。
    fn message(id: &str, seq: u32, kind: SaidKind) -> ConversationMessage {
        let text = |text: &str| ContentBlock::Text(TextBlock { text: text.into() });
        let tool = ContentBlock::ToolUse(ToolUseBlock {
            block_id: deck_api::BlockId(format!("b{seq}")),
            tool_use_id: format!("t{seq}"),
            name: "Bash".into(),
            input_preview: String::new(),
            truncation: None,
        });
        let (role, blocks) = match kind {
            SaidKind::Prompt => (MessageRole::User, vec![text("直して")]),
            SaidKind::Notice => (
                MessageRole::User,
                vec![text("［Deck からの作業の知らせ］終わりました")],
            ),
            SaidKind::QuietPrompt => (
                MessageRole::User,
                vec![text("［Deck からの Slack の知らせ］新しい発言")],
            ),
            SaidKind::Text => (MessageRole::Assistant, vec![text("直しました")]),
            SaidKind::Tool => (MessageRole::Assistant, vec![text("見ます"), tool]),
            SaidKind::Other => (MessageRole::Assistant, vec![]),
        };
        let message = ConversationMessage {
            session: SessionId(id.into()),
            seq,
            role,
            blocks,
            at: at(i64::from(seq)),
            turn_id: None,
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
            attachments: Vec::new(),
        };
        assert_eq!(message.said_kind(), kind);
        message
    }

    fn append(source: &mut Counting, id: &str, kinds: &[(u32, SaidKind)]) {
        let events = kinds
            .iter()
            .map(|(seq, kind)| DeckEvent::MessageAppended(message(id, *seq, *kind)))
            .collect();
        source.store.commit(at(0), events).unwrap();
    }

    fn numbered(from: u32, kinds: &[SaidKind]) -> Vec<(u32, SaidKind)> {
        kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| (from + i as u32, *kind))
            .collect()
    }

    fn seqs(said: &[SessionSaid]) -> Vec<(&str, u32)> {
        said.iter().map(|s| (s.session.0.as_str(), s.seq)).collect()
    }

    use SaidKind::*;

    #[test]
    fn reads_only_what_is_new_and_nothing_while_nothing_arrives() {
        let mut source = Counting::new();
        append(&mut source, "a", &numbered(1, &[Prompt, Tool, Text]));
        let mut memo = SaidMemo::default();
        let idle = [
            session("a", SessionState::Idle),
            session("b", SessionState::Idle),
        ];
        let said = memo.said(&source, &idle);
        assert_eq!(seqs(&said), [("a", 3)]);
        assert_eq!(said[0].at, at(3));
        // 発言のない b は覚えない。
        assert_eq!(memo.len(), 1);
        source.take();

        // 何も届かなければ、最新の seq を1回聞くだけで、発言は読まない。
        assert_eq!(memo.said(&source, &idle), said);
        assert_eq!(source.latest.get(), 1);
        assert_eq!(source.take(), (0, 0));

        // 次のターンの作業中は、届いた分だけを読み、途中の本文を数えず前の返答のまま。
        append(&mut source, "a", &numbered(4, &[Prompt, Text, Tool]));
        let working = [session("a", SessionState::Working)];
        assert_eq!(seqs(&memo.said(&source, &working)), [("a", 3)]);
        assert_eq!(source.take(), (1, 3));
        append(&mut source, "a", &numbered(7, &[Other, Text]));
        assert_eq!(seqs(&memo.said(&source, &working)), [("a", 3)]);
        assert_eq!(source.take(), (1, 2));
        // 作業中のまま何も届かなければ、何も読まない。
        assert_eq!(seqs(&memo.said(&source, &working)), [("a", 3)]);
        assert_eq!(source.take(), (0, 0));

        // 終われば、読み直さずに最後の本文を返答として数える。
        let done = [session("a", SessionState::Idle)];
        assert_eq!(seqs(&memo.said(&source, &done)), [("a", 8)]);
        assert_eq!(source.take(), (0, 0));
    }

    #[test]
    fn growing_one_batch_at_a_time_gives_the_same_answer_as_a_full_scan() {
        // 区切りの種類を混ぜた長い会話を、いろいろな大きさに分けて届ける。
        let pattern = [
            Prompt,
            Text,
            Tool,
            Other,
            Text,
            Notice,
            Text,
            QuietPrompt,
            Text,
            Tool,
            Other,
            Text,
            Prompt,
            Tool,
            Other,
            Tool,
            Other,
            Text,
            Text,
            Other,
            Prompt,
        ];
        let all: Vec<SaidKind> = pattern.iter().cycle().take(500).copied().collect();
        for chunk in [1, 3, 7, 50, 130] {
            for busy in [false, true] {
                let mut source = Counting::new();
                let mut memo = SaidMemo::default();
                let state = if busy {
                    SessionState::Working
                } else {
                    SessionState::Idle
                };
                let list = [session("a", state)];
                let mut from = 0;
                while from < all.len() {
                    let to = (from + chunk).min(all.len());
                    append(&mut source, "a", &numbered(from as u32 + 1, &all[from..to]));
                    from = to;
                    let full = said_seqs(&numbered(1, &all[..to]), busy);
                    let said = memo.said(&source, &list);
                    assert_eq!(
                        said.first().map(|s| s.seq),
                        full.last().copied(),
                        "chunk {chunk} busy {busy} upto {to}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_first_look_reads_back_only_to_the_settled_answer() {
        let mut source = Counting::new();
        // 古い会話が長く続き、最後のほうに返答と区切りがある。
        let mut kinds: Vec<SaidKind> = [Prompt, Text].repeat(300);
        kinds.extend([Prompt, Text, Tool, Text]);
        append(&mut source, "a", &numbered(1, &kinds));
        let mut memo = SaidMemo::default();
        let said = memo.said(&source, &[session("a", SessionState::Working)]);
        assert_eq!(seqs(&said), [("a", 600)]);
        assert_eq!(source.take(), (1, PAGE as usize));
    }

    #[test]
    fn looks_back_over_long_tool_runs_up_to_the_limit() {
        let mut source = Counting::new();
        let mut kinds = vec![Prompt, Text, Prompt];
        kinds.extend([Tool, Other].repeat(120));
        append(&mut source, "a", &numbered(1, &kinds));
        let mut memo = SaidMemo::default();
        let working = [session("a", SessionState::Working)];
        assert_eq!(seqs(&memo.said(&source, &working)), [("a", 2)]);

        // 区切りがさかのぼる上限より前にしかなければ、数えるものは見つからない。
        let mut source = Counting::new();
        let mut kinds = vec![Prompt, Text, Prompt];
        kinds.extend([Tool, Other].repeat(SAID_LOOKBACK as usize));
        append(&mut source, "a", &numbered(1, &kinds));
        let mut memo = SaidMemo::default();
        assert!(memo.said(&source, &working).is_empty());
        assert!(source.read.get() <= SAID_LOOKBACK as usize);
    }

    #[test]
    fn many_new_messages_are_read_again_from_the_newest() {
        let mut source = Counting::new();
        append(&mut source, "a", &numbered(1, &[Prompt, Text]));
        let mut memo = SaidMemo::default();
        let idle = [session("a", SessionState::Idle)];
        assert_eq!(seqs(&memo.said(&source, &idle)), [("a", 2)]);
        let mut kinds = vec![Prompt];
        kinds.extend([Tool, Other].repeat(SAID_LOOKBACK as usize));
        kinds.extend([Text, Notice]);
        append(&mut source, "a", &numbered(3, &kinds));
        source.take();
        let said = memo.said(&source, &idle);
        assert_eq!(said[0].seq, 3 + kinds.len() as u32 - 1);
    }

    #[test]
    fn slack_notices_and_their_replies_never_count() {
        let mut source = Counting::new();
        append(
            &mut source,
            "a",
            &numbered(1, &[Prompt, Text, QuietPrompt, Tool, Other, Text]),
        );
        let mut memo = SaidMemo::default();
        let idle = [session("a", SessionState::Idle)];
        assert_eq!(seqs(&memo.said(&source, &idle)), [("a", 2)]);
        append(&mut source, "a", &numbered(7, &[Notice, Text]));
        assert_eq!(seqs(&memo.said(&source, &idle)), [("a", 8)]);
    }

    #[test]
    fn skips_watched_sessions_and_forgets_sessions_that_are_gone() {
        let mut source = Counting::new();
        append(&mut source, "a", &numbered(1, &[Prompt, Text]));
        append(&mut source, "w", &numbered(1, &[Prompt, Text]));
        let mut watched = session("w", SessionState::Idle);
        watched.ownership = Ownership::External(ExternalSession {
            source: deck_api::ExternalSource::Transcript,
        });
        let mut memo = SaidMemo::default();
        let list = [session("a", SessionState::Idle), watched];
        assert_eq!(seqs(&memo.said(&source, &list)), [("a", 2)]);
        assert_eq!(memo.len(), 1);
        assert!(memo.said(&source, &[]).is_empty());
        assert_eq!(memo.len(), 0);
    }

    #[test]
    fn every_notice_the_service_sends_is_counted_as_intended() {
        let user = |text: &str| {
            let mut m = message("a", 1, Prompt);
            m.blocks = vec![ContentBlock::Text(TextBlock { text: text.into() })];
            m.said_kind()
        };
        // 節目の知らせ（作業の知らせ、PR の知らせ、自動の知らせ、ほかのエージェントの窓口から）。
        for text in [
            super::super::dot_workers::WORKER_NOTICE,
            super::super::merge_queue::notices::PR_NOTICE,
            super::super::revive::RESUME_TEXT,
            crate::coordinator::DUET_PREFIX,
            "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。",
            "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。",
        ] {
            assert_eq!(user(&format!("{text}本文")), Notice, "{text}");
        }
        // 決まった間隔の Slack の知らせは数えず、続く返答も数えない。
        assert_eq!(
            user(&format!("{}本文", super::super::dot_slack::SLACK_NOTICE)),
            QuietPrompt
        );
        // 答えの知らせは自分の発言にあたる。
        assert_eq!(
            user("［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました。"),
            Prompt
        );
        // 数え方の表にある先頭も、サービスが送るものと同じ。
        let known: Vec<&str> = deck_api::KNOWN_NOTICE_PREFIXES
            .iter()
            .map(|(prefix, _)| *prefix)
            .collect();
        for prefix in [
            super::super::dot_workers::WORKER_NOTICE,
            super::super::merge_queue::notices::PR_NOTICE,
            super::super::dot_slack::SLACK_NOTICE,
            super::super::todo_notice::TODO_NOTICE,
        ] {
            assert!(known.contains(&prefix), "{prefix}");
        }
    }
}
