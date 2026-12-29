//! 本物の `claude` を子プロセスとして起動する [`CliLauncher`]。

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deck_api::SessionRole;
use serde_json::json;

use crate::{
    AgentError, CHAT_TOOLS, COORDINATOR_MCP_TOOLS, ClaudeCodeExecutor, CliChild, CliInput,
    CliLauncher, CliReader, CliWriter, Executor, ExecutorRoute, HeldChild, LaunchFailure,
    LaunchSpec, PreparedLaunch, ProcessExit, RemoteHost, SshKeys, StartFrom, Supervision,
    WORK_ASK_RULES,
    exec_cgroup::{ExecCell, ExecCgroup, ExecRoot},
    launch_push_branch, own_push_rules,
};

/// 普通の会話用のセッションでも読ませないファイル。`--restricted` は利用者の設定の deny を
/// 読まないので、ここで渡し直す。
const CHAT_DENY_RULES: [&str; 9] = [
    "Read(**/.env)",
    "Read(**/.env.*)",
    "Read(~/.ssh/**)",
    "Read(~/.gnupg/**)",
    "Read(~/.claude/.credentials.json)",
    "Read(~/.claude.json)",
    "Read(~/.codex/**)",
    "Read(~/.config/**)",
    "Read(~/.orca/**)",
];

/// 作業のセッションに使わせない道具（会話用と統括 dot は `dontAsk` なので、許可した道具だけが動く）。
///
/// - `AskUserQuestion`：選択式の質問は PermissionDecision で答えを返せないので、本文で質問させる。
/// - Deck の窓口（`/mcp-cloud`）の、利用者の代わりに決めたことを届ける道具。Claude Code は claude.ai の
///   ログインで動くとき claude.ai のコネクタを自動で使えるようにするので、利用者が Duet につないだ窓口が
///   ここにも見えうる。bot が自分の判断待ちに自分で答えたり、採用を自分で進めたりできないように外す
///   （#791）。コネクタの名前は利用者が決めるので、サーバーの名前は glob で受ける。
const DISALLOWED_TOOLS: [&str; 3] = [
    "AskUserQuestion",
    "mcp__*__answer_attention",
    "mcp__*__adopt_track",
];

/// Deck のサービスが別の Claude Code や Orca の中から起動されたときに、親のセッションの情報として
/// 引き継いではいけない環境変数。`ORCA_` で始まるものも落とす。
const SESSION_ENV: [&str; 14] = [
    "CLAUDECODE",
    "CLAUDE_AGENT_SDK_VERSION",
    "CLAUDE_CODE_ARTIFACT",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    // サービスのユニットだけに当てた指定（#773）。
    crate::exec_cgroup::ENABLE_ENV,
];

/// `claude -p` の引数。プロンプトは引数でなく stdin に書く。
pub fn claude_args(spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
    if let StartFrom::Resume(id) | StartFrom::Fork(id) = &spec.start
        && !deck_api::is_plain_id(&id.0)
    {
        // `-` で始まる値は別の指定として読まれ、空白や記号は SSH の先で別の語になりうる。
        return Err(AgentError::Spawn(format!("セッション ID が不正: {id:?}")));
    }
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .map(String::from)
    .into();
    let mut push = |flag: &str, value: &str| {
        args.push(flag.to_string());
        args.push(value.to_string());
    };

    // 新しく付ける ID も、`--resume` の値と同じ形に限る（#17）。
    let new_id = || match &spec.session_id {
        Some(id) if deck_api::is_plain_id(&id.0) => Ok(id.0.clone()),
        Some(id) => Err(AgentError::Spawn(format!("セッション ID が不正: {id:?}"))),
        None => Err(AgentError::Spawn("セッション ID が決まっていない".into())),
    };
    match &spec.start {
        StartFrom::New => push("--session-id", &new_id()?),
        StartFrom::Resume(from) => push("--resume", &from.0),
        StartFrom::Fork(from) => {
            push("--resume", &from.0);
            push("--session-id", &new_id()?);
        }
    }
    // 呼ぶ側の値が `-` で始まると、`claude` は別の指定として読む。設定の検証と同じ決まりをここでも守る。
    for (flag, value) in [
        ("--model", &spec.model),
        ("--permission-mode", &spec.permission_mode),
        ("--mcp-config", &spec.mcp_config),
    ] {
        if value
            .as_deref()
            .is_some_and(|v| v.trim().is_empty() || v.starts_with('-'))
        {
            return Err(AgentError::Spawn(format!("{flag} の値が不正")));
        }
    }
    if let Some(model) = &spec.model {
        push("--model", model);
    }
    if let Some(effort) = spec.effort {
        push("--effort", effort.as_str());
    }

    // 会話用と統括 dot は、読み取りのツールだけを持つ。
    let read_only = matches!(spec.role, SessionRole::Chat | SessionRole::Coordinator);
    if read_only {
        let tools: Vec<&str> = CHAT_TOOLS
            .into_iter()
            .filter(|tool| spec.allowed_tools.iter().any(|allowed| allowed == tool))
            .collect();
        push("--tools", &tools.join(","));
        // 権限のモードは呼ぶ側の指定を使わない。確認が要る操作はすべて断る。
        push("--permission-mode", "dontAsk");
        let settings = json!({ "permissions": { "deny": CHAT_DENY_RULES } });
        push("--settings", &settings.to_string());
        if spec.role == SessionRole::Coordinator {
            // `dontAsk` では、許可した MCP のツールだけが動く。呼ぶ側の指定は使わない。
            if let Some(config) = &spec.mcp_config {
                push("--mcp-config", config);
                push("--allowedTools", &COORDINATOR_MCP_TOOLS.join(","));
            }
            for dir in &spec.add_dirs {
                let dir = dir.to_str().filter(|dir| !dir.starts_with('-'));
                let dir =
                    dir.ok_or_else(|| AgentError::Spawn("読むフォルダの指定が不正".into()))?;
                push("--add-dir", dir);
            }
        }
    } else {
        push("--permission-prompt-tool", "stdio");
        // 利用者が足した MCP サーバー（#88）は作業用のセッションにだけ渡す。ファイルはサービスの PC の
        // ものなので、別の端末で動くセッションには渡さない。`--strict-mcp-config` は付けず、作業フォルダの
        // `.mcp.json` や利用者の設定のサーバーも今までどおり使う。ツールは許可に足さないので、使うときは
        // 権限の確認（リスクの段階）を通る。
        if spec.role == SessionRole::Work
            && spec.remote.is_none()
            && let Some(config) = &spec.mcp_config
        {
            push("--mcp-config", config);
        }
        // 戻せる操作を聞かずに進める決まり（#810）では、許可の規則を渡さず、すべて Deck が決める。
        let autonomous = crate::autonomy::applies(spec);
        if autonomous {
            for (flag, value) in
                crate::autonomy::launch_args(spec, &CHAT_DENY_RULES, &DISALLOWED_TOOLS)
            {
                push(flag, &value);
            }
        }
        if let Some(mode) = spec.permission_mode.as_ref().filter(|_| !autonomous) {
            push("--permission-mode", mode);
        }
        let mut allowed = spec.allowed_tools.clone();
        // 作業用のセッションは、自分のブランチ（Deck が作業のために用意して記録したもので、今も
        // checkout されているもの。[`launch_push_branch`]）だけを、名前を書いた決まった形で確認なしに
        // push できる（[`own_push_rules`]）。記録がないとき、再開のときに記録と違うブランチにいるときは
        // 足さない。別の端末で動くセッションの作業フォルダはここからは読めないので足さない。
        if spec.role == SessionRole::Work
            && spec.remote.is_none()
            && let Some(branch) = launch_push_branch(spec.push_branch.as_deref(), &spec.cwd)
        {
            allowed.extend(own_push_rules(&branch));
        }
        if !autonomous {
            // 戻せない操作は、`auto` の分類器に任せず必ず聞く（#842）。`ask` は確認をすべて省くモードでも
            // 効いてしまうので、利用者がそのモードを選んだときは渡さない。
            if spec.role == SessionRole::Work
                && spec.permission_mode.as_deref() != Some("bypassPermissions")
            {
                let settings = json!({ "permissions": { "ask": WORK_ASK_RULES.as_slice() } });
                push("--settings", &settings.to_string());
            }
            if !allowed.is_empty() {
                push("--allowedTools", &allowed.join(","));
            }
            push("--disallowedTools", &DISALLOWED_TOOLS.join(","));
        }
        // AI の構成のプラグイン（skill など）は作業用のセッションにだけ渡す。パスはサービスの PC のものなので、
        // 別の端末で動くセッションには渡さない。
        if spec.role == SessionRole::Work && spec.remote.is_none() {
            for dir in &spec.plugin_dirs {
                let text = dir
                    .to_str()
                    .filter(|text| dir.is_absolute() && !text.chars().any(char::is_control));
                let text = text
                    .ok_or_else(|| AgentError::Spawn("プラグインのフォルダの指定が不正".into()))?;
                push("--plugin-dir", text);
            }
        }
    }

    if !spec.system_prompt_files.is_empty() || !spec.system_prompt_texts.is_empty() {
        let mut texts = Vec::new();
        for path in &spec.system_prompt_files {
            let text = fs::read_to_string(path)
                .map_err(|error| AgentError::Spawn(format!("{}: {error}", path.display())))?;
            texts.push(text);
        }
        texts.extend(spec.system_prompt_texts.iter().cloned());
        push("--append-system-prompt", &texts.join("\n\n"));
    }

    if read_only {
        // コマンドを実行するツールと利用者の設定・hooks・MCP を外し、ファイルの読み取りを作業フォルダに
        // 閉じる。
        args.extend(
            [
                "--restricted",
                "--strict-mcp-config",
                "--disable-slash-commands",
            ]
            .map(String::from),
        );
    }
    if matches!(spec.start, StartFrom::Fork(_)) {
        args.push("--fork-session".to_string());
    }
    if !spec.persist_session {
        args.push("--no-session-persistence".to_string());
    }
    Ok(args)
}

/// SSH の接続の設定。パスワードを聞かせず（`BatchMode`）、眠った端末は2分ほどで切れたと分かるようにする。
pub const SSH_OPTIONS: [&str; 9] = [
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=30",
    "-o",
    "ServerAliveCountMax=4",
];

/// 端末で打つコマンドの先頭に付ける前置き（sh 互換。ログインシェルが bash でも zsh でも効く）。
///
/// SSH で `ssh host cmd` と入ると、PATH は `/usr/bin:/bin:/usr/sbin:/sbin` だけで、Homebrew の `gh` や
/// `claude` が見えない。ここで PATH に足し、`~/.config/deck/env`（`CLAUDE_CODE_OAUTH_TOKEN` や `GH_TOKEN` など、
/// keychain が SSH で使えない端末の認証）があれば環境変数として読む。ファイルがなければ何もしない。
/// 権限が 600（か 400）でなければ警告だけ出す。読み込み中の出力は両方とも捨て、書き間違いのときも固定の
/// 1文だけを出すので、中身（トークンの断片を含む）はログにも警告にもエラー文にも出ない。
pub const REMOTE_PRELUDE: &str = concat!(
    "PATH=\"/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH\"; export PATH; ",
    "if [ -f \"$HOME/.config/deck/env\" ]; then ",
    "case \"$(ls -Lld \"$HOME/.config/deck/env\")\" in -r[w-]-------*) ;; ",
    "*) echo 'deck: ~/.config/deck/env の権限が 600 でない' >&2 ;; esac; ",
    "set -a; . \"$HOME/.config/deck/env\" >/dev/null 2>&1 || echo 'deck: ~/.config/deck/env を読めない' >&2; set +a; fi; "
);

/// sh と zsh で1語として読まれるように、単引用符で囲む。
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// `ssh` に渡す引数。接続先のログインシェルで `command` を1つの文字列として実行させる。
pub fn ssh_args(destination: &str, command: &str) -> Result<Vec<String>, AgentError> {
    ssh_args_with(&SshKeys::default(), destination, command)
}

/// [`ssh_args`] に、端末ごとの鍵と known_hosts（[`SshKeys`]）を足したもの。
pub fn ssh_args_with(
    keys: &SshKeys,
    destination: &str,
    command: &str,
) -> Result<Vec<String>, AgentError> {
    if destination.is_empty() || destination.starts_with('-') {
        // `-` で始まる値は ssh の指定として読まれる。
        return Err(AgentError::Spawn(format!(
            "SSH の接続先が不正: {destination}"
        )));
    }
    keys.check().map_err(AgentError::Spawn)?;
    let mut args: Vec<String> = SSH_OPTIONS.map(String::from).into();
    args.extend(keys.args());
    args.extend([
        destination.to_string(),
        "--".to_string(),
        format!("{REMOTE_PRELUDE}{command}"),
    ]);
    Ok(args)
}

/// 別の端末で `claude` を起動するシェルの文字列。作業フォルダに移り、Deck の環境変数を付けて起動する。
pub fn remote_command(spec: &LaunchSpec, remote: &RemoteHost) -> Result<String, AgentError> {
    remote_command_for(&ClaudeCodeExecutor, spec, remote)
}

/// [`remote_command`] の実行役を選べるもの。
pub fn remote_command_for(
    executor: &dyn Executor,
    spec: &LaunchSpec,
    remote: &RemoteHost,
) -> Result<String, AgentError> {
    let cwd = spec
        .cwd
        .to_str()
        .ok_or_else(|| AgentError::Spawn("作業フォルダが UTF-8 でない".into()))?;
    // 文の `claude` は、実行役を足すときに実行役の名前にする（#90）。
    if remote.program.is_empty() {
        return Err(AgentError::Spawn("端末の claude のパスがない".into()));
    }
    let mut words = vec!["exec".to_string(), "env".to_string()];
    words.extend(
        executor
            .launch_env()
            .iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    words.push(shell_quote(&remote.program));
    words.extend(executor.args(spec)?.iter().map(|arg| shell_quote(arg)));
    let wait: String = spec
        .wait_ports
        .iter()
        .map(|port| wait_for_port(*port))
        .collect();
    // 企画のアカウント（#646）。前置き（`~/.config/deck/env` を読む）のあとに、そこのトークンを外して
    // フォルダを渡す。
    let account = match &spec.claude_account {
        Some(account) => account.remote_prefix().map_err(AgentError::Spawn)?,
        None => String::new(),
    };
    Ok(format!(
        "{account}{wait}cd {} && {}",
        shell_quote(cwd),
        words.join(" ")
    ))
}

/// 接続先の `127.0.0.1:port` が開くまで、最長で約10秒待つシェルの文字列。`nc` がなければ2秒だけ待つ。
/// sh と zsh のどちらでも読める書き方にする。
fn wait_for_port(port: u16) -> String {
    format!(
        "if command -v nc >/dev/null 2>&1; then i=0; \
         while [ $i -lt 50 ] && ! nc -z 127.0.0.1 {port} >/dev/null 2>&1; do sleep 0.2; i=$((i+1)); done; \
         else sleep 2; fi; "
    )
}

/// `gh` が `GH_CONFIG_DIR` のログインより先に使うトークン（`deck_sources::GH_TOKEN_VARS` と同じ）。
const GH_TOKEN_VARS: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

/// 実行役の CLI（既定は `claude`）を起動する。stderr はサービスのログにそのまま流す。
///
/// [`LaunchSpec::remote`] があれば、`ssh_program` でその端末に入って起動する。
#[derive(Debug, Clone)]
pub struct ProcessCliLauncher {
    pub program: PathBuf,
    pub ssh_program: PathBuf,
    /// 実行役自身のトレースの送り先（#524）。サービスの PC で動かすセッションにだけ渡す。
    pub trace_export: Option<crate::otel::TraceExport>,
    /// 起動する実行役（#90）。既定は [`ClaudeCodeExecutor`]。`program` と食い違わないよう、
    /// [`ProcessCliLauncher::with_executor`] でだけ決める。
    executor: Arc<dyn Executor>,
    /// `program` の版を覚えておく（#225 の③。実行ファイルが変わったときだけ読み直す）。
    version: Arc<crate::CliVersion>,
    /// 実行ごとの cgroup の親（#773）。あるときは、必ず入れてから動かし、入れられなければ起動を断る。
    cells: Option<Arc<ExecRoot>>,
}

impl Default for ProcessCliLauncher {
    fn default() -> Self {
        Self::with_executor(Arc::new(ClaudeCodeExecutor))
    }
}

impl ProcessCliLauncher {
    /// `executor` を、その既定のプログラム名で起動する。
    pub fn with_executor(executor: Arc<dyn Executor>) -> Self {
        Self {
            program: PathBuf::from(executor.default_program()),
            ssh_program: PathBuf::from("ssh"),
            trace_export: None,
            executor,
            version: Arc::default(),
            cells: None,
        }
    }

    /// 使えると確かめた cgroup（[`ExecCgroup`]）の下で動かす。`Off`・`Broken` なら今までどおり動かす。
    pub fn with_exec_cgroup(mut self, exec: &ExecCgroup) -> Self {
        self.cells = exec.root().cloned();
        self
    }

    /// 実行役のプログラムのパスを変える（既定は実行役の名前を PATH から探す）。
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// 実行役自身のトレースを `export` へ送らせる（#524）。送らせられる実行役（Claude Code）だけに効く。
    pub fn with_trace_export(mut self, export: crate::otel::TraceExport) -> Self {
        self.trace_export = Some(export);
        self
    }

    #[cfg(test)]
    pub(crate) fn cells_root(&self) -> Option<&str> {
        self.cells.as_ref().map(|root| root.self_path())
    }

    fn command(&self, spec: &LaunchSpec) -> Result<Command, AgentError> {
        let Some(remote) = &spec.remote else {
            let mut command = Command::new(&self.program);
            command
                .args(self.executor.args(spec)?)
                .current_dir(&spec.cwd);
            for (key, value) in self.executor.launch_env() {
                command.env(key, value);
            }
            // 記録のセッションは、新しく付ける ID か、続けるセッションの ID。
            let session = match &spec.start {
                StartFrom::Resume(id) => Some(id),
                StartFrom::New | StartFrom::Fork(_) => spec.session_id.as_ref(),
            };
            if let (Some(export), Some(session)) = (&self.trace_export, session)
                && let Some(env) = self.executor.trace_env(export, session)
            {
                // サービスの環境にある見出しは、Claude Code が traces の見出しに足して送るので外す
                // （利用者のコレクターの鍵を Deck へ送らせない）。
                for key in crate::otel::INHERITED_HEADERS {
                    command.env_remove(key);
                }
                command.envs(env);
            }
            // `gh` のアカウントのフォルダを渡すときは、サービスの環境のトークンを外す。あると、セッションの
            // 中の `gh` がフォルダのログインでなくトークンのアカウントを使うため。
            if spec.env.iter().any(|(key, _)| key == "GH_CONFIG_DIR") {
                for key in GH_TOKEN_VARS {
                    command.env_remove(key);
                }
            }
            command.envs(spec.env.iter().map(|(key, value)| (key, value)));
            // 企画のアカウント（#646）。フォルダのログインより先に使われる環境のトークンを外す。
            if let Some(account) = &spec.claude_account {
                let dir = account
                    .local_dir(std::env::var_os("HOME").as_deref())
                    .map_err(AgentError::Spawn)?;
                for key in crate::account::token_vars() {
                    command.env_remove(key);
                }
                command.env(crate::CLAUDE_CONFIG_DIR, dir);
            }
            return Ok(command);
        };
        // `spec.env` は別の端末では渡さない。値（`GH_CONFIG_DIR` のフォルダなど）はサービスの PC の
        // パスで、その端末にはないため。端末の `gh` は、その端末のログインのまま使う。
        if !matches!(spec.role, SessionRole::Work | SessionRole::Coordinator) {
            // 会話用は、サービスの PC のファイルを読むので、別の端末では動かさない。dot は、サービスの
            // PC のフォルダが同じパスで見える端末で、MCP へ戻るトンネルを付けて動かす（呼ぶ側が確かめる）。
            return Err(AgentError::Spawn(
                "別の端末で動かせるのは作業用のセッションと統括 dot だけ".into(),
            ));
        }
        let mut command = Command::new(&self.ssh_program);
        command.args(ssh_args_with(
            &remote.keys,
            &remote.ssh,
            &remote_command_for(self.executor.as_ref(), spec, remote)?,
        )?);
        Ok(command)
    }
}

/// サービスの環境の変数のうち、親のセッションの情報として引き継いではいけないものの名前。
pub(crate) fn inherited_session_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> impl Iterator<Item = OsString> {
    vars.into_iter().map(|(key, _)| key).filter(|key| {
        key.to_str()
            .is_some_and(|key| SESSION_ENV.contains(&key) || key.starts_with("ORCA_"))
    })
}

/// 引き継いではいけない変数を子の環境から外す。ただし Deck が `command` に自分で値を付けた変数
/// （実行役の起動の変数の `CLAUDE_CODE_ENTRYPOINT` など）は、その値のまま残す。`Command` は後から
/// 呼んだ `env_remove` が先の `env` に勝つので、付けた変数まで外さないようにする（#555）。
fn drop_inherited_env(command: &mut Command, inherited: impl IntoIterator<Item = OsString>) {
    let set: HashSet<OsString> = command
        .get_envs()
        .filter(|(_, value)| value.is_some())
        .map(|(key, _)| key.to_owned())
        .collect();
    for key in inherited {
        if !set.contains(&key) {
            command.env_remove(key);
        }
    }
}

impl CliLauncher for ProcessCliLauncher {
    type Writer = ProcessCliWriter;
    type Reader = ProcessCliReader;

    fn executor(&self) -> &dyn Executor {
        self.executor.as_ref()
    }

    /// サービスの PC で起動するときだけ読む。別の端末の CLI の版は、その端末の `init` で分かる。
    /// 起動と同じ PATH と作業フォルダで探し、親のセッションの変数と `gh` のトークンは渡さない。
    fn cli_version(&self, spec: &LaunchSpec) -> Option<String> {
        if spec.remote.is_some() {
            return None;
        }
        let args = self.executor.version_args()?;
        let path_var = spec
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| std::ffi::OsStr::new(value.as_str()));
        let mut remove: Vec<OsString> = inherited_session_env(std::env::vars_os()).collect();
        remove.extend(GH_TOKEN_VARS.map(OsString::from));
        self.version.of(
            crate::cli_version::Probe {
                program: &self.program,
                path_var,
                cwd: &spec.cwd,
                args,
            },
            remove,
        )
    }

    fn launch(
        &self,
        spec: &LaunchSpec,
    ) -> Result<CliChild<ProcessCliWriter, ProcessCliReader>, AgentError> {
        if self.cells.is_none() {
            return self
                .spawn_child(spec, None, false)
                .map_err(|failure| failure.error);
        }
        // cgroup を使うときは、止めておいて入れてから動かす。
        let mut child = self.launch_held(spec).map_err(|failure| failure.error)?;
        match child.stdin.release() {
            Ok(()) => Ok(child),
            Err(_) => Err(child.stdin.fail_after_spawn("止めた子を動かせない").error),
        }
    }

    /// サービスの PC（unix）では、実行役のプログラムを動かす前に自分を停止するシェルの下で起こす。親は子が
    /// 停止したのを確かめてから返すので、呼ぶ側は OS のハンドルとプロセスグループを持った状態で開始の可否を
    /// 決められる（[`CliWriter::release`] で動かす）。別の端末（ssh）や unix でない環境は、止められないので
    /// 最初から動かす。
    fn launch_held(&self, spec: &LaunchSpec) -> HeldChild<ProcessCliWriter, ProcessCliReader> {
        self.spawn_child(spec, None, self.can_hold(spec))
    }

    fn launch_prepared(
        &self,
        spec: &LaunchSpec,
        prepared: &PreparedLaunch,
    ) -> HeldChild<ProcessCliWriter, ProcessCliReader> {
        if !self.can_hold(spec) {
            let error = "検査を通った内容からは、止めておける起動先でだけ起こす";
            return Err(AgentError::Spawn(error.into()).into());
        }
        self.spawn_child(spec, Some(prepared), true)
    }

    fn can_hold(&self, spec: &LaunchSpec) -> bool {
        cfg!(unix) && spec.remote.is_none()
    }

    fn supervision(&self, spec: &LaunchSpec) -> Supervision {
        if self.cells.is_some() && self.can_hold(spec) {
            Supervision::ExecutionUnit
        } else {
            Supervision::ProcessWide
        }
    }
}

/// 検査を通った実行先・引数・作業フォルダ。環境は [`ProcessCliLauncher::spawn_child`] が最後に決める。
fn prepared_command(prepared: &PreparedLaunch) -> Result<Command, AgentError> {
    // 名前だけだと PATH から探すので、検査したものと違うものが動き得る。
    let program = prepared.program.as_deref();
    let program = program
        .filter(|program| program.is_absolute())
        .ok_or_else(|| AgentError::Spawn("検査を通った実行ファイルがない".into()))?;
    let mut command = Command::new(program);
    command.args(&prepared.argv).current_dir(&prepared.cwd);
    Ok(command)
}

/// 実行役のプログラムの前に、自分を止めるシェルを挟む。環境・作業フォルダ・引数はそのまま引き継ぐ。
///
/// 写せるのは、環境変数の追加・削除と作業フォルダ・引数だけ。環境を丸ごと消す指定（`env_clear`）は
/// [`Command`] から読み出せず、写せない。だから、親の環境を引き継がない起動では、シェルを挟んだ後で消す
/// （`spawn_child` の最後）。
///
/// `cell` があるときは、再開したあと、実行役に替わる前に、シェル自身が今の cgroup の道のりを確かめ、違えば
/// 実行役を起こさずに終わる。親が cgroup に入れる前に落ち、孤児になったグループに kernel が SIGCONT を送った
/// 場合でも、実行役を cgroup の外で動かさないため。`read` の `-r` は、systemd の道のりにある `\x2d` の逆斜線を
/// 残すのに要る。
fn hold_command(command: &Command, cell: Option<(&str, &Path)>) -> Command {
    let mut held = Command::new("/bin/sh");
    held.arg("-c");
    match cell {
        None => {
            held.arg("kill -STOP $$; exec \"$@\"").arg("deck-hold");
        }
        Some((path, proc_file)) => {
            held.arg(HOLD_IN_CELL)
                .arg("deck-hold")
                .arg(proc_file)
                .arg(format!("0::{path}"));
        }
    }
    held.arg(command.get_program()).args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        held.current_dir(dir);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => held.env(key, value),
            None => held.env_remove(key),
        };
    }
    held
}

/// Codex の実行を、上限なしでは起こさないと決めたときの誤り。理由はログにだけ出す。
fn unlimited(reason: String) -> AgentError {
    eprintln!("deck-agent: Codex の実行に上限を付けられない: {reason}");
    AgentError::Spawn("Codex の実行に上限を付けられない".into())
}

/// 自分を止め、再開したら自分の cgroup を確かめてから実行役に替わる。`$1` は読むファイル、`$2` は期待する行。
const HOLD_IN_CELL: &str = r#"kill -STOP $$
file=$1 want=$2 in=
shift 2
while IFS= read -r line; do
  [ "$line" = "$want" ] && in=1
done < "$file"
[ -n "$in" ] || exit 113
exec "$@""#;

impl ProcessCliLauncher {
    fn spawn_child(
        &self,
        spec: &LaunchSpec,
        prepared: Option<&PreparedLaunch>,
        hold: bool,
    ) -> HeldChild<ProcessCliWriter, ProcessCliReader> {
        // 起こせなかったときに見せる名前。
        let program = prepared.and_then(|prepared| prepared.program.as_deref());
        let program = program.unwrap_or(&self.program);
        let mut command = match prepared {
            Some(prepared) => prepared_command(prepared)?,
            None => self.command(spec)?,
        };
        drop_inherited_env(&mut command, inherited_session_env(std::env::vars_os()));
        // 接続先の実行は、手元の cgroup では終わりを確かめられないので、入れない。
        let cells = self.cells.as_ref().filter(|_| spec.remote.is_none());
        if cells.is_some() && !hold {
            // 止めておけない子は、動き出す前に cgroup へ入れられない。
            return Err(AgentError::Spawn(
                "この起動先は、実行ごとの cgroup に入れてから動かせない".into(),
            )
            .into());
        }
        // 実行ごとの監督単位の目印。診断用で、帰属の判断には使わない。
        if spec.remote.is_none() {
            command.env(group::UNIT_ENV, group::new_unit());
        }
        if hold {
            // 実行役が見つからないのは、これまでどおり起動の失敗として言う（シェルの下だと見えなくなる）。
            let probe = crate::cli_version::Probe {
                program: command.get_program().as_ref(),
                path_var: command
                    .get_envs()
                    .find(|(key, _)| *key == "PATH")
                    .and_then(|(_, value)| value),
                cwd: &spec.cwd,
                args: &[],
            };
            if crate::cli_version::resolve(probe).is_none() {
                let error = std::io::Error::from(ErrorKind::NotFound);
                return Err(AgentError::Spawn(spawn_failure(
                    spec,
                    program,
                    self.executor.default_program(),
                    &error,
                ))
                .into());
            }
        }
        // Codex の実行にだけ上限を付ける。付けられなければ起こさない。
        let limited = self.executor.route() == ExecutorRoute::CodexAppServer;
        let mut cell = match cells {
            Some(root) if limited => Some(root.codex_cell().map_err(unlimited)?),
            Some(root) => Some(root.cell().map_err(AgentError::Spawn)?),
            None if limited => return Err(unlimited("実行ごとの cgroup がない".into()).into()),
            None => None,
        };
        if hold {
            let proc_file = cells.map(|root| root.self_cgroup());
            command = hold_command(
                &command,
                cell.as_ref()
                    .zip(proc_file.as_deref())
                    .map(|(cell, file)| (cell.path(), file)),
            );
        }
        if let Some(prepared) = prepared {
            // 止めるシェルも、親の環境なしで動かす。ここより後で環境を足さない。
            command
                .env_clear()
                .envs(prepared.env.iter().map(|(key, value)| (key, value)))
                .env(group::UNIT_ENV, group::new_unit());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // サービスの PC の子は自分のプロセスグループの頭にする。停止（#773）が子孫まで終わりを確かめ、止められる
        // ように（pgid は子の pid）。別の端末の ssh は、先の子孫を見られないので起こさない。
        #[cfg(unix)]
        if spec.remote.is_none() {
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        let mut child = command.spawn().map_err(|error| {
            if let Some(cell) = &cell {
                // 誰も入れていない。
                cell.finish();
            }
            let name = match &spec.remote {
                Some(remote) => format!("{} の {}", remote.host, remote.program),
                None => program.display().to_string(),
            };
            // 画面に出る文にはパスと OS の生のエラーを入れず、詳しくはログに残す（#375）。
            eprintln!(
                "deck-agent: {name} を {} で起動できない: {error}",
                spec.cwd.display()
            );
            AgentError::Spawn(spawn_failure(
                spec,
                program,
                self.executor.default_program(),
                &error,
            ))
        })?;
        // ここから先は子が存在する。失敗しても「起動しなかった」とは言わず、止めて回収を確かめる。
        let pid = child.id();
        let group = (cfg!(unix) && spec.remote.is_none()).then_some(pid);
        if group.is_some() {
            group::register(pid);
        }
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut writer = ProcessCliWriter {
            child,
            stdin,
            group,
            held: false,
            stopping: false,
            kill_failed: false,
            exit: None,
            cell: cell.take(),
        };
        let Some(stdout) = stdout else {
            return Err(writer.fail_after_spawn("stdin と stdout を開けない"));
        };
        if writer.stdin.is_none() {
            return Err(writer.fail_after_spawn("stdin と stdout を開けない"));
        }
        if hold {
            if !group::wait_stopped(pid, HOLD_WAIT) {
                return Err(writer.fail_after_spawn("子を停止状態にできない"));
            }
            writer.held = true;
        }
        // 止まっている間に入れるので、cgroup の外で子孫が生まれることはない。
        if let Some(cell) = &mut writer.cell
            && let Err(reason) = cell.place(pid)
        {
            eprintln!("deck-agent: {reason}");
            return Err(writer.fail_after_spawn("子を実行ごとの cgroup に入れられない"));
        }
        Ok(CliChild {
            pid,
            stdin: writer,
            stdout: ProcessCliReader {
                stdout: BufReader::new(stdout),
            },
        })
    }
}

/// 停止状態で起こした子が止まるのを待つ長さ。
const HOLD_WAIT: Duration = Duration::from_secs(5);

/// 起動できなかった理由を、パスを出さずに言う。
fn spawn_failure(
    spec: &LaunchSpec,
    program: &Path,
    default_program: &str,
    error: &std::io::Error,
) -> String {
    if let Some(remote) = &spec.remote {
        return format!(
            "{} につないで {default_program} を動かせなかった",
            remote.host
        );
    }
    let name = program.file_name().map_or_else(
        || default_program.to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    if !spec.run_dir().is_dir() {
        return "作業フォルダがもうない".to_string();
    }
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            format!(
                "{name} が見つからない。サービスの PC に {default_program} を入れるか、設定のパスを直す"
            )
        }
        std::io::ErrorKind::PermissionDenied => format!("{name} を実行する権限がない"),
        _ => format!("{name} を起動できなかった"),
    }
}

fn io_error(error: std::io::Error) -> AgentError {
    AgentError::Io(error.to_string())
}

fn process_exit(status: ExitStatus) -> ProcessExit {
    ProcessExit {
        code: status.code(),
    }
}

/// 子プロセスと、取り出す前の stdin。
#[derive(Debug)]
pub struct ProcessCliWriter {
    child: Child,
    stdin: Option<ChildStdin>,
    /// 子が頭のプロセスグループ（サービスの PC で起こしたときだけ。別の端末の ssh は、先の子孫を見られない）。
    group: Option<u32>,
    /// 停止状態で起こして、まだ開始を許可していない。
    held: bool,
    /// 止めると決めた。直接の子を回収する前に、グループの残りへ SIGKILL を送る。
    stopping: bool,
    /// cgroup へ終了を送れないことを、もう記録した（送り直すたびには書かない）。
    kill_failed: bool,
    /// 直接の子を回収した。このあと、グループの番号は使い回され得る。
    exit: Option<ProcessExit>,
    /// 実行ごとの cgroup。あるときは、子孫の有無をここだけで決める。
    cell: Option<ExecCell>,
}

impl ProcessCliWriter {
    /// 子を起こしたあとの失敗：グループごと止めて回収し、子孫までいなくなったかを確かめて返す。
    ///
    /// cgroup に入れられなかった子は、cgroup の空を証拠に使わない（`group_empty` が、止めたままの子のグループで
    /// 決める）。確かめられなければ、子も一緒に返す。
    fn fail_after_spawn(mut self, reason: &str) -> LaunchFailure<Self> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reaped = false;
        loop {
            let _ = self.kill_group();
            // 回収は OS が子の終了を返したときだけ確かめられたとする。`try_wait` のエラーは確認できなかった
            // ことであり、回収済みとは扱わない（未確定のまま残す）。
            let waited = matches!(self.try_wait(), Ok(Some(_)));
            if waited && self.group_empty() == Some(true) {
                reaped = true;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        LaunchFailure {
            error: AgentError::LaunchedThenFailed {
                reason: reason.to_string(),
                group: self.group,
                reaped,
            },
            child: (!reaped).then(|| Box::new(self)),
        }
    }
}

impl ProcessCliWriter {
    /// グループの番号へ信号を送ってよいか。直接の子を回収する前なら、番号は使い回されない。cgroup があるときは
    /// 使わない。
    fn may_signal_group(&self) -> Option<u32> {
        if self.cell.is_some() || self.exit.is_some() {
            return None;
        }
        self.group
    }

    fn reaped(&mut self, status: ExitStatus) -> ProcessExit {
        let exit = process_exit(status);
        self.exit = Some(exit);
        exit
    }

    /// 引き取ったゾンビを除いたあとの、グループの空。
    fn group_alone_empty(&self) -> Option<bool> {
        let group = self.group?;
        group::reap_group_zombies(group);
        group::is_empty(group)
    }
}

impl Drop for ProcessCliWriter {
    fn drop(&mut self) {
        group::unregister(self.child.id());
    }
}

/// 子の標準入力のパイプ。
struct ProcessCliInput(ChildStdin);

impl CliInput for ProcessCliInput {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError> {
        self.0
            .write_all(line.as_bytes())
            .and_then(|()| self.0.write_all(b"\n"))
            .and_then(|()| self.0.flush())
            .map_err(io_error)
    }
}

impl CliWriter for ProcessCliWriter {
    fn take_input(&mut self) -> Option<Box<dyn CliInput>> {
        let stdin = self.stdin.take()?;
        Some(Box::new(ProcessCliInput(stdin)))
    }

    fn kill(&mut self) -> Result<(), AgentError> {
        if self.exit.is_some() {
            // 回収したあとの番号は、別のプロセスのものになり得る。
            return Ok(());
        }
        match self.child.kill() {
            // 終わっているプロセスを止めるのは失敗にしない。
            Err(error) if error.kind() != ErrorKind::InvalidInput => Err(io_error(error)),
            _ => Ok(()),
        }
    }

    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError> {
        if self.exit.is_some() {
            return Ok(self.exit);
        }
        // 止めると決めた実行では、回収（番号を手放す）の前に、グループの残りを止める。
        if self.stopping
            && let Some(group) = self.may_signal_group()
        {
            match group::exited(group, false) {
                Some(false) => return Ok(None),
                Some(true) => group::kill(group),
                None => {}
            }
        }
        match self.child.try_wait() {
            Ok(status) => Ok(status.map(|status| self.reaped(status))),
            // もう自分の子ではない（ほかで回収された）。待っても終わりは見えないので、終了コード不明で回収済みにする。
            Err(error) if group::not_a_child(&error) => {
                self.exit = Some(ProcessExit { code: None });
                Ok(self.exit)
            }
            Err(error) => Err(io_error(error)),
        }
    }

    fn wait(&mut self) -> Result<ProcessExit, AgentError> {
        if let Some(exit) = self.exit {
            return Ok(exit);
        }
        if self.stopping
            && let Some(group) = self.may_signal_group()
            && group::exited(group, true) == Some(true)
        {
            group::kill(group);
        }
        let status = self.child.wait().map_err(io_error)?;
        Ok(self.reaped(status))
    }

    fn process_group(&self) -> Option<u32> {
        self.group
    }

    fn kill_group(&mut self) -> Result<(), AgentError> {
        self.stopping = true;
        if let Some(cell) = &self.cell {
            // 番号の使い回しで別の実行に届くので、グループの番号には送らない。失敗は `group_empty` に出る。
            if let Err(error) = cell.kill()
                && !std::mem::replace(&mut self.kill_failed, true)
            {
                eprintln!("deck-agent: 実行の cgroup に終了を送れない: {error}");
            }
            return self.kill();
        }
        if self.exit.is_some() {
            // 残った子孫は数えて見せるだけにする。確かめてから送るまでの間にも、番号の持ち主は替わり得る。
            return Err(AgentError::Io(
                "直接の子を回収したあとなので、グループの残りには終了を送れない".into(),
            ));
        }
        if let Some(group) = self.group {
            group::kill(group);
        }
        self.kill()
    }

    fn begin_stop(&mut self) {
        self.stopping = true;
    }

    fn release(&mut self) -> Result<(), AgentError> {
        if self.held {
            let group = self
                .group
                .ok_or_else(|| AgentError::Io("止めた子のグループがない".into()))?;
            if !group::resume(group) {
                return Err(AgentError::Io("止めた子を動かせない".into()));
            }
            self.held = false;
        }
        Ok(())
    }

    /// cgroup があるときは、`cgroup.events` の `populated` だけで決める。ないときはグループの空だけを言う。グループ
    /// から抜けた子孫は分からないので、そのときの監督の方式は停止の証拠にならない `ProcessWide`。
    fn group_empty(&self) -> Option<bool> {
        if let Some(cell) = &self.cell {
            let empty = if cell.placed() {
                cell.is_empty()?
            } else {
                // 入れられなかった。cgroup の空は証拠にならないが、止めたままの `/bin/sh` に子孫はいないので、
                // そのグループが空なら誰も残っていない。
                self.group_alone_empty()?
            };
            if empty && self.exit.is_some() {
                cell.finish();
            }
            return Some(empty);
        }
        self.group_alone_empty()
    }
}

/// `cgroup`（とその配下）にいたゾンビを、登録済みの直接の子を除いて回収し、回収できずに残った数を返す。
pub(crate) fn reap_zombies_in(proc: &Path, cgroup: &str) -> usize {
    group::reap_zombies_in(proc, cgroup)
}

/// プロセスグループの操作（unix だけ）。
mod group {
    /// 子が停止（SIGSTOP）するのを `wait` まで待つ。止まったら `true`。止まらずに終わった・待ちきれない
    /// ときは `false`。
    #[cfg(unix)]
    pub(super) fn wait_stopped(pid: u32, wait: std::time::Duration) -> bool {
        use rustix::process::{Pid, WaitOptions, waitpid};
        let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
            return false;
        };
        let deadline = std::time::Instant::now() + wait;
        loop {
            match waitpid(Some(pid), WaitOptions::UNTRACED | WaitOptions::NOHANG) {
                Ok(Some((_, status))) => return status.stopped(),
                Ok(None) => {}
                Err(_) => return false,
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// 直接の子が終わったかを、回収せずに見る（`wait` なら終わるまで待つ）。見られなければ `None`。
    #[cfg(unix)]
    pub(super) fn exited(pid: u32, wait: bool) -> Option<bool> {
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
        let pid = i32::try_from(pid).ok().and_then(Pid::from_raw)?;
        let mut options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
        if !wait {
            options |= WaitIdOptions::NOHANG;
        }
        waitid(WaitId::Pid(pid), options)
            .ok()
            .map(|status| status.is_some())
    }

    #[cfg(not(unix))]
    pub(super) fn exited(_: u32, _: bool) -> Option<bool> {
        None
    }

    #[cfg(not(unix))]
    pub(super) fn wait_stopped(_: u32, _: std::time::Duration) -> bool {
        false
    }

    /// 待った相手が、このプロセスの子ではない（ECHILD）。
    #[cfg(unix)]
    pub(super) fn not_a_child(error: &std::io::Error) -> bool {
        error.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error())
    }

    #[cfg(not(unix))]
    pub(super) fn not_a_child(_: &std::io::Error) -> bool {
        false
    }

    /// 停止した子のグループを動かす（SIGCONT）。
    #[cfg(unix)]
    pub(super) fn resume(group: u32) -> bool {
        use rustix::process::{Pid, Signal, kill_process_group};
        i32::try_from(group)
            .ok()
            .and_then(Pid::from_raw)
            .is_some_and(|pid| kill_process_group(pid, Signal::CONT).is_ok())
    }

    #[cfg(not(unix))]
    pub(super) fn resume(_: u32) -> bool {
        false
    }

    #[cfg(unix)]
    pub(super) fn kill(group: u32) {
        use rustix::process::{Pid, Signal, getpgrp, kill_process_group};
        // 0 や 1、サービス自身のグループには送らない。
        let Some(pid) = i32::try_from(group).ok().and_then(Pid::from_raw) else {
            return;
        };
        if group <= 1 || pid == getpgrp() {
            return;
        }
        let _ = kill_process_group(pid, Signal::KILL);
    }

    /// グループに1つでもプロセス（ゾンビを含む）が残っているか。送り先がない（ESRCH）ときだけ空と言う。
    #[cfg(unix)]
    pub(super) fn is_empty(group: u32) -> Option<bool> {
        use rustix::io::Errno;
        use rustix::process::{Pid, getpgrp, test_kill_process_group};
        let pid = i32::try_from(group).ok().and_then(Pid::from_raw)?;
        if group <= 1 || pid == getpgrp() {
            return None;
        }
        match test_kill_process_group(pid) {
            Ok(()) => Some(false),
            Err(Errno::SRCH) => Some(true),
            // 送る権限がない＝別の持ち主のプロセスがいる。空とは言えない。
            Err(_) => Some(false),
        }
    }

    /// 直接の子として起こした者の pid（サービスの PC で起こしたもの）。引き取ったゾンビの回収から除く（終わりの状態は
    /// `std::process::Child` が読む）。
    fn registry() -> &'static std::sync::Mutex<std::collections::HashSet<u32>> {
        static REGISTRY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
            std::sync::OnceLock::new();
        REGISTRY.get_or_init(Default::default)
    }

    pub(super) fn register(pid: u32) {
        registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(pid);
    }

    pub(super) fn unregister(pid: u32) {
        registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&pid);
    }

    /// 監督単位の目印を入れる環境変数の名前。
    pub(super) const UNIT_ENV: &str = "DECK_SUPERVISION_UNIT";

    /// 起動ごとに違う、監督単位の目印。
    pub(super) fn new_unit() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(
            "{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// /proc の1項目の読み取り結果。消えたこと（もういない）と、読めなかったこと（観測不能）を分ける。
    #[cfg(target_os = "linux")]
    enum Read<T> {
        Gone,
        Unknown,
        Got(T),
    }

    #[cfg(target_os = "linux")]
    fn read_proc(root: &std::path::Path, pid: u32, file: &str) -> Read<Vec<u8>> {
        match std::fs::read(root.join(pid.to_string()).join(file)) {
            Ok(bytes) => Read::Got(bytes),
            // 読む間に消えた者は、もういない。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Read::Gone,
            // 許可がない・その他の失敗は、消えたのではなく、観測できなかった。
            Err(_) => Read::Unknown,
        }
    }

    /// `/proc/<pid>/stat` から (状態, 親, グループ) を読む。
    #[cfg(target_os = "linux")]
    fn stat(root: &std::path::Path, pid: u32) -> Read<(char, u32, u32)> {
        let bytes = match read_proc(root, pid, "stat") {
            Read::Got(bytes) => bytes,
            Read::Gone => return Read::Gone,
            Read::Unknown => return Read::Unknown,
        };
        let text = String::from_utf8_lossy(&bytes);
        // 「pid (comm) S ppid pgrp ...」。comm に空白や括弧が入りうるので、最後の ')' の後ろを読む。
        let parsed = (|| {
            let rest = text.rsplit_once(')')?.1;
            let mut fields = rest.split_whitespace();
            let state = fields.next()?.chars().next()?;
            let ppid = fields.next()?.parse().ok()?;
            let pgrp = fields.next()?.parse().ok()?;
            Some((state, ppid, pgrp))
        })();
        // 解析できないものは、観測不能。
        parsed.map_or(Read::Unknown, Read::Got)
    }

    /// このプロセスの直接の子（pid、状態、グループ）。/proc の一覧や1項目の読み取り・解析に1つでも失敗したら
    /// `None`（消滅と区別できないので、全体を観測不能にする）。
    #[cfg(target_os = "linux")]
    fn my_children() -> Option<Vec<(u32, char, u32)>> {
        let me = rustix::process::getpid().as_raw_nonzero().get() as u32;
        my_children_in(std::path::Path::new("/proc"), me)
    }

    #[cfg(target_os = "linux")]
    fn my_children_in(root: &std::path::Path, me: u32) -> Option<Vec<(u32, char, u32)>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(root).ok()? {
            let entry = entry.ok()?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            match stat(root, pid) {
                Read::Got((state, ppid, pgrp)) if ppid == me => out.push((pid, state, pgrp)),
                Read::Got(_) | Read::Gone => {}
                Read::Unknown => return None,
            }
        }
        Some(out)
    }

    #[cfg(all(test, target_os = "linux"))]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        const ME: u32 = 100;

        fn root(name: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!("deck-proc-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// 偽の /proc に1つの項目を書く。
        fn entry(root: &std::path::Path, pid: u32, stat: Option<&str>, env: Option<&str>) {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(stat) = stat {
                std::fs::write(dir.join("stat"), stat).unwrap();
            }
            if let Some(env) = env {
                std::fs::write(dir.join("environ"), env).unwrap();
            }
        }

        fn count(root: &std::path::Path) -> Option<usize> {
            my_children_in(root, ME).map(|found| found.len())
        }

        #[test]
        fn a_stat_that_cannot_be_read_or_parsed_is_unknown_not_gone() {
            // 解析できない。
            let a = root("garbage");
            entry(&a, 200, Some("garbage"), None);
            assert_eq!(count(&a), None);
            // 読めない（許可がない）。
            let b = root("stat-perm");
            entry(&b, 200, Some("200 (sh) S 100 200 200 0"), None);
            std::fs::set_permissions(b.join("200/stat"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
            if std::fs::read(b.join("200/stat")).is_err() {
                assert_eq!(count(&b), None);
            }
            // 一覧に出たあと消えた（stat がない）のは、もういない。
            let c = root("vanished");
            entry(&c, 200, None, None);
            assert_eq!(count(&c), Some(0));
        }
    }

    /// 孤児はふつう利用者の systemd か init が引き取って回収する（このプロセスは引き取り先にならない）。このプロセスが
    /// コンテナの pid 1 のときだけは、子孫が終わったあとゾンビで残り、グループの空の確認を妨げる。グループのゾンビだけを、
    /// 登録済みの直接の子（どの実行のものでも）を除いて pid ごとに回収する。
    #[cfg(target_os = "linux")]
    pub(super) fn reap_group_zombies(group: u32) {
        use rustix::process::{Pid, WaitOptions, waitpid};
        let Some(children) = my_children() else {
            return;
        };
        let known = registry().lock().unwrap_or_else(|p| p.into_inner()).clone();
        for (pid, state, pgrp) in children {
            if state == 'Z'
                && pgrp == group
                && pid != group
                && !known.contains(&pid)
                && let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw)
            {
                let _ = waitpid(Some(pid), WaitOptions::NOHANG);
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn reap_group_zombies(_: u32) {}

    /// `cgroup` かその配下で終わったゾンビを pid ごとに回収し、残った数を返す。直接の子は、cgroup に入れる前に
    /// 登録してあるので、ここで先に回収することはない。
    #[cfg(target_os = "linux")]
    pub(super) fn reap_zombies_in(root: &std::path::Path, cgroup: &str) -> usize {
        use rustix::process::{Pid, WaitOptions, waitpid};
        let Ok(entries) = std::fs::read_dir(root) else {
            return 0;
        };
        let known = registry().lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut left = 0;
        for pid in entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| !known.contains(pid))
        {
            if !matches!(stat(root, pid), Read::Got(('Z', _, _))) {
                continue;
            }
            let Read::Got(bytes) = read_proc(root, pid, "cgroup") else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let inside = text
                .lines()
                .filter_map(|line| line.strip_prefix("0::"))
                .map(|path| path.strip_suffix(" (deleted)").unwrap_or(path))
                .any(|path| {
                    path.strip_prefix(cgroup)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                });
            if !inside {
                continue;
            }
            let reaped = i32::try_from(pid)
                .ok()
                .and_then(Pid::from_raw)
                .is_some_and(|pid| matches!(waitpid(Some(pid), WaitOptions::NOHANG), Ok(Some(_))));
            if !reaped {
                left += 1;
            }
        }
        left
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn reap_zombies_in(_: &std::path::Path, _: &str) -> usize {
        0
    }

    #[cfg(not(unix))]
    pub(super) fn kill(_: u32) {}

    #[cfg(not(unix))]
    pub(super) fn is_empty(_: u32) -> Option<bool> {
        None
    }
}

/// 子プロセスの stdout。
#[derive(Debug)]
pub struct ProcessCliReader {
    stdout: BufReader<ChildStdout>,
}

impl CliReader for ProcessCliReader {
    fn read_line(&mut self) -> Result<Option<String>, AgentError> {
        let mut bytes = Vec::new();
        if self
            .stdout
            .read_until(b'\n', &mut bytes)
            .map_err(io_error)?
            == 0
        {
            return Ok(None);
        }
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use deck_api::{HostId, SessionId};

    use super::*;
    use crate::WORK_TOOLS;
    use crate::testing::TempDir;

    /// 試験用のスクリプトを書き、動かせるようになるまで待ってから返す。
    ///
    /// 書いている間にほかの試験が子プロセスを作ると、その子が exec するまで書き込みの fd を持ち続け、
    /// すぐ動かすと `Text file busy`（ETXTBSY）で落ちる。引数 `--probe` で一度動かせたら、その fd は
    /// もう残っていない（新しくできることもない）。
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{body}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..200 {
            match std::process::Command::new(&path)
                .arg("--probe")
                .stdin(std::process::Stdio::null())
                .status()
            {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => {
                    assert!(result.unwrap().success(), "{} を動かせない", path.display());
                    return path;
                }
            }
        }
        panic!("{} が動かせるようにならない", path.display());
    }

    /// 本物の ssh と同じく、指定と接続先を読み飛ばし、`--` のあとの文字列をシェルで実行する。
    const FAKE_SSH: &str = r#"
while [ $# -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    -o) shift 2 ;;
    *) printf '%s\n' "$1" >> "$(dirname "$0")/ssh-args"; shift ;;
  esac
done
exec sh -c "$1""#;

    /// 作業フォルダ、Deck の環境変数、引数を1行ずつ書き出す。
    const PRINTER: &str = r#"
pwd
printf '%s\n' "$CLAUDE_CODE_ENTRYPOINT" "$CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS"
for arg in "$@"; do printf '%s\n' "$arg"; done"#;

    fn remote_spec(cwd: &Path, program: &Path) -> LaunchSpec {
        let mut spec = LaunchSpec::work(cwd);
        spec.session_id = Some(SessionId("new-id".into()));
        spec.model = Some("opus".into());
        spec.allowed_tools = vec!["Bash(git commit -m 'x y')".into(), "Read".into()];
        spec.remote = Some(RemoteHost {
            host: HostId("macbook".into()),
            ssh: "user@laptop".into(),
            keys: SshKeys::default(),
            program: program.to_str().unwrap().into(),
        });
        spec
    }

    /// 起動できないときの文に、サーバのパスと OS の生のエラーを入れない（#375）。
    #[test]
    fn a_failed_launch_names_no_server_path() {
        let dir = TempDir::new();
        let missing = dir.path().join("bin").join("claude");
        let launcher = ProcessCliLauncher {
            program: missing.clone(),
            ..ProcessCliLauncher::default()
        };
        let shown = |spec: &LaunchSpec| match launcher.launch(&LaunchSpec {
            session_id: Some(SessionId("new-id".into())),
            ..spec.clone()
        }) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("起動できてしまった"),
        };
        let message = shown(&LaunchSpec::work(dir.path()));
        assert!(message.contains("claude が見つからない"), "{message}");
        let gone = dir.path().join("gone");
        let message = shown(&LaunchSpec::work(&gone));
        assert!(message.contains("作業フォルダがもうない"), "{message}");
        for message in [
            shown(&LaunchSpec::work(dir.path())),
            shown(&LaunchSpec::work(&gone)),
        ] {
            let root = dir.path().to_str().unwrap();
            assert!(
                !message.contains(root) && !message.contains("os error"),
                "{message}"
            );
        }
    }

    /// Deck のサービスが Claude Code の中から起動されても、子の claude には Deck の起動の目印を付け、
    /// 親のセッションの変数は渡さない（#555）。
    #[test]
    fn a_service_started_inside_claude_code_still_marks_its_child() {
        let dir = TempDir::new();
        let launcher =
            ProcessCliLauncher::default().with_program(script(
            dir.path(),
            "claude",
            r#"printf '%s\n' "$CLAUDE_CODE_ENTRYPOINT" "${CLAUDECODE-unset}" "${ORCA_TOKEN-unset}""#,
        ));
        let spec = LaunchSpec {
            session_id: Some(SessionId("new-id".into())),
            ..LaunchSpec::work(dir.path())
        };
        let mut command = launcher.command(&spec).unwrap();
        let parent = [
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CLAUDECODE", "1"),
            ("ORCA_TOKEN", "x"),
            ("PATH", "/bin"),
        ]
        .map(|(key, value)| (OsString::from(key), OsString::from(value)));
        let names: Vec<OsString> = inherited_session_env(parent).collect();
        assert_eq!(
            names,
            ["CLAUDE_CODE_ENTRYPOINT", "CLAUDECODE", "ORCA_TOKEN"]
        );
        drop_inherited_env(&mut command, names);
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs.contains(&("CLAUDE_CODE_ENTRYPOINT".into(), Some("project-deck".into()))));
        assert!(envs.contains(&("CLAUDECODE".into(), None)));
        assert!(envs.contains(&("ORCA_TOKEN".into(), None)));
        // 偽の claude を動かして、子に届いた値を確かめる。
        let output = command.stdin(Stdio::null()).output().unwrap();
        let lines: Vec<String> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(lines, ["project-deck", "unset", "unset"]);
    }

    /// 別の端末で動く作業用のセッションには、サービスの PC のプラグインのフォルダを渡さない（#292）。
    #[test]
    fn remote_work_session_gets_no_plugin_dirs() {
        let mut spec = remote_spec(Path::new("/remote/work"), Path::new("/c"));
        spec.plugin_dirs = vec![PathBuf::from("/deck/agent-config/s/abc/plugins/dev")];
        let args = claude_args(&spec).unwrap();
        assert!(!args.iter().any(|arg| arg == "--plugin-dir"), "{args:?}");
        spec.remote = None;
        let args = claude_args(&spec).unwrap();
        assert!(args.iter().any(|arg| arg == "--plugin-dir"));
    }

    /// 利用者が足した MCP サーバーは、サービスの PC で動く作業用のセッションにだけ `--mcp-config` で渡し、
    /// ほかの設定のサーバーを外す `--strict-mcp-config` は付けない（#88）。
    #[test]
    fn local_work_session_gets_the_added_mcp_servers() {
        let config = "/deck/data/mcp-servers.launch.json";
        let mut spec = LaunchSpec::work(Path::new("/w"));
        spec.session_id = Some(SessionId("new-id".into()));
        let args = claude_args(&spec).unwrap();
        assert!(!args.iter().any(|arg| arg == "--mcp-config"), "{args:?}");
        spec.mcp_config = Some(config.into());
        let args = claude_args(&spec).unwrap();
        let at = args.iter().position(|arg| arg == "--mcp-config").unwrap();
        assert_eq!(args[at + 1], config);
        // 値は1つで、次は別の指定（`--mcp-config` は空白区切りで続けて読むため）。
        assert!(args.get(at + 2).is_some_and(|next| next.starts_with("--")));
        assert!(!args.iter().any(|arg| arg == "--strict-mcp-config"));
        // 許可には足さない（使うときは権限の確認を通る）。
        assert!(
            !allowed_tools(&spec)
                .iter()
                .any(|tool| tool.starts_with("mcp__"))
        );

        let mut remote = remote_spec(Path::new("/remote/work"), Path::new("/c"));
        remote.mcp_config = Some(config.into());
        let args = claude_args(&remote).unwrap();
        assert!(!args.iter().any(|arg| arg == "--mcp-config"), "{args:?}");

        let mut chat = LaunchSpec::work(Path::new("/w"));
        chat.role = SessionRole::Chat;
        chat.session_id = Some(SessionId("new-id".into()));
        chat.mcp_config = Some(config.into());
        let args = claude_args(&chat).unwrap();
        assert!(!args.iter().any(|arg| arg == "--mcp-config"), "{args:?}");
    }

    fn allowed_tools(spec: &LaunchSpec) -> Vec<String> {
        let args = claude_args(spec).unwrap();
        let at = args.iter().position(|arg| arg == "--allowedTools");
        at.map(|at| args[at + 1].split(',').map(String::from).collect())
            .unwrap_or_default()
    }

    #[test]
    fn work_session_may_push_only_its_own_branch_without_asking() {
        let dir = TempDir::new();
        let cwd = dir.path().join("issue-7");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        std::fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/feature/wire-up\n").unwrap();
        let mut spec = LaunchSpec::work(&cwd);
        spec.session_id = Some(SessionId("new-id".into()));
        // Deck が記録したブランチがなければ、checkout されているブランチでも足さない。
        assert!(
            !allowed_tools(&spec)
                .iter()
                .any(|tool| tool.contains("git push"))
        );
        spec.push_branch = Some("feature/wire-up".into());
        let allowed = allowed_tools(&spec);
        for rule in [
            "Bash(git push origin feature/wire-up)",
            "Bash(git push -u origin feature/wire-up)",
            "Bash(git push --set-upstream origin feature/wire-up)",
        ] {
            assert!(allowed.iter().any(|tool| tool == rule), "{rule}");
        }
        assert_eq!(
            allowed
                .iter()
                .filter(|tool| tool.contains("git push"))
                .count(),
            3,
            "{allowed:?}"
        );
        assert!(!allowed.iter().any(|tool| tool.contains("HEAD")));

        // 統合ブランチを checkout している作業フォルダ、別の端末で動くセッション、会話用には足さない。
        std::fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/develop\n").unwrap();
        assert!(
            !allowed_tools(&spec)
                .iter()
                .any(|tool| tool.contains("git push"))
        );
        std::fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/feature/wire-up\n").unwrap();
        let mut remote = remote_spec(&cwd, Path::new("/c"));
        remote.allowed_tools = WORK_TOOLS.iter().map(|tool| tool.to_string()).collect();
        remote.push_branch = Some("feature/wire-up".into());
        assert!(
            !allowed_tools(&remote)
                .iter()
                .any(|tool| tool.contains("git push"))
        );
        let mut chat = LaunchSpec::chat(&cwd);
        chat.session_id = Some(SessionId("new-id".into()));
        chat.push_branch = Some("feature/wire-up".into());
        assert!(
            !claude_args(&chat)
                .unwrap()
                .iter()
                .any(|arg| arg.contains("git push"))
        );
    }

    #[test]
    fn resumed_work_session_on_another_branch_gets_no_push_rules() {
        let dir = TempDir::new();
        let cwd = dir.path().join("issue-8");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        let mut spec = LaunchSpec::work(&cwd);
        spec.start = StartFrom::Resume(SessionId("old-id".into()));
        spec.push_branch = Some("feature/wire-up".into());
        let pushes = |spec: &LaunchSpec| {
            allowed_tools(spec)
                .into_iter()
                .filter(|tool| tool.contains("git push"))
                .collect::<Vec<_>>()
        };
        // 前の実行でセッションが `git checkout -b` で移ったブランチのまま再開しても、そのブランチにも
        // Deck が記録したブランチにも規則を足さない。
        for head in [
            "ref: refs/heads/anything\n",
            "ref: refs/heads/feature/wire-up-2\n",
            "ref: refs/heads/develop\n",
            "0123456789abcdef0123456789abcdef01234567\n",
        ] {
            std::fs::write(cwd.join(".git/HEAD"), head).unwrap();
            assert!(pushes(&spec).is_empty(), "{head:?}");
        }
        // 記録のブランチに戻っていれば足す。
        std::fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/feature/wire-up\n").unwrap();
        assert_eq!(pushes(&spec).len(), 3);
        // 記録が refs/ の下の名前で統合ブランチを指すものなら、checkout されていても足さない。
        for name in [
            "heads/develop",
            "refs/heads/main",
            "tags/v1",
            "remotes/origin/develop",
        ] {
            std::fs::write(cwd.join(".git/HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
            spec.push_branch = Some(name.into());
            assert!(pushes(&spec).is_empty(), "{name}");
        }
    }

    #[test]
    fn refuses_values_that_would_be_read_as_flags_and_bad_ssh_paths() {
        let dir = TempDir::new();
        for edit in [
            (|spec: &mut LaunchSpec| spec.model = Some("--dangerously-skip-permissions".into()))
                as fn(&mut LaunchSpec),
            |spec| spec.permission_mode = Some("-x".into()),
            |spec| spec.mcp_config = Some("--help".into()),
            |spec| spec.model = Some(" ".into()),
        ] {
            let mut spec = remote_spec(dir.path(), Path::new("/c"));
            spec.remote = None;
            edit(&mut spec);
            assert!(matches!(claude_args(&spec), Err(AgentError::Spawn(_))));
        }
        for path in ["/k h", "/k/%h", "~/.ssh/kh", "relative", "/k\"#x"] {
            let keys = SshKeys {
                identity_file: None,
                known_hosts: Some(path.into()),
            };
            assert!(keys.check().is_err(), "{path}");
            assert!(ssh_args_with(&keys, "mac", "true").is_err(), "{path}");
        }
        // 途中の `~` は ssh が展開しないので通す（設定の検証と同じ）。
        let keys = SshKeys {
            identity_file: Some("/home/u/a~b/key".into()),
            known_hosts: Some("/data/ssh/known_hosts~".into()),
        };
        assert!(keys.check().is_ok());
    }

    #[test]
    fn extra_env_goes_only_to_local_sessions() {
        let dir = TempDir::new();
        let env_of = |spec: &LaunchSpec| -> Vec<(String, Option<String>)> {
            let command = ProcessCliLauncher::default().command(spec).unwrap();
            command
                .get_envs()
                .filter(|(key, _)| {
                    ["GH_CONFIG_DIR", "GH_TOKEN", "GITHUB_TOKEN"]
                        .iter()
                        .any(|name| *key == *name)
                })
                .map(|(key, value)| {
                    let value = value.map(|v| v.to_string_lossy().into_owned());
                    (key.to_string_lossy().into_owned(), value)
                })
                .collect()
        };
        let mut spec = remote_spec(dir.path(), Path::new("/c"));
        spec.env = vec![("GH_CONFIG_DIR".into(), "/deck-gh".into())];
        // 別の端末には、サービスの PC のパスを渡さない。
        assert!(env_of(&spec).is_empty());
        assert!(
            !remote_command(&spec, spec.remote.as_ref().unwrap())
                .unwrap()
                .contains("GH_CONFIG_DIR")
        );
        spec.remote = None;
        // サービスの PC では渡し、トークンは外す（`gh` がフォルダのログインを使うように）。
        assert_eq!(
            env_of(&spec),
            [
                ("GH_CONFIG_DIR".to_string(), Some("/deck-gh".to_string())),
                ("GH_TOKEN".to_string(), None),
                ("GITHUB_TOKEN".to_string(), None),
            ]
        );
        // 渡さないときは、トークンもそのまま。
        spec.env.clear();
        assert!(env_of(&spec).is_empty());
    }

    /// 企画のアカウント（#646）：アカウントがなければ今と同じ。あればサービスの PC では
    /// `CLAUDE_CONFIG_DIR` を付けて3つのトークンを外す。
    #[test]
    fn a_project_account_passes_its_folder_and_drops_the_tokens_locally() {
        let dir = TempDir::new();
        let names = ["CLAUDE_CONFIG_DIR"]
            .into_iter()
            .chain(crate::CLAUDE_TOKEN_VARS)
            .collect::<Vec<_>>();
        let env_of = |spec: &LaunchSpec| -> Vec<(String, Option<String>)> {
            let command = ProcessCliLauncher::default().command(spec).unwrap();
            command
                .get_envs()
                .filter(|(key, _)| names.iter().any(|name| *key == *name))
                .map(|(key, value)| {
                    let value = value.map(|v| v.to_string_lossy().into_owned());
                    (key.to_string_lossy().into_owned(), value)
                })
                .collect()
        };
        let mut spec = LaunchSpec::work(dir.path());
        spec.session_id = Some(SessionId("new-id".into()));
        assert!(env_of(&spec).is_empty());
        spec.claude_account = Some(crate::ClaudeAccount {
            name: "lab".into(),
            config_dir: "/home/u/.claude-lab".into(),
        });
        assert_eq!(
            env_of(&spec),
            [
                ("ANTHROPIC_API_KEY".to_string(), None),
                ("ANTHROPIC_AUTH_TOKEN".to_string(), None),
                ("CLAUDE_CODE_OAUTH_TOKEN".to_string(), None),
                (
                    "CLAUDE_CONFIG_DIR".to_string(),
                    Some("/home/u/.claude-lab".to_string())
                ),
            ]
        );
    }

    /// 偽物の claude を本当に起動し、親の環境にトークンがあっても、子にはフォルダだけが渡る。
    #[test]
    fn a_launched_fake_claude_sees_only_the_account_folder() {
        let dir = TempDir::new();
        let claude = script(
            dir.path(),
            "claude",
            r#"printf '%s|%s|%s|%s\n' "$CLAUDE_CONFIG_DIR" "${ANTHROPIC_API_KEY-unset}" "${ANTHROPIC_AUTH_TOKEN-unset}" "${CLAUDE_CODE_OAUTH_TOKEN-unset}""#,
        );
        let launcher = ProcessCliLauncher::default().with_program(claude);
        let mut spec = LaunchSpec::work(dir.path());
        spec.session_id = Some(SessionId("new-id".into()));
        spec.claude_account = Some(crate::ClaudeAccount {
            name: "lab".into(),
            config_dir: "/srv/lab".into(),
        });
        let output = launcher
            .command(&spec)
            .unwrap()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        // サービスの環境にトークンがあっても、外したので子には渡らない。
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "/srv/lab|unset|unset|unset"
        );
    }

    /// 別の端末では、前置きのあとにトークンを外してフォルダを渡し、そのあとで作業フォルダに移る。
    #[test]
    fn a_remote_command_sets_the_account_after_the_prelude() {
        let mut spec = remote_spec(Path::new("/w"), Path::new("/c"));
        let plain = remote_command(&spec, spec.remote.as_ref().unwrap()).unwrap();
        assert!(!plain.contains("CLAUDE_CONFIG_DIR"));
        spec.claude_account = Some(crate::ClaudeAccount {
            name: "lab".into(),
            config_dir: "~/.claude-lab".into(),
        });
        let command = remote_command(&spec, spec.remote.as_ref().unwrap()).unwrap();
        assert!(
            command.starts_with(
                "unset CLAUDE_CODE_OAUTH_TOKEN ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN; \
                 CLAUDE_CONFIG_DIR=\"$HOME\"/'.claude-lab'; export CLAUDE_CONFIG_DIR; cd '/w' && exec env "
            ),
            "{command}"
        );
        // ssh に渡す文では、~/.config/deck/env を読む前置きが先に来る。
        let args = ssh_args("mac", &command).unwrap();
        let last = args.last().unwrap();
        let prelude = last.find(". \"$HOME/.config/deck/env\"").unwrap();
        let unset = last.find("unset CLAUDE_CODE_OAUTH_TOKEN").unwrap();
        assert!(prelude < unset);
    }

    /// 引数と環境変数が Claude Code と違う実行役（#90）。
    #[derive(Debug)]
    struct OtherAgent;

    impl Executor for OtherAgent {
        fn name(&self) -> &'static str {
            "other_agent"
        }

        fn default_program(&self) -> &'static str {
            "other-agent"
        }

        fn args(&self, _spec: &LaunchSpec) -> Result<Vec<String>, AgentError> {
            Ok(vec!["--json".into()])
        }

        fn launch_env(&self) -> &'static [(&'static str, &'static str)] {
            &[("OTHER_AGENT_CLIENT", "deck")]
        }

        fn session(
            &self,
            spec: &LaunchSpec,
            id: deck_api::SessionId,
            host: deck_api::HostId,
            pid: u32,
        ) -> Box<dyn crate::ExecutorSession> {
            ClaudeCodeExecutor.session(spec, id, host, pid)
        }
    }

    #[test]
    fn the_executor_decides_program_args_and_env() {
        let dir = TempDir::new();
        let export = crate::otel::TraceExport {
            endpoint: "http://127.0.0.1:40123/v1/traces".into(),
            secret: b"secret".to_vec(),
        };
        let launcher =
            ProcessCliLauncher::with_executor(Arc::new(OtherAgent)).with_trace_export(export);
        let mut spec = LaunchSpec::work(dir.path());
        spec.session_id = Some(SessionId("new-id".into()));
        let command = launcher.command(&spec).unwrap();
        assert_eq!(command.get_program(), "other-agent");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--json"]);
        let env: Vec<_> = command
            .get_envs()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        assert!(env.contains(&"OTHER_AGENT_CLIENT".to_string()));
        // Claude Code の環境変数とトレースの設定は、ほかの実行役には付けない。
        assert!(!env.iter().any(|key| key.starts_with("CLAUDE_CODE_")));
        assert!(!env.iter().any(|key| key.starts_with("OTEL_")));
        // 別の端末でも、実行役の環境変数と引数で起動する。
        let remote = RemoteHost {
            program: "/opt/other-agent".into(),
            ..remote_spec(dir.path(), Path::new("/c")).remote.unwrap()
        };
        let mut remote_spec = spec.clone();
        remote_spec.remote = Some(remote);
        let ssh = launcher.command(&remote_spec).unwrap();
        let line = ssh
            .get_args()
            .last()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            line.ends_with("exec env OTHER_AGENT_CLIENT=deck '/opt/other-agent' '--json'"),
            "{line}"
        );
        // セッションの出力も、起動したのと同じ実行役で読む。
        assert_eq!(
            CliLauncher::executor(&launcher).default_program(),
            "other-agent"
        );
        // 既定の実行役は Claude Code。
        let default = ProcessCliLauncher::default();
        assert_eq!(default.program, PathBuf::from("claude"));
        assert_eq!(CliLauncher::executor(&default).default_program(), "claude");
        let claude = remote_command(&remote_spec, remote_spec.remote.as_ref().unwrap()).unwrap();
        assert!(
            claude.contains(
                "exec env CLAUDE_CODE_ENTRYPOINT=project-deck CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1 CLAUDE_CODE_BG_TASKS_REPORT_RUNNING=0 '/opt/other-agent' '-p'"
            ),
            "{claude}"
        );
    }

    #[test]
    fn trace_export_goes_only_to_local_sessions_with_their_own_key() {
        let dir = TempDir::new();
        let export = crate::otel::TraceExport {
            endpoint: "http://127.0.0.1:40123/v1/traces".into(),
            secret: b"secret".to_vec(),
        };
        let launcher = ProcessCliLauncher::default().with_trace_export(export.clone());
        let header_of = |spec: &LaunchSpec| -> Option<String> {
            let command = launcher.command(spec).unwrap();
            command
                .get_envs()
                .find(|(key, _)| *key == "OTEL_EXPORTER_OTLP_TRACES_HEADERS")
                .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
        };
        let mut spec = remote_spec(dir.path(), Path::new("/c"));
        spec.session_id = Some(SessionId("new-id".into()));
        // 別の端末の `claude` からは、サービスの PC の中だけのポートに届かない。
        assert_eq!(header_of(&spec), None);
        spec.remote = None;
        let token = |id: &str| crate::otel::trace_token(b"secret", &SessionId(id.into()));
        assert_eq!(
            header_of(&spec),
            Some(format!("x-deck-trace=new-id.{}", token("new-id")))
        );
        // 続けるときは続けるセッションの鍵、fork は新しいセッションの鍵。
        spec.start = StartFrom::Resume(SessionId("old-id".into()));
        assert_eq!(
            header_of(&spec),
            Some(format!("x-deck-trace=old-id.{}", token("old-id")))
        );
        spec.start = StartFrom::Fork(SessionId("old-id".into()));
        assert_eq!(
            header_of(&spec),
            Some(format!("x-deck-trace=new-id.{}", token("new-id")))
        );
        // サービスの環境の共通の見出しは外す。
        assert!(
            launcher
                .command(&spec)
                .unwrap()
                .get_envs()
                .any(|(key, value)| key == "OTEL_EXPORTER_OTLP_HEADERS" && value.is_none())
        );
        // 送り先がなければ何も足さない。
        let plain = ProcessCliLauncher::default().command(&spec).unwrap();
        assert!(
            plain
                .get_envs()
                .all(|(key, _)| !key.to_string_lossy().starts_with("OTEL_"))
        );
    }

    /// 偽の `claude`：`--version` には版を答え、起動されたら `init` を1行出して stdin が閉じるまで待つ。
    fn versioned_claude(dir: &Path, version: &str, init: &str) -> PathBuf {
        let body = format!(
            "if [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; exit 0; fi\n\
             echo '{init}'\ncat > /dev/null"
        );
        script(dir, "claude", &body)
    }

    /// 起動の前に読んだ CLI の版がセッションの記録に入り、CLI が `init` で知らせた版が届いたら、
    /// そちらに置き換わる（#225 の③）。別の端末の起動では読まない。
    #[test]
    fn a_work_session_carries_the_cli_version_until_init_tells_its_own() {
        use crate::{AgentRuntime, ClaudeRuntime};
        use deck_api::DeckEvent;

        let versions = |runtime: &mut ClaudeRuntime<ProcessCliLauncher>, want: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut seen = Vec::new();
            while std::time::Instant::now() < deadline {
                for event in runtime.drain_events() {
                    if let DeckEvent::SessionUpdated(session) = event {
                        seen.push(session.cli_version);
                    }
                }
                if seen.last().is_some_and(|v| v.as_deref() == Some(want)) {
                    return seen;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{want} が届かない: {seen:?}");
        };

        // init が版を知らせないなら、起動の前に読んだ版のまま。
        let dir = TempDir::new();
        let claude = versioned_claude(
            dir.path(),
            "2.1.33",
            r#"{"type":"system","subtype":"init"}"#,
        );
        let launcher = ProcessCliLauncher::default().with_program(&claude);
        let mut spec = LaunchSpec::work(dir.path());
        // 版は裏で読むので、初めの起動では待たずに「不明」になる。読み終えてから起動する。
        assert_eq!(launcher.cli_version(&spec), None);
        launcher.version.settle();
        assert_eq!(launcher.cli_version(&spec).as_deref(), Some("2.1.33"));
        let mut runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()));
        let started = runtime.start(spec.clone()).unwrap();
        let seen = versions(&mut runtime, "2.1.33");
        assert!(
            seen.iter().all(|v| v.as_deref() == Some("2.1.33")),
            "{seen:?}"
        );
        runtime.close(&started.id).unwrap();

        // init が版を知らせたら、そちらにする。
        let other = TempDir::new();
        let told = versioned_claude(
            other.path(),
            "2.1.33",
            r#"{"type":"system","subtype":"init","claude_code_version":"2.1.40"}"#,
        );
        let launcher_told = ProcessCliLauncher::default().with_program(&told);
        spec.cwd = other.path().to_path_buf();
        launcher_told.cli_version(&spec);
        launcher_told.version.settle();
        let mut runtime = ClaudeRuntime::new(launcher_told, HostId("host".into()));
        let started = runtime.start(spec).unwrap();
        let seen = versions(&mut runtime, "2.1.40");
        assert_eq!(
            seen.first().cloned().flatten().as_deref(),
            Some("2.1.33"),
            "{seen:?}"
        );
        runtime.close(&started.id).unwrap();

        // 別の端末で起動するときは、サービスの PC の CLI を読まない。
        assert_eq!(
            launcher.cli_version(&remote_spec(dir.path(), &claude)),
            None
        );
    }

    /// 版の聞き方を持たない実行役は、版を読まない（`--version` で別のことをする CLI を起こさない）。
    #[test]
    fn an_executor_without_version_args_is_not_asked() {
        let dir = TempDir::new();
        let agent = versioned_claude(dir.path(), "1.0.0", "{}");
        let launcher = ProcessCliLauncher::with_executor(Arc::new(OtherAgent)).with_program(&agent);
        let spec = LaunchSpec::work(dir.path());
        assert_eq!(launcher.cli_version(&spec), None);
        launcher.version.settle();
        assert_eq!(launcher.cli_version(&spec), None);
    }

    #[test]
    fn shell_quote_survives_quotes_and_spaces() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn remote_session_runs_claude_over_ssh_in_the_worktree() {
        let dir = TempDir::new();
        let cwd = dir.path().join("work tree's");
        fs::create_dir(&cwd).unwrap();
        let printer = script(dir.path(), "claude", PRINTER);
        let launcher = ProcessCliLauncher {
            program: PathBuf::from("/nonexistent/claude"),
            ssh_program: script(dir.path(), "ssh", FAKE_SSH),
            ..ProcessCliLauncher::default()
        };
        let spec = remote_spec(&cwd, &printer);
        let CliChild {
            mut stdin,
            mut stdout,
            ..
        } = launcher.launch(&spec).unwrap();
        let mut lines = Vec::new();
        while let Some(line) = stdout.read_line().unwrap() {
            lines.push(line);
        }
        assert_eq!(stdin.wait().unwrap().code, Some(0));
        let mut expected = vec![
            cwd.canonicalize().unwrap().display().to_string(),
            "project-deck".into(),
            "1".into(),
        ];
        expected.extend(claude_args(&spec).unwrap());
        assert_eq!(lines, expected);
        let ssh_args = fs::read_to_string(dir.path().join("ssh-args")).unwrap();
        assert_eq!(ssh_args, "-T\nuser@laptop\n");
    }

    #[test]
    fn remote_dot_waits_for_its_tunnel_then_runs_claude() {
        let dir = TempDir::new();
        let printer = script(dir.path(), "claude", PRINTER);
        let launcher = ProcessCliLauncher {
            program: PathBuf::from("/nonexistent/claude"),
            ssh_program: script(dir.path(), "ssh", FAKE_SSH),
            ..ProcessCliLauncher::default()
        };
        // 開いているポートなら、待たずに起動する。
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = open.local_addr().unwrap().port();
        let mut spec = remote_spec(dir.path(), &printer);
        spec.role = SessionRole::Coordinator;
        spec.wait_ports = vec![port];
        let command = remote_command(&spec, spec.remote.as_ref().unwrap()).unwrap();
        assert!(command.starts_with("if command -v nc"), "{command}");
        assert!(command.contains(&format!("nc -z 127.0.0.1 {port}")));
        let CliChild {
            mut stdin,
            mut stdout,
            ..
        } = launcher.launch(&spec).unwrap();
        let first = stdout.read_line().unwrap();
        while stdout.read_line().unwrap().is_some() {}
        assert_eq!(stdin.wait().unwrap().code, Some(0));
        assert_eq!(
            first,
            Some(dir.path().canonicalize().unwrap().display().to_string())
        );
    }

    #[test]
    fn chat_sessions_do_not_run_remotely_and_bad_destinations_are_refused() {
        let launcher = ProcessCliLauncher::default();
        let mut spec = remote_spec(Path::new("/w"), Path::new("/c"));
        spec.role = SessionRole::Chat;
        assert!(matches!(launcher.command(&spec), Err(AgentError::Spawn(_))));
        assert!(ssh_args("-oProxyCommand=x", "true").is_err());
        assert!(ssh_args("", "true").is_err());
        let args = ssh_args("mac", "cd '/w' && exec x").unwrap();
        assert_eq!(&args[args.len() - 3..][..2], ["mac", "--"]);
        assert_eq!(
            args.last().unwrap(),
            &format!("{REMOTE_PRELUDE}cd '/w' && exec x")
        );
    }

    /// 前置きを `HOME` を替えた sh で動かし、(標準出力, 標準エラー) を返す。
    fn run_prelude(home: &Path, tail: &str) -> (String, String) {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{REMOTE_PRELUDE}{tail}"))
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    #[test]
    fn prelude_extends_path_and_reads_the_env_file_without_leaking_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let home = dir.path();
        // env がなければ PATH を足すだけで、何も出さない。
        let (out, err) = run_prelude(home, "echo \"$PATH:${DECK_TEST_TOKEN-unset}\"");
        assert_eq!(
            out.trim(),
            format!(
                "/opt/homebrew/bin:/usr/local/bin:{}/.local/bin:/usr/bin:/bin:unset",
                home.display()
            )
        );
        assert_eq!(err, "");
        // 600 の env は読んで export する（子のプロセスにも渡る）。
        let config = home.join(".config/deck");
        fs::create_dir_all(&config).unwrap();
        let file = config.join("env");
        fs::write(&file, "DECK_TEST_TOKEN=secret-value-123\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let (out, err) = run_prelude(home, "sh -c 'echo $DECK_TEST_TOKEN'");
        assert_eq!(out.trim(), "secret-value-123");
        assert_eq!(err, "");
        // 600 でなければ警告だけ出し、警告に中身は入れない。
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let (out, err) = run_prelude(home, "sh -c 'echo $DECK_TEST_TOKEN'");
        assert_eq!(out.trim(), "secret-value-123");
        assert!(err.contains("600"), "{err}");
        assert!(!err.contains("secret-value-123"));
        // 400 と、鍵を symlink で置いた場合は警告しない。
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(run_prelude(home, "true").1, "");
        let target = home.join("real-env");
        fs::rename(&file, &target).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(run_prelude(home, "true").1, "");
    }

    #[test]
    fn prelude_keeps_a_broken_env_file_out_of_stdout_and_stderr() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let config = dir.path().join(".config/deck");
        fs::create_dir_all(&config).unwrap();
        let file = config.join("env");
        // トークンが折り返されて2行になった貼り間違い。2行目はコマンドとして実行される。
        fs::write(
            &file,
            "TOKEN=abc\necho secret-out-xyz\nsecret-tail-xyz --flag\n",
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let (out, err) = run_prelude(dir.path(), "echo after");
        assert_eq!(out.trim(), "after");
        assert!(err.contains("読めない"), "{err}");
        assert!(!err.contains("secret-"), "{err}");
    }

    #[test]
    fn ssh_args_add_the_key_files_only_when_given() {
        let plain = ssh_args("mac", "true").unwrap();
        assert!(
            !plain
                .iter()
                .any(|arg| arg == "-i" || arg.contains("KnownHosts"))
        );
        assert_eq!(
            plain,
            ssh_args_with(&SshKeys::default(), "mac", "true").unwrap()
        );
        let keys = SshKeys {
            identity_file: Some("/data/ssh/deck_mac".into()),
            known_hosts: Some("/data/ssh/known_hosts".into()),
        };
        let args = ssh_args_with(&keys, "user@host", "true").unwrap();
        let tail = args.len() - 3 - 6;
        assert_eq!(
            &args[tail..args.len() - 1],
            [
                "-i",
                "/data/ssh/deck_mac",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "UserKnownHostsFile=/data/ssh/known_hosts",
                "user@host",
                "--",
            ]
        );
        // BatchMode などの既定は残る。
        assert!(args.iter().any(|arg| arg == "BatchMode=yes"));
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 生きた（ゾンビでない）プロセスか。
    fn alive(pid: u32) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            !stat
                .rsplit(')')
                .next()
                .unwrap()
                .trim_start()
                .starts_with('Z')
        })
    }

    fn in_cells(
        dir: &Path,
        fake: &Arc<crate::testing::FakeCgroup>,
        body: &str,
    ) -> ProcessCliLauncher {
        ProcessCliLauncher::default()
            .with_program(script(dir, "claude", body))
            .with_exec_cgroup(&fake.ready())
    }

    fn work(dir: &Path) -> LaunchSpec {
        LaunchSpec {
            session_id: Some(SessionId("new-id".into())),
            ..LaunchSpec::work(dir)
        }
    }

    /// 入れて確かめた子だけが、実行役を動かす。道のりにある `\x2d` の逆斜線も一致する。使う指定は子に渡らない。
    #[test]
    fn a_placed_child_runs_after_checking_its_own_cgroup() {
        let dir = TempDir::new();
        let fake = crate::testing::FakeCgroup::new();
        let ran = dir.path().join("ran");
        let body = format!("echo \"[$DECK_EXEC_CGROUP]\" > {}", ran.display());
        let launcher = in_cells(dir.path(), &fake, &body);
        assert_eq!(
            launcher.supervision(&work(dir.path())),
            Supervision::ExecutionUnit
        );
        let mut child = launcher.launch_held(&work(dir.path())).unwrap();
        let cell = child.stdin.cell.as_ref().unwrap().path().to_string();
        assert!(cell.contains(r"\x2d"), "{cell}");
        assert_eq!(
            fs::read_to_string(fake.at(&cell).join("cgroup.procs")).unwrap(),
            child.pid.to_string()
        );
        assert!(!ran.exists());
        child.stdin.release().unwrap();
        assert_eq!(child.stdin.wait().unwrap().code, Some(0));
        assert_eq!(fs::read_to_string(&ran).unwrap(), "[]\n");
        // 直接の子を回収しても、中に残っていれば空と言わない。
        assert_eq!(child.stdin.group_empty(), Some(false));
        fake.set_events(&cell, "populated 0\n");
        assert_eq!(child.stdin.group_empty(), Some(true));
        assert!(!fake.at(&cell).exists(), "片付いていない");
        assert_eq!(child.stdin.group_empty(), Some(true));
    }

    /// cgroup があるときは `populated` だけで決まる。ないときはグループの空までしか言えず、停止の証拠にはならない。
    #[test]
    fn only_the_cgroup_can_be_evidence_of_an_empty_run() {
        for cells in [true, false] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            let launcher = if cells {
                in_cells(dir.path(), &fake, "exit 0")
            } else {
                ProcessCliLauncher::default().with_program(script(dir.path(), "claude", "exit 0"))
            };
            let mut child = launcher.launch_held(&work(dir.path())).unwrap().stdin;
            child.release().unwrap();
            child.wait().unwrap();
            if let Some(cell) = child.cell.as_ref().map(|cell| cell.path().to_string()) {
                assert_eq!(child.group_empty(), Some(false));
                fake.set_events(&cell, "populated 0\n");
                assert_eq!(child.group_empty(), Some(true));
            } else {
                assert_eq!(child.group_empty(), Some(true));
                assert_eq!(
                    launcher.supervision(&work(dir.path())),
                    Supervision::ProcessWide
                );
            }
        }
    }

    /// 実行を起こしても、サービスは孤児の引き取り先（サブリーパー）にならない。なると、離れた子孫が終わったあと、
    /// 回収されないゾンビとしてサービスにたまる。
    #[test]
    fn starting_a_run_does_not_make_the_service_adopt_orphans() {
        for cells in [false, true] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            let mut launcher =
                ProcessCliLauncher::default().with_program(script(dir.path(), "claude", "exit 0"));
            if cells {
                launcher = launcher.with_exec_cgroup(&fake.ready());
            }
            let mut child = launcher.launch_held(&work(dir.path())).unwrap().stdin;
            child.release().unwrap();
            child.wait().unwrap();
            assert_eq!(
                rustix::process::child_subreaper().unwrap(),
                None,
                "cell={cells}"
            );
        }
    }

    /// ほかで回収された子は、もう待てない。終了コード不明で回収済みとし、その番号には何も送らない。
    #[test]
    fn a_child_reaped_elsewhere_counts_as_ended_with_an_unknown_code() {
        let dir = TempDir::new();
        let launcher =
            ProcessCliLauncher::default().with_program(script(dir.path(), "claude", "exit 3"));
        let mut child = launcher.launch(&work(dir.path())).unwrap();
        let pid = rustix::process::Pid::from_raw(child.pid as i32);
        rustix::process::waitpid(pid, rustix::process::WaitOptions::empty()).unwrap();
        let ended = Some(ProcessExit { code: None });
        assert_eq!(child.stdin.try_wait(), Ok(ended));
        assert_eq!(child.stdin.kill(), Ok(()));
        assert!(child.stdin.kill_group().is_err());
    }

    /// 移したあとの道のりが違えば、起動を断って子を回収し、cgroup を消す。実行役は動かない。
    #[test]
    fn a_child_that_did_not_enter_its_cgroup_is_refused_and_reaped() {
        let dir = TempDir::new();
        let fake = crate::testing::FakeCgroup::new();
        fake.stray.store(true, std::sync::atomic::Ordering::SeqCst);
        let ran = dir.path().join("ran");
        let launcher = in_cells(dir.path(), &fake, &format!("touch {}", ran.display()));
        let error = launcher.launch_held(&work(dir.path())).err().unwrap();
        let AgentError::LaunchedThenFailed {
            group: Some(pid),
            reaped: true,
            ..
        } = error.error
        else {
            panic!("{error:?}");
        };
        assert!(!alive(pid) && !ran.exists());
        let root = fake.at(launcher.cells.as_ref().unwrap().self_path());
        assert_eq!(
            fs::read_dir(root)
                .unwrap()
                .flatten()
                .filter(|e| e.path().is_dir())
                .count(),
            0
        );
    }

    /// 親が cgroup に入れる前に落ち、kernel の SIGCONT で動き出した子は、実行役を起こさずに終わる。
    #[test]
    fn a_child_woken_outside_its_cgroup_ends_without_running_the_program() {
        let dir = TempDir::new();
        let ran = dir.path().join("ran");
        let mut command = Command::new(script(
            dir.path(),
            "claude",
            &format!("touch {}", ran.display()),
        ));
        command.current_dir(dir.path());
        for (path, code) in [("/somewhere/else.service/deck-exec-1/e-1", 113), ("", 113)] {
            let mut child = hold_command(&command, Some((path, Path::new("/proc/self/cgroup"))))
                .spawn()
                .unwrap();
            assert!(group::wait_stopped(child.id(), HOLD_WAIT));
            let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
            rustix::process::kill_process(pid, rustix::process::Signal::CONT).unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(code));
        }
        assert!(!ran.exists());
    }

    /// 直接の子を回収したあとの強制終了は、保存したグループの番号に何も送らない。その番号を別の実行が使って
    /// いても生き残る（cgroup があってもなくても）。
    #[test]
    fn a_late_kill_never_reaches_whoever_holds_the_group_number_now() {
        for cells in [false, true] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            let quick =
                ProcessCliLauncher::default().with_program(script(dir.path(), "quick", "exit 0"));
            let quick = if cells {
                quick.with_exec_cgroup(&fake.ready())
            } else {
                quick
            };
            let other = ProcessCliLauncher::default().with_program(script(
                dir.path(),
                "other",
                "while :; do sleep 1; done",
            ));
            let mut old = quick.launch_held(&work(dir.path())).unwrap().stdin;
            old.release().unwrap();
            old.wait().unwrap();
            let mut other = other.launch(&work(dir.path())).unwrap();
            old.group = Some(other.pid);
            let sent = old.kill_group();
            assert_eq!(sent.is_ok(), cells, "{sent:?}");
            if let Some(cell) = &old.cell {
                let kill = fake.at(cell.path()).join("cgroup.kill");
                assert_eq!(fs::read_to_string(kill).unwrap(), "1");
            }
            assert_eq!(
                old.group_empty(),
                Some(false),
                "番号に持ち主がいる間は空と言わない"
            );
            std::thread::sleep(Duration::from_millis(100));
            assert!(alive(other.pid));
            other.stdin.kill_group().unwrap();
            other.stdin.wait().unwrap();
        }
    }

    /// cgroup がなくても、止めると決めた実行では、だれが回収しても、その前に孫が止まる。
    #[test]
    fn descendants_are_stopped_before_the_direct_child_is_reaped() {
        for ask in [false, true] {
            let dir = TempDir::new();
            let pid = dir.path().join("pid");
            let body = format!("sleep 300 & echo $! > {}; read line", pid.display());
            let launcher =
                ProcessCliLauncher::default().with_program(script(dir.path(), "claude", &body));
            let mut child = launcher.launch(&work(dir.path())).unwrap();
            wait_for("孫の pid", || {
                fs::read_to_string(&pid).is_ok_and(|t| t.ends_with('\n'))
            });
            let grandchild: u32 = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
            assert!(alive(grandchild));
            if ask {
                // 入力を閉じて、自分で終わるのを待つ。
                child.stdin.begin_stop();
                drop(child.stdin.take_input());
            } else {
                child.stdin.kill_group().unwrap();
            }
            wait_for("直接の子の終わり", || {
                child.stdin.try_wait().unwrap().is_some()
            });
            wait_for("孫の終わり", || !alive(grandchild));
        }
    }

    /// 親に決まった環境だけを渡して、試験 `name` を起こし直す（親の環境が子に届くかを見るため）。起こし直した側では
    /// `true`。
    #[cfg(target_os = "linux")]
    fn in_a_known_environment(name: &str) -> bool {
        const AGAIN: &str = "DECK_TEST_KNOWN_ENV";
        if std::env::var_os(AGAIN).is_some() {
            return true;
        }
        let output = Command::new("/proc/self/exe")
            .args(["--exact", &format!("process::tests::{name}")])
            .env_clear()
            .envs([
                (AGAIN, "1"),
                ("PATH", "/usr/bin:/bin"),
                ("HOME", "/home/parent"),
                ("GH_TOKEN", "secret"),
                ("OPENAI_API_KEY", "secret"),
                ("ANTHROPIC_API_KEY", "secret"),
                ("CLAUDECODE", "1"),
                ("CLAUDE_CODE_ENTRYPOINT", "parent"),
                ("ORCA_TASK", "1"),
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("1 passed"), "{output:?}");
        false
    }

    /// 届いた引数・環境・作業フォルダを、自分の置き場所に書く実行役。
    #[cfg(target_os = "linux")]
    fn recorder(dir: &Path) -> PathBuf {
        let at = dir.display();
        let body = format!(
            "cat /proc/$$/environ > '{at}/env'\npwd > '{at}/cwd'\n: > '{at}/args'\nfor arg in \"$@\"; do printf '%s\\0' \"$arg\" >> '{at}/args'; done"
        );
        script(dir, "recorder", &body)
    }

    /// 子が終わるのを待ち、[`recorder`] が書いたものを読む。シェルが足す名前は除く。
    #[cfg(target_os = "linux")]
    fn received(
        dir: &Path,
        mut child: ProcessCliWriter,
    ) -> (
        Vec<String>,
        std::collections::BTreeMap<String, String>,
        String,
    ) {
        assert_eq!(child.wait().unwrap().code, Some(0));
        let list = |name: &str| -> Vec<String> {
            let text = fs::read_to_string(dir.join(name)).unwrap();
            text.split_terminator('\0').map(String::from).collect()
        };
        let env = list("env");
        let env = env.iter().map(|item| item.split_once('=').unwrap());
        let env = env.filter(|(key, _)| !["PWD", "SHLVL", "_", "OLDPWD"].contains(key));
        let env = env.map(|(key, value)| (key.to_string(), value.to_string()));
        let cwd = fs::read_to_string(dir.join("cwd")).unwrap();
        (list("args"), env.collect(), cwd.trim_end().to_string())
    }

    /// Codex の実行の cgroup には、子を入れる前に上限を付ける。付けられなければ起こさない。Claude には付けない。
    #[test]
    #[cfg(target_os = "linux")]
    fn a_codex_run_is_limited_or_not_started() {
        for below_unit in [false, true] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            if below_unit {
                fake.move_below_unit();
            }
            let exec = fake.ready();
            let without_cgroup = ProcessCliLauncher::with_executor(Arc::new(
                crate::CodexAppServerExecutor::default(),
            ));
            let codex = without_cgroup.clone().with_exec_cgroup(&exec);
            let prepared = PreparedLaunch {
                program: Some(script(dir.path(), "codex", "exit 0")),
                version: None,
                cwd: dir.path().into(),
                argv: Vec::new(),
                env: Vec::new(),
                approval_policy: None,
                sandbox: None,
                required_capabilities: Vec::new(),
                inputs: None,
            };
            let unlimited = without_cgroup.launch_prepared(&work(dir.path()), &prepared);
            assert!(unlimited.is_err());
            let launched = codex.launch_prepared(&work(dir.path()), &prepared);
            assert_eq!(launched.is_ok(), below_unit);
            if let Ok(child) = launched {
                let mut child = child.stdin;
                let cell = child.cell.as_ref().unwrap().path().to_string();
                let limit = fs::read_to_string(fake.at(&cell).join("memory.max"));
                assert_eq!(limit.unwrap(), "4294967296");
                child.release().unwrap();
                child.wait().unwrap();
            }
        }
    }

    /// 検査を通った内容からの起動では、親の環境も `spec` の引数・環境も届かない。止めるシェルにも効く。
    #[test]
    #[cfg(target_os = "linux")]
    fn a_prepared_launch_receives_only_what_was_prepared() {
        if !in_a_known_environment("a_prepared_launch_receives_only_what_was_prepared") {
            return;
        }
        for cells in [false, true] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            let mut launcher = ProcessCliLauncher::default().with_program("/no/such/claude");
            if cells {
                launcher = launcher.with_exec_cgroup(&fake.ready());
            }
            let other = TempDir::new();
            let mut spec = work(other.path());
            spec.env = vec![("GH_CONFIG_DIR".into(), "/gh".into())];
            let env = [("CODEX_HOME", "/ch"), ("HOME", "/h"), ("PATH", "/bin")];
            let mut prepared = PreparedLaunch {
                program: Some(recorder(dir.path())),
                version: None,
                cwd: dir.path().into(),
                argv: vec!["app-server".into(), "a b".into()],
                env: env.map(|(k, v)| (k.into(), v.into())).into(),
                approval_policy: None,
                sandbox: None,
                required_capabilities: Vec::new(),
                inputs: None,
            };
            let shown = format!("{prepared:?}");
            assert!(shown.contains("CODEX_HOME") && !shown.contains("/ch"));
            let mut child = launcher.launch_prepared(&spec, &prepared).unwrap().stdin;
            child.release().unwrap();
            let (args, mut received, cwd) = received(dir.path(), child);
            assert_eq!(args, prepared.argv);
            assert_eq!(Path::new(&cwd), dir.path().canonicalize().unwrap());
            assert!(received.remove(group::UNIT_ENV).is_some());
            let received = received.iter().map(|(k, v)| (k.as_str(), v.as_str()));
            assert_eq!(received.collect::<Vec<_>>(), env, "cell={cells}");

            // 起こしてしまった子は、止めてから落とす（残すと、出力を待つ外側の試験が終わらない）。
            let refuses = |spec: &LaunchSpec, prepared: &PreparedLaunch| {
                launcher
                    .launch_prepared(spec, prepared)
                    .map(|mut child| child.stdin.kill().and_then(|()| child.stdin.wait()))
                    .is_err()
            };
            // 名前だけの実行先（PATH から探すことになる）と、止めておけない起動先は断る。
            spec.remote = remote_spec(dir.path(), dir.path()).remote;
            assert!(refuses(&spec, &prepared));
            spec.remote = None;
            // 作業フォルダには本当にあるので、絶対パスの検査がなければ動いてしまう。
            spec.cwd = dir.path().into();
            for program in [None, Some("./recorder".into())] {
                prepared.program = program;
                assert!(refuses(&spec, &prepared));
            }
        }
    }

    /// Claude に届くものは、止めておいて起こしても、そのまま起こしても同じ。期待する一覧は、Codex の起動をつなぐ
    /// 前のコードで確かめた。
    #[test]
    #[cfg(target_os = "linux")]
    fn claude_receives_the_parent_environment_and_what_deck_adds() {
        if !in_a_known_environment("claude_receives_the_parent_environment_and_what_deck_adds") {
            return;
        }
        for (held, cells) in [(false, false), (true, false), (true, true)] {
            let dir = TempDir::new();
            let fake = crate::testing::FakeCgroup::new();
            let mut launcher = ProcessCliLauncher::default().with_program(recorder(dir.path()));
            if cells {
                launcher = launcher.with_exec_cgroup(&fake.ready());
            }
            let mut spec = work(dir.path());
            spec.env = vec![("GH_CONFIG_DIR".into(), "/gh".into())];
            let child = if held {
                let mut child = launcher.launch_held(&spec).unwrap().stdin;
                child.release().unwrap();
                child
            } else {
                launcher.launch(&spec).unwrap().stdin
            };
            let (args, mut env, cwd) = received(dir.path(), child);
            assert_eq!(args, claude_args(&spec).unwrap());
            assert_eq!(Path::new(&cwd), dir.path().canonicalize().unwrap());
            assert!(env.remove(group::UNIT_ENV).is_some());
            // カバレッジを測るビルドでは、試験のプログラム自身の環境に、計測の道具がこれを足す。
            env.remove("__LLVM_PROFILE_RT_INIT_ONCE");
            let env: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            assert_eq!(
                env,
                [
                    ("ANTHROPIC_API_KEY", "secret"),
                    ("CLAUDE_CODE_BG_TASKS_REPORT_RUNNING", "0"),
                    ("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1"),
                    ("CLAUDE_CODE_ENTRYPOINT", "project-deck"),
                    ("DECK_TEST_KNOWN_ENV", "1"),
                    ("GH_CONFIG_DIR", "/gh"),
                    ("HOME", "/home/parent"),
                    ("OPENAI_API_KEY", "secret"),
                    ("PATH", "/usr/bin:/bin"),
                ],
                "held={held} cell={cells}"
            );
        }
    }
}
