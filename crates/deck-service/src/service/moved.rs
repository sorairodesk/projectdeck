//! セッションが最後に動いた時刻の覚え。
//!
//! 動いた時刻はセッションの版を何個もさかのぼって調べるので、看板を作るたびに全部のカードで調べると
//! 重い（保存側には版をセッションで引く索引がない）。ある版の時点の答えは、その版以前の版が書き換わら
//! ないので変わらない。そこで、セッションと今の版の組で答えを覚え、版が進んだセッションだけ調べ直す。
//! 覚えるのは前の看板で引いたセッションだけにし、覚えが増え続けないようにする。

use std::collections::HashMap;

use deck_api::{Rev, SessionId, Timestamp};
use deck_store::{DeckStore, StoreError};

/// 動いた時刻を調べる先。サービスでは保存（[`DeckStore`]）。
pub(crate) trait MoveSource {
    /// セッションの今の版。知らないセッションなら `None`。
    fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError>;
    /// `as_of` の版の時点で、セッションが最後に動いた時刻。
    fn session_moved_at(
        &self,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<Option<Timestamp>, StoreError>;
}

impl MoveSource for dyn DeckStore {
    fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError> {
        DeckStore::session_rev(self, session)
    }

    fn session_moved_at(
        &self,
        session: &SessionId,
        as_of: Rev,
    ) -> Result<Option<Timestamp>, StoreError> {
        DeckStore::session_moved_at(self, session, as_of)
    }
}

/// 前の看板で引いた答え。セッションごとに、引いた時点の版と答え。
#[derive(Debug, Default)]
pub(crate) struct MovedMemo {
    known: HashMap<SessionId, (Rev, Option<Timestamp>)>,
}

impl MovedMemo {
    /// 看板1回分の引き方を始める。終えたら [`MovedRound::finish`] で覚えに戻す。
    pub(crate) fn round(&mut self) -> MovedRound {
        MovedRound {
            previous: std::mem::take(&mut self.known),
            current: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.known.len()
    }
}

/// 看板1回分の引き方。同じセッションを何度引いても、調べるのは1回にする。
#[derive(Debug)]
pub(crate) struct MovedRound {
    previous: HashMap<SessionId, (Rev, Option<Timestamp>)>,
    current: HashMap<SessionId, (Rev, Option<Timestamp>)>,
}

impl MovedRound {
    /// セッションが最後に動いた時刻。版が前の看板のときと同じなら、覚えた答えを返す。
    /// 読めなければ時刻を省き（カードは観測の時刻だけで出す）、覚えない。
    pub(crate) fn get<S: MoveSource + ?Sized>(
        &mut self,
        source: &S,
        id: &SessionId,
    ) -> Option<Timestamp> {
        if let Some((_, at)) = self.current.get(id) {
            return *at;
        }
        match self.look_up(source, id) {
            Ok(Some((rev, at))) => {
                self.current.insert(id.clone(), (rev, at));
                at
            }
            Ok(None) => None,
            Err(error) => {
                eprintln!("deck-service: セッション {id} の動きの時刻を読めない: {error}");
                None
            }
        }
    }

    fn look_up<S: MoveSource + ?Sized>(
        &self,
        source: &S,
        id: &SessionId,
    ) -> Result<Option<(Rev, Option<Timestamp>)>, StoreError> {
        let Some(rev) = source.session_rev(id)? else {
            return Ok(None);
        };
        if let Some(&(known_rev, at)) = self.previous.get(id)
            && known_rev == rev
        {
            return Ok(Some((rev, at)));
        }
        Ok(Some((rev, source.session_moved_at(id, rev)?)))
    }

    /// この看板で引いたセッションの答えだけを覚えに残す。
    pub(crate) fn finish(self, memo: &mut MovedMemo) {
        memo.known = self.current;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use deck_api::{
        AgentSession, DeckEvent, Freshness, HostId, OwnedProcess, Ownership, Provider, SessionState,
    };
    use deck_store::fake::MemoryStore;

    use super::*;

    /// 保存を包み、調べ直した回数を数える。
    struct Counting {
        store: MemoryStore,
        computed: Cell<usize>,
    }

    impl MoveSource for Counting {
        fn session_rev(&self, session: &SessionId) -> Result<Option<Rev>, StoreError> {
            self.store.session_rev(session)
        }

        fn session_moved_at(
            &self,
            session: &SessionId,
            as_of: Rev,
        ) -> Result<Option<Timestamp>, StoreError> {
            self.computed.set(self.computed.get() + 1);
            self.store.session_moved_at(session, as_of)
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

    fn commit(source: &mut Counting, offset: i64, session: AgentSession) {
        source
            .store
            .commit(at(offset), vec![DeckEvent::SessionUpdated(session)])
            .unwrap();
    }

    /// 看板1回分を引く。
    fn board(memo: &mut MovedMemo, source: &Counting, ids: &[&str]) -> Vec<Option<Timestamp>> {
        let mut round = memo.round();
        let found = ids
            .iter()
            .map(|id| round.get(source, &SessionId((*id).into())))
            .collect();
        round.finish(memo);
        found
    }

    #[test]
    fn memo_looks_up_again_only_when_the_session_has_a_new_version() {
        let mut source = Counting {
            store: MemoryStore::default(),
            computed: Cell::new(0),
        };
        commit(&mut source, 10, session("a", SessionState::Working));
        commit(&mut source, 20, session("b", SessionState::Working));
        let mut memo = MovedMemo::default();

        // 同じ看板で同じセッションを2回引いても、調べるのは1回。知らないセッションは覚えない。
        assert_eq!(
            board(&mut memo, &source, &["a", "a", "b", "x"]),
            vec![Some(at(10)), Some(at(10)), Some(at(20)), None]
        );
        assert_eq!(source.computed.get(), 2);
        assert_eq!(memo.len(), 2);

        // 版が変わらなければ調べ直さない。
        assert_eq!(
            board(&mut memo, &source, &["a", "b"]),
            vec![Some(at(10)), Some(at(20))]
        );
        assert_eq!(source.computed.get(), 2);

        // 版が進んだセッションだけ調べ直し、保存に直接聞いた答えと同じになる。
        commit(&mut source, 30, session("a", SessionState::Idle));
        assert_eq!(
            board(&mut memo, &source, &["a", "b"]),
            vec![Some(at(30)), Some(at(20))]
        );
        assert_eq!(source.computed.get(), 3);
        let rev = source.store.session_rev(&SessionId("a".into())).unwrap();
        assert_eq!(
            source
                .store
                .session_moved_at(&SessionId("a".into()), rev.unwrap())
                .unwrap(),
            Some(at(30))
        );
        // 動きに数えない版（名前だけ）でも版は進むので調べ直すが、答えは変わらない。
        let mut renamed = session("a", SessionState::Idle);
        renamed.name = Some("名前".into());
        commit(&mut source, 40, renamed);
        assert_eq!(board(&mut memo, &source, &["a"]), vec![Some(at(30))]);
        assert_eq!(source.computed.get(), 4);

        // 前の看板で引かなかったセッションは覚えから外す。
        assert_eq!(memo.len(), 1);
        assert_eq!(board(&mut memo, &source, &["b"]), vec![Some(at(20))]);
        assert_eq!(source.computed.get(), 5);
    }
}
