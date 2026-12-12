//! バックアップ・復元と、旧実装の catalog からの移行。一時フォルダのデータだけを使う。

use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{
    DeckStore, EventsSince, LegacyClaudeLink, LegacyTarget, SchemaVersion, SqliteStore, StoreError,
    StoreLocation, backup_database, drill_backup, import_legacy, place_backup, restore_database,
};
use rusqlite::Connection;

fn at() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400).unwrap()
}

fn location(dir: &Path, name: &str) -> StoreLocation {
    StoreLocation {
        database: dir.join(name),
        backup_dir: dir.join("backups"),
    }
}

fn project(name: &str) -> DeckEvent {
    DeckEvent::ProjectUpdated(ProjectSummary {
        active: true,
        icon_version: None,
        id: ProjectId("p".into()),
        name: name.into(),
        column: Column::Todo,
        priority: None,
        tags: vec![],
        kinds: vec![],
        tone: None,
        hue: None,
        repos: vec![],
        updated_at: None,
    })
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    files
}

#[test]
fn backup_restores_to_a_new_file_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let live = location(dir.path(), "live.sqlite3");
    let mut store = SqliteStore::open(live.clone()).unwrap();
    store
        .commit_with_response(
            at(),
            vec![project("前")],
            IdempotencyKey("k".into()),
            "r".into(),
        )
        .unwrap();
    let state = store.state().unwrap();
    let backup = store.backup(at()).unwrap();
    // 同じ名前のバックアップは上書きしない。
    assert!(matches!(store.backup(at()), Err(StoreError::Conflict(_))));
    store.commit(at(), vec![project("後")]).unwrap();

    // バックアップのあとに配った rev。
    let issued = store.state().unwrap().rev;

    let restored = location(dir.path(), "restored.sqlite3");
    restore_database(&backup, &restored.database).unwrap();
    let mut copy = SqliteStore::open(restored.clone()).unwrap();
    let restored_state = copy.state().unwrap();
    // 中身はバックアップの時点で、rev は復元の前に配ったどれよりも大きい。
    assert!(restored_state.rev > issued);
    let mut expected = state.clone();
    expected.rev = restored_state.rev;
    assert_eq!(restored_state, expected);
    assert_eq!(
        copy.idempotent_response(&IdempotencyKey("k".into()))
            .unwrap()
            .as_deref(),
        Some("r")
    );

    // 復元の前の rev からは続きを送らず、復元のあとの rev からは送る。
    let floor = restored_state.rev;
    let next = copy.commit(at(), vec![project("復元後")]).unwrap();
    assert_eq!(next, Rev(floor.0 + 1));
    for since in [Rev(0), state.rev, issued, Rev(floor.0 - 1)] {
        assert!(
            matches!(
                copy.events_since(since, 10).unwrap(),
                EventsSince::Gap { .. }
            ),
            "{since}"
        );
    }
    assert!(matches!(
        copy.events_since(floor, 10).unwrap(),
        EventsSince::Events(events) if events.len() == 1
    ));

    // 復元した保存先のバックアップをもう一度復元しても、rev は戻らない。
    let again = copy.backup(Timestamp::from_unix_secs(0).unwrap()).unwrap();
    let twice = location(dir.path(), "twice.sqlite3");
    restore_database(&again, &twice.database).unwrap();
    assert!(SqliteStore::open(twice).unwrap().state().unwrap().rev > next);

    // 稼働中の保存先と、もうある復元先は置き換えない。
    for existing in [&live.database, &restored.database] {
        assert!(matches!(
            restore_database(&backup, existing),
            Err(StoreError::Conflict(_))
        ));
    }
    assert_eq!(store.state().unwrap().projects[0].name, "後");

    // 前の保存先の journal が残っている名前には置かない。
    let journal = dir.path().join("moved.sqlite3-journal");
    std::fs::write(&journal, b"x").unwrap();
    assert!(restore_database(&backup, &dir.path().join("moved.sqlite3")).is_err());
    assert!(!dir.path().join("moved.sqlite3").exists());

    // コマンドからのバックアップは、保存先を開いたままでも取れる。
    let other = dir.path().join("other-backups");
    backup_database(&live.database, &other).unwrap();
    assert_eq!(files(&other).len(), 1, "書き途中のファイルを残さない");
}

#[test]
fn broken_or_foreign_backups_are_refused_without_creating_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("restored.sqlite3");
    let broken = dir.path().join("broken.sqlite3");
    std::fs::write(&broken, b"not a database").unwrap();
    let empty = dir.path().join("empty.sqlite3");
    std::fs::write(&empty, b"").unwrap();
    let old = dir.path().join("catalog.sqlite3");
    write_old_catalog(&old, 2);
    for source in [&broken, &empty, &old, &dir.path().join("none.sqlite3")] {
        assert!(
            restore_database(source, &destination).is_err(),
            "{source:?}"
        );
        assert!(backup_database(source, &dir.path().join("backups")).is_err());
        assert!(!destination.exists());
    }
}

#[test]
fn drill_restores_into_a_temporary_folder_and_leaves_the_backup_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let live = location(dir.path(), "live.sqlite3");
    let mut store = SqliteStore::open(live.clone()).unwrap();
    store.commit(at(), vec![project("前")]).unwrap();
    let older = store.backup(at()).unwrap();
    store.commit(at(), vec![project("後")]).unwrap();
    let newer = store
        .backup(Timestamp::from_unix_secs(at().unix_secs() + 60).unwrap())
        .unwrap();
    let issued = store.state().unwrap().rev;
    drop(store);
    let before = std::fs::read(&older).unwrap();
    let listed = files(&live.backup_dir);

    let report = drill_backup(&older).unwrap();
    assert_eq!(report.backup, older);
    assert_eq!(report.projects, 1);
    assert_eq!(report.works, 0);
    assert_eq!(report.events, 1);
    assert_eq!(report.backup_version, report.schema_version);
    // 復元したあとの rev は、バックアップのあとに配ったものより大きい。
    assert!(report.rev > issued);
    // 写しは書き換えず、横にファイルも作らない。
    assert_eq!(std::fs::read(&older).unwrap(), before);
    assert_eq!(files(&live.backup_dir), listed);

    // フォルダを渡すと、いちばん新しい写しを確かめる。
    let report = drill_backup(&live.backup_dir).unwrap();
    assert_eq!(report.backup, newer);
    assert_eq!(report.events, 2);
    assert_eq!(files(&live.backup_dir), listed);
}

#[test]
fn drill_applies_the_migrations_like_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let old = location(dir.path(), "old.sqlite3");
    drop(SqliteStore::create_up_to_version(old.clone(), 8).unwrap());
    let backup = backup_database(&old.database, &old.backup_dir).unwrap();
    let report = drill_backup(&backup).unwrap();
    assert_eq!(report.backup_version, SchemaVersion(8));
    assert!(report.schema_version > SchemaVersion(8));
    assert_eq!(report.projects, 0);
}

#[test]
fn place_copies_a_backup_under_the_same_name_without_overwriting() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let live = location(dir.path(), "live.sqlite3");
    let mut store = SqliteStore::open(live.clone()).unwrap();
    store.commit(at(), vec![project("写す")]).unwrap();
    drop(store);
    let staging = dir.path().join("staging");
    let staged = backup_database(&live.database, &staging).unwrap();
    // 新しく作った写しの置き場所は持ち主だけが読める。
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&staging), 0o700);

    let far = dir.path().join("nas/daily");
    let placed = place_backup(&staged, &far).unwrap();
    assert_eq!(placed.file_name(), staged.file_name());
    assert_eq!(placed.parent(), Some(far.as_path()));
    assert_eq!(mode(&far), 0o700);
    assert_eq!(files(&far), std::slice::from_ref(&placed));
    let report = drill_backup(&placed).unwrap();
    assert_eq!(report.projects, 1);

    // 同じ名前がもうあれば上書きしない。
    let before = std::fs::read(&placed).unwrap();
    assert!(matches!(
        place_backup(&staged, &far),
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(std::fs::read(&placed).unwrap(), before);
    // 写しの名前でないもの、Deck の保存先でないものは置かない。
    let renamed = dir.path().join("copy.sqlite3");
    std::fs::copy(&staged, &renamed).unwrap();
    assert!(matches!(
        place_backup(&renamed, &far),
        Err(StoreError::Conflict(_))
    ));
    let foreign = dir.path().join("deck-20261201T000000Z.sqlite3");
    Connection::open(&foreign)
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    assert!(place_backup(&foreign, &far).is_err());
    assert_eq!(files(&far), [placed]);
}

#[test]
fn drill_fails_on_a_broken_or_foreign_backup() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("deck-20261201T000000Z.sqlite3");
    std::fs::write(&broken, b"not a database").unwrap();
    let foreign = dir.path().join("foreign.sqlite3");
    Connection::open(&foreign)
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    let old = dir.path().join("catalog.sqlite3");
    write_old_catalog(&old, 2);
    let empty = tempfile::tempdir().unwrap();
    for source in [
        &broken,
        &foreign,
        &old,
        &dir.path().join("none.sqlite3"),
        // 写しのないフォルダ。
        &empty.path().to_path_buf(),
    ] {
        let before = std::fs::read(source).ok();
        assert!(drill_backup(source).is_err(), "{source:?}");
        assert_eq!(std::fs::read(source).ok(), before, "{source:?}");
    }
    // 壊れた写しがいちばん新しいフォルダも、確かめに失敗する。
    assert!(drill_backup(dir.path()).is_err());
}

const OLD_PROJECT: &str = r#"{
  "schema_version": 1, "dummy": false, "updated_at": 1796095755,
  "project_id": "PD-A", "initiative": "企画A", "initiative_status": "In progress",
  "links": {"implementation_project": "https://github.com/users/o/projects/3",
            "chatgpt_project": "https://chatgpt.com/g/g-p-secret/project"},
  "branches": [{"id": 1, "parent": null, "title": "根", "collapsed": false,
                "issue_id": null, "note": "notes/overview.md", "log": null}],
  "issues": [
    {"id": 1, "title": "一", "github_status": "Preview", "runtime_status": "未確認",
     "waiting_for_decision": true, "decision_reason": "見てほしい",
     "url": "https://github.com/o/r/issues/1", "pr_url": "https://github.com/o/r/pull/2",
     "codex_chat": {"chat_id": "codex-1", "host": "local", "mock": false, "app_url": null},
     "claude_session": {"session_id": "session_abc"},
     "chatgpt_chat_url": "https://chatgpt.com/c/secret",
     "tags": [{"name": "priority:2", "color": "000000"}, {"name": "priority:1", "color": "000000"}]},
    {"id": 2, "title": "二", "github_status": "Done", "runtime_status": "未確認",
     "waiting_for_decision": false, "url": "https://github.com/o/r/issues/2", "pr_url": null,
     "codex_chat": {"chat_id": "codex-removed", "host": "local", "mock": false},
     "chatgpt_chat_url": null, "tags": [{"name": "priority:P0", "color": "000000"}]}
  ],
  "documents": [{"path": "notes/overview.md", "markdown": ""}],
  "tags": [{"name": "Rust", "color": "000000"}],
  "source": {"kind": "github", "captured_at": 1794735554,
             "evidence_links": ["https://github.com/o/r", "codex://threads/x"]},
  "project_chat": {"chat_id": "codex-project", "host": "local", "mock": false,
                   "app_url": "codex://threads/codex-project"},
  "project_claude_session": {"session_id": "session_lead"},
  "orphaned_claude_issue_links": {"9": {"session_id": "session_orphan"}}
}"#;

fn write_old_catalog(path: &Path, version: u32) {
    let notes = path.parent().unwrap().join("PD-A/notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("overview.md"), "# 企画Aのメモ\n").unwrap();
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TABLE projects(id TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE agent_preferences(project_id TEXT NOT NULL REFERENCES projects(id),
                 issue_id INTEGER NOT NULL, json TEXT, PRIMARY KEY(project_id, issue_id));
             PRAGMA user_version = {version};"
        ))
        .unwrap();
    connection
        .execute(
            "INSERT INTO projects(id, json) VALUES ('PD-A', ?1)",
            [OLD_PROJECT],
        )
        .unwrap();
    if version >= 2 {
        // 設定の表は JSON より優先する。NULL は利用者が外した紐づけ。
        connection
            .execute_batch(
                r#"CREATE TABLE codex_chat_preferences(
                       project_id TEXT NOT NULL REFERENCES projects(id),
                       issue_id INTEGER NOT NULL, json TEXT, PRIMARY KEY(project_id, issue_id));
                   INSERT INTO codex_chat_preferences VALUES
                       ('PD-A', 1, '{"chat_id":"codex-new","host":"h","mock":false}'),
                       ('PD-A', 2, NULL);"#,
            )
            .unwrap();
    }
}

fn codex_ids(store: &SqliteStore) -> Vec<(Option<u32>, String)> {
    store
        .legacy_codex_links()
        .unwrap()
        .into_iter()
        .map(|link| (link.target.issue.map(|n| n.0), link.chat_id))
        .collect()
}

#[test]
fn imports_the_old_catalog_without_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("catalog.sqlite3");
    write_old_catalog(&old, 2);
    let before = std::fs::read(&old).unwrap();
    let before_files = files(dir.path());
    let destination = location(dir.path(), "deck.sqlite3");

    let report = import_legacy(&old, &destination.database).unwrap();
    assert_eq!(
        (
            report.projects,
            report.works,
            report.codex_links,
            report.claude_links,
            report.rev
        ),
        (1, 2, 2, 3, Rev(3))
    );
    assert_eq!(
        std::fs::read(&old).unwrap(),
        before,
        "元のファイルは変えない"
    );
    let mut after_files = before_files;
    after_files.push(destination.database.clone());
    after_files.sort();
    assert_eq!(files(dir.path()), after_files, "ほかのファイルを残さない");

    let store = SqliteStore::open(destination.clone()).unwrap();
    let state = store.state().unwrap();
    let repo = RepoRef {
        owner: "o".into(),
        name: "r".into(),
    };
    assert_eq!(state.projects[0].name, "企画A");
    assert_eq!(state.projects[0].column, Column::InProgress);
    assert_eq!(state.projects[0].repos, vec![repo.clone()]);
    assert_eq!(state.works[0].work.repo, repo);
    assert_eq!(state.works[0].column, Column::Preview);
    assert_eq!(state.works[0].priority, Some(Priority::P1));
    assert_eq!(state.works[0].pr, None, "PR の状態は作らない");
    assert_eq!(state.works[1].priority, None);
    assert_eq!(state.works[1].tags, vec![Tag("priority:P0".into())]);
    // 旧い紐づけはセッションにしない。
    assert!(state.sessions.is_empty());
    assert!(state.bindings.is_empty());
    assert!(state.open_attention.is_empty());
    assert_eq!(
        codex_ids(&store),
        vec![
            (None, "codex-project".into()),
            (Some(1), "codex-new".into())
        ]
    );
    let claude = store.legacy_claude_links().unwrap();
    assert_eq!(claude.len(), 3);
    assert_eq!(
        claude[0],
        LegacyClaudeLink {
            target: LegacyTarget {
                project: ProjectId("PD-A".into()),
                issue: None
            },
            session_id: "session_lead".into()
        }
    );
    drop(store);

    let raw = Connection::open(&destination.database).unwrap();
    let kept: (String, String) = raw
        .query_row(
            "SELECT pr_url, decision_reason FROM legacy_issues WHERE issue = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        kept,
        ("https://github.com/o/r/pull/2".into(), "見てほしい".into())
    );
    let bytes = std::fs::read(&destination.database).unwrap();
    assert!(
        !bytes.windows(11).any(|w| w == b"chatgpt.com"),
        "ChatGPT のリンクは移さない"
    );

    let raw = Connection::open(&destination.database).unwrap();
    let one = |sql: &str| -> String { raw.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(
        one("SELECT path || ':' || markdown FROM legacy_documents"),
        "notes/overview.md:# 企画Aのメモ\n"
    );
    assert_eq!(
        one("SELECT title || ':' || note FROM legacy_branches"),
        "根:notes/overview.md"
    );
    assert_eq!(
        one("SELECT group_concat(url, ' ') FROM legacy_evidence_links"),
        "https://github.com/o/r codex://threads/x"
    );
    assert_eq!(
        one("SELECT source_kind || ' ' || implementation_project FROM legacy_projects"),
        "github https://github.com/users/o/projects/3"
    );

    // もうある保存先には移さない。
    assert!(matches!(
        import_legacy(&old, &destination.database),
        Err(StoreError::Conflict(_))
    ));
}

#[test]
fn version_one_uses_the_links_in_the_json() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("catalog.sqlite3");
    write_old_catalog(&old, 1);
    let destination = location(dir.path(), "deck.sqlite3");
    import_legacy(&old, &destination.database).unwrap();
    assert_eq!(
        codex_ids(&SqliteStore::open(destination).unwrap()),
        vec![
            (None, "codex-project".into()),
            (Some(1), "codex-1".into()),
            (Some(2), "codex-removed".into())
        ]
    );
}

#[test]
fn unreadable_old_data_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("deck.sqlite3");
    let changes = [
        r#"json = replace(json, '"Preview"', '"Doing"')"#,
        r#"json = replace(json, 'o/r/issues/1', 'o/r/discussions/1')"#,
        r#"json = replace(json, 'o/r/issues/2', 'o/r/issues/3')"#,
        r#"json = replace(json, '"dummy": false', '"dummy": true')"#,
        r#"json = replace(replace(json, '"id": 2,', '"id": 1,'), 'issues/2', 'issues/1')"#,
        r#"id = 'PD-B'"#,
    ];
    for (index, change) in changes.iter().enumerate() {
        let old = dir.path().join(format!("catalog-{index}.sqlite3"));
        write_old_catalog(&old, 1);
        Connection::open(&old)
            .unwrap()
            .execute_batch(&format!("UPDATE projects SET {change}"))
            .unwrap();
        assert!(import_legacy(&old, &destination).is_err(), "{change}");
        assert!(!destination.exists(), "{change}");
    }
    // 参照している Markdown が保存先の外を指す、またはないときは移さない。
    let old = dir.path().join("documents.sqlite3");
    write_old_catalog(&old, 1);
    Connection::open(&old)
        .unwrap()
        .execute_batch("UPDATE projects SET json = replace(json, 'notes/overview.md\", \"markdown', '../PD-A/notes/overview.md\", \"markdown')")
        .unwrap();
    assert!(import_legacy(&old, &destination).is_err());
    let old = dir.path().join("missing.sqlite3");
    write_old_catalog(&old, 1);
    std::fs::remove_file(dir.path().join("PD-A/notes/overview.md")).unwrap();
    assert!(import_legacy(&old, &destination).is_err());
    assert!(!destination.exists());

    let future = dir.path().join("future.sqlite3");
    write_old_catalog(&future, 3);
    assert!(import_legacy(&future, &destination).is_err());
    assert!(!destination.exists());
}
