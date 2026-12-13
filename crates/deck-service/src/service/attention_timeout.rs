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
//! `proceed`（推す選択肢で進める）は、エージェントが `ask_user` で明示したときだけ使う。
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
//! どちらも閉じた記録に `resolution: expired` を残す。利用者の答えとは `runtime` のロックで順に処理し、
//! 先に閉じたほうが勝つ（後から来たほうは「もう閉じている」）。再送の鍵は判断待ちごとに1つなので、
//! 何度整理しても二重には答えない。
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

use deck_agent::{AgentRuntime, PermissionDecision};
use deck_api::*;
use serde_json::{Map, Value, json};

use super::{Inner, Service, invalid, is_dot_write, lock, merge_queue};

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
pub(super) const SUPERSEDED_REASON: &str = "前提が変わったので失効させました。";

/// `ask_user` の期限と前提の引数の説明。dot とクラウドの MCP のツールの説明に足す。
pub(crate) fn ask_timeout_properties() -> Map<String, Value> {
    let properties = json!({
        "deadline_minutes": { "type": "integer", "minimum": DEADLINE_MINUTES_MIN, "maximum": DEADLINE_MINUTES_MAX, "description": "答えの期限（今から何分後か、1〜43200）。省くと 1440（24時間）" },
        "on_timeout": { "type": "string", "enum": ["hold", "proceed", "cancel"], "description": "期限までに答えがなかったときにすること。hold は待ち続ける（期限切れの印だけ付く）、proceed は recommended の選択肢で答えたことにして進める（options と recommended を渡すときだけ使える）、cancel は取り下げて、その判断が要る手順をやめるよう伝える。省くと hold" },
        "premise": { "type": "string", "description": "問いの前提の印（200 文字まで）。key=value の形（例 pr/123=abc123、doc/plan.md=v3）にすると、dot は supersede_asks で同じ key の古い value の問いをまとめて失効させられる。同じ問いでも premise が違えば別の問いとして開く（前の問いは自動では失効しない）" },
        "replaces": { "type": "string", "description": "前提が変わって出し直すときの、前の問いの attention の ID（自分が出した ask_user の問いだけ）。前の問いが開いていれば失効させ、応答の superseded に返す" },
        "reversible": { "type": "boolean", "description": "どの選択肢を選んでも、あとで元に戻せるか（Git の revert、Track を元の列に戻す、などで）。true にすると、利用者が寝ている間（おやすみモード）は Deck が recommended の選択肢で答えて進める。外の人に届く、お金、本番、データの削除、採用（Idea から先へ動かす）に関わる問いは true にしない。迷うなら省く（省くと、夜は朝まで待つ）" },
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
fn due(item: &AttentionItem) -> Option<(Timestamp, TimeoutDefault)> {
    if is_dot_write(&item.id) || merge_queue::is_promote(&item.id) {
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

impl Service {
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
                TimeoutDefault::Cancel if item.kind == AttentionKind::Permission => {
                    answered |= self.expire_permission(runtime, &item, now);
                }
                TimeoutDefault::Cancel => {
                    let reason = Some(TIMEOUT_CANCEL_REASON.into());
                    self.answer_on_timeout(
                        runtime,
                        &item,
                        AttentionAnswer::Dismiss(DismissAnswer { reason }),
                    );
                }
                TimeoutDefault::Proceed => {
                    // `timeout_action` が推す選択肢のあるものだけを `proceed` にする。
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
                        }),
                    );
                }
            }
        }
        if answered {
            self.pump_locked(runtime);
        }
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
        let decision = PermissionDecision::Expire {
            message: PERMISSION_TIMEOUT_MESSAGE.into(),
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
            self.record_all(inner, now, events)?;
        }
        Ok(stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            by_policy: None,
            display: None,
        }
    }

    #[test]
    fn due_never_allows_a_permission_and_keeps_dot_writes() {
        assert_eq!(
            due(&item("d", AttentionKind::Decision)),
            Some((at(50), TimeoutDefault::Proceed))
        );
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
        // 期限のない質問は閉じない。
        let mut open = item("q", AttentionKind::Question);
        open.deadline = None;
        assert_eq!(due(&open), None);
        let mut write = item("dot-write:1", AttentionKind::Permission);
        write.on_timeout = TimeoutDefault::Cancel;
        assert_eq!(due(&write), None);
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
