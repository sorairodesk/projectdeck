//! 判断の説明パック（#246、設計書 v2.9 §3・§10）の保存の確かめ。
//!
//! 厳格範囲（明示 ON の区分に登録された通常の Open）の試験は、ビルド機能
//! `decision_explanation_ordinary_enrollment` を付けたときだけ走る（既定の構成では、ON を断ることを確かめる）。
//!
//! ```text
//! cargo test -p deck-store --test decision_explanation
//! cargo test -p deck-store --test decision_explanation --features decision_explanation_ordinary_enrollment
//! ```

use deck_api::*;
use deck_store::{
    AttentionClosureTag, AttentionEnrollment, ClosureCause, DecisionExplanationStore,
    DecisionPackCommit, DecisionScopeUpdate, DeckStore, EnrollmentIssuer, IdempotentResponse,
    SqliteStore, StoreError, StoreLocation, StoreWrite,
};
use rusqlite::Connection;

/// 説明パックの移行の版。移行の番号を変えるときはここだけ直す。
const EXPLANATION_VERSION: usize = 43;
/// 説明パックの移行の直前の版（これを知らない前の版のコード）。
const BEFORE_EXPLANATION: usize = EXPLANATION_VERSION - 1;
/// 区分を ON にしていない保存先が書く「読める最も古い版」。
const OLDEST_READER: u32 = 22;

fn at(n: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400 + n).unwrap()
}

struct Fixture {
    store: SqliteStore,
    dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut store = SqliteStore::open(location).unwrap();
    store
        .commit(
            at(0),
            vec![DeckEvent::ProjectUpdated(ProjectSummary {
                active: true,
                icon_version: None,
                id: ProjectId("p".into()),
                name: "企画".into(),
                column: Column::InProgress,
                priority: None,
                tags: vec![],
                kinds: vec![],
                tone: None,
                hue: None,
                repos: vec![],
                updated_at: None,
            })],
        )
        .unwrap();
    Fixture { store, dir }
}

impl Fixture {
    fn raw(&self) -> Connection {
        Connection::open(self.dir.path().join("deck.sqlite3")).unwrap()
    }

    fn count(&self, table: &str) -> i64 {
        self.raw()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn min_reader(&self) -> u32 {
        self.raw()
            .query_row(
                "SELECT min_reader FROM deck_compat WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn location(&self) -> StoreLocation {
        StoreLocation {
            database: self.dir.path().join("deck.sqlite3"),
            backup_dir: self.dir.path().join("backups"),
        }
    }

    /// 説明パックの移行を知らない前の版のコードで開く。
    #[cfg(feature = "decision_explanation_ordinary_enrollment")]
    fn open_as_previous_version(&self) -> Result<SqliteStore, StoreError> {
        SqliteStore::create_up_to_version(self.location(), BEFORE_EXPLANATION)
    }

    fn status(&self, id: &str) -> AttentionStatus {
        self.store
            .attention(&AttentionId(id.into()))
            .unwrap()
            .status
    }
}

fn project() -> ProjectId {
    ProjectId("p".into())
}

fn item(id: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId(id.into()),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: "どれにするか".into(),
        options: vec!["A".into(), "B".into()],
        multi_select: false,
        recommended: Some(0),
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: at(1),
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

fn aid(id: &str) -> AttentionId {
    AttentionId(id.into())
}

fn choose(id: &str, index: u32) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: aid(id),
        status: AttentionStatus::Answered,
        answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![index],
            edits: None,
            reason: None,
        })),
        resolved_at: at(10),
        resolution: None,
    })
}

#[cfg(feature = "decision_explanation_ordinary_enrollment")]
fn presentation(id: &str, ask: &str) -> DecisionPresentation {
    DecisionPresentation {
        presentation_id: String::new(),
        judgment_id: aid(id),
        project_id: project(),
        scope: DecisionScope::OrdinaryAnswerAttention,
        presented_at: at(1),
        snapshot: DecisionSnapshot {
            model_version: 1,
            ask: ask.into(),
            options: vec![
                PresentedOption {
                    key: "opt-a".into(),
                    label: "A".into(),
                },
                PresentedOption {
                    key: "opt-b".into(),
                    label: "B".into(),
                },
            ],
            multi_select: false,
            recommended_key: Some("opt-a".into()),
            recommendation_basis: None,
            risk: None,
            reversibility: None,
            deadline: None,
            premise: None,
            missing: vec![],
        },
        materials: vec![DecisionMaterial {
            material_id: "m1".into(),
            origin: "attention".into(),
            kind: "premise".into(),
            stable_id: id.into(),
            version: Some("1".into()),
            version_absent_reason: None,
            fetched_at: Some(at(1)),
            status: "fetched".into(),
            excerpt: "前提の要約".into(),
            excerpt_hash: "forged".into(),
        }],
        session_refs: vec![],
        redaction: RedactionRecord {
            ruleset_id: "test".into(),
            ruleset_version: 1,
            replacements: vec![],
            missing: vec![],
            truncated: vec![],
        },
        presentation_hash: String::new(),
    }
}

#[cfg(feature = "decision_explanation_ordinary_enrollment")]
fn dismiss(id: &str, reason: Option<&str>) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: aid(id),
        status: AttentionStatus::Dismissed,
        answer: Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: reason.map(str::to_string),
        })),
        resolved_at: at(10),
        resolution: None,
    })
}

fn timeline() -> DeckEvent {
    DeckEvent::TimelineAppended(TimelineEntry {
        rev: Rev(0),
        at: at(0),
        kind: TimelineKind::SessionStarted,
        summary: "後ろに足した出来事".into(),
        work: None,
        session: None,
    })
}

fn enrolling(id: &str, generation: i64) -> StoreWrite {
    StoreWrite {
        events: vec![DeckEvent::AttentionOpened(item(id))],
        attention_enrollments: vec![AttentionEnrollment {
            event_index: 0,
            judgment_id: aid(id),
            issuer: EnrollmentIssuer::DotAsk,
            project: project(),
            scope: DecisionScope::OrdinaryAnswerAttention,
            generation,
        }],
        ..StoreWrite::default()
    }
}

fn tag(index: usize, id: &str, cause: ClosureCause) -> AttentionClosureTag {
    AttentionClosureTag {
        event_index: index,
        judgment_id: aid(id),
        cause,
    }
}

fn answer_write(events: Vec<DeckEvent>, key: &str, tags: Vec<AttentionClosureTag>) -> StoreWrite {
    StoreWrite {
        events,
        response: Some(IdempotentResponse {
            key: IdempotencyKey(key.into()),
            response: "{}".into(),
        }),
        attention_closures: tags,
        ..StoreWrite::default()
    }
}

fn commit(
    id: &str,
    presentation_id: &str,
    op: &str,
    revision: i64,
    key: &str,
) -> DecisionPackCommit {
    DecisionPackCommit {
        judgment_id: aid(id),
        pack_id: format!("pack-{id}"),
        presentation_id: presentation_id.into(),
        expected_scope_revision: revision,
        project: project(),
        scope: DecisionScope::OrdinaryAnswerAttention,
        principal_ref: Some("principal-1".into()),
        operation: op.into(),
        edits: None,
        answer_text: None,
        reason: None,
        response_key: IdempotencyKey(key.into()),
    }
}

// ---- どちらの構成でも成り立つこと ----

#[test]
fn v43_adds_only_the_first_release_tables() {
    let f = fixture();
    let raw = f.raw();
    let tables: Vec<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'decision_%'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut expected = vec![
        "decision_answer_deliveries",
        "decision_closure_causes",
        "decision_explanation_corrections",
        "decision_explanation_packs",
        "decision_explanation_receipts",
        "decision_explanation_scopes",
        "decision_presentations",
        "decision_scope_enrollments",
    ];
    // 後続版の補助原因の表は、初版の移行に含めない。
    let mut found: Vec<&str> = tables.iter().map(String::as_str).collect();
    found.sort_unstable();
    expected.sort_unstable();
    assert_eq!(found, expected);
    assert!(!tables.iter().any(|t| t == "decision_aux_closure_causes"));
    // 区分を ON にするまでは、前の版を締め出さない。
    assert_eq!(f.min_reader(), OLDEST_READER);
    // 新規の設定は全部 OFF（行なし）。
    assert!(f.store.decision_scopes(&project()).unwrap().is_empty());
}

/// 区分を ON にしていない保存先は、説明パックの移行を知らない前の版でも開け、書けて、新しい版で
/// 開き直しても残る。
#[test]
fn the_previous_version_opens_and_writes_a_store_whose_scopes_were_never_enabled() {
    let mut f = fixture();
    f.store
        .commit(at(1), vec![DeckEvent::AttentionOpened(item("a1"))])
        .unwrap();
    let location = f.location();
    let _keep_dir = f.dir;
    drop(f.store);
    let mut previous =
        SqliteStore::create_up_to_version(location.clone(), BEFORE_EXPLANATION).unwrap();
    previous.commit(at(2), vec![choose("a1", 0)]).unwrap();
    drop(previous);

    let reopened = SqliteStore::open(location).unwrap();
    assert_eq!(
        reopened.attention(&aid("a1")).unwrap().status,
        AttentionStatus::Answered,
        "前の版の書込みが新しい版で開き直しても残る"
    );
}

/// 区分を最後に変えた版は、一度も変えていない保存先と、表のない旧い版の保存先では「ない」。
#[test]
fn the_last_scope_change_is_absent_without_a_change_or_a_table() {
    let f = fixture();
    assert_eq!(f.store.decision_scopes_changed_rev().unwrap(), None);

    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let previous = SqliteStore::create_up_to_version(location, BEFORE_EXPLANATION).unwrap();
    assert_eq!(previous.decision_scopes_changed_rev().unwrap(), None);
}

/// 説明パックの移行の前の版で作った保存先は、表がなくても今までどおり読み書きできる。
#[test]
fn a_store_from_before_the_migration_reads_and_writes_without_the_tables() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut store = SqliteStore::create_up_to_version(location, BEFORE_EXPLANATION).unwrap();
    store
        .commit(at(1), vec![DeckEvent::AttentionOpened(item("a1"))])
        .unwrap();
    store.commit(at(2), vec![choose("a1", 0)]).unwrap();
    assert_eq!(
        store.attention(&aid("a1")).unwrap().status,
        AttentionStatus::Answered
    );
    assert!(store.decision_explained(&[aid("a1")]).unwrap().is_empty());
    assert_eq!(store.decision_closure_cause_of(&aid("a1")).unwrap(), None);
    assert!(store.pending_answer_deliveries().unwrap().is_empty());
    store.mark_answer_delivered(&aid("a1"), at(3)).unwrap();
}

#[test]
fn closures_outside_the_scope_stay_untouched_and_write_no_auxiliary_rows() {
    let mut f = fixture();
    f.store
        .commit(at(1), vec![DeckEvent::AttentionOpened(item("a1"))])
        .unwrap();
    // 登録のない判断待ちは、タグなしで従来どおり閉じる。
    f.store.commit(at(2), vec![choose("a1", 0)]).unwrap();
    assert_eq!(f.status("a1"), AttentionStatus::Answered);
    assert_eq!(f.count("decision_closure_causes"), 0);
    assert_eq!(f.count("decision_explanation_packs"), 0);

    // 区分外に誤って補助タグが来ても、除外して閉鎖を続ける（原因は保存しない）。
    f.store
        .commit(at(3), vec![DeckEvent::AttentionOpened(item("a2"))])
        .unwrap();
    f.store
        .write(
            at(4),
            answer_write(
                vec![choose("a2", 1)],
                "k-aux",
                vec![tag(0, "a2", ClosureCause::Overnight)],
            ),
        )
        .unwrap();
    assert_eq!(f.status("a2"), AttentionStatus::Answered);
    assert_eq!(
        f.count("decision_closure_causes"),
        0,
        "区分外閉鎖で補助書込みは0件"
    );

    // 区分外に Some のパックは付けられない。
    f.store
        .commit(at(5), vec![DeckEvent::AttentionOpened(item("a3"))])
        .unwrap();
    let refused = f.store.write_with_records(
        at(6),
        answer_write(
            vec![choose("a3", 0)],
            "k-pack",
            vec![tag(0, "a3", ClosureCause::UserAnswer)],
        ),
        &[],
        Some(commit("a3", "pres-x", "approve", 1, "k-pack")),
    );
    assert!(matches!(refused, Err(StoreError::Conflict(_))));
    assert_eq!(f.status("a3"), AttentionStatus::Open);
}

#[test]
fn a_tag_that_does_not_match_the_batch_is_dropped_outside_the_scope() {
    let mut f = fixture();
    f.store
        .commit(at(1), vec![DeckEvent::AttentionOpened(item("a1"))])
        .unwrap();
    // 添字が別の出来事を指していても、区分外なら閉鎖は続ける。
    f.store
        .write(
            at(2),
            answer_write(
                vec![timeline(), choose("a1", 0)],
                "k",
                vec![tag(0, "a1", ClosureCause::Overnight)],
            ),
        )
        .unwrap();
    assert_eq!(f.status("a1"), AttentionStatus::Answered);
    assert_eq!(f.count("decision_closure_causes"), 0);
}

#[cfg(not(feature = "decision_explanation_ordinary_enrollment"))]
mod without_the_build_feature {
    use super::*;

    #[test]
    fn turning_a_scope_on_is_refused() {
        let mut f = fixture();
        let refused = f.store.set_decision_scopes(
            &project(),
            &[DecisionScopeUpdate {
                scope: DecisionScope::OrdinaryAnswerAttention,
                enabled: true,
                expected_revision: 0,
            }],
            at(1),
        );
        assert!(
            matches!(refused, Err(StoreError::Conflict(_))),
            "{refused:?}"
        );
        assert!(f.store.decision_scopes(&project()).unwrap().is_empty());
        const { assert!(!deck_store::ENROLLMENT_BUILD) };
    }

    #[test]
    fn registering_an_open_is_refused_and_nothing_is_written() {
        let mut f = fixture();
        let refused = f.store.write(at(1), enrolling("a1", 1));
        assert!(matches!(refused, Err(StoreError::Conflict(_))));
        assert_eq!(f.count("decision_scope_enrollments"), 0);
        // Open も残らない（登録と Open は同じトランザクション）。
        assert!(f.store.attention(&aid("a1")).is_err());
    }

    #[test]
    fn an_on_row_in_an_existing_database_does_not_start_enforcement() {
        let mut f = fixture();
        // 手でON行と登録を入れても、featureなしのビルドは強制しない。
        f.store
            .commit(at(1), vec![DeckEvent::AttentionOpened(item("a1"))])
            .unwrap();
        let raw = f.raw();
        raw.execute(
            "INSERT INTO decision_explanation_scopes VALUES ('p','ordinary_answer_attention',1,1,1,0,1)",
            [],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO decision_scope_enrollments VALUES ('a1','p','ordinary_answer_attention',1,'dot_ask',1,0)",
            [],
        )
        .unwrap();
        assert!(
            !f.store
                .decision_enrollment(&aid("a1"))
                .unwrap()
                .unwrap()
                .strict
        );
        // タグなしでも閉じられる。
        f.store.commit(at(2), vec![choose("a1", 0)]).unwrap();
        assert_eq!(f.status("a1"), AttentionStatus::Answered);
    }
}

// ---- 厳格範囲（有効化ビルド） ----

#[cfg(feature = "decision_explanation_ordinary_enrollment")]
mod strict {
    use super::*;
    use deck_store::PackLookup;

    fn enable(f: &mut Fixture, expected: i64) -> deck_store::DecisionScopeRow {
        f.store
            .set_decision_scopes(
                &project(),
                &[DecisionScopeUpdate {
                    scope: DecisionScope::OrdinaryAnswerAttention,
                    enabled: true,
                    expected_revision: expected,
                }],
                at(1),
            )
            .unwrap();
        f.store.decision_scopes(&project()).unwrap().remove(0)
    }

    fn disable(f: &mut Fixture, expected: i64) {
        f.store
            .set_decision_scopes(
                &project(),
                &[DecisionScopeUpdate {
                    scope: DecisionScope::OrdinaryAnswerAttention,
                    enabled: false,
                    expected_revision: expected,
                }],
                at(1),
            )
            .unwrap();
    }

    /// ON にして、登録つきの Open と提示版を作る。（設定の revision、提示版 ID）を返す。
    fn ready(f: &mut Fixture, id: &str) -> (i64, String) {
        let setting = enable(f, 0);
        f.store
            .write(at(2), enrolling(id, setting.generation))
            .unwrap();
        let saved = f
            .store
            .save_presentation(presentation(id, "どれにするか"), at(3))
            .unwrap();
        (setting.revision, saved.presentation_id)
    }

    fn answer_with_pack(
        f: &mut Fixture,
        id: &str,
        pres: &str,
        revision: i64,
        key: &str,
    ) -> Result<Rev, StoreError> {
        // 閉鎖のあとに別の出来事を足して、バッチ末尾の rev と閉鎖 rev を別にする。
        f.store.write_with_records(
            at(10),
            answer_write(
                vec![choose(id, 1), timeline()],
                key,
                vec![tag(0, id, ClosureCause::UserAnswer)],
            ),
            &[],
            Some(commit(id, pres, "approve", revision, key)),
        )
    }

    #[test]
    fn enabling_bumps_the_generation_and_checks_the_revision() {
        let mut f = fixture();
        let first = enable(&mut f, 0);
        assert_eq!(
            (first.revision, first.generation, first.enabled),
            (1, 1, true)
        );
        // 古い revision は食い違い。
        let stale = f.store.set_decision_scopes(
            &project(),
            &[DecisionScopeUpdate {
                scope: DecisionScope::OrdinaryAnswerAttention,
                enabled: false,
                expected_revision: 0,
            }],
            at(2),
        );
        assert!(matches!(stale, Err(StoreError::Conflict(_))));
        disable(&mut f, 1);
        let rows = f.store.decision_scopes(&project()).unwrap();
        assert_eq!(
            (rows[0].revision, rows[0].generation, rows[0].enabled),
            (2, 1, false)
        );
        // 再度 ON：世代が進む（revision とは別）。
        let again = enable(&mut f, 2);
        assert_eq!((again.revision, again.generation), (3, 2));
    }

    #[test]
    fn enabling_a_scope_raises_the_reader_floor_and_shuts_out_the_previous_version() {
        let mut f = fixture();
        assert_eq!(f.min_reader(), OLDEST_READER);
        enable(&mut f, 0);
        assert_eq!(f.min_reader(), EXPLANATION_VERSION as u32);
        let location = f.location();
        let Fixture { store, dir: _dir } = f;
        drop(store);
        let refused = SqliteStore::create_up_to_version(location, BEFORE_EXPLANATION);
        assert!(
            matches!(refused, Err(StoreError::NewerSchema { .. })),
            "{:?}",
            refused.map(|_| ())
        );
    }

    #[test]
    fn disabling_a_scope_keeps_the_previous_version_shut_out() {
        let mut f = fixture();
        enable(&mut f, 0);
        disable(&mut f, 1);
        assert_eq!(f.min_reader(), EXPLANATION_VERSION as u32);
        assert!(matches!(
            f.open_as_previous_version().map(|_| ()),
            Err(StoreError::NewerSchema { .. })
        ));
    }

    #[test]
    fn a_failed_enabling_does_not_raise_the_reader_floor() {
        let mut f = fixture();
        // revision が食い違う ON は断られ、何も変えない。
        let stale = f.store.set_decision_scopes(
            &project(),
            &[DecisionScopeUpdate {
                scope: DecisionScope::OrdinaryAnswerAttention,
                enabled: true,
                expected_revision: 7,
            }],
            at(1),
        );
        assert!(matches!(stale, Err(StoreError::Conflict(_))));
        assert_eq!(f.min_reader(), OLDEST_READER);
        assert!(f.store.decision_scopes(&project()).unwrap().is_empty());

        // 印の行がないなど、上げられないときは ON ごと戻す。
        f.raw().execute("DELETE FROM deck_compat", []).unwrap();
        let broken = f.store.set_decision_scopes(
            &project(),
            &[DecisionScopeUpdate {
                scope: DecisionScope::OrdinaryAnswerAttention,
                enabled: true,
                expected_revision: 0,
            }],
            at(2),
        );
        assert!(matches!(broken, Err(StoreError::Conflict(_))), "{broken:?}");
        assert!(f.store.decision_scopes(&project()).unwrap().is_empty());
    }

    fn rev_now(f: &Fixture) -> i64 {
        f.store.state().unwrap().rev.0
    }

    fn events_after(f: &Fixture, since: i64) -> Vec<DeckEvent> {
        match f.store.events_since(Rev(since), 100).unwrap() {
            deck_store::EventsSince::Events(events) => {
                events.into_iter().map(|envelope| envelope.event).collect()
            }
            other => panic!("続きを送れない: {other:?}"),
        }
    }

    fn the_project(f: &Fixture) -> ProjectSummary {
        f.store
            .state()
            .unwrap()
            .projects
            .into_iter()
            .find(|p| p.id == project())
            .unwrap()
    }

    /// 区分が変わった取引で、企画の今の値の出来事を1件記録して状態の版を進める。変化がなければ進めない。
    #[test]
    fn a_changed_scope_advances_the_state_revision_with_one_project_event() {
        let mut f = fixture();
        let before = rev_now(&f);
        enable(&mut f, 0);
        assert_eq!(rev_now(&f), before + 1, "ON で版が進む");
        let events = events_after(&f, before);
        assert_eq!(events, vec![DeckEvent::ProjectUpdated(the_project(&f))]);
        let changed = |f: &Fixture| f.store.decision_scopes_changed_rev().unwrap();
        assert_eq!(changed(&f), Some(Rev(before + 1)), "企画の出来事の rev");

        let mid = rev_now(&f);
        disable(&mut f, 1);
        assert_eq!(rev_now(&f), mid + 1, "OFF でも版が進む");
        assert_eq!(changed(&f), Some(Rev(mid + 1)));

        // 変化のない更新（OFF のまま OFF）では、設定の revision だけが食い違わなければ何も記録しない。
        f.store.commit(at(2), vec![timeline()]).unwrap();
        let off = rev_now(&f);
        f.store
            .set_decision_scopes(
                &project(),
                &[DecisionScopeUpdate {
                    scope: DecisionScope::OrdinaryAnswerAttention,
                    enabled: false,
                    expected_revision: 2,
                }],
                at(3),
            )
            .unwrap();
        assert_eq!(rev_now(&f), off, "変化がなければ版を進めない");
        assert_eq!(changed(&f), Some(Rev(mid + 1)), "変更の版も変えない");
    }

    /// 取引が失敗したら、版も設定も `min_reader` も変わらない。
    #[test]
    fn a_failed_change_leaves_the_revision_the_setting_and_the_reader_floor() {
        let mut f = fixture();
        // 企画の出来事の記録だけを失敗させる（設定の書き込みと min_reader の更新は先に済んでいる）。
        f.raw()
            .execute_batch(
                "CREATE TRIGGER fail_project_version BEFORE INSERT ON project_versions
                 BEGIN SELECT RAISE(ABORT, 'boom'); END",
            )
            .unwrap();
        let before = rev_now(&f);
        let failed = f.store.set_decision_scopes(
            &project(),
            &[DecisionScopeUpdate {
                scope: DecisionScope::OrdinaryAnswerAttention,
                enabled: true,
                expected_revision: 0,
            }],
            at(1),
        );
        assert!(failed.is_err());
        assert_eq!(rev_now(&f), before);
        assert!(f.store.decision_scopes(&project()).unwrap().is_empty());
        assert_eq!(f.min_reader(), OLDEST_READER);
    }

    #[test]
    fn a_human_answer_commits_the_event_the_pack_and_the_key_together() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        let returned = answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        assert_eq!(f.status("a1"), AttentionStatus::Answered);

        let PackLookup::Verified(pack) = f.store.decision_pack(&aid("a1")).unwrap() else {
            panic!("検証済みのパックがあるはず");
        };
        // イベント固有の rev を使い、バッチ末尾の rev は使わない。
        let (_, closure_rev) = {
            let raw = f.raw();
            let rev: i64 = raw
                .query_row(
                    "SELECT closure_rev FROM decision_explanation_packs",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            ((), rev)
        };
        assert_eq!(pack.resolution.event_rev, closure_rev);
        assert_eq!(
            closure_rev,
            returned.0 - 1,
            "閉鎖は末尾の1つ前（後ろに足した出来事がある）"
        );
        assert_eq!(pack.resolution.chosen_keys, vec!["opt-b".to_string()]);
        assert_eq!(pack.resolution.operation, "approve");
        assert_eq!(
            pack.resolution.principal_ref.as_deref(),
            Some("principal-1")
        );
        assert_eq!(pack.snapshot.ask, "どれにするか");
        assert_eq!(pack.integrity.hash_algorithm, "sha256");
        // 材料の抜粋ハッシュはクライアントの値でなく store が算出する。
        assert_ne!(pack.materials[0].excerpt_hash, "forged");
        assert_eq!(
            pack.materials[0].excerpt_hash,
            deck_store::excerpt_hash("前提の要約")
        );
        // 原因・応答の対応・応答キーも同じ確定。
        assert_eq!(
            f.store.decision_closure_cause(closure_rev).unwrap(),
            Some((aid("a1"), ClosureCause::UserAnswer))
        );
        assert!(
            f.store
                .decision_pack_matches(&aid("a1"), closure_rev)
                .unwrap()
        );
        assert_eq!(f.count("decision_explanation_receipts"), 1);
        assert!(
            f.store
                .idempotent_response(&IdempotencyKey("key-1".into()))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_dismiss_needs_a_meaningful_reason() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        let reason = |code, text: Option<&str>| DecisionReason {
            code,
            text: text.map(str::to_string),
        };
        let attempt = |f: &mut Fixture,
                       reason: Option<DecisionReason>,
                       event_reason: Option<&str>,
                       key: &str| {
            let mut c = commit("a1", &pres, "dismiss", revision, key);
            c.reason = reason;
            f.store.write_with_records(
                at(10),
                answer_write(
                    vec![dismiss("a1", event_reason)],
                    key,
                    vec![tag(0, "a1", ClosureCause::UserDismiss)],
                ),
                &[],
                Some(c),
            )
        };
        // 理由なし・「その他」だけは確定しない。
        assert!(attempt(&mut f, None, None, "k1").is_err());
        let other = reason(DecisionReasonCode::Other, None);
        assert!(attempt(&mut f, Some(other.clone()), Some(&other.summary()), "k2").is_err());
        // 出来事の理由と、パックの理由が違えば断る。
        let risk = reason(DecisionReasonCode::RiskTooHigh, None);
        assert!(attempt(&mut f, Some(risk.clone()), Some("別の理由"), "k3").is_err());
        assert_eq!(f.status("a1"), AttentionStatus::Open);
        assert_eq!(f.count("decision_explanation_packs"), 0);
        // 非開示の選択肢は意味のある理由として通る。
        let hidden = reason(DecisionReasonCode::Undisclosed, None);
        attempt(&mut f, Some(hidden.clone()), Some(&hidden.summary()), "k4").unwrap();
        assert_eq!(f.status("a1"), AttentionStatus::Dismissed);
        let PackLookup::Verified(pack) = f.store.decision_pack(&aid("a1")).unwrap() else {
            panic!()
        };
        assert_eq!(pack.resolution.operation, "dismiss");
        assert_eq!(pack.resolution.reason, Some(hidden));
    }

    #[test]
    fn each_failure_leaves_nothing_behind() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        let rev_before = f.store.state().unwrap().rev;
        let nothing_changed = |f: &Fixture| {
            assert_eq!(f.status("a1"), AttentionStatus::Open);
            assert_eq!(f.store.state().unwrap().rev, rev_before);
            assert_eq!(f.count("decision_explanation_packs"), 0);
            assert_eq!(f.count("decision_closure_causes"), 0);
            assert_eq!(f.count("decision_explanation_receipts"), 0);
            assert!(
                f.store
                    .idempotent_response(&IdempotencyKey("key".into()))
                    .unwrap()
                    .is_none()
            );
        };
        let write = |tags: Vec<AttentionClosureTag>| {
            answer_write(vec![choose("a1", 0), timeline()], "key", tags)
        };

        // タグなし／別の原因／人の原因なのにパックなし。
        let c = || Some(commit("a1", &pres, "approve", revision, "key"));
        assert!(
            f.store
                .write_with_records(at(10), write(vec![]), &[], c())
                .is_err()
        );
        nothing_changed(&f);
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::Overnight)]),
                    &[],
                    c()
                )
                .is_err()
        );
        nothing_changed(&f);
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    None
                )
                .is_err()
        );
        nothing_changed(&f);
        // 添字違い・判断ID違い・重複。
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(1, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    c()
                )
                .is_err()
        );
        nothing_changed(&f);
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "zz", ClosureCause::UserAnswer)]),
                    &[],
                    c()
                )
                .is_err()
        );
        nothing_changed(&f);
        let dup = vec![
            tag(0, "a1", ClosureCause::UserAnswer),
            tag(0, "a1", ClosureCause::UserAnswer),
        ];
        assert!(
            f.store
                .write_with_records(at(10), write(dup), &[], c())
                .is_err()
        );
        nothing_changed(&f);
        // 人の閉鎖の形ではない原因の偽装（期限切れ）。
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::JudgmentTimeout)]),
                    &[],
                    c()
                )
                .is_err()
        );
        nothing_changed(&f);
        // 応答キーの不一致・欠落。
        let mut mismatch = commit("a1", &pres, "approve", revision, "other");
        mismatch.pack_id = "p".into();
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    Some(mismatch)
                )
                .is_err()
        );
        nothing_changed(&f);
        let mut no_key = write(vec![tag(0, "a1", ClosureCause::UserAnswer)]);
        no_key.response = None;
        assert!(
            f.store
                .write_with_records(at(10), no_key, &[], c())
                .is_err()
        );
        nothing_changed(&f);
        // 設定の revision の競合、現行でない提示版、操作の不一致。
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    Some(commit("a1", &pres, "approve", revision + 7, "key"))
                )
                .is_err()
        );
        nothing_changed(&f);
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    Some(commit("a1", "pres-unknown", "approve", revision, "key"))
                )
                .is_err()
        );
        nothing_changed(&f);
        assert!(
            f.store
                .write_with_records(
                    at(10),
                    write(vec![tag(0, "a1", ClosureCause::UserAnswer)]),
                    &[],
                    Some(commit("a1", &pres, "dismiss", revision, "key"))
                )
                .is_err()
        );
        nothing_changed(&f);
        // 提示版にない案の添字。
        let mut far = write(vec![tag(0, "a1", ClosureCause::UserAnswer)]);
        far.events[0] = choose("a1", 5);
        assert!(f.store.write_with_records(at(10), far, &[], c()).is_err());
        nothing_changed(&f);
    }

    #[test]
    fn an_insert_failure_after_the_events_rolls_everything_back() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        // パックの後の最後の INSERT（受領）を、トリガーで失敗させる。
        f.raw()
            .execute_batch(
                "CREATE TRIGGER boom BEFORE INSERT ON decision_explanation_receipts
                 WHEN NEW.response_key = 'key-boom'
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        let rev_before = f.store.state().unwrap().rev;
        let failed = answer_with_pack(&mut f, "a1", &pres, revision, "key-boom");
        assert!(failed.is_err());
        assert_eq!(f.status("a1"), AttentionStatus::Open, "判断は未確定のまま");
        assert_eq!(f.store.state().unwrap().rev, rev_before);
        assert_eq!(f.count("decision_explanation_packs"), 0);
        assert_eq!(f.count("decision_closure_causes"), 0);
        assert!(
            f.store
                .idempotent_response(&IdempotencyKey("key-boom".into()))
                .unwrap()
                .is_none()
        );
        // 失敗した鍵は消費されず、別の鍵（正常）で確定できる。
        answer_with_pack(&mut f, "a1", &pres, revision, "key-ok").unwrap();
        assert_eq!(f.status("a1"), AttentionStatus::Answered);
    }

    #[test]
    fn a_second_resolution_and_a_second_pack_are_refused() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        // 閉鎖済みへの二重確定。
        assert!(answer_with_pack(&mut f, "a1", &pres, revision, "key-2").is_err());
        assert_eq!(f.count("decision_explanation_packs"), 1);
        assert_eq!(f.count("decision_closure_causes"), 1);
    }

    #[test]
    fn system_closures_need_their_cause_and_never_a_pack() {
        let mut f = fixture();
        let setting = enable(&mut f, 0);
        for id in ["t1", "t2", "t3"] {
            f.store
                .write(at(2), enrolling(id, setting.generation))
                .unwrap();
        }
        let expire = |id: &str| {
            DeckEvent::AttentionResolved(AttentionResolved {
                id: aid(id),
                status: AttentionStatus::Dismissed,
                answer: None,
                resolved_at: at(11),
                resolution: Some(AttentionResolution::Expired),
            })
        };
        // タグなしの期限閉鎖は拒否（厳格範囲）。
        assert!(
            f.store
                .write(
                    at(11),
                    StoreWrite {
                        events: vec![expire("t1")],
                        ..StoreWrite::default()
                    }
                )
                .is_err()
        );
        assert_eq!(f.status("t1"), AttentionStatus::Open);
        // 期限の原因つきなら閉じ、原因が保存される。
        f.store
            .write(
                at(11),
                StoreWrite {
                    events: vec![expire("t1")],
                    attention_closures: vec![tag(0, "t1", ClosureCause::JudgmentTimeout)],
                    ..StoreWrite::default()
                },
            )
            .unwrap();
        assert_eq!(f.status("t1"), AttentionStatus::Dismissed);
        assert_eq!(f.count("decision_closure_causes"), 1);
        assert_eq!(f.count("decision_explanation_packs"), 0);
        // 夜間の原因（回答の形）にパックを付けると拒否。
        let refused = f.store.write_with_records(
            at(12),
            answer_write(
                vec![choose("t2", 0)],
                "kn",
                vec![tag(0, "t2", ClosureCause::Overnight)],
            ),
            &[],
            Some(commit("t2", "x", "approve", setting.revision, "kn")),
        );
        assert!(refused.is_err());
        f.store
            .write(
                at(12),
                answer_write(
                    vec![choose("t2", 0)],
                    "kn",
                    vec![tag(0, "t2", ClosureCause::Overnight)],
                ),
            )
            .unwrap();
        assert_eq!(f.count("decision_explanation_packs"), 0);
        // 置換の原因は、置換の形の閉鎖にだけ付く。
        let wrong = f.store.write(
            at(13),
            StoreWrite {
                events: vec![choose("t3", 0)],
                attention_closures: vec![tag(0, "t3", ClosureCause::Superseded)],
                ..StoreWrite::default()
            },
        );
        assert!(wrong.is_err());
    }

    #[test]
    fn old_and_off_and_other_generation_opens_close_without_tags() {
        let mut f = fixture();
        // ON にする前から Open だったもの。
        f.store
            .commit(at(1), vec![DeckEvent::AttentionOpened(item("old"))])
            .unwrap();
        let setting = enable(&mut f, 0);
        f.store
            .write(at(2), enrolling("strict", setting.generation))
            .unwrap();
        // 登録のない Open は、ON にしても対象化されない。
        f.store.commit(at(3), vec![choose("old", 0)]).unwrap();
        // OFF にすると、未確定の登録済み Open への強制は止まる。
        disable(&mut f, setting.revision);
        assert!(
            !f.store
                .decision_enrollment(&aid("strict"))
                .unwrap()
                .unwrap()
                .strict
        );
        f.store.commit(at(4), vec![choose("strict", 0)]).unwrap();
        // 再 ON：新しい世代。前の世代の登録は、登録し直さず、対象にならない。
        f.store
            .commit(at(5), vec![DeckEvent::AttentionOpened(item("gen1"))])
            .unwrap();
        let again = enable(&mut f, setting.revision + 1);
        assert_eq!(again.generation, 2);
        f.store
            .write(at(6), enrolling("gen2", again.generation))
            .unwrap();
        assert!(
            f.store
                .decision_enrollment(&aid("gen2"))
                .unwrap()
                .unwrap()
                .strict
        );
        // OFF 中に開いた Open（登録なし）は ON に戻しても登録されない。
        assert!(f.store.decision_enrollment(&aid("gen1")).unwrap().is_none());
        f.store.commit(at(7), vec![choose("gen1", 0)]).unwrap();
    }

    #[test]
    fn enrollment_rules_are_checked_by_the_store() {
        let mut f = fixture();
        let setting = enable(&mut f, 0);
        let g = setting.generation;
        // 権限確認・by_policy は登録できない。
        let mut perm = item("perm");
        perm.kind = AttentionKind::Permission;
        let mut write = enrolling("perm", g);
        write.events = vec![DeckEvent::AttentionOpened(perm)];
        assert!(f.store.write(at(2), write).is_err());
        let mut policy = item("pol");
        policy.by_policy = Some(true);
        let mut write = enrolling("pol", g);
        write.events = vec![DeckEvent::AttentionOpened(policy)];
        assert!(f.store.write(at(2), write).is_err());
        // 添字違い、世代違い、未知の企画。
        let mut write = enrolling("a1", g);
        write.attention_enrollments[0].event_index = 3;
        assert!(f.store.write(at(2), write).is_err());
        assert!(f.store.write(at(2), enrolling("a1", g + 1)).is_err());
        let mut write = enrolling("a1", g);
        write.attention_enrollments[0].project = ProjectId("nope".into());
        assert!(f.store.write(at(2), write).is_err());
        // どれも Open を残さない（登録と Open は片側だけ残らない）。
        for id in ["perm", "pol", "a1"] {
            assert!(f.store.attention(&aid(id)).is_err(), "{id}");
        }
        assert_eq!(f.count("decision_scope_enrollments"), 0);
        // 正常な登録は1対1で、同じ判断の再登録は断る。
        f.store.write(at(3), enrolling("a1", g)).unwrap();
        assert_eq!(f.count("decision_scope_enrollments"), 1);
        assert!(f.store.write(at(4), enrolling("a1", g)).is_err());
    }

    /// 登録する Open は、同じ書き込みの中で閉じられない（原因もパックもない閉鎖が残るため）。断ったら、
    /// 出来事・登録・状態の版は変わらない。
    #[test]
    fn an_open_cannot_be_enrolled_and_closed_in_the_same_write() {
        let mut f = fixture();
        let g = enable(&mut f, 0).generation;
        let opened = || DeckEvent::AttentionOpened(item("a1"));
        let mut answered = item("a1");
        answered.status = AttentionStatus::Answered;
        let answered = || DeckEvent::AttentionOpened(answered.clone());
        // （何を試すか、出来事、登録が指す添字）
        let cases = [
            ("閉鎖が後", vec![opened(), choose("a1", 0)], 0),
            ("閉鎖が前", vec![choose("a1", 0), opened()], 1),
            ("最初から閉じている", vec![answered()], 0),
            (
                "あとの出来事で閉じた形になる",
                vec![opened(), answered()],
                0,
            ),
        ];
        let before = rev_now(&f);
        for (what, events, index) in cases {
            let mut write = enrolling("a1", g);
            write.events = events;
            write.attention_enrollments[0].event_index = index;
            let refused = f.store.write(at(2), write);
            assert!(
                matches!(refused, Err(StoreError::Conflict(_))),
                "{what}: {refused:?}"
            );
            assert_eq!(rev_now(&f), before, "{what}: 状態の版");
            assert!(events_after(&f, before).is_empty(), "{what}: 出来事");
            assert_eq!(f.count("decision_scope_enrollments"), 0, "{what}: 登録");
            assert!(f.store.attention(&aid("a1")).is_err(), "{what}: 判断待ち");
        }
        // 別の判断の閉鎖が同じ書き込みにあっても、登録は通る。
        f.store
            .commit(at(3), vec![DeckEvent::AttentionOpened(item("old"))])
            .unwrap();
        let mut write = enrolling("a1", g);
        write.events.push(choose("old", 0));
        f.store.write(at(4), write).unwrap();
        assert_eq!(f.count("decision_scope_enrollments"), 1);
    }

    /// 移行済みの保存先で登録の表が欠けていたら、対象外と見なさずエラーにする（読み出しも書き込みも）。
    #[test]
    fn a_migrated_store_missing_the_enrollment_table_reports_an_error() {
        let mut f = fixture();
        let g = enable(&mut f, 0).generation;
        f.store.write(at(2), enrolling("a1", g)).unwrap();
        assert_eq!(f.store.decision_explained(&[aid("a1")]).unwrap().len(), 1);
        f.raw()
            .execute_batch("DROP TABLE decision_scope_enrollments")
            .unwrap();
        let explained = f.store.decision_explained(&[aid("a1")]);
        assert!(matches!(explained, Err(StoreError::Io(_))), "{explained:?}");
        let closed = f.store.commit(at(3), vec![choose("a1", 0)]);
        assert!(matches!(closed, Err(StoreError::Io(_))), "{closed:?}");
        assert_eq!(f.status("a1"), AttentionStatus::Open);
    }

    #[test]
    fn presentations_are_versioned_and_verified() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        // 同じ内容は新しい版を作らない。
        let same = f
            .store
            .save_presentation(presentation("a1", "どれにするか"), at(4))
            .unwrap();
        assert_eq!(same.presentation_id, pres);
        // 内容が変われば別の版になり、前の版は現行でなくなる。
        let changed = f
            .store
            .save_presentation(presentation("a1", "別の問い"), at(5))
            .unwrap();
        assert_ne!(changed.presentation_id, pres);
        assert!(
            f.store.presentation(&pres).unwrap().is_some(),
            "前の版は残る"
        );
        // 現行でない版を見せた答えは断る（再表示が要る）。
        assert!(answer_with_pack(&mut f, "a1", &pres, revision, "key-old").is_err());
        answer_with_pack(&mut f, "a1", &changed.presentation_id, revision, "key-new").unwrap();
        // 閉じた判断待ちに新しい提示版は作らない。
        assert!(
            f.store
                .save_presentation(presentation("a1", "遅い"), at(6))
                .is_err()
        );
        // ハッシュはストアが算出した値で、書き換えれば照合で見つかる。
        let stored = f
            .store
            .presentation(&changed.presentation_id)
            .unwrap()
            .unwrap();
        assert_ne!(stored.presentation_hash, "forged");
        f.raw()
            .execute(
                "UPDATE decision_presentations SET body = replace(body, '別の問い', '改ざん')",
                [],
            )
            .unwrap();
        assert!(f.store.presentation(&changed.presentation_id).is_err());
    }

    #[test]
    fn a_tampered_or_unknown_version_pack_is_unreproducible() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        assert!(matches!(
            f.store.decision_pack(&aid("a1")).unwrap(),
            PackLookup::Verified(_)
        ));
        // 本文の書き換え：ハッシュ不一致。
        f.raw()
            .execute("UPDATE decision_explanation_packs SET body = replace(body, '\"approve\"', '\"text\"')", [])
            .unwrap();
        assert!(matches!(
            f.store.decision_pack(&aid("a1")).unwrap(),
            PackLookup::Unreproducible(_)
        ));
        // 戻して、未知の版にする：本文は返さない。
        f.raw()
            .execute("UPDATE decision_explanation_packs SET body = replace(body, '\"text\"', '\"approve\"'), schema_version = 99", [])
            .unwrap();
        assert!(matches!(
            f.store.decision_pack(&aid("a1")).unwrap(),
            PackLookup::Unreproducible(_)
        ));
    }

    #[test]
    fn a_derived_closure_without_a_checked_tag_is_rolled_back() {
        let mut f = fixture();
        let (_, _) = ready(&mut f, "a1");
        // 別のイベントの適用で、登録済みの Open を閉じてしまう異常を、トリガーで再現する。
        f.raw()
            .execute_batch(
                "CREATE TRIGGER sneaky AFTER INSERT ON timeline BEGIN
                     INSERT INTO attention_resolutions(rev, id, status, resolved_at, resolution)
                         VALUES (NEW.rev, 'a1', 'dismissed', 0, NULL);
                     UPDATE attention SET resolution_rev = NEW.rev WHERE id = 'a1';
                 END;",
            )
            .unwrap();
        let rev_before = f.store.state().unwrap().rev;
        let refused = f.store.commit(at(8), vec![timeline()]);
        assert!(
            matches!(refused, Err(StoreError::Conflict(_))),
            "{refused:?}"
        );
        assert_eq!(f.status("a1"), AttentionStatus::Open);
        assert_eq!(f.store.state().unwrap().rev, rev_before);
    }

    #[test]
    fn corrections_are_appended_and_the_base_pack_is_untouched() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        let PackLookup::Verified(pack) = f.store.decision_pack(&aid("a1")).unwrap() else {
            panic!()
        };
        let correction = deck_store::DecisionCorrection {
            correction_id: "c1".into(),
            pack_id: pack.pack_id.clone(),
            original_hash: pack.integrity.content_hash.clone(),
            corrected_by: "principal-2".into(),
            reason: "誤記".into(),
            content: "補足".into(),
        };
        f.store
            .append_decision_correction(&correction, at(20))
            .unwrap();
        let mut wrong = correction.clone();
        wrong.correction_id = "c2".into();
        wrong.original_hash = "0".repeat(64);
        assert!(f.store.append_decision_correction(&wrong, at(21)).is_err());
        assert_eq!(f.count("decision_explanation_corrections"), 1);
        assert_eq!(
            f.store.decision_pack(&aid("a1")).unwrap(),
            PackLookup::Verified(pack)
        );
    }

    fn choose_with_edits(id: &str, index: u32, edits: &str) -> DeckEvent {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: aid(id),
            status: AttentionStatus::Answered,
            answer: Some(AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![index],
                edits: Some(edits.into()),
                reason: None,
            })),
            resolved_at: at(10),
            resolution: None,
        })
    }

    fn answer_text(id: &str, text: &str) -> DeckEvent {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: aid(id),
            status: AttentionStatus::Answered,
            answer: Some(AttentionAnswer::Text(TextAnswer { text: text.into() })),
            resolved_at: at(10),
            resolution: None,
        })
    }

    fn superseded_event(id: &str) -> DeckEvent {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: aid(id),
            status: AttentionStatus::Dismissed,
            answer: Some(AttentionAnswer::Dismiss(DismissAnswer {
                reason: Some("前提が変わった".into()),
            })),
            resolved_at: at(10),
            resolution: Some(AttentionResolution::Superseded),
        })
    }

    /// P1: 条件付き承認（修正して承認）と自由記述が、通常の承認に潰れず、同じ内容で再現される。
    #[test]
    fn a_conditional_approval_and_a_free_text_answer_are_reproduced_as_decided() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        let mut conditional = commit("a1", &pres, "approve_with_edits", revision, "k1");
        conditional.edits = Some("B の見出しを直して進める".into());
        f.store
            .write_with_records(
                at(10),
                answer_write(
                    vec![choose_with_edits("a1", 1, "B の見出しを直して進める")],
                    "k1",
                    vec![tag(0, "a1", ClosureCause::UserAnswer)],
                ),
                &[],
                Some(conditional),
            )
            .unwrap();
        let PackLookup::Verified(pack) = f.store.decision_pack(&aid("a1")).unwrap() else {
            panic!("検証済みのパックがあるはず");
        };
        assert_eq!(pack.resolution.operation, "approve_with_edits");
        assert_eq!(pack.resolution.chosen_keys, vec!["opt-b".to_string()]);
        assert_eq!(
            pack.resolution.edits.as_deref(),
            Some("B の見出しを直して進める")
        );
        assert_eq!(pack.resolution.answer_text, None);

        // 修正指示つきの回答を、通常の承認として保存することはできない（逆も同じ）。
        let (r2, p2) = ready_more(&mut f, "a2");
        let plain_commit = commit("a2", &p2, "approve", r2, "k2");
        assert!(
            f.store
                .write_with_records(
                    at(11),
                    answer_write(
                        vec![choose_with_edits("a2", 0, "直す")],
                        "k2",
                        vec![tag(0, "a2", ClosureCause::UserAnswer)],
                    ),
                    &[],
                    Some(plain_commit),
                )
                .is_err()
        );
        assert_eq!(f.status("a2"), AttentionStatus::Open);

        // 自由記述。
        let (r3, p3) = ready_more(&mut f, "a3");
        let mut text = commit("a3", &p3, "text", r3, "k3");
        text.answer_text = Some("方針は A、ただし来週".into());
        f.store
            .write_with_records(
                at(12),
                answer_write(
                    vec![answer_text("a3", "方針は A、ただし来週")],
                    "k3",
                    vec![tag(0, "a3", ClosureCause::UserAnswer)],
                ),
                &[],
                Some(text),
            )
            .unwrap();
        let PackLookup::Verified(pack) = f.store.decision_pack(&aid("a3")).unwrap() else {
            panic!("検証済みのパックがあるはず");
        };
        assert_eq!(pack.resolution.operation, "text");
        assert_eq!(
            pack.resolution.answer_text.as_deref(),
            Some("方針は A、ただし来週")
        );
        assert!(pack.resolution.chosen_keys.is_empty());
    }

    /// P1: 確定イベントの本文とパックの本文が（伏字・正規化後に）一致しなければ、確定全体を拒む。
    #[test]
    fn a_body_that_differs_between_the_event_and_the_pack_refuses_the_whole_commit() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        let mut edited = commit("a1", &pres, "approve_with_edits", revision, "k1");
        edited.edits = Some("B の見出しを直す".into());
        let refused = f.store.write_with_records(
            at(10),
            answer_write(
                vec![choose_with_edits("a1", 1, "別の修正指示")],
                "k1",
                vec![tag(0, "a1", ClosureCause::UserAnswer)],
            ),
            &[],
            Some(edited),
        );
        assert!(refused.is_err(), "修正指示の本文が違えば拒む");
        assert_eq!(f.status("a1"), AttentionStatus::Open);
        assert!(matches!(
            f.store.decision_pack(&aid("a1")).unwrap(),
            PackLookup::Missing
        ));

        let (r2, p2) = ready_more(&mut f, "a2");
        let mut text = commit("a2", &p2, "text", r2, "k2");
        text.answer_text = Some("方針は A".into());
        let refused = f.store.write_with_records(
            at(11),
            answer_write(
                vec![answer_text("a2", "方針は B")],
                "k2",
                vec![tag(0, "a2", ClosureCause::UserAnswer)],
            ),
            &[],
            Some(text),
        );
        assert!(refused.is_err(), "自由記述の本文が違えば拒む");
        assert_eq!(f.status("a2"), AttentionStatus::Open);
    }

    /// 2件目以降の判断待ち（設定は ON のまま、登録と提示版だけ足す）。
    fn ready_more(f: &mut Fixture, id: &str) -> (i64, String) {
        let row = f.store.decision_scopes(&project()).unwrap().remove(0);
        f.store.write(at(2), enrolling(id, row.generation)).unwrap();
        let saved = f
            .store
            .save_presentation(presentation(id, "どれにするか"), at(3))
            .unwrap();
        (row.revision, saved.presentation_id)
    }

    /// P1: 確定と同じトランザクションで「未配信」が残り、配信を記録するまで消えない（再起動後も再送できる）。
    #[test]
    fn an_undelivered_answer_is_recorded_with_the_commit_and_stays_until_marked() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        // 失敗した確定は、未配信も残さない。
        let mut bad = commit("a1", &pres, "approve", revision + 1, "k0");
        bad.expected_scope_revision = revision + 1;
        assert!(
            f.store
                .write_with_records(
                    at(9),
                    answer_write(
                        vec![choose("a1", 1)],
                        "k0",
                        vec![tag(0, "a1", ClosureCause::UserAnswer)],
                    ),
                    &[],
                    Some(bad),
                )
                .is_err()
        );
        assert!(f.store.pending_answer_deliveries().unwrap().is_empty());

        answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        assert_eq!(
            f.store.pending_answer_deliveries().unwrap(),
            vec![aid("a1")]
        );
        assert_eq!(f.count("decision_answer_deliveries"), 1);
        // 配信しないまま再度開いても（再起動）、未配信のまま残る。
        let Fixture { store, dir } = f;
        drop(store);
        let mut reopened = SqliteStore::open(StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        })
        .unwrap();
        assert_eq!(
            reopened.pending_answer_deliveries().unwrap(),
            vec![aid("a1")]
        );
        reopened.mark_answer_delivered(&aid("a1"), at(30)).unwrap();
        assert!(reopened.pending_answer_deliveries().unwrap().is_empty());
    }

    /// P1: 配信済みの印は、宛先の永続の受付と同じトランザクションでだけ付く。受付は判断ID・閉鎖 rev で冪等。
    #[test]
    fn delivery_is_marked_only_with_a_durable_acceptance_and_never_duplicates() {
        let mut f = fixture();
        let (revision, pres) = ready(&mut f, "a1");
        answer_with_pack(&mut f, "a1", &pres, revision, "key-1").unwrap();
        let queued = |f: &Fixture| -> i64 {
            f.raw()
                .query_row(
                    "SELECT count(*) FROM send_queue WHERE id LIKE 'dq-a1-%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        // 受付の前は、受付も印もない。
        assert_eq!(queued(&f), 0);
        assert_eq!(f.store.pending_answer_deliveries().unwrap().len(), 1);
        let coordinator = deck_api::CoordinatorId("c1".into());
        assert!(
            f.store
                .accept_answer_delivery(&aid("a1"), &coordinator, "答え", at(20))
                .unwrap()
        );
        assert_eq!(queued(&f), 1);
        assert!(f.store.pending_answer_deliveries().unwrap().is_empty());
        // 受付の後に印だけ戻された状態（再起動で再試行）でも、順番待ちは1件のまま増えない。
        f.raw()
            .execute(
                "UPDATE decision_answer_deliveries SET delivered_at = NULL",
                [],
            )
            .unwrap();
        assert!(
            f.store
                .accept_answer_delivery(&aid("a1"), &coordinator, "答え", at(21))
                .unwrap()
        );
        assert_eq!(queued(&f), 1, "同じ判断・同じ閉鎖 rev の受付は1件");
        // 済みの判断への再呼び出しは何もしない。
        assert!(
            !f.store
                .accept_answer_delivery(&aid("a1"), &coordinator, "答え", at(22))
                .unwrap()
        );
        assert_eq!(queued(&f), 1);
    }

    /// P2: 前提の期限切れは、通常の置換と別の原因で保存され、あとから引ける。
    #[test]
    fn a_stale_premise_is_stored_apart_from_an_ordinary_replacement() {
        let mut f = fixture();
        let setting = enable(&mut f, 0);
        for id in ["s1", "s2"] {
            f.store
                .write(at(2), enrolling(id, setting.generation))
                .unwrap();
        }
        // 置換の原因で、前提の期限切れは付けられない（逆も同様に別の語彙）。
        f.store
            .write(
                at(11),
                StoreWrite {
                    events: vec![superseded_event("s1")],
                    attention_closures: vec![tag(0, "s1", ClosureCause::StalePremise)],
                    ..StoreWrite::default()
                },
            )
            .unwrap();
        f.store
            .write(
                at(12),
                StoreWrite {
                    events: vec![superseded_event("s2")],
                    attention_closures: vec![tag(0, "s2", ClosureCause::Superseded)],
                    ..StoreWrite::default()
                },
            )
            .unwrap();
        assert_eq!(
            f.store.decision_closure_cause_of(&aid("s1")).unwrap(),
            Some(ClosureCause::StalePremise)
        );
        assert_eq!(
            f.store.decision_closure_cause_of(&aid("s2")).unwrap(),
            Some(ClosureCause::Superseded)
        );
    }
}
