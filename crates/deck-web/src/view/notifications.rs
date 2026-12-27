//! 通知の設定の画面（#355）。判断待ちをスマホに知らせる ntfy の、送るかどうか・送り先・中身の量を
//! 変え、テストの1通を送って届くかを確かめる。鍵（トークン）は設定ファイルにだけ書けるので、ここでは
//! 付けるかどうかを出すだけにする。答えのない重い判断待ちを知らせ直す間隔と回数と、知らせ直した回の
//! 履歴（#237）もここに出す。

use deck_api::{
    NotificationAttempt, NotificationSettings, RENOTIFY_AFTER_MINUTES_MAX,
    RENOTIFY_AFTER_MINUTES_MIN, RENOTIFY_MAX_LIMIT, RenotifyLog, SetNotificationSettingsRequest,
};
use leptos::prelude::*;

use crate::client;
use crate::notifications::{self, NotificationForm, RENOTIFY_LOG_PAGE, RenotifyRow};
use crate::view::parts::{Loading, Notice, NoticeKind, PageHead, PageTitle, SectionTitle};
use crate::view::small::{Memo, Show, change_fn, click_fn, memo, spawn_local};
use crate::view::time::local_time;

#[component]
pub fn NotificationsPage() -> impl IntoView {
    // サービスの今の値。保存とテストの応答でも置き換える。
    let settings = RwSignal::new(None::<NotificationSettings>);
    let load_error = RwSignal::new(None::<String>);
    spawn_local(async move {
        match client::fetch_notification_settings().await {
            Ok(value) => {
                settings.try_set(Some(value));
            }
            Err(error) => {
                load_error.try_set(Some(error.to_string()));
            }
        }
    });
    view! {
        <PageHead>
            <PageTitle>"通知"</PageTitle>
        </PageHead>
        <p class="hint">
            "判断待ちが開くと、ntfy でスマホに知らせます。ここで変えた値はサービスに保存され、設定ファイルの値より先に効きます。"
        </p>
        {move || load_error.get().map(|error| view! {
            <Notice kind=NoticeKind::Error>{format!("通知の設定を取得できません：{error}")}</Notice>
        })}
        {move || match settings.get() {
            None => load_error.with(Option::is_none).then(|| view! { <Loading /> }).into_any(),
            Some(current) => view! { <NotificationPanels current=current settings=settings /> }.into_any(),
        }}
        <RenotifyLogPanel />
    }
}

/// 設定の欄とテストの欄。サービスの値が変わるたびに作り直し、欄も今の値に戻す。
#[component]
fn NotificationPanels(
    current: NotificationSettings,
    settings: RwSignal<Option<NotificationSettings>>,
) -> impl IntoView {
    let form = RwSignal::new(NotificationForm::from_settings(&current));
    let base = StoredValue::new(current.clone());
    let dirty = memo(move |_| base.with_value(|base| form.with(|f| f.is_dirty(base))));
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    let confirm_reset = RwSignal::new(false);

    let send = move |request: SetNotificationSettingsRequest| {
        saving.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            match client::set_notification_settings(&request).await {
                // 応答で置き換えると欄も作り直されるので、知らせは作り直したあとの欄で出す。
                Ok(value) => {
                    JUST_SAVED.with(|flag| flag.set(true));
                    settings.set(Some(value));
                }
                Err(failure) => {
                    error.try_set(Some(format!("保存できませんでした：{failure}")));
                    saving.try_set(false);
                }
            }
        });
    };
    let save = move |_| {
        if saving.get_untracked() {
            return;
        }
        let request = base.with_value(|base| form.with_untracked(|f| f.request(base)));
        match request {
            Ok(Some(request)) => send(request),
            Ok(None) => {}
            Err(reason) => error.set(Some(reason)),
        }
    };
    let reset = move |_| {
        confirm_reset.set(false);
        send(SetNotificationSettingsRequest {
            reset: true,
            ..Default::default()
        });
    };

    let status = notifications::status_line(&current);
    let token = notifications::token_line(&current);
    let renotify = notifications::renotify_line(&current);
    let changed_on_screen = current.changed_on_screen;
    let has_topic = current.topic.is_some();
    let last = current.last.clone();
    // 一つ前の画面で保存したばかりなら知らせる。保存の応答で欄を作り直すので、印は外に持つ。
    let just_saved = JUST_SAVED.with(|flag| flag.replace(false));
    if just_saved {
        saved.set(true);
    }

    let text_field = |label: &'static str,
                      hint: &'static str,
                      get: fn(&NotificationForm) -> String,
                      put: fn(&mut NotificationForm, String),
                      kind: &'static str| {
        view! {
            <label class="field notify-field">
                <span>{label}</span>
                <input
                    type=kind
                    class="draft-text"
                    prop:value=move || form.with(get)
                    on:input=change_fn(move |ev| {
                        let value = event_target_value(&ev);
                        form.update(|f| put(f, value));
                        saved.set(false);
                    })
                />
                <span class="hint">{hint}</span>
            </label>
        }
    };

    view! {
        <section class="card notify-panel" aria-label="通知の設定" data-ui="notify-settings">
            <SectionTitle>"送り方"</SectionTitle>
            <p class="notify-status" role="status">{status}</p>
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=move || form.with(|f| f.enabled)
                    on:change=change_fn(move |ev| {
                        let on = event_target_checked(&ev);
                        form.update(|f| f.enabled = on);
                        saved.set(false);
                    })
                />
                "判断待ちを知らせる"
            </label>
            {text_field(
                "ntfy のサーバー",
                "http:// か https:// で始めます。ふだんは https://ntfy.sh です。",
                |f| f.server.clone(),
                |f, v| f.server = v,
                "url",
            )}
            {text_field(
                "topic（送り先）",
                "英数字と - _ の64文字まで。ntfy.sh では topic を知る人は誰でも読めるので、推測されない名前にします。スマホの ntfy で同じ topic を購読します。",
                |f| f.topic.clone(),
                |f, v| f.topic = v,
                "text",
            )}
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=move || form.with(|f| f.detail)
                    on:change=change_fn(move |ev| {
                        let on = event_target_checked(&ev);
                        form.update(|f| f.detail = on);
                        saved.set(false);
                    })
                />
                "判断待ちの中身（問いと作業）も送る"
            </label>
            <p class="hint">"外すと、判断待ちの種類だけを送ります。topic を知る人に中身を読まれたくないときは外します。"</p>
            {text_field(
                "押したときに開く URL",
                "通知を押すと開く Deck の Web 版の URL。空にすると、押しても何も開きません。",
                |f| f.click.clone(),
                |f, v| f.click = v,
                "url",
            )}
            <div class="actions">
                <button
                    type="button"
                    class="notify-link"
                    on:click=click_fn(move |_| {
                        if let Some(url) = this_page_url() {
                            form.update(|f| f.click = url);
                            saved.set(false);
                        }
                    })
                >
                    "この Deck の URL を入れる"
                </button>
            </div>
            {text_field(
                "送るまで待つ秒数",
                "判断待ちが開いてから送るまで待ちます（0〜3600）。その間に答えたものは送りません。",
                |f| f.delay.clone(),
                |f, v| f.delay = v,
                "number",
            )}
            <h3 class="notify-subhead">"知らせ直し"</h3>
            <p class="hint">{renotify}</p>
            {text_field(
                "知らせ直すまでの分",
                renotify_after_hint(),
                |f| f.renotify_after.clone(),
                |f, v| f.renotify_after = v,
                "number",
            )}
            {text_field(
                "知らせ直す回数",
                renotify_max_hint(),
                |f| f.renotify_max.clone(),
                |f, v| f.renotify_max = v,
                "number",
            )}
            <p class="hint">{token}</p>
            {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    disabled=move || saving.get() || !dirty.get()
                    on:click=click_fn(save)
                >
                    {move || if saving.get() { "保存中…" } else { "通知の設定を保存" }}
                </button>
                {move || dirty.get().then(|| view! {
                    <button
                        type="button"
                        disabled=move || saving.get()
                        on:click=click_fn(move |_| {
                            base.with_value(|base| form.set(NotificationForm::from_settings(base)));
                            error.set(None);
                        })
                    >
                        "変えた欄を戻す"
                    </button>
                })}
            </div>
            {changed_on_screen.then(|| view! {
                <div class="notify-reset">
                    <Show
                        when=move || confirm_reset.get()
                        fallback=move || view! {
                            <button type="button" disabled=move || saving.get() on:click=click_fn(move |_| confirm_reset.set(true))>
                                "設定ファイルの値に戻す"
                            </button>
                        }
                    >
                        <span class="hint">"この画面で変えた値をすべて消し、設定ファイルの値に戻します。"</span>
                        <button type="button" disabled=move || saving.get() on:click=click_fn(reset)>"戻す"</button>
                        <button type="button" on:click=click_fn(move |_| confirm_reset.set(false))>"やめる"</button>
                    </Show>
                </div>
            })}
        </section>
        <TestPanel has_topic=has_topic dirty=dirty last=last settings=settings />
    }
}

thread_local! {
    /// 保存の応答で欄を作り直したあとに「保存しました」を出すための印。
    static JUST_SAVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// テストの1通を送る欄と、最後に送った結果。
#[component]
fn TestPanel(
    has_topic: bool,
    dirty: Memo<bool>,
    last: Option<NotificationAttempt>,
    settings: RwSignal<Option<NotificationSettings>>,
) -> impl IntoView {
    let sending = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let send = move |_| {
        if sending.get_untracked() {
            return;
        }
        sending.set(true);
        error.set(None);
        spawn_local(async move {
            match client::test_notification().await {
                // 結果は設定の「最後に送った結果」に入れて出す。
                Ok(attempt) => settings.update(|s| {
                    if let Some(s) = s {
                        s.last = Some(attempt);
                    }
                }),
                Err(failure) => {
                    error.try_set(Some(format!("テストの1通を頼めませんでした：{failure}")));
                    sending.try_set(false);
                }
            }
        });
    };
    let last_view = last.map(|attempt| {
        let tone = if attempt.ok { "hint" } else { "notice notice-error" };
        view! {
            <p class=tone role="status">
                {format!("最後に送った結果（{}）：{}", local_time(attempt.at), notifications::attempt_text(&attempt))}
            </p>
        }
    });
    view! {
        <section class="card notify-panel" aria-label="テストの1通" data-ui="notify-test">
            <SectionTitle>"届くか確かめる"</SectionTitle>
            <p class="hint">
                "保存した設定で、テストの1通を送ります。サーバーが受け取ったかまでが分かり、スマホに届いたかはスマホで確かめます。"
            </p>
            {(!has_topic).then(|| view! { <p class="hint">"送り先（topic）を決めて保存すると送れます。"</p> })}
            {move || dirty.get().then(|| view! { <p class="hint">"変えた欄を保存してから送れます。"</p> })}
            <div class="actions">
                <button
                    type="button"
                    disabled=move || sending.get() || dirty.get() || !has_topic
                    on:click=click_fn(send)
                >
                    {move || if sending.get() { "送っています…" } else { "テストの1通を送る" }}
                </button>
            </div>
            {move || error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
            {last_view}
        </section>
    }
}

/// 今開いている Deck の Web 版の URL（`#` から後ろを除く）。
fn this_page_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let origin = location.origin().ok()?;
    let path = location.pathname().ok()?;
    Some(format!("{origin}{path}"))
}

/// 知らせ直すまでの分の欄の説明。数は deck-api の定数と同じであることをビルドで確かめる。
fn renotify_after_hint() -> &'static str {
    const _: () = assert!(RENOTIFY_AFTER_MINUTES_MIN == 30 && RENOTIFY_AFTER_MINUTES_MAX == 1440);
    "前の知らせ（開いたとき、または前の知らせ直し）から数えます（30〜1440 分）。"
}

/// 知らせ直す回数の欄の説明。数は deck-api の定数と同じであることをビルドで確かめる。
fn renotify_max_hint() -> &'static str {
    const _: () = assert!(RENOTIFY_MAX_LIMIT == 5);
    "1件の判断待ちを知らせ直す回数の上限です（0〜5）。0 にすると知らせ直しません。"
}

/// 知らせ直した回の履歴（#237）。新しい順に先頭の何件かを出し、「もっと見る」で足す。
#[component]
fn RenotifyLogPanel() -> impl IntoView {
    let log = RwSignal::new(None::<RenotifyLog>);
    let error = RwSignal::new(None::<String>);
    let shown = RwSignal::new(RENOTIFY_LOG_PAGE);
    spawn_local(async move {
        match client::fetch_renotify_log().await {
            Ok(value) => {
                log.try_set(Some(value));
            }
            Err(failure) => {
                error.try_set(Some(failure.to_string()));
            }
        }
    });
    let rows = memo(move |_| log.with(|l| l.as_ref().map(notifications::renotify_rows)));
    view! {
        <section class="card notify-panel" aria-label="知らせ直した回" data-ui="notify-renotify-log">
            <SectionTitle>"知らせ直した回"</SectionTitle>
            <p class="hint">"答えのない重い判断待ちを知らせ直した回です。新しい順に並べ、送れずに諦めた回には印を付けます。問いを押すと、開いている判断待ちを開きます。"</p>
            {move || error.get().map(|m| view! {
                <Notice kind=NoticeKind::Error>{format!("知らせ直しの履歴を取得できません：{m}")}</Notice>
            })}
            {move || rows.get().map(|rows| {
                if rows.is_empty() {
                    view! { <p class="weak">"まだ知らせ直した回はありません。"</p> }.into_any()
                } else {
                    let total = rows.len();
                    view! {
                        <ul class="renotify-log">
                            {move || rows.iter().take(shown.get()).cloned().map(renotify_row).collect_view()}
                        </ul>
                        <Show when=move || shown.get() < total>
                            <div class="actions">
                                <button type="button" on:click=click_fn(move |_| shown.update(|n| *n += RENOTIFY_LOG_PAGE))>
                                    {move || format!("もっと見る（あと {} 件）", total.saturating_sub(shown.get()))}
                                </button>
                            </div>
                        </Show>
                    }
                    .into_any()
                }
            })}
        </section>
    }
}

fn renotify_row(row: RenotifyRow) -> impl IntoView {
    let RenotifyRow {
        key,
        title,
        href,
        round,
        at,
        gave_up,
        outcome,
        state,
    } = row;
    view! {
        <li class="renotify-row" class:renotify-gave-up=gave_up data-ui="renotify-row" data-ui-key=key>
            {match href {
                Some(href) => view! { <a href=href>{title}</a> }.into_any(),
                None => view! { <span>{title}</span> }.into_any(),
            }}
            <span class="weak">{format!("{round}・{}", local_time(at))}</span>
            {if gave_up {
                view! { <span class="badge renotify-badge">{outcome}</span> }.into_any()
            } else {
                view! { <span class="weak">{outcome}</span> }.into_any()
            }}
            {state.map(|s| view! { <span class="weak">{s}</span> })}
        </li>
    }
}
