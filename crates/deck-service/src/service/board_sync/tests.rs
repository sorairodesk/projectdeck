//! GitHub Projects との同期の試験。GitHub は [`FakeBoard`] に差し替える。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter};
use deck_api::*;
use deck_sources::fake::{FakeAgentSource, FakeBoard, FakeWorkSource};
use deck_sources::{
    Fetched, GitHubBoard, GitHubIssueWriter, SourceError, SystemRunner, TranscriptReader,
    WorkSource,
};
use deck_store::fake::MemoryStore;
use deck_store::{BoardMove, BoardRef, IconStore, IdeaStore, OUTBOX_MAX_ATTEMPTS, StoreWrite};

use super::super::{Service, lock};
use super::SOURCE;
use crate::{Clock, DefaultModels, Deps, DotSettings};

const T0: i64 = 1_796_117_400;

fn at(unix_secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(unix_secs).unwrap()
}

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        at(self.0.load(Ordering::SeqCst))
    }
}

struct CountedWorks(FakeWorkSource, Arc<AtomicUsize>);

impl WorkSource for CountedWorks {
    fn fetch_projects(&self) -> Result<Fetched<ProjectSummary>, SourceError> {
        self.0.fetch_projects()
    }

    fn fetch_works(&self) -> Result<Fetched<WorkSummary>, SourceError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.fetch_works()
    }

    fn fetch_work_detail(&self, work: &WorkRef) -> Result<WorkDetail, SourceError> {
        self.0.fetch_work_detail(work)
    }
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn item(number: u32) -> GitHubItem {
    GitHubItem::new(repo(), IssueNumber(number))
}

fn github_board() -> GitHubBoard {
    GitHubBoard {
        owner: "o".into(),
        number: 1,
    }
}

/// 企画「deck」の看板があるサービス。看板のほかの試験（見張りなど）も使う。
pub(in crate::service) struct Harness {
    pub(in crate::service) service: Service,
    board: Arc<FakeBoard>,
    clock: Arc<TestClock>,
    work_fetches: Arc<AtomicUsize>,
    _home: tempfile::TempDir,
}

fn harness_with(works: Vec<WorkSummary>) -> Harness {
    build(works, true)
}

fn build(works: Vec<WorkSummary>, github_projects_write: bool) -> Harness {
    let home = tempfile::tempdir().unwrap();
    let board = Arc::new(FakeBoard::default());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let work_fetches = Arc::new(AtomicUsize::new(0));
    let work_source = FakeWorkSource {
        works,
        fetched_at: Some(at(T0)),
        ..Default::default()
    };
    let service = Service::new(Deps {
        store: Box::new(MemoryStore::default()),
        runtime: Box::new(FakeAgentRuntime::default()),
        drafter: Arc::new(FakeIdeaDrafter::default()),
        picker: Arc::new(deck_agent::FakeWeeklyPicker::default()),
        work_source: Arc::new(CountedWorks(work_source, work_fetches.clone())),
        agent_source: Arc::new(FakeAgentSource::default()),
        transcripts: Arc::new(TranscriptReader::for_home(home.path())),
        clock: clock.clone(),
        workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/tmp/ws"))),
        models: DefaultModels::default(),
        host_names: Vec::new(),
        dots: DotSettings {
            dir: home.path().join("coordinators"),
            ..Default::default()
        },
        ideas: IdeaStore::new(home.path().join("ideas")),
        issues: GitHubIssueWriter::new(Vec::new()),
        reports_dir: home.path().join("reports"),
        reports_limit_bytes: 1 << 30,
        media_runner: Arc::new(SystemRunner::default()),
        icons: IconStore::new(home.path().join("icons")),
        boards: [(ProjectId("deck".into()), BoardRef::new("o", 1))].into(),
        board_writer: board.clone(),
        board_reader: board.clone(),
        github_projects_write,
        vault_exclude_names: Vec::new(),
        devices: crate::Devices::none(),
        gh_accounts: Default::default(),
        host: Arc::new(crate::UnwiredHostObserver),
        standby: false,
    })
    .unwrap();
    Harness {
        service,
        board,
        clock,
        work_fetches,
        _home: home,
    }
}

pub(in crate::service) fn harness() -> Harness {
    harness_with(Vec::new())
}

impl Harness {
    /// 別のスレッドからも使うサービスと、そのデータのフォルダ。
    pub(in crate::service) fn shared(self) -> (Arc<Service>, tempfile::TempDir) {
        (Arc::new(self.service), self._home)
    }

    fn set_time(&self, unix_secs: i64) {
        self.clock.0.store(unix_secs, Ordering::SeqCst);
        self.board.state.lock().unwrap().now = unix_secs;
    }

    /// `items` をつないだ Todo の Track を、時刻 `T0` で置く。
    fn add_track(&self, items: &[u32]) {
        self.add_track_in(Column::Todo, items);
    }

    /// `items` をつないだ `column` の Track を、時刻 `T0` で置く。
    fn add_track_in(&self, column: Column, items: &[u32]) {
        let track = Track {
            id: TrackId("t1".into()),
            project: ProjectId("deck".into()),
            title: "同期".into(),
            column,
            priority: None,
            tags: Vec::new(),
            links: items
                .iter()
                .map(|&number| TrackLink {
                    item: TrackItem::Issue(item(number)),
                    origin: LinkOrigin::Manual,
                })
                .collect(),
            created_at: at(T0),
            updated_at: at(T0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let mut inner = lock(&self.service.inner);
        self.service
            .record(&mut inner, at(T0), DeckEvent::TrackUpdated(track))
            .unwrap();
    }

    fn track(&self) -> Track {
        lock(&self.service.inner)
            .store
            .state()
            .unwrap()
            .tracks
            .remove(0)
    }

    /// Deck で列を動かす（Track の API がするのと同じ書き込み）。
    fn move_in_deck(&self, column: Column) {
        let mut track = self.track();
        let now = self.clock.now();
        track.column = column;
        track.updated_at = now;
        let moves = track
            .links
            .iter()
            .filter_map(|link| link.item.github())
            .map(|item| BoardMove {
                board: BoardRef::new("o", 1),
                item: item.clone(),
                column,
                label: None,
            })
            .collect();
        lock(&self.service.inner)
            .store
            .write(
                now,
                StoreWrite {
                    events: vec![DeckEvent::TrackUpdated(track)],
                    moves,
                    response: None,

                    ..StoreWrite::default()
                },
            )
            .unwrap();
    }

    /// GitHub の画面で Status を変える。
    fn move_on_github(&self, number: u32, column: Column, unix_secs: i64) {
        self.board.state.lock().unwrap().put(
            &github_board(),
            &item(number),
            Some(column),
            unix_secs,
        );
    }

    fn written(&self) -> Vec<(u32, Column)> {
        self.board
            .state
            .lock()
            .unwrap()
            .writes
            .iter()
            .map(|(_, item, column)| (item.number().0, *column))
            .collect()
    }

    fn pending(&self) -> Vec<(u32, u32)> {
        lock(&self.service.inner)
            .store
            .outbox()
            .unwrap()
            .iter()
            .map(|entry| (entry.item.number().0, entry.attempts))
            .collect()
    }

    fn source(&self) -> SourceStatus {
        lock(&self.service.inner).sources[SOURCE].clone()
    }

    fn sync(&self) {
        self.service.send_board_moves().unwrap();
        self.service.fetch_boards().unwrap();
    }
}

#[test]
fn deck_moves_are_sent_to_every_linked_item() {
    let h = harness();
    h.add_track(&[1, 2]);
    h.move_in_deck(Column::Preview);
    h.sync();
    assert_eq!(h.written(), [(1, Column::Preview), (2, Column::Preview)]);
    assert!(h.pending().is_empty());
    assert_eq!(h.source().state, FetchState::Ok);
}

#[test]
fn failed_moves_are_retried_later_and_shown() {
    let h = harness();
    h.add_track(&[1]);
    h.move_in_deck(Column::Preview);
    h.board.state.lock().unwrap().fail_writes = Some(SourceError::Failed("壊れた".into()));
    h.service.send_board_moves().unwrap();
    assert_eq!(h.pending(), [(1, 1)]);
    let source = h.source();
    assert_eq!(source.state, FetchState::Failed);
    assert!(source.message.unwrap().contains("壊れた"));

    // 次の時刻の前は送らない。
    h.board.state.lock().unwrap().fail_writes = None;
    h.set_time(T0 + 29);
    h.service.send_board_moves().unwrap();
    assert!(h.written().is_empty());
    h.set_time(T0 + 30);
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written(), [(1, Column::Preview)]);
    assert!(h.pending().is_empty());
    assert_eq!(h.source().message, None);
}

#[test]
fn exhausted_quota_waits_without_counting_an_attempt() {
    let h = harness();
    h.add_track(&[1]);
    h.move_in_deck(Column::Preview);
    h.board.state.lock().unwrap().fail_quota = Some(SourceError::Failed("利用枠".into()));
    h.sync();
    assert_eq!(h.pending(), [(1, 0)]);
    assert_eq!(h.board.state.lock().unwrap().fetches, 0);
    assert_eq!(h.source().state, FetchState::Failed);
}

/// 項目の多い Project は、読むたびに点数を使うので、件数に合わせて間を空ける。
#[test]
fn a_large_board_rests_between_reads() {
    let h = harness();
    for number in 1..=1_500 {
        h.move_on_github(number, Column::Todo, T0);
    }
    let fetches = |after: i64| {
        h.set_time(T0 + after);
        h.service.fetch_boards().unwrap();
        h.board.state.lock().unwrap().fetches
    };
    assert_eq!(fetches(0), 1);
    assert_eq!(fetches(89), 1);
    assert_eq!(h.source().state, FetchState::Ok);
    assert_eq!(fetches(90), 2);
    // 休んでいる間に利用枠が切れたら、戻ったときにすぐ読んで、失敗の表示を消す。
    h.add_track(&[1]);
    h.move_in_deck(Column::Preview);
    h.board.state.lock().unwrap().fail_quota = Some(SourceError::Failed("利用枠".into()));
    h.service.send_board_moves().unwrap();
    assert_eq!(h.source().state, FetchState::Failed);
    h.board.state.lock().unwrap().fail_quota = None;
    assert_eq!(fetches(100), 3);
    assert_eq!(h.source().state, FetchState::Ok);
}

/// GitHub で Status を進めても Track は動かず、Deck の値で書き直す（#299）。
#[test]
fn a_github_status_never_moves_the_track_and_is_rewritten() {
    for column in [Column::Todo, Column::InProgress, Column::Preview] {
        let h = harness();
        h.add_track_in(Column::Idea, &[1]);
        h.move_on_github(1, Column::Idea, T0);
        h.service.fetch_boards().unwrap();
        h.set_time(T0 + 100);
        h.move_on_github(1, column, T0 + 90);
        h.service.fetch_boards().unwrap();
        assert_eq!(h.track().column, Column::Idea, "{column:?}");
        assert_eq!(h.track().updated_at, at(T0));
        assert_eq!(h.pending(), [(1, 0)]);
        h.sync();
        assert_eq!(h.written(), [(1, Column::Idea)]);
        assert_eq!(h.track().column, Column::Idea);
        // 書き直したあとは、同じ値をもう一度取得しても何も書かない。
        let rev = h.service.rev();
        h.sync();
        assert_eq!(h.service.rev(), rev);
        assert_eq!(h.written().len(), 1);
    }
}

/// GitHub の Done は書き直さない。Done にするのは Issue の close などの事実で、作業の取得から来る。
#[test]
fn a_github_done_is_left_for_the_close_to_decide() {
    let h = harness();
    h.add_track(&[1]);
    h.move_on_github(1, Column::Todo, T0);
    h.service.fetch_boards().unwrap();
    h.move_on_github(1, Column::Done, T0 + 1);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.track().column, Column::Todo);
    assert!(h.pending().is_empty());
}

/// 初めて見た項目は覚えるだけで、書き直さない。Deck の記録を作り直しても、GitHub に残る列
/// （復旧の手がかり）を上書きしない。その後 GitHub で変われば書き直す。
#[test]
fn an_item_seen_for_the_first_time_is_only_remembered() {
    let h = harness();
    h.add_track_in(Column::Idea, &[1, 2]);
    h.move_on_github(1, Column::Preview, T0);
    h.board
        .state
        .lock()
        .unwrap()
        .put(&github_board(), &item(2), None, T0);
    h.sync();
    h.sync();
    assert!(h.written().is_empty());
    assert_eq!(h.track().column, Column::Idea);
    h.move_on_github(1, Column::Todo, T0 + 10);
    h.sync();
    h.sync();
    assert_eq!(h.written(), [(1, Column::Idea)]);
}

#[test]
fn deck_wins_while_a_move_is_pending() {
    let h = harness();
    h.add_track(&[1]);
    h.move_on_github(1, Column::Todo, T0 - 100);
    h.service.fetch_boards().unwrap();
    h.move_in_deck(Column::Preview);
    h.set_time(T0 + 10);
    h.move_on_github(1, Column::Idea, T0 + 5);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.track().column, Column::Preview);
    h.sync();
    assert_eq!(h.written(), [(1, Column::Preview)]);
    assert_eq!(h.track().column, Column::Preview);
}

/// 諦めるまで送って失敗させる。
fn give_up(h: &Harness) {
    h.board.state.lock().unwrap().fail_writes = Some(SourceError::Failed("壊れた".into()));
    for attempt in 1..=i64::from(OUTBOX_MAX_ATTEMPTS) {
        h.set_time(T0 + attempt * 3_600);
        h.service.send_board_moves().unwrap();
    }
    h.board.state.lock().unwrap().fail_writes = None;
    assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);
}

/// 諦めた待ちは、GitHub がもう同じ列なら消し、違えば1日おいて積み直す。
#[test]
fn a_given_up_move_is_queued_again_a_day_later() {
    let h = harness();
    h.add_track(&[1]);
    h.move_on_github(1, Column::Todo, T0 - 100);
    h.service.fetch_boards().unwrap();
    h.move_in_deck(Column::Preview);
    give_up(&h);
    let given_up = T0 + i64::from(OUTBOX_MAX_ATTEMPTS) * 3_600 + 3_600;
    h.set_time(given_up);
    h.service.fetch_boards().unwrap();
    h.service.send_board_moves().unwrap();
    assert!(h.written().is_empty());
    assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);
    assert!(h.source().message.unwrap().contains("再試行をやめた"));
    // GitHub の値は取り込まない。
    assert_eq!(h.track().column, Column::Preview);

    // 最後の失敗（`given_up` の1時間前）から1日たつまでは積み直さない。
    h.set_time(given_up + 82_799);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);
    h.set_time(given_up + 82_800);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.pending(), [(1, 0)]);
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written(), [(1, Column::Preview)]);
    assert!(h.pending().is_empty());
    assert_eq!(h.source().message, None);
}

#[test]
fn a_given_up_move_is_dropped_when_there_is_nothing_left_to_write() {
    // GitHub がもう同じ列、GitHub が Done、Track をアーカイブした。
    for case in 0..3 {
        let h = harness();
        h.add_track(&[1]);
        h.move_in_deck(Column::Preview);
        give_up(&h);
        match case {
            0 => h.move_on_github(1, Column::Preview, T0),
            1 => h.move_on_github(1, Column::Done, T0),
            _ => {
                h.move_on_github(1, Column::Todo, T0);
                let mut track = h.track();
                track.archived_at = Some(at(T0));
                let mut inner = lock(&h.service.inner);
                h.service
                    .record(&mut inner, at(T0), DeckEvent::TrackUpdated(track))
                    .unwrap();
            }
        }
        h.service.fetch_boards().unwrap();
        assert!(h.pending().is_empty(), "{case}");
        assert_eq!(h.source().message, None, "{case}");
    }
}

#[test]
fn every_linked_item_on_the_board_is_rewritten_to_the_track_column() {
    let h = harness();
    h.add_track(&[1, 2, 3]);
    for number in [1, 2] {
        h.move_on_github(number, Column::Todo, T0);
    }
    h.service.fetch_boards().unwrap();
    h.move_on_github(1, Column::InProgress, T0 + 10);
    h.move_on_github(2, Column::Todo, T0 + 20);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.track().column, Column::Todo);
    // Project に入っていない 3 は足さない（足すのは看板の整理）。同じ列の 2 は書かない。
    assert_eq!(h.pending(), [(1, 0)]);
    h.sync();
    assert_eq!(h.written(), [(1, Column::Todo)]);
}

/// GitHub で Status を Todo にしてから見つけた Issue も、Deck では Idea で始まる（#299）。
#[test]
fn a_new_issue_already_in_todo_on_github_starts_as_an_idea() {
    let work = WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(1),
        },
        title: "外で Todo にされた Issue".into(),
        column: Column::Todo,
        priority: None,
        tags: vec![Tag("採用".into())],
        pr: None,
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work]);
    h.service.poll_works().unwrap();
    h.move_on_github(1, Column::Todo, T0);
    h.sync();
    h.sync();
    assert_eq!(h.track().column, Column::Idea);
    // 初めて見た Status は書き直さない（上の `an_item_seen_for_the_first_time_is_only_remembered`）。
    assert!(h.written().is_empty());
}

#[test]
fn a_changed_pull_request_refetches_works_at_most_once_a_minute() {
    let work = WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(1),
        },
        title: "PR のある作業".into(),
        column: Column::Preview,
        priority: None,
        tags: Vec::new(),
        pr: Some(PrRef {
            number: 10,
            url: "https://github.com/o/r/pull/10".into(),
            state: PrState::Open,
            head_sha: Some("abc".into()),
            ci: None,
            ci_note: None,
            origin: None,
        }),
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work]);
    h.service.poll_works().unwrap();
    h.service.poll_github_changes().unwrap();
    assert_eq!(
        h.board.state.lock().unwrap().heads,
        [(repo(), "abc".into())]
    );
    h.board.state.lock().unwrap().changed = true;
    h.service.poll_github_changes().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), 1);
    // 直前の取得から1分がたったら、見つけた変化の分を取り直す。
    h.set_time(T0 + 60);
    h.service.poll_github_changes().unwrap();
    h.service.poll_github_changes().unwrap();
    assert_eq!(h.work_fetches.load(Ordering::SeqCst), 2);
    // 外した企画の PR は見ない（#419）。
    crate::service::project_registry::tests::remove(&h.service, "deck");
    h.service.poll_github_changes().unwrap();
    assert_eq!(h.board.state.lock().unwrap().heads, []);
}

#[test]
fn retries_slow_down_to_an_hour() {
    let delays: Vec<i64> = (0..OUTBOX_MAX_ATTEMPTS).map(super::retry_after).collect();
    assert_eq!(delays[..4], [30, 60, 120, 240]);
    assert_eq!(delays[7..], [3_600; 5]);
}

/// 書き込みを止めた設定。
fn read_only() -> Harness {
    build(Vec::new(), false)
}

#[test]
fn writes_are_held_in_the_outbox_while_disabled() {
    let mut h = read_only();
    assert_eq!(h.source().held_writes, Some(0));
    h.add_track(&[1]);
    h.move_in_deck(Column::Preview);
    h.service.send_board_moves().unwrap();
    assert!(h.written().is_empty());
    // 試行の回数は数えない。
    assert_eq!(h.pending(), [(1, 0)]);
    let source = h.source();
    assert_eq!(source.held_writes, Some(1));
    assert_eq!(source.message, None);
    assert_ne!(source.state, FetchState::Failed);
    // 有効にして起動し直すと、残っていた待ちを送る。
    h.service.github_projects_write = true;
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written(), [(1, Column::Preview)]);
    assert!(h.pending().is_empty());
}

#[test]
fn nothing_is_imported_or_rewritten_while_disabled() {
    let mut h = read_only();
    h.add_track(&[1, 2]);
    h.set_time(T0 + 100);
    h.move_on_github(2, Column::Preview, T0 + 20);
    h.sync();
    assert_eq!(h.track().column, Column::Todo);
    assert!(h.pending().is_empty());
    assert!(h.written().is_empty());
    assert_eq!(h.source().state, FetchState::Ok);
    assert_eq!(h.source().held_writes, Some(0));
    // 有効にしたあとも、止めている間に見た値は変化とみなさず、書き直さない。その後の変化は書き直す。
    h.service.github_projects_write = true;
    h.sync();
    h.sync();
    assert!(h.written().is_empty());
    h.move_on_github(2, Column::InProgress, T0 + 30);
    h.sync();
    h.sync();
    assert_eq!(h.written(), [(2, Column::Todo)]);
}

#[test]
fn read_failures_are_shown_while_writes_are_disabled() {
    let h = read_only();
    h.add_track(&[1]);
    h.board.state.lock().unwrap().fail_quota = Some(SourceError::Failed("利用枠".into()));
    h.sync();
    let source = h.source();
    assert_eq!(source.state, FetchState::Failed);
    assert_eq!(source.held_writes, Some(0));
}

/// 閉じた Issue の Track は Done になり、Project でまだ Done でない項目にだけ Done を書く。
#[test]
fn closing_issues_moves_the_track_to_done_and_writes_only_what_is_not_done_yet() {
    let work = |issue: u32, column: Column| WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(issue),
        },
        title: format!("#{issue}"),
        column,
        priority: None,
        tags: Vec::new(),
        pr: None,
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work(1, Column::Done), work(2, Column::Done)]);
    h.add_track(&[1, 2]);
    {
        let mut inner = lock(&h.service.inner);
        for issue in [1, 2] {
            let before = DeckEvent::WorkUpdated(work(issue, Column::InProgress));
            h.service.record(&mut inner, at(T0), before).unwrap();
        }
    }
    // #2 は GitHub Projects の自動化などで、もう Done になっている。
    h.move_on_github(2, Column::Done, T0 - 1);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.track().column, Column::Todo);

    h.set_time(T0 + 10);
    h.service.poll_works().unwrap();
    let track = h.track();
    assert_eq!(track.column, Column::Done);
    assert_eq!(track.updated_at, at(T0 + 10));
    assert_eq!(h.pending(), [(1, 0)]);
    h.sync();
    assert_eq!(h.written(), [(1, Column::Done)]);
    assert_eq!(h.track().column, Column::Done);
}

/// 「採用」ラベルの Issue も Todo にはせず、看板にない Issue は看板に足す。書き込みを止めていれば何もしない。
#[test]
fn triage_adds_missing_issues_without_promoting_them() {
    let work = |issue: u32, labels: &[&str]| WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(issue),
        },
        title: format!("#{issue}"),
        column: Column::Idea,
        priority: None,
        tags: labels.iter().map(|l| Tag((*l).into())).collect(),
        pr: None,
        updated_at: Some(at(T0)),
    };
    let works = vec![work(1, &["採用"]), work(2, &[]), work(3, &["見送り"])];
    let held = build(works.clone(), false);
    held.service.poll_works().unwrap();
    held.move_on_github(1, Column::Idea, T0);
    held.sync();
    held.service.triage_board().unwrap();
    assert!(
        held.pending().is_empty(),
        "書き込みを止めている間は積まない"
    );

    let h = harness_with(works);
    // 取得の前は、看板にあるかを決められないので何もしない。
    h.service.poll_works().unwrap();
    h.service.triage_board().unwrap();
    assert!(h.pending().is_empty());

    h.move_on_github(1, Column::Idea, T0);
    h.sync();
    h.set_time(T0 + 10);
    h.service.triage_board().unwrap();
    h.service.send_board_moves().unwrap();
    // 「採用」ラベルの #1 は看板の候補のまま。看板にない #2 だけ候補に足す。
    assert_eq!(h.written(), [(2, Column::Idea)]);
    let state = lock(&h.service.inner).store.state().unwrap();
    let column_of = |n: u32| {
        state
            .tracks
            .iter()
            .find(|t| t.links.iter().any(|l| l.item.github() == Some(&item(n))))
            .map(|t| t.column)
    };
    assert_eq!(column_of(1), Some(Column::Idea), "候補から上げるのは利用者");
    // 見送りの Issue からは Track を作らず（#163）、看板にも足さない。
    assert_eq!(column_of(3), None);

    // 同じ状態では、次の回に何もしない。
    h.sync();
    h.service.triage_board().unwrap();
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written().len(), 1);
}

/// 看板に足す書き込みを諦めても、1日おいて足し直す（#299 で見つけた穴）。
#[test]
fn triage_tries_again_a_day_after_giving_up() {
    let work = WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(1),
        },
        title: "#1".into(),
        column: Column::Idea,
        priority: None,
        tags: Vec::new(),
        pr: None,
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work]);
    h.service.poll_works().unwrap();
    // 看板の取得を成功させるため、ほかの項目を1つ置く。
    h.move_on_github(9, Column::Idea, T0);
    h.sync();
    h.service.triage_board().unwrap();
    assert_eq!(h.pending(), [(1, 0)]);
    give_up(&h);
    let given_up = T0 + i64::from(OUTBOX_MAX_ATTEMPTS) * 3_600 + 3_600;
    h.set_time(given_up);
    h.service.fetch_boards().unwrap();
    h.service.triage_board().unwrap();
    assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);
    h.set_time(given_up + 86_400);
    h.service.fetch_boards().unwrap();
    h.service.triage_board().unwrap();
    assert_eq!(h.pending(), [(1, 0)]);
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written(), [(1, Column::Idea)]);
}

/// 看板に足す待ちを諦めたあと、その Issue を見送りにしたら、待ちを消す。
#[test]
fn triage_drops_a_given_up_add_that_is_no_longer_wanted() {
    let work = |tags: Vec<Tag>| WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(1),
        },
        title: "#1".into(),
        column: Column::Idea,
        priority: None,
        tags,
        pr: None,
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work(Vec::new())]);
    h.service.poll_works().unwrap();
    h.move_on_github(9, Column::Idea, T0);
    h.sync();
    h.service.triage_board().unwrap();
    give_up(&h);
    {
        let mut inner = lock(&h.service.inner);
        let declined = DeckEvent::WorkUpdated(work(vec![Tag("見送り".into())]));
        h.service.record(&mut inner, at(T0), declined).unwrap();
    }
    h.set_time(T0 + 30 * 86_400);
    h.service.fetch_boards().unwrap();
    h.service.triage_board().unwrap();
    assert!(h.pending().is_empty());
}

/// Track の列、GitHub の列、項目の番号と見た所。
type Drift = (Column, Column, Vec<(u32, BoardDriftSource)>);

fn drift(h: &Harness) -> Vec<Drift> {
    h.service
        .board_drift()
        .unwrap()
        .drifts
        .into_iter()
        .map(|d| {
            let items = d
                .items
                .iter()
                .map(|i| (i.item.number().0, i.source))
                .collect();
            (d.column, d.github, items)
        })
        .collect()
}

/// 復旧の一覧には、Status と採用のラベルのずれが出る。選んで Track を動かすと消える（#299）。
#[test]
fn the_drift_lists_the_status_and_the_adopted_label_until_taken() {
    let work = WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(1),
        },
        title: "作り直す前に採用した Issue".into(),
        column: Column::Todo,
        priority: None,
        tags: vec![Tag("採用".into())],
        pr: None,
        updated_at: Some(at(T0)),
    };
    let h = harness_with(vec![work]);
    h.service.poll_works().unwrap();
    assert_eq!(h.service.board_drift().unwrap().checked_at, None);
    h.move_on_github(1, Column::Todo, T0);
    h.sync();
    assert_eq!(h.track().column, Column::Idea);
    let list = h.service.board_drift().unwrap();
    assert_eq!(list.checked_at, Some(at(T0)));
    assert_eq!(list.drifts[0].title, "作り直す前に採用した Issue");
    assert_eq!(
        drift(&h),
        [(
            Column::Idea,
            Column::Todo,
            vec![
                (1, BoardDriftSource::Status),
                (1, BoardDriftSource::AdoptedLabel)
            ]
        )]
    );

    let track = h.track().id;
    h.service
        .update_track(
            &track,
            UpdateTrackRequest {
                title: None,
                column: Some(Column::Todo),
                priority: None,
                clear_priority: false,
                tags: None,
                idempotency_key: IdempotencyKey("take".into()),
                clear_model: false,
                model: None,
            },
        )
        .unwrap();
    assert_eq!(h.track().column, Column::Todo);
    assert!(drift(&h).is_empty());
}

/// 項目ごとに違う列を示せば列ごとに分けて出す。GitHub の Done は出さない。
#[test]
fn the_drift_splits_columns_and_leaves_out_done() {
    let h = harness();
    h.add_track_in(Column::Idea, &[1, 2, 3, 4]);
    h.move_on_github(1, Column::Done, T0);
    h.move_on_github(2, Column::Preview, T0);
    h.move_on_github(3, Column::Todo, T0);
    h.move_on_github(4, Column::Idea, T0);
    h.sync();
    assert_eq!(
        drift(&h),
        [
            (
                Column::Idea,
                Column::Todo,
                vec![(3, BoardDriftSource::Status)]
            ),
            (
                Column::Idea,
                Column::Preview,
                vec![(2, BoardDriftSource::Status)]
            ),
        ]
    );
}

/// Deck の書き込みを送り終えていない項目は、GitHub がまだ古い値なので出さない。
#[test]
fn the_drift_leaves_out_items_with_a_pending_write() {
    let h = harness();
    h.add_track_in(Column::Idea, &[1]);
    h.move_on_github(1, Column::Preview, T0);
    h.sync();
    assert_eq!(drift(&h).len(), 1);
    h.move_in_deck(Column::Todo);
    assert_eq!(h.pending(), [(1, 0)]);
    assert!(drift(&h).is_empty());
    h.service.send_board_moves().unwrap();
    h.service.fetch_boards().unwrap();
    assert!(drift(&h).is_empty());
}

/// 送るのを諦めた待ちがある項目も出さない。GitHub に残るのは、Deck が書けなかった古い値のため。
#[test]
fn the_drift_leaves_out_items_with_a_given_up_write() {
    let h = harness();
    h.add_track_in(Column::Idea, &[1]);
    h.move_on_github(1, Column::Preview, T0);
    h.sync();
    h.move_in_deck(Column::Todo);
    give_up(&h);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.track().column, Column::Todo);
    assert!(drift(&h).is_empty());
}

/// Done の Track は出さない。古い Status で、閉じた作業の Track を開き直さないため。
#[test]
fn the_drift_leaves_out_done_tracks() {
    let h = harness();
    h.add_track_in(Column::Done, &[1]);
    h.move_on_github(1, Column::InProgress, T0);
    h.sync();
    assert!(drift(&h).is_empty());
}

/// しまった Track は出さない。
#[test]
fn the_drift_leaves_out_archived_tracks() {
    let h = harness();
    h.add_track_in(Column::Idea, &[1]);
    h.move_on_github(1, Column::Preview, T0);
    h.sync();
    let mut track = h.track();
    track.archived_at = Some(at(T0 + 1));
    let mut inner = lock(&h.service.inner);
    h.service
        .record(&mut inner, at(T0 + 1), DeckEvent::TrackUpdated(track))
        .unwrap();
    drop(inner);
    assert!(drift(&h).is_empty());
}

fn issue_work(number: u32, tags: &[&str]) -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("deck".into()),
            repo: repo(),
            issue: IssueNumber(number),
        },
        title: format!("Issue {number}"),
        column: Column::Idea,
        priority: None,
        tags: tags.iter().map(|t| Tag((*t).into())).collect(),
        pr: None,
        updated_at: Some(at(T0)),
    }
}

impl Harness {
    fn move_track(&self, column: Column, key: &str) {
        let track = self.track().id;
        self.service
            .update_track(
                &track,
                UpdateTrackRequest {
                    title: None,
                    column: Some(column),
                    priority: None,
                    clear_priority: false,
                    tags: None,
                    idempotency_key: IdempotencyKey(key.into()),
                    clear_model: false,
                    model: None,
                },
            )
            .unwrap();
    }

    fn label_writes(&self) -> Vec<(u32, bool)> {
        self.board
            .state
            .lock()
            .unwrap()
            .label_writes
            .iter()
            .map(|(item, label, present)| {
                assert_eq!(label, "採用");
                (item.number().0, *present)
            })
            .collect()
    }
}

/// Deck で採用すると Issue に「採用」を付け、Idea へ戻すと外す。先へ進めても付け直さない。
#[test]
fn adopting_in_deck_puts_the_label_and_moving_back_takes_it_off() {
    let h = harness_with(vec![issue_work(1, &[])]);
    h.service.poll_works().unwrap();
    h.sync();
    assert_eq!(h.track().column, Column::Idea);
    assert!(h.label_writes().is_empty());

    h.move_track(Column::Todo, "adopt");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true)]);
    assert!(h.written().contains(&(1, Column::Todo)));

    h.move_track(Column::InProgress, "start");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true)]);

    h.move_track(Column::Idea, "back");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true), (1, false)]);
    assert!(h.pending().is_empty());
}

/// もとから Idea の Track には触らない。GitHub で人が付けたラベルは、復旧の手がかりとして残る。
#[test]
fn an_idea_track_keeps_a_label_put_on_github() {
    let h = harness_with(vec![issue_work(1, &["採用"])]);
    h.board
        .state
        .lock()
        .unwrap()
        .labels
        .push((item(1), "採用".into()));
    h.service.poll_works().unwrap();
    h.move_on_github(1, Column::Todo, T0);
    h.sync();
    // Status の書き直しも、題名の変更も、ラベルには触らない。
    h.move_on_github(1, Column::InProgress, T0 + 1);
    h.sync();
    let track = h.track().id;
    h.service
        .update_track(
            &track,
            UpdateTrackRequest {
                title: Some("新しい題名".into()),
                column: None,
                priority: None,
                clear_priority: false,
                tags: None,
                idempotency_key: IdempotencyKey("title".into()),
                clear_model: false,
                model: None,
            },
        )
        .unwrap();
    h.sync();
    assert_eq!(h.track().column, Column::Idea);
    assert!(h.written().contains(&(1, Column::Idea)));
    assert!(h.label_writes().is_empty());
    assert_eq!(h.board.state.lock().unwrap().labels.len(), 1);
}

/// ラベルを書けなくても列は写し、ラベルだけを再試行する。PR には付けない。
#[test]
fn a_failed_label_write_still_moves_the_column_and_prs_get_none() {
    let h = harness_with(vec![issue_work(1, &[])]);
    h.board.state.lock().unwrap().pull_requests.push(item(9));
    h.service.poll_works().unwrap();
    h.sync();
    let track = h.track().id;
    h.service
        .add_track_link(
            &track,
            TrackLinkRequest {
                item: TrackItem::Pr(item(9)),
                idempotency_key: IdempotencyKey("pr".into()),
            },
        )
        .unwrap();
    h.board.state.lock().unwrap().fail_labels = Some(SourceError::Failed("権限がない".into()));
    h.move_track(Column::Todo, "adopt");
    h.service.send_board_moves().unwrap();
    assert!(h.written().contains(&(1, Column::Todo)));
    assert!(h.written().contains(&(9, Column::Todo)));
    assert_eq!(h.pending().len(), 2);
    let message = h.source().message.unwrap();
    assert!(message.contains("採用のラベル"), "{message}");

    h.board.state.lock().unwrap().fail_labels = None;
    h.set_time(T0 + 30);
    h.service.send_board_moves().unwrap();
    assert_eq!(h.label_writes(), [(1, true)]);
    assert!(h.pending().is_empty());
}

/// 採用中の Track に足した Issue にも、採用のラベルを付ける（Deck の承認の写し）。
#[test]
fn an_issue_added_to_an_adopted_track_gets_the_label() {
    let h = harness_with(vec![issue_work(1, &[])]);
    h.service.poll_works().unwrap();
    h.sync();
    h.move_track(Column::Todo, "adopt");
    h.sync();
    let track = h.track().id;
    h.service
        .add_track_link(
            &track,
            TrackLinkRequest {
                item: TrackItem::Issue(item(5)),
                idempotency_key: IdempotencyKey("link".into()),
            },
        )
        .unwrap();
    h.sync();
    assert_eq!(h.label_writes(), [(1, true), (5, true)]);
}

#[test]
fn the_label_follows_only_a_column_change_made_in_deck() {
    use super::adopted_label;
    assert_eq!(adopted_label(None, Column::Idea), None);
    assert_eq!(adopted_label(Some(Column::Idea), Column::Idea), None);
    assert_eq!(adopted_label(Some(Column::Todo), Column::Idea), Some(false));
    assert_eq!(adopted_label(Some(Column::Done), Column::Idea), Some(false));
    assert_eq!(adopted_label(Some(Column::Idea), Column::Todo), Some(true));
    assert_eq!(
        adopted_label(Some(Column::Todo), Column::Preview),
        Some(true)
    );
    assert_eq!(adopted_label(Some(Column::Preview), Column::Done), None);
}

/// 採用のラベルを書く諦めた待ちは、GitHub がもう同じ列でも消さず、1日おいて積み直す。
#[test]
fn a_given_up_label_is_queued_again_even_when_the_column_matches() {
    let h = harness_with(vec![issue_work(1, &[])]);
    h.service.poll_works().unwrap();
    h.sync();
    h.move_track(Column::Todo, "adopt");
    give_up(&h);
    // 人が GitHub で同じ列にしても、ラベルはまだ書いていない。
    h.move_on_github(1, Column::Todo, T0);
    let given_up = T0 + i64::from(OUTBOX_MAX_ATTEMPTS) * 3_600 + 3_600;
    h.set_time(given_up);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);
    h.set_time(given_up + 82_800);
    h.service.fetch_boards().unwrap();
    assert_eq!(h.pending(), [(1, 0)]);
    h.service.send_board_moves().unwrap();
    assert_eq!(h.label_writes(), [(1, true)]);
    assert!(h.pending().is_empty());
}

/// 看板への書き込みを止め、「採用」ラベルだけを書く設定（#775）。
fn labels_only(works: Vec<WorkSummary>) -> Harness {
    let h = build(works, false);
    h.service.set_adopted_label_write(true);
    h
}

/// 看板を止めても、採用のラベルは付き外しする。看板には1回も書かず、列は残して、戻したときに送る。
#[test]
fn the_label_is_written_while_the_board_is_stopped() {
    let mut h = labels_only(vec![issue_work(1, &[])]);
    h.service.poll_works().unwrap();
    // 看板を読めなくても、看板に項目がなくても書ける。
    h.board.state.lock().unwrap().fail_fetch = Some(SourceError::Failed("看板がない".into()));
    h.move_track(Column::Todo, "adopt");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true)]);
    assert!(h.written().is_empty());
    assert_eq!(h.pending(), [(1, 0)]);
    assert_eq!(h.source().held_writes, Some(1));
    // 同じ待ちを、次の回にまた書かない（人が外したラベルを付け直さない）。
    h.board.state.lock().unwrap().labels.clear();
    h.sync();
    assert_eq!(h.label_writes(), [(1, true)]);
    // 書くものがない間は、利用枠も調べない（送る回ごとに `gh` を呼び続けない）。
    h.board.state.lock().unwrap().fail_fetch = None;
    h.sync();
    h.board.state.lock().unwrap().fail_quota = Some(SourceError::Failed("利用枠".into()));
    h.service.send_board_moves().unwrap();
    assert_eq!(h.source().message, None);
    h.board.state.lock().unwrap().fail_quota = None;
    h.board.state.lock().unwrap().fail_fetch = Some(SourceError::Failed("看板がない".into()));
    h.board
        .state
        .lock()
        .unwrap()
        .labels
        .push((item(1), "採用".into()));

    h.move_track(Column::Idea, "back");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true), (1, false)]);
    h.move_track(Column::Todo, "again");
    h.move_track(Column::InProgress, "start");
    h.sync();
    assert_eq!(h.label_writes(), [(1, true), (1, false), (1, true)]);
    assert!(h.written().is_empty());

    // 看板への書き込みを戻すと、残していた列をすぐ送る。
    h.board.state.lock().unwrap().fail_fetch = None;
    h.service.github_projects_write = true;
    h.service.send_board_moves().unwrap();
    assert_eq!(h.written(), [(1, Column::InProgress)]);
    assert_eq!(h.label_writes().len(), 3);
    assert!(h.pending().is_empty());
}

/// `github_projects_write` だけを `false` にした設定（試しの Deck）では、GitHub に何も書かない。
#[test]
fn nothing_is_written_when_only_the_board_setting_is_off() {
    let h = build(vec![issue_work(1, &[])], false);
    h.service.poll_works().unwrap();
    h.move_track(Column::Todo, "adopt");
    h.sync();
    h.sync();
    assert!(h.label_writes().is_empty());
    assert!(h.written().is_empty());
    assert_eq!(h.pending(), [(1, 0)]);
}

/// ラベルだけを `false` にすると、列は写し、ラベルには触らない。
#[test]
fn the_label_can_be_stopped_alone() {
    let h = harness_with(vec![issue_work(1, &[])]);
    h.service.set_adopted_label_write(false);
    h.service.poll_works().unwrap();
    h.move_track(Column::Todo, "adopt");
    h.sync();
    assert_eq!(h.written(), [(1, Column::Todo)]);
    assert!(h.label_writes().is_empty());
    assert!(h.pending().is_empty());
}

/// 看板を止めている間にラベルを書けなければ、失敗を見せて再試行する。諦めても1日おいて送り直し、
/// 看板の Status が Done のまま残っていても捨てない。つなぐ Track がなくなれば捨てる。
#[test]
fn a_failed_label_is_retried_while_the_board_is_stopped() {
    for archived in [false, true] {
        let h = labels_only(vec![issue_work(1, &[])]);
        h.service.poll_works().unwrap();
        h.move_on_github(1, Column::Done, T0);
        h.move_track(Column::Todo, "adopt");
        give_up(&h);
        let message = h.source().message.unwrap();
        assert!(message.contains("採用のラベルを書けない"), "{message}");
        assert!(message.contains("再試行をやめた"), "{message}");
        let last = T0 + i64::from(OUTBOX_MAX_ATTEMPTS) * 3_600;
        h.set_time(last + 86_399);
        h.sync();
        assert!(h.label_writes().is_empty());
        assert_eq!(h.pending(), [(1, OUTBOX_MAX_ATTEMPTS)]);

        if archived {
            let mut track = h.track();
            track.archived_at = Some(at(last));
            let mut inner = lock(&h.service.inner);
            h.service
                .record(&mut inner, at(last), DeckEvent::TrackUpdated(track))
                .unwrap();
        }
        h.set_time(last + 86_400);
        h.service.send_board_moves().unwrap();
        if archived {
            assert!(h.label_writes().is_empty());
            assert!(h.pending().is_empty());
        } else {
            assert_eq!(h.label_writes(), [(1, true)]);
            assert_eq!(h.pending(), [(1, 0)]);
        }
        assert_eq!(h.source().message, None);
        assert!(h.written().is_empty());
    }
}

/// 入口を通った dot の書き込みが `runtime` を待つ間に停止したら、待ったあとで何も記録しない（#773）。
#[test]
fn a_dot_write_that_waited_through_a_pause_records_nothing() {
    let h = harness();
    let dot = CoordinatorId(crate::coordinator::GLOBAL_COORDINATOR.into());
    h.add_track(&[1]);
    let tracks = || lock(&h.service.inner).store.state().unwrap().tracks;
    let before = tracks();
    let held = lock(&h.service.runtime);
    std::thread::scope(|scope| {
        let (service, id) = (&h.service, before[0].id.clone());
        let write = scope.spawn(move || {
            let to = serde_json::json!({ "track": id, "column": "done", "reason": "済んだ" });
            service.dot_write(&dot, "move_track", &to)
        });
        // 書き込みが入口の確かめを過ぎて、ロックを待つまで置く。先に停止しても、断られることは同じ。
        std::thread::sleep(std::time::Duration::from_millis(100));
        service.bot_test_pause_now();
        drop(held);
        let refused = write.join().unwrap().unwrap_err();
        assert!(refused.message.contains("停止中"), "{refused:?}");
    });
    assert_eq!(tracks(), before);
    assert!(h.pending().is_empty(), "看板への書き込みも積まない");
}

/// `runtime` を待つ間に停止した書き込みは、頼みの中身を調べる前に断る。調べる途中で予算やアカウントの
/// 判断待ちを開くことがあるため（#773）。
#[test]
fn a_dot_write_that_waited_through_a_pause_is_refused_before_it_is_read() {
    let h = harness();
    let dot = CoordinatorId(crate::coordinator::GLOBAL_COORDINATOR.into());
    let held = lock(&h.service.runtime);
    std::thread::scope(|scope| {
        let service = &h.service;
        let write = scope.spawn(move || {
            let to =
                serde_json::json!({ "track": "ない Track", "column": "done", "reason": "済んだ" });
            service.dot_write(&dot, "move_track", &to)
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        service.bot_test_pause_now();
        drop(held);
        let refused = write.join().unwrap().unwrap_err();
        assert!(refused.message.contains("停止中"), "{refused:?}");
    });
}
