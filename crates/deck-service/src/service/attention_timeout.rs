//! 判断待ちの期限と、前提が変わった判断待ちの失効。
//!
//! # 期限
//!
//! 判断待ちは開くときに、答えの期限（`deadline`）と、期限までに答えがなかったときにすること
//! （`on_timeout`）を必ず決めて入れる。エージェントが指定しなければ、開く道ごとの既定を入れる：
//!
//! | 判断待ち | 期限 | 既定 |
//! |---|---|---|
//! | 作業セッションの権限の確認（CLI の `can_use_tool`、deck-agent が開く） | 10分（[`PERMISSION_WAIT_SECS`]） | `cancel`（断る） |
//! | dot の書き込みの承認（`dot_writes.rs`） | なし | `hold` |
//! | `ask_user`（dot・クラウドのエージェント） | 24時間（[`ASK_DEADLINE_SECS`]） | `hold` |
//! | `request_go_ahead` | 24時間 | `hold` |
//!
//! 既定はどれも、利用者の代わりに何かを決めない側に寄せる。権限の確認は期限で許可しない。作業セッションの
//! 権限の確認は、何時間も CLI を止めないように前から10分で断っていたので、入っている期限と既定に
//! かかわらず、開いてから10分（それより早い期限があればその期限）でいつも断る（[`due`]）。
//! `proceed`（推す選択肢で進める）は、エージェントが `ask_user` で明示し、戻せる
//! （`reversibility`）と、main・費用・権限・公開にかかわらない（`high_impact: false`）の両方を付けたときだけ
//! 使う（#829）。前の版で開いた、印のない `proceed` は
//! 進めずに待つ。戻せる期限（`reversal.until`）が、利用者が次に見る時刻の3時間後（[`UNDO_MARGIN_SECS`]）までに
//! 切れるものも進めない（#844）。`ask_user` を開くときは答えの期限から数えて断り、期限で進める直前には、今の
//! 時刻と夜の終わりも合わせて見る。
//!
//! 定期整理（[`Service::expire_attention`]）が期限を過ぎた判断待ちに `on_timeout` を当てる。
//!
//! - `hold`：何もしない。開いたまま期限切れ（`AttentionItem::is_overdue`）になる。期限切れは API の
//!   `deadline`（クラウドの `get_answers` は `overdue` も）で分かる。画面（deck-web）はまだ出さない。
//! - `proceed`：推す選択肢を、利用者の答えと同じ道（[`Service::answer_attention_locked`]）で答える。
//!   頼んだ dot には「期限までに答えがなかったので既定の案で進める」と届き、出来事も同じく出る。
//! - `cancel`：権限の確認なら断る（CLI に deny を返す）。ほかは答えずに閉じ、頼んだエージェントに
//!   その手順をやめるよう伝える。
//!
//! 外した企画の話（#419）は、権限の確認のほかは、期限が過ぎても答えも閉じもせずに待つ。
//!
//! どちらも閉じた記録に `resolution: expired` を残す。利用者の答えとは `runtime` のロックで順に処理し、
//! 先に閉じたほうが勝つ（後から来たほうは「もう閉じている」）。再送の鍵は判断待ちごとに1つなので、
//! 何度整理しても二重には答えない。
//!
//! # 期限の前の知らせ（#268）
//!
//! 期限の近い判断待ちは、期限の [`REMIND_BEFORE_SECS`]（2時間）前に、携帯の通知（ntfy）で1回だけ
//! 知らせる（[`Service::remind_deadlines`]、1分ごと）。
//!
//! - 開いてから期限まで [`REMIND_MIN_WINDOW_SECS`]（6時間）以上あった判断待ちだけ。短い期限の問いは、
//!   開いたときの知らせで足りるため。ただし戻せない判断（[`AttentionItem::cannot_undo`]）は短くても
//!   知らせる（#268④）。そのときは期限までの半分を過ぎてから（2時間前より早くはしない）送る。
//! - 権限の確認は対象外（10分で断るので、開いたときの知らせで足りる）。dot の書き込みの承認と main を
//!   進める判断待ちは期限で閉じないので、これも対象外。リスクの段階の設定で Deck が答えたものと、判断の
//!   答え合わせ（#216。答えなくても困らない）も除く。
//! - 2時間前を過ぎてから気づいたとき（サービスが止まっていたなど）も、期限の前なら送る。期限を
//!   過ぎたものには送らない。
//! - おやすみモードの夜は送らない（朝のまとめに回る）。夜のあとも期限の前なら、そのとき送る。
//! - 送った判断待ちは dot の記憶のフォルダの `attention_reminders.json` に残し、版の切り替えのあとも
//!   2回は送らない。送れなかったときは次の回にもう一度試し、[`REMIND_TRIES`] 回で諦める。
//! - 通知を切っている間は送らず、印も付けない。
//!
//! # 戻せる期限の前の知らせ（#268④）
//!
//! 期限つきで戻せる（`windowed`）判断に答えて通したあと、戻せる期限（`reversal.until`）の
//! [`ROLLBACK_REMIND_BEFORE_SECS`]（1時間）前に、携帯の通知で1回だけ「戻せるのはあと1時間」と知らせる。
//! 期限の前の知らせと同じく1分ごとに見る。
//!
//! - 対象は閉じた新しい判断待ち（[`super::MAX_PAGE`] 件）のうち、答えて閉じたもの。取り下げたもの・
//!   権限の確認は除く。期限で推す案に進めたもの（`resolution: expired`）も、通したので知らせる。
//! - 1時間前を過ぎてから気づいたときも、戻せる期限の前なら送る。過ぎたら送らない。
//! - おやすみモードの夜は送らない。夜のあとも戻せる期限の前なら、そのとき送る。
//! - 覚えは同じ `attention_reminders.json`（`rollback`）に、戻せる期限と一緒に残し、期限を過ぎたら消す。
//!   送れなかったら [`REMIND_TRIES`] 回まで試す。間隔は定数（設定にはしていない）。
//!
//! # 答えのない判断の知らせ直し（#237①）
//!
//! リスクの高い判断待ちに答えがないまま、通知の設定の間隔（`renotify_after_minutes`、既定4時間）たったら、
//! 携帯の通知（ntfy）で
//! 優先度を上げて知らせ直す（1回目は優先度4、2回目からは5）。期限の前の知らせと同じく
//! [`Service::remind_deadlines`] の中で1分ごとに見る。
//!
//! - 対象は、リスクの段階が `irreversible` か、戻し方（`reversal`）が `irreversible` の、開いている判断待ち。
//!   権限の確認（10分で断る）、リスクの段階の設定で Deck が答えたもの、判断の答え合わせ（#216）は除く。
//!   期限の有無や `hold` で期限を過ぎているかは問わない（答えがないことが問題なので）。
//! - 知らせ直しは通知の設定の回数（`renotify_max`、既定2回。0 なら知らせ直さない）まで。2回目は1回目を
//!   送ってから同じ間隔のあと。答えたら止める。間隔と回数は [`crate::Notifications::renotify_policy`] で
//!   送る回ごとに読む。
//! - おやすみモードの夜は、やり直せないもの（戻し方が `irreversible`、戻し方がなくリスクが `irreversible`）
//!   だけ知らせ直す。期限までなら戻せるものなどは、夜のあとに送る。
//! - 覚えは期限の前の知らせと同じ `attention_reminders.json`（`escalated`）に残す。前の版も読める
//!   （知らせ直しがないときは前の版と同じ形で書く）。送れなかったら次の回にもう一度試し、
//!   [`REMIND_TRIES`] 回でその回を諦める（回数には数える）。
//! - 知らせ直した回（送れたか、諦めたか）は同じファイルの `log` に残し、`GET /v2/renotify-log` で
//!   新しい順に読める（[`Service::renotify_log`]）。判断待ちが閉じても消さず、[`RENOTIFY_LOG_KEPT`] 件を
//!   超えたら古いものから消す。履歴を見せる画面はまだない。
//! - 通知を切っている間は送らず、印も付けない。
//!
//! # 失効
//!
//! エージェントは問いに前提の印（`premise`、コミットの SHA や書類の版など）を付けられる。印は
//! `key=value`（例 `pr/123=abc123`）の形にすると、key ごとに失効させられる。前提が変わった問いは、
//! エージェントが明示したときだけ失効させる（`dismissed` と `resolution: superseded`）：
//!
//! - `ask_user` の `replaces`：その問いを失効させて出し直す。
//! - dot の `supersede_asks`：渡した `attention` の ID の問いと、`premise`（`key=value`）を渡したときは、
//!   同じ key で value が違う開いた問いを失効させる。印のない問いと、key が違う問い・`key=value` の形で
//!   ない印の問いは、前提では失効させない。
//!
//! 同じ問いを違う前提で出したときは、別の問いとして新しく開く（前の問いは残す。別の PR に同じ文で
//! 聞くこともあるため）。同じ問い・同じ前提を、違う期限か `on_timeout` で出し直したときは、前の問いを
//! 失効させて新しい設定で出し直す（[`same_timeout`]）。どの道でも、失効させた問いの ID は応答で返す。
//!
//! 作業セッションが終わったときの権限の確認は、前から deck-agent が閉じる。dot とクラウドの質問は
//! セッションではなく dot と Track に返すので（dot の会話は引き継ぎで替わる）、セッションの終わりでは
//! 失効させない。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_agent::{AgentRuntime, PermissionDecision};
use deck_api::*;
use deck_store::ClosureCause;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::approvals::is_versioned;
use super::{Inner, Service, calibration, invalid, is_dot_write, lock, merge_queue};

/// `ask_user` で期限を指定しないときの期限（秒）。
pub(super) const ASK_DEADLINE_SECS: i64 = 24 * 60 * 60;
/// `deadline_minutes` の範囲（1分から30日）。
const DEADLINE_MINUTES_MIN: u32 = 1;
const DEADLINE_MINUTES_MAX: u32 = 30 * 24 * 60;
/// 前提の印の長さの上限。
const PREMISE_MAX_CHARS: usize = 200;
/// 期限で答えるときの再送の鍵の頭。判断待ちごとに1つ。
const EXPIRE_KEY_PREFIX: &str = "deck-expire:";

/// 期限を過ぎた作業セッションの権限の確認に、Deck が返す断りの文。
pub(crate) const PERMISSION_TIMEOUT_MESSAGE: &str = "Deck: 10分たっても利用者の答えがなかったので、\
この操作は許可しませんでした。止まらずに、作業フォルダの中でできる別のやり方で進めてください。\
どうしてもこの操作が要るなら、何をなぜ実行したいかを最後の返答に書いて、ターンを終えてください。";

/// `cancel` で閉じた判断待ちの取り下げの理由（頼んだエージェントが読む）。
pub(super) const TIMEOUT_CANCEL_REASON: &str = "期限までに利用者の答えがなかったので、Deck が取り下げました。この判断が要る手順はやめてください。";

/// 前提が変わって失効させた判断待ちの取り下げの理由。
pub(crate) const SUPERSEDED_REASON: &str = "前提が変わったので失効させました。";

/// 期限の何秒前に知らせるか（2時間）。
pub(super) const REMIND_BEFORE_SECS: i64 = 2 * 60 * 60;
/// 期限の前に知らせるのは、開いてから期限までこの秒数（6時間）以上あった判断待ちだけ。
pub(super) const REMIND_MIN_WINDOW_SECS: i64 = 6 * 60 * 60;
/// 期限の前の知らせを送れなかったときに試す回数。
const REMIND_TRIES: u32 = 3;
/// 期限つきで戻せる判断を通したあと、戻せる期限の何秒前に知らせるか（1時間、#268④）。
pub(super) const ROLLBACK_REMIND_BEFORE_SECS: i64 = 60 * 60;

/// Deck が利用者の代わりに決めてよいのは、利用者が次に見る時刻から、この秒数（3時間）より先まで戻せるもの
/// だけ（#844）。
pub(super) const UNDO_MARGIN_SECS: i64 = 3 * 60 * 60;

/// 利用者が `sees_at` に気づいてからでも、余裕（[`UNDO_MARGIN_SECS`]）をもって戻せるか。夜の答え
/// （`cloud/answer_line.rs`）・答えの期限・`ask_user` を開くときの3か所が使う。すぐ戻せるものは、いつでも
/// 戻せる。戻せる期限のない `windowed` は戻せないとする。
pub(super) fn undoable_after(plan: &ReversalPlan, sees_at: Timestamp) -> bool {
    !plan.is_irreversible()
        && after(sees_at, UNDO_MARGIN_SECS).is_some_and(|at| plan.gaps(at).is_empty())
}

/// `ask_user` の期限と前提の引数の説明。dot とクラウドの MCP のツールの説明に足す。
pub(crate) fn ask_timeout_properties() -> Map<String, Value> {
    let properties = json!({
        "deadline_minutes": { "type": "integer", "minimum": DEADLINE_MINUTES_MIN, "maximum": DEADLINE_MINUTES_MAX, "description": "答えの期限（今から何分後か、1〜43200）。省くと 1440（24時間）" },
        "on_timeout": { "type": "string", "enum": ["hold", "proceed", "cancel"], "description": "期限までに答えがなかったときにすること。hold は待ち続ける（期限切れの印だけ付く）、proceed は recommended の選択肢で答えたことにして進める（options と recommended を渡し、reversibility（instant か windowed。reversible: true でもよい）と high_impact: false を付けたときだけ使える。戻せない判断と、答えの期限から3時間以内に戻せなくなる判断には使えない）、cancel は取り下げて、その判断が要る手順をやめるよう伝える。省くと hold" },
        "premise": { "type": "string", "description": "問いの前提の印（200 文字まで）。key=value の形（例 pr/123=abc123、doc/plan.md=v3）にすると、dot は supersede_asks で同じ key の古い value の問いをまとめて失効させられる。同じ問いでも premise が違えば別の問いとして開く（前の問いは自動では失効しない）" },
        "replaces": { "type": "string", "description": "前提が変わって出し直すときの、前の問いの attention の ID（自分が出した ask_user の問いだけ）。前の問いが開いていれば失効させ、応答の superseded に返す" },
        "reversible": { "type": "boolean", "description": "どの選択肢を選んでも、あとで元に戻せるか（Git の revert、Track を元の列に戻す、などで）。true にして high_impact: false も付けると、利用者が寝ている間（おやすみモード）は Deck が recommended の選択肢で答えて進める。外の人に届く、お金、本番、データの削除、採用（Idea から先へ動かす）に関わる問いは true にしない。迷うなら省く（省くと、夜は朝まで待つ）" },
    });
    match properties {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `now` から `secs` 秒後。表せなければ期限なし。
pub(super) fn after(now: Timestamp, secs: i64) -> Option<Timestamp> {
    Timestamp::from_unix_secs(now.unix_secs().saturating_add(secs))
}

/// エージェントが指定した期限と既定を確かめ、省いたところに既定を入れる。`proceed` は推す選択肢のある
/// 選択肢の問いにだけ認める。
pub(super) fn ask_timeout(
    deadline_minutes: Option<u32>,
    on_timeout: Option<TimeoutDefault>,
    kind: AttentionKind,
    recommended: Option<u32>,
    now: Timestamp,
) -> Result<(Option<Timestamp>, TimeoutDefault), ApiError> {
    if deadline_minutes.is_some_and(|m| !(DEADLINE_MINUTES_MIN..=DEADLINE_MINUTES_MAX).contains(&m))
    {
        return Err(invalid(format!(
            "deadline_minutes は {DEADLINE_MINUTES_MIN}〜{DEADLINE_MINUTES_MAX} にする"
        )));
    }
    let on_timeout = on_timeout.unwrap_or_default();
    if on_timeout == TimeoutDefault::Proceed
        && (kind != AttentionKind::Decision || recommended.is_none())
    {
        return Err(invalid(
            "on_timeout: proceed は options と recommended を渡す問いにだけ使える",
        ));
    }
    let secs = deadline_minutes.map_or(ASK_DEADLINE_SECS, |m| i64::from(m) * 60);
    Ok((after(now, secs), on_timeout))
}

/// 前提の印を確かめる。前後の空白は除く。
pub(super) fn parse_premise(premise: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(premise) = premise else {
        return Ok(None);
    };
    let premise = premise.trim().to_string();
    if premise.is_empty()
        || premise.chars().count() > PREMISE_MAX_CHARS
        || premise.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "premise は 1〜{PREMISE_MAX_CHARS} 文字の1行にする"
        )));
    }
    Ok(Some(premise))
}

/// 前提の印を `key=value` に分ける。`=` がないか、key か value が空なら `None`（key ごとの失効の
/// 対象にしない）。
pub(super) fn premise_key_value(premise: &str) -> Option<(&str, &str)> {
    let (key, value) = premise.split_once('=')?;
    let (key, value) = (key.trim(), value.trim());
    (!key.is_empty() && !value.is_empty()).then_some((key, value))
}

/// 開いている同じ問い（`old`）が、出し直しの期限と `on_timeout` と同じ設定か。期限は、開いた時刻から
/// 期限までの長さで比べる（`deadline_minutes` が同じなら、出し直した時刻が違っても同じ）。違えば、前の
/// 問いのままにすると頼んだものと違う時刻・既定で閉じる（`hold` で出し直したのに前の `proceed` で進む
/// など）ので、呼ぶ側は前の問いを失効させて出し直す。
pub(super) fn same_timeout(
    old: &AttentionItem,
    deadline: Option<Timestamp>,
    on_timeout: TimeoutDefault,
    now: Timestamp,
) -> bool {
    let window = |deadline: Option<Timestamp>, from: Timestamp| {
        deadline.map(|d| d.unix_secs().saturating_sub(from.unix_secs()))
    };
    old.on_timeout == on_timeout && window(old.deadline, old.created_at) == window(deadline, now)
}

/// 前提が変わった判断待ちを失効させる出来事。
pub(super) fn superseded(id: &AttentionId, now: Timestamp) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: id.clone(),
        status: AttentionStatus::Dismissed,
        answer: Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some(SUPERSEDED_REASON.into()),
        })),
        resolved_at: now,
        resolution: Some(AttentionResolution::Superseded),
    })
}

/// 期限と、期限を過ぎたときに実際にすること。期限で閉じない判断待ちは `None`。
///
/// - dot の書き込みの承認は、期限で閉じない（書くかは利用者が決める）。
/// - 前の版が出した main を進めるかの判断待ちも、期限で閉じない。
/// - 作業セッションの権限の確認は、入っている期限と既定にかかわらず、開いてから10分
///   （[`PERMISSION_WAIT_SECS`]）か、それより早い期限で、いつも断る（`cancel`）。期限の欄がない前の版
///   のものも、`hold` が入っているものも同じ。権限の確認で CLI を何時間も止めず、期限で許可もしない。
/// - 保留の確認（#841）は、答えるまで待つ。
fn due(item: &AttentionItem) -> Option<(Timestamp, TimeoutDefault)> {
    if is_dot_write(&item.id) || merge_queue::is_promote(&item.id) || is_held_permission(&item.id) {
        return None;
    }
    if item.kind == AttentionKind::Permission {
        let cap = after(item.created_at, PERMISSION_WAIT_SECS);
        let deadline = match (item.deadline, cap) {
            (Some(deadline), Some(cap)) => Some(deadline.min(cap)),
            (deadline, cap) => deadline.or(cap),
        };
        return Some((deadline?, TimeoutDefault::Cancel));
    }
    Some((item.deadline?, item.timeout_action()))
}

/// 期限の前に知らせる判断待ちなら、知らせ始める時刻と期限。対象はこのモジュールの説明の「期限の前の知らせ」。
fn remind_window(item: &AttentionItem) -> Option<(Timestamp, Timestamp)> {
    if item.status != AttentionStatus::Open
        || item.kind == AttentionKind::Permission
        || item.is_by_policy()
        || is_dot_write(&item.id)
        || merge_queue::is_promote(&item.id)
        // 判断の答え合わせ（#216）は答えなくても困らないので、取り下げの前に知らせない。
        || calibration::is_calibration(&item.id)
        // 整合性の監査（#242 の③）も同じ。
        || super::integrity_watch::is_integrity_ask(&item.id)
    {
        return None;
    }
    let deadline = item.deadline?;
    let window = item.created_at.secs_until(deadline);
    let before = if window >= REMIND_MIN_WINDOW_SECS {
        REMIND_BEFORE_SECS
    } else if item.cannot_undo() && window > 0 {
        // 戻せない判断は短い期限でも知らせる。開いたときの知らせと重ならないよう、期限までの半分を
        // 過ぎてから（2時間前より早くはしない）。
        REMIND_BEFORE_SECS.min(window / 2)
    } else {
        return None;
    };
    Some((after(deadline, -before)?, deadline))
}

/// 通したあと戻せる期限の前に知らせる判断待ちなら、知らせ始める時刻と戻せる期限（#268④）。
/// 期限つきで戻せる（`windowed`）判断に答えて通したもの（取り下げは除く）だけ。
fn rollback_window(item: &AttentionItem) -> Option<(Timestamp, Timestamp)> {
    if item.status != AttentionStatus::Answered
        || item.kind == AttentionKind::Permission
        || matches!(item.answer, Some(AttentionAnswer::Dismiss(_)) | None)
    {
        return None;
    }
    let plan = item.reversal.as_ref()?;
    if plan.reversibility != Reversibility::Windowed {
        return None;
    }
    let until = plan.until?;
    Some((after(until, -ROLLBACK_REMIND_BEFORE_SECS)?, until))
}

/// 答えがないと知らせ直す判断待ちか（リスクが `irreversible` か、戻し方が `irreversible`）。
/// 対象はこのモジュールの説明の「答えのない判断の知らせ直し」。
fn escalates(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Open
        && item.kind != AttentionKind::Permission
        && !item.is_by_policy()
        && !calibration::is_calibration(&item.id)
        && (item.risk == Some(RiskTier::Irreversible) || cannot_undo(item))
}

/// やり直せない判断待ちか（[`AttentionItem::cannot_undo`]）。おやすみモードの夜は、これだけを知らせ直す。
fn cannot_undo(item: &AttentionItem) -> bool {
    item.cannot_undo()
}

/// 進める答え（選択肢を選ぶこと）を断る判断待ちか（#268③）。戻し方のない戻せない判断
/// （[`AttentionItem::lacks_rollback`]）で、Deck 自身が中身を決めて出す承認（bot の書き込み・採用の
/// 承認）でないもの。dot・クラウド・「使っていいよ」の頼み・期限の答え・おやすみモードの答えは、どれも
/// `check_answer` を通るので、同じ決まりになる。
pub(crate) fn refuses_proceeding(item: &AttentionItem) -> bool {
    item.lacks_rollback() && !is_dot_write(&item.id) && !merge_queue::is_promote(&item.id)
}

/// 取り下げた戻し方のない戻せない判断について、エージェントに返す聞き直しの頼み（#268③）。
pub(crate) const ROLLBACK_REASK: &str = "戻し方のない戻せない判断だったので、Deck は選んで進める答えを受け付けず、利用者が取り下げました。\
進めるなら、reversibility と rollback（通したあとの戻し方か、戻せないなら傷を小さくする手）を付けて ask_user で聞き直してください。";

/// 知らせ直した回数と、最後に知らせ直した（または諦めた）時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Escalation {
    count: u32,
    at: Timestamp,
}

/// 期限の前の知らせを送った判断待ち（`attention_reminders.json` の中身）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RemindersFile {
    version: u32,
    /// 送った（または諦めた）判断待ちと、その時刻。閉じたものは次の回に消す。
    #[serde(default)]
    sent: BTreeMap<AttentionId, Timestamp>,
    /// 答えがなくて知らせ直した判断待ち（#237①）。閉じたものは次の回に消す。前の版は読み飛ばす。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    escalated: BTreeMap<AttentionId, Escalation>,
    /// 知らせ直した回の履歴（#237①、`GET /v2/renotify-log`）。判断待ちが閉じても消さず、
    /// [`RENOTIFY_LOG_KEPT`] 件を超えたら古いものから消す。前の版は読み飛ばす。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    log: Vec<EscalationLog>,
    /// 戻せる期限の前に知らせた（または諦めた）判断待ちと、その戻せる期限（#268④）。判断待ちは閉じて
    /// いるので、戻せる期限を過ぎたら消す。前の版は読み飛ばす。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rollback: BTreeMap<AttentionId, Timestamp>,
}

/// 知らせ直した1回の覚え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EscalationLog {
    attention: AttentionId,
    round: u32,
    at: Timestamp,
    /// 送れたか。`false` は [`REMIND_TRIES`] 回送れずにその回を諦めたもの。
    sent: bool,
}

/// 期限の前の知らせの覚え。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct DeadlineReminders {
    path: Option<PathBuf>,
    file: RemindersFile,
    /// 送れなかった回数（メモリだけ）。
    failures: HashMap<AttentionId, u32>,
    /// 知らせ直しを送れなかった回数（メモリだけ。回ごとに数え直す）。
    escalation_failures: HashMap<AttentionId, u32>,
    /// 戻せる期限の前の知らせを送れなかった回数（メモリだけ）。
    rollback_failures: HashMap<AttentionId, u32>,
}

impl DeadlineReminders {
    /// `dir`（dot の記憶を置くフォルダ）の `attention_reminders.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("attention_reminders.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                RemindersFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => RemindersFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                RemindersFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            failures: HashMap::new(),
            escalation_failures: HashMap::new(),
            rollback_failures: HashMap::new(),
        }
    }

    /// `now` に知らせる判断待ちと、期限までの秒数。開いていないものの印は消す。
    fn due(&mut self, open: Vec<AttentionItem>, now: Timestamp) -> Vec<(AttentionItem, i64)> {
        self.forget_closed(&open);
        open.into_iter()
            .filter_map(|item| {
                let (from, deadline) = remind_window(&item)?;
                (from <= now && now < deadline && !self.file.sent.contains_key(&item.id))
                    .then(|| (item, now.secs_until(deadline)))
            })
            .collect()
    }

    /// `now` に戻せる期限の前を知らせる、通した判断待ちと、戻せる期限までの秒数。戻せる期限を過ぎた印は消す。
    fn rollback_due(
        &mut self,
        closed: Vec<AttentionItem>,
        now: Timestamp,
    ) -> Vec<(AttentionItem, i64)> {
        let before = self.file.rollback.len();
        self.file.rollback.retain(|_, until| now < *until);
        self.rollback_failures
            .retain(|id, _| closed.iter().any(|item| &item.id == id));
        if self.file.rollback.len() != before {
            self.save();
        }
        closed
            .into_iter()
            .filter_map(|item| {
                let (from, until) = rollback_window(&item)?;
                (from <= now && now < until && !self.file.rollback.contains_key(&item.id))
                    .then(|| (item, now.secs_until(until)))
            })
            .collect()
    }

    /// 戻せる期限の前の知らせの結果を覚える。送れたか、[`REMIND_TRIES`] 回送れなかったら、もう送らない。
    fn record_rollback(&mut self, id: &AttentionId, until: Timestamp, sent: bool) {
        if !sent {
            let tries = self.rollback_failures.entry(id.clone()).or_default();
            *tries += 1;
            if *tries < REMIND_TRIES {
                return;
            }
        }
        self.rollback_failures.remove(id);
        self.file.rollback.insert(id.clone(), until);
        self.save();
    }

    /// 開いていない判断待ちの印を消す。
    fn forget_closed(&mut self, open: &[AttentionItem]) {
        let is_open = |id: &AttentionId| open.iter().any(|item| &item.id == id);
        let before = (self.file.sent.len(), self.file.escalated.len());
        self.file.sent.retain(|id, _| is_open(id));
        self.file.escalated.retain(|id, _| is_open(id));
        self.failures.retain(|id, _| is_open(id));
        self.escalation_failures.retain(|id, _| is_open(id));
        if (self.file.sent.len(), self.file.escalated.len()) != before {
            self.save();
        }
    }

    /// `now` に知らせ直す判断待ちと、開いてからの秒数と、何回目か。開いていないものの印は消す。
    fn escalations_due(
        &mut self,
        open: Vec<AttentionItem>,
        now: Timestamp,
        policy: crate::RenotifyPolicy,
    ) -> Vec<(AttentionItem, i64, u32)> {
        self.forget_closed(&open);
        let after = i64::try_from(policy.after.as_secs()).unwrap_or(i64::MAX);
        open.into_iter()
            .filter_map(|item| {
                if !escalates(&item) {
                    return None;
                }
                let (count, since) = match self.file.escalated.get(&item.id) {
                    Some(done) => (done.count, done.at),
                    None => (0, item.created_at),
                };
                (count < policy.max && since.secs_until(now) >= after).then(|| {
                    let waited = item.created_at.secs_until(now);
                    (item, waited, count + 1)
                })
            })
            .collect()
    }

    /// 知らせ直しの結果を覚える。送れたか、[`REMIND_TRIES`] 回送れなかったら、その回は済んだことにする
    /// （次の回はそこから設定の間隔のあと）。
    fn record_escalation(&mut self, id: &AttentionId, round: u32, now: Timestamp, sent: bool) {
        if !sent {
            let tries = self.escalation_failures.entry(id.clone()).or_default();
            *tries += 1;
            if *tries < REMIND_TRIES {
                return;
            }
        }
        self.escalation_failures.remove(id);
        self.file.escalated.insert(
            id.clone(),
            Escalation {
                count: round,
                at: now,
            },
        );
        self.file.log.push(EscalationLog {
            attention: id.clone(),
            round,
            at: now,
            sent,
        });
        let kept = usize::try_from(RENOTIFY_LOG_KEPT).unwrap_or(usize::MAX);
        if self.file.log.len() > kept {
            let extra = self.file.log.len() - kept;
            self.file.log.drain(..extra);
        }
        self.save();
    }

    /// 知らせ直した回の履歴。古い順。
    fn log(&self) -> Vec<EscalationLog> {
        self.file.log.clone()
    }

    /// 送った結果を覚える。送れたか、[`REMIND_TRIES`] 回送れなかったら、もう送らない。
    fn record(&mut self, id: &AttentionId, now: Timestamp, sent: bool) {
        if !sent {
            let tries = self.failures.entry(id.clone()).or_default();
            *tries += 1;
            if *tries < REMIND_TRIES {
                return;
            }
        }
        self.failures.remove(id);
        self.file.sent.insert(id.clone(), now);
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = RemindersFile {
            version: 1,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }
}

impl Service {
    /// 期限の近い判断待ちを、期限の2時間前に携帯の通知で1回だけ知らせる（1分ごとに呼ぶ）。
    /// 対象と決まりはモジュールの説明の「期限の前の知らせ」。通知を切っていれば何もしない。
    pub fn remind_deadlines(&self) {
        let Some(notifications) = self.notifications.get() else {
            return;
        };
        if notifications.sender().is_none() {
            return;
        }
        let now = self.clock.now();
        let open = match lock(&self.inner).store.state() {
            Ok(state) => state.open_attention,
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                return;
            }
        };
        let due = lock(&self.deadline_reminders).due(open, now);
        for (item, left_secs) in due {
            // おやすみモードの夜は送らない。夜のあとも期限の前なら、そのとき送る。
            if !self.pushes_now(&item.id) {
                continue;
            }
            // 送る直前の設定で送る（途中で切ったら送らない）。
            let Some(ntfy) = notifications.sender() else {
                return;
            };
            let result = ntfy.send(&ntfy.deadline_message(&item, left_secs));
            if let Err(error) = &result {
                eprintln!("deck-service: 期限の前の知らせを ntfy に送れなかった: {error}");
            }
            let sent = result.is_ok();
            notifications.record(now, false, result);
            lock(&self.deadline_reminders).record(&item.id, now, sent);
        }
        self.escalate_unanswered(notifications, now);
        self.remind_rollback_windows(notifications, now);
    }

    /// 期限つきで戻せる判断を通したあと、戻せる期限の1時間前に携帯の通知で1回だけ知らせる（#268④）。
    /// 対象と決まりはモジュールの説明の「戻せる期限の前の知らせ」。
    fn remind_rollback_windows(&self, notifications: &crate::Notifications, now: Timestamp) {
        let closed = match lock(&self.inner).store.closed_attention(super::MAX_PAGE) {
            Ok(closed) => closed,
            Err(error) => {
                eprintln!("deck-service: 閉じた判断待ちを読めない: {error}");
                return;
            }
        };
        let due = lock(&self.deadline_reminders).rollback_due(closed, now);
        for (item, left_secs) in due {
            if !self.pushes_now(&item.id) {
                continue;
            }
            let Some(ntfy) = notifications.sender() else {
                return;
            };
            let Some((_, until)) = rollback_window(&item) else {
                continue;
            };
            let result = ntfy.send(&ntfy.rollback_message(&item, left_secs));
            if let Err(error) = &result {
                eprintln!("deck-service: 戻せる期限の前の知らせを ntfy に送れなかった: {error}");
            }
            let sent = result.is_ok();
            notifications.record(now, false, result);
            lock(&self.deadline_reminders).record_rollback(&item.id, until, sent);
        }
    }

    /// 答えのないリスクの高い判断待ちを、通知の設定の間隔ごとに設定の回数まで、優先度を上げて
    /// 知らせ直す（#237①）。対象と決まりはモジュールの説明の「答えのない判断の知らせ直し」。
    fn escalate_unanswered(&self, notifications: &crate::Notifications, now: Timestamp) {
        let open = match lock(&self.inner).store.state() {
            Ok(state) => state.open_attention,
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                return;
            }
        };
        let policy = notifications.renotify_policy();
        let due = lock(&self.deadline_reminders).escalations_due(open, now, policy);
        for (item, waited_secs, round) in due {
            // おやすみモードの夜は、やり直せないものだけ知らせ直す。ほかは夜のあとに送る。
            if !self.pushes_now(&item.id) && !cannot_undo(&item) {
                continue;
            }
            let Some(ntfy) = notifications.sender() else {
                return;
            };
            let seen = self.seen_secs_ago(&item.id, now);
            let result = ntfy.send(&ntfy.escalation_message(&item, waited_secs, seen, round));
            if let Err(error) = &result {
                eprintln!(
                    "deck-service: 答えのない判断の知らせ直しを ntfy に送れなかった: {error}"
                );
            }
            let sent = result.is_ok();
            notifications.record(now, false, result);
            lock(&self.deadline_reminders).record_escalation(&item.id, round, now, sent);
        }
    }

    /// `GET /v2/renotify-log`：知らせ直した回の履歴を新しい順に返す（#237①）。判断待ちの問い・
    /// 今の状態・答えた時刻を、開いているものと閉じた新しい [`super::MAX_PAGE`] 件から添える。
    /// 出さないセッションの判断待ちの回は省く。
    pub fn renotify_log(&self, query: &RenotifyLogQuery) -> Result<RenotifyLog, ApiError> {
        let log = lock(&self.deadline_reminders).log();
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let closed = inner.store.closed_attention(super::MAX_PAGE)?;
        drop(inner);
        let items: HashMap<AttentionId, AttentionItem> = state
            .open_attention
            .into_iter()
            .chain(closed)
            .map(|item| (item.id.clone(), item))
            .collect();
        let entries = log
            .into_iter()
            .rev()
            .filter(|entry| {
                query
                    .attention
                    .as_ref()
                    .is_none_or(|id| id == &entry.attention)
            })
            .filter_map(|entry| {
                let item = items.get(&entry.attention);
                if item
                    .and_then(|item| item.session.as_ref())
                    .is_some_and(|session| hidden.contains(session))
                {
                    return None;
                }
                Some(RenotifyLogEntry {
                    attention: entry.attention,
                    round: entry.round,
                    at: entry.at,
                    sent: entry.sent,
                    title: item.map(|item| item.ask.clone()),
                    status: item.map(|item| item.status),
                    resolved_at: item.and_then(|item| item.resolved_at),
                })
            })
            .collect();
        Ok(RenotifyLog { entries })
    }

    /// 期限を過ぎた判断待ちに `on_timeout` を当てる。定期整理から、`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn expire_attention(&self, runtime: &mut dyn AgentRuntime) {
        let now = self.clock.now();
        let open = match lock(&self.inner).store.state() {
            Ok(state) => state.open_attention,
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                return;
            }
        };
        let mut answered = false;
        for item in open {
            let Some((deadline, action)) = due(&item) else {
                continue;
            };
            if item.status != AttentionStatus::Open || now < deadline {
                continue;
            }
            match action {
                // 閉じずに待つ。期限切れは API の `deadline` から分かる（画面はまだ出さない）。
                TimeoutDefault::Hold => {}
                // 版を確かめる確認（Codex）は、閉じたと確定してから断る。
                TimeoutDefault::Cancel if is_versioned(&item) => {
                    self.expire_approval(runtime, &item);
                }
                TimeoutDefault::Cancel if item.kind == AttentionKind::Permission => {
                    answered |= self.expire_permission(runtime, &item, now);
                }
                // 閉じると、答えを待つ bot が起きる（#419）。
                TimeoutDefault::Cancel if self.waits_with_removed_project(&item) => {}
                TimeoutDefault::Cancel => {
                    let reason = Some(TIMEOUT_CANCEL_REASON.into());
                    self.answer_on_timeout(
                        runtime,
                        &item,
                        AttentionAnswer::Dismiss(DismissAnswer { reason }),
                    );
                }
                // 利用者が気づいたときに戻せなくなっているものは、進めずに待つ（#844）。
                TimeoutDefault::Proceed if !self.undoable_when_seen(&item, deadline) => {}
                TimeoutDefault::Proceed => {
                    // bot 一時停止（#773）：期限経由の proceed は bot の仕事や書き込みを起こすので、停止中は
                    // 実行しない。その話のリポジトリの保護中も同じ。カードは閉じずに待つ。
                    if !self.deck_may_answer(&item) {
                        continue;
                    }
                    // `timeout_action` が、推す選択肢があって、main・費用・権限・公開にかかわらないと
                    // 明示されたものだけを `proceed` にする。
                    let Some(index) = item.recommended else {
                        continue;
                    };
                    let indexes = vec![index];
                    self.answer_on_timeout(
                        runtime,
                        &item,
                        AttentionAnswer::Choice(ChoiceAnswer {
                            indexes,
                            edits: None,
                            reason: None,
                        }),
                    );
                }
            }
        }
        if answered {
            self.pump_locked(runtime);
        }
    }

    /// 答えの期限が来た質問を推す案で進めても、利用者が気づいてから戻せるか（#844）。
    ///
    /// 利用者が次に見るのは、答えの期限・今・夜の終わり（夜のとき）のいちばん遅いものとする。夜の設定は質問を
    /// 開いたあとに変わり、一時停止やサービスの停止のあとに期限を過ぎてから進むこともあるので、開いたときに
    /// 確かめていても、進める直前にもう一度見る。戻し方の欄がない質問は、段階が「元に戻せる」のもの（前の版）
    /// だけを進め、戻せるかの印がないものは待つ（夜の線の `cloud/answer_line.rs` と同じ）。
    fn undoable_when_seen(&self, item: &AttentionItem, deadline: Timestamp) -> bool {
        let Some(plan) = &item.reversal else {
            return matches!(item.risk, Some(RiskTier::Read | RiskTier::ReversibleWrite));
        };
        let seen = deadline.max(self.clock.now());
        let seen = match self.overnight().active {
            Some(night) => seen.max(night.until),
            None => seen,
        };
        undoable_after(plan, seen)
    }

    /// 期限の答えを、利用者の答えと同じ道で返す。利用者が先に答えていれば何もしない。
    fn answer_on_timeout(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
        answer: AttentionAnswer,
    ) {
        let request = AnswerRequest {
            answer,
            idempotency_key: IdempotencyKey(format!("{EXPIRE_KEY_PREFIX}{}", item.id.0)),
            approval: None,
        };
        match self.answer_attention_locked(
            runtime,
            &item.id,
            request,
            Some(AttentionResolution::Expired),
        ) {
            Ok(_) => {}
            // 利用者が先に答えた。
            Err(error) if error.kind == ApiErrorKind::Conflict => {}
            Err(error) => eprintln!(
                "deck-service: 期限を過ぎた判断待ち {} を閉じられない: {}",
                item.id, error.message
            ),
        }
    }

    /// 期限を過ぎた作業セッションの権限の確認を断る。CLI に答えたら `true`（閉じる出来事は deck-agent が
    /// 出すので、呼んだ側が取り出す）。
    fn expire_permission(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
        now: Timestamp,
    ) -> bool {
        let (Some(session), Some(permission)) = (&item.session, &item.permission) else {
            return false;
        };
        // 保留にできるものは、あとから許可できるように残してから断る（#841）。
        let held = self.hold_on_timeout(runtime, item);
        let decision = PermissionDecision::Expire {
            message: held.unwrap_or(PERMISSION_TIMEOUT_MESSAGE).into(),
        };
        // プロセスがもうなければ答えられないので、判断待ちだけを閉じる（次の整理でまた断ろうとしない
        // ように）。
        match runtime.answer_permission(session, &permission.request_id, decision) {
            Ok(()) => true,
            Err(error) => {
                eprintln!(
                    "deck-service: 期限を過ぎた権限の確認 {} を断れないので閉じる: {error}",
                    item.id
                );
                self.drop_held_of(item);
                let resolved = AttentionResolved {
                    id: item.id.clone(),
                    status: AttentionStatus::Dismissed,
                    answer: None,
                    resolved_at: now,
                    resolution: Some(AttentionResolution::Expired),
                };
                let mut inner = lock(&self.inner);
                if let Err(error) =
                    self.record(&mut inner, now, DeckEvent::AttentionResolved(resolved))
                {
                    eprintln!("deck-service: 判断待ち {} を閉じられない: {error}", item.id);
                }
                false
            }
        }
    }

    /// `owned` の開いた判断待ちのうち、`ids` にあるものと、`premise`（`key=value`、渡したとき）と同じ
    /// key で value が違う前提の印のものを失効させる。印のないもの・key が違うもの・`key=value` の形で
    /// ない印のものは、前提では失効させない。`owned` でない判断待ちは `ids` にあっても触らない。
    /// 失効させた判断待ちを返す。
    pub(super) fn supersede_owned(
        &self,
        inner: &mut Inner,
        owned: impl Fn(&AttentionId) -> bool,
        premise: Option<(&str, &str)>,
        ids: &[AttentionId],
    ) -> Result<Vec<AttentionItem>, ApiError> {
        let now = self.clock.now();
        let stale_premise = |old: Option<&str>| {
            let (Some((key, value)), Some((old_key, old_value))) =
                (premise, old.and_then(premise_key_value))
            else {
                return false;
            };
            old_key == key && old_value != value
        };
        let stale: Vec<AttentionItem> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|a| owned(&a.id))
            .filter(|a| ids.contains(&a.id) || stale_premise(a.premise.as_deref()))
            .collect();
        if !stale.is_empty() {
            let events = stale.iter().map(|a| superseded(&a.id, now)).collect();
            // 閉鎖の原因は、失効させた経路で決める（理由の文からは推さない）。ID を直接指定したものは
            // `superseded`、前提の印の value が変わったことで失効させたものは `stale_premise`。
            let causes: HashMap<AttentionId, ClosureCause> = stale
                .iter()
                .map(|a| {
                    let cause = if ids.contains(&a.id) {
                        ClosureCause::Superseded
                    } else {
                        ClosureCause::StalePremise
                    };
                    (a.id.clone(), cause)
                })
                .collect();
            self.record_all_closing(inner, now, events, &causes)?;
        }
        Ok(stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 知らせ直しの既定の間隔（4時間）と回数（2回）。
    const ESCALATE_AFTER_SECS: i64 = RENOTIFY_AFTER_MINUTES_DEFAULT as i64 * 60;

    fn default_policy() -> crate::RenotifyPolicy {
        crate::RenotifyPolicy {
            after: std::time::Duration::from_secs(ESCALATE_AFTER_SECS as u64),
            max: RENOTIFY_MAX_DEFAULT,
        }
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    #[test]
    fn ask_timeout_defaults_to_hold_after_a_day() {
        let (deadline, on_timeout) =
            ask_timeout(None, None, AttentionKind::Question, None, at(100)).unwrap();
        assert_eq!(deadline, Some(at(100 + ASK_DEADLINE_SECS)));
        assert_eq!(on_timeout, TimeoutDefault::Hold);
        let (deadline, on_timeout) = ask_timeout(
            Some(5),
            Some(TimeoutDefault::Cancel),
            AttentionKind::Question,
            None,
            at(100),
        )
        .unwrap();
        assert_eq!(deadline, Some(at(400)));
        assert_eq!(on_timeout, TimeoutDefault::Cancel);
    }

    #[test]
    fn ask_timeout_checks_the_range_and_proceed() {
        let kind = AttentionKind::Decision;
        for bad in [0, DEADLINE_MINUTES_MAX + 1] {
            assert!(ask_timeout(Some(bad), None, kind, Some(0), at(0)).is_err());
        }
        assert!(ask_timeout(Some(DEADLINE_MINUTES_MAX), None, kind, Some(0), at(0)).is_ok());
        let proceed = Some(TimeoutDefault::Proceed);
        assert!(ask_timeout(None, proceed, kind, Some(0), at(0)).is_ok());
        assert!(ask_timeout(None, proceed, kind, None, at(0)).is_err());
        assert!(ask_timeout(None, proceed, AttentionKind::Question, None, at(0)).is_err());
    }

    #[test]
    fn premise_is_one_short_line() {
        assert_eq!(parse_premise(None).unwrap(), None);
        assert_eq!(
            parse_premise(Some(" abc ".into())).unwrap().as_deref(),
            Some("abc")
        );
        for bad in ["", "  ", "a\nb", &"x".repeat(PREMISE_MAX_CHARS + 1)] {
            assert!(parse_premise(Some(bad.into())).is_err(), "{bad:?}");
        }
    }

    fn item(id: &str, kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Open,
            ask: "?".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: Some(0),
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(0),
            resolved_at: None,
            deadline: Some(at(50)),
            on_timeout: TimeoutDefault::Proceed,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn due_never_allows_a_permission_and_keeps_dot_writes() {
        let mut decision = item("d", AttentionKind::Decision);
        decision.high_impact = Some(false);
        assert_eq!(due(&decision), Some((at(50), TimeoutDefault::Proceed)));
        // main・費用・権限・公開にかかわるか分からないもの（前の版で開いたものなど）は進めない（#829）。
        decision.high_impact = None;
        assert_eq!(due(&decision), Some((at(50), TimeoutDefault::Hold)));
        // 権限の確認は、入っている既定が proceed でも hold でも、いつも断る。
        assert_eq!(
            due(&item("p", AttentionKind::Permission)),
            Some((at(50), TimeoutDefault::Cancel))
        );
        let mut held = item("p", AttentionKind::Permission);
        held.on_timeout = TimeoutDefault::Hold;
        held.deadline = Some(at(PERMISSION_WAIT_SECS * 100));
        assert_eq!(
            due(&held),
            Some((at(PERMISSION_WAIT_SECS), TimeoutDefault::Cancel)),
            "10分より遅い期限は10分に縮める"
        );
        // 期限の欄がない前の版の権限の確認は、開いてから10分で断る。
        let mut old = item("p", AttentionKind::Permission);
        old.deadline = None;
        old.on_timeout = TimeoutDefault::Hold;
        assert_eq!(
            due(&old),
            Some((at(PERMISSION_WAIT_SECS), TimeoutDefault::Cancel))
        );
        // 保留にしたもの（#841）は、答えるまで待つ。
        assert_eq!(
            due(&item("held-permission:p", AttentionKind::Permission)),
            None
        );
        // 期限のない質問は閉じない。
        let mut open = item("q", AttentionKind::Question);
        open.deadline = None;
        assert_eq!(due(&open), None);
        let mut write = item("dot-write:1", AttentionKind::Permission);
        write.on_timeout = TimeoutDefault::Cancel;
        assert_eq!(due(&write), None);
    }

    /// 開いてから `window` 秒後が期限の判断待ち。
    fn waiting(id: &str, kind: AttentionKind, window: i64) -> AttentionItem {
        let mut item = item(id, kind);
        item.created_at = at(1_000);
        item.deadline = Some(at(1_000 + window));
        item.on_timeout = TimeoutDefault::Hold;
        item
    }

    #[test]
    fn an_irreversible_ask_gets_a_reminder_even_with_a_short_deadline() {
        let mut short = waiting("d", AttentionKind::Decision, 3 * 3600);
        assert_eq!(remind_window(&short), None, "戻せる判断は今までどおり");
        short.risk = Some(RiskTier::Irreversible);
        assert_eq!(
            remind_window(&short),
            Some((at(1_000 + 5400), at(1_000 + 3 * 3600))),
            "期限までの半分（1時間30分前）。2時間前より早くはしない"
        );
        let mut long = waiting("l", AttentionKind::Decision, 5 * 3600);
        long.risk = Some(RiskTier::Irreversible);
        assert_eq!(
            remind_window(&long),
            Some((at(1_000 + 3 * 3600), at(1_000 + 5 * 3600))),
            "半分が2時間より長ければ2時間前"
        );
        let mut half = waiting("h", AttentionKind::Decision, 30 * 60);
        half.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Irreversible,
            how: Some("相手に訂正を送る".into()),
            until: None,
        });
        assert_eq!(
            remind_window(&half),
            Some((at(1_000 + 15 * 60), at(1_000 + 30 * 60))),
            "開いたときの知らせと重ならないよう、期限までの半分を過ぎてから"
        );
    }

    /// 期限つきで戻せる判断に答えて通したもの。戻せる期限は `until`。
    fn passed(id: &str, until: i64) -> AttentionItem {
        let mut item = item(id, AttentionKind::Decision);
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        }));
        item.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Windowed,
            how: Some("古い版に戻す".into()),
            until: Some(at(until)),
        });
        item
    }

    #[test]
    fn a_passed_windowed_decision_is_reminded_once_an_hour_before_it_can_no_longer_be_undone() {
        let dir = tempfile::tempdir().unwrap();
        let mut reminders = DeadlineReminders::open(dir.path());
        let until = 10 * 3600;
        let early = at(until - ROLLBACK_REMIND_BEFORE_SECS - 1);
        assert!(
            reminders
                .rollback_due(vec![passed("w", until)], early)
                .is_empty()
        );
        let now = at(until - ROLLBACK_REMIND_BEFORE_SECS + 60);
        let due = reminders.rollback_due(vec![passed("w", until)], now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1, ROLLBACK_REMIND_BEFORE_SECS - 60);
        // 送れなければ、3回まで試す。
        for _ in 1..REMIND_TRIES {
            reminders.record_rollback(&due[0].0.id, at(until), false);
            assert_eq!(
                reminders.rollback_due(vec![passed("w", until)], now).len(),
                1
            );
        }
        reminders.record_rollback(&due[0].0.id, at(until), true);
        assert!(
            reminders
                .rollback_due(vec![passed("w", until)], now)
                .is_empty()
        );
        // 開き直しても2回は送らない。戻せる期限を過ぎたら覚えを消す。
        let mut reopened = DeadlineReminders::open(dir.path());
        assert!(
            reopened
                .rollback_due(vec![passed("w", until)], now)
                .is_empty()
        );
        assert!(reopened.rollback_due(vec![], at(until)).is_empty());
        assert!(reopened.file.rollback.is_empty());
        assert!(DeadlineReminders::open(dir.path()).file.rollback.is_empty());
    }

    #[test]
    fn only_windowed_decisions_that_were_passed_get_the_rollback_reminder() {
        let now = at(10 * 3600 - 60);
        let mut reminders = DeadlineReminders::default();
        let mut dismissed = passed("x", 10 * 3600);
        dismissed.status = AttentionStatus::Dismissed;
        dismissed.answer = Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }));
        let mut instant = passed("i", 10 * 3600);
        instant.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: None,
            until: None,
        });
        let mut open = passed("o", 10 * 3600);
        open.status = AttentionStatus::Open;
        open.answer = None;
        let mut expired = passed("e", 10 * 3600);
        expired.resolution = Some(AttentionResolution::Expired);
        let due = reminders.rollback_due(vec![dismissed, instant, open, expired], now);
        let ids: Vec<_> = due.iter().map(|(item, _)| item.id.0.as_str()).collect();
        assert_eq!(ids, ["e"], "期限で推す案に進めたものも、通したので知らせる");
    }

    #[test]
    fn only_long_waits_that_are_not_permissions_get_a_reminder() {
        let day = waiting("d", AttentionKind::Decision, 24 * 3600);
        assert_eq!(
            remind_window(&day),
            Some((at(1_000 + 22 * 3600), at(1_000 + 24 * 3600)))
        );
        // ちょうど6時間は知らせ、6時間に満たないものは知らせない。
        assert!(
            remind_window(&waiting(
                "q",
                AttentionKind::Question,
                REMIND_MIN_WINDOW_SECS
            ))
            .is_some()
        );
        assert_eq!(
            remind_window(&waiting(
                "q",
                AttentionKind::Question,
                REMIND_MIN_WINDOW_SECS - 1
            )),
            None
        );
        assert_eq!(
            remind_window(&waiting("p", AttentionKind::Permission, 24 * 3600)),
            None
        );
        assert_eq!(
            remind_window(&waiting("dot-write:1", AttentionKind::Decision, 24 * 3600)),
            None
        );
        let mut by_policy = waiting("b", AttentionKind::Decision, 24 * 3600);
        by_policy.by_policy = Some(true);
        assert_eq!(remind_window(&by_policy), None);
        let mut closed = waiting("c", AttentionKind::Decision, 24 * 3600);
        closed.status = AttentionStatus::Answered;
        assert_eq!(remind_window(&closed), None);
        let mut no_deadline = waiting("n", AttentionKind::Decision, 24 * 3600);
        no_deadline.deadline = None;
        assert_eq!(remind_window(&no_deadline), None);
    }

    #[test]
    fn a_reminder_goes_once_between_two_hours_before_and_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let day = waiting("d", AttentionKind::Decision, 24 * 3600);
        let deadline = 1_000 + 24 * 3600;
        let mut reminders = DeadlineReminders::open(dir.path());
        // 2時間前より前は送らない。
        assert!(
            reminders
                .due(vec![day.clone()], at(deadline - REMIND_BEFORE_SECS - 1))
                .is_empty()
        );
        let due = reminders.due(vec![day.clone()], at(deadline - REMIND_BEFORE_SECS));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].1, REMIND_BEFORE_SECS);
        // 送れたら、再起動のあとも送らない。
        reminders.record(&day.id, at(deadline - REMIND_BEFORE_SECS), true);
        let mut reopened = DeadlineReminders::open(dir.path());
        assert!(
            reopened
                .due(vec![day.clone()], at(deadline - 60))
                .is_empty()
        );
        // 閉じたら印を消す。
        assert!(reopened.due(Vec::new(), at(deadline - 60)).is_empty());
        assert!(DeadlineReminders::open(dir.path()).file.sent.is_empty());
        // 期限を過ぎたものには送らない（止まっていて、2時間前を過ぎてから気づいたときも、期限の前なら送る）。
        let mut fresh = DeadlineReminders::default();
        assert_eq!(fresh.due(vec![day.clone()], at(deadline - 60)).len(), 1);
        assert!(fresh.due(vec![day], at(deadline)).is_empty());
    }

    /// 時刻 0 に開いた、やり直せない決めてほしいこと。
    fn risky(id: &str) -> AttentionItem {
        let mut item = item(id, AttentionKind::Decision);
        item.deadline = None;
        item.on_timeout = TimeoutDefault::Hold;
        item.risk = Some(RiskTier::Irreversible);
        item
    }

    #[test]
    fn only_open_high_risk_asks_are_sent_again() {
        assert!(escalates(&risky("r")));
        assert!(cannot_undo(&risky("r")));
        // 戻し方が戻せないと言っていれば、リスクの段階がなくても対象。
        let mut plan_only = item("p", AttentionKind::Question);
        plan_only.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Irreversible,
            how: None,
            until: None,
        });
        assert!(escalates(&plan_only) && cannot_undo(&plan_only));
        // リスクは高いが期限までなら戻せるものは対象。ただし、やり直せないものではない。
        let mut windowed = risky("w");
        windowed.reversal = Some(ReversalPlan {
            reversibility: Reversibility::Windowed,
            how: Some("古い版に戻す".into()),
            until: Some(at(100)),
        });
        assert!(escalates(&windowed) && !cannot_undo(&windowed));
        let mut low = risky("l");
        low.risk = Some(RiskTier::ReversibleWrite);
        assert!(!escalates(&low));
        assert!(!escalates(&item("n", AttentionKind::Decision)));
        let mut permission = risky("perm");
        permission.kind = AttentionKind::Permission;
        assert!(!escalates(&permission));
        let mut by_policy = risky("b");
        by_policy.by_policy = Some(true);
        assert!(!escalates(&by_policy));
        let mut answered = risky("a");
        answered.status = AttentionStatus::Answered;
        assert!(!escalates(&answered));
    }

    #[test]
    fn an_unanswered_risky_ask_is_sent_again_twice_four_hours_apart() {
        let dir = tempfile::tempdir().unwrap();
        let ask = risky("r");
        let mut reminders = DeadlineReminders::open(dir.path());
        assert!(
            reminders
                .escalations_due(
                    vec![ask.clone()],
                    at(ESCALATE_AFTER_SECS - 1),
                    default_policy()
                )
                .is_empty()
        );
        let first =
            reminders.escalations_due(vec![ask.clone()], at(ESCALATE_AFTER_SECS), default_policy());
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].1, first[0].2), (ESCALATE_AFTER_SECS, 1));
        // 1回目が夜で遅れても、2回目はそこから4時間あと。再起動しても覚えている。
        let sent_at = ESCALATE_AFTER_SECS + 3600;
        reminders.record_escalation(&ask.id, 1, at(sent_at), true);
        let mut reopened = DeadlineReminders::open(dir.path());
        assert!(
            reopened
                .escalations_due(
                    vec![ask.clone()],
                    at(sent_at + ESCALATE_AFTER_SECS - 1),
                    default_policy()
                )
                .is_empty()
        );
        let second = reopened.escalations_due(
            vec![ask.clone()],
            at(sent_at + ESCALATE_AFTER_SECS),
            default_policy(),
        );
        assert_eq!(second[0].2, 2);
        reopened.record_escalation(&ask.id, 2, at(sent_at + ESCALATE_AFTER_SECS), true);
        // 2回で止める。
        assert!(
            reopened
                .escalations_due(vec![ask.clone()], at(100 * 3600), default_policy())
                .is_empty()
        );
        // 答えたら印を消す。期限の前の知らせの印はそのまま読める。
        assert!(
            reopened
                .escalations_due(Vec::new(), at(100 * 3600), default_policy())
                .is_empty()
        );
        assert!(
            DeadlineReminders::open(dir.path())
                .file
                .escalated
                .is_empty()
        );
    }

    #[test]
    fn the_resend_follows_the_notification_settings() {
        let ask = risky("r");
        let mut reminders = DeadlineReminders::default();
        let quick = crate::RenotifyPolicy {
            after: std::time::Duration::from_secs(90 * 60),
            max: 1,
        };
        assert!(
            reminders
                .escalations_due(vec![ask.clone()], at(90 * 60 - 1), quick)
                .is_empty()
        );
        assert_eq!(
            reminders
                .escalations_due(vec![ask.clone()], at(90 * 60), quick)
                .len(),
            1
        );
        reminders.record_escalation(&ask.id, 1, at(90 * 60), true);
        assert!(
            reminders
                .escalations_due(vec![ask.clone()], at(10 * 3600), quick)
                .is_empty()
        );
        // 回数を 0 にすると知らせ直さない。
        let off = crate::RenotifyPolicy { max: 0, ..quick };
        assert!(
            DeadlineReminders::default()
                .escalations_due(vec![ask], at(10 * 3600), off)
                .is_empty()
        );
    }

    #[test]
    fn a_failed_resend_is_tried_again_up_to_three_times_then_counts() {
        let ask = risky("r");
        let now = at(ESCALATE_AFTER_SECS);
        let mut reminders = DeadlineReminders::default();
        for _ in 1..REMIND_TRIES {
            assert_eq!(
                reminders
                    .escalations_due(vec![ask.clone()], now, default_policy())
                    .len(),
                1
            );
            reminders.record_escalation(&ask.id, 1, now, false);
        }
        reminders.record_escalation(&ask.id, 1, now, false);
        assert!(
            reminders
                .escalations_due(vec![ask.clone()], now, default_policy())
                .is_empty()
        );
        // 諦めた回も1回と数え、次の回は4時間あと。
        let next =
            reminders.escalations_due(vec![ask], at(2 * ESCALATE_AFTER_SECS), default_policy());
        assert_eq!(next[0].2, 2);
    }

    #[test]
    fn an_old_reminders_file_without_resends_still_reads() {
        let file: RemindersFile =
            serde_json::from_value(json!({"version": 1, "sent": {"d": at(10)}})).unwrap();
        assert_eq!(file.sent.len(), 1);
        assert!(file.escalated.is_empty());
        assert!(file.log.is_empty());
        assert!(file.rollback.is_empty());
        // 知らせ直しがなければ、前の版と同じ形で書く。
        let text = serde_json::to_string(&file).unwrap();
        assert!(!text.contains("escalated") && !text.contains("log") && !text.contains("rollback"));
    }

    #[test]
    fn each_resend_is_kept_in_the_log_after_the_ask_closes() {
        let dir = tempfile::tempdir().unwrap();
        let mut reminders = DeadlineReminders::open(dir.path());
        let ask = AttentionId("a".into());
        reminders.record_escalation(&ask, 1, at(100), true);
        // 送れなかった回は、諦めたときに1回だけ残す。
        for _ in 0..REMIND_TRIES {
            reminders.record_escalation(&ask, 2, at(200), false);
        }
        let rounds = |r: &DeadlineReminders| {
            r.log()
                .iter()
                .map(|e| (e.round, e.sent))
                .collect::<Vec<_>>()
        };
        assert_eq!(rounds(&reminders), [(1, true), (2, false)]);
        // 閉じても消さず、開き直しても読める。
        reminders.forget_closed(&[]);
        assert!(reminders.file.escalated.is_empty());
        assert_eq!(
            rounds(&DeadlineReminders::open(dir.path())),
            [(1, true), (2, false)]
        );
    }

    #[test]
    fn the_renotify_log_drops_the_oldest_past_the_limit() {
        let mut reminders = DeadlineReminders::default();
        for n in 0..=RENOTIFY_LOG_KEPT {
            let id = AttentionId(format!("a-{n}"));
            reminders.record_escalation(&id, 1, at(i64::from(n)), true);
        }
        let log = reminders.log();
        assert_eq!(log.len(), RENOTIFY_LOG_KEPT as usize);
        assert_eq!(log[0].attention.0, "a-1");
    }

    #[test]
    fn a_failed_reminder_is_tried_again_up_to_three_times() {
        let day = waiting("d", AttentionKind::Decision, 24 * 3600);
        let now = at(1_000 + 23 * 3600);
        let mut reminders = DeadlineReminders::default();
        for _ in 1..REMIND_TRIES {
            assert_eq!(reminders.due(vec![day.clone()], now).len(), 1);
            reminders.record(&day.id, now, false);
        }
        assert_eq!(reminders.due(vec![day.clone()], now).len(), 1);
        reminders.record(&day.id, now, false);
        assert!(reminders.due(vec![day], now).is_empty(), "3回で諦める");
    }

    #[test]
    fn bot_write_approvals_are_not_refused_for_lacking_a_rollback() {
        let mut ask = item("dot-ask:c:1", AttentionKind::Decision);
        ask.risk = Some(RiskTier::Irreversible);
        assert!(refuses_proceeding(&ask));
        // Deck が中身を決めて出す承認は、承認すると行うことが決まっているので断らない。
        let mut write = ask.clone();
        write.id = AttentionId(format!("{}1", super::super::dot_writes::DOT_WRITE_PREFIX));
        assert!(!refuses_proceeding(&write));
        ask.risk = Some(RiskTier::ReversibleWrite);
        assert!(!refuses_proceeding(&ask));
    }

    #[test]
    fn premise_key_value_needs_both_sides() {
        assert_eq!(
            premise_key_value("pr/123=abc123"),
            Some(("pr/123", "abc123"))
        );
        assert_eq!(premise_key_value(" doc = v=2 "), Some(("doc", "v=2")));
        for bad in ["abc123", "=v", "k=", " = "] {
            assert_eq!(premise_key_value(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn same_timeout_compares_the_window_not_the_time() {
        let mut old = item("d", AttentionKind::Decision);
        old.created_at = at(0);
        old.deadline = Some(at(60));
        old.on_timeout = TimeoutDefault::Proceed;
        // 1分後に、同じ1分の期限で出し直したものは同じ。
        assert!(same_timeout(
            &old,
            Some(at(120)),
            TimeoutDefault::Proceed,
            at(60)
        ));
        assert!(!same_timeout(
            &old,
            Some(at(120)),
            TimeoutDefault::Hold,
            at(60)
        ));
        assert!(!same_timeout(
            &old,
            Some(at(3600)),
            TimeoutDefault::Proceed,
            at(60)
        ));
        assert!(!same_timeout(&old, None, TimeoutDefault::Proceed, at(60)));
    }
}
