//! 判断の控え（`decision-packs.jsonl`、#246 の①）。

use crate::common::*;

fn lines(h: &Harness) -> Vec<serde_json::Value> {
    std::fs::read_to_string(h.home.path().join("decision-packs.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn a_users_answer_leaves_one_pack_and_other_closes_leave_none() {
    let h = harness();
    let mut item = attention("d", AttentionKind::Decision);
    item.options = vec!["A".into(), "B".into()];
    item.recommended = Some(0);
    item.premise = Some("pr/1=abc".into());
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    let request = AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }),
        idempotency_key: key("ok"),
        approval: None,
    };
    let answered: AttentionItem = read(h.post("/v2/attention/d/answer", &request).await).await;
    assert_eq!(answered.status, AttentionStatus::Answered);
    // 同じ答えの送り直しでは増えない。
    read::<AttentionItem>(h.post("/v2/attention/d/answer", &request).await).await;
    let packs = lines(&h);
    assert_eq!(packs.len(), 1, "{packs:?}");
    assert_eq!(packs[0]["id"], "d");
    assert_eq!(packs[0]["decided_by"], "user");
    assert_eq!(packs[0]["item"]["premise"], "pr/1=abc");
    assert_eq!(packs[0]["item"]["recommended"], 0);
    assert_eq!(packs[0]["item"]["answer"]["data"]["indexes"][0], 1);
    assert!(packs[0]["rev"].as_i64().unwrap() > 0);

    // 利用者が答えていない閉じ方（頼んだ側やセッションの終わり）は残さない。
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "q",
        AttentionKind::Question,
    ))]);
    h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId("q".into()),
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: at(5),
        resolution: None,
    })]);
    assert_eq!(lines(&h).len(), 1);
}
