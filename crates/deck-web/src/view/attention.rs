//! 「判断待ち」のタブ。左の一覧で未回答と回答済みを切り替え、右で中身を読んで答える。
//! 権限の確認は、一覧の行の下でもそのまま答えられる。
//! 見出し、種類の名前、推奨の案、回答の要約は、サービスが返す `display` を描く。
//! 「あとで見る」でスヌーズしたものは一覧から外し、下の畳んだ「あとで見る (n)」にまとめる（[`crate::snooze`]）。
//! 開いて中身が画面に出た1件は「見た」とサービスへ知らせる（[`watch_seen`]、#237・#254）。
//! 矢印・A・R・Enter・Esc で次々に答えられる（[`keys`]、#383）。
//! 答えたあとは「材料が足りなかった」を付けられる（[`feedback`]、#226）。
//! 一覧の続きに、終わって未読・動いている・待機のセッションを並べ、上から順に片付けられるようにする（[`AttentionRest`]、#482）。
//! 似た判断待ちは組にして並べ、切り替えを入れたときだけ同じ答えを組のほかへも送る（[`forward`]、#270）。

mod bulk;
mod decision_band;
mod feedback;
mod forward;
mod keys;

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::HashSet;

use deck_api::{
    AttentionDisplay, AttentionId, AttentionItem, AttentionKind, ReportMediaKind, SessionRole,
    StateSnapshot, ThreadPost, ThreadRoute, Timestamp,
};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use web_sys::ResizeObserver;

use crate::answer::delivery;
use crate::attention_context::{Conversation, Links, conversation_of, project_of, related_threads};
use crate::attention_merge::{self, MergeGroup, Plan};
use crate::attention_seen::{DWELL_MS, SeenGate, SeenSent};
use crate::outbox::Fetches;
use crate::sort::SmallSort;
use crate::sync::Shared;
use crate::view::agents::AttentionRest;
use crate::view::answer::{AnswerPanel, HeldNotices};
use crate::view::explained::ExplainedGate;
use crate::view::load::paced;
use crate::view::markdown::markdown_view;
use crate::view::minute;
use crate::view::parts::{Chip, ColumnHeading, Loading};
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, follow, memo, spawn_local};
use crate::view::snooze::{self as snoozing, SnoozeControl, WakeButton};
use crate::view::time::{now, utc_offset_secs};
use crate::{answer, attention_keys, browser, cards, client, route, snooze};

/// 一覧の行に出す問いの長さの上限。行はボタンなので Markdown を描かず、記号を外した1行にする。
const ROW_ASK_CHARS: usize = 120;

/// 問いの頭がこれだけ画面に入ったら、中身が出たとみなす（問いの1行目が読める高さ）。
const ASK_HEAD_PX: f64 = 24.0;

/// 判断待ちの一覧の続き（終わって未読・動いている・待機、#482）の入れ物。
const REST: &str = ".attention-rest";

/// 入口の判断待ちの数の印（[`crate::view::nav`]）。
const JUMP: &str = r#"[data-ui="nav-jump"][data-ui-key="attention"]"#;

/// 判断待ち1件に添える画像と動画の数の上限。
const MAX_CONTEXT_MEDIA: usize = 4;

pub(super) use decision_band::{AttentionBudgetLine, DecisionBand};
pub(super) use feedback::MaterialMarkButton;
pub(super) use forward::{answer_started, answer_stopped, answered};
pub(super) use keys::{Keys, Move, focus_row, has_draft, press};

/// カードの問い。権限の確認の題名はツール名を入れた1行なので平文のまま、ほかは Markdown で描く
/// （コマンドをコードの囲みで書ける）。長いときは枠の中でスクロールし、下の回答の欄を押せるままにする。
pub(super) fn ask_view(kind: AttentionKind, title: String, class: &'static str) -> AnyView {
    if kind == AttentionKind::Permission {
        view! { <p class=class>{title}</p> }.into_any()
    } else {
        let class = format!("{class} attention-ask-md");
        view! { <div class=class>{markdown_view(&title)}</div> }.into_any()
    }
}

/// 判断パケットの材料不足の印（#226）。欠けがなければ出さない。押しても何も起きない札で、答えは
/// いつもどおり返せる（今はまだ頼んだ側へ差し戻さない）。
fn missing_chip(shown: &AttentionDisplay) -> Option<AnyView> {
    crate::answer::missing_label(&shown.missing).map(missing_chip_text)
}

/// 材料不足の札。文字は [`crate::answer::missing_label`] が決める。
fn missing_chip_text(text: String) -> AnyView {
    view! {
        <span
            class="chip chip-warn attention-missing"
            data-ui="attention-missing"
            title="頼んだ側が揃えるべき材料（選択肢・推し・前提・やり直せない判断の期限）が欠けています"
        >
            {text}
        </span>
    }
    .into_any()
}

#[derive(Clone, PartialEq)]
struct Entry {
    item: AttentionItem,
    origin: String,
}

impl Entry {
    fn new(snapshot: Option<&StateSnapshot>, item: AttentionItem) -> Self {
        Self {
            origin: snapshot.map_or_else(String::new, |s| attention_merge::origin(s, &item)),
            item,
        }
    }
}

/// サービスが付ける表示の文言。
pub(super) fn display(item: &AttentionItem) -> AttentionDisplay {
    item.display.clone().unwrap_or_else(|| AttentionDisplay {
        kind_label: String::new(),
        title: item.ask.clone(),
        recommendation: None,
        permission_input: None,
        answer_summary: None,
        can_remember: false,
        one_tap: false,
        can_edit: false,
        impact: None,
        missing: Vec::new(),
        explained: None,
    })
}

/// 判断待ちのタブ。`focus` は通知から開いた1件（`#/attention/<id>`）で、狭い画面では中身を上に出す。
#[component]
pub fn AttentionPage(
    shared: Shared,
    #[prop(optional)] focus: Option<AttentionId>,
) -> impl IntoView {
    // 未回答のうち、スヌーズ中でないもの。急ぐもの（期限の近いもの）、新しいものの順。
    let entries = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref().map(|s| {
                snoozing::shown(s)
                    .into_iter()
                    .map(|item| Entry::new(Some(s), item.clone()))
                    .collect::<Vec<_>>()
            })
        })
    });
    // スヌーズ中のものと、一覧に戻す時刻。戻すのが近い順。
    let resting = memo(move |_| {
        shared.snapshot.with(|s| {
            let Some(s) = s else {
                return Vec::new();
            };
            snoozing::with(|snoozes, now| {
                snooze::snoozed(&s.attention, snoozes, now)
                    .into_iter()
                    .map(|(item, until)| (Entry::new(Some(s), item.clone()), until))
                    .collect::<Vec<_>>()
            })
        })
    });
    let count = Signal::derive(move || entries.with(|e| e.as_ref().map_or(0, Vec::len)));
    // 「この組から外す」で外した判断待ち。この画面のあいだだけ覚え、サービスへは、まとめて送ったときの記録に
    // だけ入れる（`forward.rs`）。
    let excluded = RwSignal::new(HashSet::<AttentionId>::new());
    // 似た判断待ち（合流の候補、#270）。今一覧に出ているもののうち、外していないものの中だけで探す。
    let merge = memo(move |_| {
        excluded.with(|excluded| {
            entries.with(|e| {
                e.as_ref()
                    .map(|e| {
                        attention_merge::groups(
                            &e.iter()
                                .map(|e| &e.item)
                                // Idea の提案は、専用の欄（[`bulk`]）でまとめる。理由を落とさず、ほかと混ぜない。
                                .filter(|item| item.suggestion.is_none())
                                .filter(|item| !excluded.contains(&item.id))
                                .collect::<Vec<_>>(),
                        )
                    })
                    .unwrap_or_default()
            })
        })
    });
    // Idea の提案（#203）。まとめて判断する欄は、これだけを扱う。
    let suggestions = memo(move |_| {
        entries.with(|e| {
            e.iter()
                .flatten()
                .filter(|e| e.item.suggestion.is_some())
                .map(|e| e.item.clone())
                .collect::<Vec<_>>()
        })
    });
    let bulk = bulk::Bulk::new();
    // 直近に閉じた判断待ち。似た問いへの前の答え（食い違いの注意）に使う。読めなければ出さない。
    let resolved = RwSignal::new(Vec::<AttentionItem>::new());
    let show_resolved = RwSignal::new(false);
    // 材料不足の集計（#226）。開いている顔ぶれが変わるたびに取り直す。読めなければ出さない。
    let packets = RwSignal::new(None::<String>);
    let open_ids = memo(move |_| {
        entries.with(|e| {
            e.as_ref()
                .map(|e| e.iter().map(|e| e.item.id.clone()).collect::<Vec<_>>())
        })
    });
    effect(move |_| {
        if open_ids.with(Option::is_none) {
            return;
        }
        spawn_local(async move {
            if let Ok(stats) = client::fetch_attention_stats(utc_offset_secs()).await {
                packets.try_set(answer::packet_stats_line(&stats.packets));
            }
            if let Ok(list) = client::fetch_resolved_attention().await {
                resolved.try_set(list.items);
            }
        });
    });
    let focused = focus.is_some();
    // 通知や数の印から開いた1件がもう閉じていれば、そう伝える（スヌーズ中のものは開いている）。
    let focus_closed = {
        let focus = focus.clone();
        memo(move |_| {
            let focus = focus.as_ref()?;
            shared.snapshot.with(|s| {
                let s = s.as_ref()?;
                (!s.attention.iter().any(|a| &a.id == focus)).then_some(())
            })
        })
    };
    // 最初に開いたときだけ先頭を選ぶ（deck-ui と同じ）。通知から開いたときはその1件を選ぶ。
    let selected = RwSignal::new(focus);
    // 画面が自分で選んだ1件。利用者が開いたものと分けて、「見た」と数えるのを待つ。
    let chosen_by_page = StoredValue::new(None::<AttentionId>);
    effect(move |_| {
        if selected.with_untracked(Option::is_none)
            && let Some(first) = entries.with(|e| {
                e.as_ref()
                    .and_then(|e| e.first().map(|e| e.item.id.clone()))
            })
        {
            chosen_by_page.set_value(Some(first.clone()));
            selected.set(Some(first));
        }
    });
    // 答えた判断待ちが一覧から消えて焦点が文書の頭へ落ちたら、一覧の同じ位置の次の1件（なければ前の1件、
    // それもなければ「未回答」）へ焦点を移す（#704）。消える前の位置を覚えておく。
    let place = StoredValue::new(None::<(AttentionId, usize)>);
    effect(move |_| {
        let Some(id) = selected.get() else {
            return;
        };
        let ids: Vec<AttentionId> = entries.with(|e| {
            e.as_ref()
                .map(|e| e.iter().map(|e| e.item.id.clone()).collect())
                .unwrap_or_default()
        });
        if let Some(index) = ids.iter().position(|other| other == &id) {
            place.set_value(Some((id, index)));
            return;
        }
        let Some(index) = place
            .try_update_value(|p| p.take_if(|(was, _)| was == &id).map(|(_, index)| index))
            .flatten()
        else {
            return;
        };
        let next = ids.get(index).or(ids.last()).cloned();
        request_animation_frame(move || focus_after_answer(next.as_ref()));
    });
    // 焦点のある一覧の行。選んだ1件でなくても、その判断待ちが一覧から消えたら（似た判断待ちへ同じ答えを
    // 送って閉じた など、#718）、同じ位置の次の1件へ焦点を移す（落ちていなければ動かさない）。
    let focused_row = StoredValue::new(None::<(AttentionId, usize)>);
    let on_row_focus = move |event: web_sys::FocusEvent| {
        let key = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest(r#"[data-ui="attention-item"]"#).ok().flatten())
            .and_then(|row| row.get_attribute("data-ui-key"));
        let found = key.and_then(|key| {
            entries.with_untracked(|e| {
                e.as_ref()?
                    .iter()
                    .position(|e| e.item.id.0 == key)
                    .map(|index| (AttentionId(key), index))
            })
        });
        focused_row.set_value(found);
    };
    effect(move |_| {
        let ids: Vec<AttentionId> = entries.with(|e| {
            e.as_ref()
                .map(|e| e.iter().map(|e| e.item.id.clone()).collect())
                .unwrap_or_default()
        });
        let Some((_, index)) = focused_row
            .try_update_value(|f| f.take_if(|(was, _)| !ids.contains(was)))
            .flatten()
        else {
            return;
        };
        let next = ids.get(index).or(ids.last()).cloned();
        request_animation_frame(move || focus_after_answer(next.as_ref()));
    });
    // 選んだ1件。スヌーズ中のものも選んで読める。
    let current = memo(move |_| {
        let id = selected.get()?;
        shared
            .snapshot
            .with(|s| s.as_ref()?.attention.iter().find(|a| a.id == id).cloned())
    });
    let detail = NodeRef::<leptos::html::Div>::new();
    let opened = memo(move |_| current.with(|item| item.as_ref().map(|item| item.id.clone())));
    // 正式パックの提示版を取っている間と、取れなかったときのカードには問いがないので、中身が出たことにしない。
    watch_seen(
        opened,
        chosen_by_page,
        move || detail.try_get_untracked().flatten().map(Into::into),
        ".attention-card .attention-ask",
    );
    // 数の印の行き先が今の行き先と同じだと、画面は切り替わらない。別の1件か「回答済み」を見ているときも、
    // いちばん上の1件へ戻す（#482）。
    let jumped = window_event_listener(leptos::ev::click, move |event| {
        // 新しいタブなどで開くときは、今の画面を動かさない。
        if event.ctrl_key() || event.meta_key() || event.shift_key() || event.alt_key() {
            return;
        }
        let href = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest(JUMP).ok().flatten())
            .and_then(|jump| jump.get_attribute("href"));
        if href.is_none() || href != window().location().hash().ok() {
            return;
        }
        let first = entries.with_untracked(|e| e.as_ref()?.first().map(|e| e.item.id.clone()));
        if let Some(first) = first {
            show_resolved.set(false);
            selected.set(Some(first));
            window().scroll_to_with_x_and_y(0.0, 0.0);
        }
    });
    on_cleanup(move || jumped.remove());
    let page = NodeRef::<leptos::html::Div>::new();
    watch_keys(PageKeys {
        shared,
        page,
        detail,
        entries,
        current,
        selected,
        show_resolved,
        merge,
    });

    view! {
        <Show
            when=move || entries.with(Option::is_some)
            fallback=|| view! { <Loading /> }
        >
            <div class="attention" class:focused=focused node_ref=page>
                <div class="attention-list">
                    <ColumnHeading name="判断待ち" class="ses-waiting" count=count />
                    <div class="tabs">
                        <button
                            type="button"
                            class="tab"
                            data-ui="attention-open-tab"
                            class:on=move || !show_resolved.get()
                            aria-pressed=move || (!show_resolved.get()).to_string()
                            on:click=click_fn(move |_| show_resolved.set(false))
                        >
                            "未回答"
                        </button>
                        <button
                            type="button"
                            class="tab"
                            class:on=move || show_resolved.get()
                            aria-pressed=move || show_resolved.get().to_string()
                            on:click=click_fn(move |_| show_resolved.set(true))
                        >
                            "回答済み"
                        </button>
                    </div>
                    <keys::KeyHelp />
                    {move || packets.get().map(|line| view! {
                        <p class="weak attention-packets" data-ui="attention-packets">{line}</p>
                    })}
                    <Show
                        when=move || !show_resolved.get()
                        fallback=move || view! { <ResolvedList shared=shared /> }
                    >
                        {move || (count.get() == 0).then(|| {
                            let resting = resting.with(Vec::len);
                            let text = if resting == 0 {
                                "判断待ちはありません。".to_owned()
                            } else {
                                format!("今出ている判断待ちはありません（あとで見る {resting} 件）。")
                            };
                            view! { <p>{text}</p> }
                        })}
                        <Show when=move || bulk.busy() || suggestions.with(|s| !s.is_empty())>
                            <bulk::SuggestionBulk shared=shared items=suggestions bulk=bulk />
                        </Show>
                        <MergeCandidates groups=merge entries=entries selected=selected excluded=excluded />
                        <ul class="attention-items" on:focusin=on_row_focus>
                            <For
                                each=move || entries.get().unwrap_or_default()
                                key=|entry| answer::row_key(&entry.item)
                                children=move |entry| view! { <OpenRow entry=entry selected=selected /> }
                            />
                        </ul>
                        <SnoozedList resting=resting selected=selected />
                    </Show>
                </div>
                <div class="attention-detail" node_ref=detail>
                    <HeldNotices snapshot=shared.snapshot />
                    <forward::ForwardReportView />
                    {move || focus_closed.get().map(|()| view! {
                        <p class="notice" role="status">"開いた判断待ちは、もう答えてあります。「回答済み」で確かめられます。"</p>
                    })}
                    <Show when=move || {
                        !show_resolved.get() && (count.get() != 0 || current.with(Option::is_some))
                    }>
                        {move || match current.get() {
                            // 会話の続きの注記は、選んだ判断待ちに添える。空の欄に注記だけが浮かないようにする（#328）。
                            Some(item) => view! {
                                <forward::EarlierAnswers item=item.clone() resolved=resolved />
                                <AttentionCard item=item.clone() />
                                <MergeNote item=item.clone() groups=merge excluded=excluded entries=entries selected=selected />
                                <SnoozeControl item=item.clone() />
                                <AttentionContext shared=shared item=item />
                                <p class="weak">"会話の続きは iPhone か Mac のアプリで行います。"</p>
                            }
                            .into_any(),
                            None => view! { <NextPrompt entries=entries selected=selected /> }.into_any(),
                        }}
                    </Show>
                </div>
                // 判断待ちの続き。広い画面では一覧の下、狭い画面では開いた判断待ちの下に出す。
                <Show when=move || !show_resolved.get()>
                    <div class="attention-rest" data-ui="attention-rest">
                        <AttentionRest shared=shared />
                    </div>
                </Show>
            </div>
        </Show>
    }
}

/// 判断待ちの画面のキーボードの操作に要るもの。
#[derive(Clone, Copy)]
struct PageKeys {
    shared: Shared,
    page: NodeRef<leptos::html::Div>,
    detail: NodeRef<leptos::html::Div>,
    entries: Memo<Option<Vec<Entry>>>,
    current: Memo<Option<AttentionItem>>,
    selected: RwSignal<Option<AttentionId>>,
    show_resolved: RwSignal<bool>,
    merge: Memo<Vec<MergeGroup>>,
}

/// 判断待ちの画面をキーボードで回す（#383）。焦点がこの画面の中か、どこにもないとき、この画面へ来る
/// ときに押した行き先の並びか右上の道具に残っているときに受ける（ほかの欄のキーは、その欄のもの）。「回答済み」を見ている間は何もしない。
fn watch_keys(on: PageKeys) {
    let PageKeys {
        shared,
        page,
        detail,
        entries,
        current,
        selected,
        show_resolved,
        merge,
    } = on;
    let ids = memo(move |_| {
        entries.with(|e| {
            e.as_ref()
                .map(|e| e.iter().map(|e| e.item.id.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let last = last_place(ids, selected.read_only());
    // 最後に焦点を置いたのが続きのセッションの行か。行が組を移ると焦点は文書の頭へ落ちる。続けて押したキーで
    // 選んである判断待ちに答えないよう、画面を押すか、ほかへ焦点を移すまで受けない。
    let from_rest = StoredValue::new(false);
    let on_rest_row = |target: Option<web_sys::EventTarget>| {
        target
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|target| target.closest("a").ok().flatten())
            .is_some_and(|row| row.closest(REST).ok().flatten().is_some())
    };
    let focused = window_event_listener(leptos::ev::focusin, move |event| {
        from_rest.set_value(on_rest_row(event.target()));
    });
    let pointed = window_event_listener(leptos::ev::pointerdown, move |event| {
        from_rest.set_value(on_rest_row(event.target()));
    });
    let handle = window_event_listener(leptos::ev::keydown, move |event| {
        let Some(page) = page.try_get_untracked().flatten() else {
            return;
        };
        let here = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .is_none_or(|target| {
                // 続きのセッションの行は判断待ちではない。そこで押したキーで、選んである別の判断待ちに答えない。
                (page.contains(Some(&target)) && target.closest(REST).ok().flatten().is_none())
                    || (matches!(target.tag_name().as_str(), "BODY" | "HTML")
                        && !from_rest.get_value())
                    || target.closest(keys::NAV).ok().flatten().is_some()
            });
        if !here || show_resolved.get_untracked() {
            return;
        }
        let list = ids.get_untracked();
        let open = selected.get_untracked();
        let item = current.get_untracked();
        // 「似た N 件にも同じ答えを送る」を入れていて、送り先に戻せない判断があれば、A を効かせない。
        let forwards_heavy = item.as_ref().is_some_and(|item| {
            forward::with(|f| f.is_on(&item.id))
                && entries
                    .with_untracked(|entries| {
                        let entries = entries.as_deref().unwrap_or_default();
                        merge.with_untracked(|groups| MergeSplit::of(item, groups, entries))
                    })
                    .is_some_and(|split| !attention_keys::can_forward(&split.can, now()))
        });
        let moved = press(
            &event,
            Keys {
                root: &page,
                ids: &list,
                open: open.as_ref(),
                item: item.as_ref().filter(|_| !forwards_heavy),
                last: last.get_value(),
                answer: detail.get_untracked().map(Into::into),
                conversation: item
                    .as_ref()
                    .and_then(|item| conversation_href(shared, item)),
            },
        );
        match moved {
            Some(Move::Open(id)) => {
                focus_row(&page, Some(&id));
                selected.set(Some(id));
            }
            Some(Move::List) => focus_row(&page, open.as_ref()),
            None => {}
        }
    });
    on_cleanup(move || {
        handle.remove();
        focused.remove();
        pointed.remove();
    });
}

/// 開いた1件が一覧にあった、最後の位置。答えて消えたあとも、続きの位置から次と前へ移れるように覚える。
pub(super) fn last_place(
    ids: Memo<Vec<AttentionId>>,
    open: ReadSignal<Option<AttentionId>>,
) -> StoredValue<usize> {
    let last = StoredValue::new(0);
    effect(move |_| {
        let at = open.with(|open| {
            let open = open.as_ref()?;
            ids.with(|ids| ids.iter().position(|id| id == open))
        });
        if let Some(at) = at {
            last.set_value(at);
        }
    });
    last
}

thread_local! {
    /// 最近「見た」と知らせた判断待ち。画面を行き来しても送りすぎないよう、アプリが開いている間ずっと持つ。
    static SEEN: RefCell<SeenSent> = RefCell::new(SeenSent::default());
}

/// 開いた1件（`opened`）が画面に出たら、「見た」とサービスへ知らせる（#237・#254）。数える決まりは
/// [`crate::attention_seen`]。送れなくても画面には何も出さず、回答とは別に送るので、回答を待たせない。
///
/// `root` は中身の出る要素、`content` はその中で、中身が出たときだけある要素の選び方。
pub(super) fn watch_seen(
    opened: Memo<Option<AttentionId>>,
    chosen_by_page: StoredValue<Option<AttentionId>>,
    root: impl Fn() -> Option<web_sys::Element> + Copy + 'static,
    content: &'static str,
) {
    let gate = StoredValue::new(SeenGate::default());
    let check = move || {
        if gate.try_with_value(SeenGate::waiting) != Some(true) {
            return;
        }
        let on_screen = root().is_some_and(|root| content_on_screen(&root, content));
        let visible = browser::is_visible();
        let seen = gate
            .try_update_value(|gate| {
                SEEN.with_borrow_mut(|sent| {
                    gate.take(sent, visible, on_screen, browser::now_ms() as i64)
                })
            })
            .flatten();
        if let Some(id) = seen {
            spawn_local(async move {
                if client::mark_attention_seen(&id).await.is_err() {
                    SEEN.with_borrow_mut(|sent| sent.failed(&id));
                }
            });
        }
    };
    // `opened` は ID だけなので、中身が書き直されただけでは開き直したことにならない。
    effect(move |_| {
        let id = opened.get();
        let by_page = chosen_by_page
            .try_update_value(|chosen| chosen.take_if(|chosen| Some(&*chosen) == id.as_ref()))
            .flatten()
            .is_some();
        gate.update_value(|gate| gate.open(id, !by_page, browser::now_ms() as i64));
        // 通り過ぎただけでないと分かってから確かめる。
        spawn_local(async move {
            client::sleep(DWELL_MS as i32 + 1).await;
            check();
        });
    });
    let touched = move || {
        gate.try_update_value(SeenGate::touched);
        check();
    };
    let moved = window_event_listener(leptos::ev::pointermove, move |_| touched());
    let pressed = window_event_listener(leptos::ev::pointerdown, move |_| touched());
    let typed = window_event_listener(leptos::ev::keydown, move |_| touched());
    let scrolled = window_event_listener(leptos::ev::scroll, move |_| check());
    let shown = window_event_listener(leptos::ev::visibilitychange, move |_| check());
    // 操作がなくても中身が替わるとき：正式パックの提示版が届いた、「回答済み」から戻した。高さで気づく。
    let on_resize = Closure::<dyn FnMut()>::new(check);
    let observer = ResizeObserver::new(on_resize.as_ref().unchecked_ref()).ok();
    let watch = StoredValue::new_local(observer.map(|observer| (observer, on_resize)));
    effect(move |_| {
        // 開いた1件が替わると要素も替わることがある（右の欄）ので、見張り直す。描かれてから探す。
        follow(opened);
        request_animation_frame(move || {
            let Some(root) = root() else {
                return;
            };
            watch.try_with_value(|watch| {
                if let Some((observer, _)) = watch {
                    observer.disconnect();
                    observer.observe(&root);
                }
            });
        });
    });
    on_cleanup(move || {
        watch.try_update_value(|watch| {
            if let Some((observer, _)) = watch.take() {
                observer.disconnect();
            }
        });
        moved.remove();
        pressed.remove();
        typed.remove();
        scrolled.remove();
        shown.remove();
    });
}

/// 開いた判断待ちの中身の頭が、画面の中に出ているか。狭い画面では、下のタブに隠れる分を除く。
fn content_on_screen(root: &web_sys::Element, content: &str) -> bool {
    let Ok(Some(content)) = root.query_selector(content) else {
        return false;
    };
    let height = window()
        .inner_height()
        .ok()
        .and_then(|height| height.as_f64())
        .unwrap_or_default();
    let bottom = document()
        .query_selector(r#"[data-ui="tab-bar"]"#)
        .ok()
        .flatten()
        .map(|bar| bar.get_bounding_client_rect())
        .filter(|bar| bar.height() > 0.0)
        .map_or(height, |bar| bar.top().min(height));
    let rect = content.get_bounding_client_rect();
    rect.height() > 0.0 && rect.bottom() > 0.0 && rect.top() + ASK_HEAD_PX <= bottom
}

/// 答えた判断待ちが消えたあと（または組から外したあと）、焦点が落ちていれば（文書の頭か、なにもない）、
/// 一覧の `next` の行へ、なければ「未回答」のタブへ焦点を置く。ほかへ焦点を移していれば動かさない。
/// ID を CSS の選び方に埋めないよう、行を集めて比べる。
fn focus_after_answer(next: Option<&AttentionId>) {
    let document = document();
    let lost = document.active_element().is_none_or(|active| {
        document.body().is_some_and(|body| *body == active) || !active.is_connected()
    });
    if !lost {
        return;
    }
    let row = next.and_then(|next| {
        let rows = document
            .query_selector_all(r#"[data-ui="attention-item"]"#)
            .ok()?;
        (0..rows.length())
            .filter_map(|i| rows.get(i))
            .filter_map(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
            .find(|row| row.get_attribute("data-ui-key").as_deref() == Some(next.0.as_str()))
    });
    let target = row.or_else(|| {
        document
            .query_selector(r#"[data-ui="attention-open-tab"]"#)
            .ok()
            .flatten()
            .and_then(|tab| tab.dyn_into::<web_sys::HtmlElement>().ok())
    });
    if let Some(target) = target {
        let _ = target.focus();
    }
}

/// 候補の中の判断待ちを選ぶボタン（問いを記号を外した1行で）。`excluded` を渡すと、組から外すボタンも付ける。
fn merge_member(
    id: AttentionId,
    entries: Memo<Option<Vec<Entry>>>,
    selected: RwSignal<Option<AttentionId>>,
    excluded: Option<RwSignal<HashSet<AttentionId>>>,
) -> impl IntoView {
    let (ask, origin) = entries.with_untracked(|e| {
        e.as_ref()
            .and_then(|e| e.iter().find(|e| e.item.id == id))
            .map(|e| {
                (
                    answer::row_label(&e.item, "", ROW_ASK_CHARS),
                    e.origin.clone(),
                )
            })
            .unwrap_or_default()
    });
    let key = id.0.clone();
    let leave = excluded.map(|excluded| {
        let id = id.clone();
        let key = key.clone();
        view! {
            <button
                type="button"
                class="button merge-leave"
                data-ui="merge-leave"
                data-ui-key=key
                aria-label=format!("この組から外す：{ask}{origin}")
                on:click=click_fn(move |_| {
                    excluded.update(|e| {
                        e.insert(id.clone());
                    });
                    // 押したボタンは組と一緒に消えるので、焦点が落ちたら一覧の同じ判断待ちの行へ置く（#718）。
                    let id = id.clone();
                    request_animation_frame(move || focus_after_answer(Some(&id)));
                })
            >
                "この組から外す"
            </button>
        }
    });
    let on = {
        let id = id.clone();
        move || selected.with(|s| s.as_ref() == Some(&id))
    };
    view! {
        <li class="merge-row">
            <button
                type="button"
                class="merge-member"
                class:on=on.clone()
                aria-pressed=move || on().to_string()
                data-ui="merge-member"
                data-ui-key=key
                on:click=click_fn(move |_| selected.set(Some(id.clone())))
            >
                <span class="merge-member-ask">{ask}</span>
                {(!origin.is_empty()).then(|| view! { <span class="weak">{origin}</span> })}
            </button>
            {leave}
        </li>
    }
}

/// 一覧の上の「似た判断待ち」。自動では合流せず、似ているものを組にして並べるだけにする。
#[component]
fn MergeCandidates(
    groups: Memo<Vec<MergeGroup>>,
    entries: Memo<Option<Vec<Entry>>>,
    selected: RwSignal<Option<AttentionId>>,
    excluded: RwSignal<HashSet<AttentionId>>,
) -> impl IntoView {
    // 組の顔ぶれが同じでも、正式パックの印か出所が変わったら行の名前を描き直す（行は作ったときの名前を持ち続ける）。
    let shown = memo(move |_| {
        let groups = groups.get();
        let keys: Vec<_> = entries.with(|e| {
            let entries = e.as_deref().unwrap_or_default();
            groups
                .iter()
                .flat_map(|group| &group.ids)
                .filter_map(|id| entries.iter().find(|entry| &entry.item.id == id))
                .map(|entry| (answer::row_key(&entry.item), entry.origin.clone()))
                .collect()
        });
        (groups, keys)
    });
    move || {
        let (groups, _) = shown.get();
        (!groups.is_empty()).then(|| {
            view! {
                <section class="merge-candidates" data-ui="merge-candidates" aria-label="似た判断待ち">
                    <p class="merge-title">"似た判断待ち"</p>
                    <p class="hint">
                        "別のエージェントが同じことを聞いているかもしれません。答えが食い違わないよう、続けて見てください。別の問いなら「この組から外す」で外せます（この画面のあいだ）。"
                    </p>
                    {groups
                        .into_iter()
                        .map(|group| {
                            let head = format!("{} 件・{}", group.ids.len(), group.reason);
                            view! {
                                <div class="merge-group" data-ui="merge-group">
                                    <p class="weak">{head}</p>
                                    <ul class="merge-members">
                                        {group
                                            .ids
                                            .into_iter()
                                            .map(|id| merge_member(id, entries, selected, Some(excluded)))
                                            .collect_view()}
                                    </ul>
                                </div>
                            }
                        })
                        .collect_view()}
                </section>
            }
        })
    }
}

/// 組のほかの判断待ちを、同じ答えを送れるものと送れないもの（理由つき）に分けたもの。
#[derive(Clone, PartialEq)]
struct MergeSplit {
    others: Vec<AttentionId>,
    can: Vec<AttentionItem>,
    cannot: Vec<(Entry, &'static str)>,
}

impl MergeSplit {
    /// `item` の組を分ける。組に入っていなければ `None`。
    fn of(item: &AttentionItem, groups: &[MergeGroup], entries: &[Entry]) -> Option<Self> {
        let others = attention_merge::group_of(groups, &item.id)?.others(&item.id);
        let (mut can, mut cannot) = (Vec::new(), Vec::new());
        for entry in entries.iter().filter(|e| others.contains(&e.item.id)) {
            match attention_merge::can_send_together(item, &entry.item) {
                Ok(()) => can.push(entry.item.clone()),
                Err(reason) => cannot.push((entry.clone(), reason)),
            }
        }
        Some(Self {
            others,
            can,
            cannot,
        })
    }
}

/// 選んだ判断待ちが合流の候補に入っていれば、ほかの似た判断待ちを添える。同じ答えを送れるものがあれば、
/// 「似た N 件にも同じ答えを送る」の切り替えを出す（既定は切）。
#[component]
fn MergeNote(
    item: AttentionItem,
    groups: Memo<Vec<MergeGroup>>,
    excluded: RwSignal<HashSet<AttentionId>>,
    entries: Memo<Option<Vec<Entry>>>,
    selected: RwSignal<Option<AttentionId>>,
) -> impl IntoView {
    let id = item.id.clone();
    let split = {
        let item = item.clone();
        memo(move |_| {
            groups.with(|groups| {
                entries.with(|e| MergeSplit::of(&item, groups, e.as_deref().unwrap_or_default()))
            })
        })
    };
    let on = RwSignal::new(forward::with(|f| f.is_on(&id)));
    // いま見せている送り先。
    let plan = {
        let item = item.clone();
        move || {
            let mut plan = Plan::default();
            split.with(|s| {
                if let Some(MergeSplit { can, cannot, .. }) = s {
                    plan.targets = can.clone();
                    plan.skipped = cannot
                        .iter()
                        .map(|(other, _)| other.item.id.clone())
                        .collect();
                }
            });
            // 記録に残すのは、外さなければこの組に入っていたものだけ。
            plan.excluded = excluded.with(|excluded| {
                entries.with(|e| {
                    e.iter()
                        .flatten()
                        .map(|e| &e.item)
                        .filter(|other| excluded.contains(&other.id))
                        .filter(|other| attention_merge::similar(&item, other).is_some())
                        .map(|other| other.id.clone())
                        .collect()
                })
            });
            plan
        }
    };
    // 切り替えと組の顔ぶれに合わせて、見せている送り先を覚え直す。この1件が一覧から消えたら（答えた、「あとで
    // 見る」に回した）、切り替えも見えなくなるので切に戻す。答えたときの送り先は、答えが届くより先に一覧が
    // 更新されて組がほどけても残る（#718 のキーボードの検査で見つけた）。
    {
        let id = id.clone();
        let plan = plan.clone();
        effect(move |_| {
            let open = entries.with(|e| {
                e.as_ref()
                    .is_some_and(|e| e.iter().any(|entry| entry.item.id == id))
            });
            if !open {
                on.maybe_update(|on| std::mem::replace(on, false));
                forward::with(|f| f.put_away(&id));
                return;
            }
            let shown = if on.get() { plan() } else { Plan::default() };
            // 送り先がなくなると切り替えも消える。次に似たものが来たときは、切から始める。
            if shown.targets.is_empty() {
                on.maybe_update(|on| std::mem::replace(on, false));
            }
            forward::with(|f| f.show(&id, shown));
        });
    }
    // 画面を離れたら、答えていなければ切り替えを忘れる。
    {
        let id = id.clone();
        on_cleanup(move || {
            forward::with(|f| f.put_away(&id));
        });
    }
    let id = StoredValue::new(id);
    move || {
        let MergeSplit {
            others,
            can,
            cannot,
        } = split.get()?;
        let group_reason = groups.with(|groups| {
            id.with_value(|id| {
                attention_merge::group_of(groups, id).map_or("", |group| group.reason)
            })
        });
        let text = format!(
            "似た判断待ちがほかに {} 件あります（{group_reason}）。同じ答えでよいか、合わせて見てください。",
            others.len(),
        );
        let plan = plan.clone();
        let toggle = (!can.is_empty()).then(move || {
            let count = can.len();
            // 答えたあとに似たものが来ても、送るのは答えたときの分だけ。切り替えの見えない所（コマンドパレットなど）で
            // 答えて、どこにも送らないなら、届くまでは切に見せる。
            let going = memo(move |_| {
                on.get()
                    .then(|| id.with_value(|id| forward::going(id, &can)).unwrap_or(count))
                    .filter(|going| *going > 0)
            });
            view! {
                <label class="merge-forward" data-ui="merge-forward" data-ui-key=id.with_value(|id| id.0.clone())>
                    <input
                        type="checkbox"
                        prop:checked=move || going.get().is_some()
                        on:change=change_fn(move |event| {
                            let checked = event_target_checked(&event);
                            on.set(checked);
                            if checked {
                                let plan = untrack(&plan);
                                forward::with(|f| f.switch_on(&id.get_value(), plan));
                            }
                        })
                    />
                    <span>
                        {move || format!("似た {} 件にも同じ答えを送る", going.get().unwrap_or(count))}
                    </span>
                </label>
            }
        });
        let refused = (!cannot.is_empty()).then(|| {
            let lines = cannot
                .into_iter()
                .map(|(other, reason)| {
                    let Entry { item, origin } = other;
                    let ask = answer::row_label(&item, "", ROW_ASK_CHARS);
                    view! { <li>{format!("{ask}{origin}（{reason}）")}</li> }
                })
                .collect_view();
            view! {
                <div class="weak merge-refused" data-ui="merge-refused">
                    <p>"同じ答えを送らないもの："</p>
                    <ul class="merge-report-lines">{lines}</ul>
                </div>
            }
        });
        Some(view! {
            <div class="merge-note" role="note" data-ui="merge-note">
                <p>{text}</p>
                <ul class="merge-members">
                    {others
                        .into_iter()
                        .map(|other| merge_member(other, entries, selected, None))
                        .collect_view()}
                </ul>
                {toggle}
                {refused}
            </div>
        })
    }
}

/// 選んだ判断待ちが閉じた（答えた）あとの右の欄。次の1件をすぐ開けるようにする。
#[component]
fn NextPrompt(
    entries: Memo<Option<Vec<Entry>>>,
    selected: RwSignal<Option<AttentionId>>,
) -> impl IntoView {
    let first = memo(move |_| {
        entries.with(|e| {
            e.as_ref()
                .and_then(|e| e.first().map(|e| e.item.id.clone()))
        })
    });
    view! {
        <div class="attention-next">
            <p class="weak">"次の判断待ちを一覧から選んでください。"</p>
            {move || first.get().map(|id| view! {
                <button
                    type="button"
                    class="button"
                    data-ui="attention-next"
                    on:click=click_fn(move |_| selected.set(Some(id.clone())))
                >
                    "次の判断待ちを開く"
                </button>
            })}
        </div>
    }
}

#[component]
fn OpenRow(entry: Entry, selected: RwSignal<Option<AttentionId>>) -> impl IntoView {
    let Entry { item, origin } = entry;
    let shown = display(&item);
    let meta = format!(
        "{}{origin}・{}",
        shown.kind_label,
        cards::ago(item.created_at, now())
    );
    // 一覧の行に出す項目は `answer::open_row_fields` が選ぶ。正式パックの対象（`display.explained`）の行は、
    // ライブの問い・推奨・期限・戻しやすさ・材料不足をどれも出さず、識別用（種類・出所・経過）だけにする。
    // それらは開いたときの右のカードが固定の提示版から描く。対象外の行は従来の表示のまま。
    let fields = answer::open_row_fields(&item, now(), utc_offset_secs(), ROW_ASK_CHARS);
    let deadline = fields.deadline.map(|(text, urgency)| {
        let class = match urgency {
            snooze::Urgency::Overdue => "chip deadline overdue",
            snooze::Urgency::Soon => "chip deadline soon",
            snooze::Urgency::Later => "chip deadline",
        };
        view! { <span class=class data-ui="attention-deadline">{text}</span> }
    });
    let missing = fields.missing.map(missing_chip_text);
    // 戻しやすさ（#268）。戻せない判断は赤、期限つきは琥珀の札にする。
    let reversal = fields.reversal.map(|plan| {
        let at = now();
        let class = answer::reversal_tone(&plan, at).class();
        let text = answer::reversal_badge(&plan, at, utc_offset_secs());
        view! { <span class=class data-ui="attention-reversal">{text}</span> }
    });
    // main・費用・権限・公開にかかわる質問（#829）。
    let high_impact = fields.high_impact.map(
        |text| view! { <span class="chip high-impact" data-ui="attention-high-impact">{text}</span> },
    );
    let id = item.id.clone();
    let key = id.0.clone();
    let on = {
        let id = id.clone();
        move || selected.with(|s| s.as_ref() == Some(&id))
    };
    let inline = (item.kind == AttentionKind::Permission).then(|| {
        view! {
            <div class="card">
                <AnswerPanel item=item />
            </div>
        }
    });
    view! {
        <li>
            <button
                type="button"
                class="plate attention-item ses-waiting"
                class:on=on.clone()
                aria-pressed=move || on().to_string()
                data-ui="attention-item"
                data-ui-key=key
                on:click=click_fn(move |_| selected.set(Some(id.clone())))
            >
                <span class="attention-meta">
                    <span class="weak">{meta}</span>
                    {deadline}
                    {reversal}
                    {high_impact}
                    {missing}
                </span>
                {fields.ask.map(|ask| view! { <span class="attention-ask">{ask}</span> })}
                // 推奨の案は補足の項目。詰める密度（#238）では畳み、行を選んで開くと出す（右の欄はいつも全部出す）。
                {fields.recommendation.map(|text| view! { <span class="weak" data-detail="more">{text}</span> })}
            </button>
            {inline}
        </li>
    }
}

/// スヌーズ中の判断待ち。畳んで「あとで見る (n)」とだけ出し、開くと戻る時刻と「今すぐ戻す」を出す。
/// 行を押すと、右で中身を読んで答えられる。
#[component]
fn SnoozedList(
    resting: Memo<Vec<(Entry, Timestamp)>>,
    selected: RwSignal<Option<AttentionId>>,
) -> impl IntoView {
    let count = memo(move |_| resting.with(Vec::len));
    view! {
        <Show when=move || { count.get() != 0 }>
            <details class="snoozed" data-ui="attention-snoozed">
                <summary class="snoozed-head">{move || format!("あとで見る ({})", count.get())}</summary>
                <ul class="attention-items">
                    <For
                        each=move || resting.get()
                        key=|(entry, until)| (answer::row_key(&entry.item), *until)
                        children=move |(entry, until)| view! { <SnoozedRow entry=entry until=until selected=selected /> }
                    />
                </ul>
            </details>
        </Show>
    }
}

#[component]
fn SnoozedRow(
    entry: Entry,
    until: Timestamp,
    selected: RwSignal<Option<AttentionId>>,
) -> impl IntoView {
    let Entry { item, origin } = entry;
    let shown = display(&item);
    let when = snooze::when_label(until, now(), utc_offset_secs());
    let stopped = if snooze::holds_agent(&item) {
        "・相手は止まっています"
    } else {
        ""
    };
    let meta = format!("{}{origin}・{when} に戻ります{stopped}", shown.kind_label);
    let id = item.id.clone();
    let key = id.0.clone();
    let on = {
        let id = id.clone();
        move || selected.with(|s| s.as_ref() == Some(&id))
    };
    let pick = {
        let id = id.clone();
        move |_| {
            selected.try_set(Some(id.clone()));
        }
    };
    // 正式パックの対象の行は、問いを出さず識別用（種類・出所・戻る時刻）だけにする。対象外の行は従来どおり。
    let live_ask = answer::shows_live_question(&item).then(|| {
        view! { <span class="attention-ask">{answer::plain_line(&shown.title, ROW_ASK_CHARS)}</span> }
    });
    view! {
        <li>
            <button
                type="button"
                class="plate attention-item attention-snoozed"
                class:on=on.clone()
                aria-pressed=move || on().to_string()
                data-ui="attention-snoozed-item"
                data-ui-key=key
                on:click=click_fn(pick)
            >
                <span class="weak">{meta}</span>
                {live_ask}
            </button>
            <WakeButton item=item />
        </li>
    }
}

/// 閉じた判断待ち。開いたときと、未回答の顔ぶれが変わったときに取り直す。
#[component]
fn ResolvedList(shared: Shared) -> impl IntoView {
    let fetched = RwSignal::new(None::<Vec<AttentionItem>>);
    // 直近の取り直しの失敗。前に取れた一覧は残す。
    let failed = RwSignal::new(None::<String>);
    let open_ids = memo(move |_| {
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| s.attention.iter().map(|a| a.id.clone()).collect::<Vec<_>>())
        })
    });
    // Codex に渡している途中の答え（#90）がある間は、状態が変わるたびに取り直す。
    let going =
        memo(move |_| fetched.with(|f| delivery::any_going(f.as_deref().unwrap_or_default())));
    let awaited = memo(move |_| {
        let rev = shared.snapshot.with(|s| s.as_ref().map(|s| s.rev));
        delivery::awaited(going.get(), rev)
    });
    // 一度に何件も片付くことがあるので、まとめる。
    let changed = paced(shared, move || {
        follow(open_ids);
        follow(awaited);
    });
    let fetches = StoredValue::new(Fetches::default());
    effect(move |_| {
        changed.track();
        let Some(ticket) = fetches.try_update_value(Fetches::ask) else {
            return;
        };
        spawn_local(async move {
            let result = client::fetch_resolved_attention().await;
            feedback::load().await;
            // 取っている間に未回答へ切り替えたか、もっと新しい応答を当てた。
            if fetches.try_update_value(|f| f.accept(ticket)) == Some(true) {
                failed.try_set(result.as_ref().err().map(ToString::to_string));
                if let Ok(list) = result {
                    fetched.try_set(Some(list.items));
                }
            }
        });
    });

    view! {
        <feedback::MaterialSummary />
        {move || {
            fetched
                .with(|fetched| match fetched {
                    None => failed.with(Option::is_none).then_some("読み込み中…"),
                    Some(items) => items.is_empty().then_some("回答済みはありません。"),
                })
                .map(|text| view! { <p class="weak">{text}</p> })
        }}
        {move || failed.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
        <Show when=move || fetched.with(|f| f.as_ref().is_some_and(|items| !items.is_empty()))>
            <ul class="attention-items">
                // 上に1件増えても、ほかの行は作り直さない（ボタンに置いた焦点が別の行へ移らないように）。
                <For
                    each=move || fetched.get().unwrap_or_default()
                    key=delivery::resolved_key
                    children=move |item| {
                        let entry = shared.snapshot.with_untracked(|s| Entry::new(s.as_ref(), item));
                        view! { <ResolvedRow shared=shared entry=entry /> }
                    }
                />
            </ul>
        </Show>
    }
}

#[component]
fn ResolvedRow(shared: Shared, entry: Entry) -> impl IntoView {
    let Entry { item, origin } = entry;
    let shown = display(&item);
    let at = item.resolved_at.unwrap_or(item.created_at);
    let who = format!("{}{origin}", shown.kind_label);
    let minute = minute::current(shared.clock_skew);
    let meta = move || format!("{who}・{}", cards::ago(at, minute.get()));
    // 済んだことは暗くせず、札で出す。文字は未回答と同じ濃さのまま読めるようにする。
    let (label, ok) = crate::answer::resolved_label(&item);
    let chip = if ok {
        "chip attention-done attention-done-ok"
    } else {
        "chip attention-done"
    };
    // 閉じた判断待ちは提示版を取れない（取ると保存を伴う）ので、正式パックの対象だった行は識別用（種類・出所・
    // 経過・結果の札）だけにする。対象外の行は、従来どおり問いと答えを出す。
    let item_kind = item.kind;
    let fields = answer::resolved_row_fields(&item);
    view! {
        <li class="card attention-resolved" data-ui="attention-resolved">
            <div class="attention-resolved-head">
                <span class=chip>{label}</span>
                <span class="weak">{meta}</span>
            </div>
            {fields.ask.map(|title| ask_view(item_kind, title, "attention-ask"))}
            {fields.answer.map(|text| view! {
                <p class="attention-answer">
                    <span class="attention-answer-label">"答え"</span>
                    <span>{text}</span>
                </p>
            })}
            {feedback::row_button(&item.id)}
        </li>
    }
}

#[component]
pub fn AttentionCard(item: AttentionItem) -> impl IntoView {
    // 正式パックの対象（`display.explained`）だけ、カード全体を同じ提示版から描く（提示版を取る前や取得失敗の
    // ときも、ライブの問いと選択の表示は出さない）。ほかは提示版を取りに行かず、従来のカードのまま。
    if answer::shows_live_question(&item) {
        return live_card(item, false).into_any();
    }
    let plain = item.clone();
    view! {
        <ExplainedGate
            item=item
            card=true
            fallback=std::sync::Arc::new(move || live_card(plain.clone(), true).into_any())
        />
    }
    .into_any()
}

/// ライブの判断待ちの行から描く従来のカード。`ungated` は、すでに提示版の対象外と分かっているとき。
fn live_card(item: AttentionItem, ungated: bool) -> impl IntoView {
    let shown = display(&item);
    let missing = missing_chip(&shown);
    let choice = (!item.options.is_empty()).then(|| {
        view! { <Chip>{if item.multi_select { "複数選択" } else { "1つ選択" }}</Chip> }
    });
    let class = if item.kind == AttentionKind::Permission {
        "card attention-card attention-permission"
    } else {
        "card attention-card"
    };
    view! {
        <article class=class>
            <div class="attention-kind">
                <span class="kind-name">{shown.kind_label}</span>
                {choice}
                {missing}
            </div>
            {ask_view(item.kind, shown.title, "attention-ask")}
            <AnswerPanel item=item ungated=ungated />
        </article>
    }
}

/// 判断待ちの元の会話。状態をまだ取っていなければ `None`。
fn conversation(shared: Shared, item: &AttentionItem) -> Option<Conversation> {
    shared.snapshot.with_untracked(|s| {
        let s = s.as_ref()?;
        let coordinator = item.session.as_ref().is_some_and(|id| {
            s.sessions
                .iter()
                .any(|x| &x.id == id && x.role == Some(SessionRole::Coordinator))
        });
        Some(conversation_of(&Links::of(s), item, coordinator))
    })
}

/// 判断待ちの元の会話の行き先。つながる会話がなければ `None`。
pub(super) fn conversation_href(shared: Shared, item: &AttentionItem) -> Option<String> {
    match conversation(shared, item)? {
        Conversation::Session(session) => Some(route::session_href(&session)),
        Conversation::Bot(project) => Some(route::dot_href(&project)),
        Conversation::None => None,
    }
}

/// 判断待ちを読む手がかり：会話と作業への行き先と、同じセッションや Track のスレッドの画像と動画。
#[component]
fn AttentionContext(shared: Shared, item: AttentionItem) -> impl IntoView {
    let saver = memo(move |_| shared.mode.get().mode.is_saver());
    // 元の会話へ。続きを読んで書けるところ（セッションの画面か bot の画面）へ行く。
    let session = match conversation(shared, &item) {
        Some(Conversation::Session(session)) => view! {
            <a class="button" href=route::session_href(&session)>"会話を開く（続きを書けます）"</a>
        }
        .into_any(),
        Some(Conversation::Bot(project)) => view! {
            <a class="button" href=route::dot_href(&project)>"bot との会話を開く"</a>
        }
        .into_any(),
        Some(Conversation::None) | None => {
            view! { <p class="weak">"この判断待ちには、つながる会話がありません。"</p> }.into_any()
        }
    };
    let work = item.work.as_ref().map(
        |work| view! { <a class="button" href=route::work_href(work)>"Issue と PR を開く"</a> },
    );
    let posts = RwSignal::new(None::<Vec<ThreadPost>>);
    // 紐づけと Track だけを写して、スレッドの一覧が届いてから突き合わせる。
    let found = shared.snapshot.with_untracked(|s| {
        let s = s.as_ref()?;
        let project = project_of(&Links::of(s), &item)?;
        let tracks: Vec<deck_api::Track> = s.tracks.iter().map(|card| card.track.clone()).collect();
        Some((project, s.bindings.clone(), tracks))
    });
    if let Some((project, bindings, tracks)) = found {
        spawn_local(async move {
            let Ok(list) = client::fetch_threads(&project).await else {
                return;
            };
            let links = Links {
                bindings: &bindings,
                tracks: tracks.iter().collect(),
            };
            let related = related_threads(&links, &item, &list.threads);
            let mut media = Vec::new();
            for thread in related {
                if let Ok(page) = client::fetch_thread(&thread).await {
                    media.extend(page.posts.into_iter().filter(|post| post.media.is_some()));
                }
            }
            media.small_sort_by_key(|post| Reverse(post.posted_at));
            media.truncate(MAX_CONTEXT_MEDIA);
            // 取っている間に別の判断待ちへ移ることがある。
            posts.try_set(Some(media));
        });
    }
    view! {
        <div class="attention-context">
            <div class="attention-links">{session}{work}</div>
            {move || posts.get().filter(|p| !p.is_empty()).map(|p| {
                let items = p.into_iter().map(|post| media_view(post, saver)).collect_view();
                view! {
                    <p class="weak">"関係するスレッドの画像と動画（新しい順）"</p>
                    <div class="attention-media">{items}</div>
                }
            })}
        </div>
    }
}

/// 投稿1件の画像か動画と、その説明の先頭。画像は押すと元の大きさで開く。
fn media_view(post: ThreadPost, saver: Memo<bool>) -> AnyView {
    let Some(media) = post.media.clone() else {
        return ().into_any();
    };
    let src = route::api_path(ThreadRoute::GetThreadPostMedia, &[&post.id.0]);
    let thumbnail = route::api_path(ThreadRoute::GetThreadPostThumbnail, &[&post.id.0]);
    let ratio = format!("aspect-ratio: {} / {}", media.width, media.height);
    let caption = post
        .body
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| {
            let text: String = line.chars().take(120).collect();
            view! { <figcaption class="weak">{text}</figcaption> }
        });
    let body = match media.kind {
        ReportMediaKind::Video => view! {
            <video class="media" controls playsinline preload="none" poster=thumbnail src=src style=ratio></video>
        }
        .into_any(),
        ReportMediaKind::Image => {
            let full = src.clone();
            view! {
                <a href=full target="_blank" rel="noopener">
                    <img
                        class="media"
                        src=move || if saver.get() { thumbnail.clone() } else { src.clone() }
                        alt=""
                        loading="lazy"
                        style=ratio
                    />
                </a>
            }
            .into_any()
        }
    };
    view! { <figure class="attention-figure">{body}{caption}</figure> }.into_any()
}
