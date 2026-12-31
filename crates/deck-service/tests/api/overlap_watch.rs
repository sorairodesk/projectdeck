//! 並列の作業のぶつかりの見張り（#248）：dot に知らせ、組ごとの判断待ちで利用者に選んでもらう。

use std::path::{Path, PathBuf};

use crate::common::*;

/// 起点（origin/develop）から分けた2つの worktree で、同じファイルを変えた2つの作業中の Track。
/// #2 の Track の作業を先に始めた（先の Track は #2、後の Track は #1）。
struct Pair {
    h: Harness,
    earlier: TrackId,
    later: TrackId,
    later_session: SessionId,
    two: PathBuf,
    /// 作業のセッションと作業フォルダ。
    sessions: Vec<(SessionId, PathBuf)>,
}

impl Pair {
    /// 後の作業を、`state` の Codex にする。
    fn later_codex(&self, state: SessionState) -> DeckEvent {
        let (id, dir) = &self.sessions[1];
        let mut codex = work_session(id, dir, state);
        codex.provider = Provider::Codex;
        DeckEvent::SessionUpdated(codex)
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// `places` の下に、`shared.rs` を両方で変えた2つの worktree を作る（`one` と `two`）。
pub(crate) fn worktrees(places: &Path) -> (PathBuf, PathBuf) {
    let one = places.join("one");
    let two = places.join("two");
    std::fs::create_dir(&one).unwrap();
    git(&one, &["init", "-q", "-b", "develop"]);
    std::fs::write(one.join("shared.rs"), "fn a() {}\n").unwrap();
    git(&one, &["add", "."]);
    git(&one, &["commit", "-q", "-m", "base"]);
    git(&one, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    git(
        &one,
        &["worktree", "add", "-q", "-b", "two", two.to_str().unwrap()],
    );
    git(&one, &["switch", "-q", "-c", "one"]);
    std::fs::write(one.join("shared.rs"), "fn a() { one(); }\n").unwrap();
    std::fs::write(two.join("shared.rs"), "fn a() { two(); }\n").unwrap();
    (one, two)
}

fn see_worktrees(h: &Harness, places: &Path) {
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![places.to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
}

/// `dot` なら企画 p に dot がいる。後の作業は `later_state` の状態にする。
async fn conflicting_pair(
    store: impl DeckStore + 'static,
    dots_dir: Option<PathBuf>,
    places: &Path,
    dot: bool,
    later_state: SessionState,
) -> Pair {
    let h = harness_built(store, dots_dir, true, None);
    h.service.poll_works().unwrap();
    if dot {
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    }
    let state = h.state().await;
    let later = card_of(&state, 1).track.id;
    let earlier = card_of(&state, 2).track.id;
    for (n, id) in [&later, &earlier].into_iter().enumerate() {
        let wip = UpdateTrackRequest {
            column: Some(Column::InProgress),
            ..track_change(&format!("wip{n}"))
        };
        let _: Track = read(h.post(&format!("/v2/tracks/{id}"), &wip).await).await;
    }
    let (one, two) = worktrees(places);
    see_worktrees(&h, places);
    let mut later_session = None;
    let mut sessions = Vec::new();
    // 後の作業（#1、one）は、先の作業（#2、two）を始めた5分あとに始めた。
    for (n, (dir, track, state)) in [
        (&two, &earlier, SessionState::Idle),
        (&one, &later, later_state),
    ]
    .into_iter()
    .enumerate()
    {
        if n == 1 {
            h.advance(5 * 60);
        }
        let id = h
            .start(SessionRole::Work, &format!("w{n}"))
            .await
            .session
            .id;
        h.emit(vec![
            DeckEvent::SessionUpdated(work_session(&id, dir, state)),
            DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Track(track.clone()),
                session: id.clone(),
            }),
        ]);
        sessions.push((id.clone(), dir.clone()));
        later_session = Some(id);
    }
    Pair {
        h,
        earlier,
        later,
        later_session: later_session.unwrap(),
        two,
        sessions,
    }
}

/// Deck が持つ作業のセッション。
fn work_session(id: &SessionId, dir: &Path, state: SessionState) -> AgentSession {
    let mut seen = session(&id.0, state);
    seen.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    seen.role = Some(SessionRole::Work);
    seen.cwd = Some(dir.display().to_string());
    seen
}

/// ぶつかりを bot に知らせ、続いたので利用者に聞いたところ。
pub(crate) async fn pair_asked(places: &Path) -> (Harness, AttentionItem) {
    let store = MemoryStore::default();
    let pair = conflicting_pair(store, None, places, true, SessionState::Idle).await;
    let h = pair.h;
    h.service.watch_overlaps().unwrap();
    h.service.tick_coordinators();
    h.advance(60 * 60);
    h.service.watch_overlaps().unwrap();
    let ask = pair_asks(&h).await.remove(0);
    (h, ask)
}

/// 開いている組ごとの判断待ち。
async fn pair_asks(h: &Harness) -> Vec<AttentionItem> {
    h.state()
        .await
        .attention
        .into_iter()
        .filter(|a| a.id.0.starts_with("overlap-pair:"))
        .collect()
}

/// 閉じた判断待ち。
fn closed(h: &Harness, id: &AttentionId) -> AttentionItem {
    h.service
        .resolved_attention()
        .unwrap()
        .items
        .into_iter()
        .find(|item| &item.id == id)
        .unwrap_or_else(|| panic!("{} が閉じていない", id.0))
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

/// 送った発言（起動の発言を含む）のうち `part` を含むもの。
fn sent_with(h: &Harness, part: &str) -> Vec<(Option<SessionId>, String)> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { session, text } if text.contains(part) => {
                Some((Some(session), text))
            }
            RuntimeCall::Start(spec) => spec
                .prompt
                .filter(|p| p.contains(part))
                .map(|prompt| (None, prompt)),
            _ => None,
        })
        .collect()
}

fn track(state: &StateSnapshot, id: &TrackId) -> Track {
    state
        .tracks
        .iter()
        .find(|t| &t.track.id == id)
        .unwrap()
        .track
        .clone()
}

/// 並列の作業が同じところを変えていたら dot に1回知らせ、1時間続けば組ごとの判断待ちで聞き、答える前に
/// なくなれば失効させる。前の版の企画ごとの判断待ちは失効させる。
#[tokio::test]
async fn a_conflict_is_told_to_the_dot_then_asked_once_per_pair_and_superseded() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        true,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    // 前の版が出した、企画ごとの知らせるだけの判断待ち。
    let mut legacy = attention("overlap:p:1", AttentionKind::Blocked);
    legacy.options.clear();
    h.emit(vec![DeckEvent::AttentionOpened(legacy)]);

    // 見つけたらすぐ dot に1回知らせ、まだ聞かない。
    h.service.watch_overlaps().unwrap();
    h.service.tick_coordinators();
    let told = sent_with(h, "merge されたあと");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].1.contains("shared.rs"), "{}", told[0].1);
    assert!(pair_asks(h).await.is_empty());
    let legacy = closed(h, &AttentionId("overlap:p:1".into()));
    assert_eq!(legacy.resolution, Some(AttentionResolution::Superseded));
    // 利用者の作業フォルダはそのまま。
    assert_eq!(
        std::fs::read_to_string(pair.two.join("shared.rs")).unwrap(),
        "fn a() { two(); }\n"
    );

    // 1時間たってもぶつかったままなら、組ごとに1つ聞く。dot には知らせ直さない。
    h.advance(60 * 60);
    h.service.watch_overlaps().unwrap();
    h.service.tick_coordinators();
    assert_eq!(sent_with(h, "merge されたあと").len(), 1);
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let ask = &asks[0];
    assert!(
        ask.id
            .0
            .starts_with(&format!("overlap-pair:{}:{}:", pair.earlier, pair.later)),
        "{}",
        ask.id
    );
    assert_eq!(ask.kind, AttentionKind::Decision);
    assert_eq!(
        ask.options,
        vec![
            "後から始めた方を、先の Track が終わるまで待たせる",
            "dot に Track を分けさせる",
            "このままにする（merge のときに直す）",
        ]
    );
    assert_eq!(ask.recommended, Some(0));
    assert_eq!(ask.risk, Some(RiskTier::ReversibleWrite));
    assert!(ask.reversal.is_some() && ask.deadline.is_none());
    let premise = ask.premise.clone().unwrap();
    assert!(
        premise.contains("shared.rs") && premise.contains("1 個"),
        "{premise}"
    );
    assert!(
        premise.contains(&format!("（{}）と、後から", pair.earlier)),
        "{premise}"
    );

    // 次の見張りでも積まない。
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    let again = pair_asks(h).await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].id, ask.id);

    // 片方が変更をやめれば、組が解けたので判断待ちは失効する。
    std::fs::write(pair.two.join("shared.rs"), "fn a() {}\n").unwrap();
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(h).await.is_empty());
    let gone = closed(h, &ask.id);
    assert_eq!(gone.resolution, Some(AttentionResolution::Superseded));
}

/// 後から始めた方を待たせると、後の Track を先の Track のあとに回して Todo に戻し、後の作業には
/// コミットして push して止まるよう知らせる（ターンの途中なので順番待ちにため、強制では止めない）。
/// 先の Track が終われば、自動の開始が同じ作業に続きを送る。
#[tokio::test]
async fn holding_the_later_track_waits_for_the_earlier_one_then_resumes_it() {
    let places = tempfile::tempdir().unwrap();
    // dot がいなければ、すぐに聞く。
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        false,
        SessionState::Working,
    )
    .await;
    let h = &pair.h;
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(
        asks[0].options,
        vec![
            "後から始めた方を、先の Track が終わるまで待たせる",
            "このままにする（merge のときに直す）",
        ]
    );
    let calls = h.runtime.calls().len();
    let _: AttentionItem = read(answer(h, &asks[0].id, choose(0), "a1").await).await;

    let state = h.state().await;
    let later = track(&state, &pair.later);
    assert_eq!(later.column, Column::Todo);
    assert_eq!(later.after, vec![pair.earlier.clone()]);
    let auto = later.auto_start.clone().unwrap();
    assert_eq!(auto.started, None);
    assert!(
        auto.prompt.as_deref().unwrap().contains("shared.rs"),
        "{auto:?}"
    );
    let earlier = track(&state, &pair.earlier);
    assert_eq!(earlier.column, Column::InProgress);
    assert!(earlier.after.is_empty() && earlier.auto_start.is_none());
    // ターンの途中なので、知らせは順番待ちにためる。割り込みも、強制の停止もしない。
    let queued = h.session_queue(&pair.later_session).await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(
        queued[0].starts_with("［Deck からのぶつかりの知らせ］")
            && queued[0].contains("コミットして push し、そこで止まって"),
        "{}",
        queued[0]
    );
    assert_eq!(h.runtime.calls().len(), calls, "{:?}", h.runtime.calls());

    // 後の Track は見張らなくなるので、聞き直さない。
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(h).await.is_empty());

    // 先の Track が終わるまでは始めない。
    h.service.advance_track_progress().unwrap();
    h.service.start_ready_tracks().unwrap();
    assert!(sent_with(h, "作業の続きです").is_empty());
    assert!(sent_with(h, "の作業を続けてください").is_empty());
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{}", pair.earlier), &done).await).await;
    h.service.start_ready_tracks().unwrap();
    // まだターンの途中なので、続きは止まるよう頼んだ知らせの後ろに並び、ターンが終わるごとに1つずつ渡る。
    assert_eq!(h.session_queue(&pair.later_session).await.len(), 2);
    let next_turn = |state| h.owned_state(&pair.later_session, state, SessionRole::Work);
    next_turn(SessionState::Idle);
    assert!(sent_with(h, "の作業を続けてください").is_empty());
    assert_eq!(sent_with(h, "そこで止まって").len(), 1);
    next_turn(SessionState::Working);
    next_turn(SessionState::Idle);
    let resumed = sent_with(h, "の作業を続けてください");
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0].0.as_ref(), Some(&pair.later_session));
    // 同じセッションで続けたので、Track を作業中に戻す（#715）。
    h.service.advance_track_progress().unwrap();
    let later = track(&h.state().await, &pair.later);
    assert_eq!(later.column, Column::InProgress);
}

/// Codex の作業を待たせると、止まるようにという知らせを、手が空くまで並べる。もう終わる Codex には、残さない（#90）。
#[tokio::test]
async fn only_a_codex_that_goes_on_is_told_to_stop() {
    for (state, told) in [
        (SessionState::Working, 1),
        (SessionState::Idle, 1),
        (SessionState::Interrupted, 0),
    ] {
        let places = tempfile::tempdir().unwrap();
        let store = MemoryStore::default();
        let pair = conflicting_pair(store, None, places.path(), false, state).await;
        let h = &pair.h;
        h.emit(vec![pair.later_codex(state)]);
        h.service.watch_overlaps().unwrap();
        let asks = pair_asks(h).await;
        let _: AttentionItem = read(answer(h, &asks[0].id, choose(0), "a1").await).await;
        assert_eq!(track(&h.state().await, &pair.later).column, Column::Todo);
        let queued = h.session_queue(&pair.later_session).await;
        assert_eq!(queued.len(), told, "{state:?} {queued:?}");
        assert!(queued.iter().all(|text| text.contains("そこで止まって")));
    }
}

/// 前の実行の Codex には何も伝えられないので、bot に「伝えて」と頼まず、利用者にも聞かない。変更は残っているので、聞いて
/// ある組は閉じない。同じフォルダを引き継いだ会話があれば、そちらで比べる（#90）。
#[tokio::test]
async fn a_codex_of_the_previous_run_is_neither_reported_nor_forgotten() {
    let places = tempfile::tempdir().unwrap();
    let (store, unknown) = (MemoryStore::default(), SessionState::Unknown);
    let pair = conflicting_pair(store, None, places.path(), false, unknown).await;
    let h = &pair.h;
    let look = || {
        h.advance(15 * 60);
        h.service.watch_overlaps().unwrap();
    };
    h.emit(vec![pair.later_codex(unknown)]);
    look();
    assert!(pair_asks(h).await.is_empty());

    h.emit(vec![pair.later_codex(SessionState::Working)]);
    look();
    let asked = pair_asks(h).await;
    assert_eq!(asked.len(), 1);
    // 同じ Track の Claude が、ぶつからない別のフォルダで動いている。
    let three = places.path().join("three");
    let add = ["worktree", "add", "-q", "--detach"];
    let args = [&add[..], &[three.to_str().unwrap(), "origin/develop"]].concat();
    git(&pair.two, &args);
    let claude = h.start(SessionRole::Work, "w3").await.session.id;
    let on = |dir: &Path| DeckEvent::SessionUpdated(work_session(&claude, dir, SessionState::Idle));
    h.emit(vec![
        pair.later_codex(unknown),
        on(&three),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(pair.later.clone()),
            session: claude.clone(),
        }),
    ]);
    look();
    assert_eq!(pair_asks(h).await, asked);

    let one = places.path().join("one");
    std::fs::write(one.join("shared.rs"), "fn a() {}\n").unwrap();
    h.emit(vec![on(&one)]);
    look();
    assert!(pair_asks(h).await.is_empty());
}

/// dot に分けさせると、dot に組とファイルを1回知らせる。Track は変えない。
#[tokio::test]
async fn splitting_asks_the_dot_to_rethink_the_tracks() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        true,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    h.service.watch_overlaps().unwrap();
    h.service.tick_coordinators();
    h.advance(60 * 60);
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let before = h.state().await;
    let _: AttentionItem = read(answer(h, &asks[0].id, choose(1), "a1").await).await;
    h.service.tick_coordinators();
    let split = sent_with(h, "区画を見直して");
    assert_eq!(split.len(), 1, "{split:?}");
    let text = &split[0].1;
    assert!(
        text.contains("shared.rs")
            && text.contains(&pair.earlier.0)
            && text.contains(&pair.later.0)
            && text.contains("Track を採用したりはしないで"),
        "{text}"
    );
    let after = h.state().await;
    for id in [&pair.earlier, &pair.later] {
        assert_eq!(track(&after, id), track(&before, id));
    }
    assert!(h.session_queue(&pair.later_session).await.is_empty());
    // 答えた組は聞き直さない。
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(h).await.is_empty());
}

/// このままにすると何もせず、同じ組では開き直さない。開いている判断待ちも、閉じた組も、サービスを
/// 起こし直したあとで出し直さない。
#[tokio::test]
async fn leaving_a_pair_does_nothing_and_it_is_not_asked_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("coordinators");
    let places = tempfile::tempdir().unwrap();
    let first = {
        let pair = conflicting_pair(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dots.clone()),
            places.path(),
            false,
            SessionState::Idle,
        )
        .await;
        pair.h.service.watch_overlaps().unwrap();
        let asks = pair_asks(&pair.h).await;
        assert_eq!(asks.len(), 1, "{asks:?}");
        pair.h.service.shutdown();
        (asks[0].id.clone(), pair.earlier, pair.later, pair.sessions)
    };
    let (id, earlier, later, sessions) = first;
    let open = || {
        let h = harness_built(
            SqliteStore::open(location.clone()).unwrap(),
            Some(dots.clone()),
            true,
            None,
        );
        see_worktrees(&h, places.path());
        // 本番の版の入れ替えのあとと同じく、作業のセッションは「不明」（起こせば再開する）で残る（見本の
        // CLI は役割と作業フォルダを覚えないので、ここで戻す）。
        h.emit(
            sessions
                .iter()
                .map(|(id, dir)| {
                    DeckEvent::SessionUpdated(work_session(id, dir, SessionState::Unknown))
                })
                .collect(),
        );
        h
    };

    // 起こし直しても、開いている判断待ちを積まない。
    let h = open();
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(&h).await;
    assert_eq!(asks.iter().map(|a| &a.id).collect::<Vec<_>>(), vec![&id]);

    // このままにする：Track も作業も変えない。
    let before = h.state().await;
    let calls = h.runtime.calls().len();
    let _: AttentionItem = read(answer(&h, &id, choose(1), "a1").await).await;
    let after = h.state().await;
    for track_id in [&earlier, &later] {
        assert_eq!(track(&after, track_id), track(&before, track_id));
    }
    assert_eq!(h.runtime.calls().len(), calls);
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(&h).await.is_empty());
    h.service.shutdown();
    drop(h);

    let h = open();
    h.advance(30 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(&h).await.is_empty());
}

/// 後の作業が手の空いたターンなら、知らせをすぐ渡す。Preview の列の Track は Preview のまま待たせる。
#[tokio::test]
async fn an_idle_later_session_is_told_at_once_and_a_preview_track_stays_in_preview() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        false,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    let preview = UpdateTrackRequest {
        column: Some(Column::Preview),
        ..track_change("preview")
    };
    let _: Track = read(
        h.post(&format!("/v2/tracks/{}", pair.later), &preview)
            .await,
    )
    .await;
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let _: AttentionItem = read(answer(h, &asks[0].id, choose(0), "a1").await).await;

    let later = track(&h.state().await, &pair.later);
    assert_eq!(later.column, Column::Preview);
    assert_eq!(later.after, vec![pair.earlier.clone()]);
    assert!(later.auto_start.is_some());
    let told = sent_with(h, "コミットして push し、そこで止まって");
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0.as_ref(), Some(&pair.later_session));
    assert!(h.session_queue(&pair.later_session).await.is_empty());
}

/// もう動いていない（前の実行のものになった）後の作業には知らせず、Track だけ待たせる。
#[tokio::test]
async fn a_later_session_that_is_not_running_is_not_woken_to_be_told() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        false,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let (session, dir) = pair.sessions[1].clone();
    assert_eq!(session, pair.later_session);
    h.emit(vec![DeckEvent::SessionUpdated(work_session(
        &session,
        &dir,
        SessionState::Unknown,
    ))]);
    let calls = h.runtime.calls().len();
    let _: AttentionItem = read(answer(h, &asks[0].id, choose(0), "a1").await).await;
    let later = track(&h.state().await, &pair.later);
    assert_eq!(later.column, Column::Todo);
    assert_eq!(later.after, vec![pair.earlier.clone()]);
    assert_eq!(h.runtime.calls().len(), calls, "{:?}", h.runtime.calls());
    assert!(h.session_queue(&pair.later_session).await.is_empty());
}

/// 待たせられなかった（先の Track がもう後の Track のあとに回っていて、輪になる）ら、次の見張りで
/// 理由を添えて聞き直し、そのままにすることを推す。
#[tokio::test]
async fn a_hold_that_cannot_be_done_is_asked_again_with_the_reason() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        false,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    let after = SetTrackAfterRequest {
        after: vec![pair.later.clone()],
        auto_start: false,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(
        h.post(&format!("/v2/tracks/{}/after", pair.earlier), &after)
            .await,
    )
    .await;
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let first = asks[0].id.clone();
    let _: AttentionItem = read(answer(h, &first, choose(0), "a1").await).await;
    let later = track(&h.state().await, &pair.later);
    assert_eq!(later.column, Column::InProgress);
    assert!(later.after.is_empty() && later.auto_start.is_none());
    assert!(sent_with(h, "そこで止まって").is_empty());

    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    let again = pair_asks(h).await;
    assert_eq!(again.len(), 1, "{again:?}");
    assert_ne!(again[0].id, first);
    assert_eq!(again[0].replaces.as_ref(), Some(&first));
    assert_eq!(again[0].recommended, Some(1));
    assert_eq!(again[0].options.len(), 2);
    let premise = again[0].premise.clone().unwrap();
    assert!(premise.contains("できなかった"), "{premise}");
}

/// 閉じた（答えずに退けた）組は、同じ組では聞き直さない。
#[tokio::test]
async fn a_dismissed_pair_is_not_asked_again() {
    let places = tempfile::tempdir().unwrap();
    let pair = conflicting_pair(
        MemoryStore::default(),
        None,
        places.path(),
        false,
        SessionState::Idle,
    )
    .await;
    let h = &pair.h;
    h.service.watch_overlaps().unwrap();
    let asks = pair_asks(h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");
    let before = h.state().await;
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let _: AttentionItem = read(answer(h, &asks[0].id, dismiss, "d1").await).await;
    let after = h.state().await;
    for id in [&pair.earlier, &pair.later] {
        assert_eq!(track(&after, id), track(&before, id));
    }
    h.advance(15 * 60);
    h.service.watch_overlaps().unwrap();
    assert!(pair_asks(h).await.is_empty());
}

/// 先の Track（#2、`two`）の作業を、途中で新しい会話に替える。前の会話は `old` の状態で残す。
fn swap_earlier_session(pair: &Pair, old: SessionState) -> (SessionId, SessionId) {
    let (before, dir) = pair.sessions[0].clone();
    pair.h.advance(10 * 60);
    let after = SessionId("the-new-one".into());
    // 会話の集合の順でたまたま新しい方が選ばれないよう、使っていない古い会話を増やす。
    let mut idle = Vec::new();
    for n in 0..20 {
        let id = SessionId(format!("an-old-one-{n}"));
        idle.push(DeckEvent::SessionUpdated(work_session(&id, &dir, old)));
        idle.push(DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(pair.earlier.clone()),
            session: id,
        }));
    }
    pair.h.emit(idle);
    pair.h.advance(60);
    pair.h.emit(vec![
        DeckEvent::SessionUpdated(work_session(&before, &dir, old)),
        DeckEvent::SessionUpdated(work_session(&after, &dir, SessionState::Idle)),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(pair.earlier.clone()),
            session: after.clone(),
        }),
    ]);
    (before, after)
}

/// 途中で会話を替えても、dot には新しい方の会話の ID を知らせ（#787）、先に始めた Track は変わらず、
/// dot への知らせと利用者の判断待ちが同じ先後を示す（#788）。
#[tokio::test]
async fn a_replaced_session_is_not_named_and_does_not_change_which_track_came_first() {
    // 前の会話が待機中のまま残っていても、もう終わっていても同じ。
    for old in [SessionState::Idle, SessionState::Done] {
        let places = tempfile::tempdir().unwrap();
        let pair = conflicting_pair(
            MemoryStore::default(),
            None,
            places.path(),
            true,
            SessionState::Idle,
        )
        .await;
        let h = &pair.h;
        let (before, after) = swap_earlier_session(&pair, old);
        h.service.watch_overlaps().unwrap();
        h.service.tick_coordinators();
        let told = sent_with(h, "merge されたあと");
        assert_eq!(told.len(), 1, "{told:?}");
        let text = &told[0].1;
        assert!(
            text.contains(&format!("作業セッション ID {after}")),
            "{text}"
        );
        assert!(!text.contains(&before.0), "{text}");
        assert!(!text.contains("an-old-one"), "{text}");
        let title = track(&h.state().await, &pair.earlier).title;
        assert!(
            text.contains(&format!("先に始めたのは「{title}」（{}）", pair.earlier)),
            "{text}"
        );

        h.advance(60 * 60);
        h.service.watch_overlaps().unwrap();
        let asks = pair_asks(h).await;
        assert_eq!(asks.len(), 1, "{asks:?}");
        assert!(
            asks[0]
                .id
                .0
                .starts_with(&format!("overlap-pair:{}:{}:", pair.earlier, pair.later)),
            "{}",
            asks[0].id
        );
        assert!(
            asks[0]
                .premise
                .as_deref()
                .unwrap()
                .contains(&format!("先に始めた Track「{title}」（{}）", pair.earlier)),
            "{:?}",
            asks[0].premise
        );
    }
}

/// 先の Track（#2、`two`）で、前からある会話が許可を待ったまま残り、10分あとに始めた新しい会話が手を止めている。
/// 動いた時刻は、変えた時刻にする。戻り値は、前からある会話と新しい会話。
fn leave_earlier_waiting(pair: &Pair) -> (SessionId, SessionId) {
    let (left, _) = pair.sessions[0].clone();
    let new = SessionId("a-new-one".into());
    pair.h.emit(vec![moved_session(
        pair,
        &left,
        0,
        SessionState::WaitingPermission,
    )]);
    pair.h.advance(10 * 60);
    pair.h.emit(vec![
        moved_session(pair, &new, 10 * 60, SessionState::Idle),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(pair.earlier.clone()),
            session: new.clone(),
        }),
    ]);
    (left, new)
}

/// 先の Track の worktree の会話が、今 `state` になった。`started` は [`T0`] からの秒。
fn moved_session(pair: &Pair, id: &SessionId, started: i64, state: SessionState) -> DeckEvent {
    let mut seen = work_session(id, &pair.sessions[0].1, state);
    seen.started_at = Some(at(T0 + started));
    seen.observed = Some(SessionObservation {
        at: pair.h.clock.now(),
        source: ObservationSource::AgentsCli,
    });
    DeckEvent::SessionUpdated(seen)
}

/// 許可を待ったまま放った古い会話ではなく、そのあとに動いた新しい会話の ID を dot に知らせる。古い会話を再開して
/// 待っているなら、そちらのまま（#892 の4）。
#[tokio::test]
async fn a_waiting_session_left_behind_is_not_named() {
    for resumed in [false, true] {
        let places = tempfile::tempdir().unwrap();
        let (store, idle) = (MemoryStore::default(), SessionState::Idle);
        let pair = conflicting_pair(store, None, places.path(), true, idle).await;
        let h = &pair.h;
        let (left, new) = leave_earlier_waiting(&pair);
        if resumed {
            for state in [SessionState::Working, SessionState::WaitingPermission] {
                h.advance(60);
                h.emit(vec![moved_session(&pair, &left, 0, state)]);
            }
        }
        h.service.watch_overlaps().unwrap();
        h.service.tick_coordinators();
        let told = sent_with(h, "merge されたあと");
        assert_eq!(told.len(), 1, "{told:?}");
        let (named, other) = if resumed { (left, new) } else { (new, left) };
        let text = &told[0].1;
        assert!(
            text.contains(&format!("作業セッション ID {named}")),
            "{resumed} {text}"
        );
        assert!(!text.contains(&other.0), "{resumed} {text}");
    }
}

/// 判断待ちを出してから会話を替え、次の見張りの前に「dot に分けさせる」を選んでも、今の会話の ID を知らせる
/// （#892 の5）。
#[tokio::test]
async fn splitting_names_the_session_that_took_over_after_the_last_look() {
    // 前の会話が待機中のまま残っていても、もう終わっていても同じ。
    for old in [SessionState::Idle, SessionState::Done] {
        let places = tempfile::tempdir().unwrap();
        let (store, idle) = (MemoryStore::default(), SessionState::Idle);
        let pair = conflicting_pair(store, None, places.path(), true, idle).await;
        let h = &pair.h;
        h.service.watch_overlaps().unwrap();
        h.service.tick_coordinators();
        h.advance(60 * 60);
        h.service.watch_overlaps().unwrap();
        let asks = pair_asks(h).await;
        assert_eq!(asks.len(), 1, "{asks:?}");
        let (before, after) = swap_earlier_session(&pair, old);
        let _: AttentionItem = read(answer(h, &asks[0].id, choose(1), "a1").await).await;
        h.service.tick_coordinators();
        let split = sent_with(h, "区画を見直して");
        assert_eq!(split.len(), 1, "{split:?}");
        let text = &split[0].1;
        for named in [&after, &pair.later_session] {
            assert!(
                text.contains(&format!("作業セッション ID {named}")),
                "{old:?} {text}"
            );
        }
        assert!(!text.contains(&before.0), "{old:?} {text}");
    }
}

/// 同じ Track の別の worktree の会話へ選び直すのは、前の会話がもう使えないときだけ。作業フォルダを今は読めないだけの
/// 会話はそのままにし、続けられない前の実行の Codex は選ばない（#892 の5）。
#[tokio::test]
async fn splitting_names_another_worktree_only_when_the_old_session_is_gone() {
    let cases = [
        (SessionState::Idle, true),
        (SessionState::Idle, false),
        (SessionState::Done, true),
    ];
    for (old, readable) in cases {
        let places = tempfile::tempdir().unwrap();
        let (store, idle) = (MemoryStore::default(), SessionState::Idle);
        let pair = conflicting_pair(store, None, places.path(), true, idle).await;
        let h = &pair.h;
        h.service.watch_overlaps().unwrap();
        h.service.tick_coordinators();
        h.advance(60 * 60);
        h.service.watch_overlaps().unwrap();
        let asks = pair_asks(h).await;
        assert_eq!(asks.len(), 1, "{asks:?}");
        let three = places.path().join("three");
        let add = ["worktree", "add", "-q", "--detach"];
        let args = [&add[..], &[three.to_str().unwrap(), "origin/develop"]].concat();
        git(&pair.two, &args);
        let (before, dir) = pair.sessions[0].clone();
        let mut seen = work_session(&before, &dir, old);
        if !readable {
            seen.cwd = None;
        }
        let mut events = vec![DeckEvent::SessionUpdated(seen)];
        for (n, provider) in [Provider::ClaudeCode, Provider::Codex]
            .into_iter()
            .enumerate()
        {
            let id = SessionId(format!("elsewhere-{n}"));
            let mut seen = work_session(&id, &three, SessionState::Unknown);
            seen.provider = provider;
            events.push(DeckEvent::SessionUpdated(seen));
            events.push(DeckEvent::BindingAdded(WorkBinding {
                target: BindingTarget::Track(pair.earlier.clone()),
                session: id,
            }));
        }
        h.emit(events);
        let _: AttentionItem = read(answer(h, &asks[0].id, choose(1), "a1").await).await;
        h.service.tick_coordinators();
        let split = sent_with(h, "区画を見直して");
        assert_eq!(split.len(), 1, "{split:?}");
        let named = match old {
            SessionState::Idle => before,
            _ => SessionId("elsewhere-0".into()),
        };
        assert!(
            split[0].1.contains(&format!("作業セッション ID {named}")),
            "{old:?} {readable} {}",
            split[0].1
        );
    }
}
