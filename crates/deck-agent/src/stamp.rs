//! 起動の出所の記録（#225）：セッションをどの実行役と、どの設定で起動したか。
//!
//! 設定は [`LaunchSpec`] の中から、起動のたびに変わらないもの（役割・モデル・推論の強さ・権限・使える
//! ツール・システムプロンプトに足す文とファイル・プラグイン・追加のフォルダ・MCP を渡したか・端末・
//! 足す環境変数の名前）をまとめてハッシュにする。秘密が入りうる値（環境変数の値・MCP の設定の中身）と、
//! セッションごとに違う値（セッション ID・作業フォルダ・最初の発言・再開元）は入れない。システム
//! プロンプトに足すファイルは中身でなくパスを入れる（dot の記憶のように、ターンごとに書き変わるため）。

use deck_api::{LaunchStamp, SessionRole, Timestamp};
use sha2::{Digest, Sha256};

use crate::{LaunchSpec, TierAction};

/// 作っているアプリの画面を開く道具（#1225）の、MCP のサーバーの名前の頭。起動ごとに `_` と乱数
/// （[`SCREEN_SERVER_RANDOM`] 桁の16進）を足す。
pub const SCREEN_MCP_SERVER: &str = "deck_screen";
pub const SCREEN_SERVER_RANDOM: usize = 6;

/// 起動ごとの乱数を外す。そのまま入れると、起こし直すたびに設定を変えたことになる。
fn without_random(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(SCREEN_MCP_SERVER) {
        let end = at + SCREEN_MCP_SERVER.len();
        out.push_str(&rest[..end]);
        rest = &rest[end..];
        let random = rest.strip_prefix('_').and_then(|tail| {
            let hex = tail.get(..SCREEN_SERVER_RANDOM)?;
            hex.bytes()
                .all(|b| b.is_ascii_hexdigit())
                .then(|| &tail[SCREEN_SERVER_RANDOM..])
        });
        rest = random.unwrap_or(rest);
    }
    out.push_str(rest);
    out
}

/// `spec` を `executor` で起動したときの記録。
pub fn launch_stamp(executor: &str, spec: &LaunchSpec, at: Timestamp) -> LaunchStamp {
    LaunchStamp {
        executor: executor.to_string(),
        model: spec.model.clone(),
        effort: spec.effort,
        permission_mode: if crate::autonomy::applies(spec) {
            Some("default".into())
        } else {
            spec.permission_mode.clone()
        },
        settings_hash: settings_hash(executor, spec),
        at,
        // 起動の仕様はモデルを決めた層を知らない。起こす側が決めたときに入れる（#613）。
        model_source: None,
        role_model_saved: false,
        budget_downgraded_from: None,
        // CLI の版は起動するときに読む。起こす側が起動のあとで入れる（[`crate::StartedSession`]、#671）。
        cli_version: None,
        // 作業セッションを起こしたアカウントの名前（#646）。フォルダの道のりは残さない。
        claude_account: spec.claude_account.as_ref().map(|a| a.name.clone()),
        // 作業セッションを既定のログインで起こしたことも残す（名前を残す前の版の記録と分ける）。
        claude_default_login: spec.role == SessionRole::Work && spec.claude_account.is_none(),
    }
}

/// 2つの記録が、起動した時刻のほかは同じか（同じなら追記しない）。モデルを決めた層が変わったときも
/// 追記する（同じモデルでも、手で決めたかどうかが変わるため）。CLI の版は、新しい記録 `b` で版が
/// 読めて、前の記録 `a` と違うときだけ違うとみなす（読めなかった起動では追記しない、#671）。アカウントの
/// 名前か、既定のログインで起こした印が変わったときも追記する（名前を残す前の版の記録のあとでも、1度足して
/// 残す、#646）。
pub fn same_launch(a: &LaunchStamp, b: &LaunchStamp) -> bool {
    (b.cli_version.is_none() || a.cli_version == b.cli_version)
        && a.executor == b.executor
        && a.model == b.model
        && a.model_source == b.model_source
        && a.budget_downgraded_from == b.budget_downgraded_from
        && a.role_model_saved == b.role_model_saved
        && a.effort == b.effort
        && a.permission_mode == b.permission_mode
        && a.settings_hash == b.settings_hash
        && a.claude_account == b.claude_account
        && a.claude_default_login == b.claude_default_login
}

/// 設定のハッシュ（SHA-256 の先頭16桁）。
fn settings_hash(executor: &str, spec: &LaunchSpec) -> String {
    let mut h = Fields(Sha256::new());
    // ハッシュに入れるものを変えたら上げる。足すだけのときは、既定の値（空・`None`）なら入れない
    // ようにすれば、版を上げずに今までのハッシュを保てる（上げると、どのセッションも次の起動で追記になる）。
    h.field("v", "1");
    h.field("executor", executor);
    h.field("role", role(spec.role));
    h.opt("model", spec.model.as_deref());
    h.opt("effort", spec.effort.map(|e| e.as_str()));
    h.opt("permission_mode", spec.permission_mode.as_deref());
    let risk = &spec.risk_policy;
    h.field("risk.read", tier(risk.read));
    h.field("risk.reversible_write", tier(risk.reversible_write));
    h.field("risk.irreversible", tier(risk.irreversible));
    let mut tools: Vec<String> = spec
        .allowed_tools
        .iter()
        .map(|t| without_random(t))
        .collect();
    tools.sort_unstable();
    tools.dedup();
    h.list("allowed_tools", tools);
    h.list(
        "system_prompt_files",
        spec.system_prompt_files.iter().map(|p| p.to_string_lossy()),
    );
    h.list("system_prompt_texts", spec.system_prompt_texts.iter());
    h.list(
        "plugin_dirs",
        spec.plugin_dirs.iter().map(|p| p.to_string_lossy()),
    );
    h.list(
        "add_dirs",
        spec.add_dirs.iter().map(|p| p.to_string_lossy()),
    );
    h.field(
        "mcp_config",
        if spec.mcp_config.is_some() {
            "yes"
        } else {
            "no"
        },
    );
    // 作業用のセッションに渡した MCP サーバーの名前（#88）。空なら入れず、今までのハッシュを保つ。
    if !spec.mcp_server_names.is_empty() {
        let mut names: Vec<String> = spec
            .mcp_server_names
            .iter()
            .map(|name| without_random(name))
            .collect();
        names.sort_unstable();
        names.dedup();
        h.list("mcp_servers", names);
    }
    h.field(
        "persist_session",
        if spec.persist_session { "yes" } else { "no" },
    );
    h.opt("remote", spec.remote.as_ref().map(|r| r.host.0.as_str()));
    let mut env: Vec<&str> = spec.env.iter().map(|(k, _)| k.as_str()).collect();
    env.sort_unstable();
    env.dedup();
    h.list("env_keys", env);
    // 企画の Claude のアカウント（#646）。名前だけを入れ、フォルダの道のりは入れない。なければ入れず、
    // 今までのハッシュを保つ。
    if let Some(account) = &spec.claude_account {
        h.field("claude_account", &account.name);
    }
    // 戻せる操作を聞かずに進める決まり（#810）。なければ入れず、今までのハッシュを保つ。
    if let Some(autonomy) = spec
        .autonomy
        .as_ref()
        .filter(|_| crate::autonomy::applies(spec))
    {
        h.field("autonomy", &without_random(&format!("{autonomy:?}")));
    }
    let digest = h.0.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn role(role: SessionRole) -> &'static str {
    match role {
        SessionRole::Work => "work",
        SessionRole::Chat => "chat",
        SessionRole::Coordinator => "coordinator",
    }
}

fn tier(action: TierAction) -> &'static str {
    match action {
        TierAction::Auto => "auto",
        TierAction::Ask => "ask",
        TierAction::Deny => "deny",
    }
}

/// 名前と値を長さ付きで書く（区切りの文字が値に入っていても、別の組み合わせと同じにならない）。
struct Fields(Sha256);

impl Fields {
    fn bytes(&mut self, b: &[u8]) {
        self.0.update((b.len() as u64).to_le_bytes());
        self.0.update(b);
    }

    fn field(&mut self, name: &str, value: &str) {
        self.bytes(name.as_bytes());
        self.0.update([1]);
        self.bytes(value.as_bytes());
    }

    fn opt(&mut self, name: &str, value: Option<&str>) {
        match value {
            Some(v) => self.field(name, v),
            None => {
                self.bytes(name.as_bytes());
                self.0.update([0]);
            }
        }
    }

    fn list<I, S>(&mut self, name: &str, items: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let items: Vec<S> = items.into_iter().collect();
        self.bytes(name.as_bytes());
        self.0.update((items.len() as u64).to_le_bytes());
        for item in &items {
            self.bytes(item.as_ref().as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deck_api::Effort;

    use super::*;
    use crate::StartFrom;

    fn at(s: &str) -> Timestamp {
        Timestamp::parse_rfc3339(s).unwrap()
    }

    fn spec() -> LaunchSpec {
        let mut spec = LaunchSpec::coordinator("/repo");
        spec.role = SessionRole::Work;
        spec.model = Some("opus".into());
        spec.effort = Some(Effort::High);
        spec.permission_mode = Some("acceptEdits".into());
        spec.allowed_tools = vec!["Read".into(), "Bash".into()];
        spec.env = vec![("GH_CONFIG_DIR".into(), "/secret/gh".into())];
        spec.mcp_config = Some(r#"{"token":"abc"}"#.into());
        spec
    }

    #[test]
    fn the_stamp_names_the_executor_and_the_main_settings() {
        let stamp = launch_stamp("claude_code", &spec(), at("2026-12-14T00:00:00Z"));
        assert_eq!(stamp.executor, "claude_code");
        assert_eq!(stamp.model.as_deref(), Some("opus"));
        assert_eq!(stamp.effort, Some(Effort::High));
        assert_eq!(stamp.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(stamp.settings_hash.len(), 16);
        assert!(stamp.settings_hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn the_hash_ignores_what_changes_per_session_and_secret_values() {
        let base = launch_stamp("claude_code", &spec(), at("2026-12-14T00:00:00Z"));
        let mut other = spec();
        other.cwd = PathBuf::from("/elsewhere");
        other.prompt = Some("別の発言".into());
        other.start = StartFrom::Resume(deck_api::SessionId("s-1".into()));
        other.first_seq = 9;
        other.env = vec![("GH_CONFIG_DIR".into(), "/other/gh".into())];
        other.mcp_config = Some(r#"{"token":"xyz"}"#.into());
        other.allowed_tools = vec!["Bash".into(), "Read".into()];
        let later = launch_stamp("claude_code", &other, at("2026-12-14T01:00:00Z"));
        assert_eq!(base.settings_hash, later.settings_hash);
        assert!(same_launch(&base, &later));
        // モデルを決めた層が変われば、同じ設定でも別の記録。
        let mut sourced = later.clone();
        sourced.model_source = Some(deck_api::ModelSource::Track);
        assert!(!same_launch(&base, &sourced));
        // 役割の既定が、設定ファイルの値から画面で保存した値に変わったときも（#407）。
        sourced.model_source = Some(deck_api::ModelSource::RoleDefault);
        let mut saved = sourced.clone();
        saved.role_model_saved = true;
        assert!(!same_launch(&sourced, &saved));
        // 予算でモデルを下げたかが変わったときも（#721）。
        let mut lowered = sourced.clone();
        lowered.budget_downgraded_from = Some("opus".into());
        assert!(!same_launch(&sourced, &lowered));
    }

    #[test]
    fn a_new_cli_version_is_a_new_launch_but_an_unread_one_is_not() {
        let mut base = launch_stamp("claude_code", &spec(), at("2026-12-14T00:00:00Z"));
        assert_eq!(base.cli_version, None, "版は起こす側が起動のあとで入れる");
        base.cli_version = Some("2.1.33".into());
        let mut later = launch_stamp("claude_code", &spec(), at("2026-12-14T01:00:00Z"));
        // 読めなかった起動では追記しない。
        assert!(same_launch(&base, &later));
        later.cli_version = Some("2.1.33".into());
        assert!(same_launch(&base, &later));
        // CLI を更新したら追記する。前の記録に版がなくても、読めた版は残す。
        later.cli_version = Some("2.1.34".into());
        assert!(!same_launch(&base, &later));
        base.cli_version = None;
        assert!(!same_launch(&base, &later));
    }

    #[test]
    fn the_hash_changes_with_the_settings_and_the_executor() {
        let base = launch_stamp("claude_code", &spec(), at("2026-12-14T00:00:00Z"));
        let changes: [fn(&mut LaunchSpec); 18] = [
            |s| s.autonomy = Some(crate::WorkAutonomy::default()),
            |s| s.model = Some("sonnet".into()),
            |s| s.effort = Some(Effort::Max),
            |s| s.permission_mode = None,
            |s| s.risk_policy.read = TierAction::Auto,
            |s| s.allowed_tools.push("Edit".into()),
            |s| s.system_prompt_texts.push("案内".into()),
            |s| s.plugin_dirs.push("/cfg/abc123".into()),
            |s| s.env.push(("OTHER".into(), "1".into())),
            |s| s.mcp_config = None,
            |s| s.mcp_server_names.push("github".into()),
            |s| s.persist_session = !s.persist_session,
            |s| s.risk_policy.reversible_write = TierAction::Deny,
            |s| s.risk_policy.irreversible = TierAction::Deny,
            |s| s.system_prompt_files.push("/dot/prompt.md".into()),
            |s| s.add_dirs.push("/repo/other".into()),
            |s| s.role = SessionRole::Chat,
            |s| {
                s.remote = Some(crate::RemoteHost {
                    host: deck_api::HostId("mac".into()),
                    ssh: "mac".into(),
                    program: "/usr/local/bin/claude".into(),
                    keys: Default::default(),
                })
            },
        ];
        for change in changes {
            let mut s = spec();
            change(&mut s);
            let stamp = launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z"));
            assert_ne!(base.settings_hash, stamp.settings_hash);
            assert!(!same_launch(&base, &stamp));
        }
        let codex = launch_stamp("codex", &spec(), at("2026-12-14T00:00:00Z"));
        assert_ne!(base.settings_hash, codex.settings_hash);
    }

    /// 企画のアカウント（#646）は名前だけを数え、フォルダの道のりは数えない。アカウントがなければ
    /// 今までのハッシュのまま。
    #[test]
    fn the_hash_counts_the_account_name_but_not_its_folder() {
        let base = launch_stamp("claude_code", &spec(), at("2026-12-14T00:00:00Z"));
        let with = |name: &str, dir: &str| {
            let mut s = spec();
            s.claude_account = Some(crate::ClaudeAccount {
                name: name.into(),
                config_dir: dir.into(),
            });
            launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z")).settings_hash
        };
        assert_ne!(with("lab", "~/.claude-lab"), base.settings_hash);
        assert_eq!(with("lab", "~/.claude-lab"), with("lab", "/srv/other"));
        assert_ne!(with("lab", "~/.claude-lab"), with("work", "~/.claude-lab"));

        // 記録には名前だけが残り、名前が違えば追記する。
        let mut s = spec();
        s.claude_account = Some(crate::ClaudeAccount {
            name: "lab".into(),
            config_dir: "/srv/lab".into(),
        });
        let stamp = launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z"));
        assert_eq!(stamp.claude_account.as_deref(), Some("lab"));
        assert!(!stamp.claude_default_login);
        assert!(!serde_json::to_string(&stamp).unwrap().contains("/srv/lab"));
        let older = LaunchStamp {
            claude_account: None,
            ..stamp.clone()
        };
        assert!(!same_launch(&older, &stamp));
        assert!(same_launch(&stamp, &stamp.clone()));

        // 作業セッションを既定のログインで起こしたら印を残す。前の版の記録（印なし）のあとは1度追記する。
        let mut s = spec();
        s.role = SessionRole::Work;
        let default = launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z"));
        assert!(default.claude_default_login);
        assert_eq!(default.claude_account, None);
        let older = LaunchStamp {
            claude_default_login: false,
            ..default.clone()
        };
        assert!(!same_launch(&older, &default));
        // 作業用でないセッションには付けない（アカウントで起こすのは作業セッションだけ）。
        s.role = SessionRole::Coordinator;
        assert!(!launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z")).claude_default_login);
    }

    /// 渡した MCP サーバーは名前だけで数え、並びは見ない（#88）。
    #[test]
    fn the_hash_counts_mcp_server_names_in_any_order() {
        let mut a = spec();
        a.mcp_server_names = vec!["github".into(), "linear".into()];
        let mut b = spec();
        b.mcp_server_names = vec!["linear".into(), "github".into()];
        let a = launch_stamp("claude_code", &a, at("2026-12-14T00:00:00Z"));
        let b = launch_stamp("claude_code", &b, at("2026-12-14T00:00:00Z"));
        assert_eq!(a.settings_hash, b.settings_hash);
    }

    /// 画面を開く道具の名前に入る起動ごとの乱数は、設定の違いに数えない（#1225）。渡したかどうかは数える。
    #[test]
    fn the_random_part_of_the_screen_server_is_not_a_change() {
        let hash = |random: Option<&str>, autonomous: bool| {
            let mut s = spec();
            if let Some(random) = random {
                let server = format!("{SCREEN_MCP_SERVER}_{random}");
                let tool = format!("mcp__{server}__screen_open");
                s.mcp_server_names = vec![server];
                s.allowed_tools.push(tool.clone());
                s.autonomy =
                    autonomous.then(|| crate::WorkAutonomy::default().with_deck_tools([tool]));
            }
            launch_stamp("claude_code", &s, at("2026-12-14T00:00:00Z")).settings_hash
        };
        for autonomous in [false, true] {
            assert_eq!(
                hash(Some("0a1b2c"), autonomous),
                hash(Some("ffffff"), autonomous)
            );
        }
        assert_ne!(hash(None, false), hash(Some("0a1b2c"), false));
        for (text, want) in [
            (
                "a deck_screen_0a1b2c, deck_screen_12",
                "a deck_screen, deck_screen_12",
            ),
            ("deck_screen_あいう", "deck_screen_あいう"),
            ("deck_screen", "deck_screen"),
        ] {
            assert_eq!(without_random(text), want);
        }
    }

    /// 道具を渡していない決まりの文は、欄を足す前と同じ（前の記録のハッシュを変えない）。
    #[test]
    fn the_autonomy_text_is_as_it_was_without_deck_tools() {
        let autonomy = crate::WorkAutonomy::new(Some("develop")).unwrap();
        assert_eq!(
            format!("{autonomy:?}"),
            r#"WorkAutonomy { pr_base: Some("develop"), commands: [], read_dirs: [], agent_dirs: [] }"#
        );
    }

    #[test]
    fn values_that_move_between_fields_do_not_collide() {
        let mut a = spec();
        a.system_prompt_texts = vec!["ab".into(), "c".into()];
        let mut b = spec();
        b.system_prompt_texts = vec!["a".into(), "bc".into()];
        assert_ne!(
            launch_stamp("claude_code", &a, at("2026-12-14T00:00:00Z")).settings_hash,
            launch_stamp("claude_code", &b, at("2026-12-14T00:00:00Z")).settings_hash,
        );
    }
}
