//! サービスが Codex を起こす口（[`CodexDesk`]）と、起動の検査（#90 設計 v2.9l 7.1・10章）。偽の子だけを使う。

mod codex_support;

use std::fs;
use std::sync::Arc;

use codex_support::*;
use deck_agent::{
    AgentRuntime, CodexDesk, CodexProfile, LaunchPreparationError as E, LaunchSpec, Supervision,
};
use deck_api::{HostId, Provider, SessionId, SessionState};

struct Bench {
    place: Place,
    desk: CodexDesk,
}

impl Bench {
    fn new(name: &str) -> Self {
        let place = Place::new(name);
        let root = place.0.join("root");
        let desk =
            CodexDesk::with_profile(place.profile(), &root, Supervision::ExecutionUnit).unwrap();
        Self { place, desk }
    }

    fn start(&self, spec: LaunchSpec) -> Result<(), String> {
        let opts = Opts {
            prompt: None,
            ..Opts::default()
        };
        let mut launcher = launcher(&opts);
        launcher.executor = Arc::new(self.desk.executor());
        let mut runtime = runtime_for(&launcher, &Arc::default(), &Arc::default(), &opts);
        let started = start_ready(&mut runtime as &mut dyn AgentRuntime, spec);
        started.map(|_| ()).map_err(|error| error.to_string())
    }
}

/// 予約の前の検査は `config.toml` を見ない。起こせるのは、この起動のものを書いた後だけ。
#[test]
fn the_config_is_written_after_the_examination() {
    let b = Bench::new("desk-order");
    let spec = b.place.spec();
    b.desk.examine(&spec).unwrap();
    assert!(b.start(spec.clone()).is_err());
    b.desk.configure(&spec).unwrap();
    b.start(spec.clone()).unwrap();
    // 途中で落ちて残った書きかけは、次の検査にも、書き直しにも当たらない。
    b.place.put("root/config.toml.tmp", "書きかけ");
    b.desk.examine(&spec).unwrap();
    // 前の会話の作業フォルダは残さない。
    let mut other = b.place.spec();
    other.cwd = b.place.0.join("other");
    fs::create_dir(&other.cwd).unwrap();
    b.desk.configure(&other).unwrap();
    assert!(!b.place.0.join("root/config.toml.tmp").exists());
    b.start(other).unwrap();
    assert!(b.start(spec).is_err());
}

/// 確認なしで動く入口になるもの、入れ替わった実行ファイル、足りない確認は、予約の前に断る。
#[test]
fn an_unsafe_start_is_refused_before_the_reservation() {
    for name in [
        "root/default/rules/x",
        "work/.codex/x",
        "root/default-home/.agents/x",
    ] {
        let b = Bench::new("desk-unsafe");
        b.place.put(name, "x");
        let denied = b.desk.examine(&b.place.spec()).unwrap_err();
        assert_eq!(denied.why, E::ApprovalPolicyRejected, "{name}");
        // 直すものが分かるように、置き場所と名前を出す。
        let shown = denied.to_string();
        assert!(!denied.inputs.is_empty(), "{name}: {shown}");
        assert!(
            shown.contains("approval_policy_rejected、") && shown.contains("置いてよいと"),
            "{name}: {shown}"
        );
    }
    let b = Bench::new("desk-many");
    for n in 0..900 {
        b.place.put(&format!("root/default/x{n}"), "x");
    }
    let shown = b.desk.examine(&b.place.spec()).unwrap_err().to_string();
    assert!(
        shown.contains("ほか 895 件") && shown.len() < 1000,
        "{shown}"
    );
    let b = Bench::new("desk-swapped");
    b.place.put("codex", "別の中身");
    let denied = b.desk.examine(&b.place.spec()).unwrap_err();
    assert_eq!(
        (denied.why, denied.inputs),
        (E::BinaryUnverified, Vec::new())
    );

    let place = Place::new("desk-unisolated");
    let profile = CodexProfile {
        host_isolation: Some(Arc::new(StubIsolation(false))),
        ..place.profile()
    };
    let root = place.0.join("root");
    let desk = CodexDesk::with_profile(profile, &root, Supervision::ExecutionUnit).unwrap();
    let denied = desk.examine(&place.spec()).unwrap_err();
    assert_eq!(denied.why, E::HostIsolationUnverified);
}

/// 検査の後に増えたものは、起こすときに断る。
#[test]
fn a_change_after_the_examination_is_refused_at_the_start() {
    let b = Bench::new("desk-changed");
    let spec = b.place.spec();
    b.desk.examine(&spec).unwrap();
    b.place.put("work/.codex/config.toml", "x");
    b.desk.configure(&spec).unwrap();
    let error = b.start(spec).unwrap_err();
    assert!(error.contains("approval_policy_rejected"), "{error}");
}

/// 先に残す記録は、起こした後と同じ形で、まだ動いていない。
#[test]
fn the_record_before_the_start_has_no_process() {
    let b = Bench::new("desk-record");
    let id = SessionId("s".into());
    let record = b
        .desk
        .record(&b.place.spec(), id.clone(), HostId("h".into()));
    assert_eq!((record.id, record.host.0.as_str()), (id, "h"));
    assert_eq!(
        (record.provider, record.state),
        (Provider::Codex, SessionState::Working)
    );
    let pid = match record.ownership {
        deck_api::Ownership::Owned(process) => process.pid,
        other => panic!("{other:?}"),
    };
    assert_eq!(pid, 0);
}
