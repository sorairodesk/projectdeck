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
