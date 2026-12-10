//! 画面をまたいで使う小さい部品。形は egui の deck-ui の `widgets.rs` に合わせる。
//! 見た目の値は style.css のクラスが tokens.cssから取る。画面では値を書かず、ここの部品かクラスを使う。

use leptos::prelude::*;

use deck_api::Priority;

use crate::cards::{priority_label, tag_class};
use crate::kind::KindMark;

/// 列の見出し。色の丸と名前と件数、その下に色の線（deck-ui の `column_heading`）。
/// 色は `class`（`col-todo` など）で選ぶ。
#[component]
pub fn ColumnHeading(
    #[prop(into)] name: String,
    class: &'static str,
    #[prop(into)] count: Signal<usize>,
) -> impl IntoView {
    view! {
        <h2 class=format!("column-heading {class}")>
            <span class="dot" aria-hidden="true"></span>
            <span class="column-name">{name}</span>
            <span class="column-count">{move || count.get()}</span>
        </h2>
    }
}

/// 知らせの種類。`Error` は読み上げで割り込む `alert`、`Warn` は `status` の役割を付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Warn,
    Error,
}

/// 本文の上の知らせ（deck-ui の `notice`）。`title` は指したときに出す補足。
#[component]
pub fn Notice(
    kind: NoticeKind,
    #[prop(optional, into)] title: Option<String>,
    children: Children,
) -> impl IntoView {
    let (class, role) = match kind {
        NoticeKind::Info => ("notice", None),
        NoticeKind::Warn => ("notice notice-amber", Some("status")),
        NoticeKind::Error => ("notice notice-error", Some("alert")),
    };
    view! { <p class=class role=role title=title>{children()}</p> }
}

/// まだ値がないときの「読み込み中…」。
#[component]
pub fn Loading() -> impl IntoView {
    view! { <p class="weak">"読み込み中…"</p> }
}

/// 画面の見出しの行。中に `BackLink`、`PageTitle`、操作のボタンを並べる。
#[component]
pub fn PageHead(children: Children) -> impl IntoView {
    view! { <div class="page-head">{children()}</div> }
}

/// 見出しの行の戻るボタン。`label` に矢印を付けて出す。
#[component]
pub fn BackLink(
    #[prop(into)] href: Signal<String>,
    #[prop(into)] label: Signal<String>,
) -> impl IntoView {
    view! { <a class="button" href=move || href.get()>{move || format!("← {}", label.get())}</a> }
}

/// 画面の題名。長いときは1行で切る。
#[component]
pub fn PageTitle(children: Children) -> impl IntoView {
    view! { <h1 class="crumb">{children()}</h1> }
}

/// 画面の中の節の見出し。
#[component]
pub fn SectionTitle(children: Children) -> impl IntoView {
    view! { <h2 class="board-title">{children()}</h2> }
}

/// 小さい札（deck-ui の `chip`）。
#[component]
pub fn Chip(children: Children) -> impl IntoView {
    view! { <span class="chip">{children()}</span> }
}

/// 優先度の札。優先度がなければ何も出さない。
pub fn priority_chip(priority: Option<Priority>) -> Option<impl IntoView> {
    priority.map(|p| view! { <Chip>{priority_label(p)}</Chip> })
}

/// 色の付いた小さい文字のタグの並び。
pub fn tag_row(tags: Vec<String>) -> Option<impl IntoView> {
    (!tags.is_empty()).then(|| {
        view! {
            <p class="tags">
                {tags
                    .into_iter()
                    .map(|t| {
                        let class = tag_class(&t);
                        view! { <span class=class>{t}</span> }
                    })
                    .collect_view()}
            </p>
        }
    })
}

/// 企画の種類のタグの並び。色の付いた印と、タグの名前。
pub fn kind_row(kinds: Vec<KindMark>) -> Option<impl IntoView> {
    (!kinds.is_empty()).then(|| {
        view! {
            <span class="kinds">
                {kinds
                    .into_iter()
                    .map(|kind| {
                        view! {
                            <span class="kind">
                                <i style=format!("--kind-color: {}", kind.color) aria-hidden="true"></i>
                                {kind.label}
                            </span>
                        }
                    })
                    .collect_view()}
            </span>
        }
    })
}

/// 企画のアイコンの大きさ。`Small` は看板の見出し、`Large` は企画のプレートで使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    Small,
    Large,
}

/// 企画のアイコン。画像がない企画と、省通信で画像を取らないときは、名前の1文字目を出す。
#[component]
pub fn ProjectIcon(
    name: String,
    url: Option<String>,
    size: IconSize,
    show_image: Memo<bool>,
) -> impl IntoView {
    let letter: String = name.chars().next().map(String::from).unwrap_or_default();
    let class = match size {
        IconSize::Small => "icon icon-sm",
        IconSize::Large => "icon",
    };
    let fallback = move || {
        view! { <span class=format!("{class} icon-letter") aria-hidden="true">{letter.clone()}</span> }
    };
    match url {
        Some(src) => view! {
            <Show when=move || show_image.get() fallback=fallback.clone()>
                <img class=class src=src.clone() alt="" />
            </Show>
        }
        .into_any(),
        None => fallback().into_any(),
    }
}

/// カードの下の入口の絵（要件、PR、エージェント、会話）。34×30 の座標の線画。
/// 要件は書類の形（右上の角を折った紙）にする。
#[derive(Debug, Clone, Copy)]
pub enum Entry {
    Requirements,
    Pr,
    /// 実装する作業用のセッション。
    Agent,
    /// 相談・壁打ち用の会話のセッション。
    Chat,
}

pub fn entry_icon(kind: Entry, enabled: bool, label: &'static str) -> impl IntoView {
    let (class, key) = match kind {
        Entry::Requirements => ("entry entry-req", "req"),
        Entry::Pr => ("entry entry-pr", "pr"),
        Entry::Agent => ("entry entry-agent", "agent"),
        Entry::Chat => ("entry entry-chat", "chat"),
    };
    let shape = match kind {
        Entry::Requirements => view! {
            <path d="M10 4.5H19.5L24.5 9.5V25.5H10ZM19.5 4.5V9.5H24.5" />
            <path d="M13.5 14H21M13.5 17.8H21M13.5 21.6H18.5" />
        }
        .into_any(),
        Entry::Pr => view! {
            <path d="M11.56 8.7V21M23.12 21V13.8L16.32 8.7M16.32 8.7L16.66 14.4M16.32 8.7L22.1 8.4" />
            <circle cx="11.56" cy="6.9" r="2.6" />
            <circle cx="11.56" cy="23.1" r="2.6" />
            <circle cx="23.12" cy="23.1" r="2.6" />
        }
        .into_any(),
        Entry::Agent => view! {
            <rect x="9" y="10" width="16" height="14" rx="3" />
            <path d="M17 10V7M13.8 15.4V17M20.2 15.4V17M14 20.4H20" />
            <circle cx="17" cy="5.6" r="1.4" />
        }
        .into_any(),
        Entry::Chat => view! { <path d="M9 7H25V19.5H17L12 23.5V19.5H9Z" /> }.into_any(),
    };
    view! {
        <span
            class=class
            class:off=!enabled
            title=label
            role="img"
            aria-label=label
            data-ui="work-entry"
            data-ui-key=key
        >
            <svg viewBox="0 0 34 30" width="34" height="30" aria-hidden="true">
                {shape}
            </svg>
        </span>
    }
}
