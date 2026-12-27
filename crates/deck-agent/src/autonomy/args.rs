//! コマンドの旗と場所の確かめ。旗は知っているものだけを受ける（省略した長い旗や、知らない旗は受けない）。

use std::path::{Component, Path, PathBuf};

use super::boxed::Touch;
use super::commands::is_test_path;
use super::shell::Word;
use super::{Verdict, WorkAutonomy};
use crate::Worktree;
use crate::risk::Sweep;

/// コマンドが受ける旗。ここにないものは「知らない旗」になる。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Flags {
    /// 値のない1文字の旗。まとめて書ける（`-la`）。
    pub short: &'static str,
    /// 値を取る1文字の旗（`-n 5`・`-n5`）。値を省ける旗は入れない（次の語は、値でなく旗や場所になる）。
    pub short_value: &'static str,
    /// くっつけたときだけ値を受ける1文字の旗（`-U5`）。値がなければ受けない。
    pub short_inline: &'static str,
    /// 読むファイルを取る1文字の旗。
    pub short_path: &'static str,
    /// `-F=x` の `=` を、値でなく区切りとして捨てる道具（gh）か。読み違えるので受けない。
    pub drops_equals: bool,
    /// [`TEXT_FLAGS`] を、文を必ず取る旗として持つか。
    pub text: bool,
    /// `-20` のような数だけの旗を受ける。
    pub number: bool,
    /// 値のない長い旗。
    pub long: &'static [&'static str],
    /// `--color=always` のように、`=` でだけ値を受ける長い旗。
    pub long_inline: &'static [&'static str],
    /// 値を取る長い旗（`--jq x`・`--jq=x`）。
    pub long_value: &'static [&'static str],
    /// 読むファイルを取る長い旗。
    pub long_path: &'static [&'static str],
}

/// 旗を除いた語と、旗の値。
#[derive(Debug, Default)]
pub(super) struct Args<'a> {
    pub rest: Vec<&'a Word>,
    /// 旗の名前（`-` を除いたもの）と値。
    pub values: Vec<(String, String)>,
    /// 値のない旗の名前。
    pub set: Vec<String>,
    /// 旗で渡した、読むファイル。
    pub files: Vec<Word>,
}

impl Args<'_> {
    pub fn has(&self, names: &[&str]) -> bool {
        self.set.iter().any(|name| names.contains(&name.as_str()))
            || self
                .values
                .iter()
                .any(|(name, _)| names.contains(&name.as_str()))
    }

    /// `names` の旗の値が、どれも数（`5`・`+5`）か。
    pub fn numeric(&self, names: &[&str]) -> bool {
        self.values
            .iter()
            .filter(|(name, _)| names.contains(&name.as_str()))
            .all(|(_, value)| {
                let digits = value.strip_prefix('+').unwrap_or(value);
                !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
            })
    }

    pub fn value(&self, names: &[&str]) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(name, _)| names.contains(&name.as_str()))
            .map(|(_, value)| value.as_str())
    }
}

/// 文を値に取る旗。
const TEXT_FLAGS: [&str; 6] = ["m", "message", "b", "body", "t", "title"];

/// `words` を旗とほかの語に分ける。知らない旗があれば、その旗を返す。
pub(super) fn split<'a>(words: &'a [Word], flags: &Flags) -> Result<Args<'a>, String> {
    let mut args = Args::default();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let text = word.text.as_str();
        if text == "--" {
            args.rest.extend(words);
            break;
        }
        // 引用符の外の `*` は、旗の形の名前に展開されうるので、旗の場所では受けない。
        if !text.starts_with('-') || text == "-" {
            args.rest.push(word);
            continue;
        }
        if word.glob {
            return Err(text.into());
        }
        let mut next = |name: &str, inline: Option<&str>| -> Result<String, String> {
            match inline {
                Some(value) => Ok(value.to_string()),
                // 旗に見える値は、読み方がずれたときに旗を隠せるので受けない。必ず値を取る、文の旗は別
                // （本文は `- ` で始まることが多い）。
                None => match words.next() {
                    Some(value)
                        if !value.glob
                            && (!value.text.starts_with('-')
                                || value.text == "-"
                                || (flags.text && TEXT_FLAGS.contains(&name))) =>
                    {
                        Ok(value.text.clone())
                    }
                    _ => Err(text.to_string()),
                },
            }
        };
        if let Some(long) = text.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if inline.is_none() && flags.long.contains(&name) {
                args.set.push(name.into());
            } else if flags.long_value.contains(&name)
                || (inline.is_some() && flags.long_inline.contains(&name))
            {
                args.values.push((name.into(), next(name, inline)?));
            } else if flags.long_path.contains(&name) {
                let value = next(name, inline)?;
                args.files.push(plain(&value));
                args.values.push((name.into(), value));
            } else {
                return Err(text.into());
            }
            continue;
        }
        let cluster = &text[1..];
        if flags.number && cluster.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        for (at, c) in cluster.char_indices() {
            let name = c.to_string();
            if flags.short.contains(c) {
                args.set.push(name);
                continue;
            }
            let path = flags.short_path.contains(c);
            let tail = &cluster[at + c.len_utf8()..];
            let inline = flags.short_inline.contains(c) && !tail.is_empty();
            if !path && !inline && !flags.short_value.contains(c) {
                return Err(text.into());
            }
            if flags.drops_equals && tail.starts_with('=') {
                return Err(text.into());
            }
            let value = next(&name, (!tail.is_empty()).then_some(tail))?;
            if path {
                args.files.push(plain(&value));
            }
            args.values.push((name, value));
            break;
        }
    }
    Ok(args)
}

pub(super) fn plain(text: &str) -> Word {
    Word {
        text: text.into(),
        ..Word::default()
    }
}

/// 秘密が入っていることの多い名前（フォルダとファイル）。
const SECRET_NAMES: [&str; 86] = [
    ".vault_pass",
    ".databrickscfg",
    ".bash_history",
    ".zsh_history",
    ".psql_history",
    ".mysql_history",
    "nuget.config",
    "settings.local.json",
    "oauth_creds.json",
    "oauth.json",
    ".curlrc",
    ".wgetrc",
    "pip.conf",
    "cookies.txt",
    "vault_pass.txt",
    "api-keys.json",
    "api_keys.json",
    "serviceaccount.json",
    "key.json",
    "local.settings.json",
    "env.local",
    "env.production",
    "env.staging",
    "env.development",
    ".m2",
    ".terraformrc",
    ".boto",
    ".sentryclirc",
    "rclone.conf",
    ".passwd",
    "passwords.csv",
    "hosts.yml",
    ".s3cfg",
    "credential.json",
    "credentials.csv",
    "credentials.txt",
    "password.txt",
    "passwords.txt",
    "secret.txt",
    ".azure",
    ".dockercfg",
    ".gcloud",
    "_netrc",
    "application_default_credentials.json",
    "secret.yaml",
    "secret.yml",
    "token.json",
    ".dev.vars",
    ".htpasswd",
    ".my.cnf",
    ".pgpass",
    ".secrets",
    ".token",
    ".vault-token",
    "credentials.yaml",
    "credentials.yml",
    "kubeconfig",
    "secret.json",
    "serviceaccountkey.json",
    ".git",
    ".env",
    ".envs",
    ".envrc",
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".credentials.json",
    "credentials",
    "credentials.json",
    "credentials.toml",
    "auth.json",
    "secrets",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secrets.toml",
    "secrets.txt",
    "secrets.properties",
    "service-account.json",
    "service_account.json",
];
/// この名前で始まるもの（公開鍵の `.pub` と、見本の `.example` などを除く）。
const SECRET_HEADS: [&str; 9] = [
    ".dev.vars.",
    "client_secret",
    "id_rsa",
    "id_dsa",
    "id_ed25519",
    "id_ecdsa",
    ".env.",
    ".env-",
    ".env_",
];
/// この名前で終わるもの。
const SECRET_ENDS: [&str; 13] = [
    ".tfstate",
    ".ppk",
    ".kdbx",
    ".ovpn",
    ".pem",
    ".key",
    ".p8",
    ".p12",
    ".pfx",
    ".env",
    ".jks",
    ".keystore",
    ".tfvars",
];
/// 控えの名前の終わり。元の名前で見る。
const BACKUP_ENDS: [&str; 9] = [
    ".swp", ".swo", ".save", ".txt", ".bak", ".old", ".orig", ".backup", "~",
];
/// 値の入っていない見本。
const SAMPLE_ENDS: [&str; 3] = [".example", ".sample", ".template"];

pub(super) const SECRET: &str = "秘密の入ることが多いファイルに触る";

/// 語の並びで分かる秘密の名前（`gcp-credentials.json`・`api_token.txt`・`deploy_key`）。
fn is_named_secret(name: &str) -> bool {
    let (stem, end) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut words = stem.split(['-', '_', '.']);
    (["json", "txt", "csv", "yml", "yaml", "toml", ""].contains(&end)
        && name.contains(['-', '_', '.'])
        && words.any(|word| {
            [
                "token",
                "secret",
                "secrets",
                "password",
                "passwords",
                "passwd",
                "credentials",
            ]
            .contains(&word)
        }))
        || (end == "json"
            && (stem.starts_with("service-account")
                || stem.starts_with("service_account")
                || stem.contains("firebase-adminsdk")))
        || (["", "txt", "json"].contains(&end)
            && (["_key", "-key"].iter().any(|tail| stem.ends_with(tail))
                || ["apikey", "apikeys"].contains(&stem)))
        || (["yml", "yaml", "toml", "csv"].contains(&end)
            && ["apikey", "api_key", "api-key", "secret_key", "private_key"]
                .iter()
                .any(|word| stem.contains(word)))
}

/// 秘密が入っていることの多い名前か。読むのも、`git add` で出すのも聞く。
pub(super) fn is_secret(path: &str) -> bool {
    // `src/secrets/mod.rs` は、秘密を扱うコード。
    let code = [
        ".rs", ".swift", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".rb", ".java", ".kt", ".md",
    ]
    .iter()
    .any(|end| path.ends_with(end));
    let last = path.trim_end_matches('/').rsplit('/').next();
    path.split('/').any(|name| {
        if code && ["secrets", "credentials"].contains(&name) {
            return false;
        }
        // フォルダの `auth-token/` は、秘密を扱うコードのことが多い。
        let is_file = Some(name) == last;
        let lower = name.to_ascii_lowercase();
        // `server.key.bak.old`・`server.key.1` は、控えの終わりを外した名前で見る。
        let mut name = lower.as_str();
        while let Some(rest) = BACKUP_ENDS
            .iter()
            .find_map(|end| name.strip_suffix(end))
            .or_else(|| {
                let (rest, end) = name.rsplit_once('.')?;
                (!end.is_empty() && end.chars().all(|c| c.is_ascii_digit())).then_some(rest)
            })
        {
            name = rest;
        }
        let public = name.ends_with(".pub") || SAMPLE_ENDS.iter().any(|end| name.ends_with(end));
        SECRET_NAMES.contains(&name)
            || (SECRET_HEADS.iter().any(|head| name.starts_with(head)) && !public)
            || SECRET_ENDS.iter().any(|end| name.ends_with(end))
            || ((name.contains(".env.") || name.starts_with(".env") || name == ".flaskenv")
                && !public)
            || [".tfstate.", ".tfvars."]
                .iter()
                .any(|part| name.contains(part))
            || (name.starts_with("secrets.") && (is_yaml(name) || name.ends_with(".json")))
            || (is_file && (is_named_secret(name) || is_named_secret(&lower)))
    })
}

/// `Read` の道具にも同じ名前を聞かせる、Claude Code の規則。[`is_secret`] より広くてよい（届いたものは
/// Deck が見て、見本などは許す）。
pub(super) fn secret_rules() -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    let mut add = |name: String| {
        // 控えの終わりは、いくつ付いていてもよい（`server.key.bak.old`）。
        patterns.extend([format!("{name}.*"), format!("{name}~*")]);
        patterns.push(name);
    };
    for name in SECRET_NAMES {
        add(name.to_string());
    }
    for head in SECRET_HEADS {
        add(format!("{head}*"));
    }
    for end in SECRET_ENDS {
        add(format!("*{end}"));
        add(format!("*{end}.[0-9]*"));
    }
    for name in [
        "*.env.*",
        ".env*",
        ".flaskenv",
        "*.tfstate.*",
        "*.tfvars.*",
        "secrets.*ml",
        "*credentials*",
        "*token*",
        "*secret*",
        "*passw*",
        "*[_-]key*",
        "*apikey*",
        "service[-_]account*",
        "*firebase-adminsdk*",
        "secrets.*.json",
    ] {
        add(name.to_string());
    }
    let mut rules: Vec<String> = patterns
        .iter()
        .map(|pattern| format!("Read(**/{pattern})"))
        .collect();
    rules.extend(
        SECRET_NAMES
            .iter()
            .map(|name| format!("Read(**/{name}/**)")),
    );
    rules
}

/// `path`（絶対パスか、作業フォルダからの道のり）の、字面とリンクの先のどちらかが秘密の名前か。
pub(super) fn touches_secret(tree: &Worktree, path: &str) -> bool {
    is_secret(tree.inside_text(path))
        || tree
            .real_relative(path)
            .is_some_and(|real| is_secret(&real.to_string_lossy()))
}

/// 依存を決めるファイル。書き換えると、次のビルドで新しいパッケージが入って動く。
const DEPENDENCY_FILES: [&str; 30] = [
    "environment.yml",
    "environment.yaml",
    ".terraform.lock.hcl",
    "constraints.txt",
    "gradle-wrapper.properties",
    "gradle.lockfile",
    "mix.lock",
    "podfile.lock",
    "pubspec.lock",
    "pylock.toml",
    "bun.lockb",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile",
    "gemfile.lock",
    "pipfile",
    "pipfile.lock",
    "cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "go.mod",
    "go.sum",
    "package.resolved",
];

fn is_dependency_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    DEPENDENCY_FILES.contains(&name.as_str())
        || ((name.ends_with(".txt") || name.ends_with(".in"))
            && (name.starts_with("requirements")
                || ["-", "_", "."]
                    .iter()
                    .any(|dot| name.contains(&format!("{dot}requirements.")))
                || path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|dir| dir.eq_ignore_ascii_case("requirements"))))
}

/// あとで勝手に動くものか、エージェントの設定のうち、[`crate::is_protected`] にないもの。あちらの一覧は
/// この決まりを入れていない企画にも効くので、足さずにここで見る。
const ALSO_PROTECTED: [&str; 154] = [
    "wrangler.jsonc",
    "firebase.json",
    ".goreleaser.yml",
    ".goreleaser.yaml",
    ".simple-git-hooks.json",
    ".simple-git-hooks.cjs",
    "simple-git-hooks.json",
    "simple-git-hooks.cjs",
    ".lefthook.json",
    "lefthook-local.json",
    "prek.toml",
    "hk.pkl",
    ".huskyrc",
    ".gitlab",
    "procfile",
    "fly.toml",
    "render.yaml",
    "renovate.json",
    ".releaserc",
    "release.config.js",
    ".python-version",
    ".node-version",
    ".nvmrc",
    ".pnp.cjs",
    ".run",
    ".fleet",
    ".pytest.ini",
    "pytest.ini",
    "pytest.toml",
    "setup.cfg",
    "nextest.toml",
    ".gitconfig",
    ".overcommit.yml",
    "lefthook.json",
    "lefthook-local.toml",
    ".forgejo",
    ".gitea",
    ".cirrus.yml",
    "appveyor.yml",
    ".appveyor.yml",
    "cloudbuild.yaml",
    "cloudbuild.yml",
    "buildspec.yml",
    "buildspec.yaml",
    "azure-pipelines.yaml",
    ".drone.yaml",
    ".woodpecker.yaml",
    ".mise.local.toml",
    ".gitpod.yml",
    ".replit",
    "devbox.json",
    "devenv.nix",
    "default.nix",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".lvimrc",
    "agent.md",
    "qwen.md",
    ".qwen",
    "crush.md",
    ".rules",
    ".amazonq",
    ".trae",
    ".augment",
    ".aider.conf.yml",
    ".claude-plugin",
    ".continue",
    ".drone.yml",
    ".helix",
    ".junie",
    ".kiro",
    ".pre-commit-config.yml",
    ".taskfile.yaml",
    ".taskfile.yml",
    ".woodpecker",
    ".woodpecker.yml",
    "hooks.json",
    "mise",
    "netlify.toml",
    "taskfile.dist.yaml",
    "taskfile.dist.yml",
    "vercel.json",
    "wrangler.toml",
    ".buildkite",
    ".clinerules",
    ".dir-locals.el",
    ".goosehints",
    ".lefthook",
    ".lefthook-local.yml",
    ".lefthook.toml",
    ".lefthook.yaml",
    ".lefthook.yml",
    ".mise",
    ".opencode",
    ".pnpmfile.mjs",
    ".pytest.toml",
    ".roo",
    ".ruff.toml",
    ".tool-versions",
    ".travis.yml",
    ".vimrc",
    "agents.override.md",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    "deno.json",
    "deno.jsonc",
    "flake.nix",
    "lefthook-local.yaml",
    "lefthook-local.yml",
    "lefthook.toml",
    "mise.local.toml",
    "opencode.json",
    "ruff.toml",
    "shell.nix",
    ".agents",
    ".circleci",
    ".codex",
    ".cursor",
    ".cursorrules",
    ".exrc",
    ".gemini",
    ".gitlab-ci.yml",
    ".ignore",
    ".justfile",
    ".lfsconfig",
    ".mise.toml",
    ".nvim.lua",
    ".nvimrc",
    ".pnpmfile.cjs",
    ".rgignore",
    ".swiftpm",
    ".windsurf",
    ".windsurfrules",
    ".yarn",
    "action.yaml",
    "action.yml",
    "agents.md",
    "bunfig.toml",
    "compose.yaml",
    "compose.yml",
    "containerfile",
    "gemini.md",
    "jenkinsfile",
    "mise.toml",
    "noxfile.py",
    "pnpm-workspace.yaml",
    "taskfile.yaml",
    "taskfile.yml",
    "tox.ini",
    "warp.md",
];

fn is_yaml(name: &str) -> bool {
    name.ends_with(".yml") || name.ends_with(".yaml")
}

pub(super) fn is_also_protected(path: &Path) -> bool {
    path.iter().any(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        ALSO_PROTECTED.contains(&name.as_str())
            || name.ends_with(".just")
            || name.ends_with(".code-workspace")
            || [
                "containerfile.",
                ".releaserc",
                "release.config.",
                ".renovaterc",
                ".huskyrc",
            ]
            .iter()
            .any(|head| name.starts_with(head))
            || name.ends_with(".dockerfile")
            || name.starts_with(".lintstagedrc")
            || name.starts_with("lint-staged.config.")
            || (name.starts_with("mise.") && name.ends_with(".toml"))
            || (name.starts_with("compose.") && is_yaml(&name))
    })
}

/// `path` が、git の設定で決めたフックの場所（`core.hooksPath`）の中か、それを含むフォルダか。
pub(super) fn is_hook(tree: &Worktree, path: &Path) -> bool {
    let near = |dir: PathBuf| path.starts_with(&dir) || dir.starts_with(path);
    let Some(config) = tree.git_config() else {
        return true;
    };
    config.iter().any(|(key, value)| {
        if key == "core.hookspath" {
            return tree.relative(value).is_some_and(near)
                || tree.real_relative(value).is_some_and(near)
                || is_linked_hook(tree, value, path);
        }
        // 読み込む設定のファイル（`include.path`）は、git のフォルダからの道のりで書く。どこにあっても、
        // 同じ名前なら守る。
        (key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path")))
            && Path::new(value).file_name() == path.file_name()
    })
}

/// `path` が、フックの場所 `dir` の直下のリンクの先か、それを含むフォルダか。
fn is_linked_hook(tree: &Worktree, dir: &str, path: &Path) -> bool {
    let entries = tree
        .on_disk(dir)
        .and_then(|dir| std::fs::read_dir(dir).ok());
    entries.into_iter().flatten().flatten().any(|entry| {
        tree.real_relative(&entry.path().to_string_lossy())
            // リンクの先を含むフォルダも、移すか上に写すと、フックが替わる。
            // フォルダへのリンクなら、中のファイルをフックが読み込む。
            .is_some_and(|real| real.starts_with(path) || path.starts_with(&real))
    })
}

const DEPENDENCY: &str = "依存を決めるファイルを書き換える（パッケージの導入になりうる）";
const PROTECTED: &str = "あとで勝手に動くものか、エージェントの設定を書き換える";
pub(super) const SHARED: &str = "ほかの場所と中身を共有しているファイル（ハードリンク）に書く";
const DOTS: &str = "`..` は使わず、作業フォルダからの道のりで書く";

/// `*` などで当たるファイルの数の上限。
const MAX_MATCHES: usize = 5_000;
/// フォルダの中を調べるときの、項目の数の上限。
const MAX_ENTRIES: usize = 20_000;

/// 作業フォルダの中の、今いる場所（作業フォルダからの相対の道のり）から見た場所の確かめ。
pub(super) struct Places<'a> {
    pub tree: &'a Worktree,
    pub autonomy: &'a WorkAutonomy,
    pub cwd: PathBuf,
    /// 前のコマンドかヒアドキュメントから、標準入力に中身が渡るか。
    pub piped: bool,
    /// 標準入力に、ファイル（`<`）かパイプの中身が渡るか。
    pub fed: bool,
    /// 同じ文の前のコマンドが、作業フォルダをどう変えるか。確かめるのは文が動く前なので、変わったあとの
    /// ことは分からない。
    pub changed: Changed,
    /// 今のコマンドが触った場所（箱を使う企画だけで覚える）。
    pub touch: std::cell::Cell<Touch>,
}

/// 同じ文の前のコマンドによる変わり方。並びは軽い順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Changed {
    /// 変わらない。
    No,
    /// ファイルを書く・消すか、空のフォルダを作る。どれも1つずつ確かめた場所なので、まとめて読んでもよい。
    Files,
    /// フォルダごと移るか、`.gitignore` が変わる。どこに何があり、何が無視されるかは分からない。
    Moved,
    /// 何が置かれるか分からない（`git merge`・`git stash apply` など）。
    Any,
}

/// 前のコマンドの結果しだいで変わる確かめを、別の実行に分けさせる。
pub(super) const SPLIT: &str = "同じ文の前のコマンドがファイルを変えるので、先に確かめられない。\
ここで分けて、別々に実行する";

impl Places<'_> {
    /// 今いる場所からの道のりを、作業フォルダからの道のりにする（絶対パスはそのまま）。
    pub fn resolve(&self, path: &str) -> String {
        if Path::new(path).is_absolute() {
            path.to_string()
        } else {
            self.cwd.join(path).to_string_lossy().into_owned()
        }
    }

    /// 今いるフォルダを読む（場所を渡されなかった道具）。
    pub fn read_here(&self) {
        let here = self.cwd.to_string_lossy();
        self.touched(if here.is_empty() { "." } else { &here }, false);
    }

    /// 作業フォルダからの道のり `resolved` に触ると分かった。
    fn touched(&self, resolved: &str, write: bool) {
        if let Some(sandbox) = &self.autonomy.sandbox {
            let mut touch = self.touch.get();
            sandbox.touch(&mut touch, self.tree, resolved, write);
            self.touch.set(touch);
        }
    }

    /// `path` を読んでよいか。`*` などは、シェルより広めに展開して、当たるものを1つずつ確かめる。
    pub fn read(&self, word: &Word) -> Verdict {
        self.look(word, false)
    }

    /// `path` の名前や大きさだけを見てよいか。中身は出ないので、秘密の名前でもよい。
    pub fn list(&self, word: &Word) -> Verdict {
        self.look(word, true)
    }

    fn look(&self, word: &Word, names_only: bool) -> Verdict {
        let paths = match self.expand(word) {
            Ok(paths) => paths,
            Err(refused) => return refused,
        };
        if !word.glob {
            return self.look_one(&word.text, names_only);
        }
        if paths
            .iter()
            .all(|path| self.look_one(path, names_only) == Verdict::Read)
        {
            Verdict::Read
        } else {
            Verdict::rephrase(
                "`*` などが、秘密か作業フォルダの外のファイルに当たりうる。読むファイルの名前を1つずつ書く",
            )
        }
    }

    fn look_one(&self, path: &str, names_only: bool) -> Verdict {
        if path == "-" || path == "/dev/null" {
            return Verdict::Read;
        }
        if has_dots(path) {
            return Verdict::rephrase(DOTS);
        }
        // zsh の設定によっては、`^` も `*` のように展開される。
        if path.contains('^') {
            return Verdict::rephrase("`^` を含む名前は読めない");
        }
        if self.changed == Changed::Any {
            return Verdict::rephrase(SPLIT);
        }
        let resolved = self.resolve(path);
        self.touched(&resolved, false);
        if names_only && self.tree.contains(&resolved) {
            Verdict::Read
        } else if touches_secret(self.tree, &resolved) {
            Verdict::ask(SECRET)
        } else if self.tree.contains(&resolved) || self.autonomy.in_read_dirs(path) {
            Verdict::Read
        } else if path.starts_with("/tmp/claude-") || path.contains("/.claude/projects/") {
            Verdict::rephrase("Claude Code が置いた長い出力の控えは、Read の道具で読む")
        } else if path == "/tmp" || path.starts_with("/tmp/") {
            Verdict::rephrase(if self.autonomy.has_sandbox() {
                "一時ファイルは /tmp でなく、作業フォルダの target/deck-scratch/ に置いて読む"
            } else {
                "一時ファイルは /tmp でなく、作業フォルダの target/ などに置いて読む"
            })
        } else {
            Verdict::ask("作業フォルダの外を読む")
        }
    }

    /// シェルが展開しうる場所。`*`・`?`・`[ ]` を含む項目は、その前と後ろの文字だけを比べるので、実際の
    /// 展開より広い（隠しファイルも入れる）。何にも当たらなければ、書いたとおりの場所。
    fn expand(&self, word: &Word) -> Result<Vec<String>, Verdict> {
        const GLOB: [char; 4] = ['*', '?', '[', ']'];
        let path = word.text.as_str();
        if !word.glob {
            return Ok(vec![path.to_string()]);
        }
        if self.changed >= Changed::Moved {
            return Err(Verdict::rephrase(SPLIT));
        }
        // 展開した名前が旗にならない形だけ。
        if path.starts_with(['*', '?', '[', '-'])
            || path.contains("**")
            || has_dots(path)
            || path
                .split('/')
                .any(|part| part.starts_with('.') && part.contains(GLOB))
        {
            return Err(Verdict::rephrase(
                "`*` は `./*.rs` や `src/*.rs` のように、場所を付けて1段ずつ書く",
            ));
        }
        let many = || Verdict::rephrase("`*` に当たるファイルが多すぎるか、調べられない");
        let join = |base: &str, name: &str| match base {
            "" => name.to_string(),
            base if base.ends_with('/') => format!("{base}{name}"),
            base => format!("{base}/{name}"),
        };
        let mut found = vec![if path.starts_with('/') { "/" } else { "" }.to_string()];
        for part in path.split('/').filter(|part| !part.is_empty()) {
            let (Some(first), Some(last)) = (part.find(GLOB), part.rfind(GLOB)) else {
                found = found.iter().map(|base| join(base, part)).collect();
                continue;
            };
            let head = part[..first].to_ascii_lowercase();
            let tail = part[last + 1..].to_ascii_lowercase();
            let mut next = Vec::new();
            for base in &found {
                // 読んでよくないフォルダは、中を見ずに断る。
                let here = if base.is_empty() { "." } else { base };
                match self.look_one(here, false) {
                    Verdict::Read => {}
                    refused => return Err(refused),
                }
                let Some(dir) = self.tree.on_disk(&self.resolve(here)) else {
                    continue;
                };
                if !dir.is_dir() {
                    continue;
                }
                for entry in std::fs::read_dir(dir).map_err(|_| many())? {
                    let name = entry.map_err(|_| many())?.file_name();
                    let name = name.to_str().ok_or_else(many)?;
                    let lower = name.to_ascii_lowercase();
                    if lower.starts_with(&head) && lower.ends_with(&tail) {
                        next.push(join(base, name));
                    }
                    if next.len() > MAX_MATCHES {
                        return Err(many());
                    }
                }
            }
            found = next;
        }
        // 今はないものも、書けるフォルダの中には、箱の中のコードがあとで置ける。
        for path in &found {
            self.touched(&self.resolve(path), false);
        }
        found.retain(|path| self.tree.on_disk(&self.resolve(path)).is_some());
        if found.is_empty() {
            // 設定（`nullglob`）しだいで語ごと消え、読むファイルのないコマンドになる。
            if self.tree.is_missing(path) {
                return Err(Verdict::rephrase("`*` に当たるファイルがない"));
            }
            found.push(path.to_string());
        }
        Ok(found)
    }

    /// `word`（`*` などを含んでよい）が、フォルダに当たりうるか。同じ文でフォルダが移るときは、まだない
    /// 場所もフォルダとみなす。
    pub fn hits_dir(&self, word: &Word) -> bool {
        self.expand(word).is_ok_and(|paths| {
            paths
                .iter()
                .any(|path| match self.tree.on_disk(&self.resolve(path)) {
                    Some(path) => path.is_dir(),
                    None => self.changed >= Changed::Moved,
                })
        })
    }

    /// `word` に書くと、git が無視するファイルが変わるか。リンクの先が `.gitignore` のときと、設定
    /// （`core.excludesFile`）で決めたファイルも見る。
    pub fn changes_ignores(&self, word: &Word) -> bool {
        let resolved = self.resolve(&word.text);
        let real = self.tree.real_relative(&resolved);
        let is_ignore = |path: &Path| {
            path.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(".gitignore"))
        };
        is_ignore(Path::new(&word.text))
            || real.as_deref().is_some_and(is_ignore)
            || self.tree.git_config().is_none_or(|config| {
                config.iter().any(|(key, value)| {
                    key == "core.excludesfile"
                        && self.tree.contains(value)
                        && (self.tree.relative(value) == self.tree.relative(&resolved)
                            || self.tree.real_relative(value) == real)
                })
            })
    }

    /// 試験と分かる名前か（[`is_test_path`]）。リンクなら、先も見る。
    pub fn is_test(&self, path: &str) -> bool {
        is_test_path(path)
            && self
                .tree
                .real_relative(&self.resolve(path.trim_end_matches('/')))
                .is_none_or(|real| is_test_path(&real.to_string_lossy()))
    }

    /// 作業フォルダの中か（依存のソースなどの、読むだけのフォルダを含まない）。その場所のコードを動かす
    /// ものに使う。
    pub fn own(&self, word: &Word) -> Verdict {
        if word.glob {
            return Verdict::rephrase("動かすものの場所は、`*` を使わずに書く");
        }
        match self.read(word) {
            Verdict::Read if !self.tree.contains(&self.resolve(&word.text)) => {
                Verdict::ask("作業フォルダの外のコードを動かす")
            }
            verdict => verdict,
        }
    }

    /// `dir`（作業フォルダからの道のり）の中の、git に入れていない変更をまとめて扱ってよいか。
    pub fn changes_ok(&self, dir: &str, sweep: Sweep) -> Verdict {
        // `git add` してあるものは、`git merge` などのほかでは、確かめたコマンドでしか変わらない。
        let limit = match sweep {
            Sweep::Staged => Changed::Any,
            Sweep::Tracked | Sweep::Everything => Changed::Moved,
        };
        if self.changed >= limit {
            return Verdict::rephrase(SPLIT);
        }
        match self.tree.swept_files(dir, sweep) {
            Some(files) if !files.iter().any(|file| is_secret(file)) => Verdict::Read,
            Some(_) => Verdict::ask("秘密らしいファイルが、まとめて入る"),
            None => Verdict::ask("まとめて入るファイルを調べられない"),
        }
    }

    /// `word` に当たるフォルダを、1つずつ `check` で確かめる。
    pub fn each_dir(&self, word: &Word, check: impl Fn(&str) -> Verdict) -> Verdict {
        if !self.hits_dir(word) {
            return Verdict::Read;
        }
        match self.expand(word) {
            Ok(paths) => paths
                .iter()
                .filter(|path| self.hits_dir(&plain(path)))
                .map(|path| check(path))
                .fold(Verdict::Read, Verdict::and),
            Err(refused) => refused,
        }
    }

    /// まとめて移す・写す・消すものの中に、リンク（移すと指す先が変わる）も、守る場所も、秘密もないか。
    pub fn movable(&self, path: &str) -> Verdict {
        const LINK: &str = "リンクを含むものは、まとめて移す・写す・消すことができない";
        // フックの場所を含むフォルダを移すと、フックを置いたり外したりできる。
        if self
            .tree
            .relative(&self.resolve(path))
            .is_some_and(|path| is_hook(self.tree, &path))
        {
            return Verdict::ask(PROTECTED);
        }
        let Some(top) = self.tree.on_disk(&self.resolve(path)) else {
            return Verdict::Read;
        };
        let is_link = |path: &Path| {
            path.symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
        };
        if is_link(&top) {
            return Verdict::rephrase(LINK);
        }
        let mut dirs = if top.is_dir() { vec![top] } else { Vec::new() };
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Verdict::rephrase("フォルダの中を調べられない");
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    return Verdict::rephrase("フォルダの中を調べられない");
                };
                seen += 1;
                if seen > MAX_ENTRIES {
                    return Verdict::rephrase("フォルダが大きすぎて調べられない");
                }
                let path = entry.path();
                if is_link(&path) {
                    return Verdict::rephrase(LINK);
                }
                if shares_content(self.tree, &path.to_string_lossy()) {
                    return Verdict::ask(SHARED);
                }
                if is_secret(&entry.file_name().to_string_lossy()) {
                    return Verdict::ask(SECRET);
                }
                // `config` と `head` を守るのは、ファイルのときだけ。
                let mut name = PathBuf::from(entry.file_name());
                if path.is_dir() {
                    name.push("x");
                }
                if crate::is_protected(&name) || is_also_protected(&name) {
                    return Verdict::ask(PROTECTED);
                }
                // `requirements/base.txt` は、フォルダの名前と合わせて決まる。
                let named = Path::new(dir.file_name().unwrap_or_default()).join(&name);
                if is_dependency_file(&named) {
                    return Verdict::ask(DEPENDENCY);
                }
                if path.is_dir() {
                    dirs.push(path);
                }
            }
        }
        Verdict::Read
    }

    /// `path` に書いて（作って・消して）よいか。
    pub fn write(&self, word: &Word) -> Verdict {
        let path = word.text.as_str();
        if path == "/dev/null" {
            return Verdict::Read;
        }
        if word.glob {
            return Verdict::rephrase("書く・移す・消すファイルは、`*` を使わずに1つずつ書く");
        }
        if has_dots(path) {
            return Verdict::rephrase(DOTS);
        }
        if path.contains('^') {
            return Verdict::rephrase("`^` を含む名前は使えない");
        }
        if self.changed == Changed::Any {
            return Verdict::rephrase(SPLIT);
        }
        if ["/dev/stdout", "/dev/stderr"].contains(&path) {
            return Verdict::rephrase("画面に出すのは `>&2` と書く");
        }
        let mut path = self.resolve(path);
        self.touched(&path, true);
        // `config` を守るのは、git の設定に見えるファイルを作らせないため。今あるフォルダなら構わない。
        if path.trim_end_matches('/').ends_with("/config") || path.trim_end_matches('/') == "config"
        {
            let is_dir = |path: &Path| path.symlink_metadata().is_ok_and(|meta| meta.is_dir());
            if self.changed == Changed::No
                && self.tree.on_disk(&path).is_some_and(|path| is_dir(&path))
            {
                path = format!("{}/x", path.trim_end_matches('/'));
            }
        }
        write_or_move(self.autonomy, self.tree, &path)
    }

    /// `cd <path>` のあとの場所。作業フォルダの中の、今あるフォルダのときだけ。
    pub fn enter(&self, word: &Word) -> Result<PathBuf, Verdict> {
        let path = word.text.as_str();
        // `cd -P` や `cd --` は、その名前のフォルダがあっても、行き先のない `cd`（ホーム）になる。
        if word.glob || path.is_empty() || path.starts_with(['-', '+']) || has_dots(path) {
            return Err(Verdict::rephrase(
                "`cd` は、作業フォルダの中のフォルダの名前だけで書く",
            ));
        }
        let resolved = self.resolve(path);
        if !self.tree.contains(&resolved) {
            return Err(Verdict::ask("作業フォルダの外に移る"));
        }
        if !self.tree.is_dir(&resolved) {
            return Err(Verdict::rephrase("`cd` の先のフォルダがまだない"));
        }
        let Some(cwd) = self.tree.relative(&resolved) else {
            return Err(Verdict::ask("作業フォルダの外に移る"));
        };
        // 移ったあとの git は実際の場所で動く。リンクや、大文字と小文字の違う名前で入ると、Deck が調べる
        // 場所とずれる。
        if self
            .tree
            .real_relative(&resolved)
            .is_some_and(|real| real != cwd)
        {
            return Err(Verdict::rephrase(
                "`cd` は、リンクでなく、実際のフォルダの名前で書く",
            ));
        }
        Ok(cwd)
    }

    /// フォルダ `source` を `target` という名前にしても、置き場所の名前で決まる依存のファイル
    /// （`requirements/base.txt`）ができないか。
    pub fn dir_name_ok(&self, source: &Word, target: &Word) -> Verdict {
        let name = target.text.trim_end_matches('/').rsplit('/').next();
        if name.is_some_and(|name| name.eq_ignore_ascii_case("requirements"))
            && (self.hits_dir(source) || self.changed != Changed::No)
        {
            Verdict::ask(DEPENDENCY)
        } else {
            Verdict::Read
        }
    }
}

/// `..` の項目を含むか（`a..b` のような範囲は含まない）。
pub(super) fn has_dots(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|part| part == Component::ParentDir)
}

/// 道具（`Edit` など）が書くファイルの確かめ。
pub(super) fn tool_write(tree: &Worktree, path: &str) -> Verdict {
    if touches_secret(tree, path) {
        Verdict::ask(SECRET)
    } else if is_dependency_file(Path::new(path))
        || tree
            .real_relative(path)
            .is_some_and(|real| is_dependency_file(&real))
    {
        Verdict::ask(DEPENDENCY)
    } else if [tree.relative(path), tree.real_relative(path)]
        .iter()
        .flatten()
        .any(|path| is_also_protected(path) || is_hook(tree, path))
    {
        Verdict::ask(PROTECTED)
    } else if tree.writable(path) {
        if shares_content(tree, path) {
            Verdict::ask(SHARED)
        } else {
            Verdict::Write
        }
    } else if tree.contains(path) {
        Verdict::ask(PROTECTED)
    } else {
        Verdict::ask("作業フォルダの外に書く")
    }
}

/// ハードリンクで、ほかの場所（作業フォルダの外かもしれない）と中身を共有しているファイルか。cargo は
/// `target/` の中でハードリンクを使う。
fn shares_content(tree: &Worktree, path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let in_target = tree
        .relative(path)
        .is_some_and(|path| path.iter().any(|name| name == "target"));
    !in_target
        && tree
            .on_disk(path)
            .and_then(|path| path.metadata().ok())
            .is_some_and(|meta| meta.is_file() && meta.nlink() > 1)
}

/// `/tmp` に書くものは、作業フォルダの中に書かせる。
pub(super) fn write_or_move(autonomy: &WorkAutonomy, tree: &Worktree, path: &str) -> Verdict {
    match tool_write(tree, path) {
        Verdict::Ask(_)
            if !tree.contains(path) && (path == "/tmp" || path.starts_with("/tmp/")) =>
        {
            Verdict::rephrase(if autonomy.has_sandbox() {
                "一時ファイルは /tmp でなく、作業フォルダの target/deck-scratch/ に書く"
            } else {
                "一時ファイルは /tmp でなく、作業フォルダの target/ などの追跡しない場所に書く"
            })
        }
        Verdict::Ask(_) if !tree.contains(path) && path.contains("/.claude/projects/") => {
            Verdict::rephrase("自動の覚え書きには書かず、残したいことは最後の返答に書く")
        }
        verdict => verdict,
    }
}

/// `cp`・`mv` で `target` に置いたときの、書く場所の名前。
pub(super) fn placed(target: &str, source: &str) -> Option<Word> {
    let name = Path::new(source).file_name()?.to_str()?;
    Some(plain(&format!("{}/{name}", target.trim_end_matches('/'))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names() {
        for secret in [
            ".env",
            "a/.env.local",
            ".env.production",
            "prod.env",
            "certs/server.pem",
            "id_ed25519",
            "x/credentials.json",
            "secrets.yaml",
            ".env-prod",
            "server.key~",
            ".netrc.old",
            "AuthKey.p8",
            "x.tfvars",
            ".git/config",
            ".npmrc",
            ".envrc",
            "server.key.bak",
            "secrets/db.txt",
            "a.jks",
        ] {
            assert!(is_secret(secret), "{secret}");
        }
        for plain in [
            ".env.example",
            ".env.sample",
            "src/env.rs",
            "src/secrets.rs",
            "id_rsa.pub",
            ".gitignore",
            ".github/workflows/x.yml",
            "docs/secrets-policy.md",
            "src/key.rs",
        ] {
            assert!(!is_secret(plain), "{plain}");
        }
    }

    /// 秘密とみなす名前は、`Read` の道具でも Deck に届く（規則のほうが広い）。
    #[test]
    fn the_read_rules_cover_every_secret_name() {
        let mut names: Vec<String> = SECRET_NAMES.iter().map(|name| name.to_string()).collect();
        for word in [
            "token",
            "secret",
            "secrets",
            "password",
            "passwd",
            "credentials",
            "apikey",
            "apikeys",
            "api_key",
            "api-key",
            "secret_key",
            "private_key",
            "service-account",
            "deploy_key",
            "firebase-adminsdk",
            "id_rsa",
            ".env",
            "server",
        ] {
            for head in ["", "prod-", "my", "dev.", "x_"] {
                for tail in ["", "-prod", ".local", "_x"] {
                    for end in [
                        "",
                        ".json",
                        ".yml",
                        ".yaml",
                        ".toml",
                        ".csv",
                        ".txt",
                        ".pem",
                        ".key",
                        ".env",
                        ".tfvars",
                        ".key.bak.old",
                        ".pem~",
                        ".json.1",
                    ] {
                        names.push(format!("{head}{word}{tail}{end}"));
                    }
                }
            }
        }
        names.retain(|name| is_secret(name));
        assert!(names.len() > 500, "{}", names.len());
        // 規則の当て方は `.gitignore` と同じ。
        let dir = crate::testing::TempDir::new();
        let git = |args: &[&str], input: &str| {
            use std::io::Write;
            let mut child = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let input = input.to_string();
            let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).unwrap());
            let output = child.wait_with_output().unwrap();
            writer.join().unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "--quiet"], "");
        let rules: Vec<String> = secret_rules()
            .iter()
            .filter_map(|rule| Some(rule.strip_prefix("Read(")?.strip_suffix(')')?.to_string()))
            .collect();
        std::fs::write(dir.path().join(".gitignore"), rules.join("\n")).unwrap();
        // git のフォルダの名前は、`check-ignore` が受けない。
        names.retain(|name| !name.starts_with(".git"));
        let covered = git(
            &["check-ignore", "--no-index", "--stdin"],
            &names.join("\n"),
        );
        let covered: Vec<&str> = covered.lines().collect();
        let missing: Vec<&String> = names
            .iter()
            .filter(|name| !covered.contains(&name.as_str()))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn unknown_and_abbreviated_flags_are_errors() {
        let flags = Flags {
            short: "la",
            short_value: "n",
            number: true,
            long: &["stat"],
            long_inline: &["color"],
            long_value: &["jq"],
            long_path: &["file"],
            ..Flags::default()
        };
        let words = |texts: &[&str]| -> Vec<Word> { texts.iter().map(|t| plain(t)).collect() };
        let ok = words(&[
            "-la",
            "-n5",
            "-n",
            "6",
            "-20",
            "--stat",
            "--color=x",
            "--jq",
            ".a",
            "--file=f",
            "p",
            "--",
            "-z",
        ]);
        let args = split(&ok, &flags).unwrap();
        let rest: Vec<&str> = args.rest.iter().map(|word| word.text.as_str()).collect();
        assert_eq!(rest, ["p", "-z"]);
        assert_eq!(args.value(&["n"]), Some("6"));
        assert_eq!(args.files[0].text, "f");
        assert!(args.has(&["stat"]) && args.has(&["jq"]) && !args.has(&["file2"]));
        for bad in [
            &["-x"][..],
            &["-lx"],
            &["--sta"],
            &["--stat=1"],
            &["--color"],
            &["--jq"],
            &["-n"],
        ] {
            assert!(split(&words(bad), &flags).is_err(), "{bad:?}");
        }
    }
}
