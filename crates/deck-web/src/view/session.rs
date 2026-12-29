//! セッションの会話。発言を時系列で出し、下に答えを待っているものと入力欄を固定する。
//! 送れるかどうかはサービスが返すセッションの値で決める（[`chat::can_operate`]）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{
    AgentSession, AttentionItem, BindingRequest, BindingTarget, BlockId, ChannelRef, ContentBlock,
    ConversationMessage, Detail, Freshness, IdempotencyKey, MessageRef, MessageRole, OmitReason,
    ProjectId, Provider, SessionId, SessionRole, SessionState, ThreadAnchor, Timestamp, Truncation,
    WaitHold, WorkBinding, WorkRef,
};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;

use crate::agent_list;
use crate::attach;
use crate::base::{Connection, DataMode};
use crate::chat::{self, PAGE_LIMIT};
use crate::client;
use crate::codex::{self, Offer};
use crate::day_break::Dated;
use crate::review_head::{self, Turn};
use crate::route;
use crate::sync::Shared;
use crate::threads;
use crate::unread;
use crate::view::attach::ConversationImage;
use crate::view::checkpoint::SessionCheckpointsView;
use crate::view::choices::chat_markdown_view;
use crate::view::codex::{CloseButton, CloseConfirm, Closing, StartGuide};
use crate::view::codex_import::{ImportPanel, ImportWarning};
use crate::view::day_break::{DayBreak, dated_rows};
use crate::view::diff::{ReviewDraft, ReviewPending};
use crate::view::markdown::markdown_view;
use crate::view::notice_card::NoticeCard;
use crate::view::parts::{BackLink, Chip, Notice, NoticeKind, PageHead};
use crate::view::preview::PreviewView;
use crate::view::quote_reply::quote_button;
use crate::view::review_head::LazyReviewPane;
use crate::view::saver::saver_signal;
use crate::view::small::{For, Memo, Show, click_fn, effect, memo, spawn_local};
use crate::view::start_thread::{StartThreadButton, ThreadLinks};
use crate::view::steps::StepList;
use crate::view::terminal::{self, LazyTerminalPanel};
use crate::view::time::{local_time, now, utc_offset_secs};
use crate::view::trace::SessionTraceView;
use crate::view::unread as reads;

/// 観測しているだけのセッションの会話を取り直す間隔。発言の出来事が届かないので、自分で取る。
const OBSERVE_MS: i32 = 10_000;
/// 一番下からこの距離（px）までなら、新しい発言に合わせて下へ送る。
const FOLLOW_PX: f64 = 48.0;

/// 会話をページではなく欄の中でスクロールするとき（看板の右の bot の欄）の、欄とその追いかけの状態。
/// 欄を置く側が `provide_context` で渡し、欄の `scroll` で [`PaneScroll::on_scroll`] を呼ぶ。
#[derive(Clone, Copy)]
pub struct PaneScroll {
    pub node: NodeRef<leptos::html::Div>,
    following: StoredValue<bool>,
    last_top: StoredValue<f64>,
    /// 一番下から離れているか。「最新へ」のボタンを出す目印。
    pub away: RwSignal<bool>,
}

impl PaneScroll {
    pub fn new() -> Self {
        Self {
            node: NodeRef::new(),
            following: StoredValue::new(true),
            last_top: StoredValue::new(0.0),
            away: RwSignal::new(false),
        }
    }

    /// 欄のスクロールの位置と高さ。欄が片付いたあと（画面を移った直後に届いた出来事など）は `None`。
    fn scroll(self) -> Option<(f64, f64, f64)> {
        let node = self.node.try_get_untracked().flatten()?;
        Some((
            f64::from(node.scroll_top()),
            f64::from(node.client_height()),
            f64::from(node.scroll_height()),
        ))
    }

    /// 一番下へ送り、追いかけを再開する。
    pub fn jump_to_latest(self) {
        self.following.try_set_value(true);
        self.away.try_set(false);
        scroll_to_bottom_in(Some(self));
    }

    /// 一番下を追いかけているなら、すぐ一番下へ送る。欄の下の入力欄が伸びて、会話の見える
    /// 高さが変わったときに呼ぶ（次の描画を待つと、一度ずれた位置が見えてしまう）。
    pub fn keep_bottom(self) {
        if self.following.try_get_value() != Some(true) {
            return;
        }
        if let Some(node) = self.node.try_get_untracked().flatten() {
            node.set_scroll_top(node.scroll_height());
        }
    }

    /// 欄をスクロールしたとき。一番下の近くなら追いかけ、上へ戻ったらやめる。
    pub fn on_scroll(self) {
        let Some((top, view, height)) = self.scroll() else {
            return;
        };
        self.away.try_set(height - top - view > FOLLOW_PX);
        if height - top - view <= FOLLOW_PX {
            self.following.try_set_value(true);
        } else if self.last_top.try_get_value().is_some_and(|last| top < last) {
            self.following.try_set_value(false);
        }
        self.last_top.try_set_value(top);
    }
}

/// ページ全体のスクロールの位置と高さ。
fn page_scroll() -> Option<(f64, f64, f64)> {
    let window = web_sys::window()?;
    let height = window.document()?.document_element()?.scroll_height();
    let view = window.inner_height().ok()?.as_f64()?;
    Some((window.scroll_y().ok()?, view, f64::from(height)))
}

fn near_bottom() -> bool {
    page_scroll().is_some_and(|(top, view, height)| height - top - view <= FOLLOW_PX)
}

fn scroll_to(top: f64) {
    if let Some(window) = web_sys::window() {
        window.scroll_to_with_x_and_y(0.0, top);
    }
}

pub(super) fn scroll_to_bottom() {
    scroll_to_bottom_in(None);
}

/// 一番下へ送る。`pane` があれば欄の中を、なければページを送る。
/// 送るのは次の描画の前なので、それまでに画面を移って欄が片付いていたら何もしない。
pub(super) fn scroll_to_bottom_in(pane: Option<PaneScroll>) {
    request_animation_frame(move || match pane {
        Some(pane) => {
            if let Some(node) = pane.node.try_get_untracked().flatten() {
                node.set_scroll_top(node.scroll_height());
            }
        }
        None => {
            if let Some((_, _, height)) = page_scroll() {
                scroll_to(height);
            }
        }
    });
}

/// `tail`（末尾の発言の目印）が変わったら、一番下を見ているときだけ追いかける。
/// 欄の中に置かれたとき（[`PaneScroll`] が渡されているとき）は、欄の中を追いかける。
pub(super) fn follow_bottom<T>(tail: Memo<T>)
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    if let Some(pane) = use_context::<PaneScroll>() {
        effect(move |previous: Option<()>| {
            tail.get();
            if previous.is_none() || pane.following.get_value() {
                scroll_to_bottom_in(Some(pane));
            }
        });
        return;
    }
    // 発言が足されたあとに測ると、大きい発言で「下にいない」と判定してしまうので、
    // 追いかけるかどうかはスクロールしたときに決めておく。上へ戻ったらやめる。
    let following = StoredValue::new(true);
    let last_top = StoredValue::new(0.0);
    let on_scroll = window_event_listener(leptos::ev::scroll, move |_| {
        let Some((top, _, _)) = page_scroll() else {
            return;
        };
        if near_bottom() {
            following.try_set_value(true);
        } else if last_top.try_get_value().is_some_and(|last| top < last) {
            following.try_set_value(false);
        }
        last_top.try_set_value(top);
    });
    on_cleanup(move || on_scroll.remove());
    effect(move |previous: Option<()>| {
        tail.get();
        if previous.is_some() && following.get_value() {
            scroll_to_bottom();
        }
    });
}

/// セッションの画面で出しているもの。作業用のセッションだけ、作業の変更（diff）とチェックポイントを
/// 出せる。実行の記録（トレース）は、Deck が起動したセッションなら出せる。作っているアプリは、Track に紐づいた
/// 作業用のセッションで出す。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionTab {
    Chat = 0,
    Diff = 1,
    Checkpoints = 2,
    Trace = 3,
    Preview = 4,
    Terminal = 5,
}

/// 今の縦のスクロールの位置（`pane` があれば欄の中、なければページ）。
fn scroll_top(pane: Option<PaneScroll>) -> Option<f64> {
    match pane {
        Some(pane) => pane
            .node
            .try_get_untracked()
            .flatten()
            .map(|node| f64::from(node.scroll_top())),
        None => page_scroll().map(|(top, _, _)| top),
    }
}

/// 縦のスクロールを `top` へ戻す。
fn scroll_top_to(pane: Option<PaneScroll>, top: f64) {
    match pane {
        Some(pane) => {
            if let Some(node) = pane.node.try_get_untracked().flatten() {
                node.set_scroll_top(top as i32);
            }
        }
        None => scroll_to(top),
    }
}

/// 画面に出すセッションと、その値を作った時刻。
#[derive(Clone, PartialEq)]
struct Info {
    session: AgentSession,
    generated_at: Timestamp,
    /// サービスとつながっているか。
    online: bool,
    /// 利用枠が切れて止まり、枠が戻るのを待っているなら、枠が戻っても続けられないわけ（なければ中は `None`）。
    limited: Option<Option<WaitHold>>,
    /// 前の Codex が作業フォルダに残っているかもしれず、起こせないなら、そのわけ。
    held: Option<&'static str>,
}

impl Info {
    /// 古い値の状態は、事実として出さない。
    fn state_label(&self) -> &'static str {
        if self.limited().is_some() {
            chat::LIMIT_LABEL
        } else if self.paused_since().is_some() {
            chat::PAUSED_LABEL
        } else if self
            .session
            .freshness
            .for_display(self.generated_at, now())
            .is_fresh()
        {
            codex::state_label(&self.session)
        } else {
            "未確認"
        }
    }

    /// 枠が戻るのを待っているか。サービスとつながっていない間は、応答が古くなったら出さない（一時停止と同じ決まり）。
    fn limited(&self) -> Option<Option<WaitHold>> {
        self.limited.filter(|_| self.is_current())
    }

    fn is_current(&self) -> bool {
        let shown = Freshness::Fresh.for_display(self.generated_at, now());
        self.online || shown.is_fresh()
    }

    /// Deck の更新のために一時停止した時刻（[`chat::paused_shown`]）。
    fn paused_since(&self) -> Option<Timestamp> {
        chat::paused_shown(&self.session, self.generated_at, now(), self.online)
    }
}

fn is_online(shared: Shared) -> bool {
    shared.connection.with(|c| matches!(c, Connection::Online))
}

#[component]
pub fn SessionPage(shared: Shared, session: SessionId) -> impl IntoView {
    // 知らせずに替える。画面を移るときは、前の画面を外す前にここが動く。前の画面の値はもう片付いているので、
    // 前の画面の `chat` を読む部品に知らせると、片付いた値を読んで異常終了する。この画面の読み手は、このあとで
    // 作るので、替えたあとの会話を読む。
    shared
        .chat
        .update_untracked(|chat| chat.open(session.clone()));
    // 発言の「引用して返す」が、下の入力欄へ入れる口。
    crate::view::composer::ComposerSlot::provide();
    // 変更の行へのコメント（送る前のレビュー）。端末の中にセッションごとに残す。
    let review = ReviewDraft::new(&session);
    // 看板の「アプリ」から来たときは、作っているアプリを先に出す。
    let hash = web_sys::window().and_then(|w| w.location().hash().ok());
    let tab = RwSignal::new(match hash {
        Some(hash) if route::opens_app(&hash, &session) => SessionTab::Preview,
        Some(hash) if route::opens_terminal(&hash, &session) => SessionTab::Terminal,
        _ => SessionTab::Chat,
    });
    let id = StoredValue::new(session);
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = Arc::clone(&alive);
        move || alive.store(false, Ordering::Relaxed)
    });

    // 一覧にまだないセッション（起動した直後など）は、1件を取る。
    let fetched = RwSignal::new(None::<Info>);
    // 起動に使った AI の構成（一覧の状態には入らないので、1件を取ったときの値）。
    let agent_configs = RwSignal::new(None::<String>);
    let info = memo(move |_| {
        let online = is_online(shared);
        let listed = shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            let session = s
                .sessions
                .iter()
                .find(|x| id.with_value(|id| &x.id == id))?;
            Some(Info {
                session: session.clone(),
                generated_at: s.generated_at,
                online,
                limited: chat::limit_wait(s, session).map(|waiting| waiting.hold),
                held: codex::held_note(s.codex.as_ref(), &session.id),
            })
        });
        listed.or_else(|| fetched.get().map(|info| Info { online, ..info }))
    });
    // 変更を出せるのは、Deck が持つ作業用のセッション（worktree がある）だけ。
    let can_diff = memo(move |_| {
        info.with(|i| {
            i.as_ref().is_some_and(|i| {
                i.session.role == Some(SessionRole::Work) && i.session.ownership.accepts_send()
            })
        })
    });
    // 実行の記録は、Deck が起動して記録を残すセッション（見ているだけのものにはない）。
    let can_trace = memo(move |_| {
        info.with(|i| {
            i.as_ref()
                .is_some_and(|i| i.session.ownership.accepts_send())
        })
    });
    // 作っているアプリは、Track に紐づいた作業だけ（dev server は Track ごとに1つ）。
    let preview_track = memo(move |_| {
        let track = shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            id.with_value(|id| crate::preview::track_of(&s.bindings, &s.tracks, id))
        })?;
        can_diff.get().then_some(track)
    });
    let showing_preview =
        memo(move |_| preview_track.get().is_some() && tab.get() == SessionTab::Preview);
    let showing_trace = memo(move |_| can_trace.get() && tab.get() == SessionTab::Trace);
    let showing_diff = memo(move |_| can_diff.get() && tab.get() == SessionTab::Diff);
    let showing_terminal = memo(move |_| can_diff.get() && tab.get() == SessionTab::Terminal);
    let showing_checkpoints = memo(move |_| can_diff.get() && tab.get() == SessionTab::Checkpoints);
    let away_from_chat = memo(move |_| {
        showing_diff.get()
            || showing_checkpoints.get()
            || showing_preview.get()
            || showing_trace.get()
            || showing_terminal.get()
    });
    // アプリの様子も、初めて開いたときに読む。開いたアプリは、タブを替えても残す（Memo にして、Track が
    // 替わったときだけ作り直す。作り直すと、枠の中のアプリが初めからになる）。
    let preview_shown = memo(move |before: Option<&Option<deck_api::TrackId>>| {
        let opened = before.is_some_and(Option::is_some);
        (opened || showing_preview.get())
            .then(|| preview_track.get())
            .flatten()
    });
    // 実行の記録も、初めて開いたときに読む（開き直すたびに取り直す）。
    let trace_mounted = RwSignal::new(false);
    effect(move |_| {
        if showing_trace.get() {
            trace_mounted.try_set(true);
        }
    });
    // 変更は初めて開いたときに読み、そのあとはタブを替えても描いたまま隠すだけにする（開いたファイル、
    // 横のスクロール、書きかけのコメントが残る）。
    let diff_mounted = RwSignal::new(false);
    effect(move |_| {
        if showing_diff.get() {
            diff_mounted.try_set(true);
        }
    });
    // ターミナルも、初めて開いたときに読み、タブを替えてもつないだままにする。
    let terminal_mounted = RwSignal::new(false);
    effect(move |_| {
        if showing_terminal.get() {
            terminal_mounted.try_set(true);
        }
    });
    // チェックポイントも、初めて開いたときに読む。
    let checkpoints_mounted = RwSignal::new(false);
    effect(move |_| {
        if showing_checkpoints.get() {
            checkpoints_mounted.try_set(true);
        }
    });
    // ファイルを戻したら、描いてある変更は古いので片付け、次に開いたときに読み直させる。
    let on_restored = Callback::new(move |()| {
        diff_mounted.try_set(false);
    });
    let codex_state = memo(move |_| info.with(|i| i.as_ref().map(|i| i.session.state)));
    let session_state = Signal::derive(move || {
        info.try_with(|i| i.as_ref().map(|i| i.session.state))
            .flatten()
    });
    // タブごとの縦のスクロールの位置。替えたら、そのタブで見ていた所へ戻す。
    let pane = use_context::<PaneScroll>();
    // ページ全体のスクロールで一番下から離れたか。「最新へ」のボタンを出す目印。
    // 欄の中のときは PaneScroll.away を使う（dot 画面の jump-latest と同じ目印）。
    // ページ全体のときだけ window のスクロールを聞く。描いた直後の位置でも出るよう、初期値は今の位置で決める。
    let page_away = RwSignal::new(!near_bottom());
    if pane.is_none() {
        let page_scroll_listener = window_event_listener(leptos::ev::scroll, move |_| {
            page_away.try_set(!near_bottom());
        });
        on_cleanup(move || page_scroll_listener.remove());
    }
    let away = Signal::derive(move || match pane {
        Some(pane) => pane.away.get(),
        None => page_away.get(),
    });
    // 「変更」の頭の要約と PR の結果（#483）。つながらない間は、手元の値が古くなるのを1分ごとに見る。
    let minute = crate::view::minute::local();
    let review_now = memo(move |_| {
        minute.get();
        info.with(|i| {
            i.as_ref().map_or((Turn::Unknown, false), |i| {
                let halted = i.paused_since().is_some() || i.limited().is_some();
                let current = i.is_current();
                (review_head::turn(i.session.state, halted, current), current)
            })
        })
    });
    // 出している変更が、作業の今の所まで追いついているかを見る。
    let progress = memo(move |_| {
        shared.chat.with(|c| {
            (c.loaded() && id.with_value(|id| c.is(id)))
                .then(|| review_head::progress(c.messages()))
        })
    });
    let to_latest = move || match pane {
        Some(pane) => pane.jump_to_latest(),
        None => scroll_to_bottom(),
    };
    let jump_latest = move |_| to_latest();
    let tab_tops = StoredValue::new([None::<f64>; 6]);
    let switch_tab = move |to: SessionTab| {
        let Some(from) = tab.try_get_untracked() else {
            return;
        };
        if from == to {
            return;
        }
        let top = scroll_top(pane);
        tab_tops.try_update_value(|tops| tops[from as usize] = top);
        tab.try_set(to);
        match tab_tops.try_with_value(|tops| tops[to as usize]).flatten() {
            Some(back) => request_animation_frame(move || scroll_top_to(pane, back)),
            // アプリから開いて、会話を初めて出すとき。
            None if to == SessionTab::Chat => request_animation_frame(to_latest),
            None => {}
        }
    };
    effect(move |_| {
        if id.with_value(terminal::wanted) {
            switch_tab(SessionTab::Terminal);
        }
    });
    let missing = RwSignal::new(None::<String>);
    spawn_local(async move {
        match client::fetch_session(&id.get_value()).await {
            Ok(response) => {
                agent_configs.try_set(chat::launch_label(
                    &response.launches,
                    response.session.cli_version.as_deref(),
                    &response.agent_configs,
                ));
                fetched.try_set(Some(Info {
                    session: response.session,
                    generated_at: response.generated_at,
                    // 出すときに、今の値で置き換える。
                    online: true,
                    // 一覧にまだない、起動した直後の会話。
                    limited: None,
                    held: None,
                }));
            }
            Err(error) => {
                missing.try_set(Some(error.to_string()));
            }
        }
    });

    // 最新のページを取る。開いたとき、つなぎ直したとき、送ったあとに呼ぶ。
    // 長いツール出力と添付は、開くまで取らないので、いつも先頭だけを頼む。
    let error = RwSignal::new(None::<String>);
    let refresh = Callback::new(move |()| {
        spawn_local(async move {
            let session = id.get_value();
            match client::fetch_messages(&session, None, PAGE_LIMIT, Detail::Summary).await {
                Ok(page) => {
                    let first = shared.chat.with_untracked(|c| !c.loaded());
                    let follow = first || near_bottom();
                    if error.try_set(None).is_none() {
                        shared.chat.maybe_update(|chat| {
                            let ours = chat.is(&page.session);
                            chat.put_latest(page);
                            ours
                        });
                        if follow && away_from_chat.try_get_untracked() != Some(true) {
                            scroll_to_bottom();
                        }
                    }
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
        });
    });
    let stale = memo(move |_| shared.chat.with(chat::Chat::stale));
    // Memo は読むまで計算されず、`track()` だけでは変化が届かないので、値を読む。
    effect(move |_| {
        stale.get();
        refresh.run(());
    });

    // 省データへ切り替えたら、途中経過は届かなくなる。
    let saver = memo(move |_| shared.mode.get().mode == DataMode::Saver);
    effect(move |_| {
        if saver.get() {
            shared.chat.update(chat::Chat::drop_partial);
        }
    });

    // 観測しているだけのセッションは、出来事が来ないので定期的に取り直す。省データでは取らない。
    let observed = memo(move |_| {
        info.with(|i| {
            i.as_ref()
                .is_some_and(|i| !i.session.ownership.accepts_send())
        })
    });
    spawn_local(async move {
        loop {
            client::sleep(OBSERVE_MS).await;
            if !alive.load(Ordering::Relaxed) {
                break;
            }
            if observed.try_get_untracked() == Some(true)
                && saver.try_get_untracked() == Some(false)
            {
                refresh.run(());
            }
        }
    });

    // 発言からスレッドを始めるときの、企画とチャンネル。紐づけのない会話からは始められない。
    let channel = memo(move |_| {
        shared.snapshot.with(|s| {
            let s = s.as_ref()?;
            id.with_value(|id| threads::session_channel(&s.bindings, &s.tracks, id))
        })
    });
    let links = ThreadLinks::provide(shared, move || {
        channel.with(|c| c.as_ref().map(|(project, _)| project.clone()))
    });

    // 新しい発言や途中経過が来たら、一番下を見ているときだけ追いかける。変更やチェックポイントを見ている
    // 間は追わず（読んでいるものが下へ送られないように）、会話へ戻ったときに追いつく。
    let tail = memo(
        move |previous: Option<&(Option<u32>, Option<usize>, usize)>| {
            if away_from_chat.get()
                && let Some(previous) = previous
            {
                return *previous;
            }
            // スレッドへの入口の行が増えたときも、一番下がずれないように追いかける。
            let links = links.count();
            shared.chat.with(|c| {
                (
                    c.messages().last().map(|m| m.seq),
                    c.partial().map(str::len),
                    links,
                )
            })
        },
    );
    follow_bottom(tail);

    let loading_older = RwSignal::new(false);
    let load_older = move |_| {
        let Some(before) = shared.chat.with_untracked(chat::Chat::oldest) else {
            return;
        };
        loading_older.set(true);
        spawn_local(async move {
            let session = id.get_value();
            match client::fetch_messages(&session, Some(before), PAGE_LIMIT, Detail::Summary).await
            {
                Ok(page) => {
                    if error.try_set(None).is_none() {
                        // 読んでいた発言が動かないように、増えた高さだけ下へ送る。
                        let before = page_scroll();
                        shared.chat.update(|chat| chat.put_older(page));
                        request_animation_frame(move || {
                            if let (Some((top, _, old)), Some((_, _, new))) =
                                (before, page_scroll())
                            {
                                scroll_to(top + new - old);
                            }
                        });
                    }
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            loading_older.try_set(false);
        });
    };

    let messages = move || {
        shared.chat.with(|c| {
            c.messages()
                .filter(|m| chat::is_shown(m))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let all_rows = memo(move |_| {
        let session = id.get_value();
        chat::group_rows(
            messages()
                .into_iter()
                .map(|m| (session.clone(), m))
                .collect(),
            |(_, m)| chat::is_quiet(m),
        )
    });
    // 未読：見えているあいだ既読に保ち、開く前の位置から「ここから新着」の区切りを一度だけ置く。
    // 数えるのは人に向けた発言（bot の返答と節目の知らせ）だけで、自分の発言とツールの行は数えない。
    let said_here = memo(move |_| {
        let busy = info.with(|i| i.as_ref().is_some_and(|i| i.session.state.in_turn()));
        shared.chat.with(|c| {
            if !id.with_value(|id| c.is(id)) {
                return Vec::new();
            }
            let list: Vec<_> = c.messages().map(|m| (m.seq, m.said_kind(), m.at)).collect();
            unread::said_in(&list, busy)
        })
    });
    let reading = memo(move |_| {
        // 会話を出していないあいだ（アプリから開いたときなど）は、読んだことにしない。
        if away_from_chat.get() {
            return None;
        }
        let session = id.get_value();
        let loaded = said_here.with(|list| list.last().map(|(seq, _)| *seq));
        // 既読の位置は Deck が持つセッションだけ覚える。
        let seq = shared.snapshot.with(|s| {
            reads::owned(s.as_ref(), &session)
                .then(|| reads::latest_seq(s.as_ref(), &session, loaded))
        })?;
        Some(reads::Reading {
            key: unread::Key::Session(session),
            seq,
            posts: 0,
        })
    });
    let before = reads::keep_read(reading);
    let new_at = memo(move |_| {
        before.with(|before| {
            let (_, before) = before.as_ref()?;
            let has_older = shared.chat.with(|c| c.has_older());
            said_here.with(|list| unread::new_at(before, list, has_older))
        })
    });

    let session_busy = Signal::derive(move || {
        info.with(|i| i.as_ref().is_some_and(|i| chat::is_busy(i.session.state)))
    });
    // 会話の情報が後から届いても、先に描いた発言の名前が変わるように、信号で渡す。
    let assistant = Signal::from(memo(move |_| {
        let provider = info.with(|i| i.as_ref().map(|i| i.session.provider));
        codex::agent_name(provider.unwrap_or(Provider::ClaudeCode))
    }));
    // 途中経過は、省データの間は出さない。
    let partial = move || {
        (!saver.get())
            .then(|| shared.chat.with(|c| c.partial().map(str::to_string)))
            .flatten()
    };

    view! {
        <SessionHead shared=shared info=info agent_configs=agent_configs />
        <Show when=move || can_trace.get()>
            <div class="tabs session-tabs" role="group" aria-label="出すもの">
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Chat
                    aria-pressed=move || (tab.get() == SessionTab::Chat).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Chat))
                >
                    "会話"
                </button>
                <Show when=move || can_diff.get()>
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Diff
                    aria-pressed=move || (tab.get() == SessionTab::Diff).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Diff))
                >
                    {move || match review.count() {
                        0 => "変更".to_string(),
                        count => format!("変更・コメント {count}"),
                    }}
                </button>
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Checkpoints
                    aria-pressed=move || (tab.get() == SessionTab::Checkpoints).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Checkpoints))
                >
                    "チェックポイント"
                </button>
                </Show>
                <Show when=move || preview_track.get().is_some()>
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Preview
                    aria-pressed=move || (tab.get() == SessionTab::Preview).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Preview))
                >
                    "アプリを見る"
                </button>
                </Show>
                <Show when=move || can_diff.get()>
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Terminal
                    aria-pressed=move || (tab.get() == SessionTab::Terminal).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Terminal))
                >
                    "ターミナル"
                </button>
                </Show>
                <button
                    type="button"
                    class="tab"
                    class:on=move || tab.get() == SessionTab::Trace
                    aria-pressed=move || (tab.get() == SessionTab::Trace).to_string()
                    on:click=click_fn(move |_| switch_tab(SessionTab::Trace))
                >
                    "実行の記録"
                </button>
            </div>
        </Show>
        {move || {
            (info.with(Option::is_none))
                .then(|| missing.get())
                .flatten()
                .map(|m| view! { <Notice kind=NoticeKind::Error>{format!("セッションを取得できません：{m}")}</Notice> })
        }}
        <Show when=move || diff_mounted.get() && can_diff.get()>
            <div class="session-pane" hidden=move || !showing_diff.get()>
                <LazyReviewPane
                    shared=shared
                    session=id
                    review=review
                    now=review_now
                    progress=progress
                    failed=Signal::derive(move || error.with(Option::is_some))
                    on_chat=Callback::new(move |()| switch_tab(SessionTab::Chat))
                />
            </div>
        </Show>
        <Show when=move || checkpoints_mounted.get() && can_diff.get()>
            <div class="session-pane" hidden=move || !showing_checkpoints.get()>
                <SessionCheckpointsView
                    session=id
                    state=session_state
                    shown=Signal::derive(move || showing_checkpoints.get())
                    agent=assistant
                    on_restored=on_restored
                />
            </div>
        </Show>
        {move || preview_shown.get().map(|track| view! {
            <div class="session-pane" hidden=move || !showing_preview.get()>
                <PreviewView track=track session=id.get_value() shown=Signal::derive(move || showing_preview.get()) />
            </div>
        })}
        <Show when=move || terminal_mounted.get() && can_diff.get()>
            <div class="session-pane" hidden=move || !showing_terminal.get()>
                <LazyTerminalPanel
                    session=id.get_value()
                    shown=Signal::derive(move || showing_terminal.get())
                    saver=Signal::derive(move || saver.get())
                />
            </div>
        </Show>
        <Show when=move || trace_mounted.get() && can_trace.get()>
            <div class="session-pane" hidden=move || !showing_trace.get()>
                <SessionTraceView
                    session=id
                    shown=Signal::derive(move || showing_trace.get())
                    labels=Signal::derive(move || {
                        shared.chat.with(|c| crate::subagents::labels(c.messages().map(|m| &**m)))
                    })
                />
            </div>
        </Show>
        <div class="session-pane" hidden=move || away_from_chat.get()>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{format!("会話を取得できません：{m}")}</Notice> })}
            <Show when=move || shared.chat.with(|c| c.has_older())>
                <div class="actions">
                    <button type="button" disabled=move || loading_older.get() on:click=click_fn(load_older)>
                        "これより前の発言を読み込む"
                    </button>
                </div>
            </Show>
            {move || {
                let (loaded, empty) = shared.chat.with(|c| (c.loaded(), c.messages().next().is_none()));
                if !loaded && error.with(Option::is_none) {
                    view! { <p class="weak loading"><span class="spinner" aria-hidden="true"></span>"取得中…"</p> }.into_any()
                } else if loaded && empty {
                    // 一覧に出す「最後の発言」（`last_message_preview`）はあるのに履歴が空のときは、
                    // 「発言はない」と言わずに、読み込めていないことと最後の発言を出す（一覧と食い違わない）。
                    let preview = info.with(|i| i.as_ref().and_then(|i| i.session.last_message_preview.clone()));
                    view! { <p class="weak" data-ui="session-empty">{chat::empty_history_text(preview.as_deref())}</p> }.into_any()
                } else {
                    ().into_any()
                }
            }}
            <ol class="posts" aria-label="会話">
                {reads::earlier_if(move || new_at.get())}
                <For
                    each=move || all_rows.with(|rows| dated_rows(rows))
                    key=|(key, _)| key.clone()
                    children=move |(_, entry)| match entry {
                        Dated::Day(date) => view! { <DayBreak date=date /> }.into_any(),
                        Dated::Item(chat::Row::One((session, message))) => {
                            let seq = message.seq;
                            view! {
                                {reads::break_before(move || new_at.get(), seq)}
                                <Message shared=shared session=StoredValue::new(session) channel=channel message=message assistant=assistant />
                            }
                            .into_any()
                        }
                        Dated::Item(chat::Row::Quiet(list)) => {
                            let first = (list[0].0.clone(), list[0].1.seq);
                            view! { <QuietGroup shared=shared channel=channel first=first rows=all_rows busy=session_busy assistant=assistant /> }.into_any()
                        }
                    }
                />
                {move || {
                    partial().map(|text| view! {
                        <li class="card post">
                            <p class="meta">{move || format!("{}・返答中", assistant.get())}</p>
                            {markdown_view(&text)}
                        </li>
                    })
                }}
            </ol>
            <Show when=move || info.with(|i| i.as_ref().is_some_and(|i| i.session.provider == Provider::Codex))>
                <ImportPanel session=id state=codex_state />
            </Show>
        </div>
        // ターミナルの上には重ねない（打つ行が隠れる）。書きかけは残す。
        <div class="chat-foot session-foot" hidden=move || showing_terminal.get()>
            <Show when=move || away.get()>
                <button type="button" class="jump-latest" on:click=click_fn(jump_latest)>
                    "最新へ ↓"
                </button>
            </Show>
            <Footer shared=shared info=info id=id refresh=refresh review=review tab=tab />
        </div>
    }
}

/// 戻る先、名前、役割、状態と、モデル・推論の強さ・端末・最後の観測・使用量・紐づく作業。
/// 作業に紐づくセッション（Track につながった Issue を含む）は、その作業の画面へ戻る。
#[component]
fn SessionHead(
    shared: Shared,
    info: Memo<Option<Info>>,
    agent_configs: RwSignal<Option<String>>,
) -> impl IntoView {
    let place = memo(move |_| {
        let id = info.with(|i| i.as_ref().map(|i| i.session.id.clone()))?;
        shared
            .snapshot
            .with(|s| s.as_ref().map(|s| agent_list::place_of(s, &id)))
    });
    let back = memo(move |_| place.with(|p| p.as_ref().and_then(|p| p.work.clone())));
    view! {
        <PageHead>
            {move || match back.get() {
                Some((work, _)) => view! {
                    <a class="button" href=route::work_href(&work)>{format!("← #{} へ", work.issue.0)}</a>
                }
                .into_any(),
                None => view! { <BackLink href=route::HOME_HREF label="企画へ" /> }.into_any(),
            }}
        </PageHead>
        {move || info.get().map(|info| {
            let role = chat::role_label(info.session.role);
            let name = info.session.name.clone().unwrap_or_else(|| format!("{role}の会話"));
            let facts = agent_list::session_facts(&info.session, now(), utc_offset_secs()).join("・");
            // 再起動のあと Deck がこのセッションをどう扱ったか。記録がなければ出さない。
            let restart = info
                .session
                .restart_handling
                .as_ref()
                .map(|h| agent_list::restart_label(h, now(), utc_offset_secs()));
            // 更新のあとも、続きは枠が戻ってから頼むので、枠のほうを先に言う。
            let limited = info.limited().map(chat::limit_note);
            let paused = info
                .paused_since()
                .filter(|_| limited.is_none())
                .map(|since| chat::paused_note(since, info.session.paused_hold, now()));
            let codex = codex::standing_note(&info.session);
            let held = info.held.filter(|_| info.is_current());
            view! {
                <div class="reading-row">
                    <h2>{name}</h2>
                    <Chip>{role}</Chip>
                    <Chip>{info.state_label()}</Chip>
                </div>
                <p class="meta session-facts" data-ui="session-facts">{facts}</p>
                {codex.map(|text| view! {
                    <p class="meta session-facts" data-ui="session-codex">{text}</p>
                })}
                {limited.map(|text| view! {
                    <p class="meta session-facts" data-ui="session-limited">{text}</p>
                })}
                {paused.map(|text| view! {
                    <p class="meta session-facts" data-ui="session-paused">{text}</p>
                })}
                {held.map(|text| view! {
                    <p class="meta session-facts" data-ui="session-held">{text}</p>
                })}
                {restart.map(|text| view! {
                    <p class="meta session-facts session-restart" data-ui="session-restart">{text}</p>
                })}
            }
        })}
        {move || agent_configs.get().map(|label| view! {
            <p class="meta session-facts" data-ui="session-agent-config">{label}</p>
        })}
        // 右の欄（判断待ち）が畳まれている幅でも、このセッションの判断待ちへ行けるようにする。
        // 広い画面では右の欄が同じことを出すので、CSS で隠す（130-chat-sessions.css）。
        {move || {
            let (project, work) = place.get().map(|p| (p.project, p.work)).unwrap_or_default();
            let waiting = info.with(|i| i.as_ref().map(|i| i.session.id.clone())).map(|id| {
                shared.snapshot.with(|s| {
                    s.as_ref().map_or_else(Vec::new, |s| {
                        chat::waiting(s, &id).into_iter().map(|a| a.id.clone()).collect::<Vec<_>>()
                    })
                })
            }).unwrap_or_default();
            let (attention_href, attention_label) = match waiting.as_slice() {
                [] => (route::ATTENTION_HREF.to_owned(), "このセッションの判断待ちはありません".to_owned()),
                [first, ..] => (route::attention_href(first), format!("このセッションの判断待ち {} 件", waiting.len())),
            };
            view! {
                <p class="session-place" data-ui="session-place">
                    {project.map(|(id, name)| view! { <a href=route::works_href(&id)>{name}</a> })}
                    {work.map(|(work, title)| {
                        let label = if title.is_empty() {
                            format!("#{}", work.issue.0)
                        } else {
                            format!("#{} {title}", work.issue.0)
                        };
                        view! { <a href=route::work_href(&work)>{label}</a> }
                    })}
                    <a class="session-attention" href=attention_href data-ui="session-attention">{attention_label}</a>
                </p>
            }
        }}
    }
}

/// 畳んだ行の中身を、行の外の開閉の状態を保ったまま更新できるよう、行は先頭の発言で見分ける。
pub(super) type RowItem = (SessionId, Arc<ConversationMessage>);

pub(super) fn row_key(row: &chat::Row<RowItem>) -> (SessionId, u32, bool) {
    match row {
        chat::Row::One((s, m)) => (s.clone(), m.seq, false),
        chat::Row::Quiet(list) => (list[0].0.clone(), list[0].1.seq, true),
    }
}

/// 続けて並んだツールの発言を畳んだ1行。押すと中身を開く。実行中なら読み込み中の表示を添える。
/// 行が増えても作り直さず、開いたままにする。
#[component]
pub(super) fn QuietGroup(
    shared: Shared,
    channel: Memo<Option<(ProjectId, ChannelRef)>>,
    first: (SessionId, u32),
    rows: Memo<Vec<chat::Row<RowItem>>>,
    /// 会話が処理の途中か。止まった会話のツールは、結果が来なくても実行中と見せない。
    busy: Signal<bool>,
    #[prop(into)] assistant: Signal<&'static str>,
) -> impl IntoView {
    let first = StoredValue::new(first);
    let items = memo(move |_| {
        let first = first.get_value();
        rows.with(|rows| {
            rows.iter()
                .find_map(|row| match row {
                    chat::Row::Quiet(list) if list[0].0 == first.0 && list[0].1.seq == first.1 => {
                        Some(list.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        })
    });
    let is_last = move || {
        let first = first.get_value();
        rows.with(|rows| match rows.last() {
            Some(chat::Row::Quiet(list)) => list[0].0 == first.0 && list[0].1.seq == first.1,
            _ => false,
        })
    };
    let label = move || {
        let count = items.with(|l| chat::tool_count(l.iter().map(|(_, m)| m.as_ref())));
        if count == 0 {
            "・・・".to_string()
        } else {
            format!("・・・ ツール {count}件")
        }
    };
    let pending = move || {
        busy.get()
            && is_last()
            && items.with(|l| chat::has_pending_tool(l.iter().map(|(_, m)| m.as_ref())))
    };
    view! {
        <li class="quiet">
            <details class="fold">
                <summary>
                    {label}
                    {move || pending().then(|| view! { <span class="spinner" aria-label="実行中"></span> })}
                </summary>
                <ol class="posts">
                    <For
                        each=move || items.get()
                        key=|(s, m)| (s.clone(), m.seq)
                        children=move |(session, message)| view! { <Message shared=shared session=StoredValue::new(session) channel=channel message=message assistant=assistant /> }
                    />
                </ol>
            </details>
        </li>
    }
}

fn speaker(message: &ConversationMessage, assistant: &'static str) -> &'static str {
    // ツールの結果と、その中の画像（スクリーンショットなど）だけの発言は、利用者の発言ではない
    // （deck-sources の記録の読み取りと同じ決まり）。
    let only_results = message.blocks.iter().all(|block| {
        matches!(
            block,
            ContentBlock::ToolResult(_) | ContentBlock::Attachment(_)
        )
    }) && message
        .blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolResult(_)));
    match message.role {
        MessageRole::User | MessageRole::System if only_results => "ツールの結果",
        MessageRole::User => "あなた",
        MessageRole::Assistant => assistant,
        MessageRole::System => "システム",
    }
}

#[component]
pub(super) fn Message(
    shared: Shared,
    session: StoredValue<SessionId>,
    channel: Memo<Option<(ProjectId, ChannelRef)>>,
    message: Arc<ConversationMessage>,
    /// 返答の発言者の名前。
    #[prop(into)]
    assistant: Signal<&'static str>,
) -> AnyView {
    let who = {
        let message = message.clone();
        move || speaker(&message, assistant.get())
    };
    let at = local_time(message.at);
    // 引用やスレッドの起点にできるのは、本文のある自分と返答の発言。サブエージェントの中の発言は除く。
    let text = message.text();
    let origin = (message.role != MessageRole::System
        && message.parent_tool_use_id.is_none()
        && !text.is_empty())
    .then_some(message.seq);
    let blocks = message
        .blocks
        .iter()
        .map(|block| block_view(shared, session, block))
        .collect_view();
    // dot へ届いた Deck やほかのエージェントの知らせは、普通の発言と見分けがつくカードにする。
    if message.role == MessageRole::User
        && let Some(notice) = crate::notice::parse(&text)
    {
        return view! {
            <li class="post-notice-row">
                <NoticeCard notice=notice at=local_time(message.at) />
            </li>
        }
        .into_any();
    }
    let role = match message.role {
        MessageRole::User => "card post post-user",
        MessageRole::Assistant => "card post post-assistant",
        MessageRole::System => "card post post-system",
    };
    view! {
        <li class=role>
            <p class="meta">{
                let (who, at) = (who.clone(), at.clone());
                move || format!("{}・{at}", who())
            }</p>
            {blocks}
            <crate::view::attach::AttachmentThumbs attachments=message.attachments.clone() saver=saver_signal(shared) />
            {origin.map(|seq| move || {
                let mine = message.role == MessageRole::User;
                let who = who();
                view! {
                    <div class="actions post-actions">
                        {quote_button(&text, who, mine, &at)}
                        <StartFrom
                            session=session
                            channel=channel
                            seq=seq
                            of=format!("{who}（{at}）の発言")
                        />
                    </div>
                }
            })}
        </li>
    }
    .into_any()
}

/// この発言を起点にスレッドを始めるボタンと、この発言から作ったスレッドへの入口。
#[component]
fn StartFrom(
    session: StoredValue<SessionId>,
    channel: Memo<Option<(ProjectId, ChannelRef)>>,
    seq: u32,
    /// どの発言か（[`StartThreadButton`] の `of`）。
    of: String,
) -> impl IntoView {
    move || {
        channel.get().map(|(project, channel)| {
            let of = of.clone();
            let anchor = ThreadAnchor {
                channel,
                message: Some(MessageRef {
                    session: session.get_value(),
                    seq,
                }),
            };
            view! { <StartThreadButton project=project anchor=anchor of=of /> }
        })
    }
}

fn block_view(shared: Shared, session: StoredValue<SessionId>, block: &ContentBlock) -> AnyView {
    match block {
        ContentBlock::Text(text) => chat_markdown_view(&text.text),
        ContentBlock::ToolUse(tool) => view! {
            <ToolBlock
                shared=shared
                session=session
                label=format!("ツール：{}", tool.name)
                block_id=tool.block_id.clone()
                preview=tool.input_preview.clone()
                truncation=tool.truncation.clone()
            />
        }
        .into_any(),
        ContentBlock::ToolResult(tool) => view! {
            <ToolBlock
                shared=shared
                session=session
                label=if tool.is_error { "結果（失敗）".to_string() } else { "結果".to_string() }
                block_id=tool.block_id.clone()
                preview=tool.preview.clone()
                truncation=tool.truncation.clone()
            />
        }
        .into_any(),
        ContentBlock::Attachment(file) => {
            if !attach::shows_inline(&file.media_type) {
                let note = attach::unavailable_note(&file.media_type, file.total_bytes);
                return view! { <p class="weak">{note}</p> }.into_any();
            }
            let Some(session) = session.try_get_value() else {
                return ().into_any();
            };
            // 読み込んでも高さが変わらない箱に出す（下へ送った会話が、画像の読み込みで押し上がらない）。
            view! {
                <div class="attach-thumbs attach-session">
                    <ConversationImage
                        src=attach::block_path(&session, &file.block_id)
                        alt=attach::image_alt("会話の画像", &file.media_type, Some(file.total_bytes))
                        load_label=attach::load_label("画像", Some(file.total_bytes))
                        failed_note="画像を読み込めませんでした。".to_string()
                        saver=saver_signal(shared)
                    />
                </div>
            }
            .into_any()
        }
        // 省データで省いた添付。種類が分からないので、押してから取り、画像でなければ案内にする。
        ContentBlock::Omitted(omitted) if omitted.reason == OmitReason::Detail => {
            match &omitted.block_id {
                Some(block_id) => {
                    let Some(session) = session.try_get_value() else {
                        return ().into_any();
                    };
                    view! {
                        <div class="attach-thumbs attach-session">
                            <ConversationImage
                                src=attach::block_path(&session, block_id)
                                alt="会話の添付".to_string()
                                load_label=attach::load_label("添付", None)
                                failed_note="読み込めませんでした（画像でない添付は Web では開けません）。"
                                    .to_string()
                                saver=saver_signal(shared)
                            />
                        </div>
                    }
                    .into_any()
                }
                None => view! { <p class="weak">"添付があります（本文は取得していません）。"</p> }
                    .into_any(),
            }
        }
        ContentBlock::Omitted(_) => ().into_any(),
    }
}

/// ツールの入力か結果。畳んだ行には先頭の1行だけを出し、開いたときに全文を取る。省データでは取らない。
#[component]
fn ToolBlock(
    shared: Shared,
    session: StoredValue<SessionId>,
    label: String,
    block_id: BlockId,
    preview: String,
    truncation: Option<Truncation>,
) -> impl IntoView {
    let summary = format!("{label}　{}", chat::head_line(&preview));
    let total = truncation.map(|t| chat::size_label(t.total_bytes));
    let truncated = total.is_some();
    let open = RwSignal::new(false);
    let full = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let block_id = StoredValue::new(block_id);
    let saver = move || shared.mode.get().mode == DataMode::Saver;
    effect(move |_| {
        if !truncated || !open.get() || saver() || full.with_untracked(Option::is_some) {
            return;
        }
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match client::fetch_block(&session.get_value(), &block_id.get_value()).await {
                Ok(body) => {
                    full.try_set(Some(body.text));
                    error.try_set(None);
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    });
    let preview = StoredValue::new(preview);
    view! {
        <details
            class="fold"
            on:toggle=move |ev| {
                let details = event_target::<leptos::web_sys::HtmlElement>(&ev);
                open.set(details.has_attribute("open"));
            }
        >
            <summary>{summary}</summary>
            <Show when=move || open.get()>
                <pre class="preview">{move || full.get().unwrap_or_else(|| preview.get_value())}</pre>
                {
                    let total = total.clone();
                    move || {
                        let total = total.clone()?;
                        if full.with(Option::is_some) {
                            return None;
                        }
                        let note = if saver() {
                            format!("省データの間は先頭だけを出します（全体は{total}）。")
                        } else if let Some(error) = error.get() {
                            format!("全文を取得できません：{error}")
                        } else {
                            format!("全文を取得中…（{total}）")
                        };
                        Some(view! { <p class="hint">{note}</p> })
                    }
                }
            </Show>
        </details>
    }
}

/// 下に固定する部分。答えを待っているもの、入力欄、中断。
#[component]
fn Footer(
    shared: Shared,
    info: Memo<Option<Info>>,
    id: StoredValue<SessionId>,
    refresh: Callback<()>,
    review: ReviewDraft,
    tab: RwSignal<SessionTab>,
) -> impl IntoView {
    let operable = memo(move |_| info.with(|i| i.as_ref().map(|i| chat::can_operate(&i.session))));
    let waiting = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map_or_else(Vec::new, |s| {
                id.with_value(|id| chat::waiting(s, id))
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
        })
    });
    view! {
        <div class="composer">
            <StepList shared=shared id=id />
            <Show when=move || !waiting.with(Vec::is_empty)>
                <section class="composer-waiting" aria-label="答えを待っているもの">
                    {move || waiting.get().into_iter().map(waiting_view).collect_view()}
                </section>
            </Show>
            {move || match operable.get() {
                None => ().into_any(),
                Some(true) => view! { <SessionComposer shared=shared info=info id=id refresh=refresh review=review tab=tab /> }.into_any(),
                Some(false) => {
                    let note = if info.with_untracked(|i| {
                        i.as_ref().is_some_and(|i| i.session.role == Some(SessionRole::Coordinator))
                    }) {
                        "統括 bot との会話は、bot の画面で行います。"
                    } else {
                        "観測しているだけのセッションです。読むことだけできます。"
                    };
                    view! { <p class="weak">{note}</p> }.into_any()
                }
            }}
        </div>
    }
}

/// 答えを待っているもの1件。中身を出し、判断待ちの画面へ案内する。
fn waiting_view(item: AttentionItem) -> impl IntoView {
    let attention_href = route::attention_href(&item.id);
    let fields = crate::answer::waiting_fields(&item);
    let kind_label = item.display.map(|display| display.kind_label);
    let permission = item.permission.map(|request| {
        view! {
            <p class="weak">{format!("ツール：{}", request.tool_name)}</p>
            <pre class="preview">{request.input_preview}</pre>
            {request.blocked_path.map(|path| view! { <p class="weak">{format!("止められたパス：{path}")}</p> })}
            {request.truncation.is_some().then(|| view! {
                <Notice kind=NoticeKind::Warn>"内容が省略されています。"</Notice>
            })}
        }
    });
    view! {
        <article class="card attention-card">
            <div class="attention-kind">
                <span class="kind-name">{kind_label}</span>
            </div>
            {fields.ask.map(|ask| view! { <p class="attention-ask">{ask}</p> })}
            {permission}
            {fields.options.map(|options| view! { <p class="weak">{options}</p> })}
            <p class="weak">
                "ここからは答えられません。"
                <a href=attention_href>"判断待ちを開く"</a>
            </p>
        </article>
    }
}

/// 入力欄と送信、中断。送る文字は Markdown のまま渡す。
///
/// 送っている途中でも次の文を押せる（押した順に1つずつ送る）。相手が作業中・判断待ちなら、
/// サービスが順番待ちにため、その一覧を入力欄の上に出す。
#[component]
fn SessionComposer(
    shared: Shared,
    info: Memo<Option<Info>>,
    id: StoredValue<SessionId>,
    refresh: Callback<()>,
    review: ReviewDraft,
    tab: RwSignal<SessionTab>,
) -> impl IntoView {
    use crate::composer::DraftKey;
    use crate::outbox::{Outbox, Pending};
    use crate::view::composer::{Composer, Draft, is_touch};
    use crate::view::send_queue::{
        OutboxView, QueueOwner, QueuedMessages, RESTART_UI, drain_outbox, resume_on_connect,
    };

    let draft = Draft::new(Some(id.with_value(|id| DraftKey::Session(id).key())));
    let preview = RwSignal::new(false);
    let stopping = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let outbox = RwSignal::new(Outbox::default());
    let running = RwSignal::new(false);
    // 画面を移るとき、まだ送っていない文（順番待ちに残った文）は下書きとして残す。戻ってきたら欄に戻る。
    // 送っている途中の文は、届いたかどうか分からないので戻さない。
    on_cleanup(move || {
        let in_flight = running.try_get_untracked().unwrap_or(false);
        draft.keep_unsent(outbox, in_flight);
    });
    // 送れたら増やして、順番待ちを取り直す。
    let reload = RwSignal::new(0_u32);
    let state = memo(move |_| info.with(|i| i.as_ref().map(|i| i.session.state)));
    let busy = move || state.get().is_some_and(chat::is_busy);
    let session = memo(move |_| info.with(|i| i.as_ref().map(|i| i.session.clone())));
    // 会話の相手は途中で変わらず、この欄は会話の情報が届いてから描く。
    let provider = session.with_untracked(|s| s.as_ref().map(|s| s.provider));
    let provider = provider.unwrap_or(Provider::ClaudeCode);
    let closed = memo(move |_| session.with(|s| s.as_ref().and_then(codex::closed_note)));
    let is_codex = provider == Provider::Codex;
    let closing = Closing::new(memo(move |_| {
        session.with(|s| s.as_ref().is_some_and(codex::is_open))
    }));

    // 「今すぐ伝える」（#487）。押すと確かめを出し、もう一度押すと送る。
    let telling = RwSignal::new(false);
    // 「今すぐ伝える」で送ったが、割り込めずに順番待ちに入った。次に送るまで知らせる。
    let told_late = RwSignal::new(false);
    let tell_button = NodeRef::<leptos::html::Button>::new();
    let tell_panel = NodeRef::<leptos::html::Div>::new();
    // 順番待ちの文が全部渡るか取り消されたら、「順番待ちに入れました」はもう要らない。
    let any_queued = RwSignal::new(false);
    effect(move |had: Option<bool>| {
        let any = any_queued.get();
        if had == Some(true) && !any {
            told_late.set(false);
        }
        any
    });

    // 順番待ちに入れたレビューの発言の鍵と、そこに入れたコメント。送れたら、そのコメントを外す
    // （送っている間に足したコメントは残す）。
    let review_sent = StoredValue::new(None::<(IdempotencyKey, Vec<u32>)>);
    let drain = move || {
        // 送り終わる前に画面を移ると、この画面の信号は片付く。送り先と、送ったレビューのコメントの
        // 番号は、送り始める前に持っておく。
        let Some(session) = id.try_get_value() else {
            return;
        };
        drain_outbox(
            outbox,
            running,
            move |next: Pending| {
                let session = session.clone();
                let Pending {
                    text: body,
                    attachments,
                    key,
                    interrupt: now,
                    ..
                } = next;
                let sent = review_sent
                    .try_with_value(|sent| match sent {
                        Some((sent_key, ids)) if *sent_key == key => Some(ids.clone()),
                        _ => None,
                    })
                    .flatten();
                async move {
                    let result =
                        client::send_message(&session, &body, attachments, now, key.clone()).await;
                    if now && result.as_ref().is_ok_and(|sent| sent.queued) {
                        told_late.try_set(true);
                    }
                    if result.is_ok()
                        && let Some(ids) = sent
                    {
                        review_sent.try_update_value(|sent| {
                            if sent.as_ref().is_some_and(|(sent_key, _)| *sent_key == key) {
                                *sent = None;
                            }
                        });
                        // 画面が片付いていても、保存から外す（残ると、戻ったときに二重に送れる）。
                        review.remove_sent(&session.0, &ids);
                    }
                    result
                }
            },
            Callback::new(move |_| {
                reload.update(|n| *n = n.wrapping_add(1));
                refresh.run(());
                scroll_to_bottom();
            }),
        );
    };
    // つながらずに待っている文は、つながり直したら押した順に送る（#219）。
    resume_on_connect(shared, outbox, drain);
    // 押せるかどうか（空でない、写真を上げ終えた、終わっていない）は入力欄の部品が確かめてから呼ぶ。
    let send = Callback::new(move |()| {
        outbox.update(|o| o.push_with(draft.text(), draft.staged().take(), client::new_key()));
        draft.clear();
        preview.set(false);
        telling.set(false);
        told_late.set(false);
        drain();
    });
    let can_tell_now = memo(move |_| session.with(|s| s.as_ref().is_some_and(codex::can_tell_now)));
    // 前の文をまだ送り終えていなければ、その後ろに並んで「今すぐ」にならないので、押せなくする。
    let tell_ready = move || draft.ready(!outbox.with(Outbox::is_empty));
    let tell_now = move || {
        if !untrack(tell_ready) {
            return;
        }
        outbox.update(|o| o.push_now(draft.text(), draft.staged().take(), client::new_key()));
        draft.clear();
        preview.set(false);
        telling.set(false);
        told_late.set(false);
        drain();
        // 押したボタンは消えるので、焦点を書く欄へ戻す（指で触る端末では、キーボードを勝手に出さない）。
        if !is_touch() {
            draft.refocus();
        }
    };
    // 確かめの間に作業が終わったら、割り込むものがないので閉じる（ふつうに送れる）。中のボタンにあった焦点は、
    // 失わないよう書く欄へ移す。
    effect(move |_| {
        if can_tell_now.get() || !telling.get_untracked() {
            return;
        }
        let inside = tell_panel.get_untracked().is_some_and(|panel| {
            let active = document().active_element();
            panel.contains(active.as_ref().map(AsRef::as_ref))
        });
        telling.set(false);
        if inside {
            draft.refocus();
        }
    });
    // 指で触る端末では、下のタブに確かめのボタンが隠れるので、下まで送る。
    effect(move |_| {
        if telling.get() && is_touch() {
            scroll_to_bottom();
        }
    });
    // 溜めたレビューを1つの発言にして、入力欄と同じ道（順番待ち）で送る。終わったセッションと、
    // 送っている途中（前の文の結果を待っている）には送らない。
    let review_blocked = move || {
        closed.try_get().flatten().is_some()
            || running.try_get().unwrap_or(true)
            || !outbox.try_with(Outbox::is_empty).unwrap_or(false)
    };
    let send_review = Callback::new(move |()| {
        if untrack(review_blocked) {
            return;
        }
        let Some((text, ids)) = review.message() else {
            return;
        };
        let key = client::new_key();
        review_sent.try_set_value(Some((key.clone(), ids)));
        // 取りやめても入力欄へは書き戻さない（コメントはレビューの一覧に残る）。
        outbox.try_update(|o| o.push_review(text, key));
        drain();
        // 送った発言と返事が見えるよう、会話へ戻る。
        tab.try_set(SessionTab::Chat);
        scroll_to_bottom();
    });
    let review_note = Signal::derive(move || {
        let over = session.with(|s| s.as_ref().and_then(codex::review_closed_note));
        if over.is_some() {
            over
        } else if running.get() || !outbox.with(Outbox::is_empty) {
            Some("前の文を送っている途中です。終わったら送れます。")
        } else if busy() {
            Some("作業中なので、送ると順番待ちに入ります。")
        } else {
            None
        }
    });
    // 再開できないセッションの代わりに始める先（#342）。
    let restart_to = memo(move |_| {
        let session = info.with(|i| i.as_ref().map(|i| i.session.clone()))?;
        shared.snapshot.with(|s| {
            s.as_ref()
                .and_then(|s| chat::restart_target(&session, &s.bindings))
        })
    });
    let restart_work = memo(move |_| restart_to.with(|to| to.as_ref().map(|to| to.target.clone())));
    // Claude で始め直す口が出ている間だけ、取り込み待ちかを確かめる。
    let warn_asked = memo(move |_| {
        (provider == Provider::ClaudeCode && outbox.with(Outbox::refused))
            .then(|| restart_work.get())
            .flatten()
            .map(|target| (target, Vec::new()))
    });
    let restarting = RwSignal::new(false);
    // 失敗や時間切れのあとに押し直しても2つ起動しないように、始められるまで同じ鍵を使う。
    let restart_key = StoredValue::new(None::<IdempotencyKey>);
    // 断られた文を最初の文にして、同じ役割・同じ紐づけで新しいセッションを始め、その画面へ移る。
    // 文は始められてから順番待ちから外す（始める途中で画面を移っても、文は下書きとして残る）。
    let restart = Callback::new(move |()| {
        if restarting.get_untracked() {
            return;
        }
        let Some(chat::Restart { role, target, also }) = restart_to.get_untracked() else {
            return;
        };
        let text = outbox
            .with_untracked(|o| o.unsent(false))
            .unwrap_or_default();
        let key = restart_key
            .try_update_value(|key| key.get_or_insert_with(client::new_key).clone())
            .unwrap_or_else(client::new_key);
        let prompt = (!text.trim().is_empty()).then_some(text);
        let request = codex::start_request(role, target, prompt, provider, key);
        let from = id.get_value();
        restarting.set(true);
        error.set(None);
        spawn_local(async move {
            match client::start_session(&request).await {
                Ok(response) => {
                    restart_key.try_set_value(None);
                    outbox.try_update(Outbox::discard);
                    let session = response.session.id;
                    // Track の画面や bot からも同じように見えるよう、元のほかの紐づけを足す。足せなくても
                    // 新しいセッションは使える。
                    for target in also {
                        let request = BindingRequest {
                            binding: WorkBinding {
                                target,
                                session: session.clone(),
                            },
                            idempotency_key: client::new_key(),
                        };
                        let _ = client::add_binding(&request).await;
                    }
                    // まだこの会話を開いているときだけ、新しい会話へ移る。
                    if let Some(window) = web_sys::window() {
                        let location = window.location();
                        if location
                            .hash()
                            .is_ok_and(|hash| route::is_session(&hash, &from))
                        {
                            let _ = location.set_hash(&route::session_href(&session));
                        }
                    }
                }
                Err(failure) => {
                    error.try_set(Some(format!(
                        "新しいセッションを始められませんでした：{failure}"
                    )));
                }
            }
            restarting.try_set(false);
        });
    });
    let can_restart = memo(move |_| {
        !restarting.get()
            && outbox.with(Outbox::text_only)
            && restart_to.with(|to| {
                let Some(to) = to else { return false };
                let project = codex::project_of(&to.target);
                shared.snapshot.with(|s| {
                    let (codex, sessions) = s
                        .as_ref()
                        .map_or((None, &[][..]), |s| (s.codex.as_ref(), &s.sessions));
                    codex::can_restart(provider, codex, project, sessions)
                })
            })
    });
    // Codex では、先に説明を開く。
    let explaining = RwSignal::new(false);
    let on_restart = match provider {
        Provider::ClaudeCode => restart,
        Provider::Codex => Callback::new(move |()| explaining.set(true)),
    };
    // 説明を読んでいる間に使えなくなったら、説明も閉じる。
    effect(move |_| {
        let offered = restart_to.with(|to| {
            let project = to.as_ref().and_then(|to| codex::project_of(&to.target));
            shared.snapshot.with(|s| {
                codex::offer(s.as_ref().and_then(|s| s.codex.as_ref()), project) == Offer::Button
            })
        });
        if !offered && explaining.get_untracked() {
            explaining.set(false);
            closing.focus_note();
        }
    });
    let stop_explaining = Callback::new(move |()| {
        explaining.set(false);
        let button = document().query_selector(&format!("[data-ui={RESTART_UI}]"));
        if let Some(button) = button.ok().flatten()
            && let Ok(button) = button.dyn_into::<web_sys::HtmlElement>()
        {
            let _ = button.focus();
        }
    });
    let interrupt = move |_| {
        stopping.set(true);
        error.set(None);
        spawn_local(async move {
            if let Err(failure) = client::interrupt_session(&id.get_value()).await {
                error.try_set(Some(format!("中断できませんでした：{failure}")));
            }
            stopping.try_set(false);
        });
    };

    let paused = Signal::derive(move || {
        info.with(|i| {
            let session = &i.as_ref()?.session;
            chat::paused_since(session).map(|_| session.paused_hold)
        })
    });
    let over = Signal::derive(move || {
        info.with(|i| i.as_ref().is_some_and(|i| chat::codex_over(&i.session)))
    });
    view! {
        <QueuedMessages
            shared=shared
            owner=Signal::derive(move || Some(QueueOwner::Session(id.get_value())))
            reload=reload
            // 更新のために止めた会話へは、更新が済んで続けられるようになったら、続きと一緒に渡す。
            stuck=Signal::derive(move || {
                over.get()
                    || paused.get().is_none()
                        && (closed.get().is_some() || state.get() == Some(SessionState::Unknown))
            })
            paused=paused
            any=any_queued
            over=over
            codex=Signal::stored(provider == Provider::Codex)
            // 押したボタンは消えるので、焦点を書く欄へ戻す（指で触る端末では、キーボードを勝手に出さない）。
            on_resent=Callback::new(move |()| {
                if !is_touch() {
                    draft.refocus();
                }
            })
        />
        <ReviewPending
            review=review
            can_send=Signal::derive(move || !review_blocked())
            note=review_note
            on_send=send_review
        />
        <OutboxView
            outbox=outbox
            on_retry=Callback::new(move |()| {
                explaining.set(false);
                outbox.update(Outbox::retry);
                drain();
            })
            on_discard=Callback::new(move |back: crate::outbox::Unsent| {
                explaining.set(false);
                // 取りやめたレビューの文は、コメントとして一覧に残っている。
                review_sent.try_set_value(None);
                if !back.is_empty() {
                    draft.put_back(&back);
                }
            })
            on_restart=on_restart
            can_restart=can_restart
        />
        <ImportWarning asked=warn_asked />
        <Show when=move || explaining.get() && outbox.with(Outbox::refused)>
            <StartGuide shared=shared target=restart_work starting=restarting pinned=true on_start=restart on_cancel=stop_explaining />
        </Show>
        <Composer
            draft=draft
            on_send=send
            label=codex::field_text(provider).0
            rows=4
            placeholder=codex::field_text(provider).1
            disabled=Signal::derive(move || closed.get().is_some())
            send_label=Signal::derive(move || if busy() { "順番待ちに入れる" } else { "送る" })
            preview=preview
        >
            <button type="button" aria-pressed=move || preview.get().to_string() on:click=click_fn(move |_| preview.update(|p| *p = !*p))>
                {move || if preview.get() { "編集に戻る" } else { "プレビュー" }}
            </button>
            <Show when=busy>
                <button type="button" disabled=move || stopping.get() on:click=click_fn(interrupt)>
                    "中断"
                </button>
            </Show>
            <CloseButton closing=closing state=state />
            <Show when=move || can_tell_now.get()>
                <button
                    type="button"
                    node_ref=tell_button
                    data-ui="tell-now"
                    aria-expanded=move || telling.get().to_string()
                    title="順番待ちを追い越して、作業中の Claude に今すぐ伝える"
                    disabled=move || !tell_ready()
                    // 続けて押した2つ目（ダブルクリック）は、確かめの文を読んでいないので数えない。
                    on:click=click_fn(move |ev: leptos::ev::MouseEvent| {
                        if ev.detail() <= 1 {
                            telling.update(|t| *t = !*t);
                        }
                    })
                >
                    "今すぐ伝える"
                </button>
            </Show>
        </Composer>
        <Show when=move || telling.get()>
            <div class="tell-now" node_ref=tell_panel role="group" aria-label="今すぐ伝えるの確かめ" data-ui="tell-now-confirm">
                <p role="status">{chat::TELL_NOW_NOTE}</p>
                <div class="actions">
                    <button type="button" class="primary" disabled=move || !tell_ready() on:click=click_fn(move |ev: leptos::ev::MouseEvent| {
                        if ev.detail() <= 1 {
                            tell_now();
                        }
                    })>
                        "今の手を止めて伝える"
                    </button>
                    <button type="button" on:click=click_fn(move |_| {
                        telling.set(false);
                        if let Some(button) = tell_button.get_untracked() {
                            let _ = button.focus();
                        }
                    })>"やめる"</button>
                </div>
            </div>
        </Show>
        <CloseConfirm closing=closing id=id session=session />
        // 更新のために止めた会話では、順番待ちの側の文が、いつ渡るかを言う。
        {move || (told_late.get() && paused.get().is_none()).then(|| view! { <p class="hint" role="status">{chat::TELL_NOW_QUEUED}</p> })}
        // 終わらせた後は、焦点をここへ移す。文が変わっても行は作り直さない（焦点が外れる）。
        <Show when=move || closed.with(Option::is_some)>
            <p class="hint" node_ref=closing.note tabindex=is_codex.then_some("-1") role=is_codex.then_some("status")>{move || closed.get()}</p>
        </Show>
        {move || {
            let when = if state.get() == Some(SessionState::Queued) {
                "起こす順番を待っています。送った文は順番待ちに入り、起きたら、渡せるものから順に渡します。"
            } else {
                "作業中か判断待ちです。送った文は順番待ちに入り、今のターンのあとに、渡せるものから順に渡します。"
            };
            (busy() && closed.get().is_none()).then(|| view! { <p class="hint">{when}</p> })
        }}
        {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
    }
}

/// 作業の画面の上に置く、この作業の会話の一覧と、新しい会話の開始。
#[component]
pub fn WorkSessions(shared: Shared, work: WorkRef) -> impl IntoView {
    let work = StoredValue::new(work);
    let sessions = memo(move |_| {
        let online = is_online(shared);
        shared.snapshot.with(|s| {
            s.as_ref().map_or_else(Vec::new, |s| {
                work.with_value(|work| chat::work_sessions(s, work))
                    .into_iter()
                    .map(|session| Info {
                        session: session.clone(),
                        generated_at: s.generated_at,
                        online,
                        limited: chat::limit_wait(s, session).map(|waiting| waiting.hold),
                        held: None,
                    })
                    .collect::<Vec<_>>()
            })
        })
    });
    let guide_target = memo(move |_| Some(BindingTarget::Work(work.get_value())));
    // この作業に Codex の会話があるときだけ、取り込み待ちかを確かめる。会話の状態が変わるたびに確かめ直す。
    let codex_states = memo(move |_| {
        sessions.with(|list| {
            let codex = list
                .iter()
                .filter(|i| i.session.provider == Provider::Codex);
            codex
                .map(|i| (i.session.id.clone(), i.session.state))
                .collect::<Vec<_>>()
        })
    });
    let warn_asked = memo(move |_| {
        let states = codex_states.get();
        (!states.is_empty()).then(|| (BindingTarget::Work(work.get_value()), states))
    });
    let starting = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let keys = StoredValue::new(codex::StartKeys::default());
    let start = move |role: SessionRole, provider: Provider| {
        if starting.get_untracked() {
            return;
        }
        let key = keys
            .try_update_value(|keys| keys.key_for(role, provider, client::new_key))
            .unwrap_or_else(client::new_key);
        let target = BindingTarget::Work(work.get_value());
        let request = codex::start_request(role, target, None, provider, key);
        starting.set(true);
        error.set(None);
        spawn_local(async move {
            match client::start_session(&request).await {
                Ok(response) => {
                    keys.try_update_value(|keys| keys.started(role, provider));
                    if let Some(window) = web_sys::window() {
                        let _ = window
                            .location()
                            .set_hash(&route::session_href(&response.session.id));
                    }
                }
                Err(failure) => {
                    error.try_set(Some(format!("会話を始められません：{failure}")));
                }
            }
            starting.try_set(false);
        });
    };
    // 「Codex で始める」（#90）。押すと説明を開き、もう一度押すと始める。
    let offer = memo(move |_| {
        shared.snapshot.with(|s| {
            let codex = s.as_ref().and_then(|s| s.codex.as_ref());
            work.with_value(|work| codex::offer(codex, Some(&work.project)))
        })
    });
    let offered = move || offer.with(|offer| *offer == Offer::Button);
    let explaining = RwSignal::new(false);
    let codex_button = NodeRef::<leptos::html::Button>::new();
    let stop_explaining = Callback::new(move |()| {
        explaining.set(false);
        if let Some(button) = codex_button.get_untracked() {
            let _ = button.focus();
        }
    });
    view! {
        <section class="card reading-card" aria-label="この作業の会話">
            <div class="reading-row">
                <h2>"会話"</h2>
                <button type="button" disabled=move || starting.get() on:click=click_fn(move |_| start(SessionRole::Work, Provider::ClaudeCode))>
                    "作業用を始める"
                </button>
                <Show when=offered>
                    <button
                        type="button"
                        node_ref=codex_button
                        data-ui="codex-start"
                        aria-expanded=move || explaining.get().to_string()
                        disabled=move || starting.get()
                        // 続けて押した2つ目（ダブルクリック）で閉じない。
                        on:click=click_fn(move |ev| {
                            if ev.detail() <= 1 {
                                explaining.update(|explaining| *explaining = !*explaining);
                            }
                        })
                    >
                        "Codex で始める"
                    </button>
                </Show>
                <button type="button" disabled=move || starting.get() on:click=click_fn(move |_| start(SessionRole::Chat, Provider::ClaudeCode))>
                    "会話用を始める"
                </button>
                {move || starting.get().then(|| view! { <span class="weak">"起動中…"</span> })}
            </div>
            <ImportWarning asked=warn_asked />
            {move || match offer.get() {
                Offer::Refused(why) => Some(view! { <p class="hint" data-ui="codex-refused">{why}</p> }),
                Offer::Hidden | Offer::Button => None,
            }}
            <Show when=move || explaining.get() && offered()>
                <StartGuide
                    shared=shared
                    target=guide_target
                    starting=starting
                    on_start=Callback::new(move |()| start(SessionRole::Work, Provider::Codex))
                    on_cancel=stop_explaining
                />
            </Show>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            <ul class="files">
                {move || sessions.get().into_iter().map(|info| {
                    let role = chat::role_label(info.session.role);
                    let name = info.session.name.clone().unwrap_or_else(|| format!("{role}の会話"));
                    let tag = codex::tag(info.session.provider).map(|tag| format!("{tag}・"));
                    view! {
                        <li>
                            <a href=route::session_href(&info.session.id)>{name}</a>
                            <span class="weak">{format!("　{}{role}・{}", tag.unwrap_or_default(), info.state_label())}</span>
                        </li>
                    }
                }).collect_view()}
            </ul>
        </section>
    }
}
