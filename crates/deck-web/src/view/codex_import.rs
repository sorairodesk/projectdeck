//! 会話の画面の「取り込み」の欄（#90）。文と決まりは [`crate::codex_import`]。
//!
//! 名前と中身は、Codex が書いたものなので、ただの文字として出す（HTML として入れない）。

use std::collections::BTreeSet;

use deck_api::{
    BindingTarget, CodexChange, CodexChanges, CodexImport, CodexLines, CodexSort, DiffLine,
    DiffLineKind, SessionId, SessionState, TakeCodexChangesRequest,
};
use leptos::html::Div;
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::codex_import as rules;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{Memo, Show, click_fn, effect, memo, spawn_local};

/// 「終わったと確かめるのを待っている」間に、読み直す間。
const LOOK_AGAIN_MS: i32 = 3_000;

/// 欄の状態。
#[derive(Clone, Copy)]
struct Panel {
    session: StoredValue<SessionId>,
    /// 読んだ様子。`None` は、まだ読んでいる。
    shown: RwSignal<Option<CodexImport>>,
    error: RwSignal<Option<String>>,
    /// 取り込んだ・捨てたときの文。
    done: RwSignal<Option<&'static str>>,
    busy: RwSignal<bool>,
    /// 利用者が選んだ、目立たせるもの。
    picked: RwSignal<BTreeSet<String>>,
    /// 後から頼んだ読み込みがあれば、前の応答は捨てる。
    turn: StoredValue<u32>,
}

/// 頼んでいる操作。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Take,
    Continue,
    Drop,
}

impl Panel {
    fn set(self, next: CodexImport) {
        let version = |import: &Option<CodexImport>| match import {
            Some(CodexImport::Changes(changes)) => Some(changes.version.clone()),
            _ => None,
        };
        let new = Some(next);
        // 見せ直したら、選んだものは持ち越さない。
        if self.shown.with_untracked(version) != version(&new) {
            self.picked.try_update(BTreeSet::clear);
        }
        self.shown.try_set(new);
    }

    fn load(self) {
        let Some(turn) = self.turn.try_update_value(|turn| {
            *turn += 1;
            *turn
        }) else {
            return;
        };
        spawn_local(async move {
            loop {
                let answer = client::fetch_codex_import(&self.session.get_value()).await;
                if self.turn.try_get_value() != Some(turn) {
                    return;
                }
                match answer {
                    Ok(next) => {
                        let waiting = next == CodexImport::Checking;
                        self.set(next);
                        if !waiting {
                            return;
                        }
                    }
                    Err(failure) => {
                        self.error
                            .try_set(Some(format!("変更を読めませんでした：{failure}")));
                        return;
                    }
                }
                client::sleep(LOOK_AGAIN_MS).await;
                if self.turn.try_get_value() != Some(turn) {
                    return;
                }
            }
        });
    }

    fn act(self, act: Act) {
        if self.busy.get_untracked() {
            return;
        }
        let version = self.shown.with_untracked(|shown| match shown {
            Some(CodexImport::Changes(changes)) => Some(changes.version.clone()),
            _ => None,
        });
        let picked = self.picked.get_untracked().into_iter().collect();
        self.busy.set(true);
        self.error.set(None);
        // 読み直しの途中のものが、この後の様子を上書きしないように。
        self.turn.update_value(|turn| *turn += 1);
        spawn_local(async move {
            let id = self.session.get_value();
            let answer: Result<CodexImport, ClientError> = match (act, version) {
                (Act::Take, Some(version)) => {
                    let request = TakeCodexChangesRequest { version, picked };
                    client::take_codex_changes(&id, &request).await
                }
                (Act::Take, None) => return self.busy.set(false),
                (Act::Continue, _) => client::continue_codex_changes(&id).await,
                (Act::Drop, _) => client::drop_codex_changes(&id).await,
            };
            self.busy.try_set(false);
            match answer {
                Ok(next) => {
                    if next == CodexImport::NotWaiting {
                        self.done.try_set(Some(match act {
                            Act::Drop => rules::DROPPED,
                            Act::Take | Act::Continue => rules::TAKEN,
                        }));
                    }
                    self.set(next);
                }
                // 差分が変わっていたときも、取り直して見せ直す。
                Err(failure) => {
                    self.error.try_set(Some(failure.to_string()));
                    self.load();
                }
            }
        });
    }
}

#[component]
pub fn ImportPanel(
    session: StoredValue<SessionId>,
    state: Memo<Option<SessionState>>,
) -> impl IntoView {
    let panel = Panel {
        session,
        shown: RwSignal::new(None),
        error: RwSignal::new(None),
        done: RwSignal::new(None),
        busy: RwSignal::new(false),
        picked: RwSignal::new(BTreeSet::new()),
        turn: StoredValue::new(0),
    };
    // 終わる途中と終わった会話だけ、取り込みを待ちうる。状態が変わるたびに読み直す。
    let over = memo(move |_| {
        state.get().filter(|state| {
            matches!(
                state,
                SessionState::Interrupted
                    | SessionState::Done
                    | SessionState::Failed
                    | SessionState::Unknown
            )
        })
    });
    effect(move |_| {
        if over.get().is_some() {
            panel.load();
        }
    });
    let visible = move || {
        over.get().is_some()
            && (panel.done.with(Option::is_some)
                || panel.error.with(Option::is_some)
                || panel
                    .shown
                    .with(|s| s.as_ref().is_some_and(|s| *s != CodexImport::NotWaiting)))
    };
    view! {
        <Show when=visible>
            <section class="card codex-import" aria-label="取り込み" data-ui="codex-import">
                <h2>"取り込み"</h2>
                {move || panel.done.get().map(|text| view! { <p role="status">{text}</p> })}
                {move || panel.error.get().map(|m| view! { <Notice kind=NoticeKind::Error>{m}</Notice> })}
                {move || panel.shown.get().map(|shown| body(panel, shown))}
            </section>
        </Show>
    }
}

fn body(panel: Panel, shown: CodexImport) -> AnyView {
    match shown {
        CodexImport::NotWaiting => ().into_any(),
        CodexImport::Checking => view! {
            <p class="weak" role="status">"Codex が終わったと確かめるのを待っています。"</p>
        }
        .into_any(),
        CodexImport::Changes(changes) => changes_view(panel, changes).into_any(),
        CodexImport::Stopped { why } => view! {
            <p role="status">{why}</p>
            <div class="actions">
                <button type="button" class="primary" disabled=move || panel.busy.get() on:click=click_fn(move |ev| {
                    if ev.detail() <= 1 {
                        panel.act(Act::Continue);
                    }
                })>"取り込みを続ける"</button>
                <DropButton panel=panel />
            </div>
        }
        .into_any(),
        CodexImport::Unavailable { why } => view! {
            <p role="status">{why}</p>
            <div class="actions">
                <button type="button" disabled=move || panel.busy.get() on:click=click_fn(move |_| {
                    panel.error.set(None);
                    panel.load();
                })>"読み直す"</button>
                <DropButton panel=panel />
            </div>
        }
        .into_any(),
    }
}

/// 押す前の確かめの窓。開いたら、画面の中ほどへ送る。
#[component]
fn Confirm(
    panel: Panel,
    asking: RwSignal<bool>,
    act: Act,
    label: &'static str,
    ui: &'static str,
    go: &'static str,
    children: Children,
) -> impl IntoView {
    let node = NodeRef::<Div>::new();
    // 欄は会話の下の固定の欄より上にあるので、端に寄せると後ろに隠れる。画面の中ほどへ送る。
    request_animation_frame(move || {
        if let Some(node) = node.try_get_untracked().flatten() {
            let middle = web_sys::ScrollIntoViewOptions::new();
            middle.set_block(web_sys::ScrollLogicalPosition::Center);
            node.scroll_into_view_with_scroll_into_view_options(&middle);
        }
    });
    view! {
        <div class="tell-now" node_ref=node role="group" aria-label=label data-ui=ui>
            {children()}
            <div class="actions">
                <button type="button" class="primary" disabled=move || panel.busy.get() on:click=click_fn(move |ev| {
                    // 続けて押した2つ目（ダブルクリック）は、確かめの文を読んでいないので数えない。
                    if ev.detail() <= 1 {
                        panel.act(act);
                    }
                })>{go}</button>
                <button type="button" on:click=click_fn(move |_| asking.set(false))>"やめる"</button>
            </div>
        </div>
    }
}

/// 「捨てる」と、その確かめ。
#[component]
fn DropButton(panel: Panel) -> impl IntoView {
    let asking = RwSignal::new(false);
    view! {
        <button
            type="button"
            data-ui="codex-drop"
            aria-expanded=move || asking.get().to_string()
            disabled=move || panel.busy.get()
            on:click=click_fn(move |ev| {
                if ev.detail() <= 1 {
                    asking.update(|asking| *asking = !*asking);
                }
            })
        >
            "捨てる"
        </button>
        <Show when=move || asking.get()>
            <Confirm panel=panel asking=asking act=Act::Drop label="捨てるの確かめ" ui="codex-drop-confirm" go="捨てる">
                <p>{rules::DROP_NOTE}</p>
            </Confirm>
        </Show>
    }
}

fn changes_view(panel: Panel, changes: CodexChanges) -> impl IntoView {
    let groups = rules::GROUPS
        .into_iter()
        .filter_map(|(sort, heading)| {
            let list = rules::of_sort(&changes, sort);
            (!list.is_empty()).then(|| {
                let rows = list
                    .into_iter()
                    .map(|change| change_row(panel, change.clone()))
                    .collect_view();
                view! {
                    <h3>{format!("{heading}（{} 件）", rows_len(&changes, sort))}</h3>
                    <ul class="codex-changes">{rows}</ul>
                }
            })
        })
        .collect_view();
    let unread = (!changes.unread.is_empty()).then(|| {
        let names = changes
            .unread
            .iter()
            .map(|path| view! { <li class="codex-path">{path.clone()}</li> });
        view! {
            <h3>"読めなかったもの"</h3>
            <ul class="codex-changes">{names.collect_view()}</ul>
        }
    });
    let ignored = (changes.ignored > 0).then(|| {
        format!(
            "無視されるもの（.gitignore）：{} 件。取り込みません。",
            changes.ignored
        )
    });
    let refusal = {
        let changes = StoredValue::new(changes);
        memo(move |_| {
            panel
                .picked
                .with(|picked| changes.with_value(|changes| rules::take_refusal(changes, picked)))
        })
    };
    let asking = RwSignal::new(false);
    view! {
        {groups}
        {unread}
        {ignored.map(|text| view! { <p class="weak">{text}</p> })}
        {move || refusal.get().map(|why| view! { <p class="hint" role="status">{why}</p> })}
        <div class="actions">
            <button
                type="button"
                class="primary"
                data-ui="codex-take"
                aria-expanded=move || asking.get().to_string()
                disabled=move || panel.busy.get() || refusal.get().is_some()
                on:click=click_fn(move |ev| {
                    if ev.detail() <= 1 {
                        asking.update(|asking| *asking = !*asking);
                    }
                })
            >
                "取り込む"
            </button>
            <DropButton panel=panel />
        </div>
        <Show when=move || asking.get() && refusal.get().is_none()>
            <Confirm panel=panel asking=asking act=Act::Take label="取り込むの確かめ" ui="codex-take-confirm" go="取り込む">
                <ul>{rules::TAKE_NOTES.map(|note| view! { <li>{note}</li> }).collect_view()}</ul>
            </Confirm>
        </Show>
        {move || panel.busy.get().then(|| view! { <p class="weak" role="status">"作業フォルダに書いています…"</p> })}
    }
}

fn rows_len(changes: &CodexChanges, sort: CodexSort) -> usize {
    rules::of_sort(changes, sort).len()
}

fn change_row(panel: Panel, change: CodexChange) -> impl IntoView {
    let kind = rules::kind_label(&change);
    let exec = rules::exec_note(&change);
    let facts = rules::file_facts(&change);
    let pick = change
        .id
        .clone()
        .filter(|_| change.sort == CodexSort::Marked)
        .map(|id| {
            let label = format!("{} を取り込む", change.shown);
            let checked = {
                let id = id.clone();
                move || panel.picked.with(|picked| picked.contains(&id))
            };
            view! {
                <label class="codex-pick">
                    <input
                        type="checkbox"
                        aria-label=label
                        prop:checked=checked
                        disabled=move || panel.busy.get()
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            panel.picked.update(|picked| match on {
                                true => {
                                    picked.insert(id.clone());
                                }
                                false => {
                                    picked.remove(&id);
                                }
                            });
                        }
                    />
                    "選ぶ"
                </label>
            }
        });
    let reasons = change
        .reasons
        .iter()
        .map(|reason| view! { <li>{reason.clone()}</li> })
        .collect_view();
    let has_reasons = !change.reasons.is_empty();
    view! {
        <li class="codex-change">
            <p class="codex-change-head">
                <span class="codex-path">{change.shown.clone()}</span>
                <span class="weak">{kind}{exec.map(|text| format!("・{text}"))}</span>
            </p>
            {pick}
            {has_reasons.then(|| view! { <ul class="codex-reasons">{reasons}</ul> })}
            {facts.into_iter().map(|fact| view! { <p class="weak codex-path">{fact}</p> }).collect_view()}
            {change.lines.map(|lines| lines_view(lines, change.shown.clone()))}
        </li>
    }
}

/// 行の差分。開くまで描かない（大きい差分でも、欄は軽い）。
fn lines_view(lines: CodexLines, path: String) -> impl IntoView {
    let summary = format!("行の差分（+{} −{}）", lines.additions, lines.deletions);
    let label = format!("{path} の行の差分");
    let open = RwSignal::new(false);
    let lines = StoredValue::new(lines);
    view! {
        <details on:toggle=move |ev| {
            let details = event_target::<web_sys::HtmlDetailsElement>(&ev);
            open.set(details.open());
        }>
            <summary>{summary}</summary>
            {move || open.get().then(|| lines.with_value(|lines| hunks_view(lines, label.clone())))}
        </details>
    }
}

fn hunks_view(lines: &CodexLines, label: String) -> impl IntoView + use<> {
    let hunks = lines
        .hunks
        .iter()
        .map(|hunk| {
            let rows = hunk.lines.iter().map(row).collect_view();
            view! {
                <div class="diff-hunk">
                    <p class="diff-hunk-head">{hunk.header.clone()}</p>
                    <div class="diff-scroll" tabindex="0" role="group" aria-label=label.clone()>
                        <div class="diff-table">{rows}</div>
                    </div>
                </div>
            }
        })
        .collect_view();
    let notes = [
        lines
            .truncated
            .then_some("大きいので、後ろの行を省きました。"),
        lines
            .open_end_before
            .then_some("元は、終わりに改行がありません。"),
        lines
            .open_end_after
            .then_some("今は、終わりに改行がありません。"),
    ];
    view! {
        {hunks}
        {notes.into_iter().flatten().map(|note| view! { <p class="hint">{note}</p> }).collect_view()}
    }
}

fn row(line: &DiffLine) -> impl IntoView + use<> {
    let (class, mark) = match line.kind {
        DiffLineKind::Added => ("diff-row diff-add", "+"),
        DiffLineKind::Removed => ("diff-row diff-del", "-"),
        DiffLineKind::Context => ("diff-row", " "),
    };
    let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
    view! {
        <div class=class>
            <span class="diff-gutter">
                <span class="diff-num">{number(line.old_line)}</span>
                <span class="diff-num">{number(line.new_line)}</span>
                <span class="diff-mark">{mark}</span>
            </span>
            <code class="diff-code">{line.text.clone()}{line.cut.then_some("…（省略）")}</code>
            {line.cr.then_some(view! { <span class="weak">"CRLF"</span> })}
        </div>
    }
}

/// 取り込み待ちの作業で Claude を始める所に出す1行。`asked` は、確かめる作業と、確かめ直すきっかけになる Codex の
/// 会話の状態。どちらかが変わるたびに確かめる。
#[component]
pub fn ImportWarning(asked: Memo<Option<Asked>>) -> impl IntoView {
    let waiting = RwSignal::new(false);
    effect(move |_| {
        let Some((target, _)) = asked.get() else {
            waiting.set(false);
            return;
        };
        spawn_local(async move {
            let answer = client::fetch_codex_import_waits(target).await;
            waiting.try_set(answer.unwrap_or(false));
        });
    });
    view! {
        <Show when=move || waiting.get()>
            <p class="hint" role="status" data-ui="codex-import-warning">{rules::CLAUDE_WARNING}</p>
        </Show>
    }
}

/// [`ImportWarning`] に確かめさせること。
pub type Asked = (BindingTarget, Vec<(SessionId, SessionState)>);
