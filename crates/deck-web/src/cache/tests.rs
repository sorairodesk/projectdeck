//! 残した文字列から読み戻した状態が、当て続けた状態と同じになることを確かめる。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use deck_api::EventEnvelope;

use super::*;
use crate::deck::EVENT_KINDS;

const NOW: f64 = 1_765_000_000_000.0;

/// 手元の表で置き換えた localStorage。`quota` は名前と中身の合計の上限（UTF-16 の単位の数）。
#[derive(Default)]
struct Memory {
    items: RefCell<BTreeMap<String, String>>,
    quota: Option<usize>,
}

impl Memory {
    fn used(&self) -> usize {
        let items = self.items.borrow();
        items.iter().map(|(k, v)| units(k) + units(v)).sum()
    }

    fn has(&self, name: &str) -> bool {
        self.items.borrow().contains_key(name)
    }
}

impl Store for Memory {
    fn get(&self, name: &str) -> Option<String> {
        self.items.borrow().get(name).cloned()
    }

    fn set(&self, name: &str, value: &str) -> bool {
        let old = self.get(name).map_or(0, |old| units(name) + units(&old));
        let used = self.used() - old + units(name) + units(value);
        if self.quota.is_some_and(|quota| used > quota) {
            return false;
        }
        self.items.borrow_mut().insert(name.into(), value.into());
        true
    }

    fn remove(&self, name: &str) {
        self.items.borrow_mut().remove(name);
    }

    fn names(&self) -> Vec<String> {
        self.items.borrow().keys().cloned().collect()
    }
}

fn sample(name: &str) -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/api");
    fs::read_to_string(dir.join(name)).unwrap()
}

/// 契約の見本の出来事。すべての種類が入り、版は `from` から1ずつ進む。
fn sample_events(from: Rev) -> Vec<EventEnvelope> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/api");
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("event_"))
        .collect();
    names.sort();
    let mut texts: Vec<String> = names.iter().map(|name| sample(name)).collect();
    // 見本のない種類。中身の型は `thread_post_added` と同じ。
    texts.push(
        sample("event_thread_post_added.json")
            .replace("thread_post_added", "thread_post_draft_updated"),
    );
    let mut kinds: Vec<String> = Vec::new();
    let events = (from.0 + 1..)
        .zip(&texts)
        .map(|(rev, text)| {
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            kinds.push(value["event"]["kind"].as_str().unwrap().to_owned());
            let mut event: EventEnvelope = serde_json::from_value(value).unwrap();
            event.rev = Rev(rev);
            // 見本の時刻はどれも同じなので、版と一緒に進める。
            event.at = Timestamp::from_unix_secs(event.at.unix_secs() + rev).unwrap();
            event
        })
        .collect();
    for kind in EVENT_KINDS {
        assert!(kinds.iter().any(|k| k == kind), "{kind} の見本がない");
    }
    events
}

fn kind(event: &EventEnvelope) -> String {
    let value = serde_json::to_value(&event.event).unwrap();
    value["kind"].as_str().unwrap().to_owned()
}

/// 画面の側（`sync`）と同じ順で、状態と控えを進めるもの。
struct Live {
    snapshot: StateSnapshot,
    stash: Stash,
}

impl Live {
    fn new(base: &str) -> Self {
        let snapshot: StateSnapshot = serde_json::from_str(base).unwrap();
        let mut stash = Stash::default();
        stash.restart(base.to_owned(), snapshot.rev);
        Self { snapshot, stash }
    }

    fn receive(&mut self, event: EventEnvelope) {
        let text = serde_json::to_string(&event).unwrap();
        let keep = changes_state(&event.event);
        if deck::apply(&mut self.snapshot, event) == Applied::Changed && keep {
            self.stash.push(&text);
        }
    }

    fn save(&self, store: &Memory) {
        self.stash
            .save(store, self.snapshot.rev, self.snapshot.generated_at, NOW);
    }
}

/// 見本の全体の応答。サービスが返すのと同じ、詰めた JSON。
fn base() -> String {
    let snapshot: StateSnapshot = serde_json::from_str(&sample("state_snapshot.json")).unwrap();
    serde_json::to_string(&snapshot).unwrap()
}

/// 前の版の書き方。型から書き出して、[`STORAGE_KEY`] だけに置く。
fn save_like_before(store: &Memory, snapshot: &StateSnapshot) {
    store.set(STORAGE_KEY, &serde_json::to_string(snapshot).unwrap());
}

/// 前の版の読み方。[`STORAGE_KEY`] だけを読む。
fn load_like_before(store: &Memory) -> Option<StateSnapshot> {
    serde_json::from_str(&store.get(STORAGE_KEY)?).ok()
}

fn draft(store: &Memory, name: &str, size: usize) {
    assert!(draft_store::write(
        store,
        name,
        &"a".repeat(size),
        false,
        NOW - 1000.0
    ));
}

/// 何も入っていない、古い時刻の全体の応答。見本の出来事は、これに当てるとどれも中身を変える
/// （見本の全体には、同じ値がもう入っているものが多い）。
fn empty_base() -> String {
    r#"{"rev":1,"generated_at":"2020-01-01T00:00:00Z","projects":[],"works":[],"sessions":[],"bindings":[],"attention":[],"sources":[]}"#
        .to_owned()
}

#[test]
fn restores_the_state_after_every_kind_of_event() {
    let mut changed = Vec::new();
    for base in [base(), empty_base()] {
        let store = Memory::default();
        let mut live = Live::new(&base);
        live.save(&store);
        assert_eq!(load(&store), Some(live.snapshot.clone()));
        for event in sample_events(live.snapshot.rev) {
            let shown = format!("{event:?}");
            let kind = kind(&event);
            let mut before = live.snapshot.clone();
            live.receive(event);
            before.rev = live.snapshot.rev;
            before.generated_at = live.snapshot.generated_at;
            if before != live.snapshot {
                changed.push(kind);
            }
            live.save(&store);
            assert_eq!(load(&store), Some(live.snapshot.clone()), "{shown}");
        }
    }
    // 中身を変えるはずの種類が、実際に変えたか。変えない見本では、残し忘れに気づけない。
    changed.sort();
    changed.dedup();
    assert_eq!(
        changed,
        [
            "agent_settings_updated",
            "attention_opened",
            "attention_resolved",
            "binding_added",
            "binding_removed",
            "dot_approval_updated",
            "idea_issue_setting_updated",
            "project_updated",
            "session_updated",
            "source_updated",
            "track_updated",
            "work_updated",
        ]
    );
}

#[test]
fn an_event_that_is_not_kept_only_moves_the_revision() {
    let before: StateSnapshot = serde_json::from_str(&base()).unwrap();
    for event in sample_events(before.rev) {
        if changes_state(&event.event) {
            continue;
        }
        let shown = format!("{event:?}");
        let mut after = before.clone();
        assert_eq!(deck::apply(&mut after, event), Applied::Changed, "{shown}");
        after.rev = before.rev;
        after.generated_at = before.generated_at;
        assert_eq!(after, before, "{shown}");
    }
}

#[test]
fn message_bodies_are_not_stored() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    let bodies = [
        "message_appended",
        "message_delta",
        "turn_finished",
        "timeline_appended",
        "report_posted",
        "thread_created",
        "thread_post_added",
        "thread_post_draft_updated",
        "thread_session_started",
    ];
    let mut received = 0;
    for event in sample_events(live.snapshot.rev) {
        if bodies.contains(&kind(&event).as_str()) {
            live.receive(event);
            received += 1;
        }
    }
    assert!(received >= bodies.len());
    live.save(&store);
    assert_eq!(store.get(EVENTS_KEY).unwrap().lines().count(), 1);
    assert_eq!(load(&store), Some(live.snapshot));
}

#[test]
fn fetching_the_whole_state_drops_the_events() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    for event in sample_events(live.snapshot.rev) {
        live.receive(event);
    }
    live.save(&store);
    let fetched = serde_json::to_string(&live.snapshot).unwrap();
    live.stash.restart(fetched.clone(), live.snapshot.rev);
    live.save(&store);
    assert_eq!(store.get(STORAGE_KEY), Some(fetched));
    assert_eq!(store.get(EVENTS_KEY).unwrap().lines().count(), 1);
    assert_eq!(load(&store), Some(live.snapshot));
}

#[test]
fn an_unreadable_event_drops_itself_and_what_follows() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    let events: Vec<_> = sample_events(live.snapshot.rev)
        .into_iter()
        .filter(|event| changes_state(&event.event))
        .collect();
    let mut expected = live.snapshot.clone();
    for (index, event) in events.into_iter().enumerate() {
        if index == 3 {
            expected = live.snapshot.clone();
            live.stash.push(r#"{"rev":1,"at":"壊れた"#);
        }
        live.receive(event);
    }
    assert_ne!(live.snapshot, expected);
    live.save(&store);
    assert_eq!(load(&store), Some(expected));
}

#[test]
fn an_unreadable_state_is_removed_with_its_events() {
    for text in ["", "{\"rev\":1}", "not json"] {
        let store = Memory::default();
        store.set(STORAGE_KEY, text);
        store.set(EVENTS_KEY, "1 2 3 4");
        assert_eq!(load(&store), None);
        assert!(store.names().is_empty());
    }
    // 全体だけが消された（ほかの保存や前の版が消した）あとの列も残さない。
    let store = Memory::default();
    store.set(EVENTS_KEY, "1 2 3 4");
    assert_eq!(load(&store), None);
    assert!(store.names().is_empty());
}

#[test]
fn unreadable_heads_leave_the_state_as_it_was() {
    let base = base();
    let snapshot: StateSnapshot = serde_json::from_str(&base).unwrap();
    let (rev, len) = (snapshot.rev.0, base.len());
    for head in [
        String::new(),
        "x".into(),
        format!("{rev} {len}"),
        format!("{rev} {len} 9999"),
        format!("{rev} {} 9999 1", len + 1),
        format!("{} {len} 9999 1", rev + 1),
        format!("{rev} {len} 9999 {}", i64::MAX),
    ] {
        let store = Memory::default();
        store.set(STORAGE_KEY, &base);
        store.set(EVENTS_KEY, &head);
        assert_eq!(load(&store), Some(snapshot.clone()), "{head}");
    }
}

#[test]
fn reads_what_the_previous_version_stored() {
    let store = Memory::default();
    let snapshot: StateSnapshot = serde_json::from_str(&base()).unwrap();
    save_like_before(&store, &snapshot);
    assert_eq!(load(&store), Some(snapshot));
}

#[test]
fn the_previous_version_reads_the_last_whole_state() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    for event in sample_events(live.snapshot.rev) {
        live.receive(event);
    }
    live.save(&store);
    // 前の版は出来事の列を知らないので、最後に取った全体が出る。
    assert_eq!(
        load_like_before(&store),
        Some(serde_json::from_str(&base()).unwrap())
    );
}

#[test]
fn events_left_behind_by_the_previous_version_are_not_applied() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    let mut events = sample_events(live.snapshot.rev).into_iter();
    for event in events.by_ref().take(12) {
        live.receive(event);
    }
    live.save(&store);
    // 前の版に戻して使い、また新しい版にする。前の版は出来事の列を消さない。
    let mut before = live.snapshot.clone();
    for event in events {
        deck::apply(&mut before, event);
    }
    save_like_before(&store, &before);
    assert!(store.has(EVENTS_KEY));
    assert_eq!(load(&store), Some(before));
    // 新しい版が次に書けば、両方が書き直される。
    live.save(&store);
    assert_eq!(load(&store), Some(live.snapshot));
}

#[test]
fn two_tabs_do_not_mix_their_events() {
    let store = Memory::default();
    let mut one = Live::new(&base());
    let mut two = Live::new(&base());
    let events = sample_events(one.snapshot.rev);
    for event in events.iter().take(8).cloned() {
        two.receive(event);
    }
    let fetched = serde_json::to_string(&two.snapshot).unwrap();
    two.stash.restart(fetched, two.snapshot.rev);
    one.save(&store);
    two.save(&store);
    assert_eq!(load(&store), Some(two.snapshot));
    one.receive(events[10].clone());
    one.save(&store);
    assert_eq!(load(&store), Some(one.snapshot));
}

#[test]
fn a_stored_state_of_the_same_length_is_still_replaced() {
    let store = Memory::default();
    let one = Live::new(&base());
    one.save(&store);
    // 版と長さが同じで、中身だけが違う応答（計算した欄だけが変わったときなど）。
    let time = one.snapshot.generated_at.to_string();
    let later = Timestamp::from_unix_secs(one.snapshot.generated_at.unix_secs() + 1).unwrap();
    let two = Live::new(&base().replacen(&time, &later.to_string(), 1));
    assert_eq!(one.stash.base.len(), two.stash.base.len());
    assert_ne!(one.snapshot, two.snapshot);
    two.save(&store);
    assert_eq!(store.get(STORAGE_KEY), Some(two.stash.base));
}

#[test]
fn text_over_the_limit_is_let_go_until_the_next_whole_state() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    live.save(&store);
    live.stash.push(&" ".repeat(MAX_CHARS));
    live.stash.push("{}");
    assert!(live.stash.base.is_empty() && live.stash.events.is_empty());
    live.save(&store);
    assert!(store.names().is_empty());
    live.stash
        .restart(" ".repeat(MAX_CHARS + 1), live.snapshot.rev);
    assert!(live.stash.base.is_empty());
    live.save(&store);
    assert!(store.names().is_empty());
    live.stash.restart(base(), live.snapshot.rev);
    live.save(&store);
    assert_eq!(load(&store), Some(live.snapshot));
}

#[test]
fn the_limit_counts_both_items() {
    let store = Memory::default();
    let mut live = Live::new(&base());
    let fits = |live: &Live| {
        let events = live
            .stash
            .events_text(live.snapshot.rev, live.snapshot.generated_at);
        MAX_CHARS - live.stash.base.len() - events.len()
    };
    // 空白は読むときに捨てられるので、中身を変えずに長さだけを合わせられる。
    let room = fits(&live);
    live.stash.events = format!("\n{}", " ".repeat(room - 1));
    live.save(&store);
    assert!(store.has(STORAGE_KEY) && store.has(EVENTS_KEY));
    live.stash.events.push(' ');
    live.save(&store);
    assert!(store.names().is_empty());
}

#[test]
fn a_full_store_gives_up_drafts_before_the_state() {
    let mut live = Live::new(&base());
    let quota = units(&base()) + SLACK_UNITS;
    let store = Memory {
        quota: Some(quota),
        ..Memory::default()
    };
    live.save(&store);
    // 残りを下書きで埋める。
    draft(&store, "deck-web.draft:a", 10_000);
    draft(&store, "deck-web.draft:b", 10_000);
    let left = quota - store.used();
    store.set("other", &"o".repeat(left - units("other")));
    for event in sample_events(live.snapshot.rev) {
        live.receive(event);
    }
    live.save(&store);
    assert_eq!(load(&store), Some(live.snapshot));
    assert!(!store.has("deck-web.draft:a"));
    assert!(store.has("other"));
}

#[test]
fn room_left_by_the_old_events_is_not_taken_from_drafts_again() {
    // 前の列が大きいところへ、列の分より少し大きく育った全体を書く。
    let mut live = Live::new(&base());
    let filler = " ".repeat(200_000);
    live.stash.events = format!("\n{filler}");
    let store = Memory {
        quota: Some(2 * units(&filler) + 100_000),
        ..Memory::default()
    };
    live.save(&store);
    let names: Vec<String> = (0..6).map(|i| format!("deck-web.draft:{i}")).collect();
    for name in &names {
        draft(&store, name, 30_000);
    }
    let left = store.quota.unwrap() - store.used();
    store.set("other", &"o".repeat(left - units("other")));
    let grown = format!("{}{filler}{}", base(), " ".repeat(1_000));
    live.stash.restart(grown, live.snapshot.rev);
    live.save(&store);
    assert_eq!(load(&store), Some(live.snapshot));
    // 足りないのは 1,000 とゆとり（64K）なので、30,000 の下書きを3つだけ手放す。
    assert_eq!(names.iter().filter(|name| store.has(name)).count(), 3);
}

#[test]
fn a_state_that_cannot_be_written_leaves_nothing_old() {
    let mut live = Live::new(&base());
    let store = Memory {
        quota: Some(units(&base()) + 200),
        ..Memory::default()
    };
    live.save(&store);
    assert!(store.has(STORAGE_KEY));
    for event in sample_events(live.snapshot.rev) {
        live.receive(event);
    }
    live.save(&store);
    assert!(store.names().is_empty());
}
