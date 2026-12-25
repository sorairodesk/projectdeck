//! #773：Service の再起動をまたぐ停止の確認（起動の記録、前の Service の実行の判定、保留の解除）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32};

use deck_agent::{
    ExecMode, FakeSupervisor, OutsideNote, ProcessState, Registration, ServiceProcess, StartedBy,
    StopPort, Supervision, TreeState, scope_digest,
};
use deck_service::{HostObserver, RunSetup};
use deck_store::{BotControlCommit, BotControlStore, BotTable, boot_id};

use crate::common::*;

/// 停止の表を足した版（移行 V45）。
const BOT_TABLES: u32 = 45;

/// 起動ごとに作る偽のホスト。前の Service のプロセスと cgroup の見え方を、試験の途中で変えられる。
pub(crate) struct Host {
    name: &'static str,
    namespace: &'static str,
    boot: &'static str,
    mode: ExecMode,
    unit: &'static str,
    pid: u32,
    seen: Mutex<(ProcessState, HashMap<String, TreeState>)>,
}

impl HostObserver for Host {
    fn host_id(&self) -> String {
        self.name.into()
    }
    fn current_boot_id(&self) -> Result<String, String> {
        match self.boot {
            "" => Err("読めない".into()),
            boot => Ok(boot.into()),
        }
    }
    fn boot_id_required(&self) -> bool {
        true
    }
    fn execution_bound_to_host(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn execution_not_continued(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn run_setup(&self) -> RunSetup {
        RunSetup {
            mode: Some(self.mode),
            reason: (self.mode != ExecMode::Ready).then(|| "試験の理由".into()),
            unit_cgroup: Some(self.unit.into()),
            exec_root: (self.mode == ExecMode::Ready).then(|| root(self.unit, self.pid)),
            process: Some(ServiceProcess {
                pid: self.pid,
                start_time: 1,
                cgroup_namespace: self.namespace.into(),
                pid_namespace: "pid:[1]".into(),
            }),
        }
    }
    fn process_state(&self, _: u32, _: u64) -> ProcessState {
        self.seen.lock().unwrap().0
    }
    fn tree_state(&self, path: &str) -> TreeState {
        let seen = self.seen.lock().unwrap();
        *seen.1.get(path).unwrap_or(&TreeState::Unreadable)
    }
}

impl Host {
    pub(crate) fn show(&self, process: ProcessState, path: &str, tree: TreeState) {
        let mut seen = self.seen.lock().unwrap();
        seen.0 = process;
        seen.1.insert(path.into(), tree);
    }
}

pub(crate) fn root(unit: &str, pid: u32) -> String {
    format!("{unit}/deck-exec-{pid}")
}

/// ホストの起動 `boot` の、ユニット `unit` の Service。初めは、前の Service のことは何も読めない。
pub(crate) fn host(boot: &'static str, mode: ExecMode, unit: &'static str, pid: u32) -> Arc<Host> {
    host_as("host-1", "cgroup:[1]", boot, mode, unit, pid)
}

/// ホストの名前と cgroup の名前空間も選ぶ [`host`]。
pub(crate) fn host_as(
    name: &'static str,
    namespace: &'static str,
    boot: &'static str,
    mode: ExecMode,
    unit: &'static str,
    pid: u32,
) -> Arc<Host> {
    Arc::new(Host {
        name,
        namespace,
        boot,
        mode,
        unit,
        pid,
        seen: Mutex::new((ProcessState::Unreadable, HashMap::new())),
    })
}

struct Place(tempfile::TempDir);

impl Place {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(StoreLocation {
            database: self.0.path().join("deck.sqlite3"),
            backup_dir: self.0.path().join("backups"),
        })
        .unwrap()
    }

    /// Service を起こす。停止ポートも、本物と同じ順でつなぐ。
    fn start(&self, host: &Arc<Host>) -> (Harness, StopPort) {
        let h = harness_on_host(self.store(), host.clone());
        let port = StopPort::new(0);
        h.service.set_bot_stop_port(port.clone());
        (h, port)
    }

    fn record(&self, boot: u64) -> serde_json::Value {
        let body = self.store().bot_doc(BotTable::ServiceBoots, &boot_id(boot));
        serde_json::from_str(&body.unwrap().unwrap()).unwrap()
    }

    fn audits(&self, event: &str) -> Vec<serde_json::Value> {
        let all = self.store().bot_audit(1000).unwrap();
        all.iter()
            .rev()
            .map(|body| serde_json::from_str::<serde_json::Value>(body).unwrap())
            .filter(|audit| audit["event"] == event)
            .map(|audit| audit["detail"].clone())
            .collect()
    }
}

pub(crate) fn run_of(
    id: &str,
    started_by: StartedBy,
    supervisor: Arc<FakeSupervisor>,
) -> Registration {
    Registration {
        execution_id: id.into(),
        role: "work".into(),
        started_by,
        bot_work: false,
        scope_digest: scope_digest(&["/work", id]),
        supervision: Supervision::ExecutionUnit,
        supervisor,
    }
}

/// 確かめ終えていない項目の（コード、対象）。
fn left(h: &Harness) -> Vec<(String, String)> {
    h.service.bot_drive().unwrap();
    let status = h.service.bot_status().unwrap();
    assert_eq!(
        status.phase == BotPhase::Paused,
        status.unresolved.is_empty(),
        "{status:?}"
    );
    status
        .unresolved
        .into_iter()
        .map(|u| (u.code, u.target))
        .collect()
}

fn alive(boot: u64) -> (String, String) {
    (
        "bot_pause_prior_boot_alive".into(),
        format!("service-boot:{boot}"),
    )
}

fn unverified(boot: u64) -> (String, String) {
    (
        "bot_pause_prior_boot_unverified".into(),
        format!("service-boot:{boot}"),
    )
}

/// 前の Service が実行を起こしていれば（手動だけでも）、その Service と実行の親が空だと確かめるまで停止済みに
/// ならない。項目と「確かめた」の印は一緒に変わり、次からは見ない。
#[tokio::test]
async fn runs_of_an_earlier_boot_hold_the_pause_until_they_are_seen_to_be_gone() {
    let place = Place::new();
    {
        let (_h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        assert_eq!(place.record(1)["exec_started"], false);
        port.register(run_of("hand", StartedBy::Manual, FakeSupervisor::alive()))
            .unwrap();
        assert_eq!(place.record(1)["exec_started"], true);
    }
    // 版が変わってユニットが違っても、実行の親だけを見る。
    let now = host("b1", ExecMode::Ready, "/b.service", 20);
    let (h, _port) = place.start(&now);
    pause_bot(&h);
    let tree = root("/a.service", 10);
    for (process, state) in [
        // 前の Service が生きていれば、空に見えても残っていると判定する。
        (ProcessState::Alive, TreeState::Empty),
        (ProcessState::Unreadable, TreeState::Empty),
        (ProcessState::Ended, TreeState::Populated),
        (ProcessState::Ended, TreeState::Unreadable),
    ] {
        now.show(process, &tree, state);
        assert_eq!(left(&h), [alive(1)], "{process:?} {state:?}");
        assert_eq!(place.record(1)["exec_cleared"], false);
    }
    assert_eq!(place.audits("prior_boot_ended").len(), 0);

    now.show(ProcessState::Ended, &tree, TreeState::Gone);
    assert_eq!(left(&h), []);
    assert_eq!(place.record(1)["exec_cleared"], true);
    let ended = place.audits("prior_boot_ended");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["service_boot"], 1);
    assert_eq!(ended[0]["evidence"], "observed");
    assert_eq!(place.audits("paused")[0]["prior_boots"]["ended"], 1);
    let shown = h.service.bot_status().unwrap().prior_boots.unwrap();
    assert_eq!((shown.ended, shown.unknown), (1, 0));
    assert!(shown.detail.contains("過去の起動まで確かめた"));

    // 一度確かめた起動は、あとから何が見えても数えない。
    now.show(ProcessState::Alive, &tree, TreeState::Populated);
    resume_bot(&h);
    pause_bot(&h);
    assert_eq!(left(&h), []);
}

/// 実行を1つも起こしていない起動は、何も読めなくても項目にならない。
#[tokio::test]
async fn an_earlier_boot_that_started_nothing_makes_no_item() {
    let place = Place::new();
    drop(place.start(&host("b1", ExecMode::Off, "/a.service", 10)));
    let (h, _port) = place.start(&host("b1", ExecMode::Off, "/a.service", 20));
    pause_bot(&h);
    assert_eq!(left(&h), []);
    assert_eq!(
        place.audits("prior_boot_ended")[0]["evidence"],
        "never_started"
    );
}

/// 実行ごとの cgroup を使わない起動は、違うユニットからなら観測でき、同じユニットの再起動では確かめられない。
/// 確かめられないまま所有者が停止を取り消し、ホストが再起動すれば、保留を解除できる。
#[tokio::test]
async fn an_unsupported_boot_is_unverified_from_the_same_unit() {
    for (unit, state, expected) in [
        ("/b.service", TreeState::Empty, vec![]),
        ("/b.service", TreeState::Populated, vec![alive(1)]),
        ("/b.service", TreeState::Unreadable, vec![alive(1)]),
        ("/a.service", TreeState::Empty, vec![unverified(1)]),
    ] {
        let place = Place::new();
        {
            let (_h, port) = place.start(&host("b1", ExecMode::Off, "/a.service", 10));
            port.register(run_of("w", StartedBy::Bot, FakeSupervisor::exited()))
                .unwrap();
        }
        let now = host("b1", ExecMode::Off, unit, 20);
        now.show(ProcessState::Ended, "/a.service", state);
        let (h, _port) = place.start(&now);
        pause_bot(&h);
        assert_eq!(left(&h), expected, "{unit} {state:?}");
        if unit != "/a.service" {
            continue;
        }
        cancel_bot_pause(&h);
        let refused = resolve_bot_holds(&h).unwrap_err();
        assert!(refused.message.contains("bot_pause_manual_hold_required"));
        assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
        drop(h);
        let (h, _port) = place.start(&host("b2", ExecMode::Off, "/a.service", 10));
        // 終わったと分かっても、自動では解除しない。
        assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
        resolve_bot_holds(&h).unwrap();
        assert!(h.service.bot_status().unwrap().exclusions.is_empty());
        assert_eq!(
            place.audits("prior_boot_ended")[0]["evidence"],
            "host_rebooted"
        );
    }
}

/// 実行を起こすことを保存できなければ、どの実行も通さない。自分より新しい起動の記録があるときも同じ。
#[tokio::test]
async fn nothing_runs_unless_the_boot_record_says_so_first() {
    let place = Place::new();
    let (_h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    let newer = place
        .store()
        .bot_boot_open(at(T0), &|boot| format!("{{\"boot_generation\":{boot}}}"));
    assert_eq!(newer.unwrap(), 2);
    let digest = scope_digest(&["/work", "w"]);
    for by in [StartedBy::Manual, StartedBy::Bot] {
        assert!(port.reserve("w", &digest, by).is_err());
        assert!(
            port.register(run_of("w", by, FakeSupervisor::alive()))
                .is_err()
        );
    }
    assert!(port.known().is_empty());
    assert_eq!(place.record(1)["exec_started"], false);
}

/// 停止の途中で再起動すると、前の Service の実行の項目が残る。その番号から今の1つ前までの起動が全部終わったときだけ
/// 解消し、今の Service に同じ実行の登録があれば解消しない。
#[tokio::test]
async fn items_of_an_earlier_boot_are_resolved_only_when_every_boot_since_has_ended() {
    let place = Place::new();
    let run = || {
        (
            "bot_pause_stop_evidence_timeout".to_string(),
            "w".to_string(),
        )
    };
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        port.register(run_of("w", StartedBy::Bot, FakeSupervisor::alive()))
            .unwrap();
        pause_bot(&h);
        assert_eq!(left(&h), [run()]);
    }
    let now = host("b1", ExecMode::Ready, "/b.service", 20);
    let (first, second) = (root("/a.service", 10), root("/b.service", 20));
    {
        let (h, port) = place.start(&now);
        assert_eq!(left(&h), [run(), alive(1)]);
        // 停止中でも、利用者の作業は起きる。
        port.set_fence(deck_agent::Fence::Open);
        port.register(run_of("other", StartedBy::Manual, FakeSupervisor::alive()))
            .unwrap();
        assert_eq!(left(&h), [run(), alive(1)]);
    }
    let last = host("b1", ExecMode::Ready, "/c.service", 30);
    last.show(ProcessState::Ended, &first, TreeState::Gone);
    last.show(ProcessState::Ended, &second, TreeState::Populated);
    let (h, port) = place.start(&last);
    // 元の起動が終わっていても、間の起動が残っていれば解消しない。
    assert_eq!(left(&h), [run(), alive(2)]);
    port.set_fence(deck_agent::Fence::Open);
    let again = FakeSupervisor::alive();
    port.register(run_of("w", StartedBy::Bot, again.clone()))
        .unwrap();
    last.show(ProcessState::Ended, &second, TreeState::Empty);
    assert_eq!(left(&h), [run()], "今の Service に同じ実行がある");
    again.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    assert_eq!(left(&h), []);
}

/// 今の Service に登録がなければ、前の起動が全部終わったところで、残った項目も解消する。
#[tokio::test]
async fn a_restart_in_the_middle_of_a_pause_can_still_finish_it() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        port.register(run_of("w", StartedBy::Bot, FakeSupervisor::alive()))
            .unwrap();
        pause_bot(&h);
        assert_eq!(left(&h).len(), 1);
    }
    let now = host("b1", ExecMode::Ready, "/a.service", 20);
    let (h, _port) = place.start(&now);
    assert_eq!(left(&h).len(), 2);
    now.show(
        ProcessState::Ended,
        &root("/a.service", 10),
        TreeState::Empty,
    );
    assert_eq!(left(&h), []);
}

/// この版より前の記録と、別のホストの記録は、項目にせず、確かめていない件数を見せる。
#[tokio::test]
async fn a_boot_of_unknown_origin_is_counted_and_never_called_checked() {
    let place = Place::new();
    place
        .store()
        .bot_boot_open(at(T0), &|boot| {
            format!(
                r#"{{"boot_generation":{boot},"host_id":"unwired","boot_id":null,"started_at":1}}"#
            )
        })
        .unwrap();
    let (h, _port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    pause_bot(&h);
    assert_eq!(left(&h), []);
    let shown = h.service.bot_status().unwrap().prior_boots.unwrap();
    assert_eq!((shown.ended, shown.unknown), (0, 1));
    assert!(shown.detail.contains("過去の起動 1 件は確かめていない"));
    let paused = place.audits("paused");
    assert_eq!(paused[0]["prior_boots"]["unknown"][0], 1);
    assert!(place.record(1).get("exec_cleared").is_none());
}

/// 今の Service の実行からできた保留は、その実行の停止の証拠がそろえば、所有者が解除できる。
#[tokio::test]
async fn a_hold_is_released_by_the_owner_once_the_run_has_ended() {
    let place = Place::new();
    let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    let run = FakeSupervisor::alive();
    port.register(run_of("w", StartedBy::Bot, run.clone()))
        .unwrap();
    pause_bot(&h);
    cancel_bot_pause(&h);
    assert!(resolve_bot_holds(&h).is_err());
    run.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    h.service.bot_drive().unwrap();
    assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
    resolve_bot_holds(&h).unwrap();
    assert!(h.service.bot_status().unwrap().exclusions.is_empty());
    let released = &place.audits("local_hold_released")[0];
    assert_eq!(released["observed"]["stop_evidence"], true);
}

/// 実行ごとの cgroup を使えない理由を、停止の説明に出す。
#[tokio::test]
async fn the_reason_for_having_no_execution_unit_is_shown() {
    for (mode, expected) in [
        (ExecMode::Off, "（off: 試験の理由）"),
        (ExecMode::Broken, "（broken: 試験の理由）"),
    ] {
        let place = Place::new();
        let (h, port) = place.start(&host("b1", mode, "/a.service", 10));
        port.register(Registration {
            supervision: Supervision::ProcessWide,
            ..run_of("w", StartedBy::Bot, FakeSupervisor::exited())
        })
        .unwrap();
        pause_bot(&h);
        h.service.bot_drive().unwrap();
        let left = h.service.bot_status().unwrap().unresolved;
        assert_eq!(left[0].code, "bot_pause_supervision_unsupported");
        assert!(left[0].detail.contains(expected), "{}", left[0].detail);
    }
}

/// ホストの起動の番号を読めなければ、次の起動が判定できないので起動しない。
#[tokio::test]
#[should_panic(expected = "boot_id")]
async fn a_service_that_cannot_read_the_boot_id_does_not_start() {
    let place = Place::new();
    place.start(&host("", ExecMode::Off, "/a.service", 10));
}

impl Place {
    /// 保存先を読める最も古い版。決まりを渡していない保存先は、読むだけで変えない。
    fn min_reader(&self) -> u32 {
        self.store().refresh_min_reader(at(T0)).unwrap()
    }
}

/// 停止中と、取り消しのあとの保護が残る間は、停止の表を知らない版に保存先を開かせない。なくなれば、状態の書き込みと
/// 同時に開けるようになる。
#[tokio::test]
async fn versions_without_the_tables_cannot_open_the_store_while_paused_or_held() {
    let place = Place::new();
    let setup = host("b1", ExecMode::Ready, "/a.service", 10);
    let (h, port) = place.start(&setup);
    let open = place.min_reader();
    assert!(open < BOT_TABLES, "{open}");
    let run = FakeSupervisor::alive();
    port.register(run_of("w", StartedBy::Bot, run.clone()))
        .unwrap();
    pause_bot(&h);
    assert_eq!(place.min_reader(), BOT_TABLES, "停止の途中");
    cancel_bot_pause(&h);
    assert_eq!(place.min_reader(), BOT_TABLES, "保護が残っている");
    run.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    resolve_bot_holds(&h).unwrap();
    assert_eq!(place.min_reader(), open);
    pause_bot(&h);
    assert_eq!(left(&h), []);
    assert_eq!(place.min_reader(), BOT_TABLES, "停止済み");
    resume_bot(&h);
    assert_eq!(place.min_reader(), open);
}

/// やめた採用の8日は、何も書き込みがなくても、1時間ごとと起動時の計算し直しで切れる。
#[tokio::test]
async fn an_abandoned_adoption_stops_counting_after_eight_days_without_a_write() {
    let row = |now: Timestamp| {
        let row = serde_json::json!({
            "id": "a", "repo": "o/r", "pr": 1, "head": "h", "title": "t", "ideas": "i",
            "shown": "s", "state": "done", "end": "abandoned", "answered_at": now,
            "created_at": now, "updated_at": now,
        });
        BotControlCommit {
            at: now,
            expected_revision: 0,
            control: None,
            audit: vec![],
            docs: vec![(BotTable::TestIdeas, "a".into(), row.to_string())],
            remove: vec![],
            boots: vec![],
        }
    };
    const EIGHT_DAYS: i64 = 8 * 24 * 60 * 60;
    let setup = host("b1", ExecMode::Ready, "/a.service", 10);
    let place = Place::new();
    let (h, _port) = place.start(&setup);
    let open = place.min_reader();
    place.store().bot_control_commit(&row(at(T0))).unwrap();
    h.service.bot_hourly().unwrap();
    assert_eq!(place.min_reader(), BOT_TABLES);
    h.clock.0.fetch_add(EIGHT_DAYS - 1, Ordering::SeqCst);
    h.service.bot_hourly().unwrap();
    assert_eq!(place.min_reader(), BOT_TABLES);
    h.clock.0.fetch_add(1, Ordering::SeqCst);
    h.service.bot_hourly().unwrap();
    assert_eq!(place.min_reader(), open);
    // 起動時も同じ。
    let old = at(T0 - EIGHT_DAYS);
    for (answered, expected) in [(at(T0), BOT_TABLES), (old, open)] {
        place.store().bot_control_commit(&row(answered)).unwrap();
        drop(place.start(&setup));
        assert_eq!(place.min_reader(), expected);
    }
}

/// 別の端末の実行の監督者。本物と同じく、手元の ssh が終わっても `Alive` を返し続ける。
struct Far(AtomicBool);

impl deck_agent::Supervisor for Far {
    fn interrupt(&self) -> Result<(), String> {
        Ok(())
    }
    fn terminate_and_reap(&self) -> Result<(), String> {
        self.0.store(true, Ordering::SeqCst);
        Err("子孫まで止められたかを確かめられない".into())
    }
    fn observe(&self) -> deck_agent::Observation {
        deck_agent::Observation::Alive
    }
    fn outside(&self) -> Option<bool> {
        Some(self.0.load(Ordering::SeqCst))
    }
}

/// 別の端末（ssh）で動かす実行を、本物の起動役と同じ順で残す。
fn run_ssh(port: &StopPort, id: &str, by: StartedBy, ended: bool) -> Arc<Far> {
    let bot = by == StartedBy::Bot;
    let digest = scope_digest(&["/work", id]);
    let reserved = port.reserve(id, &digest, by).unwrap();
    port.record_outside(
        id,
        reserved.execution_generation(),
        OutsideNote::Runs { bot },
    )
    .unwrap();
    let ssh = Arc::new(Far(AtomicBool::new(ended)));
    reserved
        .activate(Registration {
            supervision: Supervision::ProcessWide,
            supervisor: ssh.clone(),
            ..run_of(id, by, FakeSupervisor::alive())
        })
        .unwrap();
    ssh
}

/// 手元の ssh がもう終わった、別の端末の実行。
pub(crate) fn run_outside(port: &StopPort, id: &str, by: StartedBy) {
    run_ssh(port, id, by, true);
}

/// 今の起動で動かした、別の端末の実行の項目。
fn far() -> (String, String) {
    ("bot_pause_supervision_unsupported".into(), "far".into())
}

/// 別の端末の bot の実行が接続先で終わったかは、再起動のあとに手元の cgroup が空でも、ホストが再起動しても分からない。
/// 停止済みにせず、停止を取り消したあとに所有者が確かめたときだけ外す。利用者が動かしたものは妨げない。
#[tokio::test]
async fn a_remote_run_of_an_earlier_boot_is_cleared_only_by_the_owner() {
    for (boot, by, held) in [
        ("b1", StartedBy::Bot, true),
        ("b2", StartedBy::Bot, true),
        ("b1", StartedBy::Manual, false),
    ] {
        let place = Place::new();
        {
            let (_h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
            run_outside(&port, "far", by);
        }
        let now = host(boot, ExecMode::Ready, "/a.service", 20);
        let tree = root("/a.service", 10);
        now.show(ProcessState::Ended, &tree, TreeState::Gone);
        let (h, _port) = place.start(&now);
        pause_bot(&h);
        if !held {
            assert_eq!(left(&h), []);
            continue;
        }
        assert_eq!(left(&h), [unverified(1)], "{boot}");
        let shown = h.service.bot_status().unwrap();
        assert!(shown.unresolved[0].detail.contains("別の端末"));
        assert_eq!(shown.prior_boots.unwrap().ended, 0);
        cancel_bot_pause(&h);
        h.service.bot_hourly().unwrap();
        assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
        resolve_bot_holds(&h).unwrap();
        assert!(h.service.bot_status().unwrap().exclusions.is_empty());
        let released = &place.audits("local_hold_released")[0]["observed"];
        assert_eq!(released["owner_confirmed_outside"][0], "far");
        assert!(released.get("stop_evidence").is_none());
        // 一度確かめたものは、次の停止で聞かない。
        pause_bot(&h);
        assert_eq!(left(&h), []);
    }
}

/// 停止の途中で再起動しても、別の端末の実行の項目は残る。同じ起動の手元の実行の項目は、今までどおり消える。
#[tokio::test]
async fn only_the_local_runs_are_resolved_by_a_restart_in_the_middle_of_a_pause() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        port.register(run_of("near", StartedBy::Bot, FakeSupervisor::alive()))
            .unwrap();
        pause_bot(&h);
        h.service.bot_drive().unwrap();
        let shown = h.service.bot_status().unwrap().unresolved;
        assert_eq!(shown.len(), 2);
        let far = shown.iter().find(|u| u.target == "far").unwrap();
        assert!(far.detail.contains("別の端末"), "{}", far.detail);
    }
    let now = host("b1", ExecMode::Ready, "/a.service", 20);
    let tree = root("/a.service", 10);
    now.show(ProcessState::Ended, &tree, TreeState::Gone);
    let (h, _port) = place.start(&now);
    assert_eq!(left(&h), [far(), unverified(1)]);
    cancel_bot_pause(&h);
    resolve_bot_holds(&h).unwrap();
    pause_bot(&h);
    assert_eq!(left(&h), []);
}

/// 同じ会話に、サービスの PC の実行と別の端末の実行があるとき、前者が終わったら、理由は「別の端末」に変わる
/// （#1186）。
#[tokio::test]
async fn the_reason_turns_to_the_other_machine_once_the_local_run_ends() {
    let place = Place::new();
    let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    let here = FakeSupervisor::alive();
    port.register(run_of("both", StartedBy::Bot, here.clone()))
        .unwrap();
    run_outside(&port, "both", StartedBy::Bot);
    pause_bot(&h);
    let reason = || {
        h.service.bot_drive().unwrap();
        let mut left = h.service.bot_status().unwrap().unresolved;
        assert_eq!(left.len(), 1, "{left:?}");
        let left = left.pop().unwrap();
        (left.code, left.detail)
    };
    let (code, detail) = reason();
    assert_eq!(code, "bot_pause_stop_evidence_timeout");
    assert!(!detail.contains("別の端末"), "{detail}");
    here.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    let (code, detail) = reason();
    assert_eq!(code, far().0);
    assert!(detail.contains("別の端末"), "{detail}");
}

/// 所有者の確認で外れた保護の監査。証明とは別の名前で残る。
fn confirmed(place: &Place) -> serde_json::Value {
    let released = place.audits("local_hold_released").pop().unwrap();
    let observed = &released["observed"];
    assert_eq!(observed["owner_confirmed_outside"][0], "far");
    assert!(observed.get("stop_evidence").is_none(), "{observed}");
    assert_eq!(released["evidence_ref"], "実行の終わりを見た");
    observed.clone()
}

/// 別の端末の実行で残った保護は、サービスを起動し直さなくても、所有者が接続先で確かめて解除できる。確かめた世代は、
/// 同じ起動の次の停止でも、起動し直したあとでも聞き直さない。
#[tokio::test]
async fn the_owner_clears_a_remote_run_without_restarting_the_service() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Off, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        pause_bot(&h);
        assert_eq!(left(&h), [far()]);
        cancel_bot_pause(&h);
        assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
        resolve_bot_holds(&h).unwrap();
        assert!(h.service.bot_status().unwrap().exclusions.is_empty());
        assert_eq!(confirmed(&place)["execution_generations"][0], 1);
        pause_bot(&h);
        assert_eq!(left(&h), []);
    }
    let (h, _port) = place.start(&host("b2", ExecMode::Off, "/a.service", 20));
    assert_eq!(left(&h), []);
    assert!(place.record(1).get("outside_runs").is_none());
}

/// 起動し直したあとに利用者が同じ会話を起こし直しても、それを終えれば、前の分と一緒に確かめて解除できる。
#[tokio::test]
async fn the_owner_clears_a_remote_run_after_the_conversation_was_started_again() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        pause_bot(&h);
        cancel_bot_pause(&h);
    }
    let now = host("b1", ExecMode::Ready, "/a.service", 20);
    now.show(
        ProcessState::Ended,
        &root("/a.service", 10),
        TreeState::Gone,
    );
    let (h, port) = place.start(&now);
    let ssh = run_ssh(&port, "far", StartedBy::Manual, false);
    assert!(resolve_bot_holds(&h).is_err());
    ssh.0.store(true, Ordering::SeqCst);
    resolve_bot_holds(&h).unwrap();
    assert!(h.service.bot_status().unwrap().exclusions.is_empty());
    confirmed(&place);
    pause_bot(&h);
    assert_eq!(left(&h), []);
    for boot in [1, 2] {
        assert!(place.record(boot).get("outside_runs").is_none());
    }
}

/// 起動し直したあとの、別の端末の実行。PC を再起動しても解けないので、そうは言わず、確かめる会話を全部出す。
#[tokio::test]
async fn the_remote_runs_of_an_earlier_boot_are_named_whatever_was_left_here() {
    let explain = |h: &Harness| {
        h.service.bot_drive().unwrap();
        let shown = h.service.bot_status().unwrap().unresolved;
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].outside, ["far", "far2"]);
        let text = shown[0].explain();
        assert!(text.contains("（会話 far、far2）"), "{text}");
        assert!(!text.contains("PC を再起動"), "{text}");
        assert!(text.contains("停止を取り消し"), "{text}");
        shown[0].item_id.clone().unwrap()
    };
    let release = |h: &Harness, item: &str| {
        cancel_bot_pause(h);
        let confirm = h.service.bot_status().unwrap().confirm_release(item);
        let lines = confirm.unwrap().parts[0].lines.join("\n");
        assert!(lines.contains("（会話 far、far2）"), "{lines}");
        resolve_bot_holds(h).unwrap();
        pause_bot(h);
        assert_eq!(left(h), []);
    };

    // 前の cgroup に残っていたものが、あとから消える。
    let place = Place::new();
    {
        let (_h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        run_outside(&port, "far2", StartedBy::Bot);
    }
    let now = host("b1", ExecMode::Ready, "/a.service", 20);
    let tree = root("/a.service", 10);
    now.show(ProcessState::Ended, &tree, TreeState::Populated);
    let (h, _port) = place.start(&now);
    pause_bot(&h);
    assert_eq!(left(&h), [alive(1)]);
    explain(&h);
    now.show(ProcessState::Ended, &tree, TreeState::Gone);
    let item = explain(&h);
    assert_eq!(left(&h), [unverified(1)]);
    release(&h, &item);

    // cgroup を使わない PC で、残りを区別できない。PC を再起動すると、別の端末の分だけになる。
    let place = Place::new();
    {
        let (_h, port) = place.start(&host("b1", ExecMode::Off, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        run_outside(&port, "far2", StartedBy::Bot);
    }
    {
        let now = host("b1", ExecMode::Off, "/a.service", 20);
        now.show(ProcessState::Ended, "/a.service", TreeState::Populated);
        let (h, _port) = place.start(&now);
        pause_bot(&h);
        explain(&h);
    }
    let (h, _port) = place.start(&host("b2", ExecMode::Off, "/a.service", 30));
    let item = explain(&h);
    release(&h, &item);
}

/// 手元の ssh がまだ動いている世代があれば、所有者の確認でも解除しない。
#[tokio::test]
async fn a_remote_run_is_not_cleared_while_its_ssh_is_running() {
    let place = Place::new();
    let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    run_outside(&port, "far", StartedBy::Bot);
    let ssh = run_ssh(&port, "far", StartedBy::Bot, false);
    pause_bot(&h);
    assert_eq!(left(&h), [far()]);
    cancel_bot_pause(&h);
    // 別の端末の作業だと分かり、Deck が確かめるとは言わない。
    let hold = &h.service.bot_status().unwrap().unresolved[0];
    assert_eq!(hold.outside, ["far"]);
    assert!(hold.explain().contains("別の端末"), "{}", hold.explain());
    let refused = resolve_bot_holds(&h).unwrap_err();
    assert!(
        refused.message.contains("手元の ssh"),
        "{}",
        refused.message
    );
    assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
    assert!(place.audits("local_hold_released").is_empty());
    // 断られた確認は、終わっていた世代にも効かない。
    pause_bot(&h);
    assert_eq!(left(&h).len(), 2);
    cancel_bot_pause(&h);
    ssh.0.store(true, Ordering::SeqCst);
    resolve_bot_holds(&h).unwrap();
    pause_bot(&h);
    assert_eq!(left(&h), []);
}

/// 確認が効くのは、そのとき存在した世代だけ。あとから起こした世代は、同じ起動でも、起動し直したあとでも未確認になる。
#[tokio::test]
async fn a_remote_run_started_after_the_confirmation_is_unconfirmed_again() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        run_outside(&port, "far", StartedBy::Bot);
        pause_bot(&h);
        cancel_bot_pause(&h);
        resolve_bot_holds(&h).unwrap();
        run_outside(&port, "far", StartedBy::Bot);
        pause_bot(&h);
        assert_eq!(left(&h), [far()]);
        cancel_bot_pause(&h);
    }
    let now = host("b2", ExecMode::Ready, "/a.service", 20);
    let (h, _port) = place.start(&now);
    pause_bot(&h);
    assert!(left(&h).contains(&unverified(1)));
}

/// 同じ会話に、サービスの PC で動いたままの世代があれば、別の端末の世代を確かめても解除しない。
#[tokio::test]
async fn confirming_the_remote_side_never_covers_a_local_run() {
    let place = Place::new();
    let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    let near = FakeSupervisor::alive();
    port.register(run_of("far", StartedBy::Bot, near.clone()))
        .unwrap();
    run_outside(&port, "far", StartedBy::Bot);
    pause_bot(&h);
    let shown = left(&h);
    assert_eq!(shown[0].0, "bot_pause_stop_evidence_timeout");
    cancel_bot_pause(&h);
    assert!(resolve_bot_holds(&h).is_err());
    near.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    resolve_bot_holds(&h).unwrap();
    confirmed(&place);
}

/// PC の名前が変わって起動し直しても、別の端末の bot の実行の記録は見落とさない。
#[tokio::test]
async fn a_remote_run_survives_a_change_of_the_host_name() {
    for paused_before in [false, true] {
        let place = Place::new();
        {
            let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
            run_outside(&port, "far", StartedBy::Bot);
            if paused_before {
                pause_bot(&h);
                assert_eq!(left(&h), [far()]);
            }
        }
        rename_host(&place, 1);
        let (h, _port) = place.start(&host("b2", ExecMode::Ready, "/a.service", 20));
        if !paused_before {
            pause_bot(&h);
        }
        assert!(left(&h).contains(&unverified(1)), "{paused_before}");
        let shown = h.service.bot_status().unwrap();
        assert_eq!(shown.prior_boots.unwrap().unknown, 1);
        cancel_bot_pause(&h);
        resolve_bot_holds(&h).unwrap();
        assert!(h.service.bot_status().unwrap().exclusions.is_empty());
        pause_bot(&h);
        assert_eq!(left(&h), []);
    }
}

/// 手元の実行で残った保護は、同じ起動に別の端末の実行があっても、PC の名前が変われば所有者の確認では外せない。
#[tokio::test]
async fn a_local_hold_of_an_unknown_boot_is_not_cleared_through_a_remote_run() {
    let place = Place::new();
    {
        let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
        port.register(run_of("near", StartedBy::Bot, FakeSupervisor::alive()))
            .unwrap();
        pause_bot(&h);
        cancel_bot_pause(&h);
        run_outside(&port, "far", StartedBy::Bot);
    }
    rename_host(&place, 1);
    let (h, _port) = place.start(&host("b2", ExecMode::Ready, "/a.service", 20));
    assert!(resolve_bot_holds(&h).is_err());
    assert_eq!(h.service.bot_status().unwrap().exclusions.len(), 1);
}

/// 起動の記録を、名前の違う PC のものにする。
fn rename_host(place: &Place, boot: u64) {
    let seen = place
        .store()
        .bot_doc(BotTable::ServiceBoots, &boot_id(boot));
    let seen = seen.unwrap().unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&seen).unwrap();
    record["host_id"] = "host-0".into();
    let commit = BotControlCommit {
        at: at(T0),
        expected_revision: 0,
        control: None,
        audit: vec![],
        docs: vec![],
        remove: vec![],
        boots: vec![deck_store::BootRewrite {
            boot,
            seen,
            body: record.to_string(),
            newest_only: false,
        }],
    };
    place.store().bot_control_commit(&commit).unwrap();
}

fn remote_spec(cwd: &str) -> deck_agent::LaunchSpec {
    let mut spec = deck_agent::LaunchSpec::work(cwd);
    spec.remote = Some(deck_agent::RemoteHost {
        host: HostId("mac".into()),
        ssh: "user@mac".into(),
        keys: deck_agent::SshKeys::default(),
        program: "/opt/claude".into(),
    });
    spec
}

/// ssh を起こせなかった実行は、起動し直したあとの停止を妨げない。
#[tokio::test]
async fn a_remote_run_that_never_launched_leaves_nothing_behind() {
    use deck_agent::AgentRuntime as _;
    let place = Place::new();
    let setup = |pid| host("b1", ExecMode::Off, "/a.service", pid);
    {
        let (_h, port) = place.start(&setup(10));
        let mut launcher = deck_agent::ProcessCliLauncher::default();
        launcher.ssh_program = "/no/such/ssh".into();
        let mut runtime = deck_agent::ClaudeRuntime::new(launcher, HostId("h".into()))
            .with_stop_port(port.clone());
        let mut spec = remote_spec("/remote/work");
        spec.session_id = Some(SessionId("far".into()));
        assert!(runtime.start(spec.clone()).is_err());
        assert!(port.unproven().is_empty());
        assert!(place.record(1).get("outside_runs").is_none());
        // 同じ会話のほかの起動は残す。
        run_outside(&port, "far", StartedBy::Bot);
        assert!(runtime.start(spec).is_err());
        assert_eq!(place.record(1)["outside_runs"]["far"]["2"], true);
    }
}

/// 残りを終える頼みを数える監督者。
struct Leftover(AtomicU32);

impl deck_agent::Supervisor for Leftover {
    fn interrupt(&self) -> Result<(), String> {
        Ok(())
    }
    fn terminate_and_reap(&self) -> Result<(), String> {
        Ok(())
    }
    fn observe(&self) -> deck_agent::Observation {
        deck_agent::Observation::Alive
    }
    fn end_leftovers(&self, after: std::time::Duration) -> bool {
        assert_eq!(after.as_secs(), 60, "待機中のプロセスと同じ猶予");
        self.0.fetch_add(1, Ordering::SeqCst);
        true
    }
}

/// 直接の子が終わったあとに残った子孫は、停止の途中だけ、bot の実行のものだけを終える。
#[tokio::test]
async fn what_a_bot_run_left_behind_is_ended_only_while_pausing() {
    let place = Place::new();
    let (h, port) = place.start(&host("b1", ExecMode::Ready, "/a.service", 10));
    let [bot, hand] = [StartedBy::Bot, StartedBy::Manual].map(|by| {
        let left = Arc::new(Leftover(AtomicU32::new(0)));
        port.register(Registration {
            supervisor: left.clone(),
            ..run_of(&format!("{by:?}"), by, FakeSupervisor::alive())
        })
        .unwrap();
        left
    });
    let asked = |of: &Leftover| of.0.load(Ordering::SeqCst);
    h.service.tick_coordinators();
    assert_eq!(asked(&bot), 0, "動いている間は触らない");
    pause_bot(&h);
    h.service.tick_coordinators();
    assert_eq!((asked(&bot), asked(&hand)), (1, 0));
}
