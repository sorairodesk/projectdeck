//! bot の停止・再開を、Deck の画面を開いている人として送る要求の確認（#773）。

use axum::extract::ConnectInfo;
use deck_api::{BOT_CONTROL_SCREEN, SCHEDULES_SCREEN, SCREEN_HEADER, TOKEN_COOKIE};
use deck_service::{ApiToken, ClientAddr, TailscaleIdentity};

use crate::common::*;

const PATH: &str = "/v2/bot-control";
const HOST: &str = "127.0.0.1:18767";
const ALICE: &str = "alice@example.com";

fn token() -> String {
    "0123456789abcdef".repeat(4)
}

/// トークンと Tailscale の利用者（alice）の両方を許す Deck。
fn guarded() -> Harness {
    let h = harness();
    h.service
        .enable_api_token(ApiToken::new(&token()).unwrap())
        .unwrap();
    h.service
        .enable_tailscale_identity(TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    h
}

/// 要求に付ける見出し。
type Headers = Vec<(&'static str, String)>;

fn tailscale() -> Headers {
    vec![("tailscale-user-login", ALICE.into())]
}

fn cookie() -> Headers {
    vec![("cookie", format!("{TOKEN_COOKIE}={}", token()))]
}

/// 画面が付ける見出し（印と、書き込みの `Origin`）。
fn screen() -> Headers {
    vec![
        (SCREEN_HEADER, BOT_CONTROL_SCREEN.into()),
        ("origin", format!("http://{HOST}")),
    ]
}

async fn request(h: &Harness, method: &str, headers: Headers, body: Body) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(PATH)
        .header(header::HOST, HOST);
    if method == "POST" {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(ClientAddr::relayed(
            "127.0.0.1:40000".parse().unwrap(),
            "127.0.0.1:50000".parse().unwrap(),
        )));
    h.raw(request).await
}

async fn post(h: &Harness, headers: Headers, command: &BotControlCommand) -> Response {
    let body = Body::from(serde_json::to_vec(command).unwrap());
    request(h, "POST", headers, body).await
}

async fn status(h: &Harness, headers: Headers) -> BotControlStatus {
    read(request(h, "GET", headers, Body::empty()).await).await
}

fn settled(h: &Harness) -> BotControlStatus {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status = h.service.bot_status().unwrap();
        if status.phase != BotPhase::Pausing {
            return status;
        }
        assert!(std::time::Instant::now() < deadline, "Paused にならない");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn a_person_at_the_screen_stops_and_resumes_the_bot() {
    for (who, label) in [
        (cookie(), "owner:deck"),
        (tailscale(), "owner:alice@example.com"),
    ] {
        let h = guarded();
        let as_person = || [who.clone(), screen()].concat();
        let running = status(&h, as_person()).await;
        assert_eq!(running.read_only, None);

        let pause = running.command(BotOperation::Pause, "p1".into(), None);
        let pausing: BotControlResponse = read(post(&h, as_person(), &pause).await).await;
        assert_eq!(pausing.status.phase, BotPhase::Pausing);
        assert_eq!(pausing.status.actor.as_deref(), Some(label));
        assert_eq!(pausing.status.origin.as_deref(), Some("web"));
        // 同じ要求を送り直しても、止めるのは1度だけ。
        let again: BotControlResponse = read(post(&h, as_person(), &pause).await).await;
        assert_eq!(again.status, pausing.status);

        let resume = settled(&h).command(BotOperation::Resume, "r1".into(), None);
        let resumed: BotControlResponse = read(post(&h, as_person(), &resume).await).await;
        assert_eq!(resumed.status.phase, BotPhase::Running);
    }
}

/// 終わらない bot の作業があって止まりきらないとき、画面の人は停止を取り消せる。
#[tokio::test]
async fn a_person_at_the_screen_cancels_a_stop_that_does_not_finish() {
    use deck_agent::{
        ExitProof, FakeSupervisor, Observation, Registration, StartedBy, StopPort, Supervision,
        scope_digest,
    };
    for who in [cookie(), tailscale()] {
        let h = guarded();
        let supervisor = FakeSupervisor::alive();
        let port = StopPort::new(0);
        port.register(Registration {
            execution_id: "run-1".into(),
            role: "work".into(),
            started_by: StartedBy::Bot,
            bot_work: true,
            scope_digest: scope_digest(&["run-1"]),
            supervision: Supervision::ExecutionUnit,
            supervisor: supervisor.clone(),
        })
        .unwrap();
        h.service.set_bot_stop_port(port);
        let as_person = || [who.clone(), screen()].concat();
        let pause = status(&h, as_person())
            .await
            .command(BotOperation::Pause, "p1".into(), None);
        let _: BotControlResponse = read(post(&h, as_person(), &pause).await).await;
        // 妨げている作業が見つかるまで待つ（そのあとは状態が動かない）。
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let pausing = loop {
            let now = status(&h, as_person()).await;
            assert_eq!(now.phase, BotPhase::Pausing);
            if now.blocking().next().is_some() {
                break now;
            }
            assert!(std::time::Instant::now() < deadline, "項目ができない");
            std::thread::sleep(Duration::from_millis(20));
        };
        let cancel = pausing.command(BotOperation::CancelPause, "c1".into(), None);
        let cancelled: BotControlResponse = read(post(&h, as_person(), &cancel).await).await;
        assert_eq!(cancelled.status.phase, BotPhase::Running);
        assert_eq!(cancelled.status.held_scopes(), pausing.cancel_scopes());

        // 残った保護は、その作業が動いている間は解けず、終わったら解ける。
        let held = cancelled.status;
        let item = held.unresolved[0].item_id.clone().unwrap();
        let release = |now: &BotControlStatus, id: &str| {
            now.release_command(&item, id.into(), "会話が終わったのを見た".into())
                .unwrap()
        };
        let refused = post(&h, as_person(), &release(&held, "h1")).await;
        error(refused, ApiErrorKind::Conflict).await;
        supervisor.set_observation(Observation::ExitedAndReaped(ExitProof {
            process_group: 1,
            descendants_gone: true,
            never_launched: false,
        }));
        let released: BotControlResponse =
            read(post(&h, as_person(), &release(&held, "h2")).await).await;
        assert!(released.status.unresolved.is_empty());
        assert!(released.status.held_scopes().is_empty());
    }
}

/// Tailscale の見出しだけでは所有者にならない。画面の印が欠けた・違う・重なったもの、`Authorization` の付いた
/// もの、別のオリジンのものは、止められない。
#[tokio::test]
async fn a_tailscale_request_without_the_marks_of_the_screen_is_refused() {
    let h = guarded();
    let origin = |value: &str| ("origin", value.to_owned());
    let mark = |value: &str| (SCREEN_HEADER, value.to_owned());
    let same = format!("http://{HOST}");
    let cases: Vec<(&str, Headers)> = vec![
        ("印がない", vec![]),
        ("Origin だけ", vec![origin(&same)]),
        ("印だけ", vec![mark(BOT_CONTROL_SCREEN)]),
        ("別の画面の印", vec![mark(SCHEDULES_SCREEN), origin(&same)]),
        (
            "印が2つ",
            vec![
                mark(BOT_CONTROL_SCREEN),
                mark(BOT_CONTROL_SCREEN),
                origin(&same),
            ],
        ),
        (
            "正しくない Authorization",
            vec![
                mark(BOT_CONTROL_SCREEN),
                origin(&same),
                ("authorization", "Bearer wrong".into()),
            ],
        ),
    ];
    for (n, (what, extra)) in cases.into_iter().enumerate() {
        let pause =
            h.service
                .bot_status()
                .unwrap()
                .command(BotOperation::Pause, format!("p{n}"), None);
        let refused = post(&h, [tailscale(), extra].concat(), &pause).await;
        // 運用管理者として扱われ、権限（grant）がないので断られる。
        let refused = error(refused, ApiErrorKind::Forbidden).await;
        assert!(refused.message.contains("grant"), "{what}: {refused:?}");
        assert!(h.service.bot_running(), "{what}");
    }
    let elsewhere = vec![mark(BOT_CONTROL_SCREEN), origin("http://elsewhere.example")];
    let pause = h
        .service
        .bot_status()
        .unwrap()
        .command(BotOperation::Pause, "x".into(), None);
    for who in [tailscale(), cookie()] {
        let refused = post(&h, [who, elsewhere.clone()].concat(), &pause).await;
        assert!(refused.status().is_client_error());
        assert!(h.service.bot_running());
    }
}

/// 画面の印は偽れるので、Tailscale の利用者が画面からできるのは、画面が出すものだけ。
#[tokio::test]
async fn a_tailscale_person_gets_only_what_the_screen_offers() {
    let h = guarded();
    let as_person = || [tailscale(), screen()].concat();
    let with = |op| BotControlCommand::new(op, format!("{op:?}"), 0);
    let grant = BotControlCommand {
        subject: Some(ALICE.into()),
        grant_operation: Some("pause".into()),
        ..with(BotOperation::IssueGrant)
    };
    let release = BotControlCommand {
        hold_id: Some("item-1".into()),
        evidence_ref: Some("見た".into()),
        ..with(BotOperation::ResolveLocalHold)
    };
    let close = BotControlCommand {
        operation_id: Some("op-1".into()),
        ..with(BotOperation::ResolveHandoff)
    };
    // 画面を開いていれば、相手を探すところまで進む（ここにはない）。画面の印がなければ、所有者として扱わない。
    for offered in [&release, &close] {
        error(post(&h, as_person(), offered).await, ApiErrorKind::NotFound).await;
        let refused = post(&h, tailscale(), offered).await;
        error(refused, ApiErrorKind::Forbidden).await;
    }
    // 承認を使う回収は、画面にない。
    let recover = BotControlCommand {
        approval_id: Some("approval-1".into()),
        ..close
    };
    // 引き渡しを伴う停止は、画面からは解放も再開もできないので、始めさせない。
    let hand_over = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![BotScope {
            kind: BotScopeKind::InstanceAll,
            repo: None,
            partition: None,
        }],
        ..with(BotOperation::Pause)
    };
    for refused in [
        grant,
        hand_over,
        recover,
        with(BotOperation::RetireLocalHold),
        with(BotOperation::ReleaseHandoff),
        with(BotOperation::ForceInterrupt),
        with(BotOperation::ForceTerminate),
        with(BotOperation::IssueApproval),
        with(BotOperation::RevokeGrant),
        with(BotOperation::IssueReadDelegation),
    ] {
        error(
            post(&h, as_person(), &refused).await,
            ApiErrorKind::Forbidden,
        )
        .await;
    }
    assert_eq!(h.service.bot_status().unwrap().revision, 0);
}

/// トークンのない Deck は、だれでも届くので、画面からも止められない。わけは画面として読んだときだけ付く。
#[tokio::test]
async fn a_deck_without_a_token_says_why_the_screen_cannot_stop_the_bot() {
    let h = harness();
    let seen = status(&h, screen()).await;
    assert!(seen.read_only.unwrap().contains("トークンがない"));
    let pause = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Without),
        ..BotControlCommand::new(BotOperation::Pause, "p1".into(), 0)
    };
    error(post(&h, screen(), &pause).await, ApiErrorKind::Forbidden).await;
    assert!(h.service.bot_running());
}

/// 押せないわけは、画面の印を付けて読んだときだけ付く。CLI とほかの読み手には付かない。
#[tokio::test]
async fn read_only_is_told_only_to_the_screen() {
    let h = guarded();
    let mark = |value: &str| vec![(SCREEN_HEADER, value.to_owned())];
    let bearer = vec![("authorization", format!("Bearer {}", token()))];
    // 読むだけの要求には、ブラウザは `Origin` を付けない。
    for (headers, expected) in [
        ([cookie(), mark(BOT_CONTROL_SCREEN)].concat(), false),
        ([tailscale(), mark(BOT_CONTROL_SCREEN)].concat(), false),
        ([tailscale(), mark(SCHEDULES_SCREEN)].concat(), true),
        ([bearer.clone(), mark(BOT_CONTROL_SCREEN)].concat(), true),
        (bearer, false),
        (tailscale(), false),
    ] {
        let shown = format!("{headers:?}");
        let seen = status(&h, headers).await;
        assert_eq!(seen.read_only.is_some(), expected, "{shown}");
    }
}

/// 止めたのがどこからかは、確かめられた分だけを書く。
#[tokio::test]
async fn the_origin_is_web_only_for_a_person_at_the_screen() {
    let bearer = || vec![("authorization", format!("Bearer {}", token()))];
    for (headers, expected) in [
        ([cookie(), screen()].concat(), "web"),
        (cookie(), "api"),
        (bearer(), "api"),
        ([bearer(), screen()].concat(), "api"),
        (
            [bearer(), vec![("x-deck-client", "cli".into())]].concat(),
            "cli",
        ),
    ] {
        let h = guarded();
        let shown = format!("{headers:?}");
        let pause = h
            .service
            .bot_status()
            .unwrap()
            .command(BotOperation::Pause, "p1".into(), None);
        let paused: BotControlResponse = read(post(&h, headers, &pause).await).await;
        assert_eq!(paused.status.origin.as_deref(), Some(expected), "{shown}");
        assert_eq!(paused.status.actor.as_deref(), Some("owner:deck"));
    }
}
