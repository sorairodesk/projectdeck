//! 企画の設定の「Claude のアカウント」（`GET /v2/claude-accounts`、#646）の、選ぶ欄の作り方。
//!
//! 選べるのは、`claude-accounts.json` のとおり（ファイルの対応）・既定のログイン・アカウントの名前の
//! どれか。ブラウザにも通信にも依存しないので、native の試験で確かめる。

use deck_api::{ClaudeAccountSource, ClaudeAccountsResponse, ProjectId};

/// ファイルの対応に戻す（画面の選択を外す）値。
pub const FILE: &str = "file";
/// 既定のログインの値。アカウントの名前は英数字と `-` `_` なので、`:` で始まる値と重ならない。
pub const DEFAULT_LOGIN: &str = ":default";

/// 選ぶ欄で選んだもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// `claude-accounts.json` のとおり。
    File,
    /// その端末の既定のログイン。
    DefaultLogin,
    /// アカウントの名前。
    Account(String),
}

impl Pick {
    /// `<option>` の値。
    pub fn value(&self) -> String {
        match self {
            Pick::File => FILE.to_owned(),
            Pick::DefaultLogin => DEFAULT_LOGIN.to_owned(),
            Pick::Account(name) => format!("={name}"),
        }
    }

    /// `<option>` の値を読む。知らない値は `None`。
    pub fn parse(value: &str) -> Option<Pick> {
        match value {
            FILE => Some(Pick::File),
            DEFAULT_LOGIN => Some(Pick::DefaultLogin),
            _ => value
                .strip_prefix('=')
                .filter(|name| !name.is_empty())
                .map(|name| Pick::Account(name.to_owned())),
        }
    }

    /// 送る中身（`account` と `default_login`）。
    pub fn request(&self) -> (Option<String>, bool) {
        match self {
            Pick::File => (None, false),
            Pick::DefaultLogin => (None, true),
            Pick::Account(name) => (Some(name.clone()), false),
        }
    }
}

/// 企画の今の選択。画面で選んでいなければ [`Pick::File`]。
pub fn current(response: &ClaudeAccountsResponse, project: &ProjectId) -> Pick {
    match response.selected.iter().find(|s| &s.project == project) {
        Some(s) if s.source == ClaudeAccountSource::Screen => match &s.account {
            Some(name) => Pick::Account(name.clone()),
            None => Pick::DefaultLogin,
        },
        _ => Pick::File,
    }
}

/// ファイルのとおりのときに使う名前（書いていなければ既定のログイン）。画面で選んでいれば分からない
/// （応答は今の選択だけを返す）ので `None`。
fn file_account(response: &ClaudeAccountsResponse, project: &ProjectId) -> Option<Option<String>> {
    match response.selected.iter().find(|s| &s.project == project) {
        Some(s) if s.source == ClaudeAccountSource::File => Some(s.account.clone()),
        Some(_) => None,
        None => Some(None),
    }
}

/// 選ぶ欄の選択肢（値と見出し）。選んであるアカウントが今の一覧になければ、それも出す（選び直せる
/// ように）。
pub fn options(response: &ClaudeAccountsResponse, project: &ProjectId) -> Vec<(String, String)> {
    let file = match file_account(response, project) {
        Some(Some(name)) => format!("claude-accounts.json のとおり（{name}）"),
        Some(None) => "claude-accounts.json のとおり（既定のログイン）".to_owned(),
        None => "claude-accounts.json のとおり".to_owned(),
    };
    let mut list = vec![
        (Pick::File.value(), file),
        (Pick::DefaultLogin.value(), "既定のログイン".to_owned()),
    ];
    let mut names: Vec<String> = response.accounts.clone();
    if let Pick::Account(name) = current(response, project)
        && !names.contains(&name)
    {
        names.push(name);
    }
    for name in names {
        let label = if response.accounts.contains(&name) {
            name.clone()
        } else {
            format!("{name}（claude-accounts.json にない）")
        };
        list.push((Pick::Account(name).value(), label));
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::ProjectClaudeAccount;

    fn p(id: &str) -> ProjectId {
        ProjectId(id.into())
    }

    fn response(selected: Vec<ProjectClaudeAccount>) -> ClaudeAccountsResponse {
        ClaudeAccountsResponse {
            accounts: vec!["lab".into(), "work".into()],
            selected,
        }
    }

    fn entry(id: &str, account: Option<&str>, source: ClaudeAccountSource) -> ProjectClaudeAccount {
        ProjectClaudeAccount {
            project: p(id),
            account: account.map(Into::into),
            source,
        }
    }

    #[test]
    fn values_round_trip_and_build_the_request() {
        for pick in [Pick::File, Pick::DefaultLogin, Pick::Account("lab".into())] {
            assert_eq!(Pick::parse(&pick.value()), Some(pick));
        }
        assert_eq!(Pick::parse("="), None);
        assert_eq!(Pick::parse("lab"), None);
        assert_eq!(Pick::File.request(), (None, false));
        assert_eq!(Pick::DefaultLogin.request(), (None, true));
        assert_eq!(
            Pick::Account("lab".into()).request(),
            (Some("lab".into()), false)
        );
    }

    #[test]
    fn the_current_pick_follows_the_screen_choice_only() {
        let r = response(vec![
            entry("a", Some("lab"), ClaudeAccountSource::File),
            entry("b", Some("work"), ClaudeAccountSource::Screen),
            entry("c", None, ClaudeAccountSource::Screen),
        ]);
        assert_eq!(current(&r, &p("a")), Pick::File);
        assert_eq!(current(&r, &p("b")), Pick::Account("work".into()));
        assert_eq!(current(&r, &p("c")), Pick::DefaultLogin);
        assert_eq!(current(&r, &p("d")), Pick::File);
    }

    #[test]
    fn options_name_the_file_account_and_keep_a_lost_choice() {
        let r = response(vec![
            entry("a", Some("lab"), ClaudeAccountSource::File),
            entry("b", Some("gone"), ClaudeAccountSource::Screen),
        ]);
        let labels =
            |id: &str| -> Vec<String> { options(&r, &p(id)).into_iter().map(|(_, l)| l).collect() };
        assert_eq!(
            labels("a"),
            [
                "claude-accounts.json のとおり（lab）",
                "既定のログイン",
                "lab",
                "work"
            ]
        );
        assert_eq!(
            labels("c")[0],
            "claude-accounts.json のとおり（既定のログイン）"
        );
        assert_eq!(
            labels("b"),
            [
                "claude-accounts.json のとおり",
                "既定のログイン",
                "lab",
                "work",
                "gone（claude-accounts.json にない）"
            ]
        );
    }
}
