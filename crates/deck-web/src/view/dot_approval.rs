//! 企画の dot の書き込みの、承認の設定。種類ごとに「手動」にするかを選ぶ（新しい企画では、作業を始める操作と
//! セッションに送る操作が、サービスの既定で「手動」になる）。

use deck_api::{ApprovalMode, DeviceList, DotWriteKind, ProjectId, SetDotApprovalRequest};
use leptos::prelude::*;

use crate::sync::Shared;
use crate::view::load::load;
use crate::view::minute;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{change_fn, follow, memo, spawn_local};
use crate::{browser, client};

/// 「使っていいよ」が ON の間に、手動にしていても承認を待たずに行う操作（`dot_writes.rs` が承認を飛ばす）。
const GO_AHEAD_SKIPS: DotWriteKind = DotWriteKind::StartSession;

/// 判断待ちなしで行う操作の名前。`manual` は種類ごとに「手動」か。「使っていいよ」が ON なら、
/// 手動の「作業を始める」も含める（#374）。
fn unguarded_kinds(manual: impl Fn(DotWriteKind) -> bool, go_ahead: bool) -> Vec<&'static str> {
    DotWriteKind::ALL
        .into_iter()
        .filter(|kind| !manual(*kind) || (go_ahead && *kind == GO_AHEAD_SKIPS))
        .map(DotWriteKind::label)
        .collect()
}

#[component]
pub fn DotApprovalPanel(shared: Shared, project: ProjectId) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let saved = RwSignal::new(false);
    // 携帯の「使っていいよ」。ON の間は「作業を始める」の手動が効かないので、そのことを出す（#374）。
    // 印は出来事の一覧に載らないので、判断待ちが開いたり閉じたりしたとき（bot の「使っていいよ」の頼みに
    // 答えたときなど）と、画面が前に戻ったとき（携帯で印を変えて戻ったときなど）に取り直す。
    let asks = memo(move |_| {
        shared.snapshot.with(|s| {
            s.iter()
                .flat_map(|s| s.attention.iter().map(|a| a.id.clone()))
                .collect::<Vec<_>>()
        })
    });
    let returned = RwSignal::new(0_u32);
    let shown = window_event_listener(leptos::ev::visibilitychange, move |_| {
        if browser::is_visible() {
            returned.update(|n| *n = n.wrapping_add(1));
        }
    });
    on_cleanup(move || shown.remove());
    let devices = load(move || {
        follow(asks);
        returned.track();
        client::fetch_devices()
    });
    // 開いたままの間に、7日たって切れることもある（#865）。
    let minute = minute::current(shared.clock_skew);
    let go_ahead = memo(move |_| {
        let now = minute.get();
        devices.data.with(|list| {
            list.as_ref()
                .is_some_and(|l| DeviceList::pick_go_ahead(&l.devices, now))
        })
    });
    // チェックのない操作は、bot が判断待ちなしで行う。未チェックが最も強い権限なので、今それが何かを
    // 文で出す（#361）。
    let start_manual = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref().is_some_and(|s| {
                    s.dot_approvals.iter().any(|a| {
                        a.project == project && a.mode(GO_AHEAD_SKIPS) == ApprovalMode::Manual
                    })
                })
            })
        }
    });
    let unguarded = memo({
        let project = project.clone();
        move |_| {
            let on = go_ahead.get();
            shared.snapshot.with(|s| {
                let approvals = s
                    .as_ref()
                    .and_then(|s| s.dot_approvals.iter().find(|a| a.project == project));
                unguarded_kinds(
                    |kind| approvals.is_some_and(|a| a.mode(kind) == ApprovalMode::Manual),
                    on,
                )
            })
        }
    });
    view! {
        <details class="fold" open=true>
            <summary>"bot の書き込みの承認"</summary>
            <p class="weak">"チェックした操作は、bot が頼んでも判断待ちで許可するまで行わない。チェックのない操作は、bot が判断待ちなしで行う。"</p>
            {move || unguarded.with(|kinds| {
                if kinds.is_empty() {
                    view! { <p class="hint">"いまは 4 つとも、判断待ちで許可してから行います。"</p> }.into_any()
                } else {
                    view! {
                        <p class="notice notice-amber" role="note">
                            {format!("いま bot が判断待ちなしでできること：{}", kinds.join("・"))}
                        </p>
                    }
                    .into_any()
                }
            })}
            {move || (go_ahead.get() && start_manual.get()).then(|| view! {
                <p class="notice notice-amber" role="note" data-ui="go-ahead-overrides">
                    "「使っていいよ」が ON の間は、「作業を始める」にチェックがあっても、bot は採用した（Todo に上げた）Track の Issue の作業を判断待ちなしで始めます。承認を待たせたいときは、上のメニューの「開発に使う端末」で携帯の印を OFF にしてください。"
                </p>
            })}
            {DotWriteKind::ALL
                .into_iter()
                .map(|kind| {
                    view! { <KindCheck shared=shared project=project.clone() kind=kind error=error saved=saved /> }
                })
                .collect_view()}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}

#[component]
fn KindCheck(
    shared: Shared,
    project: ProjectId,
    kind: DotWriteKind,
    error: RwSignal<Option<String>>,
    /// 保存できたら立てる。選ぶたびに保存するので、手応えを文字で返す（#360）。
    saved: RwSignal<bool>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    // 表示はサービスの出来事で変わる。押した時点では変えない。
    let manual = memo({
        let project = project.clone();
        move |_| {
            shared.snapshot.with(|s| {
                s.as_ref().is_some_and(|s| {
                    s.dot_approvals
                        .iter()
                        .any(|a| a.project == project && a.mode(kind) == ApprovalMode::Manual)
                })
            })
        }
    });
    let toggle = move |ev: leptos::ev::Event| {
        let checked = event_target_checked(&ev);
        let input = ev.target();
        let request = SetDotApprovalRequest {
            project: project.clone(),
            kind,
            mode: if checked {
                ApprovalMode::Manual
            } else {
                ApprovalMode::Auto
            },
            idempotency_key: client::new_key(),
        };
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            let result = client::set_dot_approval(&request).await;
            saved.try_set(result.is_ok());
            if let Err(failure) = result {
                error.try_set(Some(failure.to_string()));
                // 変わらなかったので、チェックをサービスの値に戻す。
                if let (Some(input), Some(manual)) = (input, manual.try_get_untracked()) {
                    let _ = js_sys::Reflect::set(&input, &"checked".into(), &manual.into());
                }
            }
            busy.try_set(false);
        });
    };
    view! {
        <label class="check">
            <input
                type="checkbox"
                prop:checked=move || manual.get()
                disabled=move || busy.get()
                on:change=change_fn(toggle)
            />
            {kind.label()}
        </label>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_ahead_counts_a_manual_start_as_unguarded() {
        let all_manual = |_: DotWriteKind| true;
        assert!(unguarded_kinds(all_manual, false).is_empty());
        assert_eq!(
            unguarded_kinds(all_manual, true),
            [DotWriteKind::StartSession.label()]
        );
        let none_manual = |_: DotWriteKind| false;
        assert_eq!(
            unguarded_kinds(none_manual, true).len(),
            DotWriteKind::ALL.len()
        );
    }
}
