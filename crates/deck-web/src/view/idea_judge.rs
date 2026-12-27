//! Idea の一括の判定（#163）。押したときだけ AI が Idea の列をまとめて読み、勧めと理由を1画面に並べる。
//!
//! - 決めるのは利用者。チェックを付けた Idea をまとめて Todo に上げ、見送りと保留は今までの欄
//!   （[`IdeaTriagePanel`]）で決める。欄の理由には AI の理由を下書きとして入れる。
//! - 要相談は、番号つきの問いに選択肢（先頭がおすすめ）か自由な文で答え、まとめて Issue のコメントに書く。
//! - AI の文は Markdown にせず、そのままの文として出す。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::{
    AnswerIdeaRequest, Column, IDEA_ANSWER_MAX_CHARS, IdeaJudgmentList, IdeaJudgmentRun,
    IdeaVerdict, ProjectId, TrackId,
};
use leptos::prelude::*;
use leptos::wasm_bindgen::JsCast;
use leptos::web_sys;

use crate::base::RetryKey;
use crate::cards;
use crate::client;
use crate::idea_judgments::{
    AnswerDraft, DraftKey, JudgedRow, ReadyAnswer, choose_recommended, ready_answers, rows_of,
    run_line, status_line,
};
use crate::markdown::safe_external;
use crate::sync::Shared;
use crate::view::idea_triage::IdeaTriagePanel;
use crate::view::lazy_part::{Part, split_fn};
use crate::view::palette::dialog_frame;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Memo, Show, change_fn, click_fn, effect, memo, spawn_local};

/// 進んでいる間に取り直す間隔（ミリ秒）。
const POLL_MS: i32 = 3000;
/// 取り直せなかったときに、次に取り直すまでの間隔（ミリ秒）。
const RETRY_MS: i32 = 10_000;

/// 看板の Idea の列に置く「まとめて判定」の入口と、開いた画面。
#[component]
pub fn IdeaJudgeEntry(shared: Shared, project: String) -> impl IntoView {
    let project = StoredValue::new(ProjectId(project));
    let open = RwSignal::new(false);
    let entry = NodeRef::<leptos::html::Button>::new();
    let close = Callback::new(move |()| {
        open.set(false);
        // 閉じたら、入口にフォーカスを戻す。
        if let Some(button) = entry.get_untracked() {
            let _ = button.focus();
        }
    });
    view! {
        <button
            type="button"
            data-ui="idea-judge-open"
            node_ref=entry
            title="AI が Idea をまとめて読み、Todo に上げるかの勧めを並べる"
            on:click=click_fn(move |_| open.set(true))
        >
            "まとめて判定"
        </button>
        // 看板の列（スマホでは列を左右のスワイプで切り替える）の外、body の直下に出す。
        <Show when=move || open.get()>
            <leptos::portal::Portal>
                {Part::new("判定の画面")
                    .loading(|| view! { <p class="idea-judge weak">"読み込み中…"</p> })
                    .close(close)
                    .frame(move |notice| dialog_frame("idea-judge", "Idea をまとめて判定する", false, close, notice))
                    .show(move || judge_panel(shared, project.get_value(), close))}
            </leptos::portal::Portal>
        </Show>
    }
}

split_fn! {
    /// 中身は開くまで要らないので、WASM を分けるビルドでは別の WASM から読む（#520）。看板の WASM を
    /// 大きくしない。
    fn judge_panel(shared: Shared, project: ProjectId, close: Callback<()>) -> AnyView {
        view! { <IdeaJudge shared=shared project=project close=close /> }.into_any()
    }
}

/// 画面の中で使い回す値。
#[derive(Clone, Copy)]
struct Panel {
    list: RwSignal<Option<IdeaJudgmentList>>,
    /// Todo に上げるもの（Track の ID）。
    selected: RwSignal<Vec<String>>,
    /// 要相談への答えの下書き（Track と問いごと）。
    drafts: RwSignal<HashMap<DraftKey, AnswerDraft>>,
    /// 結果の分からない送り直しに同じ鍵を使う（二重にコメントを書かない）。
    keys: StoredValue<HashMap<DraftKey, RetryKey<String>>>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    note: RwSignal<Option<String>>,
}

#[component]
fn IdeaJudge(shared: Shared, project: ProjectId, close: Callback<()>) -> impl IntoView {
    let panel = Panel {
        list: RwSignal::new(None),
        selected: RwSignal::new(Vec::new()),
        drafts: RwSignal::new(HashMap::new()),
        keys: StoredValue::new(HashMap::new()),
        busy: RwSignal::new(false),
        error: RwSignal::new(None),
        note: RwSignal::new(None),
    };
    let slides = {
        let project = project.0.clone();
        memo(move |_| {
            shared.snapshot.with(|s| {
                s.as_ref()
                    .map(|s| cards::idea_slides(s, &project))
                    .unwrap_or_default()
            })
        })
    };
    let project = StoredValue::new(project);
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = Arc::clone(&alive);
        move || alive.store(false, Ordering::Relaxed)
    });
    // 取り直しは1つだけ動かす（開いたときと始めたときに頼む）。進んでいる間は続ける。取れなかったときも、
    // 間隔を延ばして続ける（ここで止めると、進み具合が止まったまま始めるボタンも押せない）。
    let watching = RwSignal::new(false);
    let watch = Callback::new(move |()| {
        if watching.get_untracked() {
            return;
        }
        watching.set(true);
        let alive = Arc::clone(&alive);
        let project = project.get_value();
        spawn_local(async move {
            let mut lost = false;
            loop {
                let found = client::fetch_idea_judgments(&project).await;
                if !alive.load(Ordering::Relaxed) {
                    return;
                }
                let wait = match found {
                    Ok(list) => {
                        let running = list.run.as_ref().is_some_and(IdeaJudgmentRun::running);
                        panel.list.set(Some(list));
                        if lost {
                            panel.error.set(None);
                            lost = false;
                        }
                        if !running {
                            watching.set(false);
                            return;
                        }
                        POLL_MS
                    }
                    Err(failed) => {
                        panel.error.set(Some(format!(
                            "判定の一覧を取得できません（取り直しています）：{failed}"
                        )));
                        lost = true;
                        RETRY_MS
                    }
                };
                client::sleep(wait).await;
                if !alive.load(Ordering::Relaxed) {
                    return;
                }
            }
        });
    });
    watch.run(());

    let running = move || {
        panel.list.with(|list| {
            list.as_ref()
                .and_then(|list| list.run.as_ref())
                .is_some_and(IdeaJudgmentRun::running)
        })
    };
    let start = move |_| {
        if panel.busy.get_untracked() {
            return;
        }
        panel.busy.set(true);
        panel.error.set(None);
        panel.note.set(None);
        let project = project.get_value();
        spawn_local(async move {
            match client::start_idea_judgment(&project).await {
                Ok(list) => {
                    panel.list.try_set(Some(list));
                }
                Err(failed) => {
                    panel
                        .error
                        .try_set(Some(format!("判定を始められません：{failed}")));
                }
            }
            panel.busy.try_set(false);
            if panel.busy.is_disposed() {
                return;
            }
            watch.run(());
        });
    };

    let dialog = NodeRef::<leptos::html::Div>::new();
    // 開いたら、画面にフォーカスを移す。
    effect(move |_| {
        if let Some(el) = dialog.get() {
            let _ = el.focus();
        }
    });
    // Esc で閉じる。入力欄の中の Esc は欄のもの（書きかけの答えを消さない）。
    let keys = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        if ev.key() != "Escape" || ev.is_composing() {
            return;
        }
        let tag = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .map(|el| el.tag_name());
        if matches!(tag.as_deref(), Some("INPUT" | "TEXTAREA" | "SELECT")) {
            return;
        }
        ev.prevent_default();
        close.run(());
    });
    on_cleanup(move || keys.remove());

    view! {
        <div
            class="idea-judge"
            role="dialog"
            aria-modal="true"
            aria-label="Idea をまとめて判定する"
            tabindex="-1"
            node_ref=dialog
            data-ui="idea-judge"
        >
            <div class="idea-judge-head">
                <strong>"Idea をまとめて判定する"</strong>
                <button type="button" data-ui="idea-judge-close" on:click=click_fn(move |_| close.run(()))>"閉じる"</button>
            </div>
            <p class="hint">
                "AI が Issue を読み、Todo に上げるかの勧めと理由を出す。押したときだけ動き、読むのは新しい Idea と中身の変わった Idea だけ。勧めだけでは何も変わらない。保留中と Issue のない Idea は出さない"
            </p>
            <div class="actions">
                <button
                    type="button"
                    class="primary"
                    data-ui="idea-judge-start"
                    disabled=move || panel.busy.get() || running() || panel.list.with(Option::is_none)
                    on:click=click_fn(start)
                >
                    {move || match panel.list.with(|l| l.as_ref().map_or(0, |l| l.waiting)) {
                        0 => "変わったものがないか確かめる".to_owned(),
                        n => format!("{n} 件を判定する"),
                    }}
                </button>
                <span class="weak" aria-live="polite" data-ui="idea-judge-status">
                    {move || panel.list.with(|l| match l {
                        Some(list) => status_line(list),
                        None => "読み込んでいます".to_owned(),
                    })}
                </span>
            </div>
            {move || panel.list.with(|l| l.as_ref().and_then(run_line)).map(|line| view! {
                <p class="weak" data-ui="idea-judge-run">{line}</p>
            })}
            {move || panel
                .list
                .with(|l| l.as_ref().and_then(|l| l.run.as_ref()).and_then(|r| r.error.clone()))
                .map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
            <div aria-live="polite">
                {move || panel.note.get().map(|text| view! { <p class="hint">{text}</p> })}
                {move || panel.error.get().map(|e| view! { <Notice kind=NoticeKind::Error>{e}</Notice> })}
            </div>
            {IdeaVerdict::ALL
                .into_iter()
                .map(|verdict| view! { <VerdictSection panel=panel slides=slides verdict=verdict watch=watch /> })
                .collect_view()}
            <AdoptSelected panel=panel slides=slides />
        </div>
    }
}

/// 勧め1つ分の節。行がなければ出さない。「今は上げない」は数が多いので、畳んでおく。
#[component]
fn VerdictSection(
    panel: Panel,
    slides: Memo<Vec<cards::IdeaSlide>>,
    verdict: IdeaVerdict,
    watch: Callback<()>,
) -> impl IntoView {
    let rows = memo(move |_| {
        slides.with(|slides| {
            panel.list.with(|list| {
                list.as_ref()
                    .map(|list| rows_of(list, slides, verdict))
                    .unwrap_or_default()
            })
        })
    });
    // 節の行が全部なくなるか初めて出るときだけ作り直し、開け閉めと書きかけの答えを残す。
    let shown = memo(move |_| rows.with(|rows| !rows.is_empty()));
    let select_all = move |_| {
        let ids = rows.with_untracked(|rows| {
            rows.iter()
                .map(|row| row.slide.id.clone())
                .collect::<Vec<_>>()
        });
        panel.selected.update(|selected| {
            for id in ids {
                if !selected.contains(&id) {
                    selected.push(id);
                }
            }
        });
    };
    move || {
        shown.get().then(|| {
            let key = format!("{verdict:?}").to_lowercase();
            view! {
                <details
                    class="idea-judge-section"
                    data-ui="idea-judge-section"
                    data-ui-key=key
                    open=verdict != IdeaVerdict::Later
                >
                    <summary>
                        {move || format!("{}（{} 件）", verdict.label(), rows.with(Vec::len))}
                    </summary>
                    {(verdict == IdeaVerdict::Adopt).then(|| view! {
                        <div class="actions">
                            <button type="button" data-ui="idea-judge-select-all" on:click=click_fn(select_all)>"上げる勧めを全部選ぶ"</button>
                        </div>
                    })}
                    <ol class="idea-judge-rows">
                        <For
                            each=move || rows.get()
                            key=|row| (
                                row.slide.id.clone(),
                                row.row.judgment.as_ref().map(|j| j.at),
                                row.row.answer.is_some(),
                                row.row.moved,
                                row.slide.title.clone(),
                            )
                            children=move |row| view! { <JudgedIdea panel=panel row=row /> }
                        />
                    </ol>
                    {(verdict == IdeaVerdict::Ask).then(|| view! { <SendAnswers panel=panel rows=rows watch=watch /> })}
                </details>
            }
        })
    }
}

/// Idea 1つと勧め。
#[component]
fn JudgedIdea(panel: Panel, row: JudgedRow) -> impl IntoView {
    let JudgedRow { row, slide } = row;
    let judgment = row.judgment?;
    let id = slide.id.clone();
    let row_key = id.clone();
    let (href, target) = if slide.external {
        (safe_external(slide.href), "_blank")
    } else {
        (slide.href, "_self")
    };
    let checked = {
        let id = id.clone();
        move || panel.selected.with(|s| s.contains(&id))
    };
    let pick = {
        let id = id.clone();
        move |ev: leptos::ev::Event| {
            let on = event_target_checked(&ev);
            panel.selected.update(|s| {
                s.retain(|x| x != &id);
                if on {
                    s.push(id.clone());
                }
            });
        }
    };
    let asked = judgment.asked().map(str::to_owned);
    let body = match (asked, row.answer) {
        (Some(_), Some(answer)) => view! {
            <p class="hint" data-ui="idea-judge-answered">
                {format!("答え：{}（Issue に書いた。次の判定で読む）", answer.text)}
            </p>
        }
        .into_any(),
        (Some(question), None) => view! {
            <AnswerForm panel=panel id=id.clone() question=question options=judgment.options />
        }
        .into_any(),
        (None, _) => ().into_any(),
    };
    let triage = matches!(judgment.verdict, IdeaVerdict::Decline | IdeaVerdict::Later)
        .then(|| judgment.reason.clone());
    Some(view! {
        <li class="idea-judge-row" data-ui="idea-judge-row" data-ui-key=row_key>
            <a class="idea-judge-title" href=href target=target rel="noopener noreferrer">
                {format!("#{} {}", slide.number, slide.title)}
            </a>
            <p class="idea-judge-reason">{judgment.reason}</p>
            {row.moved.then(|| view! {
                <p class="weak">"この判定のあとに動きがあった。もう一度判定すると、変わっていれば読み直す"</p>
            })}
            {body}
            <label class="check">
                <input type="checkbox" prop:checked=checked on:change=change_fn(pick) />
                "Todo に上げる"
            </label>
            {triage.map(|reason| view! { <IdeaTriagePanel track=id held_until=None first_reason=reason /> })}
        </li>
    })
}

/// 要相談の問いと、選択肢（先頭がおすすめ）、自由に書く欄。
#[component]
fn AnswerForm(panel: Panel, id: String, question: String, options: Vec<String>) -> impl IntoView {
    let label = format!("自由に書く：{question}");
    let key: DraftKey = (id.clone(), question.clone());
    let note = {
        let key = key.clone();
        move || {
            panel
                .drafts
                .with(|d| d.get(&key).map(|d| d.note.clone()).unwrap_or_default())
        }
    };
    let write = {
        let key = key.clone();
        move |ev: leptos::ev::Event| {
            let text = event_target_value(&ev);
            panel
                .drafts
                .update(|d| d.entry(key.clone()).or_default().note = text);
        }
    };
    view! {
        <fieldset class="idea-judge-ask" data-ui="idea-judge-ask" disabled=move || panel.busy.get()>
            <legend>{question}</legend>
            {options
                .into_iter()
                .enumerate()
                .map(|(n, option)| {
                    let chosen = {
                        let (key, option) = (key.clone(), option.clone());
                        move || panel.drafts.with(|d| {
                            d.get(&key).and_then(|d| d.option.as_ref()) == Some(&option)
                        })
                    };
                    let choose = {
                        let (key, option) = (key.clone(), option.clone());
                        move |_| panel.drafts.update(|d| {
                            d.entry(key.clone()).or_default().option = Some(option.clone());
                        })
                    };
                    let text = if n == 0 { format!("{option}（おすすめ）") } else { option };
                    view! {
                        <label class="check">
                            <input
                                type="radio"
                                name=format!("idea-judge-{id}")
                                prop:checked=chosen
                                on:change=change_fn(choose)
                            />
                            {text}
                        </label>
                    }
                })
                .collect_view()}
            <textarea
                class="draft-text"
                rows="2"
                maxlength=IDEA_ANSWER_MAX_CHARS
                placeholder="条件や別の答えを自由に書く（任意）"
                aria-label=label
                data-ui="idea-judge-note"
                prop:value=note
                on:input=change_fn(write)
            ></textarea>
        </fieldset>
    }
}

/// 要相談の答えを、おすすめで埋めるボタンと、まとめて送るボタン。
#[component]
fn SendAnswers(panel: Panel, rows: Memo<Vec<JudgedRow>>, watch: Callback<()>) -> impl IntoView {
    let ready =
        memo(move |_| rows.with(|rows| panel.drafts.with(|drafts| ready_answers(rows, drafts))));
    let recommend = move |_| {
        rows.with_untracked(|rows| {
            panel
                .drafts
                .update(|drafts| choose_recommended(rows, drafts));
        });
    };
    let send = move |_| {
        let answers = ready.get_untracked();
        if answers.is_empty() || panel.busy.get_untracked() {
            return;
        }
        panel.busy.set(true);
        panel.error.set(None);
        panel.note.set(None);
        spawn_local(async move {
            let mut sent = 0;
            let mut failed = Vec::new();
            for ReadyAnswer {
                key: draft,
                number,
                text,
            } in answers
            {
                let mut key = None;
                panel.keys.try_update_value(|keys| {
                    key = Some(
                        keys.entry(draft.clone())
                            .or_default()
                            .key_for(&text, client::new_key),
                    );
                });
                // 画面を閉じたら、残りは送らない。
                let Some(key) = key else { return };
                let request = AnswerIdeaRequest {
                    track: TrackId(draft.0.clone()),
                    question: draft.1.clone(),
                    answer: text,
                    idempotency_key: key,
                };
                match client::answer_idea(&request).await {
                    Ok(_) => {
                        sent += 1;
                        panel.drafts.try_update(|d| d.remove(&draft));
                        // 送れたので鍵も捨てる。同じ問いがまた出て同じ答えを送れば、別の答えとして書く。
                        panel.keys.try_update_value(|keys| keys.remove(&draft));
                    }
                    Err(error) => failed.push(format!("#{number}：{error}")),
                }
            }
            if panel.busy.is_disposed() {
                return;
            }
            if sent > 0 {
                panel
                    .note
                    .set(Some(format!("{sent} 件の答えを Issue に書いた")));
            }
            if !failed.is_empty() {
                panel
                    .error
                    .set(Some(format!("答えを書けません（{}）", failed.join("、"))));
            }
            panel.busy.set(false);
            watch.run(());
        });
    };
    view! {
        <div class="actions" data-ui="idea-judge-answers">
            <button type="button" data-ui="idea-judge-recommend" disabled=move || panel.busy.get() on:click=click_fn(recommend)>
                "残りはおすすめを選ぶ"
            </button>
            <button
                type="button"
                class="primary"
                data-ui="idea-judge-send"
                disabled=move || panel.busy.get() || ready.with(Vec::is_empty)
                on:click=click_fn(send)
            >
                {move || match ready.with(Vec::len) {
                    0 => "答えを Issue に書く".to_owned(),
                    n => format!("{n} 件の答えを Issue に書く"),
                }}
            </button>
            <span class="weak">"問いと答えを、Issue のコメントとして書く"</span>
        </div>
    }
}

/// 選んだ Idea を Todo に上げるボタン。画面の下に付けておく。
#[component]
fn AdoptSelected(panel: Panel, slides: Memo<Vec<cards::IdeaSlide>>) -> impl IntoView {
    // 看板の Idea の列に残っているものだけを数える。
    let picked = memo(move |_| {
        slides.with(|slides| {
            panel.selected.with(|selected| {
                slides
                    .iter()
                    .filter(|slide| selected.contains(&slide.id))
                    .map(|slide| (slide.id.clone(), slide.number))
                    .collect::<Vec<_>>()
            })
        })
    });
    let adopt = move |_| {
        let picks = picked.get_untracked();
        if picks.is_empty() || panel.busy.get_untracked() {
            return;
        }
        panel.busy.set(true);
        panel.error.set(None);
        panel.note.set(None);
        spawn_local(async move {
            let mut moved = 0;
            let mut failed = Vec::new();
            for (id, number) in picks {
                match client::move_track(&TrackId(id.clone()), Column::Todo).await {
                    Ok(_) => {
                        moved += 1;
                        panel.selected.try_update(|s| s.retain(|x| x != &id));
                    }
                    Err(error) => failed.push(format!("#{number}：{error}")),
                }
            }
            if moved > 0 {
                panel
                    .note
                    .try_set(Some(format!("{moved} 件を Todo に上げた")));
            }
            if !failed.is_empty() {
                panel
                    .error
                    .try_set(Some(format!("上げられません（{}）", failed.join("、"))));
            }
            panel.busy.try_set(false);
        });
    };
    view! {
        <div class="actions idea-judge-foot">
            <button
                type="button"
                class="primary"
                data-ui="idea-judge-adopt"
                disabled=move || panel.busy.get() || picked.with(Vec::is_empty)
                on:click=click_fn(adopt)
            >
                {move || match picked.with(Vec::len) {
                    0 => "選んだ Idea を Todo に上げる".to_owned(),
                    n => format!("選んだ {n} 件を Todo に上げる"),
                }}
            </button>
        </div>
    }
}
