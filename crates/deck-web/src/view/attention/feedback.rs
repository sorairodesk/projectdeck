//! 答えたあとの判断待ちに付ける「材料が足りなかった」の印と、出し手ごとの材料の質（#226）。
//!
//! 印のボタンは、答え終えた知らせ（`view::answer` の `HeldNotices`）と、「回答済み」の一覧の行に出す。
//! どちらも1回押すだけで付き、もう一度押すと外れる。答えるまでの画面には何も足さない。
//! 付いているかは画面で1つの覚え（[`MARKS`]）に持つので、両方に出ていても食い違わない。

use crate::view::small::{click_fn, effect, memo, spawn_local};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use deck_api::{AttentionId, MaterialStats};
use leptos::prelude::*;

use crate::client;
use crate::view::time::utc_offset_secs;

/// 画面に並べる出し手の数の上限。
const SENDERS_SHOWN: usize = 20;

thread_local! {
    /// 印を付けられる判断待ちと、付いているか。「回答済み」を開くたびに読み直す。
    static MARKS: ArcRwSignal<HashMap<AttentionId, bool>> = ArcRwSignal::new(HashMap::new());
    /// 届いた付け外しの数。
    static TOGGLES: Cell<u32> = const { Cell::new(0) };
}

fn marks() -> ArcRwSignal<HashMap<AttentionId, bool>> {
    MARKS.with(Clone::clone)
}

/// 印を読む。読めなければ、今の覚えのままにする（覚えにない判断待ちには、一覧の行にボタンを出さない）。
/// 読んでいる間に付け外しがあれば、付け外しの前の古い一覧で上書きしないように読み直す。
pub(super) async fn load() {
    loop {
        let before = TOGGLES.get();
        let Ok(read) = client::fetch_material_marks().await else {
            return;
        };
        if TOGGLES.get() != before {
            continue;
        }
        let on: HashSet<AttentionId> = read.items.into_iter().map(|mark| mark.attention).collect();
        marks().set(
            read.markable
                .into_iter()
                .map(|id| (id.clone(), on.contains(&id)))
                .collect(),
        );
        return;
    }
}

/// 「回答済み」の一覧の行のボタン。印を付けられる判断待ちにだけ出す。
pub(super) fn row_button(id: &AttentionId) -> Option<AnyView> {
    marks()
        .with_untracked(|marks| marks.contains_key(id))
        .then(|| view! { <div><MaterialMarkButton id=id.clone() /></div> }.into_any())
}

/// 「材料が足りなかった」のボタン。押すたびに付け外しし、届いてから見た目を変える。
#[component]
pub(in crate::view) fn MaterialMarkButton(id: AttentionId) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let marked = memo({
        let id = id.clone();
        move |_| marks().with(|marks| marks.get(&id).copied().unwrap_or(false))
    });
    let press = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let id = id.clone();
        let short = !marked.get_untracked();
        spawn_local(async move {
            match client::set_material_mark(id.clone(), short).await {
                Ok(()) => {
                    TOGGLES.set(TOGGLES.get().wrapping_add(1));
                    marks().update(|marks| {
                        marks.insert(id, short);
                    });
                }
                Err(failure) => drop(error.try_set(Some(failure.to_string()))),
            }
            busy.try_set(false);
        });
    };
    view! {
        <button
            type="button"
            class="notice-action attention-material-mark"
            data-ui="attention-material-mark"
            aria-pressed=move || marked.get().to_string()
            aria-disabled=move || busy.get().to_string()
            on:click=click_fn(press)
        >
            "材料が足りなかった"
        </button>
        {move || error.get().map(|text| view! { <span class="weak" role="alert">{text}</span> })}
    }
}

/// 出し手ごとの材料の質。畳んでおく。数えるものがないか、読めなければ出さない。印を読み直すか付け外し
/// するたびに数え直す。
#[component]
pub(super) fn MaterialSummary() -> impl IntoView {
    let stats = RwSignal::new(None::<MaterialStats>);
    effect(move |_| {
        marks().track();
        spawn_local(async move {
            if let Ok(read) = client::fetch_attention_stats(utc_offset_secs()).await {
                stats.try_set(read.material);
            }
        });
    });
    let shown = move || stats.with(|s| s.as_ref().is_some_and(|s| !s.senders.is_empty()));
    let total = move || {
        stats.with(|s| {
            s.as_ref()
                .map(|s| format!("判断の材料の質：{}", s.total.text()))
        })
    };
    let lines = move || {
        let lines = stats.with(|s| s.as_ref().map(|s| s.sender_lines(SENDERS_SHOWN)));
        lines
            .unwrap_or_default()
            .into_iter()
            .map(|line| view! { <li>{line}</li> })
            .collect_view()
    };
    // 数え直しても開いたままにするため、中身だけを描き直す。
    view! {
        <details class="attention-material weak" data-ui="attention-material" hidden=move || !shown()>
            <summary>{total}</summary>
            <ul>{lines}</ul>
        </details>
    }
}
