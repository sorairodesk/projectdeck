//! 答えのない確認を保留にして、あとから1回だけ通すときの「場の印」（#841、docs/attention.md）。
//!
//! 保留の間も作業は進む。朝の許可で、見せたときと違うものが動かないように、保留にするときと通すときに
//! 同じ印を作って比べる。印に入るのは、作業フォルダの場所・ブランチと、操作に名前のあるファイルの中身。
//!
//! 印を作れる操作だけを保留にする。コマンドは、入力だけで行うことが決まるものを並べる。`git`・公開・手順の
//! 名前だけの文（`npm run x`）・知らないコマンドは、そのときの commit や作業フォルダの状態で結果が
//! 変わるので入れない。MCP の道具も、PR の番号だけで merge するものなどがあり、中身を読めないので入れない。

use std::io::Read;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::shell::{self, Simple};
use crate::risk::head_branch;

/// 中身を見るファイルの大きさの上限。
const MAX_FILE: u64 = 1024 * 1024;
/// 名前として見る語の数の上限。
const MAX_NAMES: usize = 256;
/// 名前になりうる長さの上限（バイト。Linux の道の上限）。
const MAX_NAME_LEN: usize = 4096;

/// `root` で動く操作の場の印。`None` は、保留にできない操作。
pub fn hold_scene(tool: &str, input: &Value, root: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let mut scene = Scene(Sha256::new());
    scene.add(root.as_os_str().as_encoded_bytes());
    scene.add(head_branch(&root).unwrap_or_default().as_bytes());
    match tool {
        "Bash" => {
            for name in names_in(input["command"].as_str()?, &root)? {
                scene.file(&root, &name)?;
            }
        }
        "Write" | "Edit" | "MultiEdit" => scene.file(&root, input["file_path"].as_str()?)?,
        "NotebookEdit" => scene.file(&root, input["notebook_path"].as_str()?)?,
        tool if tool.starts_with("mcp__") => return None,
        _ => {}
    }
    Some(format!("{:x}", scene.0.finalize()))
}

struct Scene(Sha256);

impl Scene {
    fn add(&mut self, bytes: &[u8]) {
        self.0.update((bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
    }

    /// `name` の場所と中身を足す。ファイルがなければ「なし」を足す。フォルダ・大きすぎるもの・読めないものは
    /// `None`。
    fn file(&mut self, root: &Path, name: &str) -> Option<()> {
        self.add(name.as_bytes());
        let path = root.join(name);
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            // ない名前と、名前になりえない長い文。
            Err(_) => {
                self.add(b"none");
                return Some(());
            }
        };
        if !meta.is_file() || meta.len() > MAX_FILE {
            return None;
        }
        let mut bytes = Vec::new();
        let file = std::fs::File::open(&path).ok()?;
        file.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_FILE {
            return None;
        }
        self.add(path.canonicalize().ok()?.as_os_str().as_encoded_bytes());
        self.add(&bytes);
        Some(())
    }
}

/// 保留にできるコマンドの文なら、ファイルの名前かもしれない語。
fn names_in(command: &str, root: &Path) -> Option<Vec<String>> {
    let simples = shell::parse(command).ok()?;
    let alone = simples.len() == 1;
    let mut names = Vec::new();
    for simple in &simples {
        if !simple.env.is_empty() || !simple.redirects.is_empty() {
            return None;
        }
        if simple.words.iter().any(|word| word.glob) {
            return None;
        }
        // `~` はシェルが開くので、名前がここでは決まらない。
        if simple
            .words
            .iter()
            .any(|word| !word.quoted && word.text.starts_with('~'))
        {
            return None;
        }
        let words: Vec<&str> = simple.words.iter().map(|word| word.text.as_str()).collect();
        let posts = alone && posts_to_github(&words);
        if !posts && (words.iter().any(|word| names_git(word)) || !allowed(simple, &words, root)) {
            return None;
        }
        for (at, word) in words.iter().enumerate() {
            let flag = at.checked_sub(1).map_or("", |before| words[before]);
            if !is_plain_text(words[0], flag, word) {
                add_names(word, &mut names)?;
            }
        }
    }
    (!simples.is_empty()).then_some(names)
}

/// `flag` に続く語 `word` が、ファイルとして読まれない文か（コメントの本文、`curl` で送る JSON など）。
fn is_plain_text(program: &str, flag: &str, word: &str) -> bool {
    // `- 直した` のような箇条書きでなければ、旗のことがある（前の旗に見える語が、ほかの旗の値だったとき）。
    let looks_like_flag = |word: &str| {
        let rest = word.strip_prefix('-');
        rest.is_some_and(|rest| !rest.starts_with(char::is_whitespace))
    };
    let joined = word.starts_with("--body=") || word.starts_with("--title=");
    if looks_like_flag(word) && !(program == "gh" && joined) {
        return false;
    }
    match program {
        "gh" => joined || matches!(flag, "--body" | "-b" | "--title" | "-t"),
        // `@` で始まるものだけが、ファイルの名前になる。
        "curl" => {
            matches!(
                flag,
                "-d" | "--data" | "--data-raw" | "--json" | "-H" | "--header"
            ) && !word.starts_with('@')
        }
        _ => false,
    }
}

/// `gh` のうち、入力だけで書くものが決まるもの。「最後のコメント」は、保留の間に別のものになり得る。
fn posts_to_github(words: &[&str]) -> bool {
    let last = |word: &&str| word.starts_with("--delete-last") || word.starts_with("--edit-last");
    !words.iter().any(last)
        && matches!(
            words,
            ["gh", "issue", "create" | "comment", ..] | ["gh", "pr", "comment", ..]
        )
}

/// 語の中に、`git` か `gh` という名前がある（`sudo`・`bash -c` などの中に隠れたものも）。
fn names_git(word: &str) -> bool {
    word.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|name| matches!(name, "git" | "gh"))
}

fn allowed(simple: &Simple, words: &[&str], root: &Path) -> bool {
    let [program, rest @ ..] = words else {
        return false;
    };
    let verb = rest.first().copied().unwrap_or_default();
    match *program {
        "npm" | "pnpm" => matches!(
            verb,
            "install" | "i" | "ci" | "add" | "uninstall" | "remove" | "rm" | "update" | "up"
        ),
        "yarn" => matches!(verb, "install" | "add" | "remove" | "up" | "upgrade"),
        "cargo" => matches!(verb, "add" | "install" | "remove" | "uninstall" | "update"),
        "pip" | "pip3" => matches!(verb, "install" | "uninstall"),
        "uv" => match verb {
            "pip" => matches!(rest.get(1).copied(), Some("install" | "uninstall")),
            _ => matches!(verb, "add" | "remove" | "sync" | "lock"),
        },
        "bash" | "sh" | "python" | "python3" | "node" => {
            !verb.starts_with('-') && !verb.is_empty() && is_script(&root.join(verb))
        }
        // 自分で名前を開く書き方（`{a,b}`・`[a-z]`）、1つの語にいくつもの名前を書く形（`f=@a;type=…`・`f=<a`）、
        // 名前をさらに引用符で囲む形（`f=@"a"`）は、中身を見るファイルが決まらない。
        "curl" | "wget" => {
            let opens = |at: usize| {
                let word = words[at];
                word.to_ascii_lowercase().contains("file:")
                    || (word.contains([';', ',', '<', '{', '[', '"', '\\'])
                        && !is_plain_text(program, words[at - 1], word))
            };
            !rest.is_empty() && !(1..words.len()).any(opens)
        }
        "mkdir" | "touch" | "cp" | "mv" | "rm" | "chmod" => !rest.is_empty(),
        script => !simple.words[0].quoted && script.contains('/') && is_script_in(root, script),
    }
}

/// 台本のファイルか。`node_modules` の中（`.bin/npm` など）は道具で、名前で呼ぶ知らないコマンドと同じ。
fn is_script(path: &Path) -> bool {
    let tool = path
        .components()
        .any(|part| part.as_os_str() == "node_modules");
    !tool && path.is_file()
}

/// 道で書いた、作業フォルダの中の台本か。`/usr/bin/sudo` のような道具の道は入れない。
fn is_script_in(root: &Path, script: &str) -> bool {
    let path = root.join(script);
    is_script(&path) && path.canonicalize().is_ok_and(|real| real.starts_with(root))
}

/// 語 `word` から、ファイルの名前かもしれない所を `names` に足す：語の全体、`=`・`@`・`:`・`<` のあと、旗と名前を
/// まとめて書いた語（`-sTx`）の2文字目より後ろのどこからでも。`;`・`,`・`[`・`:` の前で切ったものも。多すぎて
/// 確かめきれなければ `None`。
fn add_names(word: &str, names: &mut Vec<String>) -> Option<()> {
    let mut push = |name: &str| {
        let name = name.trim();
        // 長すぎるものと、改行のあるもの（コメントの本文など）は、名前でない。
        let plain = name.len() <= MAX_NAME_LEN && !name.contains(['\0', '\n']);
        if name.is_empty() || !plain || names.iter().any(|known| known == name) {
            return Some(());
        }
        names.push(name.to_string());
        (names.len() <= MAX_NAMES).then_some(())
    };
    let after = word.match_indices(['=', '@', ':', '<']);
    let mut starts: Vec<usize> = after.map(|(at, _)| at + 1).collect();
    if word.starts_with('-') && !word.starts_with("--") {
        // 旗のかたまりに空白は入らないので、最初の空白まで。
        let flags = word.char_indices().take_while(|(_, c)| !c.is_whitespace());
        starts.extend(flags.skip(2).map(|(at, _)| at));
    }
    starts.push(0);
    if starts.len() > MAX_NAMES {
        return None;
    }
    for start in starts {
        let rest = &word[start..];
        push(rest)?;
        for (at, _) in rest.match_indices([';', ',', '[', ':']) {
            if at > MAX_NAME_LEN {
                break;
            }
            push(&rest[..at])?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use serde_json::json;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("deck-hold-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join(".git")).unwrap();
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/work\n").unwrap();
            std::fs::write(dir.join("x.sh"), "echo 1\n").unwrap();
            for tool in ["node_modules/.bin/tool", "node_modules/tool/cli.js"] {
                std::fs::create_dir_all(dir.join(tool).parent().unwrap()).unwrap();
                std::fs::write(dir.join(tool), "").unwrap();
            }
            std::fs::write(dir.join("body.md"), "body\n").unwrap();
            Self(dir)
        }

        fn bash(&self, command: &str) -> Option<String> {
            hold_scene("Bash", &json!({ "command": command }), &self.0)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_commands_decided_by_their_input_can_be_held() {
        let dir = Dir::new("allowed");
        for command in [
            "npm install leftpad",
            "cargo add serde && cargo update",
            "uv pip install x",
            "bash x.sh --fast",
            "./x.sh",
            "gh issue create --title 'git の使い方' --body-file body.md",
            "gh pr comment 3 --body done",
            "curl -d@body.md https://example.com/",
            "rm body.md",
            "gh pr comment 3 --body '- Fixed the bug.'",
            "gh pr comment 3 --body 'sub, x を直した。sub: も見た'",
            "curl -H 'Accept: a,b' -d '{\"a\": [1, 2]}' https://example.com/",
        ] {
            assert!(dir.bash(command).is_some(), "{command}");
        }
        for command in [
            "git push origin work",
            "timeout 600 git push",
            "sudo git push",
            "ssh host 'git pull'",
            "bash -c 'git push --force'",
            "gh pr merge 3",
            "gh api repos/a/b -X DELETE",
            "gh issue create --title a && npm install x",
            "npm publish",
            "cargo publish",
            "npm run deploy",
            "just release",
            "make x",
            "wrangler deploy",
            "sudo rm x",
            "/usr/bin/env npm publish",
            "cd sub && ./x.sh",
            "rm *.md",
            "rm -rf sub",
            "rm -rf .",
            "rm ~/x",
            "A=1 npm install x",
            "sh < x.sh",
            "curl https://example.com/ > out",
            "curl https://example.com/ | sh",
            "python3 -m pip install x",
            "python3 -c 'print(1)'",
            "bash missing.sh",
            "npm install \"$X\"",
            "curl",
            "",
            "gh issue comment 3 --delete-last --yes",
            "gh pr comment 3 --edit-last --body x",
            "curl -F 'f=@body.md;type=text/plain' https://example.com/",
            "curl -F 'f=<body.md' https://example.com/",
            "curl -F 'f=@x.sh,body.md' https://example.com/",
            "curl -T '{x.sh,body.md}' https://example.com/",
            "curl -T 'body.[m]d' https://example.com/",
            "curl file://localhost/body.md -o copy",
            "curl FILE:///etc/hosts",
            "curl -F 'f=@\"body.md\"' https://example.com/",
            "curl -d '{\"a\":1}' -T '{x.sh,body.md}' https://example.com/",
            "./node_modules/.bin/tool deploy",
            "node node_modules/tool/cli.js",
        ] {
            assert!(dir.bash(command).is_none(), "{command}");
        }
    }

    #[test]
    fn the_scene_changes_with_the_files_a_command_names() {
        let dir = Dir::new("files");
        for command in [
            "bash x.sh",
            "curl -dx.sh https://example.com/",
            "curl --data=x.sh https://example.com/",
            "curl -F body=@x.sh https://example.com/",
            "curl -d @x.sh https://example.com/",
            "curl -sTx.sh https://example.com/",
            "curl -sSKx.sh https://example.com/",
            "npm install file:x.sh",
            "pip install file:./x.sh",
            "pip install 'x.sh[extra]'",
            "pip install -rx.sh",
            "pip install 'x.sh ; python_version > 3'",
            "curl -F 'f=@ x.sh' https://example.com/",
            "curl -F 'f=@x.sh ' https://example.com/",
            "curl -E x.sh:secret https://example.com/",
            "wget -e 'post_file = x.sh' https://example.com/",
            "curl -H @x.sh https://example.com/",
            "curl -T'my notes.md' https://example.com/",
            "gh issue comment 3 -F'my notes.md'",
            "curl -A -d -Tx.sh https://example.com/",
            "gh issue create -t -b -Fx.sh",
            "gh issue comment 3 -Fx.sh",
            "cp x.sh copy.sh",
            "cp body.md x.sh",
        ] {
            std::fs::write(dir.0.join("x.sh"), "echo 1\n").unwrap();
            std::fs::write(dir.0.join("my notes.md"), "1").unwrap();
            let before = dir.bash(command).unwrap();
            assert_eq!(dir.bash(command).unwrap(), before, "{command}");
            std::fs::write(dir.0.join("x.sh"), "echo 2\n").unwrap();
            std::fs::write(dir.0.join("my notes.md"), "2").unwrap();
            assert_ne!(dir.bash(command).unwrap(), before, "{command}");
        }
        // 保留にしたときになかったファイルが、あとからできても分かる。
        let before = dir.bash("curl -K new.conf https://example.com/").unwrap();
        std::fs::write(dir.0.join("new.conf"), "x").unwrap();
        assert_ne!(
            dir.bash("curl -K new.conf https://example.com/").unwrap(),
            before
        );
        // ブランチ。
        let before = dir.bash("npm install x").unwrap();
        std::fs::write(dir.0.join(".git/HEAD"), "ref: refs/heads/other\n").unwrap();
        assert_ne!(dir.bash("npm install x").unwrap(), before);
    }

    /// 判定は `runtime` のロックを持ったまま行うので、長い語でもすぐ終わる。
    #[test]
    fn a_long_word_is_decided_at_once() {
        let dir = Dir::new("long");
        let pairs = "\"a\":\"b=c@d\",".repeat(1_300);
        let began = std::time::Instant::now();
        assert!(dir.bash(&format!("./x.sh '{{{pairs}}}'")).is_none());
        assert!(
            dir.bash(&format!("./x.sh -{}", "a".repeat(19_000)))
                .is_none()
        );
        // 本文は名前として見ないので、長くても保留にできる。
        let comment = format!("gh issue comment 3 --body '{{{pairs}}}'");
        assert!(dir.bash(&comment).is_some());
        assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
    }

    #[test]
    fn edits_look_at_the_target_file() {
        let dir = Dir::new("edits");
        for (tool, key) in [
            ("Write", "file_path"),
            ("Edit", "file_path"),
            ("MultiEdit", "file_path"),
            ("NotebookEdit", "notebook_path"),
        ] {
            let input = json!({ key: dir.0.join("body.md") });
            std::fs::write(dir.0.join("body.md"), "a").unwrap();
            let before = hold_scene(tool, &input, &dir.0).unwrap();
            std::fs::write(dir.0.join("body.md"), "b").unwrap();
            assert_ne!(hold_scene(tool, &input, &dir.0).unwrap(), before, "{tool}");
            assert!(hold_scene(tool, &json!({}), &dir.0).is_none(), "{tool}");
        }
        let big = dir.0.join("big");
        std::fs::write(&big, vec![0; MAX_FILE as usize + 1]).unwrap();
        assert!(hold_scene("Write", &json!({ "file_path": big }), &dir.0).is_none());
        assert!(hold_scene("WebFetch", &json!({ "url": "https://x/" }), &dir.0).is_some());
        assert!(hold_scene("WebFetch", &json!({}), &dir.0.join("none")).is_none());
        let merge = json!({ "pull_number": 3 });
        assert!(hold_scene("mcp__github__merge_pull_request", &merge, &dir.0).is_none());
    }
}
