//! git と gh のほかのコマンドの判定。知っているコマンドの、知っている旗だけを許す。

use super::args::{Args, Flags, Places, placed, split};
use super::shell::Word;
use super::{Verdict, git};

/// 1つのコマンド（環境変数・リダイレクトを除いたもの）の扱い。
pub(super) fn judge(places: &Places, words: &[Word]) -> Verdict {
    let Some((first, rest)) = words.split_first() else {
        return Verdict::rephrase("コマンドがない");
    };
    if first.glob || first.quoted {
        return Verdict::rephrase("コマンドの名前は引用符や `*` を使わずに書く");
    }
    // 台本の道のりは作業フォルダからのものなので、`cd` した先では当てない。
    if places.cwd.as_os_str().is_empty() && places.autonomy.lists(words) {
        return Verdict::Write;
    }
    let name = first.text.as_str();
    if let [only] = rest
        && ["--version", "-V"].contains(&only.text.as_str())
        && VERSIONED.contains(&name)
    {
        return Verdict::Read;
    }
    match name {
        "git" => git::git(places, rest),
        "gh" => git::gh(places, rest),
        "cargo" => cargo(places, rest),
        "just" => just(rest),
        "npm" | "pnpm" | "yarn" => package_script(rest),
        "pytest" => pytest(places, rest),
        "python3" | "python" => python(places, rest),
        "ruff" => ruff(places, rest),
        "rustfmt" => rustfmt(places, rest),
        "rustup" => match rest {
            [show, ..] if show.text == "show" => Verdict::Read,
            _ => Verdict::ask("Rust の道具を入れるか変える"),
        },
        "timeout" => match rest {
            [limit, inner @ ..] if is_duration(&limit.text) => judge(places, inner),
            _ => Verdict::rephrase("`timeout` は `timeout 600 <コマンド>` の形で書く"),
        },
        "time" => judge(places, rest),
        "command" => match rest {
            [flag, _] if flag.text == "-v" => Verdict::Read,
            _ => Verdict::rephrase("`command` は `command -v <名前>` の形だけ使える"),
        },
        "set" => {
            let known = |word: &Word| {
                ["-e", "-u", "-eu", "-o", "-euo", "-x", "pipefail"].contains(&word.text.as_str())
            };
            if rest.iter().all(known) {
                Verdict::Read
            } else {
                Verdict::rephrase("`set` は `set -euo pipefail` の形だけ使える")
            }
        }
        "true" | "false" | "pwd" | "echo" | "printf" | "test" | "basename" | "dirname"
        | "which" | "uname" | "nproc" | "id" | "whoami" | "exit" => small(places, name, rest),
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
                Verdict::ask("時計を変えうる `date`")
            }
        }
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
            // 2つめのファイルは書き込み先。
            Ok(args) if args.rest.len() <= 1 => read_all(places, &args),
            Ok(_) => Verdict::rephrase("`uniq` の書き込み先は `>` で書く"),
            Err(flag) => unknown_flag(name, &flag),
        },
        "mkdir" | "touch" | "rmdir" | "tee" | "rm" => write_paths(places, name, rest),
        "cp" | "mv" => copy(places, name, rest),
        "chmod" => chmod(places, rest),
        "awk" | "gawk" | "mawk" | "perl" | "ruby" | "xargs" => Verdict::rephrase(format!(
            "`{name}` の中身は Deck が確かめられない。`rg`・`cut`・`sort`・`jq`・`sed -n` を使うか、\
             ファイルを直すなら Edit を使う"
        )),
        "bash" | "sh" | "zsh" | "node" | "deno" | "bun" => interpreter(places, name, rest),
        "for" | "while" | "until" | "if" | "case" | "do" | "done" | "then" | "fi" | "else"
        | "function" | "export" | "eval" | "source" | "." | "alias" | "[[" => Verdict::rephrase(
            format!("`{name}` を使う文は読めない。コマンドを1つずつ、値をそのまま書いて実行する"),
        ),
        _ => match READERS.iter().find(|(reader, _)| *reader == name) {
            Some((_, flags)) => match split(rest, flags) {
                // フォルダどうしの比べは、中のファイル（隠しファイルも）の中身を出す。
                Ok(args)
                    if ["diff", "cmp", "comm"].contains(&name)
                        && args.rest.iter().any(|word| places.hits_dir(word)) =>
                {
                    Verdict::rephrase(format!("`{name}` は、フォルダでなくファイルを1つずつ書く"))
                }
                Ok(args) => read_all(places, &args),
                Err(flag) => unknown_flag(name, &flag),
            },
            None if name.contains('/') => Verdict::ask("台本かプログラムのファイルを実行する"),
            None => Verdict::ask("Deck が知らないコマンド"),
        },
    }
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
        ["-e" | "-f" | "-d" | "-s" | "-r" | "-w" | "-x" | "-L", _] => places.read(&words[1]),
        ["-n" | "-z", _] | [_, "=" | "!=", _] => Verdict::Read,
        [a, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge", b] if number(a) && number(b) => {
            Verdict::Read
        }
        _ => {
            Verdict::rephrase("`test` は `test -f <ファイル>` か `test a = b` の形で、1つずつ書く")
        }
    }
}

/// `--version` を聞いてよい道具。
const VERSIONED: [&str; 14] = [
    "cargo", "rustc", "rustfmt", "node", "npm", "pnpm", "yarn", "python3", "python", "git", "gh",
    "jq", "rg", "just",
];

const fn flags(short: &'static str) -> Flags {
    Flags {
        short,
        short_value: "",
        short_path: "",
        number: false,
        long: &[],
        long_inline: &[],
        long_value: &[],
        long_path: &[],
    }
}

/// 残りの語をすべて「読むファイル」とみなせるコマンド。
const READERS: [(&str, Flags); 20] = [
    ("cat", flags("nAbEsTvet")),
    ("tac", flags("")),
    ("nl", flags("")),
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
            short_value: "cf",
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
        number: true,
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
            "`grep -r` は秘密のファイルも読む。追跡しているファイルだけを探す `git grep -n <語>` か `rg` を使う",
        );
    }
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("grep", &flag),
    };
    // Claude Code の中の `grep` は別のもの（ugrep、`--hidden`）に替わっていて、フォルダを渡すか、読むものを
    // 渡さないと、`-r` がなくても隠しファイルまで読む。
    let given = args.has(&["e", "regexp"]);
    let files = args.rest.get(usize::from(!given)..).unwrap_or_default();
    if (files.is_empty() && !places.piped) || files.iter().any(|word| places.hits_dir(word)) {
        return Verdict::rephrase(
            "`grep` には読むファイルを書く。フォルダの中を探すのは `git grep -n <語>` か `rg` を使う",
        );
    }
    read_after_pattern(places, &args, given)
}

/// 最初の語が探す語で、残りが読むファイル。
fn read_after_pattern(places: &Places, args: &Args, given: bool) -> Verdict {
    args.files
        .iter()
        .chain(args.rest.iter().copied().skip(usize::from(!given)))
        .map(|word| places.read(word))
        .fold(Verdict::Read, Verdict::and)
}

fn ripgrep(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        short_value: "egtTABCmjMd",
        number: false,
        long: &[
            "files",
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
            "glob",
            "type",
            "type-not",
            "context",
            "after-context",
            "before-context",
            "max-count",
            "max-depth",
            "max-columns",
            "sort",
            "replace",
        ],
        ..flags("nilvcwxFPoNHSUsq")
    };
    let args = match split(words, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("rg", &flag),
    };
    // 絞り込みの `-g` は、無視するファイルと隠しファイルの決まりを上書きして読ませる。
    let globs_ok = args
        .values
        .iter()
        .filter(|(name, _)| name == "g" || name == "glob")
        .all(|(_, value)| glob_filter_ok(value));
    if !globs_ok {
        return Verdict::rephrase("`rg -g` は `'*.rs'` のような拡張子か、除く `'!…'` だけにする");
    }
    let given = args.has(&["e", "regexp", "files"]);
    let verdict = read_after_pattern(places, &args, given);
    // フォルダの中を探すと、git に入れていないファイルも読む。名前で絞っていれば当たらない。
    let named = args
        .values
        .iter()
        .any(|(name, value)| (name == "g" || name == "glob") && !value.starts_with('!'));
    let dirs = args.rest.get(usize::from(!given)..).unwrap_or_default();
    let loose = match dirs {
        [] => !places.piped && places.has_loose_secret("."),
        dirs => dirs.iter().any(|word| {
            places.hits_dir(word) && (word.glob || places.has_loose_secret(&word.text))
        }),
    };
    if verdict == Verdict::Read && !named && !args.has(&["files"]) && loose {
        return Verdict::rephrase(
            "秘密らしい名前の、git に入れていないファイルがある。`git grep -n <語>` を使う",
        );
    }
    verdict
}

pub(super) fn glob_filter_ok(value: &str) -> bool {
    if value.starts_with('!') {
        return true;
    }
    let last = value.rsplit('/').next().unwrap_or_default();
    let named = match last.strip_prefix("*.") {
        Some(end) => !end.is_empty() && end.chars().all(|c| c.is_ascii_alphanumeric()),
        None => {
            last.starts_with(|c: char| c.is_ascii_alphanumeric())
                && !last.contains(['*', '?', '[', '{'])
        }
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
    let lower = program.to_ascii_lowercase();
    ![
        "env",
        "import",
        "include",
        "input_filename",
        "modulemeta",
        "$__",
    ]
    .iter()
    .any(|word| lower.contains(word))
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
        .map(|word| places.write(word))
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
    // 先が今あるファイルでなければ、フォルダに入れるとき（同じ文の `mkdir` で作るものも）にできる
    // ファイルの名前でも確かめる（`cp docs/CLAUDE.md .` など）。
    let onto_file = sources.len() == 1
        && !target.text.ends_with('/')
        && places
            .tree
            .on_disk(&places.resolve(&target.text))
            .is_some_and(|path| path.is_file());
    let mut verdict = Verdict::Write.and(places.write(target));
    for source in sources {
        if source.glob || source.text.ends_with(['/', '.']) {
            return Verdict::rephrase(
                "写す・移すものは、`*`・`.`・最後の `/` を使わずに1つずつ書く",
            );
        }
        verdict = verdict
            .and(if name == "mv" {
                places.write(source)
            } else {
                places.read(source)
            })
            .and(places.movable(&source.text));
        if !onto_file {
            verdict = verdict.and(match placed(&target.text, &source.text) {
                Some(word) => places.write(&word),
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
                .map(|word| places.write(word))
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
        long_inline: &["color", "message-format"],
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
        ],
        long_path: &["manifest-path"],
        ..flags("rqvi")
    };
    let Some((sub, rest)) = words.split_first() else {
        return Verdict::rephrase("`cargo` の命令がない");
    };
    let sub = sub.text.as_str();
    let (own, after) = match rest.iter().position(|word| word.text == "--") {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => (rest, &rest[..0]),
    };
    let own = match (sub, own) {
        ("nextest", [run, own @ ..]) if ["run", "list"].contains(&run.text.as_str()) => own,
        (
            "build" | "b" | "check" | "c" | "test" | "t" | "clippy" | "doc" | "bench" | "fmt"
            | "tree" | "metadata",
            own,
        ) => own,
        ("install" | "add" | "remove" | "update" | "generate-lockfile" | "fetch" | "vendor", _) => {
            return Verdict::ask("パッケージを入れるか、依存を変える");
        }
        ("publish" | "login" | "logout" | "yank" | "owner", _) => {
            return Verdict::ask("crates.io に書き込む");
        }
        _ => return Verdict::ask("Deck が知らない cargo の命令"),
    };
    let args = match split(own, &FLAGS) {
        Ok(args) => args,
        Err(flag) => return unknown_flag("cargo", &flag),
    };
    // 値は旗に見えないものだけ。
    if args.values.iter().any(|(_, value)| value.starts_with('-')) {
        return Verdict::rephrase("`cargo` の旗の値がない");
    }
    // 依存を書き換えた Cargo.toml で動かすと、新しいパッケージを取ってきて、その build.rs が動く。
    if sub != "fmt" && !args.has(&["locked", "offline", "frozen"]) {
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
        .map(|word| places.read(word))
        .fold(Verdict::Write, Verdict::and)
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
    const HEADS: [&str; 10] = [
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
    const TAILS: [&str; 16] = [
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

fn just(words: &[Word]) -> Verdict {
    match words {
        [] => Verdict::rephrase("`just` の手順の名前を書く"),
        [list] if ["--list", "-l", "--summary"].contains(&list.text.as_str()) => Verdict::Read,
        [task] if is_check_task(&task.text) => Verdict::Write,
        _ => Verdict::ask("ビルド・試験・整形のほかの手順を動かす"),
    }
}

fn package_script(words: &[Word]) -> Verdict {
    let task = match words {
        [run, task] if run.text == "run" => task,
        [task] if task.text == "test" => task,
        [install, ..]
            if [
                "install", "i", "add", "ci", "update", "remove", "dlx", "exec",
            ]
            .contains(&install.text.as_str()) =>
        {
            return Verdict::ask("パッケージを入れるか、依存を変える");
        }
        _ => return Verdict::ask("ビルド・試験・整形のほかの手順を動かす"),
    };
    if is_check_task(&task.text) {
        Verdict::Write
    } else {
        Verdict::ask("ビルド・試験・整形のほかの手順を動かす")
    }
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
    args.rest
        .iter()
        .map(|word| {
            // `@` で始まる語は、旗を書いたファイル。
            if word.text.starts_with('@') {
                return Verdict::rephrase("旗をファイルから渡せない");
            }
            // `tests/a.py::test_b` のファイルの部分。
            let file = word.text.split("::").next().unwrap_or_default();
            places.read(&Word {
                text: file.into(),
                ..(*word).clone()
            })
        })
        .fold(Verdict::Write, Verdict::and)
}

fn python(places: &Places, words: &[Word]) -> Verdict {
    match words {
        [flag, module, rest @ ..] if flag.text == "-m" => match module.text.as_str() {
            "pytest" => pytest(places, rest),
            "ruff" => ruff(places, rest),
            "unittest" => {
                const FLAGS: Flags = Flags {
                    short_value: "pk",
                    short_path: "st",
                    long: &["verbose", "quiet", "failfast"],
                    ..flags("vqf")
                };
                match split(rest, &FLAGS) {
                    // 残りの語は、試験の名前か `discover`。
                    Ok(args) => args
                        .files
                        .iter()
                        .map(|word| places.read(word))
                        .fold(Verdict::Write, Verdict::and),
                    Err(flag) => unknown_flag("unittest", &flag),
                }
            }
            "py_compile" | "compileall" => match split(rest, &flags("q")) {
                Ok(args) => Verdict::Write.and(read_all(places, &args)),
                Err(flag) => unknown_flag("python3", &flag),
            },
            "pip" | "ensurepip" | "venv" => Verdict::ask("パッケージを入れるか、依存を変える"),
            _ => Verdict::ask("Deck が知らない Python のモジュールを動かす"),
        },
        _ => interpreter(places, "python3", words),
    }
}

/// 台本を動かすもの。中身をその場で書く形は言い直させ、ファイルの台本は聞く。
fn interpreter(places: &Places, name: &str, words: &[Word]) -> Verdict {
    match words {
        [check, file] if check.text == "-n" && ["bash", "sh", "zsh"].contains(&name) => {
            places.read(file)
        }
        [test, rest @ ..]
            if name == "node"
                && test.text == "--test"
                && rest.iter().all(|word| !word.text.starts_with('-')) =>
        {
            rest.iter()
                .map(|word| places.read(word))
                .fold(Verdict::Write, Verdict::and)
        }
        [] => Verdict::rephrase(format!("`{name}` に渡す中身は Deck が確かめられない")),
        [first, ..] if first.text.starts_with('-') => Verdict::rephrase(format!(
            "`{name}` にその場で書いた台本は、Deck が中身を確かめられない。ファイルを直すなら Edit と Write、\
             探すなら `rg`・`git grep`、数えるなら `wc`・`sort`・`jq` を使う"
        )),
        _ => Verdict::ask("台本のファイルを実行する"),
    }
}

fn ruff(places: &Places, words: &[Word]) -> Verdict {
    const FLAGS: Flags = Flags {
        long: &["fix", "check", "diff", "quiet", "no-cache"],
        long_value: &["select", "ignore"],
        ..flags("q")
    };
    match words {
        [sub, rest @ ..] if ["check", "format"].contains(&sub.text.as_str()) => {
            match split(rest, &FLAGS) {
                Ok(args) if args.rest.iter().any(|word| word.text.starts_with('@')) => {
                    Verdict::rephrase("旗をファイルから渡せない")
                }
                // `format` と `--fix` は書き換える。
                Ok(args) => args
                    .rest
                    .iter()
                    .map(|word| places.write(word))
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
