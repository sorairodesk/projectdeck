//! git と gh のほかのコマンドの判定。知っているコマンドの、知っている旗だけを許す。

use std::path::Path;

use super::args::{Args, Changed, Flags, Places, SHARED, SPLIT, placed, split};
use super::shell::Word;
use super::{Verdict, git};

/// 引用符の外の `*` などを渡せるコマンド（[`READERS`] のほか）。場所として展開して確かめる。
/// 2つめの語が書き込み先になる `uniq` は入れない。
const TAKES_GLOBS: [&str; 9] = [
    "git", "grep", "egrep", "fgrep", "rg", "jq", "sed", "timeout", "time",
];

/// 1つのコマンド（環境変数・リダイレクトを除いたもの）の扱い。
pub(super) fn judge(places: &Places, words: &[Word]) -> Verdict {
    let verdict = judge_known(places, words);
    let takes_globs = words.first().is_none_or(|first| {
        let name = first.text.as_str();
        TAKES_GLOBS.contains(&name) || READERS.iter().any(|(reader, _)| *reader == name)
    });
    if takes_globs || !words.iter().any(|word| word.glob) {
        verdict
    } else {
        verdict.and(Verdict::rephrase(
            "引用符の外の `*`・`?`・`[ ]` は、ファイルの名前に変わりうる。引用符で囲むか、名前を1つずつ書く",
        ))
    }
}

/// このコマンドのあとで、作業フォルダがどう変わっているか（[`Changed`]）。
pub(super) fn effect(places: &Places, words: &[Word]) -> Changed {
    let Some((first, rest)) = words.split_first() else {
        return Changed::No;
    };
    // 作業フォルダのコードを動かすものは、何をどこに置くか分からない。
    if places.autonomy.lists(words) {
        return Changed::Moved;
    }
    match first.text.as_str() {
        "cargo" if rest.first().is_some_and(|sub| sub.text == "fmt") => Changed::Files,
        "cargo" | "just" | "npm" | "pnpm" | "yarn" | "pytest" | "python3" | "python" | "node"
        | "swift" => Changed::Moved,
        "ruff" | "rustfmt" => Changed::Files,
        // 待っている間に、並んで動く子のエージェントが変えうる。
        "sleep" | "gh" => Changed::Moved,
        "timeout" => effect(places, rest.get(1..).unwrap_or_default()),
        "time" => effect(places, rest),
        "touch" | "tee" | "rm" | "mkdir" | "rmdir" | "chmod" => writes(places, rest, 0),
        // 最後の語は先。
        "cp" | "mv" => writes(places, rest, rest.len().saturating_sub(1)),
        "git" => git_effect(places, rest),
        _ => Changed::No,
    }
}

/// git の命令のあとの変わり方。変えないと分かっているものだけを並べ、ほかは何でも変えるとみなす。
fn git_effect(places: &Places, words: &[Word]) -> Changed {
    let words = git::without_pager(words);
    let list: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    match list.as_slice() {
        [
            "status" | "diff" | "log" | "show" | "rev-list" | "shortlog" | "whatchanged" | "blame"
            | "annotate" | "rev-parse" | "ls-files" | "ls-tree" | "cat-file" | "merge-base"
            | "describe" | "name-rev" | "for-each-ref" | "check-ignore" | "show-ref"
            | "count-objects" | "cherry" | "grep" | "branch" | "tag" | "remote" | "worktree"
            | "reflog" | "config" | "version" | "symbolic-ref" | "add",
            ..,
        ]
        | ["stash", "list" | "show", ..]
        | []
        | ["--version"] => Changed::No,
        ["rm" | "mv", ..] => writes(places, &words[1..], words.len()),
        // `fetch` から `commit` は、通信か、利用者のフックを待つ。`reset` と `restore` は索引を戻すので、
        // 手元で外してあったファイルが、また追跡される。
        [
            "fetch" | "push" | "ls-remote" | "commit" | "reset" | "restore",
            ..,
        ] => Changed::Moved,
        _ => Changed::Any,
    }
}

/// 標準入力の台本を動かすものか（`bash`・`bash -s`・`python3 -`・`timeout 5 bash`）。台本のファイルの
/// 名前がどこにもないもの。
pub(super) fn runs_stdin(words: &[Word]) -> bool {
    const SHELLS: [&str; 12] = [
        "bash", "sh", "zsh", "dash", "fish", "python", "python3", "node", "deno", "bun", "ruby",
        "perl",
    ];
    let shell = words
        .iter()
        .position(|word| SHELLS.contains(&word.text.rsplit('/').next().unwrap_or_default()));
    shell.is_some_and(|at| {
        words[at + 1..]
            .iter()
            .all(|word| word.text.starts_with('-'))
    })
}

/// 道具が上へ探す手順のファイル `files` が、作業フォルダの外のものにならないか。
fn steps_inside(places: &Places, files: &[&str]) -> bool {
    !places.tree.has_outside_above(files)
        || (places.changed == Changed::No && places.tree.has_above(&places.cwd, files))
}

/// `words` に書く・消すときの変わり方。先頭の `moved` 個は、フォルダなら中身ごと移る。
fn writes(places: &Places, words: &[Word], moved: usize) -> Changed {
    let heavy = words.iter().enumerate().any(|(at, word)| {
        places.changes_ignores(word)
            || (at < moved && !word.text.starts_with('-') && places.hits_dir(word))
    });
    // フォルダに入れると、元の名前になる。
    let placed_heavy = words.split_last().is_some_and(|(target, sources)| {
        moved > 0
            && sources
                .iter()
                .filter_map(|source| placed(&target.text, &source.text))
                .any(|word| places.changes_ignores(&word))
    });
    if heavy || placed_heavy {
        Changed::Moved
    } else {
        Changed::Files
    }
}

fn judge_known(places: &Places, words: &[Word]) -> Verdict {
    let Some((first, rest)) = words.split_first() else {
        return Verdict::rephrase("コマンドがない");
    };
    if first.text == "[" {
        return Verdict::rephrase("`[ … ]` でなく `test -f <ファイル>` の形で書く");
    }
    if first.glob || first.quoted {
        return Verdict::rephrase("コマンドの名前は引用符や `*` を使わずに書く");
    }
    // 台本の道のりは作業フォルダからのものなので、`cd` した先では当てない。
    if places.cwd.as_os_str().is_empty() && !places.fed && places.autonomy.lists(words) {
        return Verdict::Write;
    }
    let name = first.text.as_str();
    if is_version(words) {
        return Verdict::Read;
    }
    match name {
        "git" => git::git(places, rest),
        "gh" => git::gh(places, rest),
        "cargo" => cargo(places, rest),
        "just" => just(places, rest),
        "npm" | "pnpm" | "yarn" => package_script(places, name, rest),
        "pytest" => pytest(places, rest),
        "python3" | "python" => python(places, rest),
        "ruff" => ruff(places, rest),
        "rustfmt" => rustfmt(places, rest),
        "rustup" => match rest {
            [show, ..] if show.text == "show" => Verdict::Read,
            [kind, list, installed]
                if ["target", "component"].contains(&kind.text.as_str())
                    && list.text == "list"
                    && installed.text == "--installed" =>
            {
                Verdict::Read
            }
            _ => Verdict::ask("Rust の道具を入れるか変える"),
        },
        "timeout" => match rest {
            [limit, inner @ ..] if is_duration(&limit.text) => judge(places, inner),
            _ => Verdict::rephrase("`timeout` は `timeout 600 <コマンド>` の形で書く"),
        },
        "time" if rest.first().is_some_and(|word| word.text.starts_with('-')) => {
            Verdict::rephrase("`time` は旗を付けずに書く")
        }
        "time" => judge(places, rest),
        "command" => match rest {
            [flag, _] if flag.text == "-v" => Verdict::Read,
            _ => Verdict::rephrase("`command` は `command -v <名前>` の形だけ使える"),
        },
        "set" => {
            let list: Vec<&str> = rest.iter().map(|word| word.text.as_str()).collect();
            // 引数のない `set` は、環境変数の値を全部出す。
            match list.as_slice() {
                ["-e" | "-u" | "-eu" | "-x"] | ["-o" | "-eo" | "-euo", "pipefail"] => Verdict::Read,
                _ => Verdict::rephrase("`set` は `set -euo pipefail` の形だけ使える"),
            }
        }
        ":" if rest.is_empty() => Verdict::Read,
        "true" | "false" | "pwd" | "echo" | "printf" | "test" | "basename" | "dirname"
        | "which" | "uname" | "nproc" | "id" | "whoami" | "exit" => small(places, name, rest),
        "type" => Verdict::rephrase("`command -v <名前>` を使う"),
        "wait" | "jobs" => Verdict::rephrase("後ろで動かすものはないので、要らない"),
        "pushd" | "popd" | "trap" | "read" | "unset" | "clear" | "expr" | "bc" | "let" | "free"
        | "lsof" | "local" | "uptime" | "mktemp" | "pgrep" | "yes" | "shuf" | "join" => {
            Verdict::rephrase(format!("`{name}` は使わない（要らないか、読めない）"))
        }
        "strings" | "rev" | "less" | "more" | "od" | "xxd" | "hexdump" | "base64" | "paste"
        | "column" => {
            Verdict::rephrase("ファイルを見るのは `cat`・`head`・`sed -n '10,20p'`・`file` を使う")
        }
        "ps" | "env" | "printenv" | "top" | "history" => Verdict::rephrase(format!(
            "`{name}` は、トークンなどが出ることがあるので使わない"
        )),
        "sleep" => match rest {
            [limit] if is_duration(&limit.text) => Verdict::Read,
            _ => Verdict::rephrase("`sleep` は秒数だけを書く"),
        },
        "date" => {
            let known = |word: &Word| {
                word.text.starts_with('+')
                    || ["-u", "-Iseconds", "-I"].contains(&word.text.as_str())
            };
            if rest.iter().all(known) {
                Verdict::Read
            } else {
                Verdict::rephrase("`date` は `date '+%F'` の形で、今の時刻だけを出す")
            }
        }
        "hostname" | "tty" if rest.is_empty() => Verdict::Read,
        "seq" => {
            let number = |word: &Word| {
                let text = word.text.as_str();
                text.len() <= 6 && !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
            };
            if (1..=3).contains(&rest.len()) && rest.iter().all(number) {
                Verdict::Read
            } else {
                Verdict::rephrase("`seq` は数だけを書く")
            }
        }
        "swift" => swift(places, rest),
        "find" => find(places, rest),
        "grep" | "egrep" | "fgrep" => grep(places, rest),
        "rg" => ripgrep(places, rest),
        "sed" => sed(places, rest),
        "jq" => jq(places, rest),
        "tr" => match split(rest, &flags("dsc")) {
            Ok(_) => Verdict::Read,
            Err(flag) => unknown_flag(name, &flag),
        },
        "uniq" => match split(rest, &flags("cdui")) {
            // 道具によっては、場所のあとの旗を、2つめの場所（書き込み先）とみなす。
            Ok(_)
                if rest
                    .iter()
                    .skip_while(|word| word.text.starts_with('-'))
                    .any(|word| word.text.starts_with('-')) =>
            {
                Verdict::rephrase("`uniq` の旗は、ファイルより前に書く")
            }
            // 2つめのファイルは書き込み先。
            Ok(args) if args.rest.len() <= 1 => read_all(places, &args),
            Ok(_) => Verdict::rephrase("`uniq` の書き込み先は `>` で書く"),
            Err(flag) => unknown_flag(name, &flag),
        },
        "mkdir" | "touch" | "rmdir" | "tee" | "rm" => write_paths(places, name, rest),
        "cp" | "mv" => copy(places, name, rest),
        "chmod" => chmod(places, rest),
        "awk" | "gawk" | "mawk" | "perl" | "ruby" | "xargs" => Verdict::rephrase(format!(
            "`{name}` の中身は Deck が確かめられない。`git grep`・`cut`・`sort`・`jq`・`sed -n` を使うか、\
             ファイルを直すなら Edit を使う"
        )),
        "bash" | "sh" | "zsh" | "node" | "deno" | "bun" => interpreter(places, name, rest),
        "for" | "while" | "until" | "if" | "case" | "do" | "done" | "then" | "fi" | "else"
        | "function" | "export" | "eval" | "source" | "." | "alias" | "[[" => Verdict::rephrase(
            format!("`{name}` を使う文は読めない。コマンドを1つずつ、値をそのまま書いて実行する"),
        ),
        // `-Po x` のようにまとめると、`o`（書き込み先）も旗として読む。
        "tree"
            if rest.iter().any(|word| {
                word.text.starts_with('-')
                    && word.text.len() > 2
                    && word.text.contains(['L', 'P', 'I'])
            }) =>
        {
            Verdict::rephrase("`tree` の `-L`・`-P`・`-I` は、`-L 2` のように離して書く")
        }
        _ => match READERS.iter().find(|(reader, _)| *reader == name) {
            Some((_, flags)) => match split(rest, flags) {
                // フォルダどうしの比べは、中のファイル（隠しファイルも）の中身を出す。
                Ok(args)
                    if ["diff", "cmp", "comm"].contains(&name)
                        && args.rest.iter().any(|word| places.hits_dir(word)) =>
                {
                    Verdict::rephrase(format!("`{name}` は、フォルダでなくファイルを1つずつ書く"))
                }
                // 道具によっては、場所のあとの旗とその値を、場所として読む。
                Ok(args)
                    if args
                        .values
                        .iter()
                        .any(|(_, value)| value.len() > 1 && value.contains('/')) =>
                {
                    Verdict::rephrase(format!("`{name}` の旗の値に、場所のような文字は書けない"))
                }
                Ok(args) if ["cut", "sort"].contains(&name) && !field_flags_ok(&args) => {
                    Verdict::rephrase(format!(
                        "`{name}` の区切りは1文字、列は `2`・`1,3`・`2,2n` のような形で書く"
                    ))
                }
                Ok(args) if ["head", "tail"].contains(&name) && !args.numeric(&["c"]) => {
                    Verdict::rephrase(format!("`{name}` の数の旗には、数だけを書く"))
                }
                Ok(args) if !args.numeric(&["n", "w", "lines", "bytes", "U", "max-depth", "L"]) => {
                    Verdict::rephrase(format!("`{name}` の数の旗には、数だけを書く"))
                }
                // 名前や大きさだけを出す。
                Ok(args) if ["ls", "stat", "du", "tree"].contains(&name) => args
                    .rest
                    .iter()
                    .map(|word| places.list(word))
                    .fold(Verdict::Read, Verdict::and),
                Ok(args) => read_all(places, &args),
                Err(flag) => unknown_flag(name, &flag),
            },
            // 手元に入れた道具を直に動かす形。旗で任意のことができるので、手順の名前で動かさせる。
            None if name == "uv" => Verdict::rephrase("`python3 -m pytest` のように、直に書く"),
            None if NODE_TOOLS.contains(&name)
                || (name == "npx"
                    && rest
                        .first()
                        .is_some_and(|tool| NODE_TOOLS.contains(&tool.text.as_str())))
                || name
                    .strip_prefix("./")
                    .unwrap_or(name)
                    .strip_prefix("node_modules/.bin/")
                    .is_some_and(|tool| NODE_TOOLS.contains(&tool)) =>
            {
                Verdict::rephrase(
                    "package.json の手順の名前で `npm run test`・`npm run lint`・`npm run typecheck` のように\
                     動かす。手順がなければ飛ばして、最後の返答に書く",
                )
            }
            None if name.contains('/') => Verdict::ask("台本かプログラムのファイルを実行する"),
            None => Verdict::ask("Deck が知らないコマンド"),
        },
    }
}

/// `cut` と `sort` の旗の値が、区切りの1文字か、列の指定か。道具によっては、場所のあとの旗とその値を、
/// 読むファイルとみなす。
fn field_flags_ok(args: &Args) -> bool {
    args.values.iter().all(|(name, value)| match name.as_str() {
        "d" | "t" | "delimiter" | "field-separator" => value.chars().count() == 1,
        _ => {
            value.starts_with(|c: char| c.is_ascii_digit() || c == '-')
                && value
                    .chars()
                    .all(|c| c.is_ascii_digit() || "-,.nrbdfghMV".contains(c))
        }
    })
}

/// 道具の版を聞くだけの形か（`cargo --version`・`node -v`）。
pub(super) fn is_version(words: &[Word]) -> bool {
    matches!(words, [name, only]
        if (["--version", "-V"].contains(&only.text.as_str())
            || (only.text == "-v" && ["node", "npm", "pnpm", "yarn"].contains(&name.text.as_str())))
            && VERSIONED.contains(&name.text.as_str()))
}

/// 小さいコマンド。シェルの組み込みには、引用符の中の文字まで式や変数の名前として読み、その中の `$( )` を
/// 実行するものがある（bash の `test -v`・`printf -v`、zsh の `test 'a[$(x)]' -eq 1`・`printf '%d'`）。
/// 受ける形を1つずつ決め、置き換えに見える文字は、引用符の中でも受けない。
fn small(places: &Places, name: &str, words: &[Word]) -> Verdict {
    if words.iter().any(|word| word.glob) {
        return Verdict::rephrase(format!("`{name}` の `*` などは引用符で囲む"));
    }
    let list: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    if name != "echo" && list.iter().any(|text| text.contains(['$', '`'])) {
        return Verdict::rephrase(format!("`{name}` に `$` や `` ` `` は渡せない"));
    }
    let plain = |text: &&str| !text.starts_with('-');
    let ok = match name {
        // 書いた文字を出すだけ。
        "echo" => true,
        "true" | "false" | "nproc" | "whoami" => list.is_empty(),
        "pwd" => matches!(list.as_slice(), [] | ["-P"] | ["-L"]),
        "uname" => matches!(list.as_slice(), [] | ["-a" | "-s" | "-r" | "-m"]),
        "id" => matches!(list.as_slice(), [] | ["-u" | "-g" | "-un" | "-gn"]),
        "exit" => match list.as_slice() {
            [] => true,
            [code] => code.len() <= 3 && code.chars().all(|c| c.is_ascii_digit()),
            _ => false,
        },
        "which" | "basename" | "dirname" => !list.is_empty() && list.iter().all(plain),
        "printf" => list
            .split_first()
            .is_some_and(|(format, _)| plain(format) && prints_text_only(format)),
        _ => return test(places, words, &list),
    };
    if ok {
        Verdict::Read
    } else {
        Verdict::rephrase(format!(
            "`{name}` のこの形は Deck が知らない。旗を減らして書き直す"
        ))
    }
}

/// `printf` の書式が、文字を出すもの（`%s`・`%b`・`%%`）だけか。数の書式は、zsh では値を式として読む。
fn prints_text_only(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c == '%' && !matches!(chars.next(), Some('s' | 'b' | '%')) {
            return false;
        }
    }
    true
}

/// `test` の、1つだけの比べ方。
fn test(places: &Places, words: &[Word], list: &[&str]) -> Verdict {
    let number = |text: &str| {
        let digits = text.strip_prefix('-').unwrap_or(text);
        !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
    };
    match list {
        ["-e" | "-f" | "-d" | "-s" | "-r" | "-w" | "-x" | "-L", _] => places.list(&words[1]),
        ["-n" | "-z", _] | [_, "=" | "!=", _] => Verdict::Read,
        [a, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge", b] if number(a) && number(b) => {
            Verdict::Read
        }
        _ => {
            Verdict::rephrase("`test` は `test -f <ファイル>` か `test a = b` の形で、1つずつ書く")
        }
    }
}

/// package.json の手順からよく動かす、確かめの道具。
const NODE_TOOLS: [&str; 10] = [
    "tsc",
    "vue-tsc",
    "eslint",
    "prettier",
    "vitest",
    "jest",
    "biome",
    "stylelint",
    "svelte-check",
    "playwright",
];

/// `--version` を聞いてよい道具。
const VERSIONED: [&str; 15] = [
    "swift", "cargo", "rustc", "rustfmt", "node", "npm", "pnpm", "yarn", "python3", "python",
    "git", "gh", "jq", "rg", "just",
];

const fn flags(short: &'static str) -> Flags {
    Flags {
        short,
        short_value: "",
        short_inline: "",
        short_path: "",
        drops_equals: false,
        text: false,
        number: false,
        long: &[],
        long_inline: &[],
        long_value: &[],
        long_path: &[],
    }
}

/// 残りの語をすべて「読むファイル」とみなせるコマンド。
pub(super) const READERS: [(&str, Flags); 26] = [
    ("cat", flags("nAbEsTvet")),
    ("tac", flags("")),
    (
        "nl",
        Flags {
            short_inline: "b",
            ..flags("")
        },
    ),
    ("head", TAIL),
    ("tail", TAIL),
    ("wc", flags("lwcmL")),
    (
        "ls",
        Flags {
            long: &["all", "almost-all", "recursive", "human-readable"],
            long_inline: &["color", "sort", "time"],
            ..flags("alRh1tSrdFAGi")
        },
    ),
    (
        "tree",
        Flags {
            short_value: "LIP",
            long: &["dirsfirst", "noreport"],
            ..flags("adif")
        },
    ),
    (
        "stat",
        Flags {
            // `-f` は、GNU では値のない旗、macOS では書式。
            short_value: "c",
            long_value: &["format"],
            ..flags("L")
        },
    ),
    (
        "file",
        Flags {
            long: &["brief", "mime-type"],
            ..flags("bi")
        },
    ),
    (
        "du",
        Flags {
            short_value: "d",
            long: &["summarize", "human-readable"],
            long_value: &["max-depth"],
            ..flags("shackm")
        },
    ),
    ("df", flags("hT")),
    ("realpath", flags("ems")),
    ("readlink", flags("fem")),
    (
        "diff",
        Flags {
            short_value: "U",
            // `-r` は、フォルダの中の `.env` も読むので受けない。
            long: &["brief", "ignore-all-space", "unified"],
            long_inline: &["unified", "color"],
            ..flags("uqwbBiy")
        },
    ),
    ("cmp", flags("s")),
    (
        "cut",
        Flags {
            short_value: "dfcb",
            long_value: &["delimiter", "fields"],
            ..flags("s")
        },
    ),
    (
        "sort",
        Flags {
            short_value: "kt",
            long: &["unique", "numeric-sort", "reverse", "human-numeric-sort"],
            long_value: &["key", "field-separator"],
            ..flags("nrufhVbsz")
        },
    ),
    ("comm", flags("123")),
    ("sha256sum", flags("")),
    ("sha512sum", flags("")),
    ("cksum", flags("")),
    (
        "shasum",
        Flags {
            short_value: "a",
            ..flags("")
        },
    ),
    (
        "fold",
        Flags {
            short_value: "w",
            ..flags("s")
        },
    ),
    ("sha1sum", flags("")),
    ("md5sum", flags("")),
];

const TAIL: Flags = Flags {
    short_value: "nc",
    number: true,
    long: &["quiet"],
    long_value: &["lines", "bytes"],
    ..flags("qv")
};

fn unknown_flag(name: &str, flag: &str) -> Verdict {
    Verdict::rephrase(format!(
        "`{name}` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
    ))
}

/// 旗で渡したファイルと、残りの語をすべて読む。
fn read_all(places: &Places, args: &Args) -> Verdict {
    args.files
        .iter()
        .chain(args.rest.iter().copied())
        .map(|word| places.read(word))
        .fold(Verdict::Read, Verdict::and)
}

/// `5`・`0.5`・`10m` のような長さ。
fn is_duration(text: &str) -> bool {
    let number = text.strip_suffix(['s', 'm']).unwrap_or(text);
    !number.is_empty()
        && number.len() <= 5
        && number.chars().all(|c| c.is_ascii_digit() || c == '.')
}

fn find(places: &Places, words: &[Word]) -> Verdict {
    const ALONE: [&str; 9] = [
        "-print", "-print0", "-empty", "-prune", "-not", "-o", "-a", "-depth", "-ls",
    ];
    const VALUE: [&str; 14] = [
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-size",
        "-mtime",
        "-mmin",
        "-regex",
        "-iregex",
        "-perm",
        "-user",
    ];
    let split = words
        .iter()
        .position(|word| word.text.starts_with('-'))
        .unwrap_or(words.len());
    let (paths, tests) = words.split_at(split);
    let mut verdict = paths
        .iter()
        .map(|word| places.read(word))
        .fold(Verdict::Read, Verdict::and);
    let mut tests = tests.iter();
    while let Some(word) = tests.next() {
        let text = word.text.as_str();
        let known = !word.glob
            && (ALONE.contains(&text)
                || (VALUE.contains(&text) && tests.next().is_some_and(|value| !value.glob)));
        if !known {
            verdict = verdict.and(Verdict::rephrase(format!(
                "`find` の `{text}` は使えない（探すだけにし、`-name '*.rs'` のように引用符で囲む）"
            )));
        }
    }
    verdict
}

fn grep(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "eABCm",
        long: &[
            "ignore-case",
            "line-number",
            "count",
            "invert-match",
            "word-regexp",
            "fixed-strings",
            "extended-regexp",
            "files-with-matches",
            "only-matching",
            "no-filename",
            "with-filename",
            "quiet",
        ],
        long_inline: &["color"],
        long_value: &[
            "regexp",
            "context",
            "after-context",
            "before-context",
            "max-count",
        ],
        ..flags("nilvcwxEFPHhoqsa")
    };
    // `-r` は、作業フォルダの中の秘密のファイルと、リンクの先まで読む。
    let recursive = words
        .iter()
        .take_while(|word| word.text != "--")
        .any(|word| {
            let text = word.text.as_str();
            text.starts_with("--recursive")
                || text.starts_with("--dereference")
                || (text.starts_with('-') && !text.starts_with("--") && text.contains(['r', 'R']))
        });
    if recursive {
        return Verdict::rephrase(
            "`grep -r` は秘密のファイルも読む。追跡しているファイルだけを探す `git grep -n <語>` を使う",
        );
    }
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        // ugrep の `-3` は前後の行でなく、フォルダをたどる深さで、標準入力を読まずにフォルダを探す。
        Err(flag) if flag[1..].starts_with(|c: char| c.is_ascii_digit()) => {
            return Verdict::rephrase("前後の行の数は `-3` でなく `-C 3` と書く");
        }
        Err(flag) => return unknown_flag("grep", &flag),
    };
    // Claude Code の中の `grep` は別のもの（ugrep、`--hidden`）に替わっていて、フォルダを渡すか、読むものを
    // 渡さないと、`-r` がなくても隠しファイルまで読む。
    if !args.numeric(&CONTEXT) {
        return Verdict::rephrase(NUMBERS);
    }
    let given = args.has(&["e", "regexp"]);
    let files = args.rest.get(usize::from(!given)..).unwrap_or_default();
    if (files.is_empty() && !places.piped) || files.iter().any(|word| places.hits_dir(word)) {
        return Verdict::rephrase(
            "`grep` には読むファイルを書く。フォルダの中を探すのは `git grep -n <語>` を使う",
        );
    }
    read_after_pattern(places, &args, given)
}

/// 前後の行の数などの、数を取る旗。
pub(super) const CONTEXT: [&str; 11] = [
    "A",
    "B",
    "C",
    "m",
    "M",
    "context",
    "after-context",
    "before-context",
    "max-count",
    "max-depth",
    "max-columns",
];
pub(super) const NUMBERS: &str = "前後の行や件数の旗には、数だけを書く";
const PATTERN: &str = "探す語や式は、引用符で囲む（`*` や `[ ]` が、ファイルの名前に変わりうる）";

/// 最初の語が探す語で、残りが読むファイル。
fn read_after_pattern(places: &Places, args: &Args, given: bool) -> Verdict {
    if !given && args.rest.first().is_some_and(|word| word.glob) {
        return Verdict::rephrase(PATTERN);
    }
    args.files
        .iter()
        .chain(args.rest.iter().copied().skip(usize::from(!given)))
        .map(|word| places.read(word))
        .fold(Verdict::Read, Verdict::and)
}

/// `rg` は、書いたファイルか、パイプの中身を探すだけ。フォルダの中を探させると、git が無視している
/// ファイルまで読む形が多い（`.ignore`・中の別の git・名前で渡したフォルダ・`-g`・打ち消し合う旗）ので、
/// `git grep` に言い直させる。
fn ripgrep(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "eABCmjM",
        number: false,
        long: &[
            "ignore-case",
            "smart-case",
            "line-number",
            "no-line-number",
            "count",
            "count-matches",
            "files-with-matches",
            "files-without-match",
            "fixed-strings",
            "word-regexp",
            "multiline",
            "no-heading",
            "heading",
            "only-matching",
            "invert-match",
            "json",
            "stats",
            "trim",
            "column",
        ],
        long_inline: &["color", "colors"],
        long_value: &[
            "regexp",
            "context",
            "after-context",
            "before-context",
            "max-count",
            "max-columns",
            "sort",
            "replace",
        ],
        ..flags("nilvcwxFPoNHSUsq")
    };
    const HOW: &str = "`rg` は、git が無視しているファイルも読むことがある。フォルダの中を探すのは \
        `git grep -n <語> -- <フォルダか '*.rs'>`、ファイルの一覧は `git ls-files` を使う";
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag)
            if ["-g", "-t", "-T", "--glob", "--type", "--files"]
                .iter()
                .any(|known| flag.starts_with(known)) =>
        {
            return Verdict::rephrase(HOW);
        }
        Err(flag) => return unknown_flag("rg", &flag),
    };
    if !args.numeric(&CONTEXT) {
        return Verdict::rephrase(NUMBERS);
    }
    let given = args.has(&["e", "regexp"]);
    let files = args.rest.get(usize::from(!given)..).unwrap_or_default();
    if (files.is_empty() && !places.piped) || files.iter().any(|word| places.hits_dir(word)) {
        return Verdict::rephrase(HOW);
    }
    read_after_pattern(places, &args, given)
}

/// git に渡す場所の形。`'*.rs'` のように、最後が拡張子で絞られているか、`*` などがないものだけ。
pub(super) fn glob_filter_ok(value: &str) -> bool {
    let last = value.rsplit('/').next().unwrap_or_default();
    let named = match last.strip_prefix("*.") {
        Some(end) => !end.is_empty() && end.chars().all(|c| c.is_ascii_alphanumeric()),
        None => !value.contains(['*', '?', '[', '{']),
    };
    named && !super::args::is_secret(value) && !value.split('/').any(|part| part.starts_with('.'))
}

fn sed(places: &Places, words: &[Word]) -> Verdict {
    const HOW: &str =
        "`sed` は行を見る `sed -n '10,20p' <ファイル>` だけ使える。ファイルを直すなら Edit を使う";
    let Ok(args) = split(words, &flags("nE")) else {
        return Verdict::rephrase(HOW);
    };
    let Some((script, _)) = args.rest.split_first() else {
        return Verdict::rephrase(HOW);
    };
    let plain = args.has(&["n"])
        && script.text.ends_with('p')
        && script
            .text
            .chars()
            .all(|c| c.is_ascii_digit() || "$,;p ".contains(c));
    if plain {
        read_after_pattern(places, &args, false)
    } else {
        Verdict::rephrase(HOW)
    }
}

/// jq の式が、環境変数（トークン）やほかのファイルを読まないか。
pub(super) fn jq_program_ok(program: &str) -> bool {
    const REFUSED: [&str; 5] = ["env", "import", "include", "input_filename", "modulemeta"];
    let lower = program.to_ascii_lowercase();
    // `$ENV`・`$__prog_args` も、区切ると `env`・`__prog_args` になる。
    !lower.contains("$__")
        && !lower
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| REFUSED.contains(&word))
}

fn jq(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        long: &[
            "raw-output",
            "compact-output",
            "slurp",
            "null-input",
            "exit-status",
            "sort-keys",
            "tab",
        ],
        ..flags("rcSsnej")
    };
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("jq", &flag),
    };
    match args.rest.first() {
        Some(program) if program.glob => Verdict::rephrase(PATTERN),
        Some(program) if jq_program_ok(&program.text) => read_after_pattern(places, &args, false),
        _ => Verdict::rephrase("`jq` の式で環境変数やほかのファイルは読めない"),
    }
}

fn write_paths(places: &Places, name: &str, words: &[Word]) -> Verdict {
    let known = match name {
        "mkdir" => Flags {
            long: &["parents", "verbose"],
            ..flags("pv")
        },
        "tee" => flags("a"),
        "rm" => flags("fv"),
        _ => flags(""),
    };
    let args = match split(words, &known) {
        Ok(args) => args,
        Err(_) if name == "rm" => {
            return Verdict::rephrase(
                "フォルダごとの削除はできない。追跡しているものは `git rm -r <フォルダ>`、ほかはファイルを\
                 1つずつ `rm` で消す",
            );
        }
        Err(flag) => return unknown_flag(name, &flag),
    };
    if args.rest.is_empty() && name != "tee" {
        return Verdict::rephrase(format!("`{name}` の場所がない"));
    }
    args.rest
        .iter()
        .map(|word| {
            // 消しても、ハードリンクの先の中身は変わらない。
            if name == "rm" && places.write(word) == Verdict::ask(SHARED) {
                return Verdict::Write;
            }
            // `config` と `HEAD` を守るのは、git のフォルダに見えるファイルを作らせないため。`config` と、
            // 大文字だけでない `Head` は、フォルダなら構わない。
            let path = word.text.trim_end_matches('/');
            let last = path.rsplit('/').next().unwrap_or_default();
            if name == "mkdir" && ["config", "Head"].contains(&last) {
                places.write(&Word {
                    text: format!("{path}/x"),
                    ..(*word).clone()
                })
            } else {
                places.write(word)
            }
        })
        .fold(Verdict::Write, Verdict::and)
}

fn copy(places: &Places, name: &str, words: &[Word]) -> Verdict {
    let known = if name == "cp" {
        flags("rRpavf")
    } else {
        flags("vf")
    };
    let args = match split(words, &known) {
        Ok(args) => args,
        Err(flag) => return unknown_flag(name, &flag),
    };
    let Some((target, sources)) = args.rest.split_last().filter(|(_, s)| !s.is_empty()) else {
        return Verdict::rephrase(format!("`{name}` は元と先を書く"));
    };
    // 先が今あるファイルか、まだない名前なら、その名前になる。ほかは、フォルダに入れるとき（同じ文の
    // `mkdir` で作るものも）にできるファイルの名前でも確かめる（`cp docs/CLAUDE.md .` など）。
    let resolved = places.resolve(&target.text);
    let takes_name = sources.len() == 1
        && places.changed == Changed::No
        && !target.text.ends_with('/')
        && (places.tree.is_missing(&resolved)
            || places
                .tree
                .on_disk(&resolved)
                .is_some_and(|path| path.is_file()));
    if sources.len() == 1
        && !takes_name
        && places
            .tree
            .on_disk(&resolved)
            .is_some_and(|path| path.is_file())
    {
        return Verdict::rephrase(SPLIT);
    }
    // 今あるフォルダに入れるだけなら、フォルダそのものは変わらない。できるファイルの名前だけを見る。
    let into_dir = places.changed == Changed::No
        && !target.glob
        && places
            .tree
            .on_disk(&resolved)
            .is_some_and(|path| path.is_dir());
    let touched = places.touch.get();
    let mut verdict = if into_dir {
        places.read(target).and(Verdict::Write)
    } else {
        Verdict::Write.and(places.write(target))
    };
    // フォルダに入れるだけなら、フォルダそのものは替わらない。触るのは、入れるファイルだけ（下で見る）。
    if into_dir || target.text.ends_with('/') {
        places.touch.set(touched);
    }
    for source in sources {
        if source.glob || source.text.ends_with(['/', '.']) {
            return Verdict::rephrase(
                "写す・移すものは、`*`・`.`・最後の `/` を使わずに1つずつ書く",
            );
        }
        verdict = verdict
            .and(if name == "mv" {
                // 移したあとの名前に続けて書くと、ハードリンクの先が変わる（`write` が断る）。
                places.write(source)
            } else {
                places.read(source)
            })
            .and(places.movable(&source.text))
            .and(places.dir_name_ok(source, target));
        if !takes_name {
            verdict = verdict.and(match placed(&target.text, &source.text) {
                // 先に同じ名前のフォルダがあれば、その中のリンクの先にも書く。
                Some(word) => places
                    .write(&word)
                    .and(places.movable(&word.text))
                    .and(places.dir_name_ok(source, &word)),
                None => Verdict::rephrase("写す・移すファイルの名前を読めない"),
            });
        }
    }
    verdict
}

fn chmod(places: &Places, words: &[Word]) -> Verdict {
    match words {
        [mode, paths @ ..]
            if !paths.is_empty()
                && ["+x", "-x", "u+x", "a+x", "644", "755", "600"]
                    .contains(&mode.text.as_str())
                && paths.iter().all(|path| !path.text.starts_with('-')) =>
        {
            paths
                .iter()
                .map(|word| {
                    // フォルダの権限を外すと、あとの `cd` が失敗して別の場所で動く。
                    if places.hits_dir(word) {
                        return Verdict::rephrase("`chmod` はファイルだけに使う");
                    }
                    places.write(word)
                })
                .fold(Verdict::Write, Verdict::and)
        }
        _ => Verdict::rephrase("`chmod` は `chmod +x <ファイル>` の形だけ使える"),
    }
}

fn cargo(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "pFj",
        long: &[
            "workspace",
            "all",
            "all-targets",
            "lib",
            "bins",
            "tests",
            "examples",
            "benches",
            "doc",
            "all-features",
            "no-default-features",
            "release",
            "locked",
            "offline",
            "frozen",
            "quiet",
            "verbose",
            "no-run",
            "no-fail-fast",
            "no-deps",
            "check",
            "keep-going",
            "document-private-items",
        ],
        long_inline: &["color"],
        long_value: &[
            "package",
            "exclude",
            "bin",
            "test",
            "example",
            "bench",
            "features",
            "jobs",
            "profile",
            "target",
            "depth",
            "edition",
            "invert",
            "format-version",
            "message-format",
        ],
        long_path: &["manifest-path"],
        ..flags("rqvi")
    };
    let Some((sub, rest)) = words.split_first() else {
        return Verdict::rephrase("`cargo` の命令がない");
    };
    let sub = sub.text.as_str();
    if sub.starts_with('-') {
        return Verdict::rephrase("`cargo` の旗は、命令のあとに書く（`cargo test --locked`）");
    }
    if ["run", "r"].contains(&sub) {
        return Verdict::rephrase(
            "`cargo run` は使えない。試験で確かめる（動かす要るものは、Deck の設定の `commands` に書ける）",
        );
    }
    if sub == "clean" {
        return Verdict::rephrase("ビルドの控えは消さなくてよい。`cargo` をそのまま動かす");
    }
    let (own, after) = match rest.iter().position(|word| word.text == "--") {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => (rest, &rest[..0]),
    };
    let own = match (sub, own) {
        ("nextest", [run, own @ ..]) if ["run", "list"].contains(&run.text.as_str()) => own,
        (
            "build" | "b" | "check" | "c" | "test" | "t" | "clippy" | "doc" | "d" | "bench" | "fmt"
            | "tree" | "metadata",
            own,
        ) => own,
        ("install" | "add" | "remove" | "update" | "generate-lockfile" | "fetch" | "vendor", _) => {
            return Verdict::ask("パッケージを入れるか、依存を変える");
        }
        ("publish" | "login" | "logout" | "yank" | "owner", _) => {
            return Verdict::ask("crates.io に書き込む");
        }
        (toolchain, _) if toolchain.starts_with('+') => {
            return Verdict::rephrase("`cargo` は `+nightly` などを付けずに書く");
        }
        _ => return Verdict::ask("Deck が知らない cargo の命令"),
    };
    // 作業フォルダに Cargo.toml か workspace の指定がないと、上のフォルダのものが使われる。
    let inside = !places.tree.has_outside_above(&["Cargo.toml"])
        || (places.changed == Changed::No
            && places.tree.has_above(&places.cwd, &["Cargo.toml"])
            && places
                .tree
                .found_above(Path::new(""), &["Cargo.toml"])
                .is_some_and(|root| root.contains("[workspace") && !root.contains("exclude")));
    if !inside {
        return Verdict::ask(OUTSIDE_STEPS);
    }
    let args = match split(own, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("cargo", &flag),
    };
    // 値は旗に見えないものだけ。
    if args.values.iter().any(|(_, value)| value.starts_with('-')) {
        return Verdict::rephrase("`cargo` の旗の値がない");
    }
    // ファイルで書いた target は、使うリンカーを決められる。
    if args
        .value(&["target"])
        .is_some_and(|target| target.contains(['/', '.']))
    {
        return Verdict::rephrase("`--target` には、`wasm32-unknown-unknown` のような名前を書く");
    }
    // 依存を書き換えた Cargo.toml で動かすと、新しいパッケージを取ってきて、その build.rs が動く。
    // `--offline` だけでは Cargo.lock を書き換え、手元にある別の版を動かす。
    if sub != "fmt" && !args.has(&["locked", "frozen"]) {
        return Verdict::rephrase(format!(
            "`cargo {sub}` には `--locked` を付ける（依存を変えない）。依存を変える必要があるなら、\
             `cargo update` か `cargo add` を実行すると利用者に聞く"
        ));
    }
    let after_ok = match sub {
        "clippy" => lint_flags_ok(after.iter().map(|word| word.text.as_str())),
        "fmt" => after
            .iter()
            .all(|word| ["--check", "-l"].contains(&word.text.as_str())),
        "test" | "t" | "nextest" => {
            const TEST: Flags = Flags {
                long: &[
                    "nocapture",
                    "exact",
                    "ignored",
                    "include-ignored",
                    "list",
                    "show-output",
                ],
                long_value: &["test-threads", "skip"],
                ..flags("q")
            };
            split(after, &TEST).is_ok()
        }
        _ => after.is_empty(),
    };
    if !after_ok {
        return Verdict::rephrase(
            "`cargo` の `--` のあとは、試験の名前と `--nocapture`、clippy の `-D warnings` など決まったものだけ使える",
        );
    }
    args.files
        .iter()
        .map(|word| places.own(word))
        .fold(Verdict::Write, Verdict::and)
}

/// `swift build`・`swift test`。依存を新しく解かせない。
fn swift(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "cj",
        long: &[
            "disable-automatic-resolution",
            "build-tests",
            "parallel",
            "quiet",
            "verbose",
            "skip-build",
        ],
        long_value: &["configuration", "target", "product", "filter", "skip"],
        long_path: &["package-path"],
        ..flags("qv")
    };
    let rest = match words {
        [sub, rest @ ..] if ["build", "test"].contains(&sub.text.as_str()) => rest,
        _ => return Verdict::ask("Swift のビルドと試験のほかの命令"),
    };
    if !steps_inside(places, &["Package.swift"]) {
        return Verdict::ask(OUTSIDE_STEPS);
    }
    match split(rest, &FLAGS) {
        Ok(args) if !args.has(&["disable-automatic-resolution"]) => Verdict::rephrase(
            "`swift` には `--disable-automatic-resolution` を付ける（依存を変えない）",
        ),
        Ok(args) if !args.rest.is_empty() => Verdict::rephrase("`swift` の知らない語がある"),
        Ok(args) => args
            .files
            .iter()
            .map(|word| places.own(word))
            .fold(Verdict::Write, Verdict::and),
        Err(flag) => unknown_flag("swift", &flag),
    }
}

/// rustc の lint の旗だけか（`-D warnings`・`-Aclippy::x`）。`-C linker=…` などは受けない。
pub(super) fn lint_flags_ok<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    let name = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_:-".contains(c))
            && !text.starts_with('-')
    };
    while let Some(word) = words.next() {
        let Some(tail) = ["-D", "-W", "-A", "-F"]
            .iter()
            .find_map(|flag| word.strip_prefix(flag))
        else {
            return false;
        };
        let ok = if tail.is_empty() {
            words.next().is_some_and(name)
        } else {
            name(tail)
        };
        if !ok {
            return false;
        }
    }
    true
}

/// ビルド・試験・整形らしい名前の手順か（`test`・`lint:fix`・`test-unit`）。`build-and-push` のように、
/// 知らない語が混ざるものは受けない（設定の `commands` に書けば動かせる）。
fn is_check_task(name: &str) -> bool {
    const HEADS: [&str; 12] = [
        "e2e",
        "type",
        "test",
        "tests",
        "build",
        "check",
        "lint",
        "fmt",
        "format",
        "typecheck",
        "clippy",
        "ci",
    ];
    const TAILS: [&str; 21] = [
        "dev",
        "development",
        "coverage",
        "prod",
        "ssr",
        "fix",
        "unit",
        "all",
        "integration",
        "types",
        "type",
        "ts",
        "js",
        "css",
        "rust",
        "web",
        "docs",
        "doc",
        "debug",
        "fast",
        "quick",
    ];
    let mut parts = name.split([':', '-', '_']);
    parts.next().is_some_and(|head| HEADS.contains(&head))
        && parts.all(|part| HEADS.contains(&part) || TAILS.contains(&part))
}

const OUTSIDE_STEPS: &str = "手順のファイルが作業フォルダになく、上のフォルダのものが動きうる";

fn just(places: &Places, words: &[Word]) -> Verdict {
    let verdict = match words {
        [] => return Verdict::rephrase("`just` の手順の名前を書く"),
        [list] if ["--list", "-l", "--summary"].contains(&list.text.as_str()) => Verdict::Read,
        [task] if is_check_task(&task.text) => Verdict::Write,
        [task, ..] if is_check_task(&task.text) => {
            return Verdict::rephrase("`just` の手順には引数を付けず、1つずつ動かす");
        }
        _ => return Verdict::ask("ビルド・試験・整形のほかの手順を動かす"),
    };
    let files = ["justfile", "Justfile", "JUSTFILE", ".justfile"];
    if steps_inside(places, &files) {
        verdict
    } else {
        Verdict::ask(OUTSIDE_STEPS)
    }
}

fn package_script(places: &Places, name: &str, words: &[Word]) -> Verdict {
    const OTHER: &str = "ビルド・試験・整形のほかの手順を動かす";
    const HOW: &str = "手順には引数や旗を付けず、`cd <フォルダ> && npm run test` の形で書く（1つの試験だけを\
        動かす手順が要るなら、package.json の手順にある名前で書く）";
    let list: Vec<&str> = words.iter().map(|word| word.text.as_str()).collect();
    let task = match list.as_slice() {
        ["run", "dev" | "start" | "serve" | "preview" | "watch"] | ["start"] => {
            return Verdict::rephrase("動かし続けるサーバーは使えない。ビルドと試験で確かめる");
        }
        ["run", task] | [task @ "test"] => task,
        ["run", task, ..] | [task @ "test", ..] if is_check_task(task) => {
            return Verdict::rephrase(HOW);
        }
        ["t" | "tst"] => return Verdict::rephrase(format!("`{name} test` と書く")),
        ["--prefix" | "--workspace" | "-w" | "-C" | "--filter", ..] => {
            return Verdict::rephrase(HOW);
        }
        [task] if name != "npm" && is_check_task(task) && *task != "ci" => {
            return Verdict::rephrase(format!("`{name} run {task}` と書く"));
        }
        [
            "install" | "i" | "add" | "ci" | "update" | "remove" | "dlx" | "exec",
            ..,
        ] => {
            return Verdict::ask("パッケージを入れるか、依存を変える");
        }
        _ => return Verdict::ask(OTHER),
    };
    let yarn_outside = name == "yarn"
        && places
            .tree
            .has_outside_above(&[".yarnrc", ".yarnrc.yml", ".pnp.cjs"]);
    // 上のフォルダが workspace なら、そこの設定（手順を動かすシェルを書ける）が使われる。
    let workspace_outside = places.tree.has_outside_above(&["pnpm-workspace.yaml"])
        || (places.tree.has_outside_above(&["package.json"])
            && places.tree.has_outside_above(&[".npmrc"]));
    if !is_check_task(task) {
        Verdict::ask(OTHER)
    } else if yarn_outside || workspace_outside {
        Verdict::ask(OUTSIDE_STEPS)
    } else if steps_inside(places, &["package.json"]) {
        Verdict::Write
    } else {
        Verdict::ask(OUTSIDE_STEPS)
    }
}

const NOT_A_TEST: &str = "試験として動かせるのは、名前に `test` か `spec` が付くファイルか、`tests` などの\
    フォルダの中だけ。ほかの台本は動かせない";

/// 名前か置き場所で、試験と分かるか。台本を試験の道具に渡すと、中身は全部動く。
pub(super) fn is_test_path(path: &str) -> bool {
    path.split('/').any(|name| {
        name.split(['-', '_', '.'])
            .any(|part| ["test", "tests", "spec", "specs"].contains(&part))
    })
}

fn pytest(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "kmnr",
        long: &[
            "lf",
            "ff",
            "no-header",
            "co",
            "collect-only",
            "exitfirst",
            "verbose",
            "quiet",
            "sw",
        ],
        long_inline: &["tb", "maxfail", "durations", "color", "timeout"],
        ..flags("qvxsl")
    };
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("pytest", &flag),
    };
    // 作業フォルダに設定がないと、上のフォルダの設定（読むプラグインを書ける）が使われる。
    let own_settings = places
        .tree
        .has_above(&places.cwd, &["pytest.ini", ".pytest.ini"])
        || places
            .tree
            .found_above(&places.cwd, &["pyproject.toml"])
            .is_some_and(|text| text.contains("[tool.pytest"));
    let outside = [
        "pytest.toml",
        ".pytest.toml",
        "setup.py",
        "conftest.py",
        "pytest.ini",
        ".pytest.ini",
        "pyproject.toml",
        "tox.ini",
        "setup.cfg",
    ];
    if (!own_settings || places.changed != Changed::No) && places.tree.has_outside_above(&outside) {
        return Verdict::ask(OUTSIDE_STEPS);
    }
    args.rest
        .iter()
        .map(|word| {
            // `@` で始まる語は、旗を書いたファイル。`--` のあとの `-p` も旗として読む。
            if word.text.starts_with(['@', '-']) {
                return Verdict::rephrase("旗をファイルや `--` のあとから渡せない");
            }
            // `tests/a.py::test_b` のファイルの部分。
            let file = word.text.split("::").next().unwrap_or_default();
            if file.contains('[') {
                return Verdict::rephrase("場所に `[ ]` は使えない");
            }
            // フォルダなら、試験の名前のファイルだけが動く。`a.py/` は、pytest には `a.py` と同じ。
            let is_dir = places.changed < Changed::Moved
                && places
                    .tree
                    .on_disk(&places.resolve(file.trim_end_matches(['/', '.'])))
                    .is_some_and(|path| path.is_dir());
            if !is_dir && !places.is_test(file) {
                return Verdict::rephrase(NOT_A_TEST);
            }
            places.own(&Word {
                text: file.into(),
                ..(*word).clone()
            })
        })
        .fold(Verdict::Write, Verdict::and)
}

fn python(places: &Places, words: &[Word]) -> Verdict {
    // 今いる場所に同じ名前のものがあると、道具の代わりにそれが動く。
    let shadowed = |module: &str| {
        [module.to_string(), format!("{module}.py")]
            .iter()
            .any(|name| places.tree.on_disk(&places.resolve(name)).is_some())
    };
    match words {
        // `-I` は、今いる場所のファイルを読み込まない。ないと、`types.py` などが標準のものの代わりに動く。
        // `-` は標準入力からファイルの名前を読む。
        [alone, flag, module, rest @ ..]
            if alone.text == "-I"
                && flag.text == "-m"
                && module.text == "py_compile"
                && !rest.is_empty()
                && rest.iter().all(|word| {
                    word.text.ends_with(".py") && !word.text.starts_with(['-', '@'])
                }) =>
        {
            rest.iter()
                .map(|word| places.write(word))
                .fold(Verdict::Write, Verdict::and)
        }
        [flag, module, ..]
            if flag.text == "-m"
                && ["pytest", "ruff", "unittest"].contains(&module.text.as_str())
                && shadowed(&module.text) =>
        {
            Verdict::ask("Python の道具と同じ名前のファイルが、代わりに動く")
        }
        [flag, module, rest @ ..] if flag.text == "-m" => match module.text.as_str() {
            "pytest" => pytest(places, rest),
            "ruff" => ruff(places, rest),
            "unittest" => unittest(places, rest),
            // `-` は標準入力からファイルの名前を読む。
            "py_compile" | "compileall" => {
                Verdict::rephrase("`python3 -I -m py_compile <ファイル>.py` の形で、1つずつ書く")
            }
            "json.tool" => Verdict::rephrase("`jq . <ファイル>` を使う"),
            "pip" | "ensurepip" | "venv" => Verdict::ask("パッケージを入れるか、依存を変える"),
            _ => Verdict::ask("Deck が知らない Python のモジュールを動かす"),
        },
        _ => interpreter(places, "python3", words),
    }
}

/// `unittest` は、点でつないだ名前なら標準ライブラリのものも呼ぶ（`code.interact` は標準入力の台本を
/// 動かす）。今あるフォルダの `discover` と、今あるファイルだけを受ける。
fn unittest(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "pk",
        short_path: "st",
        long: &["verbose", "quiet", "failfast"],
        ..flags("vqf")
    };
    const HOW: &str =
        "`python3 -m unittest discover -s tests -p 'test_x.py'` の形で、今あるフォルダを書く";
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("unittest", &flag),
    };
    let dir = |word: &Word| places.tree.is_dir(&places.resolve(&word.text));
    // `discover` は、すぐあとに書いたときだけ命令になる。旗のあとでは、試験の名前になる。
    let discover = words.first().is_some_and(|word| word.text == "discover");
    let dirs = args.rest.get(usize::from(discover)..).unwrap_or_default();
    if dirs.iter().any(|word| word.text == "discover") {
        return Verdict::rephrase(HOW);
    }
    // 名前だけのファイルは、フォルダを挟まないので、標準ライブラリの名前より先に見つかる。
    let file = |word: &&Word| {
        word.text.ends_with(".py")
            && !word.text.contains('/')
            && places.tree.is_file(&places.resolve(&word.text))
    };
    let shape = if discover {
        dirs.len() <= 1 && dirs.iter().all(|word| dir(word))
    } else {
        dirs.iter().all(file)
    };
    let pattern_ok = args.value(&["p"]).is_none_or(|p| {
        !p.contains('/')
            && (p.starts_with("test")
                || ["_test.py", "_tests.py"].iter().any(|end| p.ends_with(end)))
    }) && (discover || dirs.iter().all(|word| places.is_test(&word.text)));
    if places.fed || !shape || !pattern_ok || !args.files.iter().all(dir) {
        return Verdict::rephrase(HOW);
    }
    args.files
        .iter()
        .chain(dirs.iter().copied())
        .map(|word| places.own(word))
        .fold(Verdict::Write, Verdict::and)
}

/// 台本を動かすもの。中身をその場で書く形は言い直させ、ファイルの台本は聞く。
fn interpreter(places: &Places, name: &str, words: &[Word]) -> Verdict {
    match words {
        // `+n` は `-n` を打ち消し、`-` は標準入力の台本を動かす。
        [check, file]
            if check.text == "-n"
                && ["bash", "sh", "zsh"].contains(&name)
                && !file.glob
                && !file.text.is_empty()
                && !file.text.starts_with(['-', '+']) =>
        {
            places.read(file)
        }
        [test, rest @ ..]
            if name == "node"
                && test.text == "--test"
                // node も、`*` や `{ }` を自分で展開する。
                && rest.iter().all(|word| {
                    !word.text.starts_with('-')
                        && !word.text.contains(['*', '?', '[', ']', '{', '}', '(', '!'])
                }) =>
        {
            if !rest.iter().all(|word| places.is_test(&word.text)) {
                return Verdict::rephrase(NOT_A_TEST);
            }
            rest.iter()
                .map(|word| places.own(word))
                .fold(Verdict::Write, Verdict::and)
        }
        [] => Verdict::rephrase(format!("`{name}` に渡す中身は Deck が確かめられない")),
        [first, ..] if first.text.starts_with('-') => Verdict::rephrase(format!(
            "`{name}` にその場で書いた台本は、Deck が中身を確かめられない。ファイルを直すなら Edit と Write、\
             探すなら `git grep`、数えるなら `wc`・`sort`・`jq` を使う"
        )),
        [file, ..] if name == "python3" && places.is_test(&file.text) => Verdict::rephrase(
            "試験は `pytest <ファイル>` か `python3 -m unittest <ファイル>` で動かす",
        ),
        _ => Verdict::ask("台本のファイルを実行する"),
    }
}

/// ruff の設定に、`check` で書き換える決まり（`fix`・`fix-only`）か、ほかの設定を読む `extend` があるか。
fn fixes_by_default(places: &Places) -> bool {
    ["ruff.toml", ".ruff.toml", "pyproject.toml"]
        .iter()
        .filter_map(|name| places.tree.found_above(&places.cwd, &[name]))
        .any(|text| {
            // `ruff = { fix = true }` のように、行の中に書く形もある。
            text.split('=').any(|before| {
                let key = before.trim_end().trim_end_matches(['"', '\'']);
                let key = key
                    .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
                    .next();
                key.is_some_and(|key| ["fix", "fix-only", "extend"].contains(&key))
            })
        })
}

fn ruff(places: &Places, words: &[Word]) -> Verdict {
    const RUFF: &str = "`ruff` は、直すファイルか、`.github` などを含まないフォルダを名前で書く（`ruff check src`）。見るだけなら `--diff` を付ける";
    const FLAGS: Flags = Flags {
        long: &["fix", "no-fix", "check", "diff", "quiet", "no-cache"],
        long_value: &["select", "ignore", "output-format"],
        ..flags("q")
    };
    match words {
        [sub, rest @ ..] if ["check", "format"].contains(&sub.text.as_str()) => {
            let args = split(rest, &FLAGS);
            if args.as_ref().is_ok_and(|args| args.rest.is_empty()) {
                places.read_here();
            }
            match args {
                Ok(args) if args.rest.iter().any(|word| word.text.starts_with('@')) => {
                    Verdict::rephrase("旗をファイルから渡せない")
                }
                // `--fix` のない `check`（設定で直す決まりのときを除く）と、`format --check` は、見るだけ。
                Ok(args)
                    if !args.has(&["fix"])
                        && (args.has(&["diff"])
                            || (sub.text == "format" && args.has(&["check"]))
                            || (sub.text == "check" && !fixes_by_default(places))) =>
                {
                    Verdict::Write.and(read_all(places, &args))
                }
                // `format` と `--fix` は書き換える。フォルダなら、中の守る場所（`.github/` など）も。
                Ok(args) if args.rest.is_empty() => Verdict::rephrase(RUFF),
                Ok(args) => args
                    .rest
                    .iter()
                    .map(|word| {
                        let inside = match places.each_dir(word, |dir| places.movable(dir)) {
                            Verdict::Read => Verdict::Read,
                            _ => Verdict::rephrase(RUFF),
                        };
                        places.write(word).and(inside)
                    })
                    .fold(Verdict::Write, Verdict::and),
                Err(flag) => unknown_flag("ruff", &flag),
            }
        }
        _ => Verdict::rephrase("`ruff` は `check` と `format` だけ使える"),
    }
}

fn rustfmt(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        long: &["check"],
        long_value: &["edition"],
        ..flags("lq")
    };
    match split(words, &FLAGS) {
        Ok(args) => args
            .rest
            .iter()
            .map(|word| places.write(word))
            .fold(Verdict::Write, Verdict::and),
        Err(flag) => unknown_flag("rustfmt", &flag),
    }
}
