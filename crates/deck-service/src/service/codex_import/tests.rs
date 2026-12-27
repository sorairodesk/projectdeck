use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use super::super::checkpoints::tests::{service, work_session};
use super::super::checkpoints::{IMPORTING, RESTORING};
use super::super::diff::DiffPlaces;
use super::super::worktree_hooks::pretend_setup;
use super::*;
use crate::codex_copy::head;
use crate::codex_copy::tests::{Place, put};
use crate::codex_import::State;

struct Desk {
    _home: tempfile::TempDir,
    service: Service,
    place: Place,
    id: SessionId,
    dir: PathBuf,
}

impl Desk {
    /// `a.txt` を書き換え終わった Codex の写しがある作業。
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
        let copies = &place.copies;
        copies
            .make(&id, &place.worktree, &place.clone, &shown)
            .unwrap();
        put(&copies.tree(&id).unwrap(), "a.txt", "2\n");
        let dir = fs::canonicalize(&place.worktree).unwrap();
        Self {
            _home: home,
            service,
            place,
            id,
            dir,
        }
    }

    fn look(&self) -> Look {
        let Place { copies, clone, .. } = &self.place;
        let look = self
            .service
            .look_at_codex_changes(copies, &self.id, clone, None);
        look.unwrap()
    }

    fn import(&self, look: &Look) -> Result<Import, ApiError> {
        let nothing = BTreeSet::new();
        self.service
            .import_codex_changes(&self.place.copies, &self.id, &look.version, &nothing)
    }

    fn text(&self) -> String {
        fs::read_to_string(self.dir.join("a.txt")).unwrap()
    }

    /// 書き始めてすぐ落ちたことにする。
    fn crash(&self) {
        self.import(&self.look()).unwrap();
        self.crash_again("1\n");
    }

    fn crash_again(&self, text: &str) {
        let plan = self
            .place
            .copies
            .record(&self.id)
            .unwrap()
            .join("plan.json");
        let saved = fs::read_to_string(&plan).unwrap();
        fs::write(&plan, saved.replace("\"done\"", "\"writing\"")).unwrap();
        fs::write(self.dir.join("a.txt"), text).unwrap();
    }

    fn refused(&self) -> Option<String> {
        let dir = self.dir.to_string_lossy();
        self.service
            .ensure_dir_free(&dir)
            .err()
            .map(|error| error.message)
    }
}

#[test]
fn an_import_waits_for_everything_that_uses_the_folder() {
    let desk = Desk::new();
    let look = desk.look();
    let service = &desk.service;

    pretend_setup(&desk.dir, true);
    assert!(desk.import(&look).unwrap_err().message.contains("setup"));
    // 「チェックポイントへ戻す」は、setup を待たない。
    let restore = service.ensure_worktree_idle(&desk.id, &desk.dir, Rewrite::Restore, true);
    assert_eq!(desk.refused().as_deref(), Some(RESTORING));
    assert!(service.is_off_limits(&desk.dir));
    drop(restore);
    assert!(!service.is_off_limits(&desk.dir));
    pretend_setup(&desk.dir, false);

    let until = service.clock.now().unix_secs() + 60;
    service.drain_until.store(until, Ordering::SeqCst);
    assert!(desk.import(&look).is_err());
    service.drain_until.store(0, Ordering::SeqCst);

    assert_eq!(desk.text(), "1\n");
    let import = desk.import(&look).unwrap();
    assert_eq!((import.state, desk.text().as_str()), (State::Done, "2\n"));
    assert_eq!(desk.refused(), None);
    // 断ったわけは、そのまま伝わる。
    let again = desk.import(&look).unwrap_err();
    assert_eq!(again.message, ImportError::Started.to_string());
}

/// 印は、片付けが確かめてから外し終わるまで付かない。
#[test]
fn the_mark_waits_for_the_folder_to_be_tidied() {
    let desk = Desk::new();
    let marked = || {
        let service = &desk.service;
        let mark = service.ensure_worktree_idle(&desk.id, &desk.dir, Rewrite::Import, true);
        assert_eq!(desk.refused().as_deref(), Some(IMPORTING));
        assert!(service.is_off_limits(&desk.dir.join("sub")));
        assert_eq!(
            service.ensure_not_restoring(&desk.id).unwrap_err().message,
            IMPORTING
        );
        assert!(
            service
                .start_worktree_preview(&desk.dir)
                .unwrap_err()
                .message
                == IMPORTING
        );
        drop(mark);
        assert_eq!(desk.refused(), None);
    };
    std::thread::scope(|scope| {
        let tidying = crate::workspace::handed_out();
        let waits = scope.spawn(marked);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(lock(&desk.service.importing).is_empty() && !waits.is_finished());
        drop(tidying);
    });
}

#[test]
fn an_import_cut_short_is_marked_and_continued_at_the_next_start() {
    let desk = Desk::new();
    desk.crash();
    let copies = &desk.place.copies;
    desk.service.mark_unfinished_codex_imports(copies);
    assert_eq!(desk.refused().as_deref(), Some(IMPORTING));
    let resumed = desk.service.resume_codex_imports(copies);
    assert!(
        matches!(&resumed[..], [(id, Ok(import))] if *id == desk.id && import.state == State::Done)
    );
    assert_eq!((desk.refused(), desk.text().as_str()), (None, "2\n"));
    assert!(desk.service.resume_codex_imports(copies).is_empty());

    // 止まったものは、利用者が続ける。
    desk.crash_again("mine\n");
    let resumed = desk.service.resume_codex_imports(copies);
    assert!(matches!(&resumed[0].1, Ok(import) if matches!(import.state, State::Stopped(_))));
    assert_eq!(desk.refused(), None);
    fs::write(desk.dir.join("a.txt"), "1\n").unwrap();
    let import = desk
        .service
        .continue_codex_import(copies, &desk.id)
        .unwrap();
    assert_eq!((import.state, desk.text().as_str()), (State::Done, "2\n"));
}

/// 待機の起動の作業フォルダは、本番のもの。
#[test]
fn a_standby_start_touches_nothing() {
    let mut desk = Desk::new();
    let look = desk.look();
    desk.crash();
    desk.service.standby = true;
    let copies = &desk.place.copies;
    desk.service.mark_unfinished_codex_imports(copies);
    assert_eq!(desk.refused(), None);
    assert!(desk.service.resume_codex_imports(copies).is_empty());
    assert!(desk.import(&look).is_err());
    assert!(
        desk.service
            .continue_codex_import(copies, &desk.id)
            .is_err()
    );
    let clone = &desk.place.clone;
    let looked = desk
        .service
        .look_at_codex_changes(copies, &desk.id, clone, None);
    assert!(looked.is_err());
    assert_eq!(desk.text(), "1\n");
}
