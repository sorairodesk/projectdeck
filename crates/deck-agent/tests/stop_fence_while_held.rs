//! #773：停止状態で起こした子の開始を許可する直前にフェンスが閉じた場合を、実プロセスで確かめる。子孫の消滅は
//! プロセス全体で数えるので、ほかの試験の子と混ざらないように、この試験だけを別の実行ファイルにする。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use deck_agent::{
    AgentError, AgentRuntime, ClaudeRuntime, CliChild, CliLauncher, Executor, Fence, FencedWhy,
    HeldChild, LaunchSpec, ProcessCliLauncher, StopPort,
};
use deck_api::*;

/// 本物の起動役で子を止めたまま起こし、その直後にフェンスを閉じる。
struct FenceOnceHeld(ProcessCliLauncher, StopPort);

type Child = CliChild<
    <ProcessCliLauncher as CliLauncher>::Writer,
    <ProcessCliLauncher as CliLauncher>::Reader,
>;
type Held = HeldChild<
    <ProcessCliLauncher as CliLauncher>::Writer,
    <ProcessCliLauncher as CliLauncher>::Reader,
>;

impl CliLauncher for FenceOnceHeld {
    type Writer = <ProcessCliLauncher as CliLauncher>::Writer;
    type Reader = <ProcessCliLauncher as CliLauncher>::Reader;

    fn executor(&self) -> &dyn Executor {
        self.0.executor()
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<Child, AgentError> {
        self.0.launch(spec)
    }

    fn launch_held(&self, spec: &LaunchSpec) -> Held {
        let child = self.0.launch_held(spec)?;
        self.1.set_fence(Fence::Paused);
        Ok(child)
    }

    fn can_hold(&self, spec: &LaunchSpec) -> bool {
        self.0.can_hold(spec)
    }
}

/// 実行役は一度も動かず、子の回収を確かめたうえで「停止中」を返す。登録は残らない。
#[test]
fn a_held_child_refused_by_the_fence_is_reaped_and_reported_as_fenced() {
    let dir = std::env::temp_dir().join(format!("deck-stop-fence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("ran");
    let program = dir.join("claude");
    std::fs::write(
        &program,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let port = StopPort::new(1);
    let launcher = FenceOnceHeld(
        ProcessCliLauncher::default().with_program(program),
        port.clone(),
    );
    let mut runtime = ClaudeRuntime::new(launcher, HostId("test".into()))
        .with_stop_port(port.clone())
        .with_close_grace(Duration::from_secs(5));
    let mut spec = LaunchSpec::work(&dir);
    spec.session_id = Some(SessionId("held-1".into()));
    assert_eq!(
        runtime.start(spec),
        Err(AgentError::Fenced(FencedWhy::Paused))
    );
    assert!(port.registered().is_empty());
    assert!(port.pending().is_empty());
    assert!(!marker.exists(), "実行役が動いた");
    let _ = std::fs::remove_dir_all(&dir);
}
