//! 会話の未読の印と「ここから新着」の区切りの、純粋な決め事。
//!
//! 既読の位置は端末の中（localStorage、[`STORAGE_KEY`]）にだけ持ち、サービスには送らない。なので
//! iPhone と Mac では既読が分かれる（当面はそれでよいとしている）。
//!
//! 数えるのは人に向けた発言（bot の返答と節目の知らせ、[`deck_api::said_seqs`] の決まり）だけ。
//! サービスはセッションごとの最新のもの（[`deck_api::StateSnapshot::said`]）を返し、ここで端末の既読の
//! 位置と比べる。ツールの行や作業の途中の文、自分の発言は数えないので、作業中のセッションや、自分が
//! 送っただけの会話には印が出ない。判断待ちの数とは別に持ち、混ぜない。
//!
//! - セッション（作業・会話・bot）は [`Key::Session`]、スレッドは [`Key::Thread`] で覚える。スレッドは
//!   投稿の数と、スレッドの会話のセッションの位置の両方を覚える。
//! - 覚えのない会話は、この端末で未読を数え始めた時刻（[`ReadMarks::floor`]）より後に人に向けた発言が
//!   あれば未読にする。入れたばかりの端末で、昔の会話が全部未読にならないようにするためである。
//! - 時刻はどれもサービスの時計（UNIX 秒）で比べる。
//!
//! 保存は、ほかのタブと同時に書いても消し合わないよう、書くたびに保存先を読み直し、その操作だけを
//! 当てて書く（`crate::view` の側）。既読の位置は進むだけで戻らないので、合わせるときは大きいほうを使う。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::{
    SaidKind, SessionId, SessionSaid, StateSnapshot, ThreadId, ThreadListItem, Timestamp, said_seqs,
};
use serde::{Deserialize, Serialize};

/// 保存先（localStorage）の名前。1つの名前に、全部の既読の位置をまとめて書く。
pub const STORAGE_KEY: &str = "deck-web.read-marks";

/// 覚えておく会話の数の上限。超えたら、最後に開いたのが古いものから捨てる。
pub const MAX_ENTRIES: usize = 300;

/// 覚えておく ID の長さの上限（バイト）。これより長い ID は覚えない。上限の数と合わせて、保存する
/// 大きさを数十 KB に抑える。
pub const MAX_ID_BYTES: usize = 200;

/// 開いたままでも、これだけたったら最後に開いた時刻を書き直す（秒）。古いものから捨てるときの順に使う。
const TOUCH_SECS: i64 = 86_400;

/// 保存の形の版。変えたら、前の版のものは読まずに捨てる。
const VERSION: u32 = 1;

/// 覚える会話。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Session(SessionId),
    Thread(ThreadId),
}

impl Key {
    /// 保存先での名前（`s:` か `t:` に ID）。
    pub fn name(&self) -> String {
        match self {
            Key::Session(id) => format!("s:{}", id.0),
            Key::Thread(id) => format!("t:{}", id.0),
        }
    }

    fn id_len(&self) -> usize {
        match self {
            Key::Session(id) => id.0.len(),
            Key::Thread(id) => id.0.len(),
        }
    }
}

/// 1つの会話の既読の位置。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    /// 読んだ人に向けた発言の `seq`。会話にまだ数える発言がなかったときは `None`。
    #[serde(default, rename = "s", skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
    /// 読んだ投稿の数（スレッドだけ）。
    #[serde(default, rename = "p", skip_serializing_if = "is_zero")]
    pub posts: u32,
    /// 最後に既読にした時刻（サービスの時計、UNIX 秒）。
    #[serde(rename = "t")]
    pub at: i64,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Mark {
    /// `said` はこの既読の位置より新しいか。数える発言がまだなかったときの既読は、時刻で比べる。
    fn older_than(&self, seq: u32, at: Timestamp) -> bool {
        match self.seq {
            Some(read) => seq > read,
            None => at.unix_secs() > self.at,
        }
    }
}

/// 読む前の位置。会話を開いたときに覚えておき、「ここから新着」の区切りを置くのに使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Before {
    mark: Option<Mark>,
    floor: i64,
}

impl Before {
    /// 人に向けた発言（`seq` と時刻）が、開く前には読んでいなかったものか。
    pub fn is_new(&self, seq: u32, at: Timestamp) -> bool {
        match self.mark {
            Some(mark) => mark.older_than(seq, at),
            None => self.floor > 0 && at.unix_secs() > self.floor,
        }
    }

    /// 投稿（スレッド内の位置 `pos`、投稿の時刻、中身があるか）が、開く前には読んでいなかったものか。
    /// 中身のない投稿は数えない。スレッドの一覧の印と、スレッドの中の区切りで同じ決まりを使う。
    pub fn post_is_new(&self, pos: u32, posted_at: Timestamp, has_content: bool) -> bool {
        has_content
            && match self.mark {
                Some(mark) => pos >= mark.posts,
                None => self.floor > 0 && posted_at.unix_secs() > self.floor,
            }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    #[serde(default)]
    floor: i64,
    #[serde(default)]
    items: BTreeMap<String, Mark>,
}

/// この端末の既読の位置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadMarks {
    /// 未読を数え始めた時刻（サービスの時計、UNIX 秒）。まだなら 0 で、そのあいだは何も未読にしない。
    floor: i64,
    items: BTreeMap<String, Mark>,
}

impl ReadMarks {
    /// 保存した文字列から読む。読めないもの、版の違うものは空にする。長すぎる ID と、ありえない
    /// 時刻は捨て、数は上限までにする。
    pub fn decode(raw: &str) -> Self {
        let mut marks = match serde_json::from_str::<Stored>(raw) {
            Ok(stored) if stored.v == VERSION => Self {
                floor: stored.floor.max(0),
                items: stored
                    .items
                    .into_iter()
                    .filter(|(key, mark)| {
                        key.len() > 2 && key.len() <= MAX_ID_BYTES + 2 && mark.at >= 0
                    })
                    .collect(),
            },
            _ => Self::default(),
        };
        marks.cap(None, None);
        marks
    }

    /// 保存する文字列。何も覚えていなければ `None`（保存先から消す）。
    pub fn encode(&self) -> Option<String> {
        if self.floor == 0 && self.items.is_empty() {
            return None;
        }
        serde_json::to_string(&Stored {
            v: VERSION,
            floor: self.floor,
            items: self.items.clone(),
        })
        .ok()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 未読を数え始めた時刻。まだなら 0。
    pub fn floor(&self) -> i64 {
        self.floor
    }

    /// まだ数え始めていなければ、`now` から数え始める。始めたら `true`。
    pub fn start(&mut self, now: Timestamp) -> bool {
        if self.floor > 0 {
            return false;
        }
        self.floor = now.unix_secs().max(1);
        true
    }

    /// 会話の既読の位置。
    pub fn get(&self, key: &Key) -> Option<Mark> {
        self.items.get(&key.name()).copied()
    }

    /// 開く前の位置（区切りを置くのに使う）。
    pub fn before(&self, key: &Key) -> Before {
        Before {
            mark: self.get(key),
            floor: self.floor,
        }
    }

    /// 会話を `seq`（人に向けた最新の発言、なければ `None`）まで、スレッドなら投稿 `posts` 件まで
    /// 既読にする。既読の位置は戻さない。何か変えたら `true`。長すぎる ID は覚えない。`live` は
    /// サービスから取った今の状態で、数を上限に収めるときに使う（[`ReadMarks::cap`]）。
    pub fn read(
        &mut self,
        key: &Key,
        seq: Option<u32>,
        posts: u32,
        now: Timestamp,
        live: Option<&StateSnapshot>,
    ) -> bool {
        if key.id_len() == 0 || key.id_len() > MAX_ID_BYTES {
            return false;
        }
        let now = now.unix_secs().max(0);
        let name = key.name();
        let changed = match self.items.get_mut(&name) {
            Some(mark) => {
                let seq = mark.seq.max(seq);
                let posts = mark.posts.max(posts);
                let moved = seq != mark.seq || posts != mark.posts;
                if moved || now.saturating_sub(mark.at) > TOUCH_SECS {
                    *mark = Mark {
                        seq,
                        posts,
                        at: mark.at.max(now),
                    };
                    true
                } else {
                    false
                }
            }
            None => {
                self.items.insert(
                    name.clone(),
                    Mark {
                        seq,
                        posts,
                        at: now,
                    },
                );
                true
            }
        };
        if changed {
            self.cap(Some(&name), live);
        }
        changed
    }

    /// セッションに、まだ読んでいない人に向けた発言があるか。
    pub fn session_is_new(&self, id: &SessionId, said: Option<&SessionSaid>) -> bool {
        said.is_some_and(|said| {
            self.before(&Key::Session(id.clone()))
                .is_new(said.seq, said.at)
        })
    }

    /// スレッドに、まだ読んでいない投稿か会話の発言があるか。`said` はスレッドの会話のセッションの、
    /// 人に向けた最新の発言。
    pub fn thread_is_new(&self, thread: &ThreadListItem, said: Option<&SessionSaid>) -> bool {
        let before = self.before(&Key::Thread(thread.id.clone()));
        // 一覧には投稿の中身がないので、最新の投稿で見る。起点の発言から始めたスレッドの最初の投稿は
        // 中身がない（[`crate::threads::has_content`]）ので数えない。
        let latest_has_content = thread.post_count > 1
            || thread.anchor.message.is_none()
            || thread.latest_media.is_some();
        let posts = thread.post_count > 0
            && before.post_is_new(
                thread.post_count - 1,
                thread.last_post_at,
                latest_has_content,
            );
        posts || said.is_some_and(|said| before.is_new(said.seq, said.at))
    }

    /// 要らなくなった位置を捨てる。何か捨てたら `true`。
    ///
    /// - `live`（サービスから取った今の状態）にもうないセッションの位置。ただし、その状態より後に
    ///   既読にした位置（ほかのタブが新しい状態で書いたもの）は捨てない
    /// - 数が [`MAX_ENTRIES`] を超えた分（最後に既読にしたのが古いものから）
    pub fn prune(&mut self, live: Option<&StateSnapshot>) -> bool {
        let before = self.items.len();
        if let Some(snapshot) = live {
            let known: HashSet<String> = snapshot
                .sessions
                .iter()
                .map(|s| Key::Session(s.id.clone()).name())
                .collect();
            let as_of = snapshot.generated_at.unix_secs();
            self.items.retain(|name, mark| {
                !name.starts_with("s:") || known.contains(name) || mark.at >= as_of
            });
        }
        let capped = self.cap(None, live);
        capped || self.items.len() != before
    }

    /// `unsaved`（この画面で既読にしたが保存できなかったもの）を足したもの。同じ会話は進んだほうを使う。
    pub fn merged(&self, unsaved: &ReadMarks) -> ReadMarks {
        let mut out = self.clone();
        if out.floor == 0 {
            out.floor = unsaved.floor;
        }
        for (name, mark) in &unsaved.items {
            let merged = match out.items.get(name) {
                Some(have) => Mark {
                    seq: have.seq.max(mark.seq),
                    posts: have.posts.max(mark.posts),
                    at: have.at.max(mark.at),
                },
                None => *mark,
            };
            out.items.insert(name.clone(), merged);
        }
        out.cap(None, None);
        out
    }

    /// `stored`（保存先にあるもの）に無いか、違うもの。保存できなかったときに、画面の中だけで続けるのに使う。
    pub fn unsaved_against(&self, stored: &ReadMarks) -> ReadMarks {
        ReadMarks {
            floor: if stored.floor == 0 { self.floor } else { 0 },
            items: self
                .items
                .iter()
                .filter(|(name, mark)| stored.items.get(name.as_str()) != Some(mark))
                .map(|(name, mark)| (name.clone(), *mark))
                .collect(),
        }
    }

    /// 数が上限を超えたら、最後に既読にしたのが古いものから1つずつ捨てる。`keep` は捨てない。
    ///
    /// 捨てた会話は覚えのない会話に戻るので、数え始めた時刻を捨てた位置の時刻まで進める（捨てた会話が
    /// 昔の発言で未読に戻らないように）。ただし `live`（今の状態）で、覚えのないセッションにまだ読んで
    /// いない発言があれば、その発言より先へは進めない（ほかの会話の未読を消さないほうを選び、捨てた会話が
    /// 未読に戻ることは許す）。`live` がなければ、その時刻より前の、一度も開いていない会話の発言は
    /// 読んだものになる。
    fn cap(&mut self, keep: Option<&str>, live: Option<&StateSnapshot>) -> bool {
        let mut dropped = HashSet::new();
        while self.items.len() > MAX_ENTRIES {
            let Some((name, at)) = self
                .items
                .iter()
                .filter(|(name, _)| Some(name.as_str()) != keep)
                .min_by_key(|(name, mark)| (mark.at, name.as_str()))
                .map(|(name, mark)| (name.clone(), mark.at))
            else {
                break;
            };
            self.items.remove(&name);
            dropped.insert(name);
            let unread = live.and_then(|live| {
                live.said
                    .iter()
                    .filter(|said| said.at.unix_secs() > self.floor)
                    .filter(|said| {
                        let name = Key::Session(said.session.clone()).name();
                        !self.items.contains_key(&name) && !dropped.contains(&name)
                    })
                    .map(|said| said.at.unix_secs() - 1)
                    .min()
            });
            self.floor = self.floor.max(unread.map_or(at, |unread| at.min(unread)));
        }
        !dropped.is_empty()
    }
}

/// [`StateSnapshot::said`] をセッションで引く表。一覧の行ごとに並びを探さないよう、状態ごとに1回作る。
#[derive(Debug, Default)]
pub struct SaidIndex {
    /// 作った元の状態（版と作った時刻）。
    of: Option<(deck_api::Rev, Timestamp)>,
    by_session: HashMap<SessionId, SessionSaid>,
}

impl SaidIndex {
    /// `snapshot` のセッションの、人に向けた最新の発言。表が別の状態のものなら作り直す。
    pub fn get(&mut self, snapshot: &StateSnapshot, session: &SessionId) -> Option<SessionSaid> {
        let of = Some((snapshot.rev, snapshot.generated_at));
        if self.of != of {
            self.of = of;
            self.by_session = snapshot
                .said
                .iter()
                .map(|said| (said.session.clone(), said.clone()))
                .collect();
        }
        self.by_session.get(session).cloned()
    }
}

/// 会話の発言（古い順の `seq`・種類・時刻）のうち、人に向けた発言の `seq` と時刻（古い順）。
/// `busy` はセッションがターンの途中か（[`deck_api::SessionState::in_turn`]）。
pub fn said_in(list: &[(u32, SaidKind, Timestamp)], busy: bool) -> Vec<(u32, Timestamp)> {
    let kinds: Vec<(u32, SaidKind)> = list.iter().map(|(seq, kind, _)| (*seq, *kind)).collect();
    let seqs: HashSet<u32> = said_seqs(&kinds, busy).into_iter().collect();
    list.iter()
        .filter(|(seq, _, _)| seqs.contains(seq))
        .map(|(seq, _, at)| (*seq, *at))
        .collect()
}

/// 会話の中の新着の出し方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewAt {
    /// この発言（`seq`）の前に「ここから新着」の区切りを置く。
    Before(u32),
    /// 読み込んだ中の最初の人に向けた発言から新着で、それより前の発言を読み込んでいない。どこから
    /// 新着かは分からないので、先頭に「これより前にも新着があります」と出す。
    Earlier,
}

/// 新着の出し方。`said` は読み込んだ会話の人に向けた発言（`seq` と時刻、古い順）、`has_older` は
/// それより前の発言がまだあるか。開く前に読んでいなかった最初の発言の前に区切りを置く。
pub fn new_at(before: &Before, said: &[(u32, Timestamp)], has_older: bool) -> Option<NewAt> {
    let (index, (seq, _)) = said
        .iter()
        .enumerate()
        .find(|(_, (seq, at))| before.is_new(*seq, *at))?;
    Some(if index == 0 && has_older {
        NewAt::Earlier
    } else {
        NewAt::Before(*seq)
    })
}

#[cfg(test)]
mod tests {
    use deck_api::{ChannelRef, ProjectId, ThreadAnchor, ThreadPostId};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_000_000 + secs).unwrap()
    }

    fn sid(id: &str) -> SessionId {
        SessionId(id.into())
    }

    fn said(id: &str, seq: u32, secs: i64) -> SessionSaid {
        SessionSaid {
            session: sid(id),
            seq,
            at: at(secs),
        }
    }

    fn empty_snapshot(generated_at: Timestamp) -> StateSnapshot {
        StateSnapshot {
            rev: deck_api::Rev(1),
            generated_at,
            projects: vec![],
            works: vec![],
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            dot_approvals: vec![],
            tracks: vec![],
            idea_issue_settings: vec![],
            merge_queue: vec![],
            pr_reviews: vec![],
            said: vec![],
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
        }
    }

    fn thread(id: &str, posts: u32, last: i64) -> ThreadListItem {
        ThreadListItem {
            id: ThreadId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            post_count: posts,
            created_at: at(0),
            last_post_at: at(last),
            latest_post_id: ThreadPostId("tp".into()),
            latest_media: None,
            anchor: ThreadAnchor {
                channel: ChannelRef::Project(ProjectId("p".into())),
                message: None,
            },
            session: Some(sid("ts")),
        }
    }

    #[test]
    fn nothing_is_new_until_counting_starts_and_old_talk_stays_read() {
        let mut marks = ReadMarks::default();
        assert!(!marks.session_is_new(&sid("a"), Some(&said("a", 3, 10))));
        assert!(marks.start(at(100)));
        assert!(!marks.start(at(200)));
        // 数え始める前の発言は未読にしない。あとの発言は未読にする。
        assert!(!marks.session_is_new(&sid("a"), Some(&said("a", 3, 10))));
        assert!(marks.session_is_new(&sid("a"), Some(&said("a", 4, 150))));
        // 数える発言のない会話は未読にならない。
        assert!(!marks.session_is_new(&sid("a"), None));
    }

    #[test]
    fn reading_moves_forward_only() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        let key = Key::Session(sid("a"));
        assert!(marks.read(&key, Some(5), 0, at(10), None));
        assert!(!marks.session_is_new(&sid("a"), Some(&said("a", 5, 9))));
        assert!(marks.session_is_new(&sid("a"), Some(&said("a", 6, 20))));
        // ほかのタブの古い画面が小さい位置を書いても、戻らない。
        assert!(!marks.read(&key, Some(3), 0, at(11), None));
        assert_eq!(marks.get(&key).unwrap().seq, Some(5));
        // 自分の発言は数えないので、送っても位置は変わらず、印も出ない。
        assert!(!marks.read(&key, Some(5), 0, at(12), None));
    }

    #[test]
    fn a_conversation_read_before_anything_was_said_compares_by_time() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        marks.read(&Key::Session(sid("a")), None, 0, at(50), None);
        assert!(!marks.session_is_new(&sid("a"), Some(&said("a", 2, 40))));
        assert!(marks.session_is_new(&sid("a"), Some(&said("a", 2, 60))));
    }

    #[test]
    fn threads_are_new_on_new_posts_or_new_replies() {
        let mut marks = ReadMarks::default();
        marks.start(at(100));
        // 覚えがなければ、数え始めたあとの投稿だけを未読にする。
        assert!(!marks.thread_is_new(&thread("t", 2, 50), None));
        assert!(marks.thread_is_new(&thread("t", 2, 150), None));
        let key = Key::Thread(ThreadId("t".into()));
        marks.read(&key, Some(4), 2, at(160), None);
        assert!(!marks.thread_is_new(&thread("t", 2, 150), Some(&said("ts", 4, 155))));
        assert!(marks.thread_is_new(&thread("t", 3, 170), Some(&said("ts", 4, 155))));
        assert!(marks.thread_is_new(&thread("t", 2, 150), Some(&said("ts", 5, 170))));
    }

    #[test]
    fn the_divider_goes_before_the_first_unread_said_message() {
        let mut marks = ReadMarks::default();
        marks.start(at(3));
        let key = Key::Session(sid("a"));
        marks.read(&key, Some(4), 0, at(10), None);
        let before = marks.before(&key);
        let list = [(2, at(1)), (4, at(5)), (9, at(20)), (12, at(30))];
        assert_eq!(new_at(&before, &list, false), Some(NewAt::Before(9)));
        assert_eq!(new_at(&before, &list, true), Some(NewAt::Before(9)));
        // 開いて既読にしたあとの位置からは、区切りは出ない（一度だけ）。
        marks.read(&key, Some(12), 0, at(40), None);
        assert_eq!(new_at(&marks.before(&key), &list, true), None);
        // 覚えのない会話は、数え始めた時刻より後の最初の発言の前。
        let fresh = marks.before(&Key::Session(sid("b")));
        assert_eq!(new_at(&fresh, &list, false), Some(NewAt::Before(4)));
    }

    #[test]
    fn says_there_is_more_above_when_the_oldest_loaded_reply_is_already_new() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        let key = Key::Session(sid("a"));
        marks.read(&key, Some(4), 0, at(10), None);
        let loaded = [(9, at(20)), (12, at(30))];
        // 前のページを読んでいなければ、どこから新着か分からない。
        assert_eq!(
            new_at(&marks.before(&key), &loaded, true),
            Some(NewAt::Earlier)
        );
        // 会話の初めまで読んでいれば、最初の発言の前に区切りを置く。
        assert_eq!(
            new_at(&marks.before(&key), &loaded, false),
            Some(NewAt::Before(9))
        );
    }

    #[test]
    fn the_thread_list_and_the_thread_count_posts_the_same_way() {
        let mut marks = ReadMarks::default();
        marks.start(at(100));
        let key = Key::Thread(ThreadId("t".into()));
        // 起点の発言から始めたばかりのスレッド（中身のない最初の投稿だけ）は、新着にしない。
        let mut anchored = thread("t", 1, 150);
        anchored.anchor.message = Some(deck_api::MessageRef {
            session: sid("s"),
            seq: 1,
        });
        assert!(!marks.thread_is_new(&anchored, None));
        let before = marks.before(&key);
        assert!(!before.post_is_new(0, at(150), false));
        // 2件目からは、一覧も中も新着にする。
        anchored.post_count = 2;
        assert!(marks.thread_is_new(&anchored, None));
        assert!(before.post_is_new(1, at(150), true));
        // 読んだ数を覚えたあとは、位置で比べる。
        marks.read(&key, None, 2, at(160), None);
        let before = marks.before(&key);
        assert!(!marks.thread_is_new(&anchored, None));
        assert!(!before.post_is_new(1, at(150), true));
        anchored.post_count = 3;
        assert!(marks.thread_is_new(&anchored, None));
        assert!(before.post_is_new(2, at(170), true));
    }

    #[test]
    fn looks_up_said_by_session_and_rebuilds_for_a_new_state() {
        let mut snapshot = empty_snapshot(at(0));
        snapshot.said = vec![said("a", 3, 1), said("b", 5, 2)];
        let mut index = SaidIndex::default();
        assert_eq!(index.get(&snapshot, &sid("b")), Some(said("b", 5, 2)));
        assert_eq!(index.get(&snapshot, &sid("c")), None);
        snapshot.said = vec![said("b", 6, 3)];
        snapshot.generated_at = at(1);
        assert_eq!(index.get(&snapshot, &sid("b")), Some(said("b", 6, 3)));
        assert_eq!(index.get(&snapshot, &sid("a")), None);
    }

    #[test]
    fn finds_said_messages_in_a_loaded_conversation() {
        use SaidKind::*;
        let list = [
            (1, Prompt, at(1)),
            (2, Text, at(2)),
            (3, Tool, at(3)),
            (4, Text, at(4)),
            (5, Notice, at(5)),
            (6, Text, at(6)),
        ];
        assert_eq!(said_in(&list, false), [(4, at(4)), (5, at(5)), (6, at(6))]);
        assert_eq!(said_in(&list, true), [(4, at(4)), (5, at(5))]);
    }

    #[test]
    fn counted_notices_are_drawn_as_notices() {
        // PR・Slack・Todo の知らせは、カードにせず普通の発言として出す。
        let plain = [
            "［Deck からの PR の知らせ］",
            "［Deck からの Slack の知らせ］",
            "［Deck からの Todo の知らせ］",
        ];
        for (prefix, _) in deck_api::KNOWN_NOTICE_PREFIXES {
            let card = crate::notice::parse(&format!("{prefix}本文")).is_some();
            assert_eq!(card, !plain.contains(&prefix), "{prefix}");
        }
    }

    #[test]
    fn round_trips_and_drops_bad_or_foreign_values() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        marks.read(&Key::Session(sid("a")), Some(1), 0, at(1), None);
        marks.read(&Key::Thread(ThreadId("t".into())), None, 3, at(2), None);
        let raw = marks.encode().unwrap();
        assert_eq!(ReadMarks::decode(&raw), marks);
        assert_eq!(ReadMarks::decode("not json"), ReadMarks::default());
        assert_eq!(
            ReadMarks::decode(r#"{"v":99,"floor":5,"items":{}}"#),
            ReadMarks::default()
        );
        assert!(ReadMarks::default().encode().is_none());
        // 長すぎる ID は覚えない。
        let long = sid(&"x".repeat(MAX_ID_BYTES + 1));
        assert!(!marks.read(&Key::Session(long), Some(1), 0, at(3), None));
    }

    #[test]
    fn caps_the_count_and_moves_the_floor_with_what_it_drops() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        for i in 0..=MAX_ENTRIES as i64 {
            marks.read(
                &Key::Session(sid(&format!("s{i}"))),
                Some(1),
                0,
                at(10 + i),
                None,
            );
        }
        assert_eq!(marks.len(), MAX_ENTRIES);
        assert!(marks.get(&Key::Session(sid("s0"))).is_none());
        // 捨てた会話の昔の発言は、未読に戻らない。
        assert_eq!(marks.floor(), at(10).unix_secs());
        assert!(!marks.session_is_new(&sid("s0"), Some(&said("s0", 1, 9))));
    }

    #[test]
    fn capping_does_not_hide_unread_replies_of_other_conversations() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        for i in 0..MAX_ENTRIES as i64 {
            marks.read(
                &Key::Session(sid(&format!("s{i}"))),
                Some(1),
                0,
                at(100 + i),
                None,
            );
        }
        // 一度も開いていない会話 x に、数え始めたあとの返答がある。
        let mut live = empty_snapshot(at(1_000));
        live.said = vec![said("x", 2, 50)];
        assert!(marks.session_is_new(&sid("x"), Some(&said("x", 2, 50))));
        marks.read(
            &Key::Session(sid("new")),
            Some(1),
            0,
            at(1_000),
            Some(&live),
        );
        assert_eq!(marks.len(), MAX_ENTRIES);
        // 捨てた位置の時刻（100）まで進めると x の返答が読んだことになるので、その手前で止める。
        assert_eq!(marks.floor(), at(49).unix_secs());
        assert!(marks.session_is_new(&sid("x"), Some(&said("x", 2, 50))));
    }

    #[test]
    fn prunes_sessions_that_are_gone_but_keeps_newer_marks_and_threads() {
        let mut marks = ReadMarks::default();
        marks.start(at(0));
        marks.read(&Key::Session(sid("gone")), Some(1), 0, at(10), None);
        marks.read(&Key::Session(sid("fresh")), Some(1), 0, at(500), None);
        marks.read(&Key::Thread(ThreadId("t".into())), None, 1, at(10), None);
        let snapshot = empty_snapshot(at(100));
        assert!(marks.prune(Some(&snapshot)));
        assert!(marks.get(&Key::Session(sid("gone"))).is_none());
        assert!(marks.get(&Key::Session(sid("fresh"))).is_some());
        assert!(marks.get(&Key::Thread(ThreadId("t".into()))).is_some());
        assert!(!marks.prune(None));
    }

    #[test]
    fn merges_unsaved_marks_by_taking_the_furthest_position() {
        let mut stored = ReadMarks::default();
        stored.start(at(0));
        stored.read(&Key::Session(sid("a")), Some(3), 0, at(10), None);
        let mut mine = stored.clone();
        mine.read(&Key::Session(sid("a")), Some(5), 0, at(20), None);
        mine.read(&Key::Session(sid("b")), Some(1), 0, at(20), None);
        let unsaved = mine.unsaved_against(&stored);
        assert_eq!(unsaved.len(), 2);
        let mut other_tab = stored.clone();
        other_tab.read(&Key::Session(sid("a")), Some(7), 0, at(30), None);
        let merged = other_tab.merged(&unsaved);
        assert_eq!(merged.get(&Key::Session(sid("a"))).unwrap().seq, Some(7));
        assert_eq!(merged.get(&Key::Session(sid("b"))).unwrap().seq, Some(1));
    }
}
