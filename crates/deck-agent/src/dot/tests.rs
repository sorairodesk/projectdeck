use std::path::PathBuf;

use deck_api::{
    AgentSession, ConversationMessage, Freshness, HostId, OwnedProcess, Ownership, Provider,
    SessionRole, TextBlock, TurnFinished, Usage,
};

use super::*;
use crate::SshKeys;
use crate::fake::{FakeAgentRuntime, RuntimeCall};
use crate::testing::TempDir;

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_796_000_000 + secs).unwrap()
}

fn resume(_: &SessionId) -> ResumeInfo {
    ResumeInfo {
        first_seq: 7,
        prior_usage: None,
        host: None,
    }
}

struct Harness {
    dir: TempDir,
    runtime: FakeAgentRuntime,
    dot: Dot,
}

fn dot_at(dir: &TempDir, state: DotState) -> Dot {
    Dot::new(
        state,
        DotFiles::new(dir.path().join("global")),
        DotLaunch {
            model: "opus".into(),
            model_source: None,
            role_model_saved: false,
            effort: None,
            instructions: "指示".into(),
            append_files: Vec::new(),
            mcp_config: Some("{}".into()),
            add_dirs: vec![PathBuf::from("/repo")],
            host: None,
            remote: None,
            wait_ports: Vec::new(),
            env: vec![("GH_CONFIG_DIR".into(), "/deck-gh".into())],
        },
        DotPolicy {
            on_tokens: 100,
            every_secs: 86_400,
            retry_secs: 3_600,
            handoff_timeout_secs: 300,
        },
    )
}

fn harness() -> Harness {
    let dir = TempDir::new();
    let dot = dot_at(&dir, DotState::default());
    Harness {
        dir,
        runtime: FakeAgentRuntime::default(),
        dot,
    }
}

impl Harness {
    fn send(&mut self, now: i64) -> Result<DotSent, DotError> {
        self.dot.send(&mut self.runtime, "相談", at(now), &resume)
    }

    fn tick(&mut self, now: i64) {
        self.dot.tick(&mut self.runtime, at(now), &resume).unwrap();
    }

    fn session(&self) -> SessionId {
        self.dot.state().session.clone().expect("セッションがある")
    }

    fn state_event(&mut self, state: SessionState, tokens: Option<u32>, now: i64) {
        let session = AgentSession {
            id: self.session(),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Coordinator),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("h".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: tokens,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        };
        self.dot
            .observe(&DeckEvent::SessionUpdated(session), at(now));
    }

    fn reply(&mut self, turn: &str, text: &str, now: i64) {
        let message = ConversationMessage {
            attachments: Vec::new(),
            session: self.session(),
            seq: 2,
            role: MessageRole::Assistant,
            blocks: vec![ContentBlock::Text(TextBlock { text: text.into() })],
            at: at(now),
            turn_id: Some(TurnId(turn.into())),
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: None,
        };
        self.dot
            .observe(&DeckEvent::MessageAppended(message), at(now));
    }

    fn finish(&mut self, turn: &str, is_error: bool, now: i64) {
        let done = TurnFinished {
            session: self.session(),
            turn_id: Some(TurnId(turn.into())),
            is_error,
            stop_reason: None,
            duration_ms: 1,
            usage: Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            },
            models: Vec::new(),
        };
        self.dot.observe(&DeckEvent::TurnFinished(done), at(now));
        self.state_event(SessionState::Idle, None, now);
    }

    /// 利用者の1ターンが終わり、コンテキストが `tokens` になった状態にする。
    fn talk(&mut self, tokens: u32, now: i64) -> SessionId {
        let sent = self.send(now).unwrap();
        let turn = sent.outcome.turn_id.unwrap().0;
        self.state_event(SessionState::Working, Some(tokens), now);
        self.finish(&turn, false, now);
        sent.session
    }

    fn started(&self) -> Vec<&LaunchSpec> {
        self.runtime
            .calls
            .iter()
            .filter_map(|call| match call {
                RuntimeCall::Start(spec) => Some(spec),
                _ => None,
            })
            .collect()
    }

    fn sent_texts(&self) -> Vec<&str> {
        self.runtime
            .calls
            .iter()
            .filter_map(|call| match call {
                RuntimeCall::Send { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

const HANDOFF_REPLY: &str = r#"書きました。
```deck-handoff
{"purpose":["段1を作る"],"decided":["squash merge"],"done":[],"open":["レビュー"],
 "changes":[],"verification":["cargo test は通った"],"policies":[],"unknowns":["CI"],
 "memory":[{"kind":"rule","text":"develop へ直接 push しない","source":"利用者"}]}
```
"#;

#[test]
fn first_send_starts_an_opus_session_with_read_only_setup() {
    let mut h = harness();
    let sent = h.send(0).unwrap();
    let spec = h.started()[0].clone();
    assert_eq!(spec.role, SessionRole::Coordinator);
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.start, StartFrom::New);
    assert_eq!(spec.add_dirs, [PathBuf::from("/repo")]);
    assert_eq!(
        spec.env,
        [("GH_CONFIG_DIR".to_string(), "/deck-gh".to_string())]
    );
    assert!(spec.system_prompt_files[0].ends_with("system-prompt.md"));
    assert_eq!(spec.system_prompt_files.len(), 1, "追記がなければ本文だけ");
    assert_eq!(
        h.dot.take_notes(),
        [DotNote::Started {
            generation: 0,
            session: sent.session.clone()
        }]
    );
    // 動いている間は同じプロセスに送る。
    h.send(1).unwrap();
    assert_eq!(h.started().len(), 1);
}

#[test]
fn hands_off_when_context_exceeds_threshold_then_starts_fresh_with_memory() {
    let mut h = harness();
    let first = h.talk(100, 0);
    h.tick(1);
    assert!(!h.dot.handing_off(), "しきい値ちょうどは超えていない");
    h.talk(101, 2);
    h.dot.take_notes();

    h.tick(3);
    assert!(h.dot.handing_off());
    assert_eq!(h.sent_texts().last(), Some(&HANDOFF_PROMPT));
    assert_eq!(h.send(4), Err(DotError::HandingOff));
    // 返答を待つ間は、重ねて引き継がない。
    h.tick(5);
    assert_eq!(
        h.sent_texts()
            .iter()
            .filter(|text| **text == HANDOFF_PROMPT)
            .count(),
        1
    );

    h.reply("fake-turn-3", HANDOFF_REPLY, 6);
    h.finish("fake-turn-3", false, 6);
    h.tick(7);
    assert!(!h.dot.handing_off());
    assert_eq!(h.dot.state().session, None);
    assert_eq!(h.dot.state().generation, 1);
    assert_eq!(h.dot.state().last_handoff_at, Some(at(7)));
    assert!(h.runtime.calls.contains(&RuntimeCall::Close(first.clone())));
    assert!(h.runtime.live_sessions().is_empty());
    let file = h.dot.state().last_handoff_file.clone().unwrap();
    assert_eq!(
        h.dot.take_notes(),
        [DotNote::Ended {
            session: first.clone(),
            reason: Some(HandoffReason::Tokens),
            handoff_file: Some(file.clone())
        }]
    );
    let handoff = h.dot.files().read_handoff(&file).unwrap().unwrap();
    assert_eq!(handoff.verification, ["cargo test は通った"]);
    assert_eq!(
        h.dot.files().memory().unwrap()[0].source.as_deref(),
        Some("利用者")
    );

    // サービスを再起動しても、保存した状態と記憶で次のセッションが続ける。
    let state = h.dot.state().clone();
    h.dot = dot_at(&h.dir, state);
    let next = h.send(8).unwrap();
    assert_ne!(next.session, first);
    let spec = *h.started().last().unwrap();
    assert_eq!(spec.start, StartFrom::New);
    let prompt = std::fs::read_to_string(&spec.system_prompt_files[0]).unwrap();
    for part in [
        "指示",
        "develop へ直接 push しない",
        "段1を作る",
        "cargo test は通った",
    ] {
        assert!(prompt.contains(part), "{prompt}");
    }
}

/// 見送った案とわけ（#987）は省ける。書けば引き継ぎに残り、次のセッションの最初の指示に出る。
#[test]
fn rejected_ideas_reach_the_next_session() {
    assert!(HANDOFF_PROMPT.contains(r#""rejected":["#), "書き方を頼む");
    let with = HANDOFF_REPLY.replace(
        r#""unknowns":["CI"],"#,
        r#""unknowns":["CI"],"rejected":["列を足す：前の版が読めなくなる"],"#,
    );
    for (reply, shown) in [(with.as_str(), true), (HANDOFF_REPLY, false)] {
        let mut h = harness();
        h.talk(101, 0);
        h.tick(1);
        h.reply("fake-turn-2", reply, 2);
        h.finish("fake-turn-2", false, 2);
        h.tick(3);
        assert_eq!(h.dot.state().last_error, None);
        h.send(4).unwrap();
        let spec = *h.started().last().unwrap();
        let prompt = std::fs::read_to_string(&spec.system_prompt_files[0]).unwrap();
        assert!(prompt.contains("段1を作る"), "{prompt}");
        for part in ["## 見送った案とわけ", "- 列を足す：前の版が読めなくなる"]
        {
            assert_eq!(prompt.contains(part), shown, "{prompt}");
        }
    }
}

#[test]
fn hands_off_once_a_day_only_when_used_and_wakes_a_stopped_dot() {
    let mut h = harness();
    h.tick(1_000_000);
    assert!(h.runtime.calls.is_empty(), "使っていない dot は起こさない");
    let session = h.talk(10, 0);
    // 無操作などでプロセスが止まっている。
    h.runtime.close(&session).unwrap();
    h.tick(86_399);
    assert!(!h.dot.handing_off());

    h.tick(86_400);
    assert!(h.dot.handing_off());
    let spec = *h.started().last().unwrap();
    assert_eq!(spec.start, StartFrom::Resume(session.clone()));
    assert_eq!(spec.first_seq, 7);
    h.reply("fake-turn-2", HANDOFF_REPLY, 86_401);
    h.finish("fake-turn-2", false, 86_401);
    h.tick(86_402);
    assert_eq!(h.dot.state().generation, 1);
    assert!(matches!(
        h.dot.take_notes().last(),
        Some(DotNote::Ended {
            reason: Some(HandoffReason::Daily),
            ..
        })
    ));
}

#[test]
fn failed_handoff_keeps_the_old_session_and_retries_later() {
    for (reply, is_error) in [
        ("ブロックがない返答", false),
        ("```deck-handoff\n{壊れた}\n```", false),
        ("```deck-handoff\n{}\n```", false),
        (HANDOFF_REPLY, true),
    ] {
        let mut h = harness();
        let session = h.talk(101, 0);
        h.tick(1);
        h.reply("fake-turn-2", reply, 2);
        h.finish("fake-turn-2", is_error, 2);
        h.tick(3);
        assert!(!h.dot.handing_off(), "{reply}");
        assert_eq!(h.dot.state().session, Some(session.clone()));
        assert_eq!(h.dot.state().generation, 0);
        assert!(h.dot.state().last_error.is_some());
        assert_eq!(h.runtime.live_sessions(), [session]);
        h.tick(4);
        assert!(!h.dot.handing_off(), "すぐには繰り返さない");
        h.tick(3_603);
        assert!(h.dot.handing_off());
    }
}

#[test]
fn handoff_that_never_finishes_is_interrupted() {
    let mut h = harness();
    let session = h.talk(101, 0);
    h.tick(1);
    h.tick(300);
    assert!(h.dot.handing_off());
    h.tick(301);
    assert!(!h.dot.handing_off());
    assert_eq!(
        h.runtime.calls.last(),
        Some(&RuntimeCall::Interrupt(session))
    );
}

#[test]
fn generation_does_not_advance_until_the_old_process_stops() {
    let mut h = harness();
    let session = h.talk(101, 0);
    h.tick(1);
    h.reply("fake-turn-2", HANDOFF_REPLY, 2);
    h.finish("fake-turn-2", false, 2);
    h.runtime.fail_close = true;
    assert!(h.dot.tick(&mut h.runtime, at(3), &resume).is_err());
    assert!(h.dot.handing_off());
    assert_eq!(h.dot.state().session, Some(session));
    assert_eq!(h.send(4), Err(DotError::HandingOff));
    h.runtime.fail_close = false;
    h.tick(5);
    assert_eq!(h.dot.state().generation, 1);
    assert_eq!(h.dot.state().session, None);
}

#[test]
fn session_that_cannot_be_resumed_is_replaced() {
    let mut h = harness();
    let old = h.talk(10, 0);
    h.runtime.close(&old).unwrap();
    h.dot.take_notes();
    h.send(700).unwrap();
    h.state_event(SessionState::Failed, None, 701);
    // 1回の失敗（メモリ不足で止められたなど）では、同じセッションをもう一度再開する。
    assert_eq!(h.dot.state().session, Some(old.clone()));
    assert_eq!(h.send(702).unwrap().session, old);
    h.state_event(SessionState::Failed, None, 703);
    assert_eq!(h.dot.state().session, None);
    assert_eq!(
        h.dot.take_notes(),
        [DotNote::Ended {
            session: old.clone(),
            reason: None,
            handoff_file: None
        }]
    );
    assert_ne!(h.send(704).unwrap().session, old);
}

#[test]
fn moving_to_another_host_starts_a_new_session_there() {
    let mut h = harness();
    let old = h.talk(10, 0);
    h.runtime.close(&old).unwrap();
    h.dot.take_notes();
    let mac = RemoteHost {
        host: HostId("mac".into()),
        ssh: "user@host".into(),
        program: "/bin/claude".into(),
        keys: SshKeys::default(),
    };
    let mut launch = h.dot.launch().clone();
    launch.host = Some(mac.host.clone());
    launch.remote = Some(mac.clone());
    launch.wait_ports = vec![4100];
    h.dot.set_launch(launch);
    let ran_on_server = |_: &SessionId| ResumeInfo {
        first_seq: 7,
        prior_usage: None,
        host: Some(HostId("server".into())),
    };
    let sent = h
        .dot
        .send(&mut h.runtime, "相談", at(700), &ran_on_server)
        .unwrap();
    assert_ne!(sent.session, old);
    let spec = h.started().last().copied().unwrap().clone();
    assert_eq!(spec.start, StartFrom::New);
    assert_eq!(spec.remote, Some(mac));
    assert_eq!(spec.wait_ports, [4100]);
    assert_eq!(
        h.dot.take_notes(),
        [
            DotNote::Ended {
                session: old,
                reason: None,
                handoff_file: None
            },
            DotNote::Started {
                generation: 0,
                session: sent.session
            }
        ]
    );
}

#[test]
fn memory_blocks_in_replies_are_saved_at_once() {
    let mut h = harness();
    h.send(0).unwrap();
    h.reply(
        "fake-turn-1",
        "覚えます。\n```deck-memory\n- decision: iPhone を主に使う\n- unknown: 捨てる\nrule: 夜は通知しない\n```\n",
        1,
    );
    let memory = h.dot.files().memory().unwrap();
    let texts: Vec<_> = memory.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(texts, ["iPhone を主に使う", "夜は通知しない"]);
}

#[test]
fn quoting_the_instructions_saves_no_memory() {
    let mut h = harness();
    h.send(0).unwrap();
    let instructions = dot_instructions("d", "すべての企画", &[]);
    h.reply("fake-turn-1", &instructions, 1);
    assert!(h.dot.files().memory().unwrap().is_empty());
}

/// 画面の選択肢（deck-web の `choices`）が読む形と、利用者が決めた書き分けを指示文が教えている。
#[test]
fn instructions_teach_choices_and_reporting() {
    let instructions = dot_instructions("d", "すべての企画", &[]);
    let block = instructions
        .split("```choices\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("choices の囲みの例がある");
    let lines: Vec<&str> = block.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("1. ") && lines[1].starts_with("2. "));
    for phrase in [
        "この会話で聞いていること",
        "Deck の判断待ちに出したこと",
        "まだ始めていない",
        "`recommended`",
        "題名で呼んで",
        "セッションごとに1行だけ",
        "`choices` ではなく `ask_user`",
        "`question` は Markdown で書けます",
        "コードの囲み（```）",
        "囲みの外にも要点",
    ] {
        assert!(instructions.contains(phrase), "{phrase}");
    }
}

/// `ask_user` が差し戻す欄（#226）と、差し戻されたら足して出し直すことを指示文が教えている。
#[test]
fn instructions_teach_what_ask_user_sends_back() {
    let instructions = dot_instructions("d", "すべての企画", &[]);
    for phrase in [
        "選択肢の問いに `recommended` がないとき",
        "`reversibility: irreversible`、または `reversible: false`）に `deadline_minutes`",
        "戻せない判断には `on_timeout: proceed`",
        "`hold`（待つ）か `cancel`（やめる）",
        "エラーが名指しした欄を足して出し直して",
        "応答の `note` で前提がないと知らされます",
        "`ask_user` の結果の `attention`",
    ] {
        assert!(instructions.contains(phrase), "{phrase}");
    }
}

#[test]
fn instructions_tell_the_lanes_before_starting() {
    let instructions = dot_instructions("d", "すべての企画", &[]);
    assert!(instructions.contains("## 区画のロック"));
    assert!(instructions.contains("`start_track_session` の `lanes`"));
    assert!(instructions.contains("`status` が `waiting`"));
    assert!(
        instructions
            .contains("`refactor` と `lane:<区画>` のラベルの Issue は、区画のリファクタです")
    );
}

#[test]
fn instructions_split_the_contract_pr_first() {
    let instructions = dot_instructions("d", "すべての企画", &[]);
    assert!(instructions.contains("## 作業を分けるとき（契約 PR）"));
    assert!(instructions.contains("実装の作業は契約 PR が develop に merge されてから始めます"));
}

#[test]
fn events_of_other_sessions_are_ignored() {
    let mut h = harness();
    h.talk(10, 0);
    let other = DeckEvent::TurnFinished(TurnFinished {
        session: SessionId("other".into()),
        turn_id: None,
        is_error: false,
        stop_reason: None,
        duration_ms: 0,
        usage: Usage {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    });
    let before = h.dot.state().clone();
    h.dot.observe(&other, at(5));
    assert_eq!(h.dot.state(), &before);
}

/// 精査の確度をいつも付け、根拠を本文に書くよう指示する（#203）。
#[test]
fn the_instructions_ask_for_the_confidence_of_a_review() {
    let instructions = dot_instructions("dot", "p", &[]);
    assert!(instructions.contains("`confidence`（0〜100 の整数）はいつも付け"));
    assert!(instructions.contains("根拠を精査の本文に書きます"));
}
