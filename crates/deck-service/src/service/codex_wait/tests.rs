use std::fs;
use std::sync::Arc;

use super::super::checkpoints::tests::{service, work_session};
use super::super::diff::DiffPlaces;
use super::*;
use crate::codex_copy::head;
use crate::codex_copy::tests::{Place, put};
use crate::codex_workshop::Workshop;

struct Desk {
    _home: tempfile::TempDir,
    service: Service,
    place: Place,
    id: SessionId,
    workshop: Arc<Workshop>,
}

impl Desk {
    /// `a.txt` を書き換え終わった Codex の写しがあり、取り込みを待っている作業。
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let place = Place::new(|_| {});
        service
            .enable_session_diff(DiffPlaces {
                roots: vec![place.dir.path().to_path_buf()],
                bases: Default::default(),
            })
            .unwrap();
        let id = work_session(&service, &place.worktree);
        let shown = head(&place.worktree, &place.clone).unwrap();
        place
            .copies
            .make(&id, &place.worktree, &place.clone, &shown)
            .unwrap();
        put(&place.copies.tree(&id).unwrap(), "a.txt", "2\n");
        let root = place.worktree.ancestors().nth(3).unwrap();
        let clone = place.clone.clone();
        let workshop = Arc::new(Workshop::new(
            root,
            &place.dir.path().join("data"),
            Box::new(move |_| Some(clone.clone())),
        ));
        service.enable_codex_workshop(workshop.clone());
        service.note_codex_ended(&id);
        Self {
            _home: home,
            service,
            place,
            id,
            workshop,
        }
    }

    fn look(&self) -> Look {
        let Place { copies, clone, .. } = &self.place;
        let look = self
            .service
            .look_at_codex_changes(copies, &self.id, clone, None);
        look.unwrap()
    }

    fn outcome(&self) -> Option<Outcome> {
        let end = self.workshop.end(&self.id).unwrap();
        end.outcome.map(|(outcome, _)| outcome)
    }

    fn take(&self) -> Import {
        let version = self.look().version;
        let nothing = BTreeSet::new();
        self.service
            .take_codex_changes(&self.id, &version, &nothing)
            .unwrap()
    }

    fn text(&self) -> String {
        fs::read_to_string(self.place.worktree.join("a.txt")).unwrap()
    }

    /// 書き終えた後、終わり方を残す前に落ちたことにする。`state` は、計画に残った様子。
    fn crash(&self, state: &str, text: &str) {
        self.take();
        let record = self.place.copies.record(&self.id).unwrap();
        let plan = record.join("plan.json");
        let saved = fs::read_to_string(&plan).unwrap();
        fs::write(&plan, saved.replace("\"done\"", state)).unwrap();
        fs::write(self.place.worktree.join("a.txt"), text).unwrap();
        self.workshop.set_end(&self.id, &End::default()).unwrap();
        self.service.note_codex_ended(&self.id);
    }
}

#[test]
fn a_waiting_folder_is_not_tidied() {
    let desk = Desk::new();
    let dir = fs::canonicalize(&desk.place.worktree).unwrap();
    assert!(desk.service.holds_for_import(&dir));
    assert!(desk.service.holds_for_import(dir.parent().unwrap()));
    // 守りではないので、始めるのは断らない。
    assert!(!desk.service.is_off_limits(&dir));
    desk.service.drop_codex_changes(&desk.id).unwrap();
    assert!(!desk.service.holds_for_import(&dir));
}

#[test]
fn taking_the_changes_ends_the_wait() {
    let desk = Desk::new();
    assert_eq!(desk.take().state, State::Done);
    assert_eq!(desk.outcome(), Some(Outcome::Applied));
    assert!(!desk.service.awaits_import(&desk.id));
    assert_eq!(desk.text(), "2\n");
}

#[test]
fn an_import_finished_before_the_crash_is_recorded() {
    let desk = Desk::new();
    desk.crash("\"done\"", "2\n");
    desk.service.settle_codex_waits();
    assert_eq!(desk.outcome(), Some(Outcome::Applied));
}

#[test]
fn an_import_cut_short_is_finished_at_the_next_start() {
    let desk = Desk::new();
    desk.crash("\"writing\"", "1\n");
    desk.service.recover_codex_imports();
    assert_eq!(desk.outcome(), Some(Outcome::Applied));
    assert_eq!(desk.text(), "2\n");
}

#[test]
fn a_standby_start_neither_looks_nor_expires() {
    let mut desk = Desk::new();
    desk.service.standby = true;
    let before = desk.workshop.end(&desk.id).unwrap();
    desk.service.settle_codex_waits();
    desk.service.recover_codex_imports();
    assert_eq!(desk.workshop.end(&desk.id).unwrap(), before);
    assert!(desk.service.codex_changes(&desk.id).is_err());
}

/// 書いている途中の計画が残ったまま捨てたら、次の起動は続けない。
#[test]
fn a_dropped_import_is_not_resumed_at_the_next_start() {
    let desk = Desk::new();
    desk.crash("\"writing\"", "1\n");
    desk.service.drop_codex_changes(&desk.id).unwrap();
    assert!(
        !desk
            .place
            .copies
            .record(&desk.id)
            .unwrap()
            .join("plan.json")
            .exists()
    );
    desk.service.recover_codex_imports();
    assert_eq!(desk.outcome(), Some(Outcome::Discarded));
    assert_eq!(desk.text(), "1\n");
}

/// 捨てた後、計画を消す前に落ちたもの。
#[test]
fn a_plan_left_behind_by_a_drop_is_not_resumed() {
    let desk = Desk::new();
    desk.crash("\"writing\"", "1\n");
    let mut end = desk.workshop.end(&desk.id).unwrap();
    end.outcome = Some((Outcome::Discarded, Timestamp::from_unix_secs(0).unwrap()));
    desk.workshop.set_end(&desk.id, &end).unwrap();
    desk.service.recover_codex_imports();
    assert_eq!(desk.outcome(), Some(Outcome::Discarded));
    assert_eq!(desk.text(), "1\n");
    let record = desk.place.copies.record(&desk.id).unwrap();
    assert!(!record.join("plan.json").exists());
}

#[test]
fn a_track_is_quiet_only_while_nothing_else_needs_watching() {
    let home = tempfile::tempdir().unwrap();
    let service = service(home.path());
    let id = work_session(&service, home.path());
    let state = lock(&service.inner).store.state().unwrap();
    let base = state.sessions.into_iter().find(|s| s.id == id).unwrap();
    let session = |name: &str, provider, state, secs| AgentSession {
        id: SessionId(name.into()),
        provider,
        state,
        started_at: Timestamp::from_unix_secs(secs),
        ..base.clone()
    };
    let codex = session("x", Provider::Codex, SessionState::Done, 2);
    let done = session("d", Provider::ClaudeCode, SessionState::Done, 1);
    let failed = session("f", Provider::ClaudeCode, SessionState::Failed, 1);
    let later = session("l", Provider::ClaudeCode, SessionState::Done, 3);
    let waiting = [codex.id.clone()];
    let quiet = |work: &[&AgentSession]| only_waits_for_import(work, &waiting, |_| false);
    assert!(quiet(&[&done, &codex]));
    assert!(!quiet(&[&failed, &codex]));
    assert!(!quiet(&[&codex, &later]));
    assert!(!quiet(&[&done]));
    // Codex より前に止まった会話は、見張らない。
    assert!(only_waits_for_import(&[&failed, &codex], &waiting, |_| {
        true
    }));
}
