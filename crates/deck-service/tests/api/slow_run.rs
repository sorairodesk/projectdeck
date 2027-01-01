//! 実行の経過時間と「遅い」（#1769）。版の履歴と記録の表を使うので、本物の保存を通して確かめる。

use std::path::Path;

use crate::common::*;

const SETTINGS: &str = "/v2/slow-run-settings";
const RUNS: &str = "/v2/slow-runs";

/// 本物の保存の上の Deck と、企画 `p` の Track 1つ。
struct Board {
    h: Harness,
    track: TrackId,
    /// 時計の、`T0` からの秒。
    now: i64,
}

impl Board {
    async fn new(dir: &Path) -> Self {
        let h = harness_in_data_dir(dir);
        // 本物の保存は空なので、偽の GitHub から企画を取り込む。
        h.service.poll_works().unwrap();
        let request = new_track("遅い実行", Vec::new(), "new");
        let track: Track = read(h.post("/v2/tracks", &request).await).await;
        Self {
            h,
            track: track.id,
            now: 0,
        }
    }

    /// 同じ保存先で起動し直して、時計を前の続きに合わせる。
    fn restart(self, dir: &Path) -> Self {
        let Board { h, track, now } = self;
        drop(h);
        let h = harness_in_data_dir(dir);
        h.advance(now);
        Self { h, track, now }
    }

    fn advance(&mut self, secs: i64) {
        self.now += secs;
        self.h.advance(secs);
    }

    /// 今の時刻で観測した作業セッション。
    fn work_session(&self, id: &str, state: SessionState) -> AgentSession {
        let mut session = session(id, state);
        session.role = Some(SessionRole::Work);
        session.observed = Some(SessionObservation {
            at: at(T0 + self.now),
            source: ObservationSource::AgentsCli,
        });
        session
    }

    /// Deck が持つ作業セッションの版を1つ足す。
    fn report(&self, id: &str, state: SessionState) {
        let mut session = self.work_session(id, state);
        session.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        self.h.emit(vec![DeckEvent::SessionUpdated(session)]);
    }

    /// 観測しているだけの作業セッションを、一覧の取得で届ける。一覧にも会話の記録にもないものは、看板に
    /// 出ない。
    fn list(&self, id: &str, state: SessionState) {
        let session = self.work_session(id, state);
        self.h.agents.0.lock().unwrap().sessions = vec![session];
        self.h.service.poll_agents().unwrap();
    }

    fn bind(&self, id: &str) {
        self.h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(self.track.clone()),
            session: SessionId(id.into()),
        })]);
    }

    /// カードの `running_since` と `slow_at`（`T0` からの秒）。
    async fn times(&self) -> (Option<i64>, Option<i64>) {
        let state = self.h.state().await;
        let card = state.tracks.iter().find(|c| c.track.id == self.track);
        let card = card.unwrap();
        let offset = |at: Option<Timestamp>| at.map(|at| at.unix_secs() - T0);
        (offset(card.running_since), offset(card.slow_at))
    }

    /// 定期の処理を1回回して、記録を返す。
    async fn runs(&self) -> Vec<SlowRun> {
        self.h.service.advance_track_progress().unwrap();
        let list: SlowRunList = read(self.h.get(RUNS).await).await;
        list.runs
    }

    async fn set(&self, threshold: Option<SlowRunThreshold>, k: &str) {
        let request = setting(threshold, k);
        let saved: SlowRunSetting = read(self.h.post(SETTINGS, &request).await).await;
        assert_eq!(saved.threshold, threshold);
    }

    async fn settings(&self) -> Vec<Option<SlowRunThreshold>> {
        let list: SlowRunSettingList = read(self.h.get(SETTINGS).await).await;
        assert_eq!(list.default_minutes, 30);
        list.settings.into_iter().map(|s| s.threshold).collect()
    }
}

fn setting(threshold: Option<SlowRunThreshold>, k: &str) -> SetSlowRunSettingRequest {
    SetSlowRunSettingRequest {
        project: ProjectId("p".into()),
        threshold,
        idempotency_key: key(k),
    }
}

#[tokio::test]
async fn the_card_counts_from_the_start_of_the_working_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::new(dir.path()).await;
    board.report("a", SessionState::Working);
    board.bind("a");
    assert_eq!(board.times().await, (Some(0), Some(1800)));

    // 作業中のままの版では、始まりは変わらない。
    board.advance(100);
    board.report("a", SessionState::Working);
    assert_eq!(board.times().await, (Some(0), Some(1800)));

    for (pause, resumed) in [
        (SessionState::WaitingPermission, 120),
        (SessionState::WaitingInput, 140),
        (SessionState::Interrupted, 160),
    ] {
        board.advance(10);
        board.report("a", pause);
        assert_eq!(board.times().await, (None, None));
        board.advance(10);
        board.report("a", SessionState::Working);
        assert_eq!(board.times().await, (Some(resumed), Some(resumed + 1800)));
    }

    // 後から始まったセッションがあっても、いちばん早い始まりを出す。
    board.advance(10);
    board.report("b", SessionState::Working);
    board.bind("b");
    assert_eq!(board.times().await.0, Some(160));

    // 観測が古くなったら出さない。
    board.advance(400);
    assert_eq!(board.times().await, (None, None));
}

#[tokio::test]
async fn a_slow_run_is_recorded_once_and_closed_when_it_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::new(dir.path()).await;
    board.set(Some(SlowRunThreshold::Minutes(1)), "one").await;
    board.report("a", SessionState::Working);
    board.bind("a");

    board.advance(59);
    assert!(board.runs().await.is_empty());
    board.advance(1);
    let recorded = SlowRun {
        track: board.track.clone(),
        session: SessionId("a".into()),
        running_since: at(T0),
        threshold_minutes: 1,
        noticed_at: at(T0 + 60),
        ended_at: None,
    };
    assert_eq!(board.runs().await, std::slice::from_ref(&recorded));

    // しきい値を変えても記録は変えず、同じ始まりの記録は増やさない。
    board.set(Some(SlowRunThreshold::Minutes(2)), "two").await;
    board.advance(120);
    board.report("a", SessionState::Working);
    assert_eq!(board.runs().await, std::slice::from_ref(&recorded));

    board.advance(10);
    board.report("a", SessionState::Idle);
    board.advance(30);
    let ended = SlowRun {
        ended_at: Some(at(T0 + 190)),
        ..recorded
    };
    assert_eq!(board.runs().await, std::slice::from_ref(&ended));

    // Track で絞る。
    let other: SlowRunList = read(board.h.get("/v2/slow-runs?track=none").await).await;
    assert!(other.runs.is_empty());
    let own = format!("{RUNS}?track={}", board.track.0);
    let own: SlowRunList = read(board.h.get(&own).await).await;
    assert_eq!(own.runs, [ended]);
}

#[tokio::test]
async fn the_threshold_can_be_turned_off_and_returned_to_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::new(dir.path()).await;
    board.report("a", SessionState::Working);
    board.bind("a");
    assert!(board.settings().await.is_empty());

    board.set(Some(SlowRunThreshold::Off), "off").await;
    assert_eq!(board.settings().await, [Some(SlowRunThreshold::Off)]);
    assert_eq!(board.times().await, (Some(0), None));
    board.advance(1800);
    board.report("a", SessionState::Working);
    assert!(board.runs().await.is_empty());

    board.set(None, "default").await;
    assert!(board.settings().await.is_empty());
    assert_eq!(board.times().await, (Some(0), Some(1800)));

    // 同じ鍵の再送は、あとの設定を戻さない。
    board.set(Some(SlowRunThreshold::Off), "off").await;
    assert!(board.settings().await.is_empty());

    let zero = setting(Some(SlowRunThreshold::Minutes(0)), "zero");
    error(board.h.post(SETTINGS, &zero).await, ApiErrorKind::Invalid).await;
    assert!(board.settings().await.is_empty());
}

#[tokio::test]
async fn a_restart_keeps_the_start_and_the_single_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::new(dir.path()).await;
    board.set(Some(SlowRunThreshold::Minutes(1)), "one").await;
    board.list("a", SessionState::Working);
    board.bind("a");
    board.advance(60);
    let recorded = board.runs().await;
    assert_eq!(recorded.len(), 1);

    // 観測しているだけのセッションは、起動し直しても作業中のまま。
    let mut board = board.restart(dir.path());
    board.advance(10);
    board.list("a", SessionState::Working);
    assert_eq!(board.times().await, (Some(0), Some(60)));
    assert_eq!(board.runs().await, recorded);
}

#[tokio::test]
async fn a_run_left_by_a_crashed_service_has_no_end_time() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::new(dir.path()).await;
    board.set(Some(SlowRunThreshold::Minutes(1)), "one").await;
    board.report("a", SessionState::Working);
    board.bind("a");
    board.advance(60);
    assert_eq!(board.runs().await.len(), 1);

    // 起動のときに「不明」にした時刻は、終わった時刻ではない。
    let mut board = board.restart(dir.path());
    board.advance(10);
    let runs = board.runs().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].ended_at, None);
}
