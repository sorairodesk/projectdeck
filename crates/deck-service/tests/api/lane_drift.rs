//! 区画の外を触り始めた Track を dot に知らせる（#248 の続き）。

use crate::common::*;

const TABLE: &str = "\
| 区画 | 範囲 |
|---|---|
| `api` | `api/**` |
| `tracks` | `tracks.rs` |
";

fn git(dir: &std::path::Path, args: &[&str]) {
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

/// 偽の claude（記録するだけの実行役）に送った、区画の知らせ。
fn notices(h: &Harness) -> Vec<String> {
    h.runtime
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCall::Send { text, .. } if text.contains("区画の外のファイル") => {
                Some(text)
            }
            RuntimeCall::Start(spec)
                if spec
                    .prompt
                    .as_deref()
                    .is_some_and(|p| p.contains("区画の外のファイル")) =>
            {
                spec.prompt
            }
            _ => None,
        })
        .collect()
}

/// 区画 tracks で作業中の Track が、区画 api と表にないファイルを変え始めたら、企画の dot に1回
/// 知らせる。同じずれでは知らせ直さず、新しい区画が増えたら知らせる。ロックは広げない。
#[tokio::test]
async fn work_outside_its_lanes_is_told_to_the_dot_once() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let mut track = card_of(&h.state().await, 1).track;
    track.column = Column::InProgress;
    track.lanes = vec!["tracks".into()];
    h.emit(vec![DeckEvent::TrackUpdated(track.clone())]);

    // 起点（origin/develop）に区画の表がある worktree。
    let places = tempfile::tempdir().unwrap();
    let dir = places.path().join("work");
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::create_dir_all(dir.join("api")).unwrap();
    git(&dir, &["init", "-q", "-b", "develop"]);
    std::fs::write(dir.join("docs/lanes.md"), TABLE).unwrap();
    std::fs::write(dir.join("tracks.rs"), "fn t() {}\n").unwrap();
    std::fs::write(dir.join("api/types.rs"), "struct A;\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "base"]);
    git(&dir, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    git(&dir, &["switch", "-q", "-c", "work"]);
    h.service
        .enable_session_diff(deck_service::DiffPlaces {
            roots: vec![places.path().to_path_buf()],
            bases: Default::default(),
        })
        .unwrap();
    let id = h.start(SessionRole::Work, "w").await.session.id;
    let mut idle = session(&id.0, SessionState::Idle);
    idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    idle.role = Some(SessionRole::Work);
    idle.cwd = Some(dir.display().to_string());
    h.emit(vec![
        DeckEvent::SessionUpdated(idle),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Track(track.id.clone()),
            session: id.clone(),
        }),
    ]);

    // 区画の中だけを変えている間は知らせない。
    std::fs::write(dir.join("tracks.rs"), "fn t() { more(); }\n").unwrap();
    h.service.watch_lane_drift().unwrap();
    h.service.tick_coordinators();
    assert!(notices(&h).is_empty());

    // 区画の外（api）と表にないファイルを変え始めたら、dot に1回知らせる。
    std::fs::write(dir.join("api/types.rs"), "struct A { b: u8 }\n").unwrap();
    std::fs::write(dir.join("deploy.sh"), "echo\n").unwrap();
    h.advance(15 * 60);
    h.service.watch_lane_drift().unwrap();
    h.service.tick_coordinators();
    let sent = notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("区画 api：api/types.rs"), "{}", sent[0]);
    assert!(sent[0].contains("deploy.sh"), "{}", sent[0]);
    assert!(sent[0].contains(&id.0), "{}", sent[0]);
    // ロックは広げない。
    let now = card_of(&h.state().await, 1).track;
    assert_eq!(now.lanes, ["tracks"]);

    // 同じずれのままなら知らせ直さない。
    h.advance(15 * 60);
    h.service.watch_lane_drift().unwrap();
    h.service.tick_coordinators();
    assert_eq!(notices(&h).len(), 1);

    // 区画の表に足したファイルは、表で区画に入る（表は作業の中のものを読む）。新しい区画が増えたら
    // 知らせ直す。
    std::fs::write(
        dir.join("docs/lanes.md"),
        format!("{TABLE}| `deploy` | `deploy.sh` |\n"),
    )
    .unwrap();
    h.advance(15 * 60);
    h.service.watch_lane_drift().unwrap();
    h.service.tick_coordinators();
    let sent = notices(&h);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains("区画 deploy：deploy.sh"), "{}", sent[1]);
}
