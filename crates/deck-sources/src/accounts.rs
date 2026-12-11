//! `gh` のアカウントを GitHub の owner ごとに選ぶ。
//!
//! `gh` は `GH_CONFIG_DIR` のフォルダにあるログインを使う。owner（利用者か組織の login）ごとに
//! そのフォルダを決めておき、その owner のリポジトリと GitHub Projects を読み書きするときだけ渡す。
//! 決めていない owner は、サービスの環境の `gh` のまま動かす。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{CommandOutput, CommandRunner, SourceError};

/// `gh` の設定のフォルダを渡す環境変数。
pub const GH_CONFIG_DIR: &str = "GH_CONFIG_DIR";

/// `gh` が `GH_CONFIG_DIR` のログインより先に使うトークンの環境変数（github.com の分）。サービスの
/// 環境にあると、フォルダを渡してもそのトークンのアカウントで動くので、フォルダを渡すコマンドでは
/// 環境から外す（[`crate::SystemRunner`] と、セッションの起動）。
pub const GH_TOKEN_VARS: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];

/// owner ごとの `gh` の設定のフォルダ。owner は大文字と小文字を区別しない。空なら今までどおり
/// サービスの環境の `gh` を使う。複製は安い（中身を共有する）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhAccounts(Arc<BTreeMap<String, PathBuf>>);

impl GhAccounts {
    /// owner とフォルダの組から作る。owner は小文字にそろえる。確かめるのは設定を読む側。
    pub fn new(entries: impl IntoIterator<Item = (String, PathBuf)>) -> Self {
        Self(Arc::new(
            entries
                .into_iter()
                .map(|(owner, dir)| (owner.to_ascii_lowercase(), dir))
                .collect(),
        ))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `owner` の `gh` の設定のフォルダ。決めていなければ `None`（サービスの環境の `gh`）。
    pub fn config_dir(&self, owner: &str) -> Option<&Path> {
        self.0
            .get(&owner.to_ascii_lowercase())
            .map(PathBuf::as_path)
    }

    /// `owner` の `gh` をそのアカウントで動かす runner。
    pub fn runner<R: CommandRunner>(&self, inner: R, owner: &str) -> AccountRunner<R> {
        AccountRunner::new(inner, self.config_dir(owner).map(Path::to_path_buf))
    }

    /// `owners` の読み書きに使うアカウント（`None` はサービスの環境の `gh`）と、それを使う owner
    /// （小文字、重なりは1つ）。owner が1つもなければ、サービスの環境の `gh` だけを返す。
    pub fn used<'a>(
        &self,
        owners: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(Option<PathBuf>, Vec<String>)> {
        let mut used: BTreeMap<Option<PathBuf>, BTreeSet<String>> = BTreeMap::new();
        for owner in owners {
            used.entry(self.config_dir(owner).map(Path::to_path_buf))
                .or_default()
                .insert(owner.to_ascii_lowercase());
        }
        if used.is_empty() {
            return vec![(None, Vec::new())];
        }
        used.into_iter()
            .map(|(dir, owners)| (dir, owners.into_iter().collect()))
            .collect()
    }

    /// `owners` がすべて同じ設定のアカウントなら、そのフォルダ。1つでもサービスの環境の `gh` の
    /// owner があるか、アカウントが分かれるか、owner がなければ `None`。
    pub fn common_dir<'a>(&self, owners: impl IntoIterator<Item = &'a str>) -> Option<&Path> {
        let mut common: Option<&Path> = None;
        for owner in owners {
            let dir = self.config_dir(owner)?;
            match common {
                Some(seen) if seen != dir => return None,
                _ => common = Some(dir),
            }
        }
        common
    }
}

/// 決めたアカウントで `gh` を動かす [`CommandRunner`]。フォルダがあれば `GH_CONFIG_DIR` を足し、
/// なければそのまま `inner` で動かす。
#[derive(Debug, Clone)]
pub struct AccountRunner<R> {
    inner: R,
    dir: Option<PathBuf>,
}

impl<R> AccountRunner<R> {
    pub fn new(inner: R, dir: Option<PathBuf>) -> Self {
        Self { inner, dir }
    }

    /// 渡す `gh` の設定のフォルダ。`None` はサービスの環境の `gh`。
    pub fn config_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
}

impl<R: CommandRunner> CommandRunner for AccountRunner<R> {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        self.run_env(program, args, &[])
    }

    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        match &self.dir {
            None if env.is_empty() => self.inner.run(program, args),
            None => self.inner.run_env(program, args, env),
            Some(dir) => {
                let mut all = env.to_vec();
                all.push((GH_CONFIG_DIR, dir.as_os_str()));
                self.inner.run_env(program, args, &all)
            }
        }
    }

    /// `inner` の `run_input` にそのまま渡す。`run_input` は環境変数を取らないので、
    /// `GH_CONFIG_DIR` は足せない（標準入力を使うのは ntfy の curl などで、`gh` には使わない）。
    fn run_input(
        &self,
        program: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        self.inner.run_input(program, args, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeRunner;

    fn accounts() -> GhAccounts {
        GhAccounts::new([
            (
                "Example-Org".to_string(),
                PathBuf::from("/home/u/.config/deck-gh"),
            ),
            (
                "other".to_string(),
                PathBuf::from("/home/u/.config/other-gh"),
            ),
        ])
    }

    #[test]
    fn lookup_ignores_case_and_unknown_owners_get_none() {
        let accounts = accounts();
        let dir = Some(Path::new("/home/u/.config/deck-gh"));
        assert_eq!(accounts.config_dir("example-org"), dir);
        assert_eq!(accounts.config_dir("EXAMPLE-ORG"), dir);
        assert_eq!(accounts.config_dir("example-user"), None);
        assert!(GhAccounts::default().is_empty());
        assert_eq!(GhAccounts::default().config_dir("example-org"), None);
    }

    #[test]
    fn runner_sets_the_dir_only_for_listed_owners() {
        let fake = FakeRunner::default().ok("gh api user", "{}");
        let accounts = accounts();
        accounts
            .runner(&fake, "EXAMPLE-ORG")
            .run("gh", &["api", "user"])
            .unwrap();
        accounts
            .runner(&fake, "example-user")
            .run("gh", &["api", "user"])
            .unwrap();
        assert_eq!(
            *fake.dirs.lock().unwrap(),
            [Some("/home/u/.config/deck-gh".to_string()), None]
        );
    }

    #[test]
    fn runner_forwards_standard_input_to_the_inner_runner() {
        #[derive(Default)]
        struct InputRunner(std::sync::Mutex<Vec<String>>);
        impl CommandRunner for InputRunner {
            fn run(&self, program: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
                Err(SourceError::Unavailable(program.to_string()))
            }
            fn run_input(
                &self,
                program: &str,
                args: &[&str],
                input: &[u8],
            ) -> Result<CommandOutput, SourceError> {
                self.0.lock().unwrap().push(format!(
                    "{program} {} <{}>",
                    args.join(" "),
                    String::from_utf8_lossy(input)
                ));
                Ok(CommandOutput {
                    stdout: "ok".into(),
                    ..CommandOutput::default()
                })
            }
        }
        let inner = InputRunner::default();
        let accounts = accounts();
        for owner in ["Example-Org", "example-user"] {
            let output = accounts
                .runner(&inner, owner)
                .run_input("curl", &["-d", "@-"], b"body")
                .unwrap();
            assert_eq!(output.stdout, "ok");
        }
        assert_eq!(
            *inner.0.lock().unwrap(),
            ["curl -d @- <body>", "curl -d @- <body>"]
        );
    }

    #[test]
    fn used_and_common_dirs() {
        let accounts = accounts();
        let deck = PathBuf::from("/home/u/.config/deck-gh");
        assert_eq!(accounts.used([]), [(None, vec![])]);
        assert_eq!(
            accounts.used(["example-org", "Example-Org", "example-user"]),
            [
                (None, vec!["example-user".to_string()]),
                (Some(deck.clone()), vec!["example-org".to_string()])
            ]
        );
        assert_eq!(
            accounts.common_dir(["example-org", "EXAMPLE-ORG"]),
            Some(deck.as_path())
        );
        assert_eq!(accounts.common_dir(["example-org", "example-user"]), None);
        assert_eq!(accounts.common_dir(["example-org", "other"]), None);
        assert_eq!(accounts.common_dir([]), None);
    }
}
