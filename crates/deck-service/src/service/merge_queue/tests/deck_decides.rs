//! Deck が利用者の代わりに判断待ちへ答える道（おやすみモードと、期限が来たときの推す案）と、bot の停止・保護（#773）。

use deck_agent::AgentError;
use deck_agent::fake::RuntimeCall;

use super::bot_send::*;
use super::*;
use crate::coordinator::GLOBAL_COORDINATOR;
use crate::service::bot_control::scope;
use crate::service::pause_record::{Blocked, Paused, PausedKind};

const NIGHT: i64 = 8 * 3600;

fn night(h: &Harness) {
    let until = Timestamp::from_unix_secs(T0 + NIGHT).unwrap();
    let on = SetOvernightRequest {
        on: true,
        until: Some(until),
    };
    h.service.set_overnight(on).unwrap();
}

fn item(id: &str, kind: AttentionKind) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id.into()),
        kind,
        status: AttentionStatus::Open,
        ask: "聞く".into(),
        options: vec!["作業を再開する".into(), "このままにする".into()],
        multi_select: false,
        recommended: None,
        work: None,
        session: Some(session()),
        permission: None,
        answer: None,
        created_at: Timestamp::from_unix_secs(T0).unwrap(),
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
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

fn permission(request: &str, tool: &str, preview: String) -> PermissionRequest {
    PermissionRequest {
        request_id: request.into(),
        tool_name: tool.into(),
        tool_use_id: None,
        block_id: None,
        input_preview: preview,
        truncation: None,
        blocked_path: None,
        cwd: None,
        approval: None,
    }
}

fn restart_ask() -> AttentionItem {
    let mut ask = item("restart-perm:permission:worker:1", AttentionKind::Decision);
    ask.replaces = Some(AttentionId("permission:worker:1".into()));
    ask
}

/// 作業のセッションが出した、読み取りだけの権限の確認。
fn cli_permission() -> AttentionItem {
    let mut ask = item("permission:worker:1", AttentionKind::Permission);
    ask.options = vec![];
    ask.risk = Some(RiskTier::Read);
    ask.permission = Some(permission("1", "Read", "{}".into()));
    ask
}

/// 作業 #1 のことを聞く、推す案があってやり直せる質問。
fn cloud_ask() -> AttentionItem {
    let mut ask = item("cloud-ask:t:1", AttentionKind::Decision);
    ask.session = None;
    ask.work = Some(WorkRef {
        project: project(),
        repo: repo(),
        issue: IssueNumber(1),
    });
    ask.recommended = Some(1);
    ask.risk = Some(RiskTier::ReversibleWrite);
    ask.high_impact = Some(false);
    ask
}

fn open(h: &Harness, ask: &AttentionItem) {
    record(h, DeckEvent::AttentionOpened(ask.clone()));
}

fn waiting(h: &Harness) -> Vec<AttentionItem> {
    lock(&h.service.inner).store.state().unwrap().open_attention
}

fn decide(h: &Harness) {
    let mut runtime = lock(&h.service.runtime);
    h.service.decide_overnight(runtime.as_mut());
}

fn expire(h: &Harness) {
    let mut runtime = lock(&h.service.runtime);
    h.service.expire_attention(runtime.as_mut());
}

fn answered(runtime: &Shared) -> usize {
    let fake = lock(&runtime.fake);
    fake.calls
        .iter()
        .filter(|call| matches!(call, RuntimeCall::AnswerPermission { .. }))
        .count()
}

/// サービスの再起動で止まり、前の実行のものになった作業。
fn stopped_by_restart() -> (Harness, Shared) {
    let (h, runtime) = sending();
    lock(&runtime.fake).close(&session()).unwrap();
    state(&h, SessionState::Unknown);
    (h, runtime)
}

/// 保護中のリポジトリの作業は、夜でも再開しない。問いは開いたまま残り、解けたら同じ夜に1回だけ再開する。
#[test]
fn a_stopped_session_of_a_protected_repository_is_not_resumed_at_night() {
    for held in [
        scope::repo_all("Example/Project-Deck"),
        scope::instance_all(),
    ] {
        let (h, runtime) = stopped_by_restart();
        let ask = restart_ask();
        open(&h, &ask);
        h.service.bot_test_exclusion(held, true);
        night(&h);
        let before = launches(&runtime);
        decide(&h);
        decide(&h);
        assert_eq!(sent(&runtime), Vec::<String>::new(), "保護中に再開した");
        assert_eq!(launches(&runtime), before, "保護中に起こし直した");
        assert_eq!(waiting(&h), std::slice::from_ref(&ask));
        assert!(h.service.overnight_decided_ids().is_empty());
        h.service.bot_test_clear_exclusions();
        decide(&h);
        decide(&h);
        assert_eq!(sent(&runtime).len(), 1);
        assert!(sent(&runtime)[0].contains("おやすみモード"));
        assert!(waiting(&h).is_empty());
    }
}

/// 起こし直しと送信の間に止まったら、送らない。問いは失われず、再開後の同じ夜に、もう一度選べる。
#[test]
fn a_pause_between_the_revival_and_the_message_keeps_the_ask() {
    let (h, runtime) = stopped_by_restart();
    open(&h, &restart_ask());
    night(&h);
    h.service.bot_test_pause_at("bot_send");
    decide(&h);
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert_eq!(sent(&runtime), Vec::<String>::new(), "停止後に送った");
    let left = waiting(&h);
    assert_eq!(left.len(), 1, "問いが失われた: {left:?}");
    assert!(!left[0].ask.contains("再開できませんでした"), "{left:?}");
    assert!(
        h.service.overnight_decided_ids().is_empty(),
        "決めたと数えた"
    );
    resume(&h);
    decide(&h);
    decide(&h);
    assert_eq!(sent(&runtime).len(), 1, "再開後に選び直せない");
    assert!(waiting(&h).is_empty());
}

/// 保護中のリポジトリの作業が出した権限の確認は、夜でも自動で許可しない。解けたら同じ夜に許可する。
#[test]
fn a_permission_of_a_protected_session_is_not_allowed_at_night() {
    let (h, runtime) = sending();
    state(&h, SessionState::WaitingPermission);
    open(&h, &cli_permission());
    h.service
        .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
    night(&h);
    decide(&h);
    decide(&h);
    assert_eq!(answered(&runtime), 0, "保護中に許可した");
    assert_eq!(waiting(&h).len(), 1);
    h.service.bot_test_clear_exclusions();
    decide(&h);
    assert_eq!(answered(&runtime), 1);
}

/// 保護中のリポジトリのことを聞く質問には、夜も期限のあとも推す案で答えない。解けたら答える。
#[test]
fn a_question_about_a_protected_repository_is_not_answered_by_the_deck() {
    for by_night in [true, false] {
        let (h, _) = sending();
        let mut ask = cloud_ask();
        if by_night {
            night(&h);
        } else {
            ask.deadline = Some(Timestamp::from_unix_secs(T0).unwrap());
            ask.on_timeout = TimeoutDefault::Proceed;
        }
        open(&h, &ask);
        h.service
            .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
        decide(&h);
        expire(&h);
        assert_eq!(waiting(&h).len(), 1, "夜={by_night}: 保護中に答えた");
        h.service.bot_test_clear_exclusions();
        decide(&h);
        expire(&h);
        assert!(waiting(&h).is_empty(), "夜={by_night}: 解けても答えない");
    }
}

fn dot_write(write: &serde_json::Value) -> AttentionItem {
    let mut ask = item("dot-write:1", AttentionKind::Permission);
    ask.options = vec![];
    ask.session = None;
    ask.risk = Some(RiskTier::Irreversible);
    ask.permission = Some(permission(GLOBAL_COORDINATOR, "x", write.to_string()));
    ask
}

/// 保護中のリポジトリに書く bot の頼みは、夜に試さない。試すと保護で断られ、同じ夜にはもう選べなくなる。
#[test]
fn a_bot_write_to_a_protected_repository_is_kept_for_later_the_same_night() {
    let (h, _) = sending();
    open(
        &h,
        &dot_write(&serde_json::json!({
            "op": "create_issue", "project": project(), "repo": repo(), "title": "t", "body": "b",
        })),
    );
    h.service
        .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
    night(&h);
    decide(&h);
    assert_eq!(waiting(&h).len(), 1);
    h.service.bot_test_clear_exclusions();
    decide(&h);
    assert_eq!(waiting(&h), [], "解けても選べない");
}

fn answer(h: &Harness, id: &AttentionId, answer: AttentionAnswer) -> Result<(), ApiError> {
    let request = AnswerRequest {
        answer,
        idempotency_key: IdempotencyKey(format!("user-{}", id.0)),
        approval: None,
    };
    h.service.answer_attention(id, request).map(|_| ())
}

fn told_unconfirmed(h: &Harness) -> usize {
    let query = TimelineQuery {
        before: None,
        limit: 100,
    };
    let page = lock(&h.service.inner).store.timeline(&query).unwrap();
    page.entries
        .iter()
        .filter(|entry| entry.summary.contains("届いたか分からない"))
        .count()
}

/// 再開の文が届いたか分からないときは、問いを出し直さず（選び直すと2回届く）、会話を見るよう1行で知らせる。利用者が
/// 選んだときも、おやすみモードが選んだときも同じ。
#[test]
fn an_unconfirmed_resume_is_told_and_not_offered_again() {
    for by_user in [true, false] {
        let (h, runtime) = stopped_by_restart();
        let ask = restart_ask();
        open(&h, &ask);
        *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
        if by_user {
            let choice = AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0],
                edits: None,
                reason: None,
            });
            let error = answer(&h, &ask.id, choice).unwrap_err();
            assert!(error.message.contains("届いたかは分からない"), "{error:?}");
        } else {
            night(&h);
            decide(&h);
            decide(&h);
        }
        assert_eq!(waiting(&h), [], "利用者={by_user}: 出し直した");
        assert!(sent(&runtime).is_empty(), "利用者={by_user}: 送り直した");
        assert_eq!(told_unconfirmed(&h), 1, "利用者={by_user}");
    }
}

fn report(h: &Harness) {
    let mut runtime = lock(&h.service.runtime);
    h.service.report_interrupted_workers(runtime.as_mut());
}

/// 再起動でターンの途中に止まった作業。`dot` なら統括 dot の worker、そうでなければ Deck が自動で始めたもの。
fn interrupted(dot: bool) -> (Harness, Shared) {
    let (h, runtime) = stopped_by_restart();
    if dot {
        h.service
            .assign_worker(&session(), &CoordinatorId(GLOBAL_COORDINATOR.into()));
    } else {
        super::withdraw::track(&h, "auto", None, Column::InProgress);
        let state = lock(&h.service.inner).store.state().unwrap();
        let mut track = state.tracks.into_iter().find(|t| t.id.0 == "auto").unwrap();
        track.auto_start = Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: h.service.clock.now(),
                session: Some(session()),
                error: None,
            }),
        });
        record(&h, DeckEvent::TrackUpdated(track));
    }
    lock(&h.service.dot_workers).record_interrupted(vec![session()], vec![]);
    (h, runtime)
}

fn handling(h: &Harness) -> Option<RestartHandling> {
    let state = lock(&h.service.inner).store.state().unwrap();
    let mut sessions = state.sessions.into_iter();
    sessions.find(|s| s.id == session())?.restart_handling
}

/// `session` の作業へ渡した、続きを頼む文の数と、統括 dot へ渡した知らせ。
fn asked_and_told(runtime: &Shared) -> (usize, Vec<String>) {
    let mut told = sent(runtime);
    let before = told.len();
    told.retain(|text| text != crate::service::revive::RESUME_TEXT);
    (before - told.len(), told)
}

/// 保護中のリポジトリの中断した作業は、失敗と知らせず、捨てず、解けたあとに1回だけ続きを頼む。頼む直前に止まったときも
/// 同じ。
#[test]
fn an_interrupted_work_of_a_protected_repository_is_continued_after_the_protection() {
    for dot in [true, false] {
        for races in [true, false] {
            let what = format!("dot={dot} 直前に停止={races}");
            let (h, runtime) = interrupted(dot);
            if races {
                h.service.bot_test_pause_at("bot_send");
            } else {
                h.service
                    .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
            }
            report(&h);
            assert_eq!(asked_and_told(&runtime), (0, vec![]), "{what}");
            assert_eq!(handling(&h), None, "{what}");
            assert!(
                lock(&h.service.dot_workers).is_recorded(&session()),
                "{what}"
            );
            if races {
                assert!(!h.service.bot_running(), "境界に当たっていない");
                resume(&h);
            } else {
                h.service.bot_test_clear_exclusions();
            }
            report(&h);
            report(&h);
            assert_eq!(asked_and_told(&runtime), (1, vec![]), "{what}");
            assert_eq!(
                handling(&h).unwrap().action,
                RestartAction::Resumed,
                "{what}"
            );
        }
    }
}

/// 保護が解けるのを待つ間に、利用者がその作業を自分で進めるか終わらせていたら、古い「続き」を頼まず、頼めなかったとも
/// 知らせない。
#[test]
fn an_interrupted_work_that_the_user_took_over_is_not_continued_later() {
    for dot in [true, false] {
        for closes in [true, false] {
            let what = format!("dot={dot} 終わらせた={closes}");
            let (h, runtime) = interrupted(dot);
            h.service
                .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
            report(&h);
            if closes {
                h.service.close_session(&session()).unwrap();
            } else {
                user_says(&h, "こう直して");
            }
            h.service.bot_test_clear_exclusions();
            report(&h);
            report(&h);
            let (asked, told) = asked_and_told(&runtime);
            assert_eq!(asked, 0, "{what}: 続きを頼んだ");
            assert_eq!(told.len(), usize::from(!closes), "{what}: {told:?}");
            assert!(
                !lock(&h.service.dot_workers).is_recorded(&session()),
                "{what}"
            );
        }
    }
}

/// 停止で開き直した「作業を再開するか」の問いは、利用者がその会話を進めたら閉じ、再開のあとに答えない。
#[test]
fn a_reopened_ask_is_closed_once_the_user_moves_the_conversation() {
    let (h, runtime) = stopped_by_restart();
    open(&h, &restart_ask());
    night(&h);
    h.service.bot_test_pause_at("bot_send");
    decide(&h);
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert_eq!(waiting(&h).len(), 1);
    user_says(&h, "こう直して");
    assert_eq!(waiting(&h), []);
    resume(&h);
    decide(&h);
    assert_eq!(sent(&runtime), ["こう直して"]);
}

fn user_says(h: &Harness, text: &str) {
    let request = deck_api::SendRequest {
        text: text.into(),
        interrupt: false,
        idempotency_key: IdempotencyKey(format!("say-{text}")),
        attachments: vec![],
    };
    h.service.send_message(&session(), request, false).unwrap();
}

/// 続きが届いたか分からないときは、頼めなかったと知らせない（dot が頼み直すと2回届く）。
#[test]
fn an_unconfirmed_continuation_is_not_reported_as_a_failure() {
    for dot in [true, false] {
        let (h, runtime) = interrupted(dot);
        *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
        report(&h);
        report(&h);
        let (asked, told) = asked_and_told(&runtime);
        assert_eq!((asked, told.len()), (0, usize::from(dot)));
        assert!(
            told.iter()
                .all(|text| text.contains("届いたか分かりません")),
            "{told:?}"
        );
        let handling = handling(&h).unwrap();
        assert!(
            handling.reason.contains("届いたか分からない"),
            "{handling:?}"
        );
        assert_eq!(told_unconfirmed(&h), 1);
    }
}

/// 保護で送らなかった dot の指示では、その作業の節目の知らせ先を変えない。
#[test]
fn a_held_instruction_does_not_change_who_is_told_about_the_work() {
    let other = CoordinatorId("project-other".into());
    for before in [None, Some(other)] {
        let (h, runtime) = sending();
        if let Some(dot) = &before {
            h.service.assign_worker(&session(), dot);
        }
        let ask = dot_write(&serde_json::json!({
            "op": "send_message", "session": session(), "text": "続けて",
        }));
        open(&h, &ask);
        h.service
            .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
        let allow = || {
            AttentionAnswer::Allow(AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            })
        };
        let refused = answer(&h, &ask.id, allow()).unwrap_err();
        assert!(refused.message.contains("scope_held"), "{refused:?}");
        let owner = || lock(&h.service.dot_workers).dot_of(&session());
        assert_eq!(owner(), before);
        h.service.bot_test_clear_exclusions();
        answer(&h, &ask.id, allow()).unwrap();
        assert!(sent(&runtime).contains(&"続けて".to_owned()));
        assert_eq!(owner().unwrap().0, GLOBAL_COORDINATOR);
    }
}

/// dot の指示が届いたか分からないときは、行ったものとして承認待ちを閉じ、送り直さず、会話を見て確かめるよう dot に
/// 知らせる。
#[test]
fn an_unconfirmed_instruction_closes_its_approval_and_tells_the_dot() {
    let (h, runtime) = sending();
    let ask = dot_write(&serde_json::json!({
        "op": "send_message", "session": session(), "text": "続けて",
    }));
    open(&h, &ask);
    *lock(&runtime.fail_send) = Some(AgentError::DeliveryUnknown);
    let allow = || {
        AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        })
    };
    let first = answer(&h, &ask.id, allow());
    assert_eq!(waiting(&h), [], "開いたまま残った");
    first.unwrap();
    let told = sent(&runtime);
    let told: Vec<_> = told
        .iter()
        .filter(|t| t.contains("承認を頼んだ操作の結果"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    for word in ["届いたか分かりません", "read_session"] {
        assert!(told[0].contains(word), "{}", told[0]);
    }
    assert!(!told[0].contains("行いました"), "{}", told[0]);
    // もう一度許可しても、夜になっても、送らない。
    assert!(
        answer(
            &h,
            &ask.id,
            AttentionAnswer::Deny(DenyAnswer {
                message: "x".into()
            })
        )
        .is_err()
    );
    night(&h);
    decide(&h);
    assert!(!sent(&runtime).contains(&"続けて".to_owned()));
}

/// 許可する直前に止まったら、許可しない。試したとも数えず、再開後の同じ夜に許可する。
#[test]
fn a_pause_right_before_a_permission_is_allowed_leaves_it_open() {
    let (h, runtime) = sending();
    state(&h, SessionState::WaitingPermission);
    open(&h, &cli_permission());
    night(&h);
    h.service.bot_test_pause_at("overnight_answer");
    decide(&h);
    assert!(!h.service.bot_running(), "境界に当たっていない");
    assert_eq!(answered(&runtime), 0, "停止後に許可した");
    assert!(h.service.overnight_decided_ids().is_empty());
    resume(&h);
    decide(&h);
    assert_eq!(answered(&runtime), 1, "再開後に選べない");
}

/// 版の切り替えで一時停止した作業（#1237）。
fn paused(dot: bool) -> (Harness, Shared) {
    let (h, runtime) = stopped_by_restart();
    if dot {
        h.service
            .assign_worker(&session(), &CoordinatorId(GLOBAL_COORDINATOR.into()));
    }
    lock(&h.service.dot_workers).add_paused(Paused::new(
        session(),
        h.service.clock.now(),
        h.service.bot_boot_generation(),
        PausedKind::Turn,
    ));
    (h, runtime)
}

fn asks(h: &Harness) -> bool {
    lock(&h.service.dot_workers).asks(&session())
}

fn continue_once(h: &Harness) {
    let mut runtime = lock(&h.service.runtime);
    h.service.deliver_queued(runtime.as_mut());
}

/// リポジトリの保護が止めるのは bot なので、bot の作業は解けるまで残し、手動の作業には続きを頼む。待つ間も、ほかの
/// Track の自動の開始は止めない。
#[test]
fn protection_holds_the_continuation_of_bot_work_only() {
    for dot in [true, false] {
        let (h, runtime) = paused(dot);
        h.service
            .bot_test_exclusion(scope::repo_all("example/project-deck"), true);
        assert!(h.service.continuations_wait());
        continue_once(&h);
        assert_eq!(sent(&runtime).len(), usize::from(!dot), "dot={dot}");
        assert!(!h.service.continuations_wait());
        assert!(asks(&h), "返事が来るまで残す");
        h.service.bot_test_clear_exclusions();
        continue_once(&h);
        continue_once(&h);
        let sent = sent(&runtime);
        assert_eq!(sent.len(), 1, "dot={dot}: {sent:?}");
        assert!(sent[0].contains("続きを進めてください"));
        let marked = !lock(&runtime.marks).is_empty();
        assert_eq!(marked, dot, "手動の作業は bot の停止の対象に入れない");
    }
}

/// チェックポイントへ戻している間は待つ。
#[test]
fn a_continuation_waits_while_the_folder_is_being_restored() {
    let (h, runtime) = paused(false);
    let dir = std::path::PathBuf::from("/tmp");
    lock(&h.service.restoring).insert(dir.clone());
    continue_once(&h);
    assert_eq!(sent(&runtime), Vec::<String>::new());
    assert!(asks(&h));
    lock(&h.service.restoring).remove(&dir);
    continue_once(&h);
    assert_eq!(sent(&runtime).len(), 1);
}

/// 頼む前に Track が終わっていれば、頼まない。Track のない作業と、まだ終わっていない Track の作業は、PR が merge
/// 済みでも、次の段があるかもしれないので頼む。
#[test]
fn a_continuation_is_dropped_only_when_every_track_is_done() {
    for (column, asked) in [
        (None, true),
        (Some(Column::InProgress), true),
        (Some(Column::Done), false),
    ] {
        let (h, runtime) = paused(false);
        if let Some(column) = column {
            super::withdraw::track(&h, "t", None, column);
            let bound = WorkBinding {
                target: BindingTarget::Track(TrackId("t".into())),
                session: session(),
            };
            record(&h, DeckEvent::BindingAdded(bound));
        }
        continue_once(&h);
        assert_eq!(sent(&runtime).len(), usize::from(asked), "{column:?}");
        assert_eq!(asks(&h), asked, "{column:?}");
        continue_once(&h);
        assert_eq!(asks(&h), asked, "{column:?}: また記録した");
    }
}

/// 続きを待つ間は、見張りには動いているものとして見せる。相手がターンの途中なら、固まったときに見つけられるように
/// そのまま見せる。知らせを添えるだけの記録は、終わった扱いも妨げない。
#[test]
fn a_waiting_continuation_is_not_a_stall() {
    let (h, _runtime) = paused(false);
    let shown = |h: &Harness| {
        let mut state = lock(&h.service.inner).store.state().unwrap();
        h.service.show_paused_as_moving(&mut state);
        state
            .sessions
            .iter()
            .find(|s| s.id == session())
            .unwrap()
            .state
    };
    let change = |edit: fn(&mut Paused)| {
        lock(&h.service.dot_workers).change_paused(&session(), |entry| {
            edit(entry);
            true
        });
    };
    assert_eq!(shown(&h), SessionState::Queued);
    assert!(lock(&h.service.dot_workers).is_recorded(&session()));
    change(|entry| entry.blocked = Some(Blocked::Busy));
    assert_eq!(shown(&h), SessionState::Unknown);
    change(|entry| {
        entry.blocked = None;
        entry.stopped_by_other();
    });
    assert_eq!(shown(&h), SessionState::Unknown);
    assert!(!lock(&h.service.dot_workers).is_recorded(&session()));
}

/// #1186：続きを頼む文が順番を待っている間に利用者が進めたら、その文は渡さない。
#[test]
fn a_waiting_resume_is_dropped_once_the_user_moves_on() {
    let (h, runtime) = sending();
    state(&h, SessionState::Working);
    {
        let mut runtime = lock(&h.service.runtime);
        h.service
            .bot_send_to_session(
                runtime.as_mut(),
                &session(),
                crate::service::revive::RESUME_TEXT,
                &[],
            )
            .unwrap();
    }
    user_says(&h, "こう直して");
    state(&h, SessionState::Idle);
    continue_once(&h);
    state(&h, SessionState::Idle);
    continue_once(&h);
    assert_eq!(sent(&runtime), ["こう直して"]);
}

/// 続きを待つ作業の Track を、見張りは「作業が動いていない」と知らせない。待つものがなくなれば知らせる。
#[test]
fn the_watch_does_not_report_a_track_that_waits_for_its_continuation() {
    let (h, _runtime) = paused(false);
    super::withdraw::track(&h, "t", None, Column::InProgress);
    let bound = WorkBinding {
        target: BindingTarget::Track(TrackId("t".into())),
        session: session(),
    };
    record(&h, DeckEvent::BindingAdded(bound));
    let watch = || {
        for _ in 0..8 {
            h.clock.0.fetch_add(5 * 60, Ordering::SeqCst);
            h.service.watch_stalls().unwrap();
        }
        let told = |a: &AttentionItem| a.id.0.starts_with("stall:");
        waiting(&h).iter().filter(|a| told(a)).count()
    };
    assert_eq!(watch(), 0);
    h.service.forget_paused(&session());
    assert_eq!(watch(), 1);
}
