//! 作業セッションに渡す AI の構成のプラグイン（設定の `agent_repos`、docs/agent-config.md）。

use std::path::Path;

use crate::common::*;
use deck_service::{AgentPlugins, AgentRepoConfig};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn last_start(h: &Harness) -> LaunchSpec {
    match h
        .runtime
        .calls()
        .into_iter()
        .rev()
        .find(|call| matches!(call, RuntimeCall::Start(_)))
    {
        Some(RuntimeCall::Start(spec)) => spec,
        other => panic!("起動していない: {other:?}"),
    }
}

/// `<dir>/skills/<commit>/plugins/dev` を作り、`current` をその commit に向ける。
fn point(dir: &Path, commit: &str) -> PathBuf {
    let plugin = dir.join("skills").join(commit).join("plugins/dev");
    std::fs::create_dir_all(&plugin).unwrap();
    let link = dir.join("skills/current");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(commit, link).unwrap();
    plugin
}

fn enable(h: &Harness, dir: &Path) {
    let repos: Vec<AgentRepoConfig> = serde_json::from_str(
        r#"[{"name": "skills", "path": "/srv/skills", "plugins": {"p": ["plugins/dev"]}}]"#,
    )
    .unwrap();
    h.service
        .enable_agent_plugins(AgentPlugins::new(Some(dir.to_path_buf()), &repos))
        .unwrap();
}

/// 作業用のセッションにだけ、起動の時点の `current` の commit のフォルダを渡す。会話用と、別の端末で
/// 動くものには渡さない。
#[tokio::test]
async fn work_sessions_get_the_plugins_of_their_project_at_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let plugin_a = point(&dir, A);
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    enable(&h, &dir);

    let started = h.start(SessionRole::Work, "w1").await;
    assert_eq!(last_start(&h).plugin_dirs, std::slice::from_ref(&plugin_a));
    // 使った commit はセッションの記録に残り、起動の応答とセッションの応答に出る。
    let used = |commit: &str| {
        vec![AgentConfigUse {
            name: "skills".into(),
            commit: commit.into(),
            at: at(T0),
        }]
    };
    assert_eq!(started.agent_configs, used(A));
    let id = started.session.id;
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
    assert_eq!(shown.agent_configs, used(A));
    // Issue の作業も、その企画のもの。
    let mut work = start_request(SessionRole::Work, "w2");
    work.target = BindingTarget::Work(work_ref(1));
    let started = read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    crate::devices::working(&h, &started.session);
    assert_eq!(last_start(&h).plugin_dirs, [plugin_a]);

    // 更新が来たら、次の起動から新しい commit。
    let plugin_b = point(&dir, B);
    h.start(SessionRole::Work, "w3").await;
    assert_eq!(last_start(&h).plugin_dirs, [plugin_b]);

    let chat = h.start(SessionRole::Chat, "c1").await;
    assert!(last_start(&h).plugin_dirs.is_empty());
    assert!(chat.agent_configs.is_empty());

    let on = SetDeviceAvailableRequest { available: true };
    read::<Device>(h.post("/v2/devices/macbook/available", &on).await).await;
    work.idempotency_key = key("w4");
    read::<SessionResponse>(h.post("/v2/sessions", &work).await).await;
    let spec = last_start(&h);
    assert!(spec.remote.is_some());
    assert!(spec.plugin_dirs.is_empty());
}

/// 用意がない（`current` がない）ときと、設定しないときは、渡さずに起動する。
#[tokio::test]
async fn work_sessions_start_without_plugins_when_none_are_ready() {
    let tmp = tempfile::tempdir().unwrap();
    let h = harness();
    enable(&h, tmp.path());
    h.start(SessionRole::Work, "w1").await;
    assert!(last_start(&h).plugin_dirs.is_empty());

    let h = harness();
    point(tmp.path(), A);
    h.start(SessionRole::Work, "w1").await;
    assert!(last_start(&h).plugin_dirs.is_empty());
}

/// 前の実行のセッションを起こし直すときも、その時点の `current` を渡す。
#[tokio::test]
async fn resumed_work_sessions_get_the_current_plugins() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    point(&dir, A);
    let h = harness();
    enable(&h, &dir);
    let work = tempfile::tempdir().unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(work.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(idle)]);
    h.service.shutdown();
    // 前の実行の作業セッションとして残った記録（本物の実行と同じく、役割と作業フォルダを持つ）。
    let mut kept = session(&id.0, SessionState::Unknown);
    kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(work.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(kept)]);

    let plugin_b = point(&dir, B);
    let path = format!("/v2/sessions/{id}/messages");
    let _: SendOutcome = read(h.post(&path, &say("続きをお願い", "r1")).await).await;
    let spec = last_start(&h);
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    assert_eq!(spec.plugin_dirs, [plugin_b]);
    // 起こし直した起動の commit も足す（起動の古い順）。
    let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
    let commits: Vec<&str> = shown
        .agent_configs
        .iter()
        .map(|used| used.commit.as_str())
        .collect();
    assert_eq!(commits, [A, B]);
}

/// 設定の `skills` の名前は、プラグインを渡した作業セッションのシステムプロンプトにだけ書く（#292）。
#[tokio::test]
async fn work_sessions_are_told_which_skills_to_use() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let repos: Vec<AgentRepoConfig> = serde_json::from_str(
        r#"[{"name": "skills", "path": "/srv/skills", "plugins": {"p": ["plugins/dev"]},
             "skills": {"p": {"before_push": ["dev:check"], "cross_lane": ["dev:lanes"]}}}]"#,
    )
    .unwrap();
    h.service
        .enable_agent_plugins(AgentPlugins::new(Some(dir.clone()), &repos))
        .unwrap();

    // 用意がないうちは、プラグインも skill の名前も渡さない。
    h.start(SessionRole::Work, "w0").await;
    assert!(last_start(&h).system_prompt_texts.is_empty());

    point(&dir, A);
    h.start(SessionRole::Work, "w1").await;
    let texts = last_start(&h).system_prompt_texts;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("`dev:check`"), "{}", texts[0]);
    assert!(texts[0].contains("`dev:lanes`"), "{}", texts[0]);

    h.start(SessionRole::Chat, "c1").await;
    assert!(last_start(&h).system_prompt_texts.is_empty());
}

/// 起動の記録（#225）：実行役と主な設定のハッシュを、起動の応答とセッションの応答に出す。同じ設定で
/// 起こし直しても増やさず、設定（モデル、プラグインの commit）が変わったら追記する。
#[tokio::test]
async fn launches_are_stamped_and_appended_only_when_the_settings_change() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    point(&dir, A);
    let h = harness();
    enable(&h, &dir);
    let work = tempfile::tempdir().unwrap();
    // 起動の前に読めた CLI の版も、起動の記録に入る（#671）。
    h.runtime.0.lock().unwrap().fake.cli_version = Some("2.1.33".into());
    let started = h.start(SessionRole::Work, "k").await;
    let id = started.session.id;
    assert_eq!(started.launches.len(), 1, "{:?}", started.launches);
    let first = started.launches[0].clone();
    assert_eq!(first.cli_version.as_deref(), Some("2.1.33"));
    assert_eq!(first.executor, "claude_code");
    assert_eq!(first.model, last_start(&h).model);
    assert_eq!(first.settings_hash.len(), 16);
    assert_eq!(first.at, at(T0));
    // 要求にも Track にも企画にもモデルがなければ、役割の既定で決まった（#613）。
    assert_eq!(first.model_source, Some(ModelSource::RoleDefault));

    let mut round = 0;
    let mut revive = async || {
        round += 1;
        let mut idle = session(&id.0, SessionState::Idle);
        idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        idle.role = Some(SessionRole::Work);
        idle.cwd = Some(work.path().display().to_string());
        // CLI は起動のあとで、渡した別名を解いたモデルに書き換える。
        idle.model = Some("claude-resolved-1".into());
        h.emit(vec![DeckEvent::SessionUpdated(idle)]);
        h.service.shutdown();
        let mut kept = session(&id.0, SessionState::Unknown);
        kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        kept.role = Some(SessionRole::Work);
        kept.cwd = Some(work.path().display().to_string());
        kept.model = Some("claude-resolved-1".into());
        h.emit(vec![DeckEvent::SessionUpdated(kept)]);
        let path = format!("/v2/sessions/{id}/messages");
        let _: SendOutcome = read(h.post(&path, &say("続き", &format!("r{round}"))).await).await;
        assert_eq!(last_start(&h).start, StartFrom::Resume(id.clone()));
        let shown: SessionResponse = read(h.get(&format!("/v2/sessions/{id}")).await).await;
        shown.launches
    };

    // 起こし直すときは CLI が解いたモデルを渡すので、別名で始めたセッションは最初の起こし直しで1つ増える。
    let pinned = revive().await;
    assert_eq!(last_start(&h).model.as_deref(), Some("claude-resolved-1"));
    assert_eq!(pinned.len(), 2, "{pinned:?}");
    assert_eq!(pinned[1].model.as_deref(), Some("claude-resolved-1"));
    // 起こし直しは前の実行のモデルの続きなので、決めた層を引き継ぐ。
    assert_eq!(pinned[1].model_source, Some(ModelSource::RoleDefault));
    // 同じ設定で起こし直しても、記録は増えない。
    let same = revive().await;
    assert_eq!(same, pinned);
    // プラグインの commit が変わると、設定のハッシュが変わって追記になる（上書きしない）。
    point(&dir, B);
    let changed = revive().await;
    assert_eq!(changed.len(), 3, "{changed:?}");
    assert_eq!(changed[..2], pinned[..]);
    assert_eq!(changed[2].executor, "claude_code");
    assert_eq!(changed[2].model, pinned[1].model);
    assert_ne!(changed[2].settings_hash, pinned[1].settings_hash);
    // セッションに同じモデルを保存して起こし直すと、モデルも設定も同じでも層が手の層に変わるので、
    // 記録を1つ足す（#613）。
    let own = SettingsTarget::Session(id.clone());
    h.set(own, Some("claude-resolved-1"), None, "s1").await;
    let set_by_hand = revive().await;
    assert_eq!(set_by_hand.len(), 4, "{set_by_hand:?}");
    assert_eq!(set_by_hand[..3], changed[..]);
    assert_eq!(set_by_hand[3].model, changed[2].model);
    assert_eq!(set_by_hand[3].settings_hash, changed[2].settings_hash);
    assert_eq!(set_by_hand[3].model_source, Some(ModelSource::Request));
    // 版が読めなかった起こし直しは、記録を増やさない（版が変わったとは言えない）。
    h.runtime.0.lock().unwrap().fake.cli_version = None;
    let unread = revive().await;
    assert_eq!(unread, set_by_hand);
    // CLI を上げて起こし直すと、設定が同じでも記録を1つ足す（#671）。
    h.runtime.0.lock().unwrap().fake.cli_version = Some("2.1.34".into());
    let upgraded = revive().await;
    assert_eq!(upgraded.len(), 5, "{upgraded:?}");
    assert_eq!(upgraded[..4], set_by_hand[..]);
    assert_eq!(upgraded[4].cli_version.as_deref(), Some("2.1.34"));
    assert_eq!(upgraded[4].settings_hash, set_by_hand[3].settings_hash);
}

/// 起こし直した作業セッションにも、作業用の worktree のポートの帯と DB 名を渡す（新しく起動したときと
/// 同じ。渡さないと、起動の記録も設定が変わったことになる）。
#[tokio::test]
async fn revived_work_sessions_keep_their_worktree_slot_env() {
    let h = harness();
    let work = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(work.path().join(".git")).unwrap();
    std::fs::write(
        work.path().join(".git/deck-slot"),
        "port=10010\ndb=w_ab12\n",
    )
    .unwrap();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    h.service.shutdown();
    let mut kept = session(&id.0, SessionState::Unknown);
    kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    kept.role = Some(SessionRole::Work);
    kept.cwd = Some(work.path().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(kept)]);
    let path = format!("/v2/sessions/{id}/messages");
    let _: SendOutcome = read(h.post(&path, &say("続き", "r1")).await).await;
    let spec = last_start(&h);
    assert_eq!(spec.start, StartFrom::Resume(id.clone()));
    let env: Vec<(&str, &str)> = spec
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert!(env.contains(&("DECK_PORT", "10010")), "{env:?}");
    assert!(env.contains(&("DECK_DB_NAME", "w_ab12")), "{env:?}");
}
