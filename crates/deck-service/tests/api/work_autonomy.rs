//! 作業セッションを許可待ちで止めずに進める設定（#810、docs/work-autonomy.md）。入れた企画の、Deck が
//! 用意した worktree で動く作業セッションにだけ、決まり・案内・環境変数が渡ることを確かめる。

use crate::common::*;
use deck_service::WorkAutonomySettings;

/// Deck が用意した worktree に見えるフォルダ（push してよいブランチの記録がある）。
fn worktree(recorded: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--quiet", "-b", "feature/x"])
        .arg(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    if recorded {
        let file = dir.path().join(".git").join("deck-push-branch");
        std::fs::write(file, "feature/x\n").unwrap();
    }
    dir
}

fn enable(h: &Harness, text: &str) {
    let bases = [("p".to_string(), ["develop".to_string()].into())].into();
    let settings = WorkAutonomySettings::read(text, &bases, &[]).unwrap();
    h.service.enable_work_autonomy(settings).unwrap();
}

const ON: &str = r#"{"projects": {"p": {"enabled": true}}}"#;
const OFF: &str = r#"{"projects": {"p": {"enabled": false}}}"#;

/// `dir` で動いていた、前の実行のセッションを起こし直したときと、fork したときの起動の設定。
async fn revived_and_forked(
    settings: Option<&str>,
    dir: &std::path::Path,
    role: SessionRole,
) -> [LaunchSpec; 2] {
    let h = harness();
    if let Some(text) = settings {
        enable(&h, text);
    }
    let id = SessionId("old".into());
    let mut old = session(&id.0, SessionState::Unknown);
    old.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    old.role = Some(role);
    old.cwd = Some(dir.display().to_string());
    h.emit(vec![
        DeckEvent::SessionUpdated(old),
        DeckEvent::BindingAdded(WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: id.clone(),
        }),
    ]);
    let _: SendOutcome = read(
        h.post(&format!("/v2/sessions/{id}/messages"), &say("続き", "r"))
            .await,
    )
    .await;
    let revived = h.launched().pop().unwrap();
    let fork = ForkSessionRequest {
        prompt: Some("別案".into()),
        idempotency_key: key("f"),
    };
    let _: SessionResponse = read(h.post(&format!("/v2/sessions/{id}/fork"), &fork).await).await;
    let forked = h.launched().pop().unwrap();
    assert!(matches!(revived.start, StartFrom::Resume(_)));
    assert!(matches!(forked.start, StartFrom::Fork(_)));
    [revived, forked]
}

fn untouched(spec: &LaunchSpec) {
    assert_eq!(spec.autonomy, None);
    assert_eq!(spec.system_prompt_texts, Vec::<String>::new());
    assert!(
        spec.env
            .iter()
            .all(|(name, _)| name != deck_agent::KEEP_CWD_ENV.0)
    );
}

#[tokio::test]
async fn an_enabled_project_passes_the_rules_to_its_work_sessions() {
    let dir = worktree(true);
    for spec in revived_and_forked(Some(ON), dir.path(), SessionRole::Work).await {
        let autonomy = spec.autonomy.as_ref().expect("決まりが渡っていない");
        assert_eq!(autonomy.pr_base.as_deref(), Some("develop"));
        assert_eq!(spec.push_branch.as_deref(), Some("feature/x"));
        let (name, value) = deck_agent::KEEP_CWD_ENV;
        assert!(spec.env.contains(&(name.into(), value.into())));
        let guide = spec.system_prompt_texts.last().unwrap();
        assert!(guide.contains("git push -u origin"), "{guide}");
        assert!(
            !guide.contains("feature/x"),
            "起動の記録がセッションごとに変わる"
        );
        assert!(guide.contains("--draft --base develop"), "{guide}");
    }
}

#[tokio::test]
async fn nothing_changes_unless_it_is_enabled() {
    let dir = worktree(true);
    for settings in [None, Some(OFF), Some("{}")] {
        for spec in revived_and_forked(settings, dir.path(), SessionRole::Work).await {
            untouched(&spec);
        }
    }
}

#[tokio::test]
async fn chats_and_folders_deck_did_not_prepare_are_left_alone() {
    let dir = worktree(true);
    for spec in revived_and_forked(Some(ON), dir.path(), SessionRole::Chat).await {
        untouched(&spec);
    }
    // 手元の clone には利用者の作業が残っていることがあるので、今までどおり聞く。
    let clone = worktree(false);
    for spec in revived_and_forked(Some(ON), clone.path(), SessionRole::Work).await {
        untouched(&spec);
    }
}
