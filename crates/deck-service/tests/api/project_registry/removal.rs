//! 画面から足した企画を外す（#419）。

use deck_agent::StartFrom;
use deck_service::{CheckResults, FailedChecks, FixLoop, FixLoopSettings};

use super::*;
use crate::limit_move::{finished, look};
use crate::limit_resume::{BACK, asked, stopped};
use crate::overlap_watch::worktrees;
use crate::start_queue::{badge, one_slot, put_state, start, started_session};

mod leftovers;
mod not_in_use;

impl Deck {
    async fn remove(&self, name: &str) -> Response {
        self.post(REMOVE, &json!({"id": name})).await
    }

    async fn removed(&self, name: &str) -> ProjectRegistry {
        read(self.remove(name).await).await
    }

    /// 外すのを断られて、ファイルも DB も変わらないことを見る。断る文を返す。
    async fn kept(&self, name: &str, kind: ApiErrorKind) -> String {
        let before = (self.file(), self.state().await.projects);
        let refusal = error(self.remove(name).await, kind).await;
        assert_eq!((self.file(), self.state().await.projects), before);
        refusal.message
    }

    async fn is_active(&self, name: &str) -> bool {
        self.project(name).await.unwrap().active
    }

    pub(super) async fn track(&self, name: &str, issue: u32) -> Track {
        let state = self.state().await;
        let mut cards = state.tracks.into_iter().map(|card| card.track);
        cards
            .find(|track| {
                track.project == id(name)
                    && track.links.iter().any(|link| {
                        let item = link.item.github();
                        item.is_some_and(|item| item.number().0 == issue)
                    })
            })
            .unwrap()
    }

    async fn put_in(&self, track: &TrackId, column: Column, key: &str) {
        let body = json!({"column": column, "idempotency_key": key});
        let _: Track = read(self.post(&format!("/v2/tracks/{track}"), &body).await).await;
    }

    /// `after` が終わったら自動で始める。
    async fn starts_after(&self, track: &TrackId, after: &TrackId) {
        let body = json!({
            "after": [after], "auto_start": true, "prompt": "続き", "idempotency_key": "after",
        });
        let path = format!("/v2/tracks/{track}/after");
        let _: Track = read(self.post(&path, &body).await).await;
    }

    pub(super) async fn bot(&self, name: &str) {
        let auto = json!({
            "project": name, "kind": "start_session", "mode": "auto",
            "idempotency_key": format!("auto-{name}"),
        });
        for (path, body) in [
            ("/v2/coordinators", &json!({"project": name})),
            ("/v2/dot-approvals", &auto),
        ] {
            let _: Value = read(self.post(path, body).await).await;
        }
    }

    /// 自動の開始を待つ Track を、企画 `app` の #1 として Todo に置く。
    pub(super) async fn refactor_in_todo(&self) {
        let mut refactor = work("app", "me/app", 1);
        refactor.tags = vec![Tag("refactor".into()), Tag("lane:api".into())];
        self.load(vec![refactor]);
        let track = self.track("app", 1).await;
        assert!(track.auto_start.is_some());
        self.put_in(&track.id, Column::Todo, "todo").await;
    }

    async fn start(&self, target: BindingTarget, key: &str) -> Response {
        let body = json!({"role": "work", "target": target, "idempotency_key": key});
        self.post("/v2/sessions", &body).await
    }

    async fn work(&self, name: &str, issue: u32) -> SessionId {
        let target = BindingTarget::Track(self.track(name, issue).await.id);
        let started: SessionResponse =
            read(self.start(target, &format!("{name}-{issue}")).await).await;
        started.session.id
    }

    fn put(&self, id: &SessionId, state: SessionState, name: Option<&str>, cwd: Option<&Path>) {
        let mut session = session(&id.0, state);
        session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        session.role = Some(SessionRole::Work);
        session.name = name.map(String::from);
        if let Some(cwd) = cwd {
            session.cwd = Some(cwd.display().to_string());
        }
        self.h.emit(vec![DeckEvent::SessionUpdated(session)]);
    }

    /// GitHub の作業を `works` にして取り込む。
    fn load(&self, works: Vec<WorkSummary>) {
        let projects = self.source.fetch_projects().unwrap().items;
        let mut source = self.h.works.lock().unwrap();
        source.projects = projects;
        source.works = works;
        drop(source);
        self.h.service.poll_works().unwrap();
    }

    /// 送った発言と、起動の指示。
    fn said(&self) -> Vec<String> {
        let calls = self.h.runtime.calls().into_iter();
        calls
            .filter_map(|call| match call {
                RuntimeCall::Send { text, .. } => Some(text),
                RuntimeCall::Start(spec) => Some(spec.prompt.unwrap_or_default()),
                _ => None,
            })
            .collect()
    }

    /// 定期の処理を1回ずつ動かす。
    fn round(&self) {
        let service = &self.h.service;
        service.poll_github_changes().unwrap();
        service.poll_work_prs().unwrap();
        service.advance_merge_queue().unwrap();
        service.notify_todo_tracks().unwrap();
        service.start_ready_tracks().unwrap();
        service.watch_stalls().unwrap();
        service.watch_overlaps().unwrap();
        service.watch_leftover_tracks().unwrap();
        service.tick_coordinators();
    }
}

fn startable(dir: &Path) -> Deck {
    let cloned = vec!["o/r", "me/app"];
    deck_with(
        dir,
        Setup {
            cloned,
            ..Setup::default()
        },
    )
}

fn work(name: &str, target: &str, issue: u32) -> WorkSummary {
    let mut work = work_summary(issue, Column::Idea);
    work.work = WorkRef {
        project: id(name),
        repo: repo(target),
        issue: IssueNumber(issue),
    };
    work
}

fn with_pr(mut work: WorkSummary, head: &str, ci: CiState) -> WorkSummary {
    let mut open = pr(PrState::Open);
    open.head_sha = Some(head.into());
    open.ci = Some(ci);
    work.pr = Some(open);
    work
}

/// 落ちた検査を読んだ回数を数える。いつも出そろっていないので、読み直しが続く。
#[derive(Clone, Default)]
struct Checks(Arc<AtomicUsize>);

impl FailedChecks for Checks {
    fn failed_checks(&self, _: &RepoRef, _: &str) -> Result<CheckResults, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(CheckResults {
            failed: vec!["test".into()],
            pending: true,
            ..Default::default()
        })
    }
}

/// 外しても、記録はすべて残る。同じ ID とリポジトリで足すと続きになり、「使う」に戻る。外した形は、起動し直しても
/// 変わらない。
#[tokio::test]
async fn a_removed_project_comes_back_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let first = deck(dir.path());
    first.added("app", "me/app").await;
    first.fetch();
    let track = first.track("app", 1).await;

    let list = first.removed("app").await;
    let removed_at = list.projects[0].removed_at;
    assert!(removed_at.is_some() && !list.projects[0].startable);
    assert!(!first.is_active("app").await);
    assert_eq!(first.track("app", 1).await, track);
    // もう一度外しても、同じ応答が返る。
    first.h.advance(60);
    assert_eq!(first.removed("app").await, list);
    // GitHub はもう読まない。
    let asked = first.gh.calls();
    first.fetch();
    let calls = first.gh.0.lock().unwrap().calls.split_off(asked);
    assert!(
        calls.iter().all(|call| !call.contains("me/app")),
        "{calls:?}"
    );

    drop(first);
    let again = deck(dir.path());
    assert_eq!(again.list().await, list);
    // 企画の設定からは「使う」にできない。
    let on = json!({"active": true});
    let refusal = again.post("/v2/projects/app/active", &on).await;
    let refusal = error(refusal, ApiErrorKind::Conflict).await;
    assert!(refusal.message.contains("足し直す"), "{refusal:?}");
    // 別の ID では足せず、前の ID が文に出る。
    let message = again
        .refused(&wanted("other", "me/app"), ApiErrorKind::Conflict)
        .await;
    assert!(message.contains("「app」"), "{message}");

    let list = again.added("app", "me/app").await;
    assert_eq!(list.projects[0].removed_at, None);
    assert!(again.is_active("app").await);
    again.fetch();
    assert_eq!(again.track("app", 1).await.id, track.id);
    // 使っている企画は、今までどおり切り替えられる。
    for active in [false, true] {
        let _: ProjectSummary = read(
            again
                .post("/v2/projects/app/active", &json!({"active": active}))
                .await,
        )
        .await;
    }
}

/// 設定のファイルの企画と、ない企画は外せない。設定のファイルに負けた件は、ファイルの印だけが変わる。
#[tokio::test]
async fn only_added_projects_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let entry = |name: &str, target: &str| {
        let (owner, name_of_repo) = target.split_once('/').unwrap();
        json!({"id": name, "name": name, "added_at": "2026-12-22T07:00:00Z",
               "repos": [{"owner": owner, "name": name_of_repo}]})
    };
    let broken = json!({"id": "strange", "shape": "new"});
    let saved = json!({"projects": [entry("mine", "o/r"), entry("P", "me/x"), broken]});
    fs::write(dir.path().join(FILE), saved.to_string()).unwrap();
    let deck = deck(dir.path());
    for (name, kind, part) in [
        ("p", ApiErrorKind::Conflict, "設定のファイル"),
        ("strange", ApiErrorKind::Conflict, FILE),
        ("nothing", ApiErrorKind::Invalid, "「nothing」"),
    ] {
        let message = deck.kept(name, kind).await;
        assert!(message.contains(part), "{message}");
    }
    // 同じリポジトリで負けた件は、外した企画になる。
    let list = deck.removed("mine").await;
    let removed: Vec<_> = list.projects.iter().map(|p| p.id.0.as_str()).collect();
    assert_eq!(removed, ["mine"]);
    // 同じ ID で負けた件を外しても、設定のファイルの企画は動き続ける。
    let list = deck.removed("P").await;
    assert_eq!(list.projects.len(), 1);
    assert!(list.unused[0].reason.contains("「使う」に戻す"), "{list:?}");
    assert!(deck.is_active("p").await);
    let file = deck.file().unwrap();
    assert!(file["projects"][1]["removed_at"].is_string());
    let target = BindingTarget::Track(deck.track("p", 1).await.id);
    let _: SessionResponse = read(deck.start(target, "p").await).await;
}

/// 作業の会話が動いている間は外せない。始まったばかりのものも数える。待機中なら外せる。
#[tokio::test]
async fn a_project_with_running_work_is_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    let session = deck.work("app", 1).await;
    // 始めた直後は、状態がまだ「待機中」でも動いているものとして扱う。
    deck.kept("app", ApiErrorKind::Conflict).await;
    deck.h.advance(61);
    for state in [
        SessionState::Working,
        SessionState::WaitingPermission,
        SessionState::WaitingInput,
        SessionState::Queued,
    ] {
        deck.put(&session, state, Some("直しの作業"), None);
        let message = deck.kept("app", ApiErrorKind::Conflict).await;
        assert!(message.contains("「直しの作業」"), "{message}");
    }
    // まだ取り出していない出来事も見る。
    deck.put(&session, SessionState::Idle, None, None);
    let mut busy = deck.state().await.sessions.remove(0);
    busy.state = SessionState::Working;
    deck.h.runtime.push(DeckEvent::SessionUpdated(busy));
    deck.kept("app", ApiErrorKind::Conflict).await;

    deck.put(&session, SessionState::Idle, None, None);
    deck.removed("app").await;
    // 待機中だった会話は残り、続きも送れる。新しく始めるのと、分けるのは断る。
    let say = json!({"text": "続けて", "idempotency_key": "say"});
    let path = format!("/v2/sessions/{session}");
    let _: Value = read(deck.post(&format!("{path}/messages"), &say).await).await;
    let fork = json!({"idempotency_key": "fork"});
    let track = BindingTarget::Track(deck.track("app", 1).await.id);
    for refusal in [
        deck.post(&format!("{path}/fork"), &fork).await,
        deck.start(track, "new").await,
        deck.start(BindingTarget::Project(id("app")), "new").await,
    ] {
        let refusal = error(refusal, ApiErrorKind::Conflict).await;
        assert!(refusal.message.contains("外してある"), "{refusal:?}");
    }
}

/// 外した企画のスレッドは、もう会話があれば続けられ、まだなければ始められない。足し直すと始められる。
#[tokio::test]
async fn a_thread_of_a_removed_project_starts_no_session() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    let channel = ChannelRef::Track(deck.track("app", 1).await.id);
    let on_track = ThreadAnchor {
        channel,
        message: None,
    };
    let mut paths = Vec::new();
    for (n, anchor) in [None, None, Some(on_track)].into_iter().enumerate() {
        let body = json!({
            "title": "相談", "anchor": anchor, "body": "起点", "author": "利用者",
            "idempotency_key": format!("thread-{n}"),
        });
        let made: NewThread = read(deck.post("/v2/projects/app/threads", &body).await).await;
        paths.push(format!("/v2/threads/{}/messages", made.thread));
    }
    let say = |n: usize, key: &str| {
        let body = json!({"text": "どうする？", "idempotency_key": format!("{key}-{n}")});
        let path = paths[n].clone();
        let deck = &deck;
        async move { deck.post(&path, &body).await }
    };
    let first: ThreadSendOutcome = read(say(0, "before").await).await;

    deck.removed("app").await;
    let next: ThreadSendOutcome = read(say(0, "after").await).await;
    assert_eq!(next.session, first.session);
    let said = deck.said();
    for n in [1, 2] {
        let refusal = error(say(n, "after").await, ApiErrorKind::Conflict).await;
        assert!(refusal.message.contains("外してある"), "{refusal:?}");
    }
    assert_eq!(deck.said(), said);

    // 断られた発言は、足し直したあとに同じ鍵で送り直せる。
    deck.added("app", "me/app").await;
    for n in [1, 2] {
        let sent: ThreadSendOutcome = read(say(n, "after").await).await;
        assert!(!sent.outcome.duplicate && sent.session != first.session);
    }
}

/// 外した企画の会話の発言が起点なら、使っている企画のスレッドでも、その会話は分けずに新しく始める。
#[tokio::test]
async fn a_thread_never_forks_a_session_of_a_removed_project() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    let parent = deck.work("app", 1).await;
    deck.h.advance(61);
    deck.put(&parent, SessionState::Idle, None, Some(dir.path()));
    deck.h.emit(vec![DeckEvent::MessageAppended(message(
        &parent.0,
        5,
        vec![text_block("調べた結果")],
    ))]);
    let talk = async |n: u32| {
        let channel = ChannelRef::Project(id("p"));
        let message = Some(MessageRef {
            session: parent.clone(),
            seq: 5,
        });
        let body = json!({
            "title": "相談", "body": "起点", "anchor": ThreadAnchor { channel, message },
            "idempotency_key": format!("thread-{n}"),
        });
        let made: NewThread = read(deck.post("/v2/projects/p/threads", &body).await).await;
        let body = json!({"text": "続きは？", "idempotency_key": format!("say-{n}")});
        let path = format!("/v2/threads/{}/messages", made.thread);
        let _: ThreadSendOutcome = read(deck.post(&path, &body).await).await;
        deck.h.launched().pop().unwrap().start
    };
    let fork = StartFrom::Fork(parent.clone());
    assert_eq!(talk(1).await, fork);
    deck.removed("app").await;
    assert_eq!(talk(2).await, StartFrom::New);
    deck.added("app", "me/app").await;
    assert_eq!(talk(3).await, fork);
}

/// 外すのと作業の開始を同時に送っても、どちらか片方だけが通る。
#[tokio::test(flavor = "multi_thread")]
async fn removing_and_starting_at_once_never_leaves_work_in_a_removed_project() {
    for _ in 0..8 {
        let dir = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        deck.added("app", "me/app").await;
        deck.fetch();
        let target = BindingTarget::Track(deck.track("app", 1).await.id);
        let (started, removed) = tokio::join!(deck.start(target, "k"), deck.remove("app"));
        assert_ne!(started.status().is_success(), removed.status().is_success());
        let removed = removed.status().is_success();
        assert_eq!(deck.is_active("app").await, !removed);
        assert_eq!(deck.h.launched().is_empty(), removed);
    }
}

/// 開いた PR・動かない Track・失敗した会話・ぶつかる作業・待っている別の企画の Track を残して外すと、その企画のために
/// GitHub を読まず、bot にも会話にも利用者にも何も知らせない。外さなければ、どれも起きる。
#[tokio::test]
async fn a_removed_project_is_left_alone() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        let checks = Checks::default();
        let fix_loop = FixLoop {
            settings: FixLoopSettings::default(),
            checks: Some(Arc::new(checks.clone())),
        };
        deck.h.service.enable_fix_loop(fix_loop).unwrap();
        let (one, two) = worktrees(places.path());
        let diff = deck_service::DiffPlaces {
            roots: vec![places.path().to_path_buf()],
            bases: Default::default(),
        };
        deck.h.service.enable_session_diff(diff).unwrap();
        deck.added("app", "me/app").await;
        deck.bot("app").await;
        deck.bot("p").await;
        let works = |ci| {
            let mut works: Vec<_> = (1..=5).map(|issue| work("app", "me/app", issue)).collect();
            works[0] = with_pr(works[0].clone(), "head", ci);
            works.push(work("p", "o/r", 1));
            works
        };
        deck.load(works(CiState::Pending));
        for issue in 1..=4 {
            let track = deck.track("app", issue).await.id;
            let key = format!("wip-{issue}");
            deck.put_in(&track, Column::InProgress, &key).await;
        }
        // #1 は PR を書いた会話、#2 は失敗した会話、#3 はぶつかる会話、#4 は会話なし、#5 は Todo。
        let sessions = [
            deck.work("app", 1).await,
            deck.work("app", 2).await,
            deck.work("app", 3).await,
        ];
        deck.h.advance(61);
        deck.put(&sessions[0], SessionState::Idle, None, Some(&one));
        deck.put(&sessions[1], SessionState::Failed, None, None);
        deck.put(&sessions[2], SessionState::Idle, None, Some(&two));
        deck.put_in(&deck.track("app", 5).await.id, Column::Todo, "todo-5")
            .await;
        let waits = deck.track("p", 1).await.id;
        deck.put_in(&waits, Column::Todo, "todo-p").await;
        deck.starts_after(&waits, &deck.track("app", 4).await.id)
            .await;
        // 前からある節目を覚えさせてから、CI を落とす。
        deck.h.service.advance_merge_queue().unwrap();
        deck.load(works(CiState::Failed));
        if remove {
            deck.removed("app").await;
        }

        let before = deck.said().len();
        let read_prs = || {
            let works = deck.h.works.lock().unwrap();
            works.pr_reads.lock().unwrap().len()
        };
        let prs = read_prs();
        for _ in 0..40 {
            deck.h.advance(5 * 60);
            deck.round();
        }
        let said = deck.said().split_off(before);
        let asks: Vec<_> = deck.state().await.attention;
        let auto = deck.track("p", 1).await.auto_start.unwrap();
        assert_eq!(auto.started, None);
        if remove {
            assert_eq!(said, Vec::<String>::new());
            assert_eq!(asks, []);
            assert_eq!(checks.0.load(Ordering::SeqCst), 0);
            assert_eq!(read_prs(), prs);
            continue;
        }
        for part in [
            "CI が落ちました",
            "Track が 1 件あります",
            "merge されたあと",
        ] {
            assert!(said.iter().any(|t| t.contains(part)), "{part}: {said:#?}");
        }
        // 失敗した会話と動かない Track は、bot に知らせても進まなかったので、利用者に知らせてある。
        for head in ["stall:session:app", "stall:left:app", "overlap-pair:"] {
            assert!(
                asks.iter().any(|a| a.id.0.starts_with(head)),
                "{head}: {asks:#?}"
            );
        }
        assert!(checks.0.load(Ordering::SeqCst) > 1);
        assert!(read_prs() > prs);
    }
}

/// 外したときに利用者へ知らせていた止まりは、解けたとは言わずに閉じる。
#[tokio::test]
async fn told_stalls_close_with_the_real_reason() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    deck.bot("app").await;
    let track = deck.track("app", 1).await.id;
    deck.put_in(&track, Column::InProgress, "wip").await;
    for _ in 0..20 {
        deck.h.advance(5 * 60);
        deck.h.service.watch_stalls().unwrap();
    }
    let asks = deck.state().await.attention;
    let [ask] = &asks[..] else {
        panic!("{asks:?}");
    };
    deck.removed("app").await;
    deck.h.advance(5 * 60);
    deck.h.service.watch_stalls().unwrap();
    assert_eq!(deck.state().await.attention, []);
    let closed = deck.h.service.resolved_attention().unwrap().items;
    let closed = closed.into_iter().find(|item| item.id == ask.id).unwrap();
    let closed = serde_json::to_string(&closed).unwrap();
    assert!(
        closed.contains("外したか使っていない企画の作業なので"),
        "{closed}"
    );
}

/// bot が始めた作業が失敗しても、merge のあとに Track が残っていても、外した企画の bot には知らせない。
#[tokio::test]
async fn the_bot_hears_nothing_more_about_its_work() {
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let deck = startable(dir.path());
        deck.added("app", "me/app").await;
        deck.fetch();
        deck.bot("app").await;
        let bot = mcp_router(deck.h.service.clone());
        let mut sessions = Vec::new();
        let mut merged = with_pr(work("app", "me/app", 1), "head", CiState::Passed);
        deck.load(vec![merged.clone(), work("app", "me/app", 2)]);
        for issue in [1, 2] {
            let track = deck.track("app", issue).await.id;
            deck.put_in(&track, Column::Todo, &format!("todo-{issue}"))
                .await;
            let ask = json!({"track": track, "prompt": "実装して"});
            let (failed, text) = tool(&bot, "project-app", "start_track_session", ask).await;
            assert!(!failed, "{text}");
            let started: Value = serde_json::from_str(&text).unwrap();
            sessions.push(SessionId(started["session"].as_str().unwrap().into()));
        }
        deck.h.advance(61);
        for session in &sessions {
            deck.put(session, SessionState::Idle, None, None);
        }
        // merge は知らせ済み。Issue は開いたままなので、Track は Done に入らずに残る。
        merged.pr.as_mut().unwrap().state = PrState::Merged;
        deck.h.emit(vec![DeckEvent::WorkUpdated(merged)]);
        deck.h.service.advance_merge_queue().unwrap();
        if remove {
            deck.removed("app").await;
        }
        let before = deck.said().len();
        deck.put(&sessions[1], SessionState::Working, None, None);
        deck.h.emit(vec![finished(&sessions[1], "t", true)]);
        for _ in 0..12 {
            deck.h.advance(5 * 60);
            deck.h.service.watch_leftover_tracks().unwrap();
        }
        let said = deck.said().split_off(before);
        let heard = |part: &str| said.iter().any(|text| text.contains(part));
        assert_eq!(heard("失敗"), !remove, "{said:#?}");
        assert_eq!(
            heard("merge されたまま残っている Track"),
            !remove,
            "{said:#?}"
        );
        assert!(!remove || said.is_empty(), "{said:#?}");
    }
}

/// 前に知らせた PR の節目は、外して、起動し直して、足し直しても、もう一度は届かない。外している間に落ちた CI も、
/// まとめては届かない。
#[tokio::test]
async fn told_milestones_are_not_told_again_after_coming_back() {
    let dir = tempfile::tempdir().unwrap();
    let first = startable(dir.path());
    let checks = Checks::default();
    let fix_loop = FixLoop {
        settings: FixLoopSettings::default(),
        checks: Some(Arc::new(checks.clone())),
    };
    first.h.service.enable_fix_loop(fix_loop).unwrap();
    first.added("app", "me/app").await;
    let works = |head: &str, ci| vec![with_pr(work("app", "me/app", 1), head, ci)];
    let failures = |deck: &Deck| {
        let said = deck.said();
        said.iter()
            .filter(|t| t.contains("CI が落ちました"))
            .count()
    };
    first.load(works("one", CiState::Pending));
    let session = first.work("app", 1).await;
    first.h.advance(61);
    first.put(&session, SessionState::Idle, None, None);
    first.h.service.advance_merge_queue().unwrap();
    first.load(works("one", CiState::Failed));
    first.h.service.advance_merge_queue().unwrap();
    assert_eq!(failures(&first), 1);
    // 出そろうまで、落ちた検査を1分おきに読み直す。外したら読まない。
    let later = |reads: usize| {
        first.h.advance(61);
        first.h.service.advance_merge_queue().unwrap();
        assert_eq!(checks.0.load(Ordering::SeqCst), reads);
    };
    later(2);
    later(3);
    first.put(&session, SessionState::Idle, None, None);
    first.removed("app").await;
    later(3);
    // 外す前に始まっていた取得が、あとから書いた値。
    let late = works("two", CiState::Failed).remove(0);
    first.h.emit(vec![DeckEvent::WorkUpdated(late)]);
    first.h.service.advance_merge_queue().unwrap();
    assert_eq!(failures(&first), 1);
    let now = first.h.clock.0.load(Ordering::SeqCst);
    drop(first);

    let again = startable(dir.path());
    again.h.clock.0.store(now, Ordering::SeqCst);
    again.h.service.advance_merge_queue().unwrap();
    again.added("app", "me/app").await;
    again.load(works("two", CiState::Failed));
    again.h.service.advance_merge_queue().unwrap();
    assert_eq!(failures(&again), 0);
    // 足し直したあとの節目は届く。
    again.load(works("three", CiState::Failed));
    again.h.service.advance_merge_queue().unwrap();
    assert_eq!(failures(&again), 1);
}

/// 外すと、その企画の開始を待っていた頼みと承認待ちを取り下げる。落ちて残っていれば、次の起動で片付ける。
#[tokio::test]
async fn waiting_starts_and_approvals_are_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    let _: Value = read(
        deck.post("/v2/coordinators", &json!({"project": "app"}))
            .await,
    )
    .await;
    let app = mcp_router(deck.h.service.clone());
    let track = deck.track("app", 1).await.id;
    deck.put_in(&track, Column::Todo, "todo").await;
    let ask = json!({"track": track, "prompt": "実装して"});
    for dot in ["project-app", "global"] {
        let (failed, text) = tool(&app, dot, "start_track_session", ask.clone()).await;
        assert!(!failed, "{text}");
    }
    let other = deck.track("p", 1).await.id;
    let elsewhere = json!({"track": other, "prompt": "実装して"});
    let (failed, text) = tool(&app, "global", "start_track_session", elsewhere).await;
    assert!(!failed, "{text}");
    assert_eq!(deck.state().await.attention.len(), 3);

    deck.h.trick_titles();
    deck.removed("app").await;
    let left = deck.state().await.attention;
    assert_eq!(left.len(), 1, "{left:?}");
    // 企画をまたぐ bot には、取り下げたことを知らせる。
    deck.h.service.tick_coordinators();
    let said = deck.said();
    let told = said
        .iter()
        .filter(|t| t.contains("承認待ちを取り下げました"));
    assert_eq!(told.count(), 1, "{said:#?}");
    deck.h.assert_told_titles_inside("承認待ちを取り下げました");
    // 外したあとは、承認を聞かずに断る。
    let (failed, text) = tool(&app, "global", "start_track_session", ask).await;
    assert!(failed && text.contains("外してある"), "{text}");
    assert_eq!(deck.state().await.attention, left);
}

/// 外す途中で落ちて「使わない」が抜けた形は、次の起動でそろえる。設定のファイルに同じ ID で戻した企画は変えない。
#[tokio::test]
async fn an_interrupted_removal_is_finished_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let first = deck(dir.path());
    first.added("app", "me/app").await;
    drop(first);
    let mut file: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(FILE)).unwrap()).unwrap();
    file["projects"][0]["removed_at"] = json!("2026-12-24T09:00:00Z");
    fs::write(dir.path().join(FILE), file.to_string()).unwrap();

    let in_config = Setup {
        config: vec![("p", "o/r"), ("app", "me/app")],
        ..Setup::default()
    };
    let back = deck_with(dir.path(), in_config);
    back.h.service.settle_removed_projects();
    assert!(back.is_active("app").await);
    drop(back);

    let again = deck(dir.path());
    assert!(again.is_active("app").await, "待機の起動では書かない");
    again.h.service.settle_removed_projects();
    assert!(!again.is_active("app").await);
    // 同じ要求でも、残りが進む。
    let list = again.list().await;
    assert_eq!(again.removed("app").await, list);
}

/// 利用者の答えは、外した企画の bot にも届く。
#[tokio::test]
async fn answers_still_reach_the_bot_of_a_removed_project() {
    let dir = tempfile::tempdir().unwrap();
    let deck = startable(dir.path());
    deck.added("app", "me/app").await;
    deck.fetch();
    deck.bot("app").await;
    let bot = mcp_router(deck.h.service.clone());
    let question =
        json!({"question": "どちらにしますか", "options": ["甲", "乙"], "recommended": 0});
    let (failed, text) = tool(&bot, "project-app", "ask_user", question).await;
    assert!(!failed, "{text}");
    let asks = deck.state().await.attention;
    deck.removed("app").await;
    assert_eq!(deck.state().await.attention, asks, "質問は残る");
    let body = json!({
        "answer": {"kind": "choice", "data": {"indexes": [1]}}, "idempotency_key": "answer",
    });
    let path = format!("/v2/attention/{}/answer", asks[0].id);
    let _: AttentionItem = read(deck.post(&path, &body).await).await;
    deck.h.service.tick_coordinators();
    let said = deck.said();
    assert!(
        said.iter().any(|text| text.contains("選んだもの: 乙")),
        "{said:?}"
    );
}

/// `refactor` と `lane:` の付いた Issue も、手元の clone がない間は始めようとせず、失敗を残さない。clone を
/// 設定に書くと始まる。
#[tokio::test]
async fn a_board_only_project_does_not_fail_automatic_starts() {
    for cloned in [vec!["o/r"], vec!["o/r", "me/app"]] {
        let dir = tempfile::tempdir().unwrap();
        let starts = cloned.len() - 1;
        let setup = Setup {
            cloned,
            ..Setup::default()
        };
        let deck = deck_with(dir.path(), setup);
        deck.added("app", "me/app").await;
        deck.bot("app").await;
        deck.refactor_in_todo().await;
        deck.h.service.start_ready_tracks().unwrap();
        let auto = deck.track("app", 1).await.auto_start.unwrap();
        assert_eq!(auto.started.is_some(), starts == 1);
        assert_eq!(deck.h.launched().len(), starts);
    }
}

/// 企画 `p` を、画面から足した企画（手元の clone あり）として扱う Deck にする。
fn register_p(h: &Harness, dir: &Path) {
    register_p_as(h, dir, None);
}

/// [`register_p`] の、`removed_at` に外してあるもの。
pub(crate) fn register_p_as(h: &Harness, dir: &Path, removed_at: Option<&str>) {
    register_p_with(h, dir, &["o/r"], &json!({"removed_at": removed_at}));
}

/// 企画 `p` を、`fields` の欄を足した件にする。`cloned` は、設定のファイルに clone の場所があるリポジトリ。
pub(super) fn register_p_with(h: &Harness, dir: &Path, cloned: &[&str], fields: &Value) {
    let mut entry = json!({
        "id": "p", "name": "P", "added_at": "2026-12-22T07:00:00Z",
        "repos": [{"owner": "o", "name": "r"}],
    });
    let fields = fields.as_object().unwrap().clone();
    entry.as_object_mut().unwrap().extend(fields);
    let saved = json!({"projects": [entry]});
    fs::write(dir.join(FILE), saved.to_string()).unwrap();
    register(h, dir, cloned);
}

/// `dir` の `projects.json` だけで動く Deck にする。ファイルがなければ、企画 `p` は設定から消したものになる。
pub(crate) fn register(h: &Harness, dir: &Path, cloned: &[&str]) {
    register_with_config(h, dir, cloned, Vec::new());
}

/// [`register`] に、設定のファイルの企画 `config` を足したもの。
pub(super) fn register_with_config(
    h: &Harness,
    dir: &Path,
    cloned: &[&str],
    config: Vec<ProjectConfig>,
) {
    let rules = RepoRules {
        runner: Arc::new(Gh::default()),
        accounts: GhAccounts::default(),
        identities: GhIdentities::default(),
        exclude_names: Vec::new(),
        exclude_dirs: Vec::new(),
    };
    let registry = Registry::open(dir, config, clone_settings(dir, cloned), rules);
    h.service.enable_project_registry(registry).unwrap();
}

fn remove_p(h: &Harness) {
    let request = RemoveProjectRequest { id: id("p") };
    h.service.remove_project(request).unwrap();
}

/// ホストの空きを待っていた開始は、外すとやめる。足し直しても、古い頼みは始まらない。
#[tokio::test]
async fn a_start_waiting_for_the_host_is_dropped() {
    let (h, bot) = one_slot(None).await;
    let dir = tempfile::tempdir().unwrap();
    register_p(&h, dir.path());
    let first = started_session(&start(&h, &bot, 1).await);
    put_state(&h, &first, SessionState::Working);
    assert_eq!(start(&h, &bot, 2).await["status"], "waiting");
    assert!(badge(&h, 2).await.is_some());
    h.clock.0.fetch_add(61, Ordering::SeqCst);
    put_state(&h, &first, SessionState::Idle);
    remove_p(&h);
    assert_eq!(badge(&h, 2).await, None);
    let before = h.launched().len();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.launched().len(), before);
}

/// 手元の clone がない企画と外した企画の、番が来た自動の開始は、「まもなく」と言わず、始まらないわけを札と bot の一覧に出す。
/// 待った時間も数え続けない（#2165）。
#[tokio::test]
async fn a_start_that_cannot_begin_says_why() {
    for (removed, clone, why) in [
        (true, false, "今使っていない企画"),
        (false, false, "手元の clone がない"),
        (false, true, "まだ作業フォルダを用意できない"),
    ] {
        let (h, bot) = one_slot(None).await;
        let first = started_session(&start(&h, &bot, 1).await);
        put_state(&h, &first, SessionState::Working);
        crate::start_cap::auto(&h, 2, "2 をやる").await;
        h.service.start_ready_tracks().unwrap();
        assert_eq!(crate::start_cap::stats(&h).await.waiting.len(), 1);
        put_state(&h, &first, SessionState::Idle);
        h.advance(61);
        let dir = tempfile::tempdir().unwrap();
        if removed {
            register_p(&h, dir.path());
            remove_p(&h);
        } else {
            register_p_with(&h, dir.path(), &[], &json!({ "clone": clone }));
        }
        let label = badge(&h, 2).await.unwrap();
        assert!(label.contains(why), "{label}");
        let (_, text) = tool(&bot, "project-p", "deck_state", json!({})).await;
        assert!(text.contains("not_starting"), "{text}");
        for paused in [false, true] {
            if paused {
                pause_bot(&h);
            }
            h.service.start_ready_tracks().unwrap();
            assert!(badge(&h, 2).await.unwrap().contains(why));
            let waiting = crate::start_cap::stats(&h).await.waiting;
            assert!(waiting.is_empty(), "{why}: {waiting:?}");
        }
        assert_eq!(h.launched().len(), 1, "{why}: #1 だけ");
    }
}

/// 利用枠の戻りを待っていた会話は、外すと Deck からは続けない。
#[tokio::test]
async fn work_waiting_for_the_limit_is_not_continued() {
    for remove in [false, true] {
        let (h, _, session) = stopped().await;
        let dir = tempfile::tempdir().unwrap();
        register_p(&h, dir.path());
        h.advance(61);
        if remove {
            remove_p(&h);
        }
        h.advance(BACK);
        look(&h);
        assert_eq!(asked(&h, &session), usize::from(!remove));
    }
}
