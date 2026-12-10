//! 開発用のサーバー。保存・子プロセス・取得元を各 crate の fake にして、127.0.0.1:18767 で待ち受ける。
//! 画面とクライアントの開発に使う。節目の報告のファイルのほかは何も保存せず、`claude` も `gh` も起動しない。
//!
//! 使い方: `cargo run -p deck-service --example dev_server [-- 待ち受けるアドレス]`

use std::sync::Arc;

use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter};
use deck_api::{Column, ProjectId, ProjectSummary};
use deck_service::{
    DEV_BIND, Deps, DotSettings, Intervals, Service, SystemClock, check_bind, serve,
    spawn_background,
};
use deck_sources::fake::{FakeAgentSource, FakeBoard, FakeWorkSource};
use deck_sources::{GitHubIssueWriter, SystemRunner, TranscriptReader};
use deck_store::fake::MemoryStore;
use deck_store::{IconStore, IdeaStore};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind = match std::env::args().nth(1) {
        Some(text) => text.parse()?,
        None => DEV_BIND,
    };
    check_bind(bind)?;
    let work_source = FakeWorkSource {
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
            repos: vec![],
            updated_at: None,
        }],
        ..Default::default()
    };
    let service = Arc::new(Service::new(Deps {
        store: Box::new(MemoryStore::default()),
        runtime: Box::new(FakeAgentRuntime::default()),
        work_source: Arc::new(work_source),
        agent_source: Arc::new(FakeAgentSource::default()),
        // 本物の会話の記録は読まない（記録のないフォルダを指す）。
        transcripts: Arc::new(TranscriptReader::for_home("/nonexistent")),
        clock: Arc::new(SystemClock),
        workspaces: Arc::new(|_, _, _| Err("見本のサーバーは起動しない".into())),
        models: Default::default(),
        host_names: Vec::new(),
        // 記憶は一時フォルダに置く。
        dots: DotSettings {
            dir: std::env::temp_dir().join(format!("deck-dev-dots-{}", std::process::id())),
            ..Default::default()
        },
        // 見本のサーバーは Idea を一時フォルダに置き、GitHub の書き込み先を持たない。
        ideas: IdeaStore::new(std::env::temp_dir().join("project-deck-dev-ideas")),
        issues: GitHubIssueWriter::new(Vec::new()),
        // 下書きは決まった形で返し、`claude` を呼ばない。
        drafter: Arc::new(FakeIdeaDrafter::default()),
        // 投稿を試せるように、一時フォルダに置く。ほかの dev_server の受け取り中のファイルを
        // 消さないように、プロセスごとに分ける。
        reports_dir: std::env::temp_dir()
            .join(format!("project-deck-dev-reports-{}", std::process::id())),
        reports_limit_bytes: 1 << 30,
        media_runner: Arc::new(SystemRunner::default()),
        icons: IconStore::new(std::env::temp_dir().join("deck-dev-icons")),
        // 見本のサーバーは GitHub Projects を持たない。
        boards: Default::default(),
        board_writer: Arc::new(FakeBoard::default()),
        board_reader: Arc::new(FakeBoard::default()),
        github_projects_write: false,
        vault_exclude_names: Vec::new(),
        devices: deck_service::Devices::none(),
        gh_accounts: Default::default(),
    })?);
    spawn_background(service.clone(), Intervals::default());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("http://{bind}/v2/state");
    serve(service, listener).await?;
    Ok(())
}
