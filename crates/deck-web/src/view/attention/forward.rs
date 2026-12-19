//! 似た判断待ちへ同じ答えを送る（#270 の残り）。判断待ちの画面で切り替えを入れたものだけを覚えておき、
//! その1件の答えが届いたら（[`answered`]）、組のほかへも今の答えの道で1件ずつ送る。
//!
//! 答えは1タップの持ち・文章・権限の確認と道が分かれるが、届いたときはどれも答え終えた知らせを通るので、
//! そこから呼んでもらう。送る相手と答えの直し方は [`crate::attention_merge`] が決める。送れなかったものは
//! 開いたまま残し、何件送れて何件送れなかったかを判断待ちの画面に出す（[`ForwardReportView`]）。
//! 覚えておくのは端末の中だけで、サービスには合流の記録を持たない。

use std::cell::RefCell;
use std::collections::HashMap;

use deck_api::{AnswerRequest, AttentionId, AttentionItem};
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::attention_merge;
use crate::view::time::now;
use crate::{answer, client};

/// 送れなかった問いを知らせに出す長さの上限（文字）。
const ASK_CHARS: usize = 40;

thread_local! {
    /// 切り替えを入れた判断待ちと、答えが届いたら同じ答えを送る相手。
    static FORWARDS: RefCell<HashMap<AttentionId, Vec<AttentionItem>>> = RefCell::new(HashMap::new());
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

/// `id` の答えが届いたら、`targets` にも同じ答えを送る。空なら覚えていたものを忘れる。
pub(super) fn set_targets(id: &AttentionId, targets: Vec<AttentionItem>) {
    FORWARDS.with(|f| {
        let mut f = f.borrow_mut();
        if targets.is_empty() {
            f.remove(id);
        } else {
            f.insert(id.clone(), targets);
        }
    });
}

/// `id` に切り替えが入っているか。
pub(super) fn is_on(id: &AttentionId) -> bool {
    FORWARDS.with(|f| f.borrow().contains_key(id))
}

/// 判断待ちに答えが届いた（サービスが返した閉じた判断待ち）。切り替えを入れていれば、組のほかへも送る。
pub(crate) fn answered(item: &AttentionItem) {
    let Some(targets) = FORWARDS.with(|f| f.borrow_mut().remove(&item.id)) else {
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
        // 一度に投げず、1件ずつ送る（サービスの答えの道は判断待ちごとに独り立ちしている）。
        for target in targets {
            let ago = format!("・{}", crate::cards::ago(target.created_at, now()));
            let ask = answer::row_label(&target, &ago, ASK_CHARS);
            match attention_merge::forwarded(&item, &given, &target) {
                Err(reason) => done.skipped.push((ask, reason)),
                Ok(answer) => {
                    let request = AnswerRequest {
                        answer,
                        idempotency_key: client::new_key(),
                    };
                    match client::answer_attention(&target.id, &request).await {
                        Ok(_) => done.sent += 1,
                        Err(failure) => done.failed.push((ask, failure.to_string())),
                    }
                }
            }
        }
        report().try_set(Some(done));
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
                <button type="button" class="button" on:click=move |_| report.set(None)>"閉じる"</button>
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
        // 閉じた判断待ちの問い・答えは、対象外と分かっているもの（権限の確認）だけ出す。ほかは正式対象かどうかが
        // 分からず、ライブの問いと答えを出さないため、前の答えの知らせの対象にしない。
        let found = resolved.with(|r| {
            let known: Vec<AttentionItem> = r
                .iter()
                .filter(|r| answer::shows_live_question(r))
                .cloned()
                .collect();
            attention_merge::earlier_answers(&item, &known, now())
        });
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
