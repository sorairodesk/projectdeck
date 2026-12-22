//! シェルに渡す環境変数。サービスの環境は引き継がず、決めた名前だけを渡す。
//!
//! サービスの環境には、トークンや、親の Claude Code のセッションの変数が入りうる。外す名前を並べると
//! 抜けるので、渡す名前を並べる。

use std::ffi::{OsStr, OsString};

/// 親の環境からそのまま渡す名前。ほかに `LC_` で始まるものも渡す。
const INHERITED: [&str; 6] = ["HOME", "USER", "LOGNAME", "PATH", "LANG", "TZ"];

/// 作業セッションと名義をそろえるためのフォルダ（場所だけで、秘密の値ではない）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Accounts<'a> {
    /// 企画の GitHub のアカウント（`GH_CONFIG_DIR`）。
    pub gh: Option<&'a OsStr>,
    /// 企画の Claude のアカウント（`CLAUDE_CONFIG_DIR`）。
    pub claude: Option<&'a OsStr>,
}

/// シェルに渡す名前と値の全部。呼ぶ側は、環境を空にしてからこれだけを付ける。
///
/// `slot` は作業セッションに渡すものと同じ、worktree のポートの帯と DB 名とコミットのフック
/// （`workspace::slots` の `Slot::env`）。
pub fn shell_env(
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    shell: &OsStr,
    slot: impl IntoIterator<Item = (String, String)>,
    accounts: Accounts<'_>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = parent
        .into_iter()
        .filter(|(name, _)| {
            name.to_str()
                .is_some_and(|name| INHERITED.contains(&name) || name.starts_with("LC_"))
        })
        .collect();
    let mut set = |name: &str, value: &OsStr| env.push((name.into(), value.into()));
    set("SHELL", shell);
    set("TERM", OsStr::new("xterm-256color"));
    set("COLORTERM", OsStr::new("truecolor"));
    set("DECK_TERMINAL", OsStr::new("1"));
    if let Some(dir) = accounts.gh {
        set("GH_CONFIG_DIR", dir);
    }
    if let Some(dir) = accounts.claude {
        set("CLAUDE_CONFIG_DIR", dir);
    }
    for (name, value) in from_zero(slot) {
        set(&name, OsStr::new(&value));
    }
    env
}

/// `GIT_CONFIG_KEY_<番号>`・`GIT_CONFIG_VALUE_<番号>` を 0 番から振り直す。
///
/// 作業セッションの分は、サービスの環境にある `GIT_CONFIG_*` の続きの番号になっている。端末にはその前の
/// 番号を渡さないので、そのままだと番号が欠けて git が動かない。
fn from_zero(slot: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let (mut keys, mut values) = (Vec::new(), Vec::new());
    let number = |name: &str, prefix: &str| name.strip_prefix(prefix)?.parse::<usize>().ok();
    for (name, value) in slot {
        if let Some(n) = number(&name, "GIT_CONFIG_KEY_") {
            keys.push((n, value));
        } else if let Some(n) = number(&name, "GIT_CONFIG_VALUE_") {
            values.push((n, value));
        } else if name != "GIT_CONFIG_COUNT" {
            out.push((name, value));
        }
    }
    keys.sort();
    let mut count = 0;
    for (n, key) in keys {
        // 値のない鍵は渡さない（渡すと git が止まる）。
        if let Some((_, value)) = values.iter().find(|(m, _)| *m == n) {
            out.push((format!("GIT_CONFIG_KEY_{count}"), key));
            out.push((format!("GIT_CONFIG_VALUE_{count}"), value.clone()));
            count += 1;
        }
    }
    if count > 0 {
        out.push(("GIT_CONFIG_COUNT".into(), count.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn built(
        parent: &[(&str, &str)],
        slot: &[(&str, &str)],
        accounts: Accounts<'_>,
    ) -> BTreeMap<String, String> {
        let env = shell_env(
            pairs(parent)
                .into_iter()
                .map(|(name, value)| (name.into(), value.into())),
            OsStr::new("/bin/zsh"),
            pairs(slot),
            accounts,
        );
        let map: BTreeMap<String, String> = env
            .iter()
            .map(|(name, value)| {
                (
                    name.to_str().unwrap().to_string(),
                    value.to_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(map.len(), env.len(), "同じ名前が2つある: {env:?}");
        map
    }

    #[test]
    fn only_the_chosen_names_are_handed_over() {
        let env = built(
            &[
                ("HOME", "/home/me"),
                ("USER", "me"),
                ("LOGNAME", "me"),
                ("PATH", "/usr/bin"),
                ("LANG", "ja_JP.UTF-8"),
                ("LC_TIME", "C"),
                ("TZ", "Asia/Tokyo"),
                ("SHELL", "/bin/bash"),
                ("TERM", "dumb"),
                ("GH_TOKEN", "secret"),
                ("GITHUB_TOKEN", "secret"),
                ("ANTHROPIC_API_KEY", "secret"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "secret"),
                ("CLAUDECODE", "1"),
                ("CLAUDE_CONFIG_DIR", "/other"),
                ("GH_CONFIG_DIR", "/other"),
                ("SSH_AUTH_SOCK", "/run/agent"),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("LD_PRELOAD", "/x.so"),
                ("GIT_CONFIG_COUNT", "1"),
            ],
            &[],
            Accounts::default(),
        );
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "COLORTERM",
                "DECK_TERMINAL",
                "HOME",
                "LANG",
                "LC_TIME",
                "LOGNAME",
                "PATH",
                "SHELL",
                "TERM",
                "TZ",
                "USER"
            ]
        );
        assert_eq!(env["SHELL"], "/bin/zsh");
        assert_eq!(env["TERM"], "xterm-256color");
        assert!(!env.values().any(|value| value == "secret"));
    }

    #[test]
    fn the_slot_and_the_accounts_match_a_work_session() {
        let env = built(
            &[("HOME", "/home/me")],
            &[("DECK_PORT", "10010"), ("DECK_DB_NAME", "issue_1_ab12")],
            Accounts {
                gh: Some(OsStr::new("/cfg/gh")),
                claude: Some(OsStr::new("/cfg/claude")),
            },
        );
        assert_eq!(env["DECK_PORT"], "10010");
        assert_eq!(env["DECK_DB_NAME"], "issue_1_ab12");
        assert_eq!(env["GH_CONFIG_DIR"], "/cfg/gh");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/cfg/claude");
        assert!(!env.contains_key("GIT_CONFIG_COUNT"));
    }

    /// サービスの環境に `GIT_CONFIG_COUNT=2` があると、フックの分は 2 番で渡ってくる。
    #[test]
    fn git_config_is_numbered_from_zero() {
        let env = built(
            &[],
            &[
                ("GIT_CONFIG_COUNT", "3"),
                ("GIT_CONFIG_KEY_2", "includeIf.gitdir:/r.path"),
                ("GIT_CONFIG_VALUE_2", "/r/include"),
            ],
            Accounts::default(),
        );
        assert_eq!(env["GIT_CONFIG_COUNT"], "1");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "includeIf.gitdir:/r.path");
        assert_eq!(env["GIT_CONFIG_VALUE_0"], "/r/include");
        assert!(!env.contains_key("GIT_CONFIG_KEY_2"));
    }

    #[test]
    fn git_config_keeps_its_order_and_drops_a_key_without_a_value() {
        let slot = pairs(&[
            ("GIT_CONFIG_VALUE_11", "b"),
            ("GIT_CONFIG_KEY_11", "kb"),
            ("GIT_CONFIG_KEY_9", "ka"),
            ("GIT_CONFIG_VALUE_9", "a"),
            ("GIT_CONFIG_KEY_10", "alone"),
            ("GIT_CONFIG_COUNT", "12"),
        ]);
        assert_eq!(
            from_zero(slot),
            pairs(&[
                ("GIT_CONFIG_KEY_0", "ka"),
                ("GIT_CONFIG_VALUE_0", "a"),
                ("GIT_CONFIG_KEY_1", "kb"),
                ("GIT_CONFIG_VALUE_1", "b"),
                ("GIT_CONFIG_COUNT", "2"),
            ])
        );
    }
}
