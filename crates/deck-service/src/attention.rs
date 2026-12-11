//! 判断待ちの画面に出す文言を作る。クライアントは組み立てず、受け取ったものを描く。
//! 保存はしないので、応答と出来事を返すところで [`decorate`] を通す。

use deck_api::{
    AttentionAnswer, AttentionDisplay, AttentionItem, AttentionKind, AttentionResolution,
    AttentionStatus, PermissionRequest,
};

use crate::service::is_dot_write;

pub(crate) fn decorate(item: &mut AttentionItem) {
    item.display = Some(AttentionDisplay {
        kind_label: kind_label(item.kind).into(),
        title: title(item),
        recommendation: recommendation(item),
        permission_input: item.permission.as_ref().map(permission_input),
        answer_summary: (item.status != AttentionStatus::Open).then(|| answer_summary(item)),
        // dot の書き込みの承認は、「以後も許可」を受け付けない。
        can_remember: item.kind == AttentionKind::Permission && !is_dot_write(&item.id),
    });
}

fn kind_label(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Permission => "権限の確認",
        AttentionKind::Decision => "決めてほしいこと",
        AttentionKind::Question => "質問",
        AttentionKind::ReviewRequest => "レビューの依頼",
        AttentionKind::Blocked => "止まっている",
    }
}

fn title(item: &AttentionItem) -> String {
    match (item.kind, &item.permission) {
        // dot の書き込みの承認は、何をするかを `ask` が述べる。
        (AttentionKind::Permission, Some(permission)) if !is_dot_write(&item.id) => {
            format!("{} の実行を許可しますか", permission.tool_name)
        }
        _ => item.ask.clone(),
    }
}

fn recommendation(item: &AttentionItem) -> Option<String> {
    let label = item.options.get(item.recommended? as usize)?;
    Some(match item.options.len() - 1 {
        0 => format!("推奨：{label}"),
        others => format!("推奨：{label}（ほか{others}案）"),
    })
}

/// 入力が文字列1つだけの JSON（Bash の `command` など）なら、その値を出す。ほかはそのまま。
fn permission_input(permission: &PermissionRequest) -> String {
    let raw = &permission.input_preview;
    if permission.truncation.is_some() {
        return raw.clone();
    }
    if let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(raw)
        && fields.len() == 1
        && let Some(serde_json::Value::String(only)) = fields.into_values().next()
    {
        return only;
    }
    raw.clone()
}

/// 閉じた判断待ちの答えの要約。期限で Deck が閉じたものと、前提が変わって失効させたものは、
/// 利用者の答えと取り違えないようにそう書く。
fn answer_summary(item: &AttentionItem) -> String {
    // リスクの段階の設定で Deck が答えたものは、利用者の答えと取り違えないようにそう書く。
    if item.is_by_policy() {
        let verb = match item.answer {
            Some(AttentionAnswer::Deny(_)) => "拒否",
            _ => "許可",
        };
        return match item.risk {
            Some(risk) => format!("{verb}（自動・{}）", risk.label()),
            None => format!("{verb}（自動）"),
        };
    }
    match item.resolution {
        Some(AttentionResolution::Superseded) => "失効（前提が変わった）".into(),
        Some(AttentionResolution::Expired) => format!("{}（期限切れで既定）", answered(item)),
        None => answered(item),
    }
}

fn answered(item: &AttentionItem) -> String {
    match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => choice
            .indexes
            .iter()
            .filter_map(|&index| item.options.get(index as usize))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("、"),
        Some(AttentionAnswer::Text(text)) => text.text.clone(),
        Some(AttentionAnswer::Allow(allow)) if allow.remember => "許可（以後も）".into(),
        Some(AttentionAnswer::Allow(_)) => "許可".into(),
        Some(AttentionAnswer::Deny(deny)) if deny.message.is_empty() => "拒否".into(),
        Some(AttentionAnswer::Deny(deny)) => format!("拒否：{}", deny.message),
        Some(AttentionAnswer::Dismiss(_)) => "取り下げ".into(),
        None if item.status == AttentionStatus::Dismissed => "取り下げ".into(),
        None => "回答済み".into(),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AllowAnswer, AttentionId, ChoiceAnswer, DenyAnswer, DismissAnswer, TextAnswer, Timestamp,
        Truncation,
    };

    use super::*;

    fn item(kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind,
            status: AttentionStatus::Open,
            ask: "どれにするか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: true,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            display: None,
        }
    }

    fn permission(input: &str, truncation: Option<Truncation>) -> AttentionItem {
        let mut item = item(AttentionKind::Permission);
        item.options = Vec::new();
        item.permission = Some(PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: input.into(),
            truncation,
            blocked_path: None,
        });
        item
    }

    fn display(mut item: AttentionItem) -> AttentionDisplay {
        decorate(&mut item);
        item.display.unwrap()
    }

    #[test]
    fn permission_title_names_the_tool_and_shows_a_single_string_input() {
        let shown = display(permission(r#"{"command":"ls -l"}"#, None));
        assert_eq!(shown.kind_label, "権限の確認");
        assert_eq!(shown.title, "Bash の実行を許可しますか");
        assert_eq!(shown.permission_input.as_deref(), Some("ls -l"));
        assert_eq!(shown.answer_summary, None);

        for raw in [r#"{"a":"x","b":"y"}"#, r#"{"a":1}"#, "ls"] {
            let shown = display(permission(raw, None));
            assert_eq!(shown.permission_input.as_deref(), Some(raw));
        }
        let cut = Truncation {
            shown_chars: 15,
            total_bytes: 40,
        };
        let shown = display(permission(r#"{"command":"ls"}"#, Some(cut)));
        assert_eq!(
            shown.permission_input.as_deref(),
            Some(r#"{"command":"ls"}"#)
        );
    }

    #[test]
    fn dot_write_approval_is_titled_by_its_ask_and_is_never_remembered() {
        let mut item = permission("{}", None);
        assert!(display(item.clone()).can_remember);
        item.id = AttentionId("dot-write:1".into());
        let shown = display(item);
        assert_eq!(shown.title, "どれにするか");
        assert!(!shown.can_remember);
        assert!(!display(super::tests::item(AttentionKind::Decision)).can_remember);
    }

    #[test]
    fn recommendation_counts_the_other_options() {
        let mut item = item(AttentionKind::Decision);
        assert_eq!(display(item.clone()).recommendation, None);
        item.recommended = Some(1);
        assert_eq!(
            display(item.clone()).recommendation.as_deref(),
            Some("推奨：B（ほか1案）")
        );
        assert_eq!(display(item.clone()).title, "どれにするか");
        item.options = vec!["A".into()];
        item.recommended = Some(0);
        assert_eq!(display(item).recommendation.as_deref(), Some("推奨：A"));
    }

    #[test]
    fn answer_summary_of_closed_items() {
        let summary = |status, answer| {
            let mut item = item(AttentionKind::Decision);
            item.status = status;
            item.answer = answer;
            display(item).answer_summary.unwrap()
        };
        let answered = |answer| summary(AttentionStatus::Answered, Some(answer));
        assert_eq!(
            answered(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0, 1]
            })),
            "A、B"
        );
        assert_eq!(
            answered(AttentionAnswer::Text(TextAnswer { text: "x".into() })),
            "x"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer { remember: true })),
            "許可（以後も）"
        );
        assert_eq!(
            answered(AttentionAnswer::Allow(AllowAnswer { remember: false })),
            "許可"
        );
        assert_eq!(
            answered(AttentionAnswer::Deny(DenyAnswer {
                message: String::new()
            })),
            "拒否"
        );
        assert_eq!(
            answered(AttentionAnswer::Deny(DenyAnswer {
                message: "別の方法で".into()
            })),
            "拒否：別の方法で"
        );
        assert_eq!(
            summary(
                AttentionStatus::Dismissed,
                Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }))
            ),
            "取り下げ"
        );
        assert_eq!(summary(AttentionStatus::Dismissed, None), "取り下げ");
        assert_eq!(summary(AttentionStatus::Answered, None), "回答済み");
    }

    #[test]
    fn answer_summary_tells_expired_and_superseded_apart() {
        let mut item = item(AttentionKind::Decision);
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Choice(ChoiceAnswer { indexes: vec![1] }));
        item.resolution = Some(AttentionResolution::Expired);
        assert_eq!(
            display(item.clone()).answer_summary.as_deref(),
            Some("B（期限切れで既定）")
        );
        item.status = AttentionStatus::Dismissed;
        item.answer = Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }));
        item.resolution = Some(AttentionResolution::Superseded);
        assert_eq!(
            display(item).answer_summary.as_deref(),
            Some("失効（前提が変わった）")
        );
    }

    #[test]
    fn answer_summary_tells_policy_answers_apart() {
        let mut item = permission("{}", None);
        item.status = AttentionStatus::Answered;
        item.answer = Some(AttentionAnswer::Allow(AllowAnswer { remember: false }));
        item.risk = Some(deck_api::RiskTier::Read);
        item.by_policy = Some(true);
        assert_eq!(
            display(item.clone()).answer_summary.as_deref(),
            Some("許可（自動・読み取り）")
        );
        item.answer = Some(AttentionAnswer::Deny(DenyAnswer {
            message: "断る".into(),
        }));
        assert_eq!(
            display(item).answer_summary.as_deref(),
            Some("拒否（自動・読み取り）")
        );
    }
}
