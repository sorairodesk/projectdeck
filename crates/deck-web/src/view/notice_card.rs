//! bot の会話に届く Deck・ほかのエージェント からの知らせのカード。
//!
//! 読み解きは [`crate::notice`]。ここは描くだけにする。種類は色と記号と文字の3つで示し、
//! 色だけに頼らない。長い本文は `<details>` でたたむ。

use leptos::prelude::*;

use crate::notice::{NoticeTone, ParsedNotice, should_fold};
use crate::view::icons::{tone_failure_icon, tone_info_icon, tone_success_icon, tone_waiting_icon};
use crate::view::markdown::markdown_view;
use crate::view::small::click_fn;

#[component]
pub fn NoticeCard(notice: ParsedNotice, at: String) -> impl IntoView {
    let ParsedNotice {
        source,
        tone,
        status,
        headline,
        links,
        detail,
    } = notice;
    let icon = match tone {
        NoticeTone::Success => tone_success_icon().into_any(),
        NoticeTone::Failure => tone_failure_icon().into_any(),
        NoticeTone::Waiting => tone_waiting_icon().into_any(),
        NoticeTone::Info => tone_info_icon().into_any(),
    };
    let class = format!("notice-card notice-card-{}", tone.class());
    let links = links
        .into_iter()
        .map(|link| {
            // Deck の中のリンクは同じタブで、GitHub は別のタブで開く。
            let external = !link.href.starts_with('#');
            view! {
                <a
                    class="notice-link"
                    href=link.href
                    target=external.then_some("_blank")
                    rel=external.then_some("noreferrer")
                >
                    {link.label}
                </a>
            }
        })
        .collect_view();
    let body = (!detail.is_empty()).then(|| {
        if should_fold(&detail) {
            let open = RwSignal::new(false);
            view! {
                <div class="notice-fold" class:is-open=move || open.get()>
                    <div class="notice-fold-body">{markdown_view(&detail)}</div>
                    <button type="button" class="notice-fold-toggle" on:click=click_fn(move |_| open.update(|o| *o = !*o))>
                        {move || if open.get() { "たたむ" } else { "続きを読む" }}
                    </button>
                </div>
            }
            .into_any()
        } else {
            markdown_view(&detail).into_any()
        }
    });
    view! {
        <article class=class aria-label=source.label() data-ui="notice-card" data-ui-key=tone.class()>
            <span class="notice-icon" aria-hidden="true">{icon}</span>
            <div class="notice-main">
                <p class="notice-source">
                    <span>{source.label()}</span>
                    <span class="weak">{at}</span>
                </p>
                <p class="notice-headline">{headline}</p>
                <p class="notice-meta">
                    <span class="notice-badge">
                        <span aria-hidden="true">{tone.mark()}</span>
                        {status}
                    </span>
                    {links}
                </p>
                {body}
            </div>
        </article>
    }
}
