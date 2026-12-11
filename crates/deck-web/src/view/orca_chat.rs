//! Orca のエージェント1件の会話。読み取りだけで、送信の操作は置かない。
//! 本文はコンソールにもブラウザの保存にも出さない。

use deck_api::{Detail, OrcaEntry, OrcaRole, OrcaSessionId};
use leptos::prelude::*;

use crate::client;
use crate::orca;
use crate::route;
use crate::sync::Shared;
use crate::view::markdown::markdown_view;
use crate::view::orca::{Polled, fetched_line, poll};
use crate::view::parts::{BackLink, Loading, Notice, NoticeKind, PageHead, PageTitle};

const CONVERSATION_SECS: u32 = 15;

#[component]
pub fn OrcaChatPage(shared: Shared, agent: OrcaSessionId) -> impl IntoView {
    let saver = Memo::new(move |_| shared.mode.get().mode.is_saver());
    // 会話は長いので、通常でも省いた形で取り、全文は利用者が選んだときだけ取る。
    let full = RwSignal::new(false);
    let Polled {
        loaded,
        again,
        clock,
    } = poll(CONVERSATION_SECS, saver, move || {
        let agent = agent.clone();
        let detail = if full.get() {
            Detail::Full
        } else {
            Detail::Summary
        };
        async move { client::fetch_orca_conversation(&agent, detail).await }
    });
    let data = loaded.data;
    // 中身が変わったときだけ描き直す（文字の選択とスクロールの位置を保つ）。
    let entries = Memo::new(move |_| data.with(|d| d.as_ref().map(|d| d.entries.clone())));
    let head = Memo::new(move |_| data.with(|d| d.as_ref().map(|d| d.agent.clone())));
    let fetched = Memo::new(move |_| data.with(|d| d.as_ref().map(|d| d.fetched_at)));
    let limited = Memo::new(move |_| data.with(|d| d.as_ref().is_some_and(|d| d.limited)));
    let stale = Memo::new(move |_| {
        loaded.error.with(Option::is_some)
            || fetched
                .get()
                .is_some_and(|at| orca::is_stale(at, clock.get()))
    });
    let shortened = Memo::new(move |_| {
        entries.with(|e| {
            e.as_ref().is_some_and(|e| {
                e.iter().any(|entry| match entry {
                    OrcaEntry::Message(message) => message.shortened,
                    OrcaEntry::Mail(mail) => mail.shortened,
                    OrcaEntry::Tool(_) | OrcaEntry::Failure(_) => false,
                })
            })
        })
    });
    // 最初に読めたときだけ、新しい発言のある末尾へ移る。
    Effect::new(move |done: Option<bool>| {
        let ready = entries.with(Option::is_some);
        if ready && done != Some(true) {
            request_animation_frame(|| window().scroll_to_with_x_and_y(0.0, 1e9));
        }
        ready || done == Some(true)
    });

    view! {
        <PageHead>
            <BackLink href=route::ORCA_HREF label="Orca の一覧へ" />
            <PageTitle>
                {move || head.with(|a| a.as_ref().map(|a| orca::title(a).to_owned()).unwrap_or_default())}
            </PageTitle>
            {move || head.get().map(|agent| {
                let (label, tone) = orca::status(&agent, stale.get());
                view! { <span class=format!("badge {tone}")>{label}</span> }
            })}
            <button type="button" on:click=move |_| again.update(|n| *n += 1)>"更新"</button>
        </PageHead>
        {move || head.get().map(|agent| {
            let mut parts: Vec<String> = agent.bot.iter().cloned().collect();
            parts.extend(orca::place(&agent));
            view! { <p class="weak">{parts.join("・")}</p> }
        })}
        {move || fetched.get().map(|at| view! {
            <p class="weak">{fetched_line(at, clock.get(), stale.get())}</p>
        })}
        <p class="weak">"読み取り専用です。送信は Orca の画面で行います。"</p>
        {move || loaded.error.get().map(|error| view! {
            <Notice kind=NoticeKind::Error>{format!("会話を読めません：{error}")}</Notice>
        })}
        {move || (data.with(Option::is_none) && loaded.error.with(Option::is_none))
            .then(|| view! { <Loading /> })}
        {move || (shortened.get() && !full.get()).then(|| view! {
            <div class="actions">
                <button type="button" on:click=move |_| full.set(true)>"全文を読み込む"</button>
            </div>
        })}
        {move || limited.get().then(|| view! { <p class="weak">"これより前の発言は、ここでは読めません"</p> })}
        <ul class="posts" aria-label="会話">
            {move || entries.get().unwrap_or_default().into_iter().map(entry_view).collect_view()}
        </ul>
    }
}

fn entry_view(entry: OrcaEntry) -> AnyView {
    let omitted =
        |shortened: bool| shortened.then(|| view! { <p class="weak">"（省略されています）"</p> });
    match entry {
        OrcaEntry::Message(message) => {
            let body = if message.role == OrcaRole::Assistant {
                markdown_view(&message.text).into_any()
            } else {
                view! { <p class="body">{message.text}</p> }.into_any()
            };
            view! {
                <li class="card post">
                    <p class="meta">{orca::role_name(message.role)}</p>
                    {body}
                    {omitted(message.shortened)}
                </li>
            }
            .into_any()
        }
        OrcaEntry::Mail(mail) => view! {
            <li class="card post">
                <p class="meta">
                    {format!("メール（{}）：{}", orca::mail_type(&mail.mail_type), mail.from)}
                </p>
                {mail.subject.map(|subject| view! { <p class="body">{subject}</p> })}
                <p class="body">{mail.text}</p>
                {omitted(mail.shortened)}
            </li>
        }
        .into_any(),
        OrcaEntry::Tool(tool) => view! {
            <li class="meta">{format!("ツール {}：{}", tool.name, orca::tool_state(tool.state))}</li>
        }
        .into_any(),
        OrcaEntry::Failure(failure) => view! {
            <li class="notice notice-error">{failure.text}</li>
        }
        .into_any(),
    }
}
