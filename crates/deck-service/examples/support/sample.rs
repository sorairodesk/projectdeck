//! 見本のサーバー（`dev_server --sample`）が返す、作った企画と作業。README のスクリーンショットと、
//! 画面の確かめに使う。名前・リポジトリ・番号はすべて作りもので、実在の企画とは関係ない。

use std::sync::Arc;
use std::time::{Duration, Instant};

use deck_agent::fake::FakePrReviewer;
use deck_agent::{
    FAKE_PROOF, FakeSupervisor, Observation, Registration, StartedBy, StopPort, Supervision,
    scope_digest,
};
use deck_api::{
    AgentSession, CiState, Column, DeckEvent, IdempotencyKey, IssueNumber, PrRef, PrState,
    Priority, ProjectId, ProjectSummary, RepoRef, Tag, Timestamp, UpdateTrackRequest, WorkRef,
    WorkSummary,
};
use deck_service::{MergeQueue, QueueRepo, ReleaseDesk, SystemDeployer};
use deck_sources::ReleaseMaterial;
use deck_sources::fake::{FakeMergeQueueGitHub, FakeRelease};

/// 見本の企画の名前と、その作業（列・題・優先度・PR）。
struct SampleProject {
    id: &'static str,
    name: &'static str,
    repo: &'static str,
    works: &'static [SampleWork],
}

struct SampleWork {
    issue: u32,
    title: &'static str,
    column: Column,
    priority: Option<Priority>,
    tags: &'static [&'static str],
    /// PR の番号・状態・CI。
    pr: Option<(u32, PrState, Option<CiState>)>,
}

const fn work(issue: u32, title: &'static str, column: Column) -> SampleWork {
    SampleWork {
        issue,
        title,
        column,
        priority: None,
        tags: &[],
        pr: None,
    }
}

const PROJECTS: &[SampleProject] = &[
    SampleProject {
        id: "shop",
        name: "Web ショップ（見本）",
        repo: "shop",
        works: &[
            SampleWork {
                priority: Some(Priority::P1),
                tags: &["決済"],
                pr: Some((41, PrState::Open, Some(CiState::Failed))),
                ..work(12, "カートの合計が送料を含まない", Column::InProgress)
            },
            SampleWork {
                tags: &["画面"],
                pr: Some((43, PrState::Open, Some(CiState::Passed))),
                ..work(15, "商品の一覧に並べ替えを足す", Column::Preview)
            },
            SampleWork {
                priority: Some(Priority::P2),
                ..work(18, "注文の確認メールを日本語にする", Column::Todo)
            },
            SampleWork {
                tags: &["画面"],
                ..work(21, "スマホで検索欄が隠れる", Column::Todo)
            },
            work(23, "お気に入りの一覧を作る", Column::Idea),
            work(24, "在庫の少ない商品に印をつける", Column::Idea),
            SampleWork {
                pr: Some((38, PrState::Merged, None)),
                ..work(9, "ログインの画面を作り直す", Column::Done)
            },
        ],
    },
    SampleProject {
        id: "tools",
        name: "社内ツール（見本）",
        repo: "tools",
        works: &[
            SampleWork {
                priority: Some(Priority::P1),
                pr: Some((77, PrState::Draft, Some(CiState::Pending))),
                ..work(70, "日報の集計を毎朝まとめる", Column::InProgress)
            },
            SampleWork {
                tags: &["設定"],
                ..work(72, "通知の送り先を人ごとに選べるようにする", Column::Todo)
            },
            work(74, "古い記録を書き出して片づける", Column::Idea),
            SampleWork {
                pr: Some((66, PrState::Merged, None)),
                ..work(61, "休みの申請を一覧で見る", Column::Done)
            },
        ],
    },
    SampleProject {
        id: "docs",
        name: "使い方の手引き（見本）",
        repo: "guide",
        works: &[
            SampleWork {
                pr: Some((8, PrState::Open, Some(CiState::Passed))),
                ..work(5, "はじめての設定の章を書く", Column::Preview)
            },
            work(6, "よくある質問をまとめる", Column::Todo),
        ],
    },
];

const OWNER: &str = "example";

/// 見本の企画と作業。`now` は作業の更新の時刻の基準。
pub fn sample(now: Timestamp) -> (Vec<ProjectSummary>, Vec<WorkSummary>) {
    let base = now.unix_secs();
    let mut projects = Vec::new();
    let mut works = Vec::new();
    for (p, project) in PROJECTS.iter().enumerate() {
        let id = ProjectId(project.id.into());
        let repo = RepoRef {
            owner: OWNER.into(),
            name: project.repo.into(),
        };
        let column = project
            .works
            .iter()
            .map(|w| w.column)
            .find(|c| *c == Column::InProgress)
            .unwrap_or(Column::Todo);
        projects.push(ProjectSummary {
            id: id.clone(),
            name: project.name.into(),
            column,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![repo.clone()],
            updated_at: None,
        });
        for (w, sample) in project.works.iter().enumerate() {
            // 並びが毎回同じになるように、更新の時刻を少しずつずらす。
            let minutes = i64::try_from(p * 60 + w * 7).unwrap_or(0);
            let updated_at = Timestamp::from_unix_secs(base - minutes * 60);
            let pr = sample.pr.map(|(number, state, ci)| PrRef {
                number,
                url: format!("https://github.com/{OWNER}/{}/pull/{number}", project.repo),
                state,
                head_sha: None,
                ci,
                ci_note: None,
                origin: None,
            });
            works.push(WorkSummary {
                work: WorkRef {
                    project: id.clone(),
                    repo: repo.clone(),
                    issue: IssueNumber(sample.issue),
                },
                title: sample.title.into(),
                column: sample.column,
                priority: sample.priority,
                tags: sample.tags.iter().map(|t| Tag((*t).into())).collect(),
                pr,
                updated_at,
                outside_author: None,
                triage: None,
            });
        }
    }
    (projects, works)
}

/// 取り込んだ Track を、見本の作業の列に並べる。Deck は GitHub の列を採用の許可にしないので（#299）、
/// 取り込んだばかりの Track は Idea（閉じた Issue は Done）に並ぶ。見本では、看板に列が並んだ姿を
/// 見せるために、作業の列へ動かす。
pub fn arrange(service: &deck_service::Service) -> Result<(), Box<dyn std::error::Error>> {
    service.refresh_works()?;
    // 観測しているだけのセッションは、取得元の一覧に載るまで画面に出ないので、先に一度読む。
    service.poll_agents()?;
    let snapshot = service
        .snapshot()
        .map_err(|e| format!("状態を読めない: {e:?}"))?;
    for card in &snapshot.tracks {
        let track = &card.track;
        let wanted = PROJECTS
            .iter()
            .flat_map(|p| p.works.iter())
            .find(|w| w.title == track.title)
            .map(|w| w.column);
        let Some(column) = wanted.filter(|c| *c != track.column) else {
            continue;
        };
        service
            .update_track(
                &track.id,
                UpdateTrackRequest {
                    title: None,
                    column: Some(column),
                    priority: None,
                    clear_priority: false,
                    tags: None,
                    model: None,
                    clear_model: false,
                    idempotency_key: IdempotencyKey(format!("sample-{}", track.id.0)),
                },
            )
            .map_err(|e| format!("Track を動かせない: {e:?}"))?;
    }
    Ok(())
}

/// 見本のエージェントのセッション。WIP の作業ごとに1つ。観測しているだけのセッション（`external`）に
/// して、Deck から送ったり止めたりはできない。観測の時刻は起動の時刻なので、5分（`STALE_AFTER_SECS`）
/// たつと画面では「未確認」になる。
const SESSIONS: &[SampleSession] = &[
    SampleSession {
        id: "5a3e1c20-0000-4000-8000-000000000012",
        repo: "shop",
        issue: 12,
        state: "working",
        name: "カートの合計の直し",
        preview: "送料を足す前に合計を出していたので、順番を入れ替えます",
    },
    SampleSession {
        id: "5a3e1c20-0000-4000-8000-000000000070",
        repo: "tools",
        issue: 70,
        state: "waiting_input",
        name: "日報の集計",
        preview: "集計の結果を書き出すファイルを作ってよいか確認します",
    },
];

struct SampleSession {
    id: &'static str,
    repo: &'static str,
    issue: u32,
    state: &'static str,
    name: &'static str,
    preview: &'static str,
}

fn work_json(repo: &str, issue: u32) -> serde_json::Value {
    let project = PROJECTS
        .iter()
        .find(|p| p.repo == repo)
        .map_or(repo, |p| p.id);
    serde_json::json!({
        "project": project,
        "repo": { "owner": OWNER, "name": repo },
        "issue": issue,
    })
}

/// 見本のセッション。取得元（`FakeAgentSource`）が返す。
pub fn sessions(now: Timestamp) -> Result<Vec<AgentSession>, serde_json::Error> {
    SESSIONS
        .iter()
        .map(|s| {
            serde_json::from_value(serde_json::json!({
                "id": s.id,
                "provider": "claude_code",
                "role": "work",
                "ownership": { "kind": "external", "data": { "source": "agents_cli" } },
                "state": s.state,
                "observed": { "at": now, "source": "agents_cli" },
                "freshness": "fresh",
                "host": "deck-server",
                // 作業フォルダがないと、会話の記録のないセッションは出さないもの（隠したもの）と見なされる。
                // HTTP の応答には入らない。
                "cwd": format!("/srv/sample/{}", s.repo),
                "name": s.name,
                "model": "claude-opus",
                "last_message_preview": s.preview,
            }))
        })
        .collect()
}

/// 見本のセッションと作業の紐づけ、開いている判断待ち。起動の前に保存先へ入れる。
pub fn seed_events(now: Timestamp) -> Result<Vec<DeckEvent>, serde_json::Error> {
    let mut events = Vec::new();
    for s in SESSIONS {
        events.push(serde_json::from_value(serde_json::json!({
            "kind": "binding_added",
            "data": {
                "session": s.id,
                "target": { "kind": "work", "data": work_json(s.repo, s.issue) },
            },
        }))?);
    }
    let deadline = Timestamp::from_unix_secs(now.unix_secs() + 7 * 24 * 60 * 60).unwrap_or(now);
    // 質問（日報の集計のセッションから）と、決めてほしいこと（作業に付いたもの）。
    // 権限の確認は、確認を出した CLI のプロセスがないと起動のときに失効で閉じるので、見本には入れない。
    let items = [
        serde_json::json!({
            "id": "sample-att-1",
            "kind": "question",
            "status": "open",
            "ask": "日報の集計は何時で締めますか",
            "options": [],
            "multi_select": false,
            "work": work_json("tools", 70),
            "session": SESSIONS[1].id,
            "created_at": now,
            "deadline": deadline,
            "on_timeout": "hold",
        }),
        serde_json::json!({
            "id": "sample-att-2",
            "kind": "decision",
            "status": "open",
            "ask": "並べ替えの既定を新しい順にするか、人気の順にするか",
            "options": ["新しい順", "人気の順"],
            "multi_select": false,
            "recommended": 0,
            "work": work_json("shop", 15),
            "created_at": now,
            "deadline": deadline,
            "on_timeout": "proceed",
            "risk": "reversible_write",
            "reversal": { "reversibility": "instant" },
            "high_impact": false,
        }),
        // 似た判断待ちの組（#270、#718）。2つのエージェントが、同じことを別の言い方で聞いている。選択肢が同じで、
        // 問いもよく似ているので、判断待ちの画面で「似た判断待ち」の組になる。上の並べ替えの問いとは組にならない。
        serde_json::json!({
            "id": "sample-att-3",
            "kind": "decision",
            "status": "open",
            "ask": "注文の確認メールを、注文の直後に送るか、発送のときにまとめて送るか",
            "options": ["注文の直後", "発送のとき"],
            "multi_select": false,
            "recommended": 0,
            "work": work_json("shop", 18),
            "created_at": now,
            "deadline": deadline,
            "on_timeout": "hold",
        }),
        serde_json::json!({
            "id": "sample-att-4",
            "kind": "decision",
            "status": "open",
            "ask": "確認のメールは注文の直後に送りますか、発送のときにまとめて送りますか",
            "options": ["発送のとき", "注文の直後"],
            "multi_select": false,
            "work": work_json("shop", 12),
            "session": SESSIONS[0].id,
            "created_at": now,
            "deadline": deadline,
            "on_timeout": "hold",
        }),
    ];
    for item in items {
        events.push(serde_json::from_value(serde_json::json!({
            "kind": "attention_opened",
            "data": item,
        }))?);
    }
    Ok(events)
}

/// main へ入れる前の材料（#252）を、作りものの中身で試せるようにする。GitHub も Python も呼ばない。
pub fn enable_releases(
    service: &deck_service::Service,
    data_dir: &std::path::Path,
) -> Result<(), String> {
    let project = PROJECTS.first().ok_or("見本の企画がない")?;
    let repos = vec![QueueRepo {
        project: ProjectId(project.id.into()),
        repo: RepoRef {
            owner: OWNER.into(),
            name: project.repo.into(),
        },
        base: "develop".into(),
        label: "queue".into(),
        dot_enqueue_auto: false,
        auto_enqueue: false,
        agent_review: false,
        review_drafts: false,
        review_parallel: 1,
        catch_up: false,
        dependency_labels: false,
    }];
    service.enable_merge_queue(MergeQueue::new(
        repos,
        Arc::new(FakeMergeQueueGitHub::default()),
        Arc::new(SystemDeployer),
        Arc::new(FakePrReviewer::default()),
    ))?;
    let github = FakeRelease::default();
    {
        let mut state = github.state();
        state.heads.insert("main".into(), "1a2b3c4d5e6f".into());
        state.material = Some(ReleaseMaterial {
            base_sha: "1a2b3c4d5e6f".into(),
            head_sha: "9f8e7d6c5b4a".into(),
            commits: 3,
            prs: 3,
            to_check: 1,
            unsure: 1,
            unread: 0,
            checks: Some(
                [("format", "success"), ("test", "success")]
                    .map(|(n, r)| (n.into(), r.into()))
                    .into(),
            ),
            markdown: SAMPLE_MATERIAL.into(),
            pr_body: SAMPLE_MATERIAL.into(),
        });
    }
    service.enable_releases(ReleaseDesk::open(Arc::new(github), data_dir))
}

/// 見本の bot の作業が、止められてから終わるまで。「止めている途中」の画面を見る間がある長さにする。
const BOT_RUN_ENDS_AFTER: Duration = Duration::from_secs(8);

/// bot の作業を1つ動かしているように見せる（#773）。止めると（取り消して保護が残ったときも）しばらくして終わり、
/// 再開すると次の作業が始まる。プロセスは起こさない。
pub fn run_a_bot(service: &Arc<deck_service::Service>) {
    let port = StopPort::new(0);
    service.set_bot_stop_port(port.clone());
    let service = Arc::downgrade(service);
    std::thread::spawn(move || {
        // 動いている作業の監督者と、止められたのを見た時刻。
        let mut run: Option<(Arc<FakeSupervisor>, Option<Instant>)> = None;
        while let Some(service) = service.upgrade() {
            let quiet = service
                .bot_status()
                .is_ok_and(|s| s.phase == deck_api::BotPhase::Running && s.unresolved.is_empty());
            run = match run {
                None if quiet => {
                    let supervisor = FakeSupervisor::alive();
                    let registered = port.register(Registration {
                        execution_id: "sample-bot-run".into(),
                        role: "work".into(),
                        started_by: StartedBy::Bot,
                        bot_work: true,
                        scope_digest: scope_digest(&["sample-bot-run"]),
                        supervision: Supervision::ExecutionUnit,
                        supervisor: supervisor.clone(),
                    });
                    registered.is_ok().then_some((supervisor, None))
                }
                Some((supervisor, None)) if !quiet => Some((supervisor, Some(Instant::now()))),
                Some((supervisor, Some(at))) if at.elapsed() >= BOT_RUN_ENDS_AFTER => {
                    supervisor.set_observation(Observation::ExitedAndReaped(FAKE_PROOF));
                    None
                }
                other => other,
            };
            drop(service);
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}

const SAMPLE_MATERIAL: &str = "# main に入れる前の材料（見本）

- 入れる先：`main`（`1a2b3c4`）
- 入れるもの：`develop`（`9f8e7d6`）
- main にまだないコミット：3 件（PR 3 件、番号のないコミット 0 件）

## 確かめること

### 検査

- `test`（必須）：成功
- `format`（必須）：成功

### 本文に「確かめていない」「main の前に」などと書いた PR

- #21 feat: 並べ替えを足す

  > - 実機：main の前に、スマホで並べ替えを見る

## 変更履歴の下書き

### 足したこと（1 件）

- #21 feat: 並べ替えを足す

### 直したこと（2 件）

- #22 fix: 長い名前で崩れる
- #23 fix: 読み込みが2回走る
";
