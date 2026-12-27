//! 発言からスレッドを始める操作と、その発言から作ったスレッドへの入口（#40）。会話の発言の操作の列
//! （`.post-actions`）に置く。

use deck_api::{IdempotencyKey, MessageRef, ProjectId, ThreadAnchor};
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::route;
use crate::sync::Shared;
use crate::threads::{OriginThread, OriginThreads};
use crate::view::load::load_again;
use crate::view::small::{Memo, click_fn, memo, spawn_local};

/// 会話の発言から作ったスレッドの表。会話の画面が [`ThreadLinks::provide`] で渡し、発言ごとの
/// [`StartThreadButton`] が引く。
#[derive(Clone, Copy)]
pub struct ThreadLinks(Memo<OriginThreads>);

impl ThreadLinks {
    /// 会話の企画（`project`）のスレッドの一覧を1回読み、この部品の下へ渡す。スレッドの出来事が届いたら
    /// 読み直し、読めなかったままなら、つながり直したときにも読む。
    ///
    /// 省通信の間は読まない（読んであった分は残す）。読めないときも何も出さず、スレッドを作るほうは
    /// 今までどおり使える。
    pub fn provide(
        shared: Shared,
        project: impl Fn() -> Option<ProjectId> + Send + Sync + 'static,
    ) -> Self {
        let project = memo(move |_| project());
        let saver = memo(move |_| shared.mode.get().mode.is_saver());
        let listed = load_again(shared, move || {
            let project = if saver.get() {
                None
            } else {
                shared.thread_events.track();
                project.get()
            };
            async move {
                match project {
                    Some(project) => client::fetch_threads(&project).await.map(Some),
                    None => Ok::<_, ClientError>(None),
                }
            }
        });
        let links = Self(memo(move |last: Option<&OriginThreads>| {
            listed.data.with(|page| match page {
                Some(Some(page)) => OriginThreads::new(&page.threads),
                _ => last.cloned().unwrap_or_default(),
            })
        }));
        provide_context(links);
        links
    }

    /// 発言から作ったスレッドの数（追う）。表があとから届いて入口の行が増えたことを、一番下を追いかける
    /// 会話へ知らせるのに使う。
    pub fn count(self) -> usize {
        self.0.with(OriginThreads::count)
    }
}

/// `anchor` の発言を起点にスレッドを作り、そのスレッドを開く。その発言から作ったスレッドがもうあれば、
/// 下の行に「スレッド N件」を出す。
#[component]
pub fn StartThreadButton(
    project: ProjectId,
    anchor: ThreadAnchor,
    /// どの発言か（「Claude（12/11 10:32）の発言」）。発言ごとに並ぶボタンを読み上げで見分けられる
    /// ように、読み上げ名の頭に付ける。
    of: String,
) -> impl IntoView {
    let label = format!("{of}からスレッドを作る");
    let made = use_context::<ThreadLinks>()
        .zip(anchor.message.clone())
        .map(|(links, message)| view! { <MadeThreads links=links message=message of=of /> });
    // 送り直しても二重に作らないように、鍵はこのボタンで1つ使う。
    let key = RwSignal::new(None::<IdempotencyKey>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let start = move |_| {
        let (project, anchor) = (project.clone(), anchor.clone());
        let current = key
            .try_get_untracked()
            .flatten()
            .unwrap_or_else(client::new_key);
        key.try_set(Some(current.clone()));
        busy.try_set(true);
        error.try_set(None);
        spawn_local(async move {
            match client::create_thread(&project, anchor, current).await {
                Ok(created) => {
                    key.try_set(None);
                    let href = route::thread_href(&created.thread);
                    if let Some(window) = web_sys::window()
                        && window.location().set_hash(&href).is_err()
                    {
                        error.try_set(Some("作ったスレッドを開けない".to_owned()));
                    }
                }
                Err(failure) => {
                    error.try_set(Some(failure.to_string()));
                }
            }
            busy.try_set(false);
        });
    };

    // 発言の操作の列（`.post-actions`）に、引用して返すボタンと並べて置く。
    view! {
        <button
            type="button"
            class="post-action start-thread"
            title="この発言を起点に新しいスレッドを作り、別の画面で腰を据えて相談を続ける"
            aria-label=label
            disabled=move || busy.get()
            on:click=click_fn(start)
        >
            "スレッドを作る"
        </button>
        {made}
        {move || error.get().map(|message| view! { <p class="notice notice-error" role="alert">{message}</p> })}
    }
}

/// この発言から作ったスレッドへの入口。1件なら押すとそのスレッドを開き、2件以上なら題名の一覧を開く。
/// なければ何も出さない。
///
/// スマホの幅で操作の列に3つ並べると折り返すので、いつも操作の下の行に置く（120-threads.css）。
#[component]
fn MadeThreads(
    links: ThreadLinks,
    message: MessageRef,
    /// どの発言か（[`StartThreadButton`] の `of`）。
    of: String,
) -> impl IntoView {
    let threads = memo(move |_| links.0.with(|table| table.of(&message).to_vec()));
    let of = StoredValue::new(of);
    // 一覧を読み直しても、開いたままにする。
    let open = RwSignal::new(false);
    move || {
        let threads = threads.get();
        let count = threads.len();
        let text = format!("スレッド {count}件");
        let label = of.with_value(|of| format!("{of}から作った{text}"));
        match threads.as_slice() {
            [] => ().into_any(),
            [thread] => view! {
                <div class="post-threads">
                    <a
                        class="button post-action"
                        href=route::thread_href(&thread.id)
                        title=thread.title.clone()
                        aria-label=label
                        data-ui="post-threads"
                    >
                        {text}
                    </a>
                </div>
            }
            .into_any(),
            _ => view! {
                <div class="post-threads">
                    <button
                        type="button"
                        class="post-action"
                        aria-expanded=move || open.get().to_string()
                        aria-label=label
                        data-ui="post-threads"
                        on:click=click_fn(move |_| open.update(|open| *open = !*open))
                    >
                        {text}
                    </button>
                    <ul hidden=move || !open.get()>
                        {threads.into_iter().map(thread_item).collect_view()}
                    </ul>
                </div>
            }
            .into_any(),
        }
    }
}

fn thread_item(thread: OriginThread) -> impl IntoView {
    view! {
        <li>
            <a href=route::thread_href(&thread.id)>{thread.title}</a>
        </li>
    }
}
