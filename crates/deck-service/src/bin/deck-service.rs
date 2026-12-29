//! Project Deck のサービス。本物の保存（SQLite）、取得元（GitHub、Claude Code）、Claude Code の実行を
//! 組み立てて起動する。
//!
//! 使い方: `deck-service [--standby] <設定.json>`、`deck-service --check <設定.json>`（設定の欄は
//! `deck_service::FileConfig`）
//!
//! `--standby` は切り替えの前の起動確認用。API と画面の配信（読むだけの要求）だけを行い、定期の取得・統括 bot・
//! マージキュー・通知・Slack・Claude Duet の窓口・worktree の片付けは動かさない。本番の保存先の
//! 写しで新しい版を立てて確かめるときに使う（`deploy/deckctl preflight`）。
//!
//! 設定を読んだら、待ち受けを始める前に危ない設定の組み合わせを調べる（`deck_service::examine_config`）。
//! 注意は `deck-service: 注意: …` として標準エラーに出して起動し、断るものが1つでもあれば全部を出して
//! 何も始めずに止まる（`--standby` でも同じ）。`deck-service --check <設定.json>` は調べた結果だけを出し、
//! 断るものがあれば 0 以外で終わる（何も起こさない）。
//!
//! `deck-service --agent-check <設定.json>` は、この版のハーネスで小さなエージェントを1つ起こし、1ターンを
//! 終えられるかだけを見る（`deck_agent::run_agent_check`。待ち受けも保存もしない）。通らなければ 0 以外で
//! 終わる。`deploy/deckctl` が切り替えの前とあとに呼び、あとで通らなければ前の版へ戻す。モデルは
//! `DECK_AGENT_CHECK_MODEL`（既定 haiku）、待つ長さは `DECK_AGENT_CHECK_TIMEOUT`（秒、既定 180）。

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use deck_agent::otel::TraceExport;
use deck_agent::{
    AgentCheck, AntigravityPrReviewer, ClaudeIdeaDrafter, ClaudePrReviewer, ClaudeRuntime,
    DEFAULT_AGENT_CHECK_TIMEOUT, ExecCgroup, PrReviewer, ProcessCliLauncher, Supervision,
    run_agent_check,
};
use deck_api::HostId;
use deck_service::codex_workshop::Workshop;
use deck_service::{
    ApiToken, ClientAddr, ClientAddressListener, CloneSettings, CloudAccess, CodexPort,
    CommandLauncher, DeckClones, Deps, Devices, DiffPlaces, DuetGateway, FileConfig,
    HARNESS_FEATURE, HostMonitor, LocalLinuxHost, MergeQueue, PREVIEW_FEATURE, PROXY_V1_FEATURE,
    ProjectRegistry, RepoRules, SecondReview, Service, Shell, SlackAccess, SystemClock,
    SystemDeployer, TailscaleIdentity, Workspaces, check_harnesses, cloud_router, examine_config,
    has_refusal, hold_service_lock, mcp_router, pooled_runtime, router_with_web, spawn_background,
    spawn_preview_proxy,
};
use deck_sources::{
    ClaudeAgentsSource, ClaudeSessions, GitHubBoards, GitHubBranchCi, GitHubIssueWriter,
    GitHubMergeQueue, GitHubRelease, GitHubSource, ProjectConfig, SlackReader, SlackWeb,
    SystemRunner, TranscriptReader,
};
use deck_store::{BoardRef, IconStore, IdeaStore, SUPPORTED_SCHEMA, SqliteStore, StoreLocation};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;

const USAGE: &str = "使い方: deck-service [--standby] <設定.json>（起動）、deck-service --check <設定.json>（危ない設定を調べるだけ）、deck-service --agent-check <設定.json>（小さなエージェントで版を確かめる）、deck-service --features（この版が読める形の名前を出す）";

/// `--agent-check` の作業フォルダ（data_dir の下）。外のセッションの一覧にも出さない。
const AGENT_CHECK_DIR: &str = "agent-check";
/// 同じ保存先の前の Service が終わるのを待つ長さ。
const SERVICE_LOCK_WAIT: Duration = Duration::from_secs(30);

/// 小さなエージェントで、この版がエージェントを起こして1ターンを終えられるかを見る。
fn agent_check(path: &Path) -> Result<(), Box<dyn Error>> {
    let config = FileConfig::load(path)?;
    let model = std::env::var("DECK_AGENT_CHECK_MODEL").unwrap_or_else(|_| "haiku".into());
    let timeout = match std::env::var("DECK_AGENT_CHECK_TIMEOUT") {
        Ok(secs) => Duration::from_secs(
            secs.parse()
                .map_err(|_| format!("DECK_AGENT_CHECK_TIMEOUT は秒の数: {secs}"))?,
        ),
        Err(_) => DEFAULT_AGENT_CHECK_TIMEOUT,
    };
    let check = AgentCheck {
        cwd: config.service().data_dir.join(AGENT_CHECK_DIR),
        model: (!model.is_empty()).then_some(model),
        timeout,
    };
    let report = run_agent_check(
        ProcessCliLauncher::default(),
        HostId(config.host_id.clone()),
        &check,
    )?;
    println!(
        "エージェントの確かめが通った（{:.1}秒）: {}",
        report.elapsed.as_secs_f64(),
        report.reply
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    // この版が読める形。deckctl が、入口に PROXY の行を送らせてよい版かを見る（#148）。古い版はこの
    // 引数を設定のファイルの名前として読み、読めずに 0 以外で終わる（送らせない側に倒れる）。
    if args.len() == 1 && args[0] == "--features" {
        println!("{PROXY_V1_FEATURE}");
        println!("{HARNESS_FEATURE}");
        println!("store-v{SUPPORTED_SCHEMA}");
        println!("{PREVIEW_FEATURE}");
        return Ok(());
    }
    // deckctl agent-sync が、書き出した commit のハーネス（`harnesses/*/harness.json`）を確かめる（#296）。
    // 名前だけを出し、中身とパスは出さない。
    if args.len() == 2 && args[0] == "--harness-check" {
        let names = check_harnesses(Path::new(&args[1]))?;
        println!("{}", names.join(" "));
        return Ok(());
    }
    if args.len() == 2 && args[0] == "--agent-check" {
        return agent_check(Path::new(&args[1]));
    }
    let standby = args.first().is_some_and(|arg| arg == "--standby");
    let check = !standby && args.first().is_some_and(|arg| arg == "--check");
    if standby || check {
        args.remove(0);
    }
    let [path] = args.as_slice() else {
        return Err(USAGE.into());
    };
    let config = FileConfig::load(Path::new(path))?;
    // Claude の利用枠の金額の単価（設定の隣の claude-prices.json）。読めなければ、確かめるときは断り、
    // 起動するときは組み込みの単価で数える（金額の目安のために止めない）。
    let claude_prices = match deck_service::load_claude_prices(Path::new(path)) {
        Ok(prices) => prices,
        Err(error) if check => return Err(error.into()),
        Err(error) => {
            eprintln!("deck-service: {error}（組み込みの単価で数える）");
            Vec::new()
        }
    };
    // 別の目のレビュー（設定の隣の second-review.json、#685）。読めなければ、確かめるときは断り、
    // 起動するときは使わずに続ける（2人目のレビューは merge を止めないので、なくても動く）。
    let second_review = match deck_service::load_second_review(Path::new(path)) {
        Ok(settings) => settings,
        Err(error) if check => return Err(error.into()),
        Err(error) => {
            eprintln!("deck-service: {error}（別の目のレビューは使わない）");
            None
        }
    };
    if let Some(settings) = second_review.as_ref().filter(|s| !s.ignored.is_empty()) {
        eprintln!(
            "deck-service: {} の知らない欄を読み飛ばした: {}",
            deck_service::SECOND_REVIEW_FILE,
            settings.ignored.join("、")
        );
    }
    // 企画ごとの Claude のアカウント（設定の隣の claude-accounts.json、#646）。読めなければ、確かめる
    // ときも起動するときも断る（読めないまま起動すると、その企画を黙って既定のアカウントで動かすため）。
    let claude_accounts = deck_service::load_claude_accounts(Path::new(path), &config)?;
    if !claude_accounts.ignored.is_empty() {
        eprintln!(
            "deck-service: {} の知らない欄を読み飛ばした: {}",
            deck_service::CLAUDE_ACCOUNTS_FILE,
            claude_accounts.ignored.join("、")
        );
    }
    // 会話の中の `gh` で書いてよい名義（設定の隣の github-identities.json、#306）。読めなければ、確かめる
    // ときも起動するときも断る（読めないまま起動すると、その企画を黙って関門なしで動かすため）。
    let gh_identities = deck_service::load_gh_identities(Path::new(path), &config)?;
    for (owner, login) in gh_identities.entries() {
        let line = format!("会話の中の gh で {owner} に書けるのは、名義 {login} だけ");
        if check {
            println!("{line}");
        } else {
            eprintln!("deck-service: {line}");
        }
    }
    // 作業セッションを許可待ちで止めずに進める企画（設定の隣の work-autonomy.json、#810）。読めなければ、
    // 確かめるときは断り、起動するときは切で続ける（今までの許可の規則で動く）。
    let mut work_autonomy = match deck_service::load_work_autonomy(Path::new(path), &config) {
        Ok(settings) => settings,
        Err(error) if check => return Err(error.into()),
        Err(error) => {
            eprintln!(
                "deck-service: {error}（どの企画も、この決まりは使わず、今までの許可の規則で動かす）"
            );
            Default::default()
        }
    };
    if !work_autonomy.ignored.is_empty() {
        eprintln!(
            "deck-service: {} の知らない欄を読み飛ばした: {}",
            deck_service::WORK_AUTONOMY_FILE,
            work_autonomy.ignored.join("、")
        );
    }
    for project in work_autonomy.projects() {
        let line = format!("企画 {project} の作業セッションは、戻せる操作を聞かずに進める");
        if check {
            println!("{line}");
        } else {
            eprintln!("deck-service: {line}");
        }
    }
    // ビルドと試験を入れる OS の囲い（#840）。書き間違いは、確かめるときは断り、起動するときは、その企画の
    // ビルドと試験を毎回聞く形で続ける。囲いを作れない PC でも同じ。
    if check && !work_autonomy.sandbox_errors.is_empty() {
        return Err(format!(
            "{}: {}",
            deck_service::WORK_AUTONOMY_FILE,
            work_autonomy.sandbox_errors.join("、")
        )
        .into());
    }
    for error in &work_autonomy.sandbox_errors {
        eprintln!(
            "deck-service: {}: {error}",
            deck_service::WORK_AUTONOMY_FILE
        );
    }
    let tried = work_autonomy.try_sandboxes();
    for (project, broken) in &tried {
        let line = match broken {
            None => format!("企画 {project} のビルドと試験は、OS の囲いの中で動かす"),
            Some(why) => format!(
                "企画 {project} は、OS の囲いを作れない（{why}）。ビルドと試験は、毎回利用者に聞く"
            ),
        };
        if check {
            println!("{line}");
        } else {
            eprintln!("deck-service: {line}");
        }
    }
    let odd = deck_agent::odd_cargo_settings();
    if !tried.is_empty() && !odd.is_empty() {
        eprintln!(
            "deck-service: cargo の設定（config.toml）に {} がある。OS の囲いの中では、見えない場所を指すとビルドが落ちる",
            odd.join("・")
        );
    }
    // Codex を使う設定（設定の隣の codex.json、#90）。読めなければ、確かめるときは断り、起動するときは Codex を
    // 使わずに続ける（下の `CodexPort::open`）。
    let codex_settings = deck_service::load_codex(Path::new(path));
    match &codex_settings {
        Err(error) if check => return Err(error.clone().into()),
        Ok(Some(settings)) => {
            if !settings.ignored.is_empty() {
                eprintln!(
                    "deck-service: {} の知らない欄を読み飛ばした: {}",
                    deck_service::CODEX_FILE,
                    settings.ignored.join("、")
                );
            }
            let known = ProjectRegistry::in_use(
                &config.service().data_dir,
                config
                    .projects
                    .iter()
                    .cloned()
                    .map(ProjectConfig::from)
                    .collect(),
            );
            for line in settings.describe_projects(|id| known.contains(id)) {
                if check {
                    println!("{line}");
                } else {
                    eprintln!("deck-service: {line}");
                }
            }
            if check {
                println!("{}", settings.describe_binary());
            }
        }
        Ok(None) | Err(_) => {}
    }
    // bot が作っているアプリの画面を開く道具（data_dir の screen.json、#1225）。起動するときに読めなければ、
    // 使わずに続ける（下の `enable_screen`）。
    if check {
        deck_service::check_screen_settings(&config.service().data_dir)?;
    }
    // 危ない設定の組み合わせ。待ち受けを始める前に調べる。
    let findings = examine_config(&config, Path::new(path));
    if check {
        if findings.is_empty() {
            println!("問題は見つからなかった");
        }
        for finding in &findings {
            println!("{finding}");
        }
        if has_refusal(&findings) {
            return Err("断る設定がある".into());
        }
        return Ok(());
    }
    for finding in &findings {
        eprintln!("deck-service: {finding}");
    }
    if has_refusal(&findings) {
        return Err(format!(
            "危ない設定があるので起動しない（直したら deck-service --check {} で確かめる）",
            Path::new(path).display()
        )
        .into());
    }
    if standby {
        println!("deck-service: 待機の起動（裏方の処理は動かさない）");
    }
    let settings = config.service();
    // 初めての起動では data_dir を本人だけが入れるフォルダ（700）として作る。umask のまま保存の側に
    // 作らせると 755 になり、毎回の起動で注意が出る。もうあるフォルダの権限は変えない。
    if !settings.data_dir.try_exists()? {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&settings.data_dir)
            .map_err(|error| format!("data_dir {}: {error}", settings.data_dir.display()))?;
    }
    // 同じ保存先で2つ目を動かさない。前の版が終わるのを少し待つ。プロセスが終わるまで放さない。
    let _service_lock = hold_service_lock(&settings.data_dir, SERVICE_LOCK_WAIT)?;
    let store = SqliteStore::open(StoreLocation {
        database: settings.data_dir.join("deck.sqlite3"),
        backup_dir: settings.data_dir.join("backups"),
    })?;
    let host = HostId(config.host_id.clone());
    // `gh` のアカウントは GitHub の owner ごとに選ぶ（`github_accounts`。書いていない owner は
    // サービスの環境の `gh`）。
    let gh_accounts = config.gh_accounts();
    for note in config.account_notes() {
        eprintln!("deck-service: {note}");
    }
    let workspaces = Workspaces {
        worktree_root: config.worktree_root.clone(),
        repos: config.repos.clone(),
        chat_root: settings.data_dir.join("chat"),
        shell: Shell::Local,
        gh_accounts: gh_accounts.clone(),
        bases: config.worktree_bases(),
    };
    let cleaner = config.cleanup_merged_worktrees.then(|| workspaces.clone());
    let devices = Devices::load(
        config.device_settings(Path::new("ssh")),
        settings.data_dir.join("devices.json"),
    )?;
    let (service_host, service_mounts) = config.service_mounts();
    // ホストごとの空きは、作業フォルダを置くディスクを読む。
    let device_roots = config
        .devices
        .iter()
        .filter_map(|device| Some((HostId(device.id.clone()), device.worktree_root.clone()?)))
        .collect();
    let devices = devices
        .serving(service_host, service_mounts)
        .tunneling(PathBuf::from("ssh"))
        .measuring(Path::new("ssh"), config.worktree_root.clone(), device_roots)
        .limiting(config.work_limits())
        .keeping_explicit(config.explicit_devices());
    // 会話の記録は `$HOME/.claude/projects/` の下だけを読む。
    let home = std::env::var_os("HOME").ok_or("HOME がない")?;
    // 設定で除いた作業フォルダのセッションは出さない（`exclude_dirs`、`exclude_names`）。
    // 下書きを作る使い捨ての `claude` は、一覧に出さない。
    let draft_dir = settings.data_dir.join("drafts");
    // マージキューに入れる前に PR を読む使い捨ての `claude` も同じ。
    let review_dir = settings.data_dir.join("reviews");
    // 前の版でキューに入れるかを判断していた使い捨ての `claude` の記録も同じ（で決まりに置き換えた）。
    let judge_dir = settings.data_dir.join("judges");
    // Claude Duet の窓口の会話も、外のセッションの一覧に出さない。
    let duet = config.duet_gateway();
    let exclusions = config.exclusions(Path::new(&home)).with_dirs(
        [
            draft_dir.clone(),
            review_dir.clone(),
            judge_dir,
            settings.data_dir.join(AGENT_CHECK_DIR),
        ]
        .into_iter()
        .chain(duet.iter().map(|d| d.dir.clone())),
    );
    // claude-accounts.json に書いたアカウントは、使う企画がなくても、このPCのフォルダの会話の記録と
    // 起動中の一覧を読む（#646）。`~/` はこのPCの HOME で解く。
    let account_dirs: Vec<(String, std::path::PathBuf)> = claude_accounts
        .on_host(&host)
        .into_iter()
        .filter_map(|account| match account.local_dir(Some(&home)) {
            Ok(dir) => Some((account.name, dir)),
            Err(error) => {
                eprintln!(
                    "deck-service: Claude のアカウント {} を読まない: {error}",
                    account.name
                );
                None
            }
        })
        .collect();
    let transcripts = Arc::new(
        TranscriptReader::for_home(&home)
            .with_exclusions(exclusions)
            .with_accounts(account_dirs.clone()),
    );
    let projects: Vec<_> = config
        .projects
        .iter()
        .cloned()
        .map(ProjectConfig::from)
        .collect();

    // 先に全部の場所を確保する。1つでも取れなければ、何も始めずに失敗する。
    let mut listeners = Vec::new();
    for bind in &settings.binds {
        let listener = TcpListener::bind(bind)
            .await
            .map_err(|error| format!("{bind}: {error}"))?;
        listeners.push((*bind, listener));
    }

    // クラウドのエージェントの MCP。トンネルの先にするので、画面の API とは別の待ち受けにする。
    let cloud = match &config.cloud_mcp {
        Some(cloud) => Some(
            TcpListener::bind(cloud.bind)
                .await
                .map_err(|error| format!("cloud_mcp {}: {error}", cloud.bind))?,
        ),
        None => None,
    };

    // 統括 dot が Deck を読む MCP は、このPCの中だけで待ち受ける。
    let mcp = TcpListener::bind("127.0.0.1:0").await?;
    let mcp_base = format!("http://{}", mcp.local_addr()?);
    let mcp_url = format!("{mcp_base}/mcp");
    let dots = config.dot_settings(Path::new(&home), Some(mcp_url));
    // Claude Code 自身のトレース（#524）も、このPCの中だけで受ける。鍵の秘密は起動ごとに作る。
    let traces = if deck_service::agent_traces_enabled(Path::new(path)) {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let export = TraceExport {
            endpoint: format!(
                "http://{}{}",
                listener.local_addr()?,
                deck_agent::otel::TRACES_PATH
            ),
            secret: deck_service::new_trace_secret()?,
        };
        Some((listener, export))
    } else {
        None
    };
    // 実行ごとの cgroup（#773）。使えるかは起動時に1度だけ決め、起動役と起動の記録で同じものを使う。
    let exec = if standby {
        ExecCgroup::off("待機の起動")
    } else {
        ExecCgroup::detect()
    };
    match exec.reason() {
        Some(reason) => println!(
            "deck-service: 実行ごとの cgroup を使わない（{}: {reason}）。bot を止めても「停止中」にならないことがある",
            exec.mode().as_str()
        ),
        None => println!("deck-service: 実行ごとの cgroup を使う"),
    }
    let mut launcher = ProcessCliLauncher::default().with_exec_cgroup(&exec);
    if let Some((_, export)) = &traces {
        launcher = launcher.with_trace_export(export.clone());
    }

    let boards = projects
        .iter()
        .filter_map(|project| {
            let board = project.board.as_ref()?;
            Some((
                project.id.clone(),
                BoardRef::new(&board.owner, board.number),
            ))
        })
        .collect();
    // 画面から足した企画（projects.json、#419）を、設定のファイルの企画に合わせる。GitHub を読み書きする
    // 部品は、同じ一覧を見る（動いたまま企画を足せるように）。
    let registry = ProjectRegistry::open(
        &settings.data_dir,
        projects,
        CloneSettings {
            repos: config.repos.clone(),
            worktree_root: config.worktree_root.clone(),
            exclusions: config.exclusions(Path::new(&home)),
        },
        RepoRules {
            runner: Arc::new(SystemRunner::reads()),
            accounts: gh_accounts.clone(),
            identities: gh_identities.clone(),
            exclude_names: config.exclude_names.clone(),
            exclude_dirs: config.exclude_dirs.clone(),
        },
    );
    let catalog = registry.catalog();
    let clones = registry.clones();
    let cleaner = cleaner.map(|workspaces| (workspaces, clones.clone()));
    let codex_clones = (clones.clone(), workspaces.clone());
    let board_io = Arc::new(GitHubBoards::new(catalog.clone()).with_accounts(gh_accounts.clone()));
    // #773：すべての実行を開始時に登録する停止ポート。起動世代は Service が決めてから合わせる。
    let stop_port = deck_agent::StopPort::new(0);
    stop_port.set_first_run_record(|| Err("起動の途中".into()));
    let codex = CodexPort::open(
        &codex_settings,
        standby,
        config.pool_limits(),
        match exec.exec_root() {
            Some(_) => Supervision::ExecutionUnit,
            None => Supervision::ProcessWide,
        },
        &settings.data_dir,
    );
    if let CodexPort::Refused { why, .. } = &codex {
        eprintln!("deck-service: Codex は使えない: {why}");
    }
    let codex_gate = codex.gate();
    let codex = match &codex {
        CodexPort::Ready(desk, _) => {
            let launcher = ProcessCliLauncher::with_executor(Arc::new(desk.executor()))
                .with_exec_cgroup(&exec);
            Some(ClaudeRuntime::new(launcher, host.clone()).with_stop_port(stop_port.clone()))
        }
        CodexPort::Off | CodexPort::Refused { .. } => None,
    };
    let bot_host = Arc::new(LocalLinuxHost::new(config.host_id.clone(), exec));
    let idea_judge_dir = draft_dir.join("idea-judge");
    let idea_materials = GitHubSource::new(catalog.clone()).with_accounts(gh_accounts.clone());
    let service = Arc::new(Service::new(Deps {
        store: Box::new(store),
        runtime: pooled_runtime(
            ClaudeRuntime::new(launcher, host.clone()).with_stop_port(stop_port.clone()),
            codex,
            config.pool_limits(),
            host.clone(),
        ),
        work_source: Arc::new(
            GitHubSource::new(catalog.clone()).with_accounts(gh_accounts.clone()),
        ),
        agent_source: Arc::new(ClaudeSessions::new(
            host.clone(),
            ClaudeAgentsSource::new(host).with_accounts(account_dirs.clone()),
            transcripts.clone(),
        )),
        transcripts,
        clock: Arc::new(SystemClock),
        // 画面から足した企画の clone は動いたまま増えるので、呼ばれるたびに足す（#419）。
        workspaces: Arc::new(move |role, target, hint| {
            clones.resolve(&workspaces, role, target, hint)
        }),
        models: config.default_models(),
        host_names: config.host_names.clone(),
        ideas: IdeaStore::new(settings.data_dir.join("ideas")),
        issues: GitHubIssueWriter::new(catalog).with_accounts(gh_accounts.clone()),
        // 来週の材料を選ぶ使い捨ての `claude` の作業フォルダ。下書きと同じ置き場の中なので、セッションの
        // 一覧に出ない。
        picker: Arc::new(deck_agent::ClaudeWeeklyPicker::new(
            ProcessCliLauncher::default(),
            draft_dir.join("weekly-picks"),
            "sonnet",
        )),
        drafter: Arc::new(ClaudeIdeaDrafter::new(
            ProcessCliLauncher::default(),
            draft_dir,
            config.default_models().chat,
        )),
        reports_dir: settings.data_dir.join("reports"),
        reports_limit_bytes: config.reports_limit_bytes(),
        media_runner: Arc::new(SystemRunner {
            timeout: Duration::from_secs(60),
            ..Default::default()
        }),
        dots,
        icons: IconStore::new(settings.data_dir.join("icons")),
        boards,
        board_writer: board_io.clone(),
        board_reader: board_io,
        github_projects_write: config.github_projects_write,
        vault_exclude_names: config.exclude_names.clone(),
        devices,
        gh_accounts: gh_accounts.clone(),
        host: bot_host,
        standby,
    })?);
    service.set_bot_stop_port(stop_port);
    service.enable_project_registry(registry)?;
    if let Some(write) = config.github_adopted_label_write {
        service.set_adopted_label_write(write);
    }
    // Idea の一括の判定（#163）。精査は統括 bot の仕事なので、統括のモデルで動かす。作業フォルダは下書きと
    // 同じ置き場の中なので、セッションの一覧に出ない。
    service.enable_idea_judge(deck_service::IdeaJudging {
        judge: Arc::new(deck_agent::ClaudeIdeaJudge::new(
            ProcessCliLauncher::default(),
            idea_judge_dir,
            config.default_models().coordinator,
        )),
        materials: Arc::new(idea_materials),
    })?;
    if cloud.is_some() {
        let mut access = CloudAccess::load(&settings.data_dir)?;
        // 掲示板。書き込みは手元の gh で行い、見直しは設定の命令で起こす。
        if let Some(board) = config.cloud_mcp.as_ref().and_then(|c| c.board.as_ref()) {
            let board = board.check()?;
            let launcher = match &board.review {
                Some(review) => {
                    CommandLauncher::new(review.command.clone()).with_timeout(review.timeout)
                }
                None => CommandLauncher::new(Vec::new()),
            };
            // 掲示板のリポジトリの owner のアカウントで `gh` を動かす。
            let gh = gh_accounts.runner(
                SystemRunner {
                    timeout: Duration::from_secs(60),
                    ..Default::default()
                },
                &board.repo.owner,
            );
            access = access.with_board(board, Box::new(gh), Box::new(launcher));
        }
        service.enable_cloud(access)?;
    }
    match &config.api_token_file {
        Some(path) => service.enable_api_token(ApiToken::from_file(path)?)?,
        None => eprintln!(
            "deck-service: api_token_file がないので、API に認証をかけない（信頼できる経路だけで使う）"
        ),
    }
    // Tailscale Serve の利用者の見出しでも通す（#148）。危ない組み合わせ（loopback の外の待ち受けなど）の
    // 注意は、起動前の検査（examine_config）が出す。
    if let Some(identity) = config
        .tailscale_identity
        .as_ref()
        .filter(|identity| identity.enabled())
    {
        service.enable_tailscale_identity(TailscaleIdentity::new(
            &identity.allowed_logins,
            identity.serve_direct,
        ))?;
        let from = if identity.serve_direct {
            "Serve が直接つなぐ loopback の相手"
        } else {
            "入口（deck-entry）が PROXY の行で loopback の待ち受けから来たと伝えた相手"
        };
        println!(
            "deck-service: Tailscale Serve の利用者の見出しで通す（{from}の要求だけ。{}人）",
            identity.allowed_logins.len()
        );
    }
    service.enable_host_monitor(
        HostMonitor::system(config.pool_limits().max_live_processes)
            .with_claude_prices(claude_prices)
            // 5時間の枠はアカウントごとに別なので、分けて数える（#646）。
            .with_claude_accounts(account_dirs),
    )?;
    // Codex で作業を始める口（#90）。設定で入れ、起動のときの検査に通ったときだけ始められる。
    let copies_of = codex_clones.clone();
    service.enable_codex_workshop(Arc::new(Workshop::new(
        &config.worktree_root,
        &settings.data_dir,
        Box::new(move |repo| {
            let name = format!("{}/{}", repo.owner, repo.name);
            let repos = copies_of.0.workspaces(&copies_of.1).repos;
            let found = repos
                .into_iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&name));
            found.map(|(_, path)| path)
        }),
    )));
    service.enable_codex(codex_gate);
    // 作業セッションに渡す AI の構成（docs/agent-config.md）。
    service.enable_agent_plugins(config.agent_plugins())?;
    // 企画ごとの Claude のアカウント（docs/claude-accounts.md）。作業セッションだけに使う。画面で選んだ
    // 対応は claude-account-choices.json に残し、ファイルの対応より先に使う。
    service.enable_claude_accounts_saved(
        claude_accounts,
        Arc::new(deck_agent::ProcessLoginCheck::default()),
        settings.data_dir.join("claude-account-choices.json"),
    )?;
    // 作業セッションを許可待ちで止めずに進める企画（docs/work-autonomy.md）。
    service.enable_work_autonomy(work_autonomy)?;
    // 企画のアイコンの提案（#169）。モデルは Idea の下書きと同じ、会話用の既定にする。
    service.enable_icon_suggest(deck_service::IconSuggest::system(
        &settings.data_dir,
        config.default_models().chat,
        gh_accounts.clone(),
    ))?;
    // 会話の中の `gh` の名義の関門（docs/gh-identity.md）。
    service.enable_gh_gate(gh_identities, &settings.data_dir.join("gh-gate"))?;
    // CI の直しの止めどころ。落ちた検査の名前は owner ごとのアカウントの gh で読む。
    service.enable_fix_loop(deck_service::FixLoop {
        settings: config.fix_loop_settings(),
        checks: Some(Arc::new(deck_service::GhFailedChecks::new(
            gh_accounts.clone(),
        ))),
    })?;
    // 作業の変更（diff）は、Deck が作る worktree と手元の clone の中だけを読む。
    service.enable_session_diff(DiffPlaces {
        roots: std::iter::once(config.worktree_root.clone())
            .chain(config.repos.values().cloned())
            .collect(),
        bases: config.worktree_bases(),
    })?;
    for note in config.queue_notes() {
        eprintln!("deck-service: {note}");
    }
    let queue_repos = config.queue_repos();
    if !standby && !queue_repos.is_empty() {
        // auto_enqueue の前の独立レビュー。統括 bot と同じモデルの使い捨てのプロセスとして動かす。
        // キューに入れるかの判断は、AI でなく決まりで行う。
        let reviewer = ClaudePrReviewer::new(
            ProcessCliLauncher::default(),
            review_dir.clone(),
            config.default_models().coordinator,
        );
        let mut queue = MergeQueue::new(
            queue_repos,
            Arc::new(GitHubMergeQueue::default().with_accounts(gh_accounts.clone())),
            Arc::new(SystemDeployer),
            Arc::new(reviewer),
        );
        // 2人目のレビュー担当（別の会社のモデル、#685）。1人目が通した PR のうち、決めた区画か
        // ファイルに触るものを読む。merge を止めるのは再現を付けた「誤り」だけ。
        if let Some(settings) = &second_review {
            let second = AntigravityPrReviewer::new(
                settings.program.clone(),
                review_dir.join("antigravity"),
                settings.model.clone(),
            )
            .with_timeout(settings.timeout);
            eprintln!(
                "deck-service: 別の目のレビュー: {}（区画 {}、ファイル {} 件）",
                second.name(),
                settings.lanes.join("・"),
                settings.paths.len()
            );
            queue = queue.with_second_review(SecondReview {
                reviewer: Arc::new(second),
                lanes: settings.lanes.clone(),
                paths: settings.paths.clone(),
            });
        }
        service.enable_merge_queue(queue)?;
        // main へ入れる前の材料と、main への Draft の PR（#252）。対象はキューのリポジトリだけ。
        service.enable_releases(deck_service::ReleaseDesk::open(
            Arc::new(GitHubRelease::default().with_accounts(gh_accounts.clone())),
            &settings.data_dir,
        ))?;
    }
    // 「ブランチの CI が赤くなったら」の予定が読む（#843）。見る予定がなければ、読みに行かない。
    if !standby {
        let ci = GitHubBranchCi::new(gh_accounts.clone());
        service.enable_branch_ci(Arc::new(ci))?;
    }
    // Slack の読み取り。トークンはファイルの場所だけを curl に渡し、サービスは中身を読まない。
    if let Some(slack) = config.slack.as_ref().filter(|_| !standby) {
        let web = SlackWeb::new(
            Arc::new(SystemRunner {
                timeout: Duration::from_secs(30),
                ..Default::default()
            }),
            slack.token_file.clone(),
        );
        let reader = SlackReader::new(Arc::new(web), slack.channels());
        service.enable_slack(SlackAccess::new(
            reader,
            settings.data_dir.join("slack-seen.json"),
            slack.check_every(),
        ))?;
    }
    // Deck 自身の不具合の出し先（#796）。動いている版のリポジトリを持つ企画があるときだけ、bot に道具を出す。
    if let Some(reports) = deck_service::DeckReports::from_config(
        &config,
        deck_service::Deployer::running(&SystemDeployer),
    ) {
        service.enable_deck_reports(reports)?;
    }
    // 判断待ちの通知。画面で変えた値は notifications.json に残し、設定ファイルの ntfy に重ねる（#355）。
    let notifications = Arc::new(deck_service::Notifications::load(
        config.ntfy(),
        settings.data_dir.join("notifications.json"),
    )?);
    service.enable_notifications(notifications.clone())?;
    // おやすみモード（#412）。ON・OFF と終わる時刻を overnight.json に残す。
    service.load_overnight(settings.data_dir.join("overnight.json"))?;
    // 作業場所で開くターミナル（#170）。使うかは画面のスイッチで決め、既定は切れている。
    if !standby {
        service.enable_terminals(&settings.data_dir, config.exclusions(Path::new(&home)))?;
        match service.enable_screen(&settings.data_dir, &mcp_base) {
            Ok(true) => eprintln!("deck-service: 作業のセッションに、画面を開く道具を渡す"),
            Ok(false) => {}
            Err(error) => eprintln!("deck-service: {error}（画面を開く道具は渡さない）"),
        }
    }
    let mut background = Vec::new();
    if !standby {
        service.settle_removed_projects();
        service.begin_clones();
        background = spawn_background(service.clone(), config.intervals());
        background.push(spawn_board_tick(service.clone()));
        if let Some((workspaces, clones)) = cleaner {
            background.push(spawn_cleanup(service.clone(), workspaces, clones));
        }
        background.push(spawn_clone_refresh(service.clone()));
        background.push(deck_service::spawn_push(service.clone(), notifications));
        background.push(spawn_overnight_tick(service.clone()));
        background.push(spawn_release_tick(service.clone()));
        if config.slack.is_some() {
            background.push(spawn_slack_tick(service.clone()));
        }
        if let Some(preview) = config.preview.clone() {
            service.enable_preview_proxy(preview)?;
            background.extend(spawn_preview_proxy(service.clone()));
        }
    }

    let mut app = router_with_web(service.clone(), config.web_dir.clone());
    if standby {
        app = app.layer(axum::middleware::from_fn(read_only));
    }
    let mut servers = JoinSet::new();
    let mcp_app = mcp_router(service.clone());
    servers.spawn(async move { axum::serve(mcp, mcp_app).await });
    if let Some((listener, export)) = traces {
        let receiver = deck_service::TraceReceiver::new(service.clone(), export.secret);
        let trace_app = deck_service::trace_router(receiver);
        servers.spawn(async move { axum::serve(listener, trace_app).await });
    }
    if let Some(cloud) = cloud {
        println!(
            "deck-service: クラウドの MCP: http://{}{}",
            cloud.local_addr()?,
            deck_service::CLOUD_MCP_PATH
        );
        let mut cloud_app = cloud_router(service.clone());
        if standby {
            cloud_app = cloud_app.layer(axum::middleware::from_fn(read_only));
        }
        servers.spawn(async move { axum::serve(cloud, cloud_app).await });
    }
    // Claude Duet の窓口は、MCP の待ち受けを始めてから起こす。
    let gateway = match duet.filter(|_| !standby) {
        Some(duet) => Some(DuetGateway::start(duet, &mcp_base)?),
        None => None,
    };
    for (bind, listener) in listeners {
        println!("deck-service: http://{bind}/");
        let app = app.clone();
        // 見出しを信じてよいかを相手のアドレスで決めるので、相手（deck-entry の後ろでは入口が PROXY の
        // 行で伝える本当の相手）を要求に付ける。見出しを使わなくても、入口がいつ行を送ってきてもよいように、
        // loopback の相手からの行はいつも読んで除く（#148）。
        servers.spawn(async move {
            axum::serve(
                ClientAddressListener::new(listener),
                app.into_make_service_with_connect_info::<ClientAddr>(),
            )
            .await
        });
    }

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
        Some(finished) = servers.join_next() => Err(format!("待ち受けが止まった: {finished:?}")),
    };
    println!("deck-service: 止める");
    // 定期の処理を先に止め、新しい取得を始めないようにする。
    for task in background {
        task.abort();
    }
    // 取得中の `gh` などを打ち切る。待つと、応答しないときに実行の上限まで終われない（#37）。
    // 書き込みのコマンドは打ち切らず、終わるのを待つ（[`SystemRunner::stop_running`]）。
    deck_sources::stop_commands();
    // 使い捨ての `claude` も同じく打ち切る。待つと、答えの時間の上限まで終われない（#837）。
    deck_agent::stop_disposable_runs();
    if let Some(gateway) = gateway {
        tokio::task::spawn_blocking(move || gateway.stop()).await?;
    }
    // 子プロセスを終わらせて、終わりを記録してから抜ける。
    tokio::task::spawn_blocking(move || service.shutdown()).await?;
    Ok(result?)
}

/// 待機の起動では読むだけの要求（GET・HEAD）だけを受ける。本物の作業フォルダやリポジトリで
/// セッションを起こしたり、掲示板へ書いたりしないため。
async fn read_only(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;
    if request.method() == Method::GET || request.method() == Method::HEAD {
        next.run(request).await
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "待機の起動では書き込みを受けない",
        )
            .into_response()
    }
}

/// 掲示板の見回りの間隔。
const BOARD_TICK: Duration = Duration::from_secs(60);

/// 掲示板の見回り：見直しの Claude を起こし、確認済みの増加を知らせる。掲示板がなければ何もしない。
fn spawn_board_tick(service: Arc<Service>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(BOARD_TICK);
        loop {
            tick.tick().await;
            let service = service.clone();
            if let Err(error) =
                tokio::task::spawn_blocking(move || service.cloud_board_tick()).await
            {
                eprintln!("deck-service: 掲示板の見回りが止まった: {error}");
            }
        }
    })
}

/// おやすみモード（#412）の夜が終わったかを見る間隔。
const OVERNIGHT_TICK: Duration = Duration::from_secs(60);

/// おやすみモードの夜が終わったら、朝のまとめを携帯の通知で1通送る。期限の近い判断待ちの知らせ
/// （#268）、1日の目安に届いた企画の判断待ちの朝のまとめ（#272）、閉じた判断待ちの見た時刻の数え（#237・#254）と、週に1回の費用の見張り（#229 の③）と表示の速さの見張り（#243）、「使っていいよ」の期限（#865）、`gh` の名義の関門が止めた記録（#306）も、同じ1分ごとに見る。
fn spawn_overnight_tick(service: Arc<Service>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(OVERNIGHT_TICK);
        loop {
            tick.tick().await;
            let service = service.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                service.overnight_tick();
                service.remind_deadlines();
                service.go_ahead_tick();
                service.attention_digest_tick();
                service.settle_attention_seen();
                service.cost_watch_tick();
                service.perf_watch_tick();
                service.gh_gate_tick();
                service.sweep_screens();
            })
            .await
            {
                eprintln!("deck-service: おやすみモードの見回りが止まった: {error}");
            }
        }
    })
}

/// main への PR を作るかの答えを見る間隔。利用者が選んでから、これだけ待てば作り始める。
const RELEASE_TICK: Duration = Duration::from_secs(10);

/// 「作る」と答えた材料から、main への Draft の PR を作る（#252）。
fn spawn_release_tick(service: Arc<Service>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(RELEASE_TICK);
        loop {
            tick.tick().await;
            let service = service.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || service.release_tick()).await {
                eprintln!("deck-service: main への PR の見回りが止まった: {error}");
            }
        }
    })
}

/// Slack の新しい発言を見るかを判断する間隔。実際に見るのは設定の `check_minutes` ごと。
const SLACK_TICK: Duration = Duration::from_secs(60);

/// 決めた Slack のチャンネルに新しい発言があれば、統括 bot に知らせる。
fn spawn_slack_tick(service: Arc<Service>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SLACK_TICK);
        loop {
            tick.tick().await;
            let service = service.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || service.slack_tick()).await {
                eprintln!("deck-service: Slack の見回りが止まった: {error}");
            }
        }
    })
}

/// Deck が用意した clone を新しくする間隔（#419）。
const CLONE_REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// 画面から足した企画の clone を、定期的に `origin` の今の中身へ進める。bot が読むのはこの中身なので。
fn spawn_clone_refresh(service: Arc<Service>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CLONE_REFRESH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let service = service.clone();
            let done = tokio::task::spawn_blocking(move || service.refresh_clones()).await;
            if let Err(error) = done {
                eprintln!("deck-service: clone の更新が止まった: {error}");
            }
        }
    })
}

/// PR がマージされたか閉じられた作業の worktree を片付ける間隔。
const CLEANUP_INTERVAL: Duration = Duration::from_secs(600);

/// 設定の `cleanup_merged_worktrees` で頼まれたときだけ、PR が終わった worktree を定期的に片付ける。
/// 片付けたものはログ（journal）に1件1行で残す。
fn spawn_cleanup(
    service: Arc<Service>,
    workspaces: Workspaces,
    clones: DeckClones,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CLEANUP_INTERVAL);
        loop {
            tick.tick().await;
            let service = service.clone();
            let workspaces = clones.workspaces(&workspaces);
            let swept = tokio::task::spawn_blocking(move || {
                let state = service.snapshot().map_err(|error| error.message)?;
                // セッションの様子は、片付ける worktree ごとに読み直す。
                let sessions = || {
                    service
                        .snapshot()
                        // 端末を開いている worktree には触らない。
                        .map(|state| service.hold_for_terminals(state.sessions))
                        .map_err(|error| error.message)
                };
                let guarded = |dir: &Path| service.is_guarded(dir);
                Ok::<_, String>(workspaces.clean_merged(&state.works, sessions, guarded))
            })
            .await;
            match swept {
                Ok(Ok(sweep)) => {
                    for path in sweep.removed {
                        println!(
                            "deck-service: PR が終わった worktree を外した: {}",
                            path.display()
                        );
                    }
                    for path in sweep.cleared {
                        println!(
                            "deck-service: PR が終わった worktree の target/ を消した（変更が残るので worktree は残す）: {}",
                            path.display()
                        );
                    }
                }
                Ok(Err(error)) => {
                    eprintln!("deck-service: worktree の片付けで状態を読めない: {error}")
                }
                Err(error) => eprintln!("deck-service: worktree の片付けが止まった: {error}"),
            }
        }
    })
}
