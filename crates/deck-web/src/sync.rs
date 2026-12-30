//! 通信の層と画面の層をつなぐ。スナップショットを取り、出来事を当て続けて、画面が読む信号を更新する。
//!
//! 画面はこの層の信号（[`Shared`]）だけを読む。通信の細部は知らない。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use deck_api::{DeckEvent, Rev, StateSnapshot, Timestamp};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::base::{Connection, DataMode, ModeState};
use crate::cache::{self, Stash};
use crate::chat::Chat;
use crate::client::{self, Stream, StreamNotice};
use crate::deck::{self, Applied};
use crate::reconnect::{self, CatchUp, Wake};
use crate::timeline;
use crate::{browser, mode};
/// 看板の取り直しをまとめる間隔。この間に届いた出来事は、1回の取り直しにまとめる。
const REFETCH_MS: i32 = 1_000;
/// 通信量を抑えるモードでの間隔。
const SAVER_REFETCH_MS: i32 = 10_000;
/// 手元の状態をブラウザに保存する間隔。変わっていなければ書かない。
const STORE_MS: i32 = 5_000;

/// 画面に渡す状態。
#[derive(Clone, Copy)]
pub struct Shared {
    pub snapshot: RwSignal<Option<StateSnapshot>>,
    /// `snapshot` が前回ブラウザに保存したもので、まだサービスから取れていない。
    pub cached: RwSignal<bool>,
    pub connection: RwSignal<Connection>,
    /// サービスの時計がブラウザの時計より進んでいる秒数（[`crate::pulse::clock_skew`]）。
    /// 最後に取った全体の応答で決める。相対時刻（`3分前`）や停滞の判定は、ブラウザの時刻にこれを足す。
    pub clock_skew: RwSignal<i64>,
    /// つなぎ直しを待っている間の、次に試すまでの秒数。待っていなければ `None`。
    pub retry_in: RwSignal<Option<u32>>,
    /// 「今すぐつなぐ」を押した回数。変わったら待ちを切り上げてつなぎ直す。
    pub connect_now: RwSignal<u32>,
    /// 通信量のモード。変えるのは [`choose_mode`] だけ（保存も一緒に行う）。
    pub mode: RwSignal<ModeState>,
    /// スレッドの出来事が届いたら増える（続けて届いた分は1回にまとめる）。全体を取り直したとき（切れたときのほか、
    /// 全体を読み直す決まりの出来事が届いたとき）も、抜けた分があるかもしれないので1回増える。スレッドの一覧と画面、
    /// 会話の発言の下の「スレッド N件」、進捗の画面が、取り直すきっかけに使う。
    pub thread_events: RwSignal<u32>,
    /// 切れたあと、つながり直した回数。切れたときには増えない。失敗したままの取得（`view::load::load_again`）の
    /// ほか、スレッドの会話と bot の一覧が、取り直すきっかけに使う。
    pub recovered: RwSignal<u32>,
    /// 開いている会話。会話の画面が開き、ストリームの出来事で中身が増える。
    pub chat: RwSignal<Chat>,
    /// ストリームで届いた全体の流れの行。
    pub timeline: RwSignal<timeline::Live>,
}

impl Shared {
    pub fn new() -> Self {
        // 前回の状態があれば、つながる前から出す。
        let stored = browser::stored_snapshot();
        Self {
            cached: RwSignal::new(stored.is_some()),
            snapshot: RwSignal::new(stored),
            connection: RwSignal::new(Connection::Connecting),
            clock_skew: RwSignal::new(0),
            retry_in: RwSignal::new(None),
            connect_now: RwSignal::new(0),
            mode: RwSignal::new(mode::initial(
                browser::stored_mode(),
                &browser::network_hint(),
            )),
            thread_events: RwSignal::new(0),
            recovered: RwSignal::new(0),
            chat: RwSignal::new(Chat::default()),
            timeline: RwSignal::new(timeline::Live::default()),
        }
    }
}

/// 利用者が選んだモードにして、ブラウザに保存する。
pub fn choose_mode(shared: Shared, chosen: DataMode) {
    browser::store_mode(chosen);
    shared.mode.set(mode::chosen(chosen));
}

/// 回線の情報が変わったら、モードを見直す。
fn watch_network(shared: Shared) {
    let before = Rc::new(Cell::new(mode::hint_reason(&browser::network_hint())));
    browser::watch_network(move || {
        let now = mode::hint_reason(&browser::network_hint());
        let next = mode::on_hint_change(shared.mode.get_untracked(), before.replace(now), now);
        if next != shared.mode.get_untracked() {
            shared.mode.set(next);
        }
    });
}

/// ストリームが生きているかを見る手がかり。
#[derive(Clone)]
struct Liveness {
    /// 最後に何か（つながった、出来事、`ping`）が届いた時刻（ミリ秒）。
    last_seen: Rc<Cell<f64>>,
    /// 前面に戻った、回線が戻ったなどで、すぐ開き直してほしい印。
    wake: Rc<Cell<bool>>,
    /// 「今すぐつなぐ」を押した回数と、最後に受け止めた回数。
    connect_now: RwSignal<u32>,
    connect_now_seen: Rc<Cell<u32>>,
    /// つながり直したあとに頼む読み直し。
    catch_up: Rc<RefCell<CatchUp>>,
}

impl Liveness {
    fn new(connect_now: RwSignal<u32>) -> Self {
        Self {
            last_seen: Rc::new(Cell::new(browser::now_ms())),
            wake: Rc::new(Cell::new(false)),
            connect_now,
            connect_now_seen: Rc::new(Cell::new(connect_now.get_untracked())),
            catch_up: Rc::default(),
        }
    }

    /// すぐ開き直してほしい（前面に戻った、回線が戻った、「今すぐつなぐ」を押した）。
    fn woken(&self) -> bool {
        self.wake.get() || self.connect_now.get_untracked() != self.connect_now_seen.get()
    }

    /// 開き直しのきっかけを受け止めた。
    fn settle(&self) {
        self.wake.set(false);
        self.connect_now_seen.set(self.connect_now.get_untracked());
    }

    /// つながった。
    fn online(&self, shared: Shared) {
        shared.connection.set(Connection::Online);
        self.catch_up.borrow_mut().online(browser::now_ms());
    }

    /// 切れた。
    fn offline(&self, shared: Shared, reason: String) {
        shared.connection.set(Connection::Offline(reason));
        self.catch_up.borrow_mut().lost();
    }

    /// 頼む読み直しがあれば、画面に頼む。2つの印は続けて進めるので、両方を見る画面も1回で済む。
    fn reread(&self, shared: Shared) {
        let Some(reread) = self.catch_up.borrow_mut().take(browser::now_ms()) else {
            return;
        };
        if reread.lost {
            shared.recovered.update(|n| *n = n.wrapping_add(1));
        }
        if reread.threads {
            shared.thread_events.update(|n| *n = n.wrapping_add(1));
        }
    }

    fn seen(&self) {
        self.last_seen.set(browser::now_ms());
    }

    fn stale(&self) -> bool {
        reconnect::is_stale(
            browser::now_ms(),
            self.last_seen.get(),
            browser::is_visible(),
        )
    }
}

/// 取得と購読を始める。以後は切れても自分でつなぎ直す。
pub fn start(shared: Shared) {
    watch_network(shared);
    let stream: Rc<RefCell<Option<Stream>>> = Rc::new(RefCell::new(None));
    // 看板のカードの計算した欄が古くなった印。
    let outdated = Rc::new(Cell::new(false));
    let liveness = Liveness::new(shared.connect_now);
    {
        let liveness = liveness.clone();
        browser::watch_wake(move |wake: Wake| {
            if reconnect::reopen_on_wake(wake, browser::now_ms(), liveness.last_seen.get()) {
                liveness.wake.set(true);
            }
        });
    }
    let stash = Rc::<RefCell<Stash>>::default();
    keep_stored(shared, Rc::clone(&stash));
    spawn_local(refetch_cards(
        shared,
        Rc::clone(&outdated),
        Rc::clone(&stash),
    ));
    spawn_local(run(shared, stream, outdated, liveness, stash));
}

/// 手元の状態を、変わっていれば数秒おきに、画面が隠れるときはすぐに、ブラウザに保存する。
/// 開き直したとき、つながる前にも前回の状態を出すためである。
fn keep_stored(shared: Shared, stash: Rc<RefCell<Stash>>) {
    let stored_rev: Rc<Cell<Option<Rev>>> = Rc::new(Cell::new(
        shared
            .snapshot
            .with_untracked(|s| s.as_ref().map(|s| s.rev)),
    ));
    let store = {
        let stored_rev = Rc::clone(&stored_rev);
        move || {
            // 前回の保存を読んだだけのときは書かない。
            if shared.cached.get_untracked() {
                return;
            }
            shared.snapshot.with_untracked(|s| {
                if let Some(s) = s
                    && stored_rev.get() != Some(s.rev)
                {
                    browser::store_snapshot(&stash.borrow(), s.rev, s.generated_at);
                    stored_rev.set(Some(s.rev));
                }
            });
        }
    };
    browser::watch_hide(store.clone());
    spawn_local(async move {
        loop {
            client::sleep(STORE_MS).await;
            store();
        }
    });
}

/// 取った応答の時刻から、サービスの時計とのずれを決め直す。
fn note_clock(shared: Shared, snapshot: &StateSnapshot) {
    let browser = Timestamp::from_unix_secs((browser::now_ms() / 1000.0) as i64);
    if let Some(browser) = browser
        && let Some(skew) = crate::pulse::clock_skew(
            snapshot.generated_at,
            browser,
            shared.clock_skew.get_untracked(),
        )
    {
        // 非同期の処理の中なので、信号が片付いていても（ないはず）止まらないようにする。
        let _ = shared.clock_skew.try_set(skew);
    }
}

/// 印が立っていれば、全体を取り直す。計算した欄は出来事で届かないためである。
/// 手元より古い版の応答と、つながっていない間の応答は捨てて、次の回に取り直す。
async fn refetch_cards(shared: Shared, outdated: Rc<Cell<bool>>, stash: Rc<RefCell<Stash>>) {
    loop {
        let saver = shared.mode.get_untracked().mode.is_saver();
        client::sleep(if saver { SAVER_REFETCH_MS } else { REFETCH_MS }).await;
        if !outdated.replace(false) {
            continue;
        }
        match client::fetch_state().await {
            Ok((fetched, text)) => {
                note_clock(shared, &fetched);
                let current = shared
                    .snapshot
                    .with_untracked(|s| s.as_ref().map(|s| s.rev));
                let connection = shared.connection.get_untracked();
                if reconnect::take_fetched(&connection, current, fetched.rev) {
                    stash.borrow_mut().restart(text, fetched.rev);
                    shared.snapshot.set(Some(fetched));
                } else {
                    outdated.set(true);
                }
            }
            // 接続の状態はストリームが表示する。ここでは次の回に取り直す。
            Err(_) => outdated.set(true),
        }
    }
}

/// 取って、購読する。失敗したら待ってやり直す（待ちは1秒から倍にして30秒まで、回数で止めない）。
/// モードが変わったとき、前面に戻ったとき、回線が戻ったとき、黙って死んだ接続に気づいたときは、
/// 全体は取り直さず、手元の版からストリームだけ開き直す。
async fn run(
    shared: Shared,
    stream: Rc<RefCell<Option<Stream>>>,
    outdated: Rc<Cell<bool>>,
    liveness: Liveness,
    stash: Rc<RefCell<Stash>>,
) {
    let mut need_state = true;
    let mut failures: u32 = 0;
    // 開き直しても覚えておく。開き直す前に呼んだ道具の結果が、あとから届くためである。
    let step_calls = Rc::<RefCell<deck::StepCalls>>::default();
    loop {
        liveness.settle();
        // 古いストリームは先に閉じる。取り直す間の出来事は、取ったあとの `since` で受け直す。
        stream.borrow_mut().take();
        liveness.catch_up.borrow_mut().reopening();
        if need_state {
            match client::fetch_state().await {
                Ok((snapshot, text)) => {
                    note_clock(shared, &snapshot);
                    stash.borrow_mut().restart(text, snapshot.rev);
                    shared.snapshot.set(Some(snapshot));
                    shared.cached.set(false);
                    shared.chat.update(Chat::mark_stale);
                    shared.timeline.update(timeline::Live::restart);
                    liveness.catch_up.borrow_mut().fetched();
                }
                Err(error) => {
                    liveness.offline(shared, error.to_string());
                    failures = failures.saturating_add(1);
                    pause(shared, reconnect::retry_delay(failures), &liveness).await;
                    continue;
                }
            }
        }
        let since = shared
            .snapshot
            .with_untracked(|s| s.as_ref().map(|s| s.rev))
            .unwrap_or_default();
        let opened_with = shared.mode.get_untracked().mode;
        // 取り直しの合図。`Gap` かストリームの終了で立てる。
        let resync = Rc::new(Cell::new(false));
        let notify = {
            let resync = Rc::clone(&resync);
            let outdated = Rc::clone(&outdated);
            let step_calls = Rc::clone(&step_calls);
            let liveness = liveness.clone();
            let stash = Rc::clone(&stash);
            move |notice: StreamNotice| {
                on_notice(
                    shared,
                    &resync,
                    &outdated,
                    &step_calls,
                    &liveness,
                    &stash,
                    notice,
                )
            }
        };
        // 開いた時から、届くまでの時間を数える。
        liveness.seen();
        match client::open_stream(since, opened_with.detail(), notify) {
            Ok(opened) => {
                *stream.borrow_mut() = Some(opened);
                // 取り直しの合図、モードの変更、開き直しのきっかけ、黙って死んだ接続のどれかを待つ。
                wait_for(|| {
                    let reopen = resync.get()
                        || shared.mode.get_untracked().mode != opened_with
                        || liveness.woken()
                        || liveness.stale();
                    // 開き直すなら、読み直しは、つながったあとの1回にまとめる。
                    if !reopen {
                        liveness.reread(shared);
                    }
                    reopen
                })
                .await;
                need_state = resync.get();
                if !need_state && (liveness.woken() || liveness.stale()) {
                    liveness.offline(shared, "つなぎ直している".into());
                }
                // つながったまま開き直すときは、待たずにすぐ開く。
                failures = 0;
            }
            Err(error) => {
                liveness.offline(shared, error.to_string());
                need_state = true;
                failures = failures.saturating_add(1);
                pause(shared, reconnect::retry_delay(failures), &liveness).await;
            }
        }
    }
}

/// `ms` だけ待つ。前面に戻った、回線が戻った、「今すぐつなぐ」を押したなどの印が立てば、そこで切り上げる。
/// 待つ間は、次に試すまでの秒数を画面に出す。
async fn pause(shared: Shared, ms: i32, liveness: &Liveness) {
    let until = browser::now_ms() + f64::from(ms);
    wait_for(|| {
        let now = browser::now_ms();
        let left = reconnect::seconds_left(now, until);
        if shared.retry_in.get_untracked() != Some(left) {
            shared.retry_in.set(Some(left));
        }
        liveness.woken() || now >= until
    })
    .await;
    shared.retry_in.set(None);
}

/// 条件が満たされるまで待つ。ブラウザは単一スレッドなので、短い間隔で見る。
async fn wait_for(done: impl Fn() -> bool) {
    while !done() {
        client::sleep(250).await;
    }
}

fn on_notice(
    shared: Shared,
    resync: &Cell<bool>,
    outdated: &Cell<bool>,
    step_calls: &RefCell<deck::StepCalls>,
    liveness: &Liveness,
    stash: &RefCell<Stash>,
    notice: StreamNotice,
) {
    if !matches!(notice, StreamNotice::Error { .. }) {
        liveness.seen();
    }
    match notice {
        StreamNotice::Open => liveness.online(shared),
        StreamNotice::Alive => {}
        StreamNotice::Event(event, text) => {
            if matches!(
                event.event,
                DeckEvent::ThreadCreated(_)
                    | DeckEvent::ThreadPostAdded(_)
                    | DeckEvent::ThreadPostDraftUpdated(_)
                    | DeckEvent::ThreadSessionStarted(_)
            ) {
                liveness.catch_up.borrow_mut().thread_event();
                if !resync.get() {
                    liveness.reread(shared);
                }
            }
            // 途中経過の文字は版を進めずに届くので、版を見る前に渡す。
            shared.chat.maybe_update(|chat| chat.apply(&event.event));
            if let DeckEvent::TimelineAppended(entry) = &event.event {
                shared
                    .timeline
                    .update(|live| live.entries.push(entry.clone()));
            }
            // 呼び出しを覚えるので、ほかの条件によらず必ず見せる。
            let changes_steps = step_calls.borrow_mut().changes_steps(&event.event);
            let changes_cards = changes_steps
                || deck::changes_cards(&event.event)
                || deck::changes_said(&event.event);
            let changes_state = cache::changes_state(&event.event);
            let mut applied = Applied::Stale;
            shared.snapshot.update(|current| {
                if let Some(snapshot) = current {
                    applied = deck::apply(snapshot, *event);
                }
            });
            match applied {
                Applied::Changed => {
                    if changes_state {
                        stash.borrow_mut().push(&text);
                    }
                    liveness.online(shared);
                    if changes_cards {
                        outdated.set(true);
                    }
                }
                Applied::Stale => {}
                // 続きを受けられない。全体を取り直す。
                Applied::Resync => {
                    resync.set(true);
                }
            }
        }
        StreamNotice::Error { closed } => {
            if closed {
                liveness.offline(shared, "出来事のストリームが終わった".into());
                resync.set(true);
            } else {
                // ブラウザが自分でつなぎ直す。つながるまでの間は前回の表示を残す。
                liveness.offline(shared, "つなぎ直している".into());
            }
        }
    }
}
