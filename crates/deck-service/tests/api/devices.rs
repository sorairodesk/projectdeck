use crate::common::*;

fn launched_spec(h: &Harness) -> LaunchSpec {
    match h.runtime.calls().pop() {
        Some(RuntimeCall::Start(spec)) => spec,
        other => panic!("起動していない: {other:?}"),
    }
}

/// 作業用のセッションをターンの途中にする。枠を使うのは動いている会話だけ（#807）。
pub fn working(h: &Harness, started: &AgentSession) {
    let mut busy = started.clone();
    busy.state = SessionState::Working;
    h.runtime.push(DeckEvent::SessionUpdated(busy));
    h.service.pump_runtime();
}

#[tokio::test]
async fn work_sessions_run_on_the_device_that_is_marked_available() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert_eq!(list.work_host, None);
    assert_eq!(
        list.devices
            .iter()
            .map(|d| (d.id.0.as_str(), d.runs_sessions, d.available))
            .collect::<Vec<_>>(),
        [("iphone", false, false), ("macbook", true, false)]
    );
    let on = SetDeviceAvailableRequest { available: true };
    let off = SetDeviceAvailableRequest { available: false };
    error(
        h.post("/v2/devices/nope/available", &on).await,
        ApiErrorKind::NotFound,
    )
    .await;

    // 印が立っていなければ、今までどおりサービスの PC で動く。携帯の印は起動先を変えない。
    let phone: Device = read(h.post("/v2/devices/iphone/available", &on).await).await;
    assert!(phone.available);
    assert_eq!(phone.changed_at, Some(at(T0)));
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    let started = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    working(&h, &started.session);
    let spec = launched_spec(&h);
    assert_eq!(spec.remote, None);
    assert_eq!(spec.cwd, PathBuf::from("/tmp/ws-work"));

    // Mac の印を立てると、新しい作業用のセッションは Mac で動く。会話用はサービスの PC のまま。
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert_eq!(list.work_host, Some(HostId("macbook".into())));
    work.idempotency_key = key("w2");
    let on_mac: SessionResponse = read(h.post("/v2/sessions", &work).await).await;
    let spec = launched_spec(&h);
    assert_eq!(
        spec.remote,
        Some(RemoteHost {
            host: HostId("macbook".into()),
            ssh: "user@macbook".into(),
            program: "/Users/user/.local/bin/claude".into(),
            keys: SshKeys::default(),
        })
    );
    assert_eq!(spec.cwd, PathBuf::from("/Users/user/wt"));
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(launched_spec(&h).remote, None);

    // Mac で動いたセッションの fork は Mac で動く。印を下ろすと断る（動いているものは止めない）。
    h.service.pump_runtime();
    let id = on_mac.session.id;
    assert_eq!(h.service.session(&id).unwrap().session.host.0, "macbook");
    h.fork(&id, "f1").await;
    assert_eq!(
        launched_spec(&h).remote.map(|remote| remote.host),
        Some(HostId("macbook".into()))
    );
    read::<Device>(h.post("/v2/devices/macbook/available", &off).await).await;
    let fork = ForkSessionRequest {
        prompt: None,
        idempotency_key: key("f2"),
    };
    error(
        h.post(&format!("/v2/sessions/{id}/fork"), &fork).await,
        ApiErrorKind::Conflict,
    )
    .await;
    work.idempotency_key = key("w3");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert_eq!(launched_spec(&h).remote, None);
}

#[tokio::test]
async fn project_hosts_choose_where_work_runs_and_where_its_folder_lives() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    let set = |work, data| SetProjectHostsRequest { work, data };
    error(
        h.post(
            "/v2/projects/nope/hosts",
            &set(Some(WorkHostChoice::Service), None),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post(
            "/v2/projects/p/hosts",
            &set(Some(WorkHostChoice::Device(HostId("nope".into()))), None),
        )
        .await,
        ApiErrorKind::NotFound,
    )
    .await;
    error(
        h.post(
            "/v2/projects/p/hosts",
            &set(None, Some(DataHostChoice::Device(HostId("iphone".into())))),
        )
        .await,
        ApiErrorKind::Conflict,
    )
    .await;

    // 企画で「サービスの PC」に決めると、Mac の印が立っていてもサービスの PC で動く。
    let hosts: ProjectHosts = read(
        h.post(
            "/v2/projects/p/hosts",
            &set(Some(WorkHostChoice::Service), None),
        )
        .await,
    )
    .await;
    assert_eq!(hosts.work, WorkHostChoice::Service);
    assert_eq!(hosts.data, DataHostChoice::Auto);
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    let spec = launched_spec(&h);
    assert_eq!(spec.remote, None);
    assert_eq!(spec.cwd, PathBuf::from("/tmp/ws-work"));

    // データを Mac に置くと、サービスの PC から Mac のフォルダは見えないので、Mac で動かす。
    let hosts: ProjectHosts = read(
        h.post(
            "/v2/projects/p/hosts",
            &set(None, Some(DataHostChoice::Device(HostId("macbook".into())))),
        )
        .await,
    )
    .await;
    assert_eq!(hosts.work, WorkHostChoice::Service, "省いた項目は変えない");
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert_eq!(list.project_hosts, vec![hosts]);
    assert_eq!(list.service_host, HostId("server".into()));
    work.idempotency_key = key("w2");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    let spec = launched_spec(&h);
    assert_eq!(
        spec.remote.map(|remote| remote.host),
        Some(HostId("macbook".into()))
    );
    assert_eq!(spec.cwd, PathBuf::from("/Users/user/wt"));

    // Mac の印を下ろすと、フォルダに届く PC がないので始めない。
    let off = SetDeviceAvailableRequest { available: false };
    read::<Device>(h.post("/v2/devices/macbook/available", &off).await).await;
    work.idempotency_key = key("w3");
    error(h.post("/v2/sessions", &work).await, ApiErrorKind::Conflict).await;

    // 既定に戻すと一覧から外れ、今までどおりになる。
    read::<ProjectHosts>(
        h.post(
            "/v2/projects/p/hosts",
            &set(Some(WorkHostChoice::Auto), Some(DataHostChoice::Auto)),
        )
        .await,
    )
    .await;
    let list: DeviceList = read(h.get("/v2/devices").await).await;
    assert!(list.project_hosts.is_empty());
    work.idempotency_key = key("w4");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert_eq!(launched_spec(&h).remote, None);
}

/// 稼働状況の試験用：決めたプロセスの一覧を返す。
struct FixedProbe(Vec<ProcRow>);

impl HostProbe for FixedProbe {
    fn sample(&mut self, _fresh_cpu: bool) -> HostSample {
        HostSample {
            cores: 8,
            cpu_used_permille: 500,
            memory_total_mib: 32_000,
            memory_used_mib: 12_000,
            processes: self.0.clone(),
            ..HostSample::default()
        }
    }
}

fn proc_row(pid: u32, parent: u32, name: &str, cpu_permille: u32) -> ProcRow {
    ProcRow {
        pid,
        parent: Some(parent),
        name: name.into(),
        cpu_permille,
        memory_bytes: 256 * 1024 * 1024,
        start_unix: 1_765_000_000,
    }
}

#[tokio::test]
async fn host_status_lists_deck_sessions_with_their_processes() {
    let h = harness();
    let started = h.start(SessionRole::Work, "host-status-1").await;
    let Ownership::Owned(owned) = &started.session.ownership else {
        panic!("Deck が持つセッションではない");
    };
    let pid = owned.pid;
    h.service
        .enable_host_monitor(
            HostMonitor::new(
                Box::new(FixedProbe(vec![
                    proc_row(42, 1, "deck-service", 10),
                    proc_row(pid, 42, "claude", 300),
                    proc_row(pid + 1, pid, "cargo", 2000),
                ])),
                Some(4),
            )
            .with_service_pid(42),
        )
        .unwrap();
    let status: HostStatus = read(h.get("/v2/host-status").await).await;
    assert_eq!(status.max_live_processes, Some(4));
    assert_eq!(status.live_processes, 1);
    let job = &status.jobs[0];
    assert_eq!(job.kind, HostJobKind::Session);
    assert_eq!(job.session.as_ref(), Some(&started.session.id));
    assert_eq!(job.project, Some(ProjectId("p".into())));
    assert_eq!((job.processes, job.cpu_permille), (2, 2300));
    assert_eq!(job.busiest_command.as_deref(), Some("cargo"));
    assert_eq!(status.jobs[1].kind, HostJobKind::Service);
    // Deck の CPU は (10 + 2300) / 8 コア。
    assert_eq!(status.cpu.deck_permille, 288);
}

#[tokio::test]
async fn host_status_carries_claude_usage_when_logs_folder_exists() {
    let h = harness();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("projects")).unwrap();
    h.service
        .enable_host_monitor(
            HostMonitor::new(
                Box::new(FixedProbe(vec![proc_row(42, 1, "deck-service", 10)])),
                None,
            )
            .with_service_pid(42)
            .with_claude_usage_roots(vec![dir.path().join("projects")]),
        )
        .unwrap();
    let status: HostStatus = read(h.get("/v2/host-status").await).await;
    let usage = status
        .claude_usage
        .expect("記録の置き場があれば利用枠を返す");
    assert!(usage.current.is_none());
    assert!(usage.finished.is_empty());
    assert_eq!(usage.largest_finished_tokens, None);
}

#[tokio::test]
async fn host_capacity_lists_each_host_with_its_work_sessions_and_project_pools() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    h.service
        .enable_host_monitor(
            HostMonitor::new(
                Box::new(FixedProbe(vec![proc_row(42, 1, "deck-service", 10)])),
                None,
            )
            .with_service_pid(42),
        )
        .unwrap();
    let started = h.start(SessionRole::Work, "capacity-1").await;
    working(&h, &started.session);
    read::<ProjectHosts>(
        h.post(
            "/v2/projects/p/hosts",
            &SetProjectHostsRequest {
                work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
                data: Some(DataHostChoice::Service),
            },
        )
        .await,
    )
    .await;

    let list: HostCapacityList = read(h.get("/v2/host-capacity").await).await;
    let ids: Vec<&str> = list.hosts.iter().map(|host| host.host.0.as_str()).collect();
    // 印だけの携帯は入らない。
    assert_eq!(ids, ["server", "macbook"]);
    let service = &list.hosts[0];
    assert!(service.service && service.reachable);
    assert_eq!(service.cpu.as_ref().map(|cpu| cpu.cores), Some(8));
    assert_eq!(service.runner, Some(RunnerState::Off));
    assert_eq!(service.work_sessions, 1);
    // 試験の設定では端末を SSH で読まない。
    let mac = &list.hosts[1];
    assert_eq!((mac.name.as_str(), mac.reachable), ("MacBook", false));
    assert!(mac.measured_at.is_none() && mac.error.is_some());
    assert_eq!(
        list.projects,
        [ProjectHostPool {
            project: ProjectId("p".into()),
            hosts: vec![HostId("server".into()), HostId("macbook".into())],
        }]
    );
}

#[tokio::test]
async fn new_work_avoids_hosts_at_their_session_limit() {
    let limits = std::collections::BTreeMap::from([(HostId("server".into()), 1)]);
    let h = harness_full(
        MemoryStore::default(),
        None,
        true,
        None,
        devices().limiting(limits),
    );
    h.service.poll_works().unwrap();
    let mut work = start_request(SessionRole::Work, "limit-1");
    work.target = BindingTarget::Work(work_ref(1));
    let started = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    working(&h, &started.session);
    assert_eq!(launched_spec(&h).remote, None);

    // サービスの PC は上限の1件に届いていて、ほかに使える端末もないので断る。
    work.idempotency_key = key("limit-2");
    let response = h.post("/v2/sessions", &work).await;
    assert_eq!(response.status().as_u16(), 409);
    let refused: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert!(
        refused.message.contains("上限の 1 件"),
        "{}",
        refused.message
    );
    // 会話用のセッションは上限に数えない。
    h.start(SessionRole::Chat, "limit-chat").await;

    // Mac の印を立てると、空いている Mac で起こす。
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    work.idempotency_key = key("limit-3");
    let on_mac = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    working(&h, &on_mac.session);
    assert_eq!(
        launched_spec(&h).remote.map(|remote| remote.host),
        Some(HostId("macbook".into()))
    );
    let list: HostCapacityList = read(h.get("/v2/host-capacity").await).await;
    let counts: Vec<u32> = list.hosts.iter().map(|host| host.work_sessions).collect();
    assert_eq!(counts, [1, 1]);
}

#[tokio::test]
async fn new_work_skips_explicit_devices_unless_the_project_chose_one() {
    let limits = std::collections::BTreeMap::from([(HostId("server".into()), 1)]);
    let explicit = std::collections::BTreeSet::from([HostId("macbook".into())]);
    let h = harness_full(
        MemoryStore::default(),
        None,
        true,
        None,
        devices().limiting(limits).keeping_explicit(explicit),
    );
    h.service.poll_works().unwrap();
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;

    let mut work = start_request(SessionRole::Work, "explicit-1");
    work.target = BindingTarget::Work(work_ref(1));
    let started = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    working(&h, &started.session);
    assert_eq!(launched_spec(&h).remote, None);

    // サービスの PC が上限に届いても、explicit の Mac へは逃がさず、わけを添えて断る。
    work.idempotency_key = key("explicit-2");
    let response = h.post("/v2/sessions", &work).await;
    assert_eq!(response.status().as_u16(), 409);
    let refused: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert!(refused.message.contains("explicit"), "{}", refused.message);

    // 企画で Mac を決めれば、そこに置く。
    read::<ProjectHosts>(
        h.post(
            "/v2/projects/p/hosts",
            &SetProjectHostsRequest {
                work: Some(WorkHostChoice::Device(HostId("macbook".into()))),
                data: None,
            },
        )
        .await,
    )
    .await;
    work.idempotency_key = key("explicit-3");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert_eq!(
        launched_spec(&h).remote.map(|remote| remote.host),
        Some(HostId("macbook".into()))
    );
}

/// ntfy へ送った `curl` の本文（標準入力）を覚える。
#[derive(Default)]
struct NtfyRecorder(Mutex<Vec<String>>, Mutex<Vec<Vec<String>>>);

impl CommandRunner for NtfyRecorder {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(
        &self,
        _: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        let body = String::from_utf8(input.to_vec()).unwrap();
        self.0.lock().unwrap().push(body);
        self.1
            .lock()
            .unwrap()
            .push(args.iter().map(|arg| arg.to_string()).collect());
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ntfy_tells_only_about_attention_still_open_after_the_delay() {
    use deck_service::{Notifications, NtfySettings, spawn_push};

    let h = harness();
    let recorder = Arc::new(NtfyRecorder::default());
    let notifications = Notifications::in_memory(
        Some(NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail: true,
            click: None,
            delay: Duration::from_millis(300),
        }),
        recorder.clone(),
    );
    let push = spawn_push(h.service.clone(), Arc::new(notifications));
    // 見張りが出来事を受け取り始めるのを待つ。
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut kept = attention("kept", AttentionKind::Decision);
    kept.ask = "残る判断待ち".into();
    let mut gone = attention("gone", AttentionKind::Question);
    gone.ask = "すぐ答える問い".into();
    h.emit(vec![
        DeckEvent::AttentionOpened(kept),
        DeckEvent::AttentionOpened(gone),
    ]);
    let dismiss = AnswerRequest {
        answer: AttentionAnswer::Dismiss(DismissAnswer { reason: None }),
        idempotency_key: key("dismiss"),
        approval: None,
    };
    read::<AttentionItem>(h.post("/v2/attention/gone/answer", &dismiss).await).await;

    tokio::time::sleep(Duration::from_millis(900)).await;
    push.abort();
    let calls = recorder.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let body = &calls[0];
    assert!(body.contains("残る判断待ち"), "{body}");
    assert!(body.contains("決めてほしいこと"), "{body}");
}

/// 通知の設定を画面から読み、変え、テストの1通を送れる（#355）。
#[tokio::test]
async fn notification_settings_can_be_read_changed_and_tested() {
    use deck_service::{Notifications, NtfySettings};

    let h = harness();
    let recorder = Arc::new(NtfyRecorder::default());
    h.service
        .enable_notifications(Arc::new(Notifications::in_memory(
            Some(NtfySettings {
                server: "https://ntfy.sh".into(),
                topic: "deck-test".into(),
                token_file: Some(PathBuf::from("/etc/deck/ntfy-token")),
                detail: false,
                click: None,
                delay: Duration::from_secs(10),
            }),
            recorder.clone(),
        )))
        .unwrap();

    let first = read::<NotificationSettings>(h.get("/v2/notification-settings").await).await;
    assert!(first.enabled);
    assert_eq!(first.topic.as_deref(), Some("deck-test"));
    assert!(first.uses_token);
    assert_eq!(first.delay_secs, 10);
    assert!(!first.changed_on_screen);
    assert_eq!(first.last, None);

    // 送り先を変える。鍵は設定ファイルのサーバーにだけ渡すので、別のサーバーでは付けない。
    let moved = SetNotificationSettingsRequest {
        server: Some("https://ntfy.example.com/".into()),
        topic: Some("deck-new".into()),
        click: Some("http://deck.example/web/".into()),
        ..Default::default()
    };
    let changed =
        read::<NotificationSettings>(h.post("/v2/notification-settings", &moved).await).await;
    assert_eq!(changed.server, "https://ntfy.example.com");
    assert_eq!(changed.topic.as_deref(), Some("deck-new"));
    assert!(!changed.uses_token);
    assert!(changed.changed_on_screen);

    let attempt = read::<NotificationAttempt>(
        h.post("/v2/notification-settings/test", &serde_json::json!({}))
            .await,
    )
    .await;
    assert!(attempt.test && attempt.ok, "{attempt:?}");
    {
        let bodies = recorder.0.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(bodies.last().unwrap()).unwrap();
        assert_eq!(body["topic"], "deck-new");
        assert_eq!(body["click"], "http://deck.example/web/");
        let args = recorder.1.lock().unwrap();
        let args = args.last().unwrap();
        assert_eq!(args.last().unwrap(), "https://ntfy.example.com");
        assert!(
            !args.iter().any(|arg| arg.contains("ntfy-token")),
            "{args:?}"
        );
    }
    let after = read::<NotificationSettings>(h.get("/v2/notification-settings").await).await;
    assert_eq!(after.last, Some(attempt));

    // 決まりに合わない値は断り、前の値を残す。
    for bad in [
        SetNotificationSettingsRequest {
            topic: Some("a b".into()),
            ..Default::default()
        },
        SetNotificationSettingsRequest {
            server: Some("ftp://ntfy.example.com".into()),
            ..Default::default()
        },
        SetNotificationSettingsRequest {
            click: Some("javascript:alert(1)".into()),
            ..Default::default()
        },
        SetNotificationSettingsRequest {
            delay_secs: Some(MAX_NOTIFICATION_DELAY_SECS + 1),
            ..Default::default()
        },
    ] {
        let response = h.post("/v2/notification-settings", &bad).await;
        assert_eq!(response.status().as_u16(), 400, "{bad:?}");
    }
    let kept = read::<NotificationSettings>(h.get("/v2/notification-settings").await).await;
    assert_eq!(kept.topic.as_deref(), Some("deck-new"));

    // 切る。設定ファイルの値に戻すと、鍵もまた付く。
    let off = SetNotificationSettingsRequest {
        enabled: Some(false),
        ..Default::default()
    };
    let off = read::<NotificationSettings>(h.post("/v2/notification-settings", &off).await).await;
    assert!(!off.enabled);
    let reset = SetNotificationSettingsRequest {
        reset: true,
        ..Default::default()
    };
    let reset =
        read::<NotificationSettings>(h.post("/v2/notification-settings", &reset).await).await;
    assert!(reset.enabled && reset.uses_token && !reset.changed_on_screen);
    assert_eq!(reset.server, "https://ntfy.sh");
}

/// 設定ファイルに ntfy がなければ、topic を決めるまで通知を入れられない（#355）。
#[tokio::test]
async fn notifications_need_a_topic_before_they_turn_on() {
    use deck_service::Notifications;

    let h = harness();
    let recorder = Arc::new(NtfyRecorder::default());
    h.service
        .enable_notifications(Arc::new(Notifications::in_memory(None, recorder.clone())))
        .unwrap();
    let none = read::<NotificationSettings>(h.get("/v2/notification-settings").await).await;
    assert!(!none.enabled);
    assert_eq!(none.topic, None);
    assert_eq!(none.server, "https://ntfy.sh");

    let on = SetNotificationSettingsRequest {
        enabled: Some(true),
        ..Default::default()
    };
    let response = h.post("/v2/notification-settings", &on).await;
    assert_eq!(response.status().as_u16(), 400);
    let response = h
        .post("/v2/notification-settings/test", &serde_json::json!({}))
        .await;
    assert_eq!(response.status().as_u16(), 400);
    assert!(recorder.0.lock().unwrap().is_empty());

    let on = SetNotificationSettingsRequest {
        enabled: Some(true),
        topic: Some("deck-mine".into()),
        ..Default::default()
    };
    let on = read::<NotificationSettings>(h.post("/v2/notification-settings", &on).await).await;
    assert!(on.enabled && !on.uses_token);
}

#[tokio::test]
async fn sessions_get_the_gh_account_of_the_github_owner() {
    let gh_env = |dir: &str| vec![("GH_CONFIG_DIR".to_string(), dir.to_string())];
    let accounts = GhAccounts::new([("O".to_string(), PathBuf::from("/home/u/deck-gh"))]);
    let h = harness_with_accounts(
        MemoryStore::default(),
        None,
        true,
        None,
        devices(),
        accounts,
    );
    // 企画 p のリポジトリは o/r だけ（設定のアカウントの owner）。
    h.works.lock().unwrap().projects[0].repos = vec![work_ref(1).repo];
    h.service.poll_works().unwrap();

    // 作業用のセッションは、Issue の repo の owner のアカウントを使う。
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    let started = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    working(&h, &started.session);
    let spec = launched_spec(&h);
    assert_eq!(spec.remote, None);
    assert_eq!(spec.env, gh_env("/home/u/deck-gh"));

    // 企画の会話は、企画のリポジトリがすべて同じアカウントなので、そのアカウントを使う。
    h.start(SessionRole::Chat, "c1").await;
    assert_eq!(launched_spec(&h).env, gh_env("/home/u/deck-gh"));

    // 別の端末で動く作業用のセッションには渡さない（フォルダはサービスの PC のパス）。
    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    work.idempotency_key = key("w2");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    let spec = launched_spec(&h);
    assert!(spec.remote.is_some());
    assert!(spec.env.is_empty(), "{:?}", spec.env);
}

#[tokio::test]
async fn sessions_of_owners_without_an_account_get_no_gh_env() {
    // 設定のアカウントはほかの owner のものだけ。
    let accounts = GhAccounts::new([("someone".to_string(), PathBuf::from("/home/u/other-gh"))]);
    let h = harness_with_accounts(
        MemoryStore::default(),
        None,
        true,
        None,
        devices(),
        accounts,
    );
    h.works.lock().unwrap().projects[0].repos = vec![
        work_ref(1).repo,
        RepoRef {
            owner: "someone".into(),
            name: "x".into(),
        },
    ];
    h.service.poll_works().unwrap();
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert!(launched_spec(&h).env.is_empty());
    // 企画のリポジトリのアカウントが分かれるので、会話には渡さない。
    h.start(SessionRole::Chat, "c1").await;
    assert!(launched_spec(&h).env.is_empty());

    // github_accounts を省いた（空の）ときは、今までどおり何も渡さない。
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    work.idempotency_key = key("w2");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert!(launched_spec(&h).env.is_empty());
}

#[tokio::test]
async fn sessions_of_works_with_different_accounts_get_no_gh_env() {
    let gh_env = |dir: &str| vec![("GH_CONFIG_DIR".to_string(), dir.to_string())];
    let accounts = GhAccounts::new([
        ("O".to_string(), PathBuf::from("/home/u/deck-gh")),
        ("someone".to_string(), PathBuf::from("/home/u/other-gh")),
    ]);
    let h = harness_with_accounts(
        MemoryStore::default(),
        None,
        true,
        None,
        devices(),
        accounts,
    );
    let other = WorkRef {
        repo: RepoRef {
            owner: "someone".into(),
            name: "x".into(),
        },
        ..work_ref(3)
    };
    {
        let mut works = h.works.lock().unwrap();
        let mut summary = work_summary(3, Column::Todo);
        summary.work = other.clone();
        works.works.push(summary);
    }
    h.service.poll_works().unwrap();
    let bind = |session: &SessionId, work: &WorkRef, k: &str| BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Work(work.clone()),
            session: session.clone(),
        },
        idempotency_key: key(k),
    };
    let fork = |k: &str| ForkSessionRequest {
        prompt: None,
        idempotency_key: key(k),
    };

    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(work_ref(1));
    let id = read::<SessionResponse>(h.post("/v2/sessions", &work).await)
        .await
        .session
        .id;
    assert_eq!(launched_spec(&h).env, gh_env("/home/u/deck-gh"));

    // 同じアカウントの作業をもう1つ紐づけても、そのアカウントのまま。
    read::<WorkBinding>(h.post("/v2/bindings", &bind(&id, &work_ref(2), "b1")).await).await;
    read::<SessionResponse>(
        h.post(&format!("/v2/sessions/{id}/fork"), &fork("f1"))
            .await,
    )
    .await;
    assert_eq!(launched_spec(&h).env, gh_env("/home/u/deck-gh"));

    // 別のアカウントの作業も紐づけると、最初の owner のアカウントに寄せず、何も渡さない。
    read::<WorkBinding>(h.post("/v2/bindings", &bind(&id, &other, "b2")).await).await;
    read::<SessionResponse>(
        h.post(&format!("/v2/sessions/{id}/fork"), &fork("f2"))
            .await,
    )
    .await;
    assert!(launched_spec(&h).env.is_empty());
}

#[tokio::test]
async fn project_sessions_count_the_github_projects_owner() {
    let gh_env = |dir: &str| vec![("GH_CONFIG_DIR".to_string(), dir.to_string())];
    // 企画 p のリポジトリは someone/x だけで、GitHub Projects（Harness では o の3番）は o のもの。
    let accounts = GhAccounts::new([
        ("O".to_string(), PathBuf::from("/home/u/deck-gh")),
        ("someone".to_string(), PathBuf::from("/home/u/other-gh")),
    ]);
    let h = harness_with_accounts(
        MemoryStore::default(),
        None,
        true,
        None,
        devices(),
        accounts,
    );
    let repo = RepoRef {
        owner: "someone".into(),
        name: "x".into(),
    };
    let other = WorkRef {
        repo: repo.clone(),
        ..work_ref(3)
    };
    {
        let mut works = h.works.lock().unwrap();
        works.projects[0].repos = vec![repo];
        let mut summary = work_summary(3, Column::Todo);
        summary.work = other.clone();
        works.works.push(summary);
    }
    h.service.poll_works().unwrap();

    // 企画の会話は、リポジトリと GitHub Projects のアカウントが分かれるので、何も渡さない。
    h.start(SessionRole::Chat, "c1").await;
    assert!(launched_spec(&h).env.is_empty());

    // Issue の作業は repo の owner だけを数えるので、その owner のアカウントを使う。
    let mut work = start_request(SessionRole::Work, "w1");
    work.target = BindingTarget::Work(other);
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    assert_eq!(launched_spec(&h).env, gh_env("/home/u/other-gh"));
}

#[tokio::test]
async fn cost_ledger_counts_finished_turns_by_project_and_executor() {
    let h = harness();
    let started = h.start(SessionRole::Work, "ledger-1").await;
    let finished = |cost_usd| {
        DeckEvent::TurnFinished(TurnFinished {
            session: started.session.id.clone(),
            turn_id: None,
            is_error: false,
            stop_reason: None,
            duration_ms: 1,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 2,
                cache_read_tokens: 100,
                cost_usd,
            },
            models: Vec::new(),
        })
    };
    h.emit(vec![finished(0.25), finished(0.5)]);

    let ledger: CostLedger = read(h.get("/v2/cost-ledger").await).await;
    assert_eq!(ledger.total.cost_micro_usd, 750_000);
    assert_eq!((ledger.total.turns, ledger.total.sessions), (2, 1));
    assert_eq!(ledger.by_project.len(), 1);
    let project = &ledger.by_project[0];
    assert_eq!(project.kind, CostLedgerRowKind::Project);
    assert_eq!(project.project, Some(ProjectId("p".into())));
    assert!(ledger.by_track.is_empty());
    assert_eq!(ledger.by_executor.len(), 1);
    assert_eq!(ledger.by_executor[0].role, Some(SessionRole::Work));
    // 既定は直近7日。
    assert_eq!(
        ledger.until.unix_secs() - ledger.since.unix_secs(),
        7 * 86_400
    );

    // 期間の外のターンは数えない（終わりは含まない）。
    let now = h.clock.now().unix_secs();
    let stamp = |secs| Timestamp::from_unix_secs(secs).unwrap();
    let before: CostLedger = read(
        h.get(&format!(
            "/v2/cost-ledger?since={}&until={}",
            stamp(now - 3_600),
            stamp(now)
        ))
        .await,
    )
    .await;
    assert_eq!(before.total, CostTally::default());

    // 始まりが終わりより後なら断る。
    let response = h
        .get(&format!("/v2/cost-ledger?since={}", stamp(now + 60)))
        .await;
    assert_eq!(response.status().as_u16(), 400);
}

#[tokio::test]
async fn the_renotify_log_lists_each_resend_newest_first_with_the_ask() {
    // 知らせ直しがまだなければ空。
    let empty: RenotifyLog = read(harness().get(RENOTIFY_LOG_PATH).await).await;
    assert!(empty.entries.is_empty());

    // 前の回で知らせ直した覚え（送れた回と、送れずに諦めた回）がある状態から始める。
    let dots = tempfile::tempdir().unwrap();
    let log = |id: &str, round: u32, secs: i64, sent: bool| serde_json::json!({"attention": id, "round": round, "at": at(T0 + secs), "sent": sent});
    std::fs::write(
        dots.path().join("attention_reminders.json"),
        serde_json::json!({
            "version": 1,
            "log": [log("a-1", 1, 100, true), log("a-2", 1, 150, true), log("a-1", 2, 200, false)],
        })
        .to_string(),
    )
    .unwrap();
    let h = harness_in(MemoryStore::default(), Some(dots.path().to_path_buf()));
    h.service.poll_works().unwrap();
    let mut deploy = attention("a-1", AttentionKind::Decision);
    deploy.ask = "本番に出してよいか".into();
    h.emit(vec![
        DeckEvent::AttentionOpened(deploy),
        DeckEvent::AttentionOpened(attention("a-2", AttentionKind::Decision)),
        DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId("a-2".into()),
            status: AttentionStatus::Answered,
            answer: Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None })),
            resolved_at: at(T0 + 300),
            resolution: None,
        }),
    ]);

    let all: RenotifyLog = read(h.get(RENOTIFY_LOG_PATH).await).await;
    let rows: Vec<_> = all
        .entries
        .iter()
        .map(|e| (e.attention.0.as_str(), e.round, e.sent, e.status))
        .collect();
    assert_eq!(
        rows,
        [
            ("a-1", 2, false, Some(AttentionStatus::Open)),
            ("a-2", 1, true, Some(AttentionStatus::Answered)),
            ("a-1", 1, true, Some(AttentionStatus::Open)),
        ]
    );
    assert_eq!(all.entries[0].title.as_deref(), Some("本番に出してよいか"));
    assert_eq!(all.entries[0].resolved_at, None);
    assert_eq!(all.entries[1].resolved_at, Some(at(T0 + 300)));

    // 判断待ちを1つに絞れる。
    let one: RenotifyLog = read(h.get(&format!("{RENOTIFY_LOG_PATH}?attention=a-2")).await).await;
    assert_eq!(one.entries.len(), 1);
    assert_eq!(one.entries[0].attention.0, "a-2");
}

const DAY: i64 = 24 * 3600;

pub(crate) async fn put_phone(h: &Harness, available: bool) -> Device {
    let request = SetDeviceAvailableRequest { available };
    read(h.post("/v2/devices/iphone/available", &request).await).await
}

/// 「使っていいよ」は7日で切れ、1日前に携帯へ1回だけ知らせる。ON にし直すと数え直す（#865）。
#[tokio::test]
async fn the_go_ahead_turns_off_after_a_week_and_is_told_once() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    let sent = crate::overnight::notify(&h);
    let count = || sent.0.lock().unwrap().len();
    let go_ahead = async || {
        let list: DeviceList = read(h.get("/v2/devices").await).await;
        list.go_ahead
    };
    let phone = put_phone(&h, true).await;
    assert_eq!(phone.off_at, Some(at(T0 + 7 * DAY)));
    let look = |to: i64| {
        h.clock.0.store(T0 + to, Ordering::SeqCst);
        h.service.go_ahead_tick();
        count()
    };
    assert_eq!(look(6 * DAY - 1), 0);
    // 送れなければ、10分あけて送り直す。
    sent.1.store(true, Ordering::SeqCst);
    assert_eq!(look(6 * DAY), 1);
    sent.1.store(false, Ordering::SeqCst);
    assert_eq!(look(6 * DAY + 60), 1);
    assert_eq!(look(6 * DAY + 600), 2);
    let body = sent.0.lock().unwrap()[1].clone();
    assert!(body.contains("あと約24時間で OFF になります"), "{body}");
    assert_eq!(look(6 * DAY + 7_200), 2, "1回だけ");
    assert!(go_ahead().await);
    assert_eq!(look(7 * DAY), 2);
    assert!(!go_ahead().await);

    put_phone(&h, true).await;
    assert_eq!(look(13 * DAY - 1), 2);
    assert_eq!(look(13 * DAY), 3, "ON にし直したら、また知らせる");
    put_phone(&h, true).await;
    assert_eq!(look(19 * DAY), 4);
    assert!(go_ahead().await);
    put_phone(&h, false).await;
    assert_eq!(look(20 * DAY), 4);
}

/// 切れる知らせは、おやすみモードの夜には送らず、夜のあとに送る。夜のうちに切れるときは、夜に入る前に送れている。
/// 夜を延ばしてどちらにも送れなければ、知らせずに切る。
#[tokio::test]
async fn the_closing_notice_waits_out_the_night() {
    // （夜の始まり、夜の終わり、送る時刻）。時刻は ON からの秒。
    let hour = 3_600;
    for (nights, told_at) in [
        // 1日前が夜の中。夜のあとに送る。
        (
            vec![(6 * DAY - hour, 6 * DAY + 7 * hour)],
            Some(6 * DAY + 7 * hour),
        ),
        // 切れるのが夜の中。1日前は、夜より前。
        (vec![(7 * DAY - hour, 7 * DAY + hour)], Some(6 * DAY)),
        // 夜を延ばし続けて、1日前も切れるのも夜の中。
        (
            vec![
                (6 * DAY - hour, 6 * DAY + 20 * hour),
                (6 * DAY + 10 * hour, 7 * DAY + hour),
            ],
            None,
        ),
    ] {
        let h = harness_full(MemoryStore::default(), None, true, None, devices());
        let sent = crate::overnight::notify(&h);
        put_phone(&h, true).await;
        let mut told = Vec::new();
        for now in (5 * DAY..=7 * DAY).step_by(1_800) {
            h.clock.0.store(T0 + now, Ordering::SeqCst);
            for (since, until) in &nights {
                if *since == now {
                    crate::overnight::night_until(&h, T0 + until);
                }
            }
            h.service.go_ahead_tick();
            while told.len() < sent.0.lock().unwrap().len() {
                told.push(now);
            }
        }
        assert_eq!(told, Vec::from_iter(told_at), "{nights:?}");
        let list: DeviceList = read(h.get("/v2/devices").await).await;
        assert!(!list.go_ahead);
    }
}

/// 切れたら、もう頼んで待っている作業も、始めずに1回だけ聞く（#236）。これから頼む作業も、また承認を待つ。
#[tokio::test]
async fn work_already_waiting_is_asked_about_after_the_go_ahead_ends() {
    let limited = devices().limiting([(HostId("server".into()), 1)].into());
    let h = harness_full(MemoryStore::default(), None, true, None, limited);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    let mut asks = Vec::new();
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        adopt(&h, &track, &format!("adopt-{issue}")).await;
        asks.push(serde_json::json!({ "track": track, "prompt": "実装して" }));
    }
    let start = async |ask: &serde_json::Value| {
        let (is_error, text) = tool(&app, "project-p", "start_track_session", ask.clone()).await;
        assert!(!is_error, "{text}");
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    put_phone(&h, true).await;
    let first = start(&asks[0]).await;
    let first = SessionId(first["session"].as_str().unwrap().into());
    h.owned_state(&first, SessionState::Working, SessionRole::Work);
    assert_eq!(start(&asks[1]).await["status"], "waiting");

    h.clock.0.store(T0 + 7 * DAY, Ordering::SeqCst);
    h.service.go_ahead_tick();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.launched().len(), 1, "空くまで待つ");
    h.owned_state(&first, SessionState::Idle, SessionRole::Work);
    h.service.start_ready_tracks().unwrap();
    let works = |spec: &LaunchSpec| spec.role == SessionRole::Work;
    assert_eq!(h.launched().into_iter().filter(works).count(), 1);
    let open = h.state().await.attention.into_iter();
    let asked = open.filter(|item| item.id.0.starts_with("start-wait:"));
    assert_eq!(asked.count(), 1, "空いても始めずに、1回だけ聞く");
    assert_eq!(start(&asks[0]).await["status"], "awaiting_approval");
}
