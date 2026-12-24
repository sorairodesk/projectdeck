//! 「探す」の画面。その他から開く。端末に読み込み済みの Track・Issue・書類の題と番号から探し、
//! 押すと該当の画面へ跳ぶ。照合と並びは `search`（ブラウザなしで試せる部分）が決める。
//!
//! 跳ぶ先は今ある画面に限る。Track は企画のボードを、書類はその Track の書類の一覧を開く
//! （Track ごと・書類ごとの画面はまだない）。Issue はその作業の画面を開く。
//!
//! 入力欄は結果の一覧（`listbox`）を操る `combobox` で、矢印で選んだものを
//! `aria-activedescendant` で伝える。数は一覧の外の `role="status"` の1行で、文だけを書き換える。

use deck_api::SearchSurface;
use leptos::html::Input;
use leptos::prelude::*;

use crate::cards::{column_class, column_label};
use crate::search::{self, Hit, HitGroup, KeyAction, Results};
use crate::search_log::SearchTracker;
use crate::sync::Shared;
use crate::view::parts::{Loading, PageHead, PageTitle};
use crate::view::small::{change_fn, click_fn, effect, follow, memo};

/// 結果の一覧の `id`（入力欄の `aria-controls` が指す）。
const RESULTS_ID: &str = "search-results";

/// 結果1件の `id`（入力欄の `aria-activedescendant` が指す）。
fn hit_id(at: usize) -> String {
    format!("search-hit-{at}")
}

/// 探す画面。`query` は画面の外（`Root`）に持ち、開いた先から戻っても語を残す。
#[component]
pub fn SearchPage(shared: Shared, query: RwSignal<String>) -> impl IntoView {
    let input = NodeRef::<Input>::new();
    let selected = RwSignal::new(0_usize);
    let results = memo(move |_| {
        let text = query.get();
        shared.snapshot.with(|s| {
            s.as_ref()
                .map(|s| search::search(s, &text, search::RESULT_LIMIT))
        })
    });
    // 語が空か。一覧の描き直しを、結果か空かが変わったときだけにするため、語は直に読まない。
    let blank = memo(move |_| query.with(|q| q.trim().is_empty()));
    let loading = memo(move |_| shared.snapshot.with(Option::is_none));
    // 出しているものの数。
    let shown = memo(move |_| results.with(|r| r.as_ref().map_or(0, Results::shown)));
    let status = memo(move |_| {
        if blank.get() {
            return String::new();
        }
        results.with(|r| r.as_ref().map(Results::status).unwrap_or_default())
    });
    let active = memo(move |_| {
        let len = shown.get();
        (len > 0).then(|| hit_id(selected.get().min(len - 1)))
    });
    // 検索の質の記録（#218）。打ちながら変わる語は1回の検索にまとめ、開いたとき・関係のない語に変えた
    // とき・画面を離れたときに送る。戻ってきたときの語は、変えるまで数えない。
    let search_log = StoredValue::new(SearchTracker::new(
        SearchSurface::Find,
        None,
        &query.get_untracked(),
    ));
    effect(move |_| {
        let Some(hits) = results.with(|r| r.as_ref().map(Results::shown)) else {
            return;
        };
        let hits = u32::try_from(hits).unwrap_or(u32::MAX);
        // 結果が同じでも語が変われば見る（0件のまま別の語に変えたときなど）。
        let text = query.get();
        crate::client::report_search(
            search_log
                .try_update_value(|t| t.observe(&text, hits))
                .flatten(),
        );
    });
    on_cleanup(move || {
        crate::client::report_search(search_log.try_update_value(SearchTracker::finish).flatten());
    });
    let opened = Callback::new(move |at: usize| {
        crate::client::report_search(search_log.try_update_value(|t| t.open(at)).flatten());
    });

    // 結果が変わったら、いちばん上を選び直す（語が変わっても結果が同じなら、選んだままにする）。
    effect(move |_| {
        follow(results);
        selected.try_set(0);
    });
    // 語が空のときだけ、開いたら入力欄に焦点を置く。語があるとき（開いた先から戻ったとき）は、
    // スマホでキーボードが急に出ないよう置かない。
    let focus_on_open = query.with_untracked(|q| q.trim().is_empty());
    effect(move |_| {
        if focus_on_open && let Some(field) = input.get() {
            let _ = field.focus();
        }
    });

    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        let action = search::key_action(&ev.key(), ev.is_composing(), ev.key_code());
        if action == KeyAction::None {
            return;
        }
        ev.prevent_default();
        let len = shown.try_get_untracked().unwrap_or(0);
        let Some(current) = selected.try_get_untracked() else {
            return;
        };
        if len == 0 {
            return;
        }
        let at = search::step(current, len, action);
        if action == KeyAction::Open {
            let href = results
                .try_with_untracked(|r| {
                    r.as_ref()
                        .and_then(|r| r.ordered().nth(at).map(|hit| hit.href.clone()))
                })
                .flatten();
            if let (Some(href), Some(window)) = (href, web_sys::window()) {
                opened.run(at);
                let _ = window.location().set_hash(&href);
            }
            return;
        }
        selected.try_set(at);
        scroll_to_hit(at);
    };

    view! {
        <div class="search-page" data-ui="search">
            <PageHead>
                <PageTitle>"探す"</PageTitle>
            </PageHead>
            <input
                type="search"
                class="search-input"
                node_ref=input
                placeholder="Track・Issue・書類の題、または #番号"
                role="combobox"
                aria-label="Track・Issue・書類を探す"
                aria-describedby="search-scope"
                aria-autocomplete="list"
                aria-controls=RESULTS_ID
                aria-expanded=move || (shown.get() > 0).to_string()
                aria-activedescendant=move || active.get()
                autocomplete="off"
                enterkeyhint="go"
                autofocus=focus_on_open
                prop:value=move || query.get()
                on:input=change_fn(move |event| {
                    crate::view::perf::search_typed();
                    query.try_set(event_target_value(&event));
                })
                on:keydown=on_key
                data-ui="search-input"
            />
            <p id="search-scope" class="weak">
                "端末に読み込み済みの Track・Issue・書類の題と番号から探します。会話の本文は探しません。"
            </p>
            {move || loading.get().then(|| view! { <Loading /> })}
            <p class="weak search-count" role="status" data-ui="search-status">
                {move || status.get()}
            </p>
            <p class="weak search-keys" hidden=move || shown.get() == 0>
                "Enter で一番上（↑↓ で選んだもの）を開きます。"
            </p>
            <div
                id=RESULTS_ID
                class="search-results"
                role="listbox"
                aria-label="探した結果"
                hidden=move || shown.get() == 0
            >
                {move || {
                    results
                        .get()
                        .filter(|found| found.shown() > 0)
                        .map(|found| view! { <ResultList found=found selected=selected opened=opened /> })
                }}
            </div>
        </div>
    }
}

/// 結果を種類ごとに並べる。
#[component]
fn ResultList(found: Results, selected: RwSignal<usize>, opened: Callback<usize>) -> impl IntoView {
    let mut index = 0_usize;
    found
        .groups
        .into_iter()
        .map(|group| {
            let count = group.count_label();
            let HitGroup { kind, hits, .. } = group;
            let label_id = format!("search-kind-{}", kind.key());
            let labelled_by = label_id.clone();
            let hits = hits
                .into_iter()
                .map(|hit| {
                    let at = index;
                    index += 1;
                    hit_line(hit, at, selected, opened)
                })
                .collect_view();
            view! {
                <section
                    class="search-group"
                    role="group"
                    aria-labelledby=labelled_by
                    data-ui="search-group"
                    data-ui-key=kind.key()
                >
                    <h2 class="search-kind" id=label_id role="presentation">
                        {kind.label()}
                        <span class="weak">{count}</span>
                    </h2>
                    <ul class="search-hits" role="none">{hits}</ul>
                </section>
            }
        })
        .collect_view()
}

/// 結果1件。押すと該当の画面へ跳ぶ（`opened` で記録に知らせる）。
fn hit_line(
    hit: Hit,
    at: usize,
    selected: RwSignal<usize>,
    opened: Callback<usize>,
) -> impl IntoView {
    let Hit {
        kind,
        title,
        number,
        project,
        column,
        detail,
        href,
        ..
    } = hit;
    let tone = column.map_or("col-plain", column_class);
    // 列は色の点だけでなく、名前でも出す（色だけの手がかりにしない、#220）。
    let mut meta = project;
    for part in column
        .map(column_label)
        .into_iter()
        .chain(detail.as_deref())
    {
        meta.push('・');
        meta.push_str(part);
    }
    let on = move || selected.get() == at;
    view! {
        <li role="none">
            <a
                class=format!("plate search-hit {tone}")
                class:on=on
                href=href
                id=hit_id(at)
                role="option"
                aria-selected=move || on().to_string()
                data-ui="search-hit"
                data-ui-key=kind.key()
                on:click=click_fn(move |_| opened.run(at))
                on:pointermove=move |_| {
                    if selected.try_get_untracked().is_some_and(|current| current != at) {
                        selected.try_set(at);
                    }
                }
            >
                <span class="search-hit-head">
                    <span class="dot" aria-hidden="true"></span>
                    {number.map(|n| view! { <span class="issue">{format!("#{n}")}</span> })}
                    <span class="search-title">{title}</span>
                </span>
                <span class="search-meta">{meta}</span>
            </a>
        </li>
    }
}

/// 矢印で選んだ結果が見えるようにする。
fn scroll_to_hit(at: usize) {
    let found = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(&hit_id(at)));
    if let Some(element) = found {
        let options = web_sys::ScrollIntoViewOptions::new();
        options.set_block(web_sys::ScrollLogicalPosition::Nearest);
        element.scroll_into_view_with_scroll_into_view_options(&options);
    }
}
