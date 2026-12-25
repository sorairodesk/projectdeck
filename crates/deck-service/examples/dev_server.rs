//! 開発用のサーバー。保存・子プロセス・取得元を各 crate の fake にして、127.0.0.1:18767 で待ち受ける。
//! 画面とクライアントの開発に使う。節目の報告のファイルのほかは何も保存せず、`claude` も `gh` も起動しない。
//! ファイルは起動ごとに作る新しい一時フォルダ（`project-deck-dev-*`）の下にだけ置く。Ctrl+C などの
//! シグナルで止めると後片付けが走らないので、このフォルダは残る（OS の一時フォルダの掃除に任せる）。
//!
//! 使い方: `cargo run -p deck-service --example dev_server [-- [--sample | --terminal 出力先] [--token トークン] [待ち受けるアドレス]]`
//!
//! `--terminal <deck-web の出力先>` は `--sample` に、作業場所で開くターミナル（#170）を足す。このときだけは、
//! 開くと本物のシェルが一時フォルダの中で動く。画面（`/web/`）も自分で配る（`support/terminal.rs`）。
//!
//! `--sample` を付けると、作りものの企画と作業（`support/sample.rs`）を返す。README のスクリーンショットと、
//! 画面の確かめに使う。付けなければ、空の見本の企画が1つだけ。
//!
//! `--token` を付けると、本番と同じく API のトークンで認証する。予定（#843）のように、トークンのある Deck でしか
//! 書けない画面を確かめるときに使う。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter};
use deck_api::{Column, IdeaVerdict, ProjectId, ProjectSummary, Timestamp};
use deck_service::{
    DEV_BIND, Deps, DotSettings, Intervals, Service, SystemClock, check_bind, serve,
    spawn_background,
};
use deck_sources::fake::{FakeAgentSource, FakeBoard, FakeWorkSource};
use deck_sources::{GitHubIssueWriter, SystemRunner, TranscriptReader};
use deck_store::fake::MemoryStore;
use deck_store::{DeckStore, IconStore, IdeaStore};

#[path = "support/sample.rs"]
mod sample;
#[path = "support/terminal.rs"]
mod terminal;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bind = DEV_BIND;
    let mut with_sample = false;
    let mut token = None;
    let mut web = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--sample" {
            with_sample = true;
        } else if arg == "--token" {
            token = Some(args.next().ok_or("--token のあとにトークンが要る")?);
        } else if arg == "--terminal" {
            with_sample = true;
            web = Some(
                args.next()
                    .ok_or("--terminal には deck-web の出力先が要る")?,
            );
        } else {
            bind = arg.parse()?;
        }
    }
    check_bind(bind)?;
    // 置くものは全部この一時フォルダの下にまとめる。サービスは報告の置き場所の親をデータの置き場所に
    // するので、報告の置き場所を一時フォルダの直下に置くと、ほかのファイルが一時フォルダそのものに
    // 散らばる。名前は推測できず、ほかのプロセスやほかの利用者のフォルダとも重ならない。
    let root = tempfile::Builder::new()
        .prefix("project-deck-dev-")
        .tempdir()?;
    let mut store = MemoryStore::default();
    let mut agent_source = FakeAgentSource::default();
    let work_source = if with_sample {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let now = Timestamp::from_unix_secs(i64::try_from(now)?).ok_or("時刻が範囲の外")?;
        let (projects, works) = sample::sample(now);
        agent_source.sessions = sample::sessions(now)?;
        store.commit(now, sample::seed_events(now)?)?;
        if web.is_some() {
            store.commit(now, terminal::own(&mut agent_source.sessions, root.path())?)?;
        }
        FakeWorkSource {
            projects,
            works,
            fetched_at: Some(now),
            ..Default::default()
        }
    } else {
        empty_source()
    };
    let service = Arc::new(Service::new(Deps {
        store: Box::new(store),
        runtime: Box::new(FakeAgentRuntime::default()),
        work_source: Arc::new(work_source),
        agent_source: Arc::new(agent_source),
        // 本物の会話の記録は読まない（記録のないフォルダを指す）。
        transcripts: Arc::new(TranscriptReader::for_home("/nonexistent")),
        clock: Arc::new(SystemClock),
        workspaces: Arc::new(|_, _, _| Err("見本のサーバーは起動しない".into())),
        models: Default::default(),
        host_names: Vec::new(),
        // 記憶は一時フォルダに置く。
        dots: DotSettings {
            dir: root.path().join("dots"),
            ..Default::default()
        },
        // 見本のサーバーは Idea を一時フォルダに置き、GitHub の書き込み先を持たない。
        ideas: IdeaStore::new(root.path().join("ideas")),
        issues: GitHubIssueWriter::new(Vec::new()),
        // 下書きは決まった形で返し、`claude` を呼ばない。
        drafter: Arc::new(FakeIdeaDrafter::default()),
        picker: Arc::new(deck_agent::FakeWeeklyPicker::default()),
        // 投稿を試せるように、一時フォルダに置く。起動ごとのフォルダなので、ほかの dev_server の
        // 受け取り中のファイルを消すこともない。
        reports_dir: root.path().join("reports"),
        reports_limit_bytes: 1 << 30,
        media_runner: Arc::new(SystemRunner::default()),
        icons: IconStore::new(root.path().join("icons")),
        // 見本のサーバーは GitHub Projects を持たない。
        boards: Default::default(),
        board_writer: Arc::new(FakeBoard::default()),
        board_reader: Arc::new(FakeBoard::default()),
        github_projects_write: false,
        vault_exclude_names: Vec::new(),
        devices: deck_service::Devices::none(),
        gh_accounts: Default::default(),
        host: Arc::new(deck_service::UnwiredHostObserver),
        standby: false,
    })?);
    // ターミナルは、トークンのある Deck でしか開けない。
    let token = token.or(web.is_some().then(|| terminal::TOKEN.into()));
    if let Some(token) = token {
        service.enable_api_token(deck_service::ApiToken::new(&token)?)?;
    }
    // Idea の判定（#163）は決まった勧めを返し、`claude` も GitHub も呼ばない。
    let judge = deck_agent::FakeIdeaJudge::default();
    judge.answer("お気に入り", IdeaVerdict::Adopt);
    judge.answer("在庫", IdeaVerdict::Ask);
    judge.answer("片づける", IdeaVerdict::Decline);
    let materials = deck_sources::fake::FakeIdeaMaterials::default();
    materials.0.lock().unwrap().otherwise = Some(Default::default());
    service.enable_idea_judge(deck_service::IdeaJudging {
        judge: Arc::new(judge),
        materials: Arc::new(materials),
    })?;
    // 予定が見るブランチの CI は、実行が1つもない形にする。
    service.enable_branch_ci(Arc::new(deck_sources::fake::FakeBranchCi::default()))?;
    if with_sample {
        sample::arrange(&service)?;
        sample::enable_releases(&service, root.path())?;
        sample::run_a_bot(&service);
        // 「作る」と答えた材料から、偽の PR を作る（本番では deck-service の本体が回す）。
        let service = service.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let service = service.clone();
                let _ = tokio::task::spawn_blocking(move || service.release_tick()).await;
            }
        });
    }
    spawn_background(service.clone(), Intervals::default());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("http://{bind}/v2/state");
    match web {
        Some(web) => terminal::serve(service, listener, root.path(), web.as_ref()).await?,
        None => serve(service, listener).await?,
    }
    drop(root);
    Ok(())
}

/// `--sample` を付けないときの、空の見本の企画が1つだけの取得元。
fn empty_source() -> FakeWorkSource {
    FakeWorkSource {
        projects: vec![ProjectSummary {
            id: ProjectId("sample".into()),
            name: "見本の企画（fake）".into(),
            column: Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }],
        ..Default::default()
    }
}
