//! 確認を使わない版の Codex（#90）。権限の型で縛り、確認を求めてきたら断る。

#![cfg(unix)]

mod codex_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use codex_support::{Harness, KNOWN, Opts, Place, SettingsHook, StubIsolation, work};
use deck_agent::{
    AgentRuntime, ApprovalChoice, ApprovalPolicy, Approvals, CodexAppServerExecutor, CodexDesk,
    CodexProfile, CodexRefusal, Executor, ExecutorSignal, HostIsolationCheck, KnownVersion,
    LaunchKind, LaunchPreparationRequest, PermissionProfile, Setting, Supervision,
};
use deck_api::SessionState;
use serde_json::{Value, json};

const PROFILE: PermissionProfile = PermissionProfile {
    select: ("default_permissions", "deck"),
    extends: ("permissions.deck.extends", ":workspace"),
    network: ("permissions.deck.network.enabled", Setting::Bool(false)),
    deny: ("permissions.deck.filesystem", Setting::Text("deny")),
    active: &[("/activePermissionProfile/id", Setting::Text("deck"))],
};

/// 仮の版。項目の名前と形は、固定した版で確かめたものではない。
static NEVER: [KnownVersion; 1] = [KnownVersion {
    settings: &[
        ("features.hooks", Setting::Bool(false)),
        ("mcp_servers", Setting::EmptyTable),
    ],
    approvals: Approvals::Never(PROFILE),
    ..KNOWN[0]
}];

/// 効いている型を応答で確かめる方法が、まだ書かれていない版。
static UNCHECKED: [KnownVersion; 1] = [KnownVersion {
    approvals: Approvals::Never(PermissionProfile {
        active: &[],
        ..PROFILE
    }),
    ..NEVER[0]
}];

fn profile(name: &str) -> CodexProfile {
    let place = Place::new(name);
    place.configure(&NEVER[0], work());
    CodexProfile {
        known_versions: &NEVER,
        approval_policy: ApprovalPolicy::Never,
        ..place.profile()
    }
}

/// 決めたとおりに答える相手。`change` で、`config/read` の応答を書き換える。
fn opts(name: &str, change: impl Fn(&mut Value) + Send + Sync + 'static) -> Opts {
    let profile = profile(name);
    let dirs = profile.dirs.clone().unwrap();
    let settings: SettingsHook = Arc::new(move |method, _, result| {
        if method != "config/read" {
            return;
        }
        let config = &mut result["config"];
        config["approval_policy"] = json!("never");
        config["default_permissions"] = json!("deck");
        config["permissions"] = json!({ "deck": {
            "extends": ":workspace",
            "description": null,
            "network": { "enabled": false },
            "filesystem": {
                dirs.codex_home.to_str().unwrap(): "deny",
                dirs.home.to_str().unwrap(): "deny",
            },
        } });
        change(config);
    });
    let mut opts = Opts {
        profile,
        ..Opts::default()
    };
    opts.script.settings = settings;
    opts.script.policy = Some("never".into());
    opts.script.sandbox = None;
    opts.script.permissions = Some(json!({ "id": "deck" }));
    opts
}

fn start(name: &str) -> Harness {
    Harness::try_new(opts(name, |_| {})).unwrap()
}

#[test]
fn the_profile_replaces_the_sandbox() {
    let h = start("never-start");
    let sent = h.world().sent();
    let thread = sent.iter().find(|f| f["method"] == "thread/start").unwrap();
    assert_eq!(thread["params"]["approvalPolicy"], "never");
    assert!(thread["params"].get("sandbox").is_none(), "{thread}");

    let profile = profile("never-prepare");
    let prepare = |profile: CodexProfile| {
        let executor = CodexAppServerExecutor::new(profile);
        let spec = codex_support::spec(None);
        executor.prepare_launch(&LaunchPreparationRequest {
            spec: &spec,
            kind: LaunchKind::Start,
            supervision: Supervision::ExecutionUnit,
            inputs: executor.inspect_launch(&spec),
            resume: None,
        })
    };
    let prepared = prepare(profile.clone()).unwrap();
    assert_eq!(prepared.approval_policy, Some(ApprovalPolicy::Never));
    assert_eq!(prepared.sandbox, None);
    // 版の行と違う方針では起こさない。
    let asks = CodexProfile {
        approval_policy: ApprovalPolicy::OnRequest,
        ..profile
    };
    assert!(prepare(asks).is_err());
}

/// サービスの口は、版の行に合わせて方針を選び、その行の `config.toml` を書く。
#[test]
fn the_desk_follows_the_version() {
    let place = Place::new("never-desk");
    let isolation: Arc<dyn HostIsolationCheck> = Arc::new(StubIsolation(true));
    let profile = CodexProfile {
        known_versions: &NEVER,
        host_isolation: Some(isolation),
        ..place.profile()
    };
    let root = place.0.join("root");
    let desk = CodexDesk::with_profile(profile, &root, Supervision::ExecutionUnit).unwrap();
    let spec = place.spec();
    desk.configure(&spec).unwrap();
    desk.examine(&spec).unwrap();
    let config = std::fs::read_to_string(desk.codex_home().join("config.toml")).unwrap();
    let hidden = format!(
        "filesystem.{:?} = \"deny\"",
        desk.codex_home().to_str().unwrap()
    );
    assert!(config.contains(&hidden), "{config}");
    let limit = desk.permission_limit();
    assert_eq!(limit["approval_policy"], "never");
    assert_eq!(limit["permissions"]["deny"], json!(["CODEX_HOME", "HOME"]));
    assert!(limit.get("sandbox").is_none());
}

/// 模様と読まれ得る道のりでは、わけを出して使わず、フォルダも作らない。
#[test]
fn a_folder_that_reads_as_a_pattern_is_refused() {
    let place = Place::new("never-pattern");
    let profile = |known_versions| CodexProfile {
        known_versions,
        ..place.profile()
    };
    let root = place.0.join("data[1]");
    let open = |known| CodexDesk::with_profile(profile(known), &root, Supervision::ExecutionUnit);
    let why = open(&NEVER).unwrap_err();
    assert_eq!(why, CodexRefusal::FolderName);
    assert!(!why.to_string().contains("data[1]"), "{why}");
    assert!(!root.exists());
    // 道のりを書かない版では、今までどおり。
    open(&KNOWN).unwrap();
}

/// 書いたとおりに効いていなければ、最初の発言を渡さない。
#[test]
fn a_profile_that_is_not_in_force_is_refused() {
    type Change = fn(&mut Value);
    let changes: [(&str, Change); 13] = [
        ("方針", |c| c["approval_policy"] = json!("on-request")),
        ("選んだ型", |c| {
            c["default_permissions"] = json!(":danger-full-access");
        }),
        ("型がない", |c| c["permissions"] = Value::Null),
        ("元の型", |c| {
            c["permissions"]["deck"]["extends"] = json!(":danger-full-access");
        }),
        ("通信", |c| {
            c["permissions"]["deck"]["network"]["enabled"] = json!(true);
        }),
        ("通信の追加", |c| {
            c["permissions"]["deck"]["network"]["domains"] = json!({ "*": "allow" });
        }),
        ("見せない所がない", |c| {
            c["permissions"]["deck"]["filesystem"] = Value::Null;
        }),
        ("HOME が抜けた", |c| {
            let table = c["permissions"]["deck"]["filesystem"].as_object_mut();
            table.unwrap().retain(|dir, _| dir.ends_with("codex-home"));
        }),
        ("読めるだけ", |c| {
            let table = c["permissions"]["deck"]["filesystem"].as_object_mut();
            table.unwrap().values_mut().for_each(|v| *v = json!("read"));
        }),
        ("書ける所の追加", |c| {
            c["permissions"]["deck"]["filesystem"]["/"] = json!("write");
        }),
        ("古い sandbox", |c| {
            c["sandbox_mode"] = json!("danger-full-access");
        }),
        ("古い sandbox の細目", |c| {
            c["sandbox_workspace_write"] = json!({ "network_access": true });
        }),
        ("設定の組", |c| c["profile"] = json!("work")),
    ];
    for (n, (what, change)) in changes.into_iter().enumerate() {
        let opts = opts(&format!("never-config-{n}"), change);
        assert!(Harness::try_new(opts).is_err(), "{what}");
    }

    let refused = |what: &str, change: fn(&mut Opts)| {
        let mut opts = opts("never-thread", |_| {});
        change(&mut opts);
        assert!(Harness::try_new(opts).is_err(), "{what}");
    };
    refused("応答に型がない", |o| o.script.permissions = None);
    refused("応答の型が違う", |o| {
        o.script.permissions = Some(json!({ "id": ":danger-full-access" }));
    });
    refused("応答の方針が違う", |o| {
        o.script.policy = Some("on-request".into());
    });
    // 仮の版の作業フォルダの中と外。欠けた欄は、`/tmp` などへ書けるとみなして断る。
    let workspace = |roots: Value| {
        json!({ "type": "workspaceWrite", "networkAccess": false, "writableRoots": roots,
            "excludeSlashTmp": true, "excludeTmpdirEnvVar": true })
    };
    let mut tmp_writable = workspace(json!([]));
    tmp_writable["excludeSlashTmp"] = json!(false);
    let sandboxes = [
        (json!({ "type": "dangerFullAccess" }), false),
        (
            json!({ "type": "workspaceWrite", "networkAccess": true }),
            false,
        ),
        (
            json!({ "type": "externalSandbox", "networkAccess": false }),
            false,
        ),
        (json!("read-only"), false),
        (workspace(json!(["/"])), false),
        (tmp_writable, false),
        (
            json!({ "type": "workspaceWrite", "networkAccess": false }),
            false,
        ),
        (workspace(json!([])), true),
    ];
    for (sandbox, ok) in sandboxes {
        let mut opts = opts("never-sandbox", |_| {});
        opts.script.sandbox_raw = Some(sandbox.clone());
        assert_eq!(Harness::try_new(opts).is_ok(), ok, "{sandbox}");
    }
    refused("確かめ方がない版", |o| {
        o.profile.known_versions = &UNCHECKED;
    });
}

const ASKED: &str = "Codex が、使わないはずの確認や質問を繰り返した";

fn until_failed(h: &mut Harness) -> Vec<String> {
    let mut why = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.last_state() != Some(SessionState::Failed) {
        assert!(Instant::now() < deadline, "終わらない");
        h.drain();
        for signal in h.runtime.drain_signals() {
            if let ExecutorSignal::Broken { reason, .. } = signal {
                why.push(reason);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    why
}

/// 確認は、だれにも見せずに断る。3回で終わらせる。
#[test]
fn an_uninvited_question_is_declined_and_the_third_ends_it() {
    let mut h = start("never-ask");
    h.command_request(json!(71), "ls", work(), None);
    // 別の thread（下請けなど）のものも同じ。
    h.world().push_json(json!({
        "id": "other", "method": "item/fileChange/requestApproval",
        "params": { "threadId": "th9", "turnId": "tu9", "itemId": "it9" },
    }));
    // 書くのは別のスレッドなので、届くまで待つ。
    h.wait_until("2つの返事", |h| h.world().decisions().len() == 2);
    let declined = |id: Value| (id, "decline".to_string());
    assert_eq!(
        h.world().decisions(),
        [declined(json!(71)), declined(json!("other"))]
    );
    assert!(h.cards().is_empty());
    assert_eq!(h.last_state(), Some(SessionState::Working));
    assert_eq!(h.world().count_method("turn/interrupt"), 0);
    // 番号を当てても、答える相手はいない。
    for request in ["71", "cx-1-1"] {
        let answer = h.answer(request, "", ApprovalChoice::AllowOnce);
        assert!(h.runtime.answer_approval(answer).is_err());
        let expiry = h.expiry(request, "");
        assert!(h.runtime.expire_approval(expiry).is_err());
    }

    h.command_request(json!(72), "ls", work(), None);
    let why = until_failed(&mut h);
    assert_eq!(why, [ASKED]);
    assert!(h.cards().is_empty());
    let decisions = h.world().decisions();
    assert!(decisions.iter().all(|(_, said)| said == "decline"));
}

/// 断る答えを受け付けない確認と、権限を広げる要求では、ターンを止める。どれも数える。
#[test]
fn a_question_that_cannot_be_declined_stops_the_turn() {
    // 中断の期限で終わったのと、見分けられるようにする。
    let opts = Opts {
        interrupt_timeout: Duration::from_secs(30),
        ..opts("never-odd", |_| {})
    };
    let mut h = Harness::try_new(opts).unwrap();
    h.command_request(json!(1), "ls", work(), Some(json!(["accept", "cancel"])));
    h.wait_until("1つ目の返事", |h| !h.world().decisions().is_empty());
    assert_eq!(h.world().decisions(), [(json!(1), "cancel".to_string())]);
    assert_eq!(h.world().count_method("turn/interrupt"), 0);
    h.command_request(json!(2), "ls", work(), Some(json!(["accept"])));
    h.wait_until("中断", |h| h.world().count_method("turn/interrupt") == 1);
    let refused = |frame: &Value| frame["id"] == 2 && frame.get("error").is_some();
    assert!(h.world().sent().iter().any(refused));
    h.world().push_json(json!({
        "id": 3, "method": "item/permissions/requestApproval",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "it1" },
    }));
    // 最後の返事は、書く前に片付けることがある。
    assert_eq!(until_failed(&mut h), [ASKED]);
    assert_eq!(h.world().decisions().len(), 1);
}
