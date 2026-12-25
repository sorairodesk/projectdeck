//! 似た判断待ちへ同じ答えを送る（#270 の残り）。判断待ちの画面で切り替えを入れたものだけを覚えておき、
//! その1件の答えが届いたら（[`answered`]）、組のほかへも今の答えの道で1件ずつ送る。
//!
//! 答えは1タップの持ち・文章・権限の確認と道が分かれるが、届いたときはどれも答え終えた知らせを通るので、
//! そこから呼んでもらう。送る相手と答えの直し方は [`crate::attention_merge`] が決める。送れなかったものは
//! 開いたまま残し、何件送れて何件送れなかったかを判断待ちの画面に出す（[`ForwardReportView`]）。
//! まとめて送り終えたら、組・答え・外したものを1件の記録としてサービスに残す。

use std::cell::RefCell;

use deck_api::attention_groups::RecordGroupAnswerRequest;
use deck_api::{AnswerRequest, AttentionId, AttentionItem};
use leptos::prelude::*;

use crate::attention_merge::{self, Forwards};
use crate::view::small::{click_fn, spawn_local};
use crate::view::time::now;
use crate::{answer, client};

/// 送れなかった問いを知らせに出す長さの上限（文字）。
const ASK_CHARS: usize = 40;
/// 「似た N 件にも同じ答えを送る」の切り替え。`data-ui-key` が答える判断待ち。
const SWITCH: &str = r#"[data-ui="merge-forward"]"#;
/// 画面を覆う枠。
const COVER: &str = r#"[role="dialog"][aria-modal="true"]"#;

thread_local! {
    /// 切り替えと、答えが届いたら同じ答えを送る組。
    static FORWARDS: RefCell<Forwards> = RefCell::default();
    /// 答え始めたか、答えをやめるたびに増やす。切り替えの札は、これを読んで件数を数え直す。
    static CHANGED: ArcRwSignal<u32> = ArcRwSignal::new(0);
    /// 最後にまとめて送った結果。
    static REPORT: ArcRwSignal<Option<ForwardReport>> = ArcRwSignal::new(None);
}

/// まとめて送った結果。
#[derive(Clone, PartialEq)]
struct ForwardReport {
    /// 届いた数。
    sent: usize,
    /// 送ったが届かなかったもの（問いと理由）。開いたまま残る。
    failed: Vec<(String, String)>,
    /// 答えの種類のために送らなかったもの（問いと理由）。
    skipped: Vec<(String, &'static str)>,
}

fn report() -> ArcRwSignal<Option<ForwardReport>> {
    REPORT.with(Clone::clone)
}

/// 切り替えと送り先の覚えを読み書きする。
pub(super) fn with<R>(f: impl FnOnce(&mut Forwards) -> R) -> R {
    FORWARDS.with(|forwards| f(&mut forwards.borrow_mut()))
}

/// `id` の切り替えが、いまの画面にあるか。
fn placed(id: &AttentionId) -> bool {
    document()
        .query_selector(SWITCH)
        .ok()
        .flatten()
        .and_then(|switch| switch.get_attribute("data-ui-key"))
        .as_ref()
        == Some(&id.0)
}

/// `id` の答えが届いたら送る相手の、`shown` の中での数（[`Forwards::going`]）。変わると描き直す。
pub(super) fn going(id: &AttentionId, shown: &[AttentionItem]) -> Option<usize> {
    CHANGED.with(ArcRwSignal::track);
    with(|f| f.going(id, shown))
}

fn count_again() {
    CHANGED.with(|changed| changed.update(|n| *n = n.wrapping_add(1)));
}

/// 画面を覆う枠（コマンドパレットなど）が出ているか。後ろの切り替えは見えない。
fn covered() -> bool {
    document()
        .query_selector(COVER)
        .ok()
        .flatten()
        .is_some_and(|cover| cover.get_bounding_client_rect().height() > 0.0)
}

/// `id` に答え始めた。どの道の答えも、送れなかった答えの送り直しも、送る前にここを通る。`again` は、送るのを
/// 待っている間の押し直し。つながるのを待って自動で送り直すものは通らず、答えたときの送り先のままにする。
pub(crate) fn answer_started(id: &AttentionId, again: bool) {
    let seen = placed(id) && !covered();
    with(|f| f.answer(id, seen, again));
    count_again();
}

/// 持っていた `id` の答えを取り消したか、送れなかった。
pub(crate) fn answer_stopped(id: &AttentionId) {
    let placed = placed(id);
    with(|f| f.stop(id, placed));
    count_again();
}

/// 判断待ちに答えが届いた（サービスが返した閉じた判断待ち）。切り替えを入れていれば、組のほかへも送る。
pub(crate) fn answered(item: &AttentionItem) {
    let Some(plan) = with(|f| f.take(&item.id)) else {
        return;
    };
    let Some(given) = item.answer.clone() else {
        return;
    };
    let item = item.clone();
    spawn_local(async move {
        let mut done = ForwardReport {
            sent: 0,
            failed: Vec::new(),
            skipped: Vec::new(),
        };
        let mut record = RecordGroupAnswerRequest {
            idempotency_key: client::new_key(),
            first: item.id.clone(),
            sent: Vec::new(),
            failed: Vec::new(),
            skipped: plan.skipped,
            excluded: plan.excluded,
        };
        // 一度に投げず、1件ずつ送る（サービスの答えの道は判断待ちごとに独り立ちしている）。
        for target in plan.targets {
            let ago = format!("・{}", crate::cards::ago(target.created_at, now()));
            let ask = answer::row_label(&target, &ago, ASK_CHARS);
            let forwarded = attention_merge::forwarded(&item, &given, &target).and_then(|answer| {
                target
                    .approval_ref(&answer)
                    .map(|approval| (answer, approval))
            });
            match forwarded {
                Err(reason) => {
                    record.skipped.push(target.id);
                    done.skipped.push((ask, reason));
                }
                Ok((answer, approval)) => {
                    let request = AnswerRequest {
                        answer,
                        idempotency_key: client::new_key(),
                        approval,
                    };
                    match client::answer_attention(&target.id, &request).await {
                        Ok(_) => {
                            record.sent.push(target.id);
                            done.sent += 1;
                        }
                        Err(failure) => {
                            record.failed.push(target.id);
                            let why = match answer::asks_fresh_answer(&failure) {
                                true => answer::FRESH_ANSWER_TEXT.to_owned(),
                                false => failure.to_string(),
                            };
                            done.failed.push((ask, why));
                        }
                    }
                }
            }
        }
        report().try_set(Some(done));
        // 1件ずつの答えはもう届いているので、記録を残せなくても画面には出さない。1度だけ送り直す
        // （同じ鍵なので、2件にはならない）。
        if !record.sent.is_empty() && client::record_group_answer(&record).await.is_err() {
            let _ = client::record_group_answer(&record).await;
        }
    });
}

/// まとめて送った結果の知らせ。「閉じる」で消す。
#[component]
pub(super) fn ForwardReportView() -> impl IntoView {
    let report = report();
    move || {
        let done = report.get()?;
        let total = done.sent + done.failed.len();
        let head = if done.failed.is_empty() {
            format!("似た {total} 件にも同じ答えを送りました。")
        } else {
            format!(
                "似た {total} 件のうち {} 件に同じ答えを送りました。{} 件は送れず、開いたままです。",
                done.sent,
                done.failed.len()
            )
        };
        let class = if done.failed.is_empty() {
            "notice merge-report"
        } else {
            "notice notice-amber merge-report"
        };
        let lines = done
            .failed
            .iter()
            .map(|(ask, why)| format!("送れなかった：{ask}（{why}）"))
            .chain(
                done.skipped
                    .iter()
                    .map(|(ask, why)| format!("送らなかった：{ask}（{why}）")),
            )
            .map(|line| view! { <li>{line}</li> })
            .collect_view();
        let report = report.clone();
        Some(view! {
            <div class=class role="status" data-ui="merge-report">
                <p>{head}</p>
                <ul class="merge-report-lines">{lines}</ul>
                <button type="button" class="button" on:click=click_fn(move |_| report.set(None))>"閉じる"</button>
            </div>
        })
    }
}

/// 直近に閉じた似た問いへの答え。食い違いに気づけるよう、答える前に見せる（送るのは止めない）。
#[component]
pub(super) fn EarlierAnswers(
    item: AttentionItem,
    resolved: RwSignal<Vec<AttentionItem>>,
) -> impl IntoView {
    move || {
        let found = resolved.with(|r| attention_merge::earlier_answers(&item, r, now()));
        (!found.is_empty()).then(|| {
            let lines = found
                .into_iter()
                .map(|earlier| {
                    let text = format!(
                        "似た問い（{}）には「{}」と答えています。",
                        earlier.title, earlier.answer
                    );
                    view! { <li>{text}</li> }
                })
                .collect_view();
            view! {
                <div class="notice notice-amber merge-earlier" role="note" data-ui="merge-earlier">
                    <ul class="merge-report-lines">{lines}</ul>
                    <p>"同じでよければそのまま答え、違う答えにするなら選び直してください。"</p>
                </div>
            }
        })
    }
}
