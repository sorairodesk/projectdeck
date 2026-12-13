//! 保存先の写しの整合性の監査（#242、`src/audit.rs`）。

use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{AuditLevel, AuditReport, DeckStore, SqliteStore, StoreLocation, audit_database};

fn at(offset: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
}

fn location(dir: &Path) -> StoreLocation {
    StoreLocation {
        database: dir.join("deck.sqlite3"),
        backup_dir: dir.join("backups"),
    }
}

/// JSON の見本（`tests/fixtures/api/`）にある出来事。企画 project-deck、作業 #44、セッション
/// 0f3c9a51-…、その紐づけ、判断待ち att-1（権限の確認）、発言、Track が互いを指している。
fn fixture(name: &str) -> DeckEvent {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/api")
        .join(format!("event_{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap();
    serde_json::from_str::<EventEnvelope>(&text).unwrap().event
}

fn consistent() -> Vec<DeckEvent> {
    [
        "project_updated",
        "work_updated",
        "session_updated",
        "binding_added",
        "track_updated",
    ]
    .into_iter()
    .map(fixture)
    .collect()
}

/// `events` を記録した保存先を作り、閉じてからそのファイルを返す。
fn database(dir: &Path, events: Vec<DeckEvent>) -> PathBuf {
    let location = location(dir);
    let database = location.database.clone();
    let mut store = SqliteStore::open(location).unwrap();
    for (offset, event) in (0..).zip(events) {
        store.commit(at(offset), vec![event]).unwrap();
    }
    drop(store);
    database
}

fn count(report: &AuditReport, id: &str) -> u64 {
    report
        .checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("{id} を調べていない"))
        .count
}

#[test]
fn a_consistent_copy_has_nothing_to_report_and_is_left_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let database = database(dir.path(), consistent());
    let before = std::fs::read(&database).unwrap();

    let report = audit_database(&database).unwrap();
    assert!(!report.broken());
    assert!(!report.skipped_references);
    assert_eq!(report.found(), 0, "{report:?}");
    assert!(report.checks.len() > 2, "見つからない項目も 0 件で並ぶ");
    assert_eq!(
        std::fs::read(&database).unwrap(),
        before,
        "写しは書き換えない"
    );
}

#[test]
fn references_to_missing_records_and_contradictions_are_counted_with_samples() {
    let dir = tempfile::tempdir().unwrap();
    let mut events = consistent();
    // 企画がない作業。
    let DeckEvent::WorkUpdated(mut work) = fixture("work_updated") else {
        unreachable!()
    };
    work.work.project = ProjectId("gone".into());
    events.push(DeckEvent::WorkUpdated(work));
    // セッションがない紐づけ。
    let DeckEvent::BindingAdded(mut binding) = fixture("binding_added") else {
        unreachable!()
    };
    binding.session = SessionId("ghost".into());
    events.push(DeckEvent::BindingAdded(binding));
    // セッションがない発言。
    let DeckEvent::MessageAppended(mut message) = fixture("message_appended") else {
        unreachable!()
    };
    message.session = SessionId("ghost".into());
    events.push(DeckEvent::MessageAppended(message));
    // セッションがない判断待ちと、終わったセッションの権限の確認。
    let DeckEvent::AttentionOpened(item) = fixture("attention_opened") else {
        unreachable!()
    };
    let mut lost = item.clone();
    lost.id = AttentionId("att-lost".into());
    lost.session = Some(SessionId("ghost".into()));
    events.push(DeckEvent::AttentionOpened(lost));
    events.push(DeckEvent::AttentionOpened(item));
    let DeckEvent::SessionUpdated(mut session) = fixture("session_updated") else {
        unreachable!()
    };
    session.state = SessionState::Done;
    events.push(DeckEvent::SessionUpdated(session));
    let database = database(dir.path(), events);

    let report = audit_database(&database).unwrap();
    assert!(!report.broken());
    assert_eq!(count(&report, "work_without_project"), 1);
    let binding = report
        .checks
        .iter()
        .find(|c| c.id == "binding_without_session")
        .unwrap();
    assert_eq!(binding.count, 1);
    assert_eq!(binding.level, AuditLevel::Reference);
    assert!(binding.samples[0].starts_with("ghost → 作業 project-deck:"));
    assert_eq!(count(&report, "messages_without_session"), 1);
    assert_eq!(count(&report, "open_attention_without_session"), 1);
    assert_eq!(count(&report, "open_permission_on_ended_session"), 1);
    assert_eq!(count(&report, "binding_without_target"), 0);
    assert_eq!(count(&report, "track_without_project"), 0);
    assert_eq!(report.found(), 5);
}

#[test]
fn a_broken_copy_is_reported_without_reading_references() {
    let dir = tempfile::tempdir().unwrap();
    let database = database(dir.path(), consistent());
    {
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO project_version_tags (rev, pos, tag) VALUES (999999, 0, 'x');",
            )
            .unwrap();
    }

    let report = audit_database(&database).unwrap();
    assert!(report.broken());
    assert!(report.skipped_references);
    assert_eq!(count(&report, "sqlite_foreign_keys"), 1);
    assert_eq!(report.checks.len(), 2, "参照の検査はしない");
}

#[test]
fn a_folder_means_its_newest_copy() {
    let dir = tempfile::tempdir().unwrap();
    let database = database(dir.path(), consistent());
    let backups = dir.path().join("daily");
    let copy = deck_store::backup_database(&database, &backups).unwrap();
    let report = audit_database(&backups).unwrap();
    assert_eq!(report.backup, copy);
    assert_eq!(report.found(), 0);
}

/// `deck-store-admin audit` は要約か1行の JSON を出し、壊れていたときだけ 0 以外で終わる。
#[test]
fn the_admin_command_prints_the_report_and_fails_only_when_broken() {
    let admin = env!("CARGO_BIN_EXE_deck-store-admin");
    let dir = tempfile::tempdir().unwrap();
    let database = database(dir.path(), consistent());

    let output = std::process::Command::new(admin)
        .args(["audit".as_ref(), database.as_os_str()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("監査した: "), "{text}");
    assert!(text.contains("見つけたもの 0 件"), "{text}");

    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO project_version_tags (rev, pos, tag) VALUES (999999, 0, 'x');",
        )
        .unwrap();
    drop(connection);
    let output = std::process::Command::new(admin)
        .args(["audit".as_ref(), "--json".as_ref(), database.as_os_str()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["skipped_references"], true);
    assert_eq!(json["checks"][1]["id"], "sqlite_foreign_keys");
    assert_eq!(json["checks"][1]["level"], "broken");
    assert_eq!(json["checks"][1]["count"], 1);
}
