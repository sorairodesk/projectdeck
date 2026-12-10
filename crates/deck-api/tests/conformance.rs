//! deck-api の準拠テスト。
//!
//! - 型から書き出した JSON Schema（`schema/api/*.schema.json`）が、リポジトリに入っているものと同じか。
//! - 代表的な値の JSON の見本（`tests/fixtures/api/*.json`）が、リポジトリに入っているものと同じか。
//!   見本は将来の Swift クライアントのテストでも読み、全部を読めることを確かめる想定。
//! - Swift のクライアントのルート（`apps/apple/DeckKit/Sources/DeckKit/Generated/DeckRoute.swift`）が、
//!   `Route` から書き出したものと同じか。
//! - 見本が Schema に合うか、Schema が壊れた JSON を断るか、見本を読んで書き直すと同じになるか。
//! - Freshness の境界。
//!
//! 型やルートを変えたら `DECK_API_BLESS=1 cargo test -p deck-api --test conformance` で書き出し直す。
//! `tests/fixtures/api/` はこのテストだけが書く。わざと壊した見本（検査が断るべき JSON）は別の場所
//! （例: `tests/fixtures/api-invalid/`）に置く。

mod samples;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use deck_api::{Freshness, STALE_AFTER_SECS, Timestamp};
use serde_json::{Value, json};

use samples::{Case, cases, constants, orca_routes, root_schemas, routes, swift_routes};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn schema_dir() -> PathBuf {
    repo_root().join("schema/api")
}

fn fixture_dir() -> PathBuf {
    repo_root().join("tests/fixtures/api")
}

fn swift_routes_file() -> PathBuf {
    repo_root().join("apps/apple/DeckKit/Sources/DeckKit/Generated/DeckRoute.swift")
}

fn bless() -> bool {
    std::env::var("DECK_API_BLESS").as_deref() == Ok("1")
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap();
    text.push('\n');
    text
}

/// `dir` の中の `suffix` で終わるファイルを、`expected` と同じにする（bless）か、同じであることを確かめる。
fn sync_dir(dir: &Path, suffix: &str, expected: &[(String, String)]) {
    if bless() {
        fs::create_dir_all(dir).unwrap();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.to_string_lossy().ends_with(suffix) {
                fs::remove_file(path).unwrap();
            }
        }
        for (name, text) in expected {
            fs::write(dir.join(name), text).unwrap();
        }
        return;
    }

    let mut problems = Vec::new();
    let expected_names: BTreeSet<&str> = expected.iter().map(|(name, _)| name.as_str()).collect();
    for (name, text) in expected {
        match fs::read_to_string(dir.join(name)) {
            Ok(actual) if &actual == text => {}
            Ok(_) => problems.push(format!("{name} が型と食い違う")),
            Err(_) => problems.push(format!("{name} がない")),
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries {
            let file_name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if file_name.ends_with(suffix) && !expected_names.contains(file_name.as_str()) {
                problems.push(format!("{file_name} は型から作られない（古いファイル）"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "{} が型と合わない。`DECK_API_BLESS=1` で書き出し直す。\n{}",
        dir.display(),
        problems.join("\n")
    );
}

/// `path` を `expected` と同じにする（bless）か、同じであることを確かめる。
fn sync_file(path: &Path, expected: &str) {
    if bless() {
        fs::write(path, expected).unwrap();
        return;
    }
    match fs::read_to_string(path) {
        Ok(actual) => assert!(
            actual == expected,
            "{} が Route と合わない。手で直さず、`DECK_API_BLESS=1` で書き出し直す。",
            path.display()
        ),
        Err(_) => panic!("{} がない。`DECK_API_BLESS=1` で書き出す。", path.display()),
    }
}

#[test]
fn swift_routes_match_route() {
    sync_file(&swift_routes_file(), &swift_routes());
}

#[test]
fn schema_files_match_types() {
    let expected: Vec<(String, String)> = root_schemas()
        .into_iter()
        .map(|(name, schema)| (format!("{name}.schema.json"), pretty(&schema)))
        .collect();
    sync_dir(&schema_dir(), ".schema.json", &expected);
}

#[test]
fn fixture_files_match_types() {
    let mut expected: Vec<(String, String)> = cases()
        .into_iter()
        .map(|case| (format!("{}.json", case.fixture), pretty(&case.value)))
        .collect();
    expected.push(("routes.json".to_string(), pretty(&routes())));
    expected.push(("orca_routes.json".to_string(), pretty(&orca_routes())));
    expected.push(("constants.json".to_string(), pretty(&constants())));
    sync_dir(&fixture_dir(), ".json", &expected);
}

fn validator_for(schema_name: &str) -> jsonschema::Validator {
    let schema = root_schemas()
        .into_iter()
        .find(|(name, _)| name == schema_name)
        .unwrap_or_else(|| panic!("{schema_name} の Schema がない"))
        .1;
    jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap()
}

#[test]
fn fixtures_conform_to_schema_and_round_trip() {
    for Case {
        fixture,
        schema,
        value,
        round_trip,
    } in cases()
    {
        let validator = validator_for(schema);
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|e| e.to_string())
            .collect();
        assert!(
            errors.is_empty(),
            "{fixture} が {schema} に合わない: {errors:?}"
        );
        assert_eq!(
            round_trip(&value),
            value,
            "{fixture} を読んで書き直すと変わる"
        );
    }
}

#[test]
fn every_root_schema_has_a_fixture() {
    let covered: BTreeSet<&str> = cases().iter().map(|case| case.schema).collect();
    for (name, _) in root_schemas() {
        assert!(covered.contains(name.as_str()), "{name} の見本がない");
    }
}

#[test]
fn schema_rejects_broken_json() {
    let session = validator_for("SessionResponse");
    let mut missing_state = cases()
        .into_iter()
        .find(|case| case.fixture == "session_response_owned")
        .unwrap()
        .value;
    missing_state["session"]
        .as_object_mut()
        .unwrap()
        .remove("state");
    assert!(
        !session.is_valid(&missing_state),
        "state のないセッションを通した"
    );

    let mut bad_state = missing_state.clone();
    bad_state["session"]["state"] = json!("finished");
    assert!(!session.is_valid(&bad_state), "知らない state を通した");

    let envelope = validator_for("EventEnvelope");
    let unknown_kind = json!({
        "rev": 1,
        "at": "2026-12-01T09:30:00Z",
        "event": { "kind": "something_new", "data": {} }
    });
    assert!(!envelope.is_valid(&unknown_kind), "知らない kind を通した");

    let mut bad_time = cases()
        .into_iter()
        .find(|case| case.fixture == "state_snapshot")
        .unwrap()
        .value;
    bad_time["generated_at"] = json!("2026/12/01 09:30");
    assert!(
        !validator_for("StateSnapshot").is_valid(&bad_time),
        "RFC 3339 でない時刻を通した"
    );
    bad_time["generated_at"] = json!("2026-12-01T09:30:00.5+09:00");
    assert!(
        !validator_for("StateSnapshot").is_valid(&bad_time),
        "秒まで・UTC でない時刻を通した"
    );

    let answer = validator_for("AnswerRequest");
    let struct_variant = json!({
        "answer": { "kind": "choice", "indexes": [0] },
        "idempotency_key": "k"
    });
    assert!(
        !answer.is_valid(&struct_variant),
        "data に包んでいない値を通した"
    );
}

fn at(unix_secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(unix_secs).unwrap()
}

#[test]
fn freshness_boundaries() {
    let now = at(1_796_117_400);
    let ago = |secs: i64| Some(at(now.unix_secs() - secs));

    assert_eq!(STALE_AFTER_SECS, 300);
    assert_eq!(Freshness::classify(ago(0), now), Freshness::Fresh);
    assert_eq!(Freshness::classify(ago(299), now), Freshness::Fresh);
    assert_eq!(
        Freshness::classify(ago(300), now),
        Freshness::Stale,
        "300 秒ちょうどは古い"
    );
    assert_eq!(Freshness::classify(ago(301), now), Freshness::Stale);
    assert_eq!(
        Freshness::classify(ago(-1), now),
        Freshness::Unobserved,
        "未来の時刻は未観測"
    );
    assert_eq!(Freshness::classify(None, now), Freshness::Unobserved);
}

#[test]
fn freshness_for_display_downgrades_old_responses() {
    let generated_at = at(1_796_117_400);
    let later = |secs: i64| at(generated_at.unix_secs() + secs);

    assert_eq!(
        Freshness::Fresh.for_display(generated_at, later(299)),
        Freshness::Fresh
    );
    assert_eq!(
        Freshness::Fresh.for_display(generated_at, later(300)),
        Freshness::Stale,
        "応答から 300 秒ちょうどで未確認に下げる"
    );
    assert_eq!(
        Freshness::Stale.for_display(generated_at, later(0)),
        Freshness::Stale
    );
    assert_eq!(
        Freshness::Unobserved.for_display(generated_at, later(600)),
        Freshness::Unobserved
    );
}

#[test]
fn freshness_in_session_fixtures_matches_classify() {
    // 見本のセッションの freshness が、見本のスナップショットの generated_at で判定した値と同じか。
    let snapshot = cases()
        .into_iter()
        .find(|case| case.fixture == "state_snapshot")
        .unwrap()
        .value;
    let snapshot: deck_api::StateSnapshot = serde_json::from_value(snapshot).unwrap();
    assert!(!snapshot.sessions.is_empty());
    for session in snapshot.sessions {
        let observed_at = session.observed.as_ref().map(|o| o.at);
        assert_eq!(
            session.freshness,
            Freshness::classify(observed_at, snapshot.generated_at),
            "{}",
            session.id
        );
    }
}
