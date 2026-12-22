//! コマンドの旗と場所の確かめ。旗は知っているものだけを受ける（省略した長い旗や、知らない旗は受けない）。

use std::path::{Component, Path, PathBuf};

use super::shell::Word;
use super::{Verdict, WorkAutonomy};
use crate::Worktree;

/// コマンドが受ける旗。ここにないものは「知らない旗」になる。
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Flags {
    /// 値のない1文字の旗。まとめて書ける（`-la`）。
    pub short: &'static str,
    /// 値を取る1文字の旗（`-n 5`・`-n5`）。
    pub short_value: &'static str,
    /// 読むファイルを取る1文字の旗。
    pub short_path: &'static str,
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

    pub fn value(&self, names: &[&str]) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(name, _)| names.contains(&name.as_str()))
            .map(|(_, value)| value.as_str())
    }
}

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
        let mut next = |inline: Option<&str>| -> Result<String, String> {
            match inline {
                Some(value) => Ok(value.to_string()),
                None => match words.next() {
                    Some(value) if !value.glob => Ok(value.text.clone()),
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
                args.values.push((name.into(), next(inline)?));
            } else if flags.long_path.contains(&name) {
                let value = next(inline)?;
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
            if !path && !flags.short_value.contains(c) {
                return Err(text.into());
            }
            let tail = &cluster[at + c.len_utf8()..];
            let value = next((!tail.is_empty()).then_some(tail))?;
            if path {
                args.files.push(plain(&value));
            }
            args.values.push((name, value));
            break;
        }
    }
    Ok(args)
}

fn plain(text: &str) -> Word {
    Word {
        text: text.into(),
        ..Word::default()
    }
}

/// 秘密が入っていることの多い名前。読むのも、`git add` で出すのも聞く。
pub(super) fn is_secret(path: &str) -> bool {
    path.split('/').any(|name| {
        let name = name.to_ascii_lowercase();
        let example = [".example", ".sample", ".template"]
            .iter()
            .any(|end| name.ends_with(end));
        if let Some(rest) = name.strip_prefix(".env") {
            return !example && !rest.starts_with(char::is_alphabetic);
        }
        const NAMES: [&str; 14] = [
            ".git",
            ".ssh",
            ".gnupg",
            ".aws",
            ".kube",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            ".credentials.json",
            "credentials",
            "credentials.json",
            "credentials.toml",
            "auth.json",
        ];
        const KEYS: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "secrets."];
        const ENDS: [&str; 5] = [".pem", ".key", ".p12", ".pfx", ".env"];
        NAMES.contains(&name.as_str())
            || (KEYS.iter().any(|head| name.starts_with(head)) && !name.ends_with(".pub"))
            || ENDS.iter().any(|end| name.ends_with(end))
    })
}

/// 依存を決めるファイル。書き換えると、次のビルドで新しいパッケージが入って動く。
const DEPENDENCY_FILES: [&str; 12] = [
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
        || (name.starts_with("requirements") && name.ends_with(".txt"))
}

const DOTS: &str = "`..` は使わず、作業フォルダからの道のりで書く";

/// 作業フォルダの中の、今いる場所（作業フォルダからの相対の道のり）から見た場所の確かめ。
pub(super) struct Places<'a> {
    pub tree: &'a Worktree,
    pub autonomy: &'a WorkAutonomy,
    pub cwd: PathBuf,
}

impl Places<'_> {
    /// 今いる場所からの道のりを、作業フォルダからの道のりにする（絶対パスはそのまま）。
    fn resolve(&self, path: &str) -> String {
        if Path::new(path).is_absolute() {
            path.to_string()
        } else {
            self.cwd.join(path).to_string_lossy().into_owned()
        }
    }

    /// `path` を読んでよいか。
    pub fn read(&self, word: &Word) -> Verdict {
        let mut path = word.text.as_str();
        if path == "-" || path == "/dev/null" {
            return Verdict::Read;
        }
        if has_dots(path) {
            return Verdict::rephrase(DOTS);
        }
        if is_secret(self.tree.inside_text(path)) {
            return Verdict::ask("秘密の入ることが多いファイルに触る");
        }
        if word.glob {
            // 展開した名前が旗や隠しファイルにならない形（`src/*.rs`・`a*.md`）だけ。
            let last = path.rsplit('/').next().unwrap_or_default();
            if path.starts_with(['*', '?', '[', '-']) || last.starts_with('.') {
                return Verdict::rephrase(
                    "`*` は `./*.rs` や `src/*.rs` のように、場所を付けて書く",
                );
            }
            let head = path.split(['*', '?', '[']).next().unwrap_or_default();
            path = head.rsplit_once('/').map_or(".", |(dir, _)| dir);
            if path.is_empty() {
                path = "/";
            }
        }
        if self.tree.contains(&self.resolve(path)) || self.autonomy.in_read_dirs(path) {
            Verdict::Read
        } else {
            Verdict::ask("作業フォルダの外を読む")
        }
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
        if is_secret(self.tree.inside_text(path)) {
            return Verdict::ask("秘密の入ることが多いファイルに触る");
        }
        let path = self.resolve(path);
        if is_dependency_file(Path::new(&path)) {
            return Verdict::ask("依存を決めるファイルを書き換える（パッケージの導入になりうる）");
        }
        if self.tree.writable(&path) {
            Verdict::Write
        } else if self.tree.contains(&path) {
            Verdict::ask("あとで勝手に動くものか、エージェントの設定を書き換える")
        } else if path == "/tmp" || path.starts_with("/tmp/") {
            Verdict::rephrase(
                "一時ファイルは /tmp でなく、作業フォルダの target/ などの追跡しない場所に書く",
            )
        } else {
            Verdict::ask("作業フォルダの外に書く")
        }
    }

    /// `path` が今あるフォルダか。
    pub fn is_dir(&self, path: &str) -> bool {
        self.tree.is_dir(&self.resolve(path))
    }

    /// `cd <path>` のあとの場所。作業フォルダの中の、今あるフォルダのときだけ。
    pub fn enter(&self, word: &Word) -> Result<PathBuf, Verdict> {
        let path = word.text.as_str();
        if word.glob || path == "-" || has_dots(path) {
            return Err(Verdict::rephrase(DOTS));
        }
        let resolved = self.resolve(path);
        if !self.tree.contains(&resolved) {
            return Err(Verdict::ask("作業フォルダの外に移る"));
        }
        if !self.tree.is_dir(&resolved) {
            return Err(Verdict::rephrase("`cd` の先のフォルダがまだない"));
        }
        self.tree
            .relative(&resolved)
            .ok_or_else(|| Verdict::ask("作業フォルダの外に移る"))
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
    if is_secret(tree.inside_text(path)) {
        Verdict::ask("秘密の入ることが多いファイルに触る")
    } else if is_dependency_file(Path::new(path)) {
        Verdict::ask("依存を決めるファイルを書き換える（パッケージの導入になりうる）")
    } else if tree.writable(path) {
        Verdict::Write
    } else if tree.contains(path) {
        Verdict::ask("あとで勝手に動くものか、エージェントの設定を書き換える")
    } else {
        Verdict::ask("作業フォルダの外に書く")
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
            ".git/config",
            ".npmrc",
        ] {
            assert!(is_secret(secret), "{secret}");
        }
        for plain in [
            ".env.example",
            ".envrc",
            "src/env.rs",
            "id_rsa.pub",
            ".gitignore",
            ".github/workflows/ci.yml",
            "docs/secrets-policy.md",
            "src/key.rs",
        ] {
            assert!(!is_secret(plain), "{plain}");
        }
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
