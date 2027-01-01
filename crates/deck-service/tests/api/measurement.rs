//! Idea と Track に付けた計測の契約（#205）：欠けのある契約とない相手には付けず、付け直しは1件に
//! まとめ、書き出しにも入る。

use crate::common::*;

fn contract() -> MeasurementContract {
    MeasurementContract {
        metric: "p95 の応答（ms）".into(),
        direction: MetricDirection::LowerIsBetter,
        baseline: 120.0,
        target: 100.0,
        noise_floor: 5.0,
        seeds: 3,
        held_out: Some("取り置きの 8 件".into()),
        forbidden: vec!["取り置きを見て調整する".into()],
        rule: AcceptRule::Both,
    }
}

#[tokio::test]
async fn contracts_are_attached_to_ideas_and_tracks_and_exported() {
    let h = harness();
    let track = h.state().await.tracks[0].track.id.clone();
    let idea: Idea = read(h.create_idea("速くする", "i1").await).await;
    let path = measurement_paths::MEASUREMENT_CONTRACTS;

    let on_track = SetMeasurementContractRequest {
        target: MeasurementTarget::Track(track.clone()),
        contract: contract(),
    };
    let attached: AttachedMeasurement = read(h.put(path, &on_track).await).await;
    assert_eq!(attached.contract, contract());
    let on_idea = SetMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
        contract: contract(),
    };
    read::<AttachedMeasurement>(h.put(path, &on_idea).await).await;

    // 付け直しは置き換える。
    let mut changed = contract();
    changed.target = 90.0;
    let again = SetMeasurementContractRequest {
        target: MeasurementTarget::Track(track.clone()),
        contract: changed.clone(),
    };
    read::<AttachedMeasurement>(h.put(path, &again).await).await;
    let list: MeasurementContractList = read(h.get(path).await).await;
    assert_eq!(list.items.len(), 2);
    let on = list
        .items
        .iter()
        .find(|m| m.target == MeasurementTarget::Track(track.clone()))
        .unwrap();
    assert_eq!(on.contract.target, 90.0);

    let export: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    assert_eq!(export.measurements.len(), 2);

    // 外すと消える。付いていないものを外しても断らない。
    let remove = RemoveMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
    };
    let removed = h
        .post(measurement_paths::MEASUREMENT_CONTRACTS_REMOVE, &remove)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let removed = h
        .post(measurement_paths::MEASUREMENT_CONTRACTS_REMOVE, &remove)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let list: MeasurementContractList = read(h.get(path).await).await;
    assert_eq!(list.items.len(), 1);
}

#[tokio::test]
async fn gapped_contracts_and_unknown_targets_are_refused() {
    let h = harness();
    let track = h.state().await.tracks[0].track.id.clone();
    let path = measurement_paths::MEASUREMENT_CONTRACTS;

    let mut gapped = contract();
    gapped.target = 121.0; // 下げたいのに基準より悪い
    gapped.held_out = None;
    let request = SetMeasurementContractRequest {
        target: MeasurementTarget::Track(track),
        contract: gapped,
    };
    let refused = error(h.put(path, &request).await, ApiErrorKind::Invalid).await;
    assert!(refused.message.contains("取り置き"), "{}", refused.message);

    for target in [
        MeasurementTarget::Track(TrackId("nope".into())),
        MeasurementTarget::Idea(IdeaId("nope".into())),
    ] {
        let request = SetMeasurementContractRequest {
            target,
            contract: contract(),
        };
        error(h.put(path, &request).await, ApiErrorKind::NotFound).await;
    }
    let list: MeasurementContractList = read(h.get(path).await).await;
    assert!(list.items.is_empty());
}

/// Idea の契約は、その Idea から作った Issue の Track に写る。決めた時刻は写した時刻で、一度写したら
/// Idea の契約を変えても、Track の契約を外しても写し直さない（#205④b）。
#[tokio::test]
async fn an_idea_contract_is_carried_to_its_track_once() {
    let h = harness();
    let path = measurement_paths::MEASUREMENT_CONTRACTS;
    let idea: Idea = read(h.create_idea("速くする", "i1").await).await;
    h.drafted(&idea.id).await;
    let on_idea = SetMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
        contract: contract(),
    };
    let first: AttachedMeasurement = read(h.put(path, &on_idea).await).await;
    // Issue にする前は写さない。
    let list: MeasurementContractList = read(h.get(path).await).await;
    assert_eq!(list.items.len(), 1);

    h.advance(60);
    let promoted: Idea = read(h.promote(&idea).await).await;
    let issue = TrackItem::Issue(GitHubItem::new(
        work_ref(1).repo,
        promoted.issue.unwrap().number,
    ));
    let track = h
        .state()
        .await
        .tracks
        .into_iter()
        .find(|card| card.track.links.iter().any(|l| l.item == issue))
        .unwrap()
        .track
        .id;
    h.advance(60);
    let list: MeasurementContractList = read(h.get(path).await).await;
    let on_track = list
        .items
        .iter()
        .find(|m| m.target == MeasurementTarget::Track(track.clone()))
        .expect("Track に写る");
    assert_eq!(on_track.contract, contract());
    assert_eq!(
        on_track.fixed_at.unix_secs(),
        first.fixed_at.unix_secs() + 120,
        "決めた時刻は写した時刻"
    );

    // Idea の契約を変えても、Track の契約は変えない。
    let mut changed = contract();
    changed.target = 80.0;
    let again = SetMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
        contract: changed,
    };
    read::<AttachedMeasurement>(h.put(path, &again).await).await;
    let list: MeasurementContractList = read(h.get(path).await).await;
    let kept = list
        .items
        .iter()
        .find(|m| m.target == MeasurementTarget::Track(track.clone()))
        .unwrap();
    assert_eq!(kept, on_track);

    // Track の契約を外したら、写し直さない。
    let remove = RemoveMeasurementContractRequest {
        target: MeasurementTarget::Track(track.clone()),
    };
    let removed = h
        .post(measurement_paths::MEASUREMENT_CONTRACTS_REMOVE, &remove)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let list: MeasurementContractList = read(h.get(path).await).await;
    assert!(
        !list
            .items
            .iter()
            .any(|m| m.target == MeasurementTarget::Track(track.clone()))
    );
}

/// Track に先に契約があれば、Idea の契約で上書きしない。
#[tokio::test]
async fn a_track_contract_is_not_overwritten_by_its_idea() {
    let h = harness();
    let path = measurement_paths::MEASUREMENT_CONTRACTS;
    let idea: Idea = read(h.create_idea("速くする", "i1").await).await;
    h.drafted(&idea.id).await;
    let promoted: Idea = read(h.promote(&idea).await).await;
    let issue = TrackItem::Issue(GitHubItem::new(
        work_ref(1).repo,
        promoted.issue.unwrap().number,
    ));
    let track = h
        .state()
        .await
        .tracks
        .into_iter()
        .find(|card| card.track.links.iter().any(|l| l.item == issue))
        .unwrap()
        .track
        .id;
    let mut own = contract();
    own.target = 70.0;
    let on_track = SetMeasurementContractRequest {
        target: MeasurementTarget::Track(track.clone()),
        contract: own.clone(),
    };
    read::<AttachedMeasurement>(h.put(path, &on_track).await).await;
    let on_idea = SetMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
        contract: contract(),
    };
    read::<AttachedMeasurement>(h.put(path, &on_idea).await).await;
    let list: MeasurementContractList = read(h.get(path).await).await;
    let kept = list
        .items
        .iter()
        .find(|m| m.target == MeasurementTarget::Track(track.clone()))
        .unwrap();
    assert_eq!(kept.contract, own);
    assert_eq!(list.items.len(), 2);
}

fn result(
    target: &MeasurementTarget,
    candidate: &str,
    samples: &[f64],
) -> RecordMeasurementResultRequest {
    RecordMeasurementResultRequest {
        idempotency_key: IdempotencyKey(format!("k-{candidate}")),
        target: target.clone(),
        candidate: candidate.into(),
        samples: samples.to_vec(),
        measured_at: None,
        measured_by: MeasuredBy::Bot,
    }
}

/// 候補ごとの結果は、契約の式で採る・捨てる・人が決めるに分かれ、契約を変えても外しても、残した
/// ときの契約の写しと判定のまま残る（#205）。
#[tokio::test]
async fn results_are_judged_and_kept_with_the_contract_of_that_time() {
    let h = harness();
    let id = h.state().await.tracks[0].track.id.clone();
    let track = MeasurementTarget::Track(id.clone());
    let contracts = measurement_paths::MEASUREMENT_CONTRACTS;
    let results = measurement_paths::MEASUREMENT_RESULTS;

    // 契約がなければ人が決める。
    let none: MeasurementResult =
        read(h.post(results, &result(&track, "none", &[90.0; 3])).await).await;
    assert_eq!(none.verdict, MeasurementVerdict::Exception);
    assert_eq!(none.reasons, vec![MeasurementReason::NoContract]);
    assert_eq!(none.contract, None);

    h.advance(60);
    let set = SetMeasurementContractRequest {
        target: track.clone(),
        contract: contract(),
    };
    let first: AttachedMeasurement = read(h.put(contracts, &set).await).await;
    let good: MeasurementResult = read(
        h.post(results, &result(&track, "good", &[98.0, 101.0, 98.0]))
            .await,
    )
    .await;
    assert_eq!(good.verdict, MeasurementVerdict::Accept);
    assert_eq!(good.value, 99.0);
    assert!(good.reasons.is_empty());
    assert_eq!(good.contract, Some(first.clone()));
    let bad: MeasurementResult =
        read(h.post(results, &result(&track, "bad", &[118.0; 3])).await).await;
    assert_eq!(bad.verdict, MeasurementVerdict::Reject);
    assert_eq!(
        bad.reasons,
        vec![
            MeasurementReason::WithinNoise,
            MeasurementReason::TargetNotReached
        ]
    );
    let few: MeasurementResult =
        read(h.post(results, &result(&track, "few", &[90.0; 2])).await).await;
    assert_eq!(few.verdict, MeasurementVerdict::Exception);
    assert_eq!(few.reasons, vec![MeasurementReason::SeedCount]);

    // 契約を変えると、次の結果は新しい契約で決まる。決め直す前に計った値は人が決める。
    h.advance(60);
    let mut looser = set.clone();
    looser.contract.rule = AcceptRule::ReachesTarget;
    looser.contract.target = 119.0;
    looser.contract.noise_floor = 0.5;
    let second: AttachedMeasurement = read(h.put(contracts, &looser).await).await;
    let mut late = result(&track, "late", &[118.0; 3]);
    late.measured_at = Some(at(second.fixed_at.unix_secs() - 1));
    let late: MeasurementResult = read(h.post(results, &late).await).await;
    assert_eq!(late.verdict, MeasurementVerdict::Exception);
    assert_eq!(late.reasons, vec![MeasurementReason::BeforeContract]);
    let again: MeasurementResult =
        read(h.post(results, &result(&track, "again", &[118.0; 3])).await).await;
    assert_eq!(again.verdict, MeasurementVerdict::Accept);
    assert_eq!(again.contract, Some(second));

    // 同じ鍵の再送は、契約が変わっていても最初の結果を返す。違う中身なら断る。
    let resent: MeasurementResult =
        read(h.post(results, &result(&track, "bad", &[118.0; 3])).await).await;
    assert_eq!(resent, bad);
    error(
        h.post(results, &result(&track, "bad", &[1.0; 3])).await,
        ApiErrorKind::Conflict,
    )
    .await;

    // 契約を外しても、前の結果は変わらない。
    let remove = RemoveMeasurementContractRequest {
        target: track.clone(),
    };
    h.post(measurement_paths::MEASUREMENT_CONTRACTS_REMOVE, &remove)
        .await;
    let mut list: MeasurementResultList = read(h.get(results).await).await;
    for item in &mut list.items {
        // 判断待ちは「人が決める」にだけ添う（中身は下の試験で見る）。
        let asked = item.ask.take().is_some();
        assert_eq!(asked, item.verdict == MeasurementVerdict::Exception);
    }
    assert_eq!(list.items, vec![none, good, bad, few, late, again]);
    assert_eq!(list.unreadable, 0);

    // Track には何もしない。
    assert_eq!(h.state().await.tracks[0].track.id, id);
}

#[tokio::test]
async fn results_are_narrowed_by_target_and_bad_requests_are_refused() {
    let h = harness();
    let id = h.state().await.tracks[0].track.id.clone();
    let track = MeasurementTarget::Track(id.clone());
    let idea: Idea = read(h.create_idea("速くする", "i1").await).await;
    let results = measurement_paths::MEASUREMENT_RESULTS;
    read::<MeasurementResult>(h.post(results, &result(&track, "a", &[1.0])).await).await;
    let on_idea = MeasurementTarget::Idea(idea.id.clone());
    read::<MeasurementResult>(h.post(results, &result(&on_idea, "b", &[1.0])).await).await;

    let of = |query: String| {
        let h = &h;
        async move {
            let list: MeasurementResultList =
                read(h.get(&format!("{results}?{query}")).await).await;
            list.items
                .into_iter()
                .map(|r| r.candidate)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(of(format!("track={}", id.0)).await, ["a"]);
    assert_eq!(of(format!("idea={}", idea.id.0)).await, ["b"]);
    let both = format!("{results}?track={}&idea={}", id.0, idea.id.0);
    error(h.get(&both).await, ApiErrorKind::Invalid).await;

    let nope = MeasurementTarget::Track(TrackId("nope".into()));
    error(
        h.post(results, &result(&nope, "c", &[1.0])).await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post(results, &result(&track, "d", &[])).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let list: MeasurementResultList = read(h.get(results).await).await;
    assert_eq!(list.items.len(), 2);
}

/// Idea の契約をまだ写していない Track に残すときは、先に写す（契約なしと取り違えない）。
#[tokio::test]
async fn a_result_uses_the_contract_carried_from_the_idea() {
    let h = harness();
    let idea: Idea = read(h.create_idea("速くする", "i1").await).await;
    h.drafted(&idea.id).await;
    let on_idea = SetMeasurementContractRequest {
        target: MeasurementTarget::Idea(idea.id.clone()),
        contract: contract(),
    };
    let path = measurement_paths::MEASUREMENT_CONTRACTS;
    read::<AttachedMeasurement>(h.put(path, &on_idea).await).await;
    let promoted: Idea = read(h.promote(&idea).await).await;
    let issue = TrackItem::Issue(GitHubItem::new(
        work_ref(1).repo,
        promoted.issue.unwrap().number,
    ));
    let track = h
        .state()
        .await
        .tracks
        .into_iter()
        .find(|card| card.track.links.iter().any(|l| l.item == issue))
        .unwrap()
        .track
        .id;
    let target = MeasurementTarget::Track(track);
    let kept: MeasurementResult = read(
        h.post(
            measurement_paths::MEASUREMENT_RESULTS,
            &result(&target, "a", &[90.0; 3]),
        )
        .await,
    )
    .await;
    assert_eq!(kept.verdict, MeasurementVerdict::Accept);
    assert_eq!(kept.contract.unwrap().contract, contract());
}

/// 書き出しには結果も入り、企画を絞ると契約と同じ決まりで絞られる。読めない行は数だけ入る（#205）。
#[tokio::test]
async fn results_are_exported_with_the_same_scope_as_contracts() {
    let h = harness();
    let results = measurement_paths::MEASUREMENT_RESULTS;
    let contracts = measurement_paths::MEASUREMENT_CONTRACTS;
    let empty: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    assert_eq!(
        empty.measurement_results,
        Some(MeasurementResultList::default())
    );

    let track = MeasurementTarget::Track(h.state().await.tracks[0].track.id.clone());
    let inside = MeasurementTarget::Idea(h.create_idea_for_project("速くする", "i1").await.id);
    let outside: Idea = read(h.create_idea("企画なし", "i2").await).await;
    let outside = MeasurementTarget::Idea(outside.id);
    for (target, candidate) in [(&track, "a"), (&outside, "b"), (&inside, "c")] {
        let set = SetMeasurementContractRequest {
            target: target.clone(),
            contract: contract(),
        };
        read::<AttachedMeasurement>(h.put(contracts, &set).await).await;
        let request = result(target, candidate, &[98.0; 3]);
        read::<MeasurementResult>(h.post(results, &request).await).await;
    }
    let file = h.home.path().join("measurement-results.jsonl");
    let kept = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, kept + "{\"v\":2,\"shape\":\"new\"}\n").unwrap();

    let all: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    let listed: MeasurementResultList = read(h.get(results).await).await;
    assert_eq!(listed.items.len(), 3);
    assert_eq!(all.measurement_results, Some(listed));

    let path = format!("{}?project=p", export_paths::EXPORT);
    let only: DeckExport = read(h.get(&path).await).await;
    let of_results = only.measurement_results.unwrap();
    let targets: Vec<_> = of_results.items.iter().map(|r| r.target.clone()).collect();
    assert_eq!(targets, [track, inside]);
    assert_eq!(of_results.unreadable, 1);
    let mut of_contracts: Vec<_> = only.measurements.into_iter().map(|m| m.target).collect();
    let mut targets = targets;
    of_contracts.sort();
    targets.sort();
    assert_eq!(of_contracts, targets);
}

/// 開いている計測の判断待ち（開いた順）。
async fn open_asks(h: &Harness) -> Vec<AttentionItem> {
    let mut items = h.state().await.attention;
    items.retain(|a| a.id.0.starts_with("measurement:") && a.status == AttentionStatus::Open);
    items
}

async fn listed(h: &Harness) -> Vec<MeasurementResult> {
    let path = measurement_paths::MEASUREMENT_RESULTS;
    let list: MeasurementResultList = read(h.get(path).await).await;
    list.items
}

/// 「人が決める」だけが判断待ちに出て、答えが結果に添う。判定そのものは変わらない（#205）。
#[tokio::test]
async fn exceptions_are_asked_once_and_the_answer_is_shown_with_the_result() {
    let h = harness();
    let track = h.state().await.tracks[0].track.clone();
    let target = MeasurementTarget::Track(track.id.clone());
    let results = measurement_paths::MEASUREMENT_RESULTS;
    let set = SetMeasurementContractRequest {
        target: target.clone(),
        contract: contract(),
    };
    let contracts = measurement_paths::MEASUREMENT_CONTRACTS;
    read::<AttachedMeasurement>(h.put(contracts, &set).await).await;

    // 採る・捨てるでは聞かない。
    for (name, value) in [("good", 98.0), ("bad", 118.0)] {
        let request = result(&target, name, &[value; 3]);
        read::<MeasurementResult>(h.post(results, &request).await).await;
    }
    assert!(open_asks(&h).await.is_empty());

    // 同じ鍵の再送で増えない。
    let few = result(&target, "few", &[90.0; 2]);
    read::<MeasurementResult>(h.post(results, &few).await).await;
    read::<MeasurementResult>(h.post(results, &few).await).await;
    let asks = open_asks(&h).await;
    assert_eq!(asks.len(), 1);
    let ask = &asks[0];
    assert_eq!(ask.kind, AttentionKind::Decision);
    assert_eq!(ask.options, ["採る", "捨てる"]);
    assert_eq!((ask.recommended, ask.deadline), (None, None));
    assert_eq!(ask.work, Some(work_ref(1)), "企画に結び付く");
    assert_eq!(ask.on_timeout, TimeoutDefault::Hold);
    for part in [track.title.as_str(), "few", "seed の数と違う", "平均 90"] {
        assert!(ask.ask.contains(part), "{part}: {}", ask.ask);
    }
    let waiting = listed(&h).await.pop().unwrap().ask.unwrap();
    assert_eq!(waiting.attention, ask.id);
    assert_eq!(waiting.status, AttentionStatus::Open);
    assert_eq!(waiting.decided, None);

    // 文章では答えられない。選べば結果に添い、判定は変わらない。
    let text = AttentionAnswer::Text(TextAnswer {
        text: "採る".into(),
    });
    error(answer(&h, &ask.id, text, "t").await, ApiErrorKind::Invalid).await;
    let choice = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![1],
        edits: None,
        reason: None,
    });
    read::<AttentionItem>(answer(&h, &ask.id, choice, "c").await).await;
    let decided = listed(&h).await.pop().unwrap();
    assert_eq!(decided.verdict, MeasurementVerdict::Exception);
    let shown = decided.ask.clone().unwrap();
    assert_eq!(shown.decided, Some(MeasurementVerdict::Reject));
    assert!(shown.resolved_at.is_some());
    let export: DeckExport = read(h.get(export_paths::EXPORT).await).await;
    assert_eq!(
        export.measurement_results.unwrap().items.pop(),
        Some(decided)
    );

    // 答えたあとの再送で、もう一度聞かない。結果の記録に答えは書かない。
    read::<MeasurementResult>(h.post(results, &few).await).await;
    assert!(open_asks(&h).await.is_empty());
    let file = std::fs::read_to_string(h.home.path().join("measurement-results.jsonl")).unwrap();
    assert!(!file.contains("\"ask\""), "{file}");
}

/// 同じ候補を計り直したら、前の判断待ちは失効する。ほかの候補と、ほかの付けた先のものは残る（#205）。
#[tokio::test]
async fn measuring_a_candidate_again_replaces_its_ask() {
    let h = harness();
    let track = MeasurementTarget::Track(h.state().await.tracks[0].track.id.clone());
    let idea = h.create_idea_for_project("速くする\n詳しく", "i1").await;
    let idea = MeasurementTarget::Idea(idea.id);
    let results = measurement_paths::MEASUREMENT_RESULTS;
    let keyed = |target: &MeasurementTarget, candidate: &str, key: &str| {
        let mut request = result(target, candidate, &[98.0; 3]);
        request.idempotency_key = IdempotencyKey(key.into());
        request
    };
    // 契約がないので、どれも人が決める。
    for (target, candidate, key) in [(&track, "a", "k1"), (&track, "b", "k2"), (&idea, "a", "k3")] {
        let request = keyed(target, candidate, key);
        read::<MeasurementResult>(h.post(results, &request).await).await;
    }
    let before = open_asks(&h).await;
    assert_eq!(before.len(), 3);
    let of = |key: &str, items: &[MeasurementResult]| {
        let at = ["k1", "k2", "k3", "k4", "k5"]
            .iter()
            .position(|k| *k == key);
        items[at.unwrap()].ask.clone()
    };
    let first = of("k1", &listed(&h).await).unwrap().attention;

    h.advance(60);
    let again = keyed(&track, "a", "k4");
    read::<MeasurementResult>(h.post(results, &again).await).await;
    let items = listed(&h).await;
    let second = of("k4", &items).unwrap();
    assert_eq!(second.status, AttentionStatus::Open);
    let old = of("k1", &items).unwrap();
    assert_eq!(
        (old.status, old.decided),
        (AttentionStatus::Dismissed, None)
    );
    let open = open_asks(&h).await;
    assert_eq!(open.len(), 3);
    let replaced = open.iter().find(|a| a.id == second.attention).unwrap();
    assert_eq!(replaced.replaces, Some(first));
    assert!(open.iter().any(|a| a.ask.contains("Idea「速くする」")));

    // 古い結果の再送は、新しい判断待ちに触らない。
    let resent = keyed(&track, "a", "k1");
    read::<MeasurementResult>(h.post(results, &resent).await).await;
    assert_eq!(open_asks(&h).await.len(), 3);

    // 契約を付けて計り直し、式で決まったら、聞かずに前の判断待ちを閉じる。
    let set = SetMeasurementContractRequest {
        target: track.clone(),
        contract: contract(),
    };
    let contracts = measurement_paths::MEASUREMENT_CONTRACTS;
    read::<AttachedMeasurement>(h.put(contracts, &set).await).await;
    let settled = keyed(&track, "a", "k5");
    let settled: MeasurementResult = read(h.post(results, &settled).await).await;
    assert_eq!(settled.verdict, MeasurementVerdict::Accept);
    let open = open_asks(&h).await;
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|a| a.id != second.attention));
}

/// 結果だけが残り、判断待ちを開く前に止まったときは、同じ鍵の再送で開く（#205）。
#[tokio::test]
async fn a_resend_opens_the_ask_that_a_crash_left_out() {
    let results = measurement_paths::MEASUREMENT_RESULTS;
    let h = harness();
    let before = MeasurementTarget::Track(h.state().await.tracks[0].track.id.clone());
    let mut kept: MeasurementResult =
        read(h.post(results, &result(&before, "a", &[1.0])).await).await;

    // 同じ結果の行だけがあり、判断待ちのない Deck。
    let after = harness();
    kept.target = MeasurementTarget::Track(after.state().await.tracks[0].track.id.clone());
    let request = result(&kept.target, "a", &[1.0]);
    let line = serde_json::json!({ "v": 1, "key": request.idempotency_key, "result": kept });
    let file = after.home.path().join("measurement-results.jsonl");
    std::fs::write(file, format!("{line}\n")).unwrap();
    assert_eq!(listed(&after).await[0].ask, None);
    read::<MeasurementResult>(after.post(results, &request).await).await;
    assert_eq!(open_asks(&after).await.len(), 1);
    assert!(listed(&after).await[0].ask.is_some());
}

/// 同じ候補の結果が同時に届いても、開いて残る判断待ちは最新の1つだけ（#205）。
#[tokio::test]
async fn results_that_arrive_together_leave_one_ask() {
    let h = harness();
    let target = MeasurementTarget::Track(h.state().await.tracks[0].track.id.clone());
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // 状態を読み続けて、記録のとちゅうで順番が入れ替わりやすくする。
        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                h.service.snapshot().unwrap();
            }
        });
        for round in 0..25 {
            let candidate = format!("c{round}");
            std::thread::scope(|scope| {
                for n in 0..3 {
                    let mut request = result(&target, &candidate, &[1.0]);
                    request.idempotency_key = IdempotencyKey(format!("{candidate}-{n}"));
                    let service = &h.service;
                    scope.spawn(move || service.record_measurement_result(request).unwrap());
                }
            });
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let mut latest = std::collections::BTreeMap::new();
    for item in listed(&h).await {
        latest.insert(item.candidate, item.ask);
    }
    // 先を越された前の結果は、聞かれないまま終わることもある。
    let latest = latest.into_values().map(|ask| ask.unwrap().attention);
    let mut latest: Vec<_> = latest.collect();
    let mut open: Vec<_> = open_asks(&h).await.into_iter().map(|a| a.id).collect();
    latest.sort();
    open.sort();
    assert_eq!(open, latest);
}

/// 計測の判断待ちは、新しい作業を止める数に入らず、夜も Deck は答えず、作業が終わるか Idea が消えると
/// 閉じる（#205）。
#[tokio::test]
async fn asks_hold_nothing_back_and_close_with_their_work() {
    let h = harness();
    let id = h.state().await.tracks[0].track.id.clone();
    let track = MeasurementTarget::Track(id.clone());
    let idea = h.create_idea_for_project("速くする", "i1").await;
    let on_idea = MeasurementTarget::Idea(idea.id.clone());
    let results = measurement_paths::MEASUREMENT_RESULTS;
    for (target, candidate) in [(&track, "a"), (&track, "b"), (&on_idea, "c")] {
        let request = result(target, candidate, &[1.0]);
        read::<MeasurementResult>(h.post(results, &request).await).await;
    }
    let pressure: deck_api::AttentionPressureResponse =
        read(h.get("/v2/attention-pressure?project=p").await).await;
    assert_eq!(pressure.metrics.open_count.value, Some(0));

    let night = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &night).await).await;
    h.advance(3600);
    h.service.tick_coordinators();
    assert_eq!(open_asks(&h).await.len(), 3);

    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("d")
    };
    read::<Track>(h.post(&format!("/v2/tracks/{id}"), &done).await).await;
    h.service.tick_coordinators();
    let left = open_asks(&h).await;
    assert_eq!(left.len(), 1);
    assert!(left[0].ask.contains("Idea「速くする」"));

    let path = format!("/v2/ideas/{}/delete", idea.id.0);
    assert!(h.post(&path, &()).await.status().is_success());
    assert!(open_asks(&h).await.is_empty());
    let asks: Vec<_> = listed(&h)
        .await
        .into_iter()
        .map(|r| r.ask.unwrap())
        .collect();
    assert!(asks.iter().all(|a| a.decided.is_none()), "{asks:?}");
}

/// Idea を消した直後に Deck が落ちたときや、計測の記録と重なったときに残った判断待ちは、定期整理が閉じる
/// （#971）。Idea のファイルが見えないだけ（置き場が外れた、空に見える）では、消されたことにしない（#1016）。
#[tokio::test]
async fn an_ask_left_behind_by_a_deleted_idea_closes_on_the_next_round() {
    let h = harness();
    let idea = h.create_idea_for_project("速くする", "i1").await;
    let kept = h.create_idea_for_project("軽くする", "i2").await;
    // 裏の下書きが、あとで動かすファイルを書き直さないように、終わるのを待つ。
    h.drafted(&idea.id).await;
    h.drafted(&kept.id).await;
    let results = measurement_paths::MEASUREMENT_RESULTS;
    for (id, candidate) in [(&idea.id, "a"), (&kept.id, "b")] {
        let target = MeasurementTarget::Idea(id.clone());
        let request = result(&target, candidate, &[1.0]);
        read::<MeasurementResult>(h.post(results, &request).await).await;
    }
    h.service.tick_coordinators();
    assert_eq!(open_asks(&h).await.len(), 2, "Idea があれば閉じない");

    let ideas = h.home.path().join("ideas");
    let away = h.home.path().join("ideas-away");
    std::fs::rename(&ideas, &away).unwrap();
    h.service.tick_coordinators();
    assert_eq!(open_asks(&h).await.len(), 2, "置き場が見えないだけ");
    std::fs::rename(&away, &ideas).unwrap();

    let file = format!("{}.md", idea.id.0);
    std::fs::rename(ideas.join(&file), h.home.path().join(&file)).unwrap();
    h.service.tick_coordinators();
    assert_eq!(open_asks(&h).await.len(), 2, "ファイルが見えないだけ");

    // 判断待ちを閉じる前に落ちたときと同じく、Idea を消した印だけがある状態にする。
    std::fs::create_dir_all(ideas.join(".deleted")).unwrap();
    std::fs::rename(
        h.home.path().join(&file),
        ideas.join(".deleted").join(&file),
    )
    .unwrap();
    h.service.tick_coordinators();
    let left = open_asks(&h).await;
    assert_eq!(left.len(), 1);
    assert!(left[0].ask.contains("Idea「軽くする」"));
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let gone = closed.items[0].display.as_ref().unwrap();
    assert_eq!(
        gone.answer_summary.as_deref(),
        Some("失効（Idea が消された）")
    );
}
