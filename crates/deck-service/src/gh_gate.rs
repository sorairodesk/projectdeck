//! 会話の中の `gh` が、企画で決めた名義と違う名義で GitHub に書くのを止める関門（#306、
//! docs/gh-identity.md）。
//!
//! 設定の隣の [`GH_IDENTITIES_FILE`] で名義を決めた企画の会話だけ、`PATH` の先頭に小さな `gh`
//! （`gh_gate/gh.sh`）を置く。関門は書き込みの直前に本物の `gh` の名義を読み、違うか読めなければ
//! 本物を呼ばずに終わる。止めた記録を判断待ちにするのは `service/gh_gate.rs`。

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::FileConfig;

/// owner ごとの名義を書くファイル。設定のファイルと同じフォルダに置く。中身は `{"owner": "login"}`。
///
/// [`crate::CLAUDE_ACCOUNTS_FILE`] と同じく設定の欄にしないのは、前の版が設定の知らない欄を受け付けない
/// ため。別のファイルなら、書いたままでも前の版に戻せる（前の版は読まず、関門を置かない）。
pub const GH_IDENTITIES_FILE: &str = "github-identities.json";

/// 関門が照らす名義を渡す環境変数。空は、owner ごとの名義が違って1つに決められない印（書き込みを止める）。
const LOGIN_VAR: &str = "DECK_GH_LOGIN";
/// 関門のフォルダの印のファイル。関門は、印のあるフォルダを飛ばして本物の `gh` を探す。
const MARK: &str = ".deck-gh-gate";
const SCRIPT: &str = include_str!("gh_gate/gh.sh");

/// GitHub の owner（小文字）ごとの、書いてよい名義（login）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhIdentities(BTreeMap<String, String>);

impl GhIdentities {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 決めた owner（小文字）と名義。起動のときに、効いているかをログで見えるようにする。
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(owner, login)| (&**owner, &**login))
    }

    /// 中身を読んで確かめる。`known` は設定の企画に出てくる owner。ほかの owner、login に使えない文字、
    /// 大文字と小文字だけが違う owner の重なりは誤りにする（黙って関門なしで動かさない）。
    pub fn read(text: &str, known: &[&str]) -> Result<Self, String> {
        let file: BTreeMap<String, String> =
            serde_json::from_str(text).map_err(|error| error.to_string())?;
        let mut identities = BTreeMap::new();
        for (owner, login) in file {
            if !known.iter().any(|name| name.eq_ignore_ascii_case(&owner)) {
                return Err(format!("owner {owner:?} は設定の projects にない"));
            }
            if login.is_empty()
                || !login
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(format!(
                    "owner {owner} の名義は GitHub の login で書く: {login:?}"
                ));
            }
            if identities
                .insert(owner.to_ascii_lowercase(), login)
                .is_some()
            {
                return Err(format!(
                    "owner {owner} が2回ある（大文字と小文字は区別しない）"
                ));
            }
        }
        Ok(Self(identities))
    }

    /// `owners` の会話で書いてよい名義。どの owner も決めていなければ `None`、違う名義が2つ以上あれば
    /// 空の文字列（どれで書くか決められない）。
    fn login_for<'a>(&self, owners: impl IntoIterator<Item = &'a str>) -> Option<&str> {
        let logins: BTreeMap<String, &str> = owners
            .into_iter()
            .filter_map(|owner| self.0.get(&owner.to_ascii_lowercase()))
            .map(|login| (login.to_ascii_lowercase(), login.as_str()))
            .collect();
        let mut logins = logins.into_values();
        let first = logins.next()?;
        Some(if logins.next().is_some() { "" } else { first })
    }
}

/// 設定のファイル（`config_path`）の隣の [`GH_IDENTITIES_FILE`] を読む。ファイルがなければ空（関門なし）。
pub fn load_gh_identities(config_path: &Path, config: &FileConfig) -> Result<GhIdentities, String> {
    let path = config_path.with_file_name(GH_IDENTITIES_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GhIdentities::default());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let known: BTreeSet<&str> = config
        .projects
        .iter()
        .flat_map(|project| {
            let board = project.board.iter().map(|board| board.owner.as_str());
            project.repos.iter().map(|r| r.owner.as_str()).chain(board)
        })
        .collect();
    let known: Vec<&str> = known.into_iter().collect();
    GhIdentities::read(&text, &known).map_err(|error| format!("{}: {error}", path.display()))
}

/// 置いた関門。
#[derive(Debug)]
pub(crate) struct GhGate {
    identities: GhIdentities,
    /// 会話に渡す `PATH`（関門のフォルダを先頭に足したもの）。
    path: String,
    /// 止めた記録のフォルダ。
    blocked: PathBuf,
}

impl GhGate {
    /// 関門を `dir`（`<data_dir>/gh-gate`）に置く。`path` はサービスの `PATH`。
    pub(crate) fn install(
        identities: GhIdentities,
        dir: &Path,
        path: Option<&OsStr>,
    ) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", dir.display());
        // 会話の作業フォルダから引くので、絶対パスにする。
        let dir = std::path::absolute(dir).map_err(failed)?;
        let bin = dir.join("bin");
        let blocked = dir.join("blocked");
        let text = |path: &Path| {
            path.to_str()
                .filter(|text| !text.contains(':') && !text.chars().any(char::is_control))
                .map(str::to_string)
                .ok_or_else(|| {
                    format!(
                        "gh の関門のフォルダは、`:` と制御文字のない UTF-8 のパスにする: {}",
                        path.display()
                    )
                })
        };
        let (bin_text, blocked_text) = (text(&bin)?, text(&blocked)?);
        for folder in [&bin, &blocked] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)
                .map_err(failed)?;
        }
        std::fs::write(bin.join(MARK), "").map_err(failed)?;
        // 動いている会話が使っている途中でも崩れないよう、書き終えてから入れ替える。
        let script = SCRIPT.replace(
            "@BLOCKED@",
            &format!("'{}'", blocked_text.replace('\'', r"'\''")),
        );
        let new = bin.join(".gh.new");
        std::fs::write(&new, script).map_err(failed)?;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700)).map_err(failed)?;
        std::fs::rename(&new, bin.join("gh")).map_err(failed)?;
        let rest = match path {
            Some(path) => path.to_str().ok_or("PATH が UTF-8 でない")?,
            None => "/usr/local/bin:/usr/bin:/bin",
        };
        Ok(Self {
            identities,
            path: format!("{bin_text}:{rest}"),
            blocked,
        })
    }

    /// `owners` の会話に足す環境変数。どの owner も名義を決めていなければ空。
    pub(crate) fn env<'a>(
        &self,
        owners: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, String)> {
        match self.identities.login_for(owners) {
            Some(login) => vec![
                ("PATH".into(), self.path.clone()),
                (LOGIN_VAR.into(), login.into()),
            ],
            None => Vec::new(),
        }
    }

    pub(crate) fn blocked_dir(&self) -> &Path {
        &self.blocked
    }
}

/// 関門が止めた1件（`gh_gate/gh.sh` が書く `名前=値` の行）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Blocked {
    pub at: i64,
    pub session: Option<String>,
    /// `gh` を呼んだフォルダ。会話の ID で見つからないときに使う。
    pub cwd: Option<String>,
    /// 決めた名義。`None` は、1つに決められなかった。
    pub expected: Option<String>,
    /// 今の名義。`None` は、読めなかった。
    pub actual: Option<String>,
    pub kind: String,
    pub repo: Option<String>,
}

impl Blocked {
    /// 記録を読む。会話の側から書けるファイルなので、画面に出す値は長さと文字を確かめ、外れた値は捨てる。
    pub(crate) fn read(text: &str) -> Option<Self> {
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
        };
        let word = |name: &str| {
            value(name)
                .filter(|value| {
                    value.len() <= 200
                        && value
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || " ._/-".contains(c))
                })
                .map(str::to_string)
        };
        Some(Self {
            at: value("at")?.parse().ok()?,
            session: word("session"),
            cwd: value("cwd").map(str::to_string),
            expected: word("expected"),
            actual: word("actual"),
            kind: word("kind").unwrap_or_else(|| "other".into()),
            repo: word("repo"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identities(text: &str) -> Result<GhIdentities, String> {
        GhIdentities::read(text, &["Example-Org", "someone", "third"])
    }

    #[test]
    fn identities_that_cannot_be_honoured_are_refused() {
        assert!(identities("{}").unwrap().is_empty());
        assert!(
            !identities(r#"{"example-org": "deck_bot"}"#)
                .unwrap()
                .is_empty()
        );
        for text in [
            r#"{"unknown": "deck-bot"}"#,
            r#"{"someone": ""}"#,
            r#"{"someone": "a b"}"#,
            r#"{"someone": "$(x)"}"#,
            r#"{"someone": null}"#,
            r#"{"someone": {"login": "x"}}"#,
            r#"{"someone": "x", "Someone": "y"}"#,
            r#"["someone"]"#,
            "",
        ] {
            assert!(identities(text).is_err(), "{text}");
        }
    }

    #[test]
    fn one_login_is_chosen_only_when_the_decided_owners_agree() {
        let all =
            identities(r#"{"example-org": "Bot", "someone": "bot", "third": "other"}"#).unwrap();
        assert_eq!(all.login_for([]), None);
        assert_eq!(all.login_for(["nobody"]), None);
        assert_eq!(all.login_for(["EXAMPLE-ORG", "nobody"]), Some("Bot"));
        assert!(
            all.login_for(["example-org", "someone"])
                .is_some_and(|login| login.eq_ignore_ascii_case("bot"))
        );
        assert_eq!(all.login_for(["example-org", "third"]), Some(""));
    }

    #[test]
    fn records_with_unexpected_text_lose_only_that_value() {
        let text = "at=5\nsession=s-1\ncwd=\nexpected=bot\nactual=\nkind=pr create\nrepo=o/r\n";
        assert_eq!(
            Blocked::read(text),
            Some(Blocked {
                at: 5,
                session: Some("s-1".into()),
                expected: Some("bot".into()),
                kind: "pr create".into(),
                repo: Some("o/r".into()),
                ..Blocked::default()
            })
        );
        let odd = Blocked::read("at=5\nkind=<b>x</b>\nrepo=あ/い\n").unwrap();
        assert_eq!((odd.kind.as_str(), odd.repo), ("other", None));
        assert_eq!(Blocked::read("kind=api\n"), None);
    }

    #[test]
    fn the_file_beside_the_config_is_read() {
        let text = include_str!("../../../config.example.json");
        let mut config = FileConfig::parse(text).unwrap();
        config.projects.truncate(1);
        let project = &mut config.projects[0];
        project.repos[0].owner = "Example-Org".into();
        project.repos.truncate(1);
        // GitHub Projects だけに出てくる owner も書ける。
        project.board = Some(crate::BoardSettings {
            owner: "someone".into(),
            number: 1,
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let load = || load_gh_identities(&path, &config);
        assert!(load().unwrap().is_empty());
        let file = dir.path().join(GH_IDENTITIES_FILE);
        std::fs::write(&file, r#"{"example-org": "bot", "someone": "me"}"#).unwrap();
        let read = load().unwrap();
        assert_eq!(
            read.entries().collect::<Vec<_>>(),
            [("example-org", "bot"), ("someone", "me")]
        );
        for text in ["{", r#"{"third": "bot"}"#] {
            std::fs::write(&file, text).unwrap();
            assert!(load().unwrap_err().contains(GH_IDENTITIES_FILE), "{text}");
        }
    }

    #[test]
    fn the_file_is_not_a_config_field() {
        let error = FileConfig::parse(r#"{"github_identities": {}}"#).unwrap_err();
        assert!(error.contains("github_identities"), "{error}");
    }
}
