//! 看板のカードに出す時刻の覚え。セッションが最後に動いた時刻（[`MovedMemo`]）と、Track が Done の列に
//! 入った時刻（[`DoneMemo`]、#2295）。
//!
//! 動いた時刻はセッションの版を何個もさかのぼって調べるので、看板を作るたびに全部のカードで調べると
//! 重い（保存側には版をセッションで引く索引がない）。ある版の時点の答えは、その版以前の版が書き換わら
//! ないので変わらない。そこで、セッションと今の版の組で答えを覚え、版が進んだセッションだけ調べ直す。
//! 覚えるのは前の看板で引いたセッションだけにし、覚えが増え続けないようにする。

use std::collections::HashMap;

use deck_api::{Column, Rev, SessionId, Timestamp, Track, TrackCard, TrackId};
use deck_store::{DeckStore, StoreError, TrackColumnAt};

use super::Inner;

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
    done: DoneMemo,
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

impl Inner {
    /// 看板のカードの [`TrackCard::done_at`] を、保存の版の履歴から埋める。
    pub(super) fn fill_done_at(&mut self, cards: &mut [TrackCard]) {
        let cards = cards
            .iter_mut()
            .map(|card| (&card.track, &mut card.done_at));
        self.moved.done.fill(&*self.store, cards);
    }
}

/// 列の履歴を読む先。サービスでは保存（[`DeckStore`]）。
trait ColumnSource {
    /// 全部の Track の版の列を、版の古い順に返す。
    fn all_columns(&self) -> Result<Vec<TrackColumnAt>, StoreError>;
}

impl ColumnSource for dyn DeckStore {
    fn all_columns(&self) -> Result<Vec<TrackColumnAt>, StoreError> {
        // どの出来事の時刻よりも後（西暦3万年より先）。時計が戻っていても、全部の版を読む。
        let (Some(since), Some(until)) = (
            Timestamp::from_unix_secs(0),
            Timestamp::from_unix_secs(1 << 40),
        ) else {
            return Ok(Vec::new());
        };
        self.track_columns(since, until)
    }
}

/// 前の看板の Done のカードの答え。Track ごとに、調べた時点の更新時刻と、Done に入った時刻。
///
/// 列を変える書き込みは Track の更新時刻を進めるので、更新時刻が同じなら答えも同じとみなす。Done から出た
/// Track は次の看板で覚えから外し、入り直したら読み直す。覚えはメモリだけで、起動し直すと履歴から作り直す。
#[derive(Debug, Default)]
struct DoneMemo {
    known: HashMap<TrackId, (Timestamp, Option<Timestamp>)>,
}

impl DoneMemo {
    /// Done の Track の時刻を埋める。覚えにないものが何件あっても、履歴を読むのは看板1回に1度だけ。
    /// 読めなければ時刻を省き、覚えない。
    fn fill<'a, S: ColumnSource + ?Sized>(
        &mut self,
        source: &S,
        cards: impl Iterator<Item = (&'a Track, &'a mut Option<Timestamp>)>,
    ) {
        let previous = std::mem::take(&mut self.known);
        let mut history = None;
        for (track, done_at) in cards.filter(|(track, _)| track.column == Column::Done) {
            let found = match previous.get(&track.id) {
                Some(&(updated_at, at)) if updated_at == track.updated_at => at,
                _ => {
                    let history = history.get_or_insert_with(|| {
                        source
                            .all_columns()
                            .map(|columns| entered_done(&columns))
                            .inspect_err(|error| {
                                eprintln!("deck-service: Track の列の履歴を読めない: {error}");
                            })
                            .ok()
                    });
                    let Some(history) = history else {
                        continue;
                    };
                    history.get(&track.id).and_then(|&(_, at)| at)
                }
            };
            self.known
                .insert(track.id.clone(), (track.updated_at, found));
            *done_at = found;
        }
    }
}

/// Track ごとの、今の列と、最後に Done に入った時刻。`columns` は版の古い順。
///
/// ほかの列から Done に移った版の時刻を取り、Done にいる間の版（題名やタグの変更）では進めない。最初の版から
/// Done の Track（閉じた Issue の取り込みなど）は、いつ終わったか分からないので時刻を持たない。
fn entered_done(columns: &[TrackColumnAt]) -> HashMap<TrackId, (Column, Option<Timestamp>)> {
    let mut found: HashMap<TrackId, (Column, Option<Timestamp>)> = HashMap::new();
    for version in columns {
        let at = match found.get(&version.track) {
            _ if version.column != Column::Done => None,
            Some(&(Column::Done, at)) => at,
            Some(_) => Some(version.at),
            None => None,
        };
        found.insert(version.track.clone(), (version.column, at));
    }
    found
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use deck_api::{
        AgentSession, DeckEvent, Freshness, HostId, OwnedProcess, Ownership, ProjectId, Provider,
        SessionState,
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

    impl ColumnSource for Counting {
        fn all_columns(&self) -> Result<Vec<TrackColumnAt>, StoreError> {
            self.computed.set(self.computed.get() + 1);
            self.store.track_columns(at(-1_000), at(1_000))
        }
    }

    fn track(id: &str, column: Column, updated: i64) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: Vec::new(),
            links: Vec::new(),
            created_at: at(0),
            updated_at: at(updated),
            archived_at: None,
            after: Vec::new(),
            auto_start: None,
            lanes: Vec::new(),
            model: None,
        }
    }

    fn put(source: &mut Counting, offset: i64, id: &str, column: Column) -> Track {
        let track = track(id, column, offset);
        source
            .store
            .commit(at(offset), vec![DeckEvent::TrackUpdated(track.clone())])
            .unwrap();
        track
    }

    /// 看板1回分の Done の時刻。
    fn done_times(
        memo: &mut DoneMemo,
        source: &Counting,
        tracks: &[Track],
    ) -> Vec<Option<Timestamp>> {
        let mut times = vec![None; tracks.len()];
        memo.fill(source, tracks.iter().zip(times.iter_mut()));
        times
    }

    #[test]
    fn done_at_is_the_last_time_the_track_entered_done() {
        let mut source = Counting {
            store: MemoryStore::default(),
            computed: Cell::new(0),
        };
        let mut memo = DoneMemo::default();

        let open = put(&mut source, 10, "a", Column::InProgress);
        assert_eq!(done_times(&mut memo, &source, &[open]), vec![None]);
        let done = put(&mut source, 20, "a", Column::Done);
        assert_eq!(done_times(&mut memo, &source, &[done]), vec![Some(at(20))]);
        // Done のままの版（題名の変更など）では進まない。
        let renamed = put(&mut source, 30, "a", Column::Done);
        assert_eq!(
            done_times(&mut memo, &source, &[renamed]),
            vec![Some(at(20))]
        );
        let back = put(&mut source, 40, "a", Column::Todo);
        assert_eq!(done_times(&mut memo, &source, &[back]), vec![None]);
        let again = put(&mut source, 50, "a", Column::Done);
        assert_eq!(done_times(&mut memo, &source, &[again]), vec![Some(at(50))]);
    }

    #[test]
    fn done_at_is_unknown_without_a_move_into_done() {
        let mut source = Counting {
            store: MemoryStore::default(),
            computed: Cell::new(0),
        };
        let born_done = put(&mut source, 10, "a", Column::Done);
        let unrecorded = track("b", Column::Done, 20);
        assert_eq!(
            done_times(&mut DoneMemo::default(), &source, &[born_done, unrecorded]),
            vec![None, None]
        );
    }

    #[test]
    fn done_history_is_read_once_however_many_cards_there_are() {
        let mut source = Counting {
            store: MemoryStore::default(),
            computed: Cell::new(0),
        };
        let mut tracks: Vec<Track> = (0..50)
            .map(|n| {
                let id = format!("t{n}");
                put(&mut source, n, &id, Column::Todo);
                put(&mut source, 100 + n, &id, Column::Done)
            })
            .collect();
        let expected: Vec<_> = (0..50).map(|n| Some(at(100 + n))).collect();
        let mut memo = DoneMemo::default();

        assert_eq!(done_times(&mut memo, &source, &tracks), expected);
        assert_eq!(source.computed.get(), 1);
        assert_eq!(done_times(&mut memo, &source, &tracks), expected);
        assert_eq!(source.computed.get(), 1);
        // 起動し直したあと（覚えが空）も、同じ値になる。
        assert_eq!(
            done_times(&mut DoneMemo::default(), &source, &tracks),
            expected
        );
        assert_eq!(source.computed.get(), 2);
        // 更新されたカードがあれば、1回だけ読み直す。
        tracks[7] = put(&mut source, 200, "t7", Column::Done);
        assert_eq!(done_times(&mut memo, &source, &tracks), expected);
        assert_eq!(source.computed.get(), 3);
    }
}
