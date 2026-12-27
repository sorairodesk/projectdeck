//! 未読の印と「ここから新着」の区切りの画面側。決め事は [`crate::unread`]。
//!
//! 既読の位置の表はアプリが持つ（画面の Owner に属さない）。会話の画面は [`keep_read`] で、見えている
//! あいだ会話を既読に保ち、開く前の位置（区切りを置くのに使う）を受け取る。一覧とタブは
//! [`session_is_new`]・[`thread_is_new`] で印を出すかを決める。このタブで開いて見ている会話には印を
//! 出さない（既読にする前の一瞬に、印がちらつかないように）。
//!
//! 保存先（localStorage）は、ほかのタブと分け合う。書くときはいつも保存先を読み直し、その操作だけを
//! 当てて書く（[`change`]）。ほかのタブが書いたら `storage` の出来事で読み直す。書けなかった（容量切れ）
//! 既読の位置は、画面の中だけで続ける（[`UNSAVED`]）。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use deck_api::{
    AgentSession, BindingTarget, ProjectId, SessionId, SessionRole, StateSnapshot, ThreadListItem,
};
use leptos::prelude::*;

use crate::browser;
use crate::sort::SmallSort;
use crate::sync::Shared;
use crate::unread::{self, Before, Key, NewAt, ReadMarks, SaidIndex};
use crate::view::minute;
use crate::view::session::PaneScroll;
use crate::view::small::{Memo, effect, memo};

thread_local! {
    /// この端末の既読の位置。アプリが開いている間ずっと持つ。
    static MARKS: ArcRwSignal<ReadMarks> =
        ArcRwSignal::new(browser::stored_read_marks().unwrap_or_default());
    /// この画面で既読にしたが、保存先に書けなかった位置。保存先を読み直したときに足す。
    static UNSAVED: RefCell<ReadMarks> = RefCell::new(ReadMarks::default());
    /// このタブで開いて見ている会話。印を出さない。
    static OPEN: ArcRwSignal<HashSet<Key>> = ArcRwSignal::new(HashSet::new());
    /// タブが前面にあるか。
    static VISIBLE: ArcRwSignal<bool> = ArcRwSignal::new(browser::is_visible());
    /// サービスの時計とのずれ（[`install`] が受け取る）。
    static SKEW: Cell<Option<RwSignal<i64>>> = const { Cell::new(None) };
    /// サービスから取った今の状態（[`install`] が受け取る）。数を上限に収めるときに使う。
    static SNAPSHOT: Cell<Option<RwSignal<Option<StateSnapshot>>>> = const { Cell::new(None) };
    /// 人に向けた最新の発言をセッションで引く表。
    static SAID: RefCell<SaidIndex> = RefCell::new(SaidIndex::default());
    /// [`install`] を済ませたか。
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// 既読の位置の表で読む。読んだところは、表が変わったときに描き直す。
fn with<R>(read: impl FnOnce(&ReadMarks) -> R) -> R {
    MARKS.with(|marks| marks.with(read))
}

/// このタブで開いて見ている会話か。
fn is_open(key: &Key) -> bool {
    OPEN.with(|open| open.with(|open| open.contains(key)))
}

/// 人に向けた最新の発言（[`StateSnapshot::said`]）。
fn said_of(snapshot: &StateSnapshot, id: &SessionId) -> Option<deck_api::SessionSaid> {
    SAID.with_borrow_mut(|index| index.get(snapshot, id))
}

/// Deck が起動して持っているセッションか。既読の位置は、これだけ覚える（観測しているだけの
/// セッションには、サービスが人に向けた発言を返さないので、印も区切りも出さない）。
pub fn owned(snapshot: Option<&StateSnapshot>, id: &SessionId) -> bool {
    snapshot.is_some_and(|s| {
        s.sessions
            .iter()
            .any(|session| &session.id == id && session.ownership.accepts_send())
    })
}

/// セッションに、まだ読んでいない人に向けた発言（bot の返答か節目の知らせ）があるか。
pub fn session_is_new(snapshot: &StateSnapshot, id: &SessionId) -> bool {
    let Some(said) = said_of(snapshot, id) else {
        return false;
    };
    !is_open(&Key::Session(id.clone())) && with(|marks| marks.session_is_new(id, Some(&said)))
}

/// スレッドに、まだ読んでいない投稿か会話の発言があるか。
pub fn thread_is_new(snapshot: Option<&StateSnapshot>, thread: &ThreadListItem) -> bool {
    let said = snapshot
        .zip(thread.session.as_ref())
        .and_then(|(s, id)| said_of(s, id));
    !is_open(&Key::Thread(thread.id.clone()))
        && with(|marks| marks.thread_is_new(thread, said.as_ref()))
}

/// 企画の bot（企画に紐づく統括のセッション）のある企画。
pub(super) fn projects_with_bot(snapshot: &StateSnapshot) -> Vec<&ProjectId> {
    snapshot
        .bindings
        .iter()
        .filter_map(|binding| match &binding.target {
            BindingTarget::Project(project) => snapshot
                .sessions
                .iter()
                .any(|s| s.id == binding.session && s.role == Some(SessionRole::Coordinator))
                .then_some(project),
            _ => None,
        })
        .collect()
}

/// 企画の bot が作業の知らせで伝える作業のセッションか。bot のある企画の作業・Track に紐づく作業用の
/// セッションは、終わりや判断待ちを bot が知らせるので、Agent の印には数えない（一覧の行には出す）。
pub(super) fn reported_by_bot(
    snapshot: &StateSnapshot,
    bots: &[&ProjectId],
    session: &AgentSession,
) -> bool {
    session.role == Some(SessionRole::Work)
        && snapshot.bindings.iter().any(|binding| {
            binding.session == session.id
                && match &binding.target {
                    BindingTarget::Project(project) => bots.contains(&project),
                    BindingTarget::Work(work) => bots.contains(&&work.project),
                    BindingTarget::Track(track) => snapshot
                        .tracks
                        .iter()
                        .any(|card| &card.track.id == track && bots.contains(&&card.track.project)),
                }
        })
}

/// Agent の一覧に出るセッション（bot を除く）のうち、まだ読んでいない人に向けた発言があるもの。
pub(super) fn agents_unread(snapshot: &StateSnapshot) -> impl Iterator<Item = &AgentSession> {
    snapshot.sessions.iter().filter(|session| {
        session.role != Some(SessionRole::Coordinator) && session_is_new(snapshot, &session.id)
    })
}

/// Agent の一覧のどれかに新着があるか（「すべて既読にする」を出すか）。
pub fn agents_any_new(snapshot: &StateSnapshot) -> bool {
    agents_unread(snapshot).next().is_some()
}

/// Agent の入口に出す印。bot が知らせる作業のセッションは数えない（[`reported_by_bot`]）。
pub fn agents_have_new(snapshot: &StateSnapshot) -> bool {
    let bots = projects_with_bot(snapshot);
    agents_unread(snapshot).any(|session| !reported_by_bot(snapshot, &bots, session))
}

/// Agent の一覧のセッション（bot を除く）を、今の人に向けた最新の発言まで既読にする。
pub fn read_all_agents(snapshot: &StateSnapshot) {
    let now = server_now();
    let targets: Vec<(SessionId, u32)> = snapshot
        .sessions
        .iter()
        .filter(|s| s.role != Some(SessionRole::Coordinator) && s.ownership.accepts_send())
        .filter_map(|s| said_of(snapshot, &s.id).map(|said| (s.id.clone(), said.seq)))
        .collect();
    if targets.is_empty() {
        return;
    }
    change(|marks| {
        let mut changed = false;
        for (id, seq) in targets {
            changed |= marks.read(&Key::Session(id), Some(seq), 0, now, Some(snapshot));
        }
        changed
    });
}

/// 企画の bot（企画に紐づく統括のセッション）に、新着があるか。
pub fn bot_has_new(snapshot: &StateSnapshot, project: &ProjectId) -> bool {
    snapshot.bindings.iter().any(|binding| {
        matches!(&binding.target, BindingTarget::Project(id) if id == project)
            && snapshot.sessions.iter().any(|session| {
                session.id == binding.session
                    && session.role == Some(SessionRole::Coordinator)
                    && session_is_new(snapshot, &session.id)
            })
    })
}

/// どれかの企画の bot に、新着があるか。
pub fn any_bot_has_new(snapshot: &StateSnapshot) -> bool {
    snapshot
        .projects
        .iter()
        .any(|p| bot_has_new(snapshot, &p.id))
}

/// 画面の中の表を `table` にする（違うときだけ描き直す）。
fn replace(all: &ArcRwSignal<ReadMarks>, table: ReadMarks) {
    all.try_maybe_update(|marks| {
        let changed = *marks != table;
        if changed {
            *marks = table;
        }
        (changed, ())
    });
}

/// 保存先を読み直し、`update` だけを当てて書く（ほかのタブの変更を消さない）。`update` が何か変えたら
/// 保存する。保存先が使えない、読めないときは、画面の中の表に当てる。書けなかったときは、書けなかった分を
/// 画面の中だけで続ける。
fn change(update: impl FnOnce(&mut ReadMarks) -> bool) {
    let all = MARKS.with(Clone::clone);
    let stored = browser::stored_read_marks();
    let mut table = match &stored {
        Some(stored) => UNSAVED.with_borrow(|unsaved| stored.merged(unsaved)),
        None => all.try_with_untracked(Clone::clone).unwrap_or_default(),
    };
    let changed = update(&mut table);
    if changed && let Some(stored) = &stored {
        let unsaved = if browser::store_read_marks(&table) {
            ReadMarks::default()
        } else {
            table.unsaved_against(stored)
        };
        UNSAVED.replace(unsaved);
    }
    replace(&all, table);
}

/// ほかのタブが書いた既読の位置を読み直す。保存先が読めなければ、画面の中の表をそのまま使う。
fn reload() {
    let Some(stored) = browser::stored_read_marks() else {
        return;
    };
    let table = UNSAVED.with_borrow(|unsaved| stored.merged(unsaved));
    MARKS.with(|all| replace(all, table));
}

/// サービスから取った今の状態で（追わずに）読む。まだなければ `None`。
fn with_live<R>(read: impl FnOnce(Option<&StateSnapshot>) -> R) -> R {
    match SNAPSHOT.get() {
        Some(snapshot) => {
            let mut read = Some(read);
            let out = snapshot.try_with_untracked(|s| (read.take().unwrap())(s.as_ref()));
            match out {
                Some(out) => out,
                None => (read.take().unwrap())(None),
            }
        }
        None => read(None),
    }
}

/// 今の時刻（サービスの時計に寄せたもの）。
fn server_now() -> deck_api::Timestamp {
    match SKEW.get() {
        Some(skew) => minute::server_now(skew),
        None => crate::view::time::now(),
    }
}

/// 見張りを付ける。アプリの初めに、画面ごとの Owner より上（[`crate::view::root::Root`]）で1度だけ呼ぶ。
///
/// - ほかのタブが保存先を書いたとき（`storage` の出来事）と、画面が前面に戻ったときに読み直す。
/// - サービスから今の状態を取ったら、未読を数え始め（初めてのときだけ）、もうないセッションの位置を捨てる。
pub fn install(shared: Shared) {
    if INSTALLED.replace(true) {
        return;
    }
    SKEW.set(Some(shared.clock_skew));
    SNAPSHOT.set(Some(shared.snapshot));
    browser::watch_storage(unread::STORAGE_KEY, reload);
    browser::watch_wake(|_| {
        reload();
        VISIBLE.with(|visible| visible.try_set(browser::is_visible()));
    });
    browser::watch_hide(|| {
        VISIBLE.with(|visible| visible.try_set(browser::is_visible()));
    });
    // 取り直すたびに読み書きしないよう、セッションの顔ぶれが変わったときだけ片付ける。
    let sessions = memo(move |_| {
        let live = shared.cached.try_get() == Some(false);
        shared.snapshot.with(|s| {
            s.as_ref().filter(|_| live).map(|s| {
                let mut ids: Vec<String> = s.sessions.iter().map(|x| x.id.0.clone()).collect();
                ids.small_sort();
                ids
            })
        })
    });
    effect(move |_| {
        if sessions.try_with(Option::is_none) != Some(false) {
            return;
        }
        shared.snapshot.try_with_untracked(|s| {
            if let Some(s) = s {
                change(|marks| {
                    let started = marks.start(s.generated_at);
                    marks.prune(Some(s)) || started
                });
            }
        });
    });
}

/// 開いている会話と、既読にする位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub key: Key,
    /// 人に向けた最新の発言の `seq`。まだなければ `None`。
    pub seq: Option<u32>,
    /// スレッドの投稿の数（セッションでは 0）。
    pub posts: u32,
}

/// 会話が画面に見えているか。看板の右の欄の中に置かれ、その欄が畳まれている（狭い画面で閉じている）
/// ときは見えていない。
fn on_screen(pane: Option<PaneScroll>) -> bool {
    let Some(pane) = pane else {
        return true;
    };
    pane.node
        .try_get_untracked()
        .flatten()
        .is_none_or(|node| node.client_width() > 0)
}

/// 欄の開け閉めを知らせる。看板の右の欄のように、畳むと会話が見えなくなる欄を置く側が `provide_context`
/// で渡す。変わったら、見えているかを確かめ直す。
#[derive(Clone, Copy)]
pub struct PaneShown(pub Signal<bool>);

/// 開いている会話を、見えているあいだ既読に保つ。返すのは、その会話を初めて見たときの開く前の位置
/// （「ここから新着」の区切りを一度だけ置くのに使う）。会話が替われば、替わった先の開く前の位置にする。
///
/// 見えているとは、タブが前面にあり、会話が畳まれた欄の中にないこと。見えているあいだは、このタブの
/// 一覧とタブに、その会話の印を出さない。
pub fn keep_read(target: Memo<Option<Reading>>) -> ReadSignal<Option<(Key, Before)>> {
    let before = RwSignal::new(None::<(Key, Before)>);
    let pane = use_context::<PaneScroll>();
    let shown = use_context::<PaneShown>();
    let showing = RwSignal::new(None::<Key>);
    let leave = move || {
        if let Some(key) = showing.try_get_untracked().flatten() {
            OPEN.with(|open| {
                open.try_update(|open| {
                    open.remove(&key);
                })
            });
            showing.try_set(None);
        }
    };
    effect(move |_| {
        let visible = VISIBLE.with(|v| v.try_get()).unwrap_or(true);
        if let Some(PaneShown(shown)) = shown {
            shown.track();
        }
        let Some(target) = target.try_get().flatten() else {
            leave();
            return;
        };
        // 既読にする前に、開く前の位置を覚える。
        let known = before
            .try_with_untracked(|b| b.as_ref().is_some_and(|(key, _)| *key == target.key))
            .unwrap_or(true);
        if !known {
            let mark = MARKS.with(|m| m.with_untracked(|m| m.before(&target.key)));
            before.try_set(Some((target.key.clone(), mark)));
        }
        if !(visible && on_screen(pane)) {
            leave();
            return;
        }
        if showing.try_get_untracked().flatten().as_ref() != Some(&target.key) {
            leave();
            OPEN.with(|open| {
                open.try_update(|open| {
                    open.insert(target.key.clone());
                })
            });
            showing.try_set(Some(target.key.clone()));
        }
        let now = server_now();
        with_live(|live| {
            change(|marks| marks.read(&target.key, target.seq, target.posts, now, live));
        });
    });
    on_cleanup(move || {
        if let Some(key) = showing.try_get_untracked().flatten() {
            OPEN.with(|open| {
                open.try_update(|open| {
                    open.remove(&key);
                })
            });
        }
    });
    before.read_only()
}

/// 一覧の行やタブに添える「新着」の印。
#[component]
pub fn NewMark() -> impl IntoView {
    view! { <span class="new-mark" title="新着あり" data-ui="new-mark">"新着"</span> }
}

/// アイコンに重ねる、小さな新着の印。読み上げでは「新着あり」と読む。
#[component]
pub fn NewDot() -> impl IntoView {
    view! { <span class="new-dot" role="img" aria-label="新着あり" title="新着あり" data-ui="new-dot"></span> }
}

/// 会話の中の「ここから新着」の区切り。会話の `<ol class="posts">` の中に置く。
#[component]
pub fn NewBreak() -> impl IntoView {
    view! {
        <li class="new-break" role="separator" aria-label="ここから新着" data-ui="new-break">
            <span class="new-break-label">"ここから新着"</span>
        </li>
    }
}

/// 読み込んだ発言より前にも新着があるときに、会話の先頭に出す断り。会話の `<ol class="posts">` の
/// 先頭に置く。
#[component]
pub fn EarlierNew() -> impl IntoView {
    view! {
        <li class="new-break new-break-earlier" role="note" data-ui="new-earlier">
            <span class="new-break-label">"これより前にも新着があります"</span>
        </li>
    }
}

/// `new_at` が `seq` の発言の前を指すあいだ「ここから新着」の区切りを出す。区切りを置く発言の前に置く。
pub fn break_before(
    new_at: impl Fn() -> Option<NewAt> + Send + Sync + 'static,
    seq: u32,
) -> impl IntoView {
    break_if(move || new_at() == Some(NewAt::Before(seq)))
}

/// `new_at` が読み込んだ発言より前を指すあいだ、先頭に断りを出す。会話の先頭に置く。
pub fn earlier_if(new_at: impl Fn() -> Option<NewAt> + Send + Sync + 'static) -> impl IntoView {
    move || (new_at() == Some(NewAt::Earlier)).then(|| view! { <EarlierNew /> })
}

/// `here` が真のあいだ「ここから新着」の区切りを出す。区切りを置く発言の前に置く。
pub fn break_if(here: impl Fn() -> bool + Send + Sync + 'static) -> impl IntoView {
    move || here().then(|| view! { <NewBreak /> })
}

/// セッションの会話の、人に向けた最新の発言の `seq`。サービスの値（全体の状態）と、読み込んだ発言の
/// うちの新しいほう（全体の状態を取り直す前に届いた返答も、見ていれば既読にする）。
pub fn latest_seq(
    snapshot: Option<&StateSnapshot>,
    session: &SessionId,
    loaded: Option<u32>,
) -> Option<u32> {
    snapshot
        .and_then(|s| said_of(s, session))
        .map(|said| said.seq)
        .max(loaded)
}
