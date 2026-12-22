//! 答えたあとの判断待ちに付ける「材料が足りなかった」の印と、出し手ごとの材料の質（#226）。
//!
//! 印のボタンは、答え終えた知らせ（`view::answer` の `HeldNotices`）と、「回答済み」の一覧の行に出す。
//! どちらも1回押すだけで付き、もう一度押すと外れる。答えるまでの画面には何も足さない。

use std::collections::HashSet;

use deck_api::{AttentionId, AttentionItem, MaterialStats, takes_material_mark};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::client;
use crate::view::time::utc_offset_secs;

/// 画面に並べる出し手の数の上限。
const SENDERS_SHOWN: usize = 20;

/// 「材料が足りなかった」のボタン。押すたびに付け外しし、届いてから見た目を変える。
#[component]
pub(in crate::view) fn MaterialMarkButton(
    id: AttentionId,
    #[prop(into)] marked: ArcRwSignal<bool>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let pressed = marked.clone();
    let press = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let (id, marked) = (id.clone(), marked.clone());
        let short = !marked.get_untracked();
        spawn_local(async move {
            match client::set_material_mark(id, short).await {
                Ok(_) => marked.set(short),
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
            aria-pressed=move || pressed.get().to_string()
            aria-disabled=move || busy.get().to_string()
            on:click=press
        >
            "材料が足りなかった"
        </button>
        {move || error.get().map(|text| view! { <span class="weak" role="alert">{text}</span> })}
    }
}

/// 「回答済み」の一覧の印。読めなければ、付いているか分からないのでボタンを出さない。
#[derive(Clone, Copy)]
pub(super) struct Marks {
    loaded: StoredValue<Option<HashSet<AttentionId>>>,
    /// 印が付け外しされた回数。材料の質を数え直すのに使う。
    changes: RwSignal<u32>,
}

impl Marks {
    pub(super) fn new() -> Self {
        Self {
            loaded: StoredValue::new(None),
            changes: RwSignal::new(0),
        }
    }

    pub(super) async fn load(self) {
        let marks = client::fetch_material_marks().await.ok();
        let ids = marks.map(|m| m.items.into_iter().map(|mark| mark.attention).collect());
        self.loaded.try_set_value(ids);
    }

    /// 印を付けられる判断待ちなら、そのボタン。
    pub(super) fn button(self, item: &AttentionItem) -> Option<AnyView> {
        if !takes_material_mark(item) {
            return None;
        }
        let marked = self
            .loaded
            .with_value(|ids| ids.as_ref().map(|ids| ids.contains(&item.id)))?;
        let marked = ArcRwSignal::new(marked);
        let watched = marked.clone();
        Effect::new(move |before: Option<()>| {
            watched.track();
            if before.is_some() {
                self.changes.update(|n| *n += 1);
            }
        });
        let id = item.id.clone();
        Some(view! { <div><MaterialMarkButton id=id marked=marked /></div> }.into_any())
    }
}

/// 出し手ごとの材料の質。畳んでおく。数えるものがないか、読めなければ出さない。
#[component]
pub(super) fn MaterialSummary(marks: Marks) -> impl IntoView {
    let stats = RwSignal::new(None::<MaterialStats>);
    Effect::new(move |_| {
        marks.changes.track();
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
