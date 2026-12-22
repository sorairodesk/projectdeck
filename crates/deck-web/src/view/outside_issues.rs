//! 外の人が書いた Issue の帯（#438）。Deck の GitHub の名義以外が書いた Issue は、利用者が取り込むまで
//! Track にならず bot にも見せない（docs/security.md「Issue の取り込み」）。ここで見つけて、
//! 「取り込む」で Idea の Track にするか、「見送る」でこの端末の帯から外す。題名は外の人の文なので、
//! 文字として出すだけにする。

use crate::view::small::{For, Show, click_fn, memo, spawn_local};
use deck_api::ProjectId;
use leptos::prelude::*;

use crate::browser;
use crate::cards::{self, OutsideIssue};
use crate::client;
use crate::markdown::safe_external;
use crate::sync::Shared;
use crate::view::parts::{Notice, NoticeKind};

/// 看板の上の、外の人の Issue の帯。たたんで置き、「開く」で中身を出す。件がなければ出さない。
#[component]
pub fn OutsideIssueBand(shared: Shared, project: ProjectId) -> impl IntoView {
    let all = {
        let project = project.clone();
        memo(move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| cards::outside_issues(s, &project.0))
                    .unwrap_or_default()
            })
        })
    };
    let project = StoredValue::new(project);
    let skipped = RwSignal::new(browser::stored_outside_skipped());
    let show_skipped = RwSignal::new(false);
    let open = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let is_skipped = move |issue: &OutsideIssue| skipped.with(|s| s.contains(&issue.key));
    let waiting = memo(move |_| all.with(|l| l.iter().filter(|i| !is_skipped(i)).count()));
    let skipped_count = memo(move |_| all.with(|l| l.iter().filter(|i| is_skipped(i)).count()));
    let lines = memo(move |_| {
        let show = show_skipped.get();
        all.with(|l| {
            l.iter()
                .filter(|i| show || !is_skipped(i))
                .map(|i| (i.clone(), is_skipped(i)))
                .collect::<Vec<_>>()
        })
    });
    let set_skipped = move |key: String, skip: bool| {
        skipped.update(|s| {
            s.retain(|k| *k != key);
            if skip {
                s.push(key);
            }
        });
        skipped.with_untracked(|s| browser::store_outside_skipped(s));
    };
    view! {
        <Show when=move || all.with(|l| !l.is_empty())>
            <section class="queue-band outside-band" class:open=move || open.get() data-ui="outside-issues">
                <button
                    type="button"
                    class="queue-band-head"
                    aria-expanded=move || open.get().to_string()
                    on:click=click_fn(move |_| open.update(|o| *o = !*o))
                >
                    <span class="queue-band-title">
                        {move || match waiting.get() {
                            0 => format!("外の人の Issue（見送った {} 件）", skipped_count.get()),
                            n => format!("外の人の Issue {n} 件"),
                        }}
                    </span>
                    <span class="queue-band-open">{move || if open.get() { "閉じる" } else { "開く" }}</span>
                </button>
                <Show when=move || open.get()>
                    <p class="hint outside-note">
                        "Deck の名義以外が書いた Issue です。取り込むまで Track にならず、bot にも見せません。取り込むと Idea に入ります。"
                    </p>
                    <ol class="queue-lines">
                        <For
                            each=move || lines.get()
                            key=|line| line.clone()
                            children=move |(issue, skipped)| view! {
                                <OutsideRow
                                    project=project.get_value()
                                    issue=issue
                                    skipped=skipped
                                    busy=busy
                                    error=error
                                    on_skip=Callback::new(move |(key, skip)| set_skipped(key, skip))
                                />
                            }
                        />
                    </ol>
                    <Show when=move || { skipped_count.get() > 0 }>
                        <button type="button" class="outside-toggle" on:click=click_fn(move |_| show_skipped.update(|s| *s = !*s))>
                            {move || if show_skipped.get() {
                                "見送ったものを隠す".to_owned()
                            } else {
                                format!("見送った {} 件も出す", skipped_count.get())
                            }}
                        </button>
                    </Show>
                    {move || error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
                </Show>
            </section>
        </Show>
    }
}

#[component]
fn OutsideRow(
    project: ProjectId,
    issue: OutsideIssue,
    skipped: bool,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    on_skip: Callback<(String, bool)>,
) -> impl IntoView {
    let OutsideIssue {
        key,
        repo,
        number,
        title,
        author,
        url,
    } = issue;
    let take = {
        let title = title.clone();
        move |_| {
            let (project, repo, title) = (project.clone(), repo.clone(), title.clone());
            busy.set(true);
            error.set(None);
            spawn_local(async move {
                if let Err(e) = client::take_in_issue(&project, repo, number, title).await {
                    error.try_set(Some(format!("#{number} を取り込めません：{e}")));
                }
                busy.try_set(false);
            });
        }
    };
    let skip_key = key.clone();
    view! {
        <li class=if skipped { "queue-line outside-line weak" } else { "queue-line outside-line" } data-ui="outside-line" data-ui-key=key>
            <a href=safe_external(url) target="_blank" rel="noopener noreferrer" title="GitHub で開く">
                {format!("#{number} {title}")}
            </a>
            <span class="weak">{format!("書いた人 @{author}")}</span>
            <span class="actions">
                <button type="button" disabled=move || busy.get() on:click=click_fn(take)>"取り込む"</button>
                <button
                    type="button"
                    disabled=move || busy.get()
                    on:click=click_fn(move |_| on_skip.run((skip_key.clone(), !skipped)))
                >
                    {if skipped { "戻す" } else { "見送る" }}
                </button>
            </span>
        </li>
    }
}
