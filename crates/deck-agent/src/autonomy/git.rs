//! git と gh の判定。
//!
//! 作業ブランチへの commit と push、設定した merge 先への Draft PR までを許す。ほかのブランチ・履歴の
//! 書き換え・削除・設定・PR を先へ進める操作は聞く。未コミットの変更を捨てる操作は、控えを残す書き方に
//! 言い直させる。

use super::Verdict;
use super::args::{
    Args, Changed, Flags, Places, SECRET, SPLIT, has_dots, is_secret, placed, plain, split,
    tool_write,
};
use super::commands::{CONTEXT, NUMBERS, glob_filter_ok, jq_program_ok};
use super::shell::Word;
use crate::is_own_branch_name;
use crate::risk::{Sweep, is_own_branch_push};

fn texts(words: &[Word]) -> Vec<&str> {
    words.iter().map(|word| word.text.as_str()).collect()
}

/// 今のブランチが作業ブランチか。Deck が用意したブランチがあればそれだけ、記録がなければ、統合
/// ブランチと merge 先でないブランチ。
fn on_work_branch(places: &Places) -> bool {
    let Some(now) = places.tree.current_branch() else {
        return false;
    };
    match places.tree.branch() {
        Some(own) => own == now && !places.autonomy.is_base(&now),
        None => is_own_branch_name(&now) && !places.autonomy.is_base(&now),
    }
}

const NOT_ON_BRANCH: &str = "作業ブランチの外で commit か merge をする";

/// 旗でも場所の外でもない、commit・ブランチ・作業フォルダの中のファイルの名前か。
fn revision(places: &Places, word: &Word) -> Verdict {
    let text = word.text.as_str();
    if has_dots(text) {
        return Verdict::rephrase("`..` は使わず、作業フォルダからの道のりで書く");
    }
    // `git diff` は、片方が作業フォルダの外だと、git の決まりでなくファイルの中身を比べる。
    if text.starts_with('/') && (word.glob || !places.tree.contains(text)) {
        return Verdict::ask("作業フォルダの外の場所を git に渡す");
    }
    if word.glob || text.starts_with('/') {
        return places.read(word);
    }
    // 控え（stash）は、同じリポジトリのほかの作業フォルダのものも並ぶ。
    // 大文字と小文字を区別しないディスクでは、`Stash` でも読める。
    let lower = text.to_ascii_lowercase();
    let name = lower.strip_prefix("refs/").unwrap_or(&lower);
    if name
        .strip_prefix("stash")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['@', '^', '~', ':']))
    {
        return Verdict::ask("控え（stash）の中身を読む");
    }
    if places.changed == Changed::Any && text.contains('/') && !text.starts_with("origin/") {
        return Verdict::rephrase(SPLIT);
    }
    // `a..b`・`a...b`・`^a` は、両端を1つずつ見る（git と同じく、最初の `..` で分ける）。
    if let Some((from, to)) = text.split_once("..") {
        return [from, to.strip_prefix('.').unwrap_or(to)]
            .into_iter()
            .filter(|end| !end.is_empty())
            .map(|end| revision(places, &plain(end)))
            .fold(whole_file(places, word), Verdict::and);
    }
    if let Some(rest) = text.strip_prefix('^') {
        return revision(places, &plain(rest));
    }
    // 引用符の中の `*` や `:(…)` は、git が場所の形として読む。拡張子で絞る形だけを受ける。
    if text.starts_with(':')
        || text.contains('\\')
        || (text.contains(['*', '?', '[']) && !glob_filter_ok(text))
    {
        return Verdict::rephrase(
            "git に渡す場所は、`'*.rs'` のような拡張子か、名前をそのまま書く",
        );
    }
    // `HEAD:.env` のように、履歴の中のファイルも同じ名前で確かめる。
    let file = text.rsplit_once(':').map_or(text, |(_, file)| file);
    if is_secret(file) || is_secret(&places.resolve(file)) {
        return Verdict::ask(SECRET);
    }
    whole_file(places, word)
}

/// 今あるファイルの名前なら、リンクの先まで確かめる（`git diff` は、片方が外だと外のファイルの中身を出す）。
fn whole_file(places: &Places, word: &Word) -> Verdict {
    if places.tree.on_disk(&places.resolve(&word.text)).is_some() {
        places.read(word)
    } else {
        Verdict::Read
    }
}

fn revisions(places: &Places, args: &Args) -> Verdict {
    // `-L 1,5:<ファイル>` は、`:` のあとがファイル。
    let lines = args
        .values
        .iter()
        .filter(|(name, value)| name == "L" && value.contains(':'))
        .map(|(_, value)| {
            let file = value.rsplit(':').next().unwrap_or_default();
            revision(places, &plain(file))
        });
    args.rest
        .iter()
        .map(|word| revision(places, word))
        .chain(lines)
        .fold(Verdict::Read, Verdict::and)
}

const LOG: Flags = Flags {
    short: "pqswbMCRzti",
    short_value: "nSGL",
    // 値を省けて、次の語は値にならない。
    short_inline: "U",
    short_path: "",
    drops_equals: false,
    text: false,
    number: true,
    long: &[
        "stat",
        "shortstat",
        "numstat",
        "name-only",
        "name-status",
        "oneline",
        "cached",
        "staged",
        "graph",
        "decorate",
        "no-color",
        "no-ext-diff",
        "no-textconv",
        "patch",
        "no-patch",
        "summary",
        "all",
        "branches",
        "remotes",
        "merges",
        "no-merges",
        "first-parent",
        "reverse",
        "follow",
        "word-diff",
        "ignore-space-change",
        "ignore-all-space",
        "ignore-blank-lines",
        "check",
        "raw",
        "full-index",
        "no-renames",
        "exit-code",
        "quiet",
        "minimal",
        "merge-base",
        "left-right",
        "cherry-pick",
        "count",
        "abbrev-commit",
    ],
    long_inline: &[
        "stat",
        "color",
        "abbrev",
        "format",
        "pretty",
        "since",
        "until",
        "after",
        "before",
        "author",
        "grep",
        "diff-filter",
        "unified",
        "date",
        "decorate",
        "word-diff",
        "find-renames",
        "ignore-submodules",
    ],
    long_value: &[
        "max-count",
        "skip",
        "since",
        "until",
        "after",
        "before",
        "author",
        "grep",
    ],
    long_path: &[],
};

/// `git log` が、変わった中身を出さないと分かる旗だけか。
fn titles_only(args: &Args) -> bool {
    const SET: [&str; 14] = [
        "all",
        "oneline",
        "graph",
        "decorate",
        "stat",
        "shortstat",
        "numstat",
        "name-only",
        "name-status",
        "merges",
        "no-merges",
        "first-parent",
        "reverse",
        "abbrev-commit",
    ];
    const VALUES: [&str; 13] = [
        "n",
        "max-count",
        "skip",
        "format",
        "pretty",
        "since",
        "until",
        "after",
        "before",
        "author",
        "grep",
        "date",
        "decorate",
    ];
    args.set.iter().all(|name| SET.contains(&name.as_str()))
        && args
            .values
            .iter()
            .all(|(name, _)| VALUES.contains(&name.as_str()))
}

fn read_with(places: &Places, name: &str, words: &[Word], flags: &Flags) -> Verdict {
    match split(words, flags) {
        Ok(args) if !args.numeric(&["n", "max-count", "skip"]) => Verdict::rephrase(NUMBERS),
        // `--all` には、ほかの作業フォルダの控え（stash）も入る。題と名前だけを出す `git log` で使える。
        Ok(args) if args.has(&["all"]) && !(name == "log" && titles_only(&args)) => {
            Verdict::rephrase("`--all` でなく `--branches --remotes` を使う")
        }
        Ok(args) => revisions(places, &args),
        Err(flag) => Verdict::rephrase(format!(
            "`git {name}` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
        )),
    }
}

/// `git --no-pager <命令>` の、命令から後ろ。
pub(super) fn without_pager(words: &[Word]) -> &[Word] {
    match words {
        [pager, rest @ ..] if ["--no-pager", "-P"].contains(&pager.text.as_str()) => rest,
        _ => words,
    }
}

/// `git <sub>` か（`words` は `git` の後ろ）。
pub(super) fn is(words: &[Word], sub: &str) -> bool {
    without_pager(words)
        .first()
        .is_some_and(|word| word.text == sub)
}

pub(super) fn git(places: &Places, words: &[Word]) -> Verdict {
    let words = without_pager(words);
    let Some((sub, rest)) = words.split_first() else {
        return Verdict::rephrase("`git` の命令がない");
    };
    if sub.text.starts_with('-') {
        return Verdict::rephrase(
            "`git` の前の旗（`-C`・`-c` など）は使わず、作業フォルダでそのまま `git <命令>` を実行する",
        );
    }
    if !places.tree.owns_git_at(&places.cwd) {
        return Verdict::ask("別の git のフォルダの中で git を動かす");
    }
    let name = sub.text.as_str();
    let list = texts(rest);
    // 引用符の外の `*` は、場所として1つずつ確かめる命令だけ。
    if rest.iter().any(|word| word.glob)
        && !["diff", "log", "show", "blame", "grep", "push"].contains(&name)
    {
        // シェルで当たらない `*` は git にそのまま渡り、git は下のフォルダまで広げる。
        return Verdict::rephrase("引用符の外の `*` は使わず、名前を1つずつか、フォルダで書く");
    }
    match name {
        "status" => {
            const FLAGS: Flags = Flags {
                short: "sbvz",
                short_inline: "u",
                short_value: "",
                short_path: "",
                drops_equals: false,
                text: false,
                number: false,
                long: &["short", "branch", "porcelain", "ignored", "long"],
                long_inline: &["porcelain", "untracked-files", "ignored"],
                long_value: &[],
                long_path: &[],
            };
            read_with(places, name, rest, &FLAGS)
        }
        "version" if rest.is_empty() => Verdict::Read,
        "shortlog" if matches!(list.first(), Some(&("-sn" | "-ns" | "-s"))) => {
            read_with(places, name, &rest[1..], &LOG)
        }
        "diff" | "log" | "show" | "rev-list" | "shortlog" | "whatchanged" => {
            read_with(places, name, rest, &LOG)
        }
        "blame" | "annotate" => {
            let flags = Flags {
                short: "wMCls",
                short_value: "L",
                ..Flags::default()
            };
            read_with(places, name, rest, &flags)
        }
        "rev-parse" => {
            let flags = Flags {
                short: "q",
                long: &[
                    "abbrev-ref",
                    "show-toplevel",
                    "git-dir",
                    "git-common-dir",
                    "verify",
                    "short",
                    "quiet",
                    "is-inside-work-tree",
                    "symbolic-full-name",
                    "show-prefix",
                ],
                long_inline: &["short"],
                ..Flags::default()
            };
            read_with(places, name, rest, &flags)
        }
        "ls-files" | "ls-tree" => {
            let flags = Flags {
                short: "mdocsurzti",
                long: &[
                    "others",
                    "exclude-standard",
                    "modified",
                    "deleted",
                    "cached",
                    "stage",
                    "name-only",
                    "error-unmatch",
                ],
                ..Flags::default()
            };
            // 出るのは名前だけなので、場所の形は何でもよい。
            match split(rest, &flags) {
                Ok(args) if args.rest.iter().any(|word| has_dots(&word.text)) => {
                    Verdict::rephrase("`..` は使わず、作業フォルダからの道のりで書く")
                }
                Ok(_) => Verdict::Read,
                Err(flag) => Verdict::rephrase(format!(
                    "`git {name}` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
                )),
            }
        }
        "cat-file" | "merge-base" | "describe" | "name-rev" | "for-each-ref" | "check-ignore"
        | "show-ref" | "count-objects" | "cherry" => {
            let flags = Flags {
                short: "ptevH",
                long: &[
                    "is-ancestor",
                    "fork-point",
                    "tags",
                    "always",
                    "dirty",
                    "all",
                    "heads",
                    "verify",
                ],
                long_inline: &["format", "sort", "count", "abbrev"],
                ..Flags::default()
            };
            read_with(places, name, rest, &flags)
        }
        "grep" => {
            let flags = Flags {
                short: "nilvcwEFPIhHoqGr",
                short_value: "eABCm",
                number: true,
                long: &[
                    "line-number",
                    "ignore-case",
                    "files-with-matches",
                    "count",
                    "heading",
                    "break",
                    "cached",
                    "fixed-strings",
                    "extended-regexp",
                    "and",
                    "or",
                    "not",
                    "all-match",
                ],
                ..Flags::default()
            };
            match split(rest, &flags) {
                Ok(args) if !args.numeric(&CONTEXT) => Verdict::rephrase(NUMBERS),
                Ok(args)
                    if !args.has(&["e"]) && args.rest.first().is_some_and(|word| word.glob) =>
                {
                    Verdict::rephrase("探す語は引用符で囲む")
                }
                // 最初の語は探す語。
                Ok(args) => args
                    .rest
                    .iter()
                    .skip(usize::from(!args.has(&["e"])))
                    .map(|word| revision(places, word))
                    .fold(Verdict::Read, Verdict::and),
                Err(flag) => Verdict::rephrase(format!(
                    "`git grep` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
                )),
            }
        }
        "branch" => match split(
            rest,
            &Flags {
                short: "avrq",
                long: &[
                    "show-current",
                    "all",
                    "remotes",
                    "verbose",
                    "list",
                    "merged",
                    "no-merged",
                ],
                long_inline: &["format", "sort", "merged", "no-merged"],
                long_value: &["contains"],
                ..Flags::default()
            },
        ) {
            // 出るのは名前だけ。
            Ok(args)
                if args.has(&["list"])
                    && args
                        .rest
                        .iter()
                        .all(|word| plain_ref(&word.text.replace(['*', '?'], "x"))) =>
            {
                Verdict::Read
            }
            Ok(args) if args.rest.is_empty() || args.has(&["list", "merged", "no-merged"]) => {
                revisions(places, &args)
            }
            _ => Verdict::ask("ブランチを作る・移す・消す"),
        },
        "tag" => match list.as_slice() {
            [] | ["-l" | "--list", ..] if !list.iter().skip(1).any(|t| t.starts_with('-')) => {
                Verdict::Read
            }
            ["--contains" | "--points-at", rev] if plain_ref(rev) => Verdict::Read,
            _ => Verdict::ask("タグを作る・移す・消す"),
        },
        "remote" => match list.as_slice() {
            [] => Verdict::Read,
            ["-v" | "--verbose"] | ["get-url", "origin"] if remotes_have_login(places) => {
                Verdict::ask("git の送り先に、鍵が書いてある")
            }
            ["-v" | "--verbose"] | ["get-url", "origin"] => Verdict::Read,
            ["show", ..] => Verdict::rephrase("送り先は `git remote -v` で見る"),
            _ => Verdict::ask("git の送り先を変える"),
        },
        "worktree" => match list.as_slice() {
            ["list"] | ["list", "--porcelain"] => Verdict::Read,
            _ => Verdict::ask("ほかの作業フォルダを作る・消す"),
        },
        "reflog" => match list.as_slice() {
            [] | ["show"] => Verdict::Read,
            [count]
                if count
                    .strip_prefix('-')
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) =>
            {
                Verdict::Read
            }
            ["show", ..] | ["-n", ..] if !list.iter().any(|t| ["expire", "delete"].contains(t)) => {
                read_with(places, name, &rest[1..], &LOG)
            }
            _ => Verdict::ask("git の履歴の記録を消す"),
        },
        "config" => match list.as_slice() {
            ["--get", "remote.origin.url"] | ["remote.origin.url"] => {
                Verdict::rephrase("`git remote get-url origin` を使う")
            }
            ["--get", key] | [key]
                if [
                    "user.name",
                    "user.email",
                    "init.defaultbranch",
                    "core.autocrlf",
                    "core.filemode",
                    "core.hookspath",
                    "core.ignorecase",
                    "core.quotepath",
                    "merge.conflictstyle",
                    "pull.rebase",
                    "push.default",
                ]
                .contains(&key.to_ascii_lowercase().as_str()) =>
            {
                Verdict::Read
            }
            _ => Verdict::ask("git の設定を変えるか、秘密の入りうる設定を読む"),
        },
        "ls-remote" => match list.as_slice() {
            ["origin", names @ ..] | ["--heads" | "--tags", "origin", names @ ..]
                if names.iter().all(|name| plain_ref(name)) =>
            {
                Verdict::Read
            }
            _ => Verdict::rephrase("`git ls-remote --heads origin <ブランチ>` の形で書く"),
        },
        "stash" => stash(places, rest),
        "add" => add(places, rest),
        "commit" => commit(places, rest),
        "push"
            if rest
                .iter()
                .any(|word| word.glob || word.text.contains(char::is_whitespace)) =>
        {
            Verdict::ask("Deck が読めない形で push する")
        }
        "push" => push(places, &list),
        "fetch" | "pull" if !fetches_plainly(places) => Verdict::ask(ODD_FETCH),
        "fetch" => fetch(&list),
        "pull" => pull(places, &list),
        "merge" => merge(places, rest),
        "cherry-pick" | "revert" => match split(
            rest,
            &Flags {
                short: "x",
                long: &["no-edit", "abort", "skip", "quit"],
                ..Flags::default()
            },
        ) {
            Ok(args) if args.has(&["abort", "skip"]) => Verdict::ask(ABORT),
            Ok(args) if on_work_branch(places) => {
                revisions(places, &args).and(picked(places, &args))
            }
            Ok(_) => Verdict::ask(NOT_ON_BRANCH),
            Err(_) => Verdict::rephrase(format!("`git {name}` は旗を付けずに commit だけを書く")),
        },
        "restore" => match split(
            rest,
            &Flags {
                short: "S",
                long: &["staged"],
                ..Flags::default()
            },
        ) {
            Ok(args) if args.has(&["S", "staged"]) => Verdict::Write.and(revisions(places, &args)),
            _ => Verdict::rephrase(DISCARD),
        },
        "checkout" | "switch" => match list.as_slice() {
            [branch] if places.tree.branch() == Some(*branch) => Verdict::Write,
            ["-b" | "-c" | "-B" | "-C" | "--create", ..] => {
                Verdict::rephrase("新しいブランチは作らず、Deck が用意した作業ブランチのまま進める")
            }
            _ if name == "checkout" => Verdict::rephrase(DISCARD),
            _ => Verdict::ask("ほかのブランチに移る"),
        },
        "reset" => match list.as_slice() {
            // 索引だけを戻す（ファイルは変わらない）。
            [] | ["-q" | "--quiet"] | ["HEAD"] | ["-q", "HEAD"] => Verdict::Write,
            ["HEAD", files @ ..] | ["--", files @ ..] | ["-q", "HEAD", files @ ..]
                if files
                    .iter()
                    .all(|file| *file == "--" || !file.starts_with('-')) =>
            {
                Verdict::Write
            }
            _ => Verdict::ask("git の履歴か、未コミットの変更を捨てる"),
        },
        "symbolic-ref" if matches!(list.as_slice(), ["HEAD"] | ["--short", "HEAD"]) => {
            Verdict::Read
        }
        "rebase" => Verdict::rephrase(
            "`rebase` は push した履歴を書き換える。develop を取り込むなら `git merge origin/<merge 先>` を使う",
        ),
        "rm" => match split(
            rest,
            &Flags {
                short: "qr",
                long: &["cached", "quiet"],
                ..Flags::default()
            },
        ) {
            Ok(args) => written(places, &args),
            Err(_) => Verdict::ask("未コミットの変更ごと消す"),
        },
        "mv" => match split(
            rest,
            &Flags {
                short: "vk",
                ..Flags::default()
            },
        ) {
            Ok(args) => written(places, &args).and(moved(places, &args)),
            Err(_) => Verdict::ask("今あるファイルに上書きして移す"),
        },
        "clean" if list.contains(&"-n") || list.contains(&"--dry-run") => {
            Verdict::rephrase("追跡していないファイルは `git status --short` で見る")
        }
        "clean" => Verdict::ask("追跡していないファイルをまとめて消す"),
        _ => Verdict::ask("Deck が知らない git の命令"),
    }
}

const ABORT: &str = "途中の merge などをやめて、直しかけの変更を捨てる";

/// `git fetch` が、origin のブランチを `origin/…` に置くだけか。設定しだいで、ほかの人の PR も入り
/// （`refs/pull`・`refs/*`）、手元のブランチを書き換え（`refs/heads/*:refs/heads/*`）、手元のタグを消す
/// （`pruneTags`）。
fn fetches_plainly(places: &Places) -> bool {
    places.tree.git_config().is_some_and(|config| {
        config.iter().all(|(key, value)| {
            if key.ends_with(".prunetags") {
                return value == "false";
            }
            key != "remote.origin.fetch"
                || value.starts_with('^')
                || value
                    .strip_prefix('+')
                    .unwrap_or(value)
                    .split_once(':')
                    .is_some_and(|(from, to)| {
                        from.starts_with("refs/heads/") && to.starts_with("refs/remotes/origin/")
                    })
        })
    })
}

const ODD_FETCH: &str =
    "git の設定（`remote.origin.fetch` など）で、取ってくるものが origin のブランチだけでない";

/// 1つの commit の名前（ブランチか番号に、`~2`・`^2` が付いたもの）か。`X^-`・`X^@`・`X^!` は、いくつもの
/// commit になる。
fn is_one_commit(text: &str) -> bool {
    let base = text.find(['~', '^']).unwrap_or(text.len());
    plain_ref(&text[..base])
        && text[base..]
            .bytes()
            .all(|byte| matches!(byte, b'~' | b'^') || byte.is_ascii_digit())
}

/// 取り込む commit に、守る場所か秘密らしいファイルが入っていないか。
fn picked(places: &Places, args: &Args) -> Verdict {
    if places.changed != Changed::No {
        return Verdict::rephrase(SPLIT);
    }
    if !args.rest.is_empty() && !fetches_plainly(places) {
        return Verdict::ask(ODD_FETCH);
    }
    args.rest
        .iter()
        .map(|word| {
            if !is_one_commit(&word.text) {
                return Verdict::rephrase("取り込む commit は、範囲でなく1つずつ書く");
            }
            match places.tree.commit_files(&word.text) {
                Some(files) => files
                    .iter()
                    .map(|file| tool_write(places.tree, file))
                    .fold(Verdict::Write, Verdict::and),
                None => Verdict::rephrase("取り込む commit が見つからない"),
            }
        })
        .fold(Verdict::Write, Verdict::and)
}

/// どれかの送り先の URL に、鍵が書いてあるか（`https://<鍵>@…`）。
fn remotes_have_login(places: &Places) -> bool {
    places.tree.git_config().is_none_or(|config| {
        config.iter().any(|(key, value)| {
            // `url.<鍵つきの URL>.insteadOf` は、書き換えたあとの URL が出る。
            let url = key.strip_prefix("url.").unwrap_or(value);
            (key.starts_with("url.") || (key.starts_with("remote.") && key.ends_with("url")))
                && url.split_once("://").is_some_and(|(scheme, rest)| {
                    scheme.starts_with("http")
                        && rest
                            .split('/')
                            .next()
                            .is_some_and(|host| host.contains('@'))
                })
        })
    })
}

/// 未コミットの変更を捨てる書き方への言い直し。
const DISCARD: &str = "未コミットの変更は git で戻せないので捨てない。控えを残して戻すなら \
`git stash push -- <ファイル>`、索引だけ戻すなら `git restore --staged <ファイル>` を使う";

fn written(places: &Places, args: &Args) -> Verdict {
    args.rest
        .iter()
        .map(|word| {
            if word.text.contains(['*', '?', '[', '\\']) || word.text.starts_with(':') {
                return Verdict::rephrase("消す・移すファイルは、`*` を使わずに1つずつ書く");
            }
            places.write(word).and(places.movable(&word.text))
        })
        .fold(Verdict::Write, Verdict::and)
}

/// `git mv` で置いたあとの名前。
fn moved(places: &Places, args: &Args) -> Verdict {
    let Some((target, sources)) = args.rest.split_last() else {
        return Verdict::Read;
    };
    sources
        .iter()
        .map(|source| {
            let named = places.dir_name_ok(source, target);
            if places.changed == Changed::No && !places.hits_dir(target) {
                return named;
            }
            match placed(&target.text, &source.text) {
                Some(word) => named
                    .and(places.write(&word))
                    .and(places.dir_name_ok(source, &word)),
                None => Verdict::rephrase("移すファイルの名前を読めない"),
            }
        })
        .fold(Verdict::Read, Verdict::and)
}

fn stash(places: &Places, words: &[Word]) -> Verdict {
    let Some((sub, rest)) = words.split_first() else {
        return Verdict::Write;
    };
    match sub.text.as_str() {
        "list" if rest.is_empty() => Verdict::Read,
        // 番号だけなら、名前しか出ない。設定で、いつも中身を出すようにできる。
        "show"
            if rest.iter().all(|word| stash_number(&word.text).is_some())
                && places.tree.git_config().is_some_and(|config| {
                    !config
                        .iter()
                        .any(|(key, value)| key == "stash.showpatch" && value != "false")
                }) =>
        {
            Verdict::Read
        }
        // 自分のブランチの控えなら、中身も見てよい。
        "show"
            if rest
                .first()
                .is_some_and(|word| ["-p", "--patch"].contains(&word.text.as_str())) =>
        {
            match stash_apply(places, &rest[1..]) {
                Verdict::Write => Verdict::Read,
                refused => refused,
            }
        }
        "list" | "show" => {
            Verdict::ask("控え（stash）の中身を読む（ほかの作業フォルダのものかもしれない）")
        }
        "push" => match split(
            rest,
            &Flags {
                short: "uq",
                text: true,
                short_value: "m",
                long: &["include-untracked", "quiet", "staged", "keep-index"],
                long_value: &["message"],
                ..Flags::default()
            },
        ) {
            Ok(args) => {
                let untracked = args.has(&["u", "include-untracked"]);
                let swept = if untracked && args.rest.is_empty() {
                    places.changes_ok("", Sweep::Everything)
                } else if untracked {
                    bulk(places, &args.rest, Sweep::Everything)
                } else {
                    Verdict::Read
                };
                Verdict::Write.and(revisions(places, &args)).and(swept)
            }
            Err(_) => Verdict::rephrase("`git stash push -m <題> -- <ファイル>` の形で書く"),
        },
        "apply" => stash_apply(places, rest),
        "pop" => {
            Verdict::rephrase("控えを消さないよう、`git stash pop` でなく `git stash apply` を使う")
        }
        flag if flag.starts_with('-') => {
            Verdict::rephrase("`git stash push -u -m <題>` の形で書く")
        }
        _ => Verdict::ask("控えた変更（stash）を消す"),
    }
}

/// `stash@{0}` の番号。
fn stash_number(text: &str) -> Option<usize> {
    let number = text.strip_prefix("stash@{")?.strip_suffix('}')?;
    // `+1` などは、git は日時として読む。
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// 自分のブランチで作った控えだけを戻してよい。
fn stash_apply(places: &Places, words: &[Word]) -> Verdict {
    let number = match words {
        [] => Some(0),
        [one] => stash_number(&one.text),
        _ => None,
    };
    let Some(number) = number else {
        return Verdict::rephrase("`git stash apply 'stash@{0}'` の形で書く");
    };
    // 控えはほかの作業フォルダと共有なので、待つ間に番号がずれる。
    if places.changed >= Changed::Moved {
        return Verdict::rephrase(SPLIT);
    }
    let own = places.tree.current_branch();
    if own.is_some_and(|own| places.tree.stashed_on(number, &own)) {
        Verdict::Write
    } else {
        Verdict::ask("ほかのブランチの控え（stash）を取り込む")
    }
}

/// `words` のうち、フォルダに当たるものの中の変更をまとめて扱ってよいか。
fn bulk(places: &Places, words: &[&Word], sweep: Sweep) -> Verdict {
    words
        .iter()
        .map(|word| {
            // 引用符の中の `*` は、git が下のフォルダまで広げる。
            if !word.glob
                && (word.text.contains(['*', '?', '[', '\\']) || word.text.starts_with(':'))
            {
                return Verdict::rephrase("まとめて扱う場所は、`*` を使わずに名前で書く");
            }
            places.each_dir(word, |dir| places.changes_ok(&places.resolve(dir), sweep))
        })
        .fold(Verdict::Read, Verdict::and)
}

fn add(places: &Places, words: &[Word]) -> Verdict {
    let args = match split(
        words,
        &Flags {
            short: "AuNv",
            long: &["all", "update", "intent-to-add", "verbose"],
            ..Flags::default()
        },
    ) {
        Ok(args) => args,
        Err(flag) if flag == "-f" || flag == "--force" => {
            return Verdict::ask("無視しているファイルを git に入れる");
        }
        Err(_) => return Verdict::rephrase("`git add` は `-A` かファイルの名前だけで書く"),
    };
    // まとめて入れるときは、秘密が混ざらないかを、実際に入るファイルの一覧で見る。場所を書かない `-A` と
    // `-u` は、下のフォルダにいても作業フォルダの全部を入れる。
    let sweep = if args.has(&["u", "update"]) {
        Sweep::Tracked
    } else {
        Sweep::Everything
    };
    let swept = if !args.rest.is_empty() {
        bulk(places, &args.rest, sweep)
    } else if args.has(&["A", "all", "u", "update"]) {
        places.changes_ok("", sweep)
    } else {
        Verdict::Read
    };
    args.rest
        .iter()
        .map(|word| {
            if !word.glob
                && (word.text.contains(['*', '?', '[', '\\']) || word.text.starts_with(':'))
            {
                return Verdict::rephrase("`git add` は `-A` かファイルの名前だけで書く");
            }
            places.read(word)
        })
        .fold(Verdict::Write, Verdict::and)
        .and(swept)
}

fn commit(places: &Places, words: &[Word]) -> Verdict {
    let args = match split(
        words,
        &Flags {
            short: "aqsv",
            text: true,
            short_value: "m",
            short_path: "F",
            long: &["all", "allow-empty", "no-edit", "quiet", "signoff", "amend"],
            long_value: &["message"],
            long_path: &["file"],
            ..Flags::default()
        },
    ) {
        Ok(args) => args,
        Err(flag) if flag == "--no-verify" || flag.contains('n') && !flag.starts_with("--") => {
            return Verdict::ask("commit の前の検査を飛ばす");
        }
        Err(flag) => {
            return Verdict::rephrase(format!(
                "`git commit` の旗 `{flag}` は Deck が知らない。`git commit -m '<文>'` の形で書く"
            ));
        }
    };
    if !on_work_branch(places) {
        return Verdict::ask(NOT_ON_BRANCH);
    }
    if args.has(&["amend"]) {
        return Verdict::rephrase("前の commit は書き換えず、新しい commit を足す");
    }
    if !args.has(&["m", "message", "F", "file", "no-edit"]) {
        return Verdict::rephrase("commit の文を `-m` で書く（エディタは開けない）");
    }
    let swept = if args.has(&["a", "all"]) {
        places.changes_ok("", Sweep::Tracked)
    } else {
        places
            .changes_ok("", Sweep::Staged)
            .and(bulk(places, &args.rest, Sweep::Tracked))
    };
    args.files
        .iter()
        .map(|word| places.read(word))
        .fold(Verdict::Write, Verdict::and)
        .and(revisions(places, &args))
        .and(swept)
}

fn push(places: &Places, list: &[&str]) -> Verdict {
    if list.contains(&"") {
        return Verdict::rephrase("空の語は書かない");
    }
    // `HEAD` は、動くときのブランチになる。
    if let Some(own) = places.tree.branch()
        && list.contains(&"HEAD")
        && list
            .iter()
            .all(|word| ["-u", "--set-upstream", "origin", "HEAD"].contains(word))
    {
        return Verdict::rephrase(format!(
            "`HEAD` でなくブランチの名前で `git push -u origin {own}` と書く"
        ));
    }
    if places
        .tree
        .branch()
        .is_some_and(|own| places.autonomy.is_base(own))
    {
        return Verdict::ask("PR の merge 先のブランチへ push する");
    }
    let Some(config) = places.tree.git_config() else {
        return Verdict::ask("git の設定を調べられない");
    };
    if config
        .iter()
        .any(|(key, value)| key == "push.followtags" && value != "false")
    {
        return Verdict::ask("push のときに、タグも一緒に送る設定になっている");
    }
    let names: Vec<&str> = list
        .iter()
        .copied()
        .filter(|word| !["-u", "--set-upstream"].contains(word))
        .collect();
    // 行き先まで書けば、設定に左右されない。
    if let (["origin", target], Some(own)) = (names.as_slice(), places.tree.branch())
        && *target == format!("{own}:{own}")
    {
        return Verdict::Write;
    }
    if is_own_branch_push(&format!("git push {}", list.join(" ")), places.tree) {
        // 名前だけの push の行き先は、設定しだいで develop や main になる。
        let moved = config.iter().any(|(key, value)| {
            key == "remote.origin.push"
                || key == "remote.origin.mirror"
                || (key == "push.default" && ["upstream", "tracking"].contains(&value.as_str()))
        });
        return match places.tree.branch() {
            Some(own) if moved => Verdict::rephrase(format!(
                "git の設定で行き先が変わりうるので、`git push -u origin {own}:{own}` と書く"
            )),
            _ => Verdict::Write,
        };
    }
    if let Some(own) = places.tree.branch()
        && names == ["origin", &format!("HEAD:{own}")]
    {
        return Verdict::rephrase(format!("`git push -u origin {own}` と書く"));
    }
    if list.iter().any(|word| {
        [
            "-q",
            "--quiet",
            "-v",
            "--verbose",
            "-n",
            "--dry-run",
            "--porcelain",
            "--progress",
        ]
        .contains(word)
    }) {
        return Verdict::rephrase("`git push` は、`-u` のほかの旗を付けずに書く");
    }
    let bare = list
        .iter()
        .all(|word| ["-u", "--set-upstream", "origin"].contains(word));
    match places.tree.branch() {
        Some(own) if bare => {
            Verdict::rephrase(format!("送り先を決めて `git push -u origin {own}` と書く"))
        }
        _ => Verdict::ask("作業ブランチのほかへ push するか、強制か削除の push をする"),
    }
}

/// ブランチかタグの名前だけ（`+`・`:` を含まない）。
fn plain_ref(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['-', '/', '.'])
        && !text.contains("..")
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
}

/// origin から取ってきてよいブランチの名前か。`pull/12/head`・`refs/…`・commit の番号は、ほかの人が
/// fork に書いたものも取ってくる。`tag v1` は、ほかの作業フォルダと共有するタグを作る。
fn is_fetchable(name: &str) -> bool {
    plain_ref(name)
        && !name.starts_with("pull/")
        && !name.starts_with("refs/")
        && name != "tag"
        && !(name.len() >= 40 && name.chars().all(|c| c.is_ascii_hexdigit()))
}

fn fetch(list: &[&str]) -> Verdict {
    let mut names = list.iter().filter(|word| !["-q", "--quiet"].contains(word));
    let ok = match names.next() {
        // 送り先は、設定しだいで origin でなくなる。
        None => false,
        Some(first) => *first == "origin" && names.all(|name| is_fetchable(name)),
    };
    if ok {
        Verdict::Write
    } else {
        Verdict::rephrase("`git fetch origin <ブランチ>` の形で書く")
    }
}

fn pull(places: &Places, list: &[&str]) -> Verdict {
    // どちらもないと、設定しだいで rebase になる。
    let decided = list
        .iter()
        .any(|word| ["--ff-only", "--no-rebase"].contains(word));
    let names: Vec<&str> = list
        .iter()
        .copied()
        .filter(|word| !["-q", "--ff-only", "--no-rebase", "--no-edit"].contains(word))
        .collect();
    match names.as_slice() {
        ["origin", branch] if decided && is_fetchable(branch) => {
            if on_work_branch(places) {
                Verdict::Write
            } else {
                Verdict::ask(NOT_ON_BRANCH)
            }
        }
        _ => Verdict::rephrase("`git pull --no-rebase origin <ブランチ>` の形で書く"),
    }
}

fn merge(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short: "q",
        short_value: "m",
        text: true,
        long: &["no-edit", "no-ff", "ff-only", "abort", "quiet", "continue"],
        ..Flags::default()
    };
    match split(words, &flags) {
        Ok(_) if !on_work_branch(places) => Verdict::ask(NOT_ON_BRANCH),
        Ok(args) if args.has(&["abort"]) => Verdict::ask(ABORT),
        // もう `git add` してあるものが、そのまま commit に入る。
        Ok(args) if args.has(&["continue"]) => {
            Verdict::Write.and(places.changes_ok("", Sweep::Staged))
        }
        Ok(_) if !fetches_plainly(places) => Verdict::ask(ODD_FETCH),
        Ok(args)
            if !args.rest.is_empty()
                && args
                    .rest
                    .iter()
                    .all(|word| word.text.strip_prefix("origin/").is_some_and(plain_ref)) =>
        {
            Verdict::Write
        }
        _ => Verdict::rephrase("`git merge --no-edit origin/<ブランチ>` の形で書く"),
    }
}

/// `gh … list` など。`-c` と `-w` は、`gh run list` でだけ値を取る。
const GH_LIST: Flags = Flags {
    short: "",
    ..GH_READ
};
const GH_RUN_LIST: Flags = Flags {
    short_value: "RLqsbcwue",
    ..GH_LIST
};

const GH_READ: Flags = Flags {
    short: "c",
    short_value: "RLqsBHAlSjb",
    short_inline: "",
    short_path: "",
    drops_equals: true,
    text: false,
    number: false,
    long: &[
        "comments",
        "log",
        "log-failed",
        "name-only",
        "patch",
        "required",
        "exit-status",
        "verbose",
        "draft",
        "watch",
        "fail-fast",
    ],
    long_inline: &["color"],
    long_value: &[
        "json",
        "jq",
        "limit",
        "repo",
        "state",
        "label",
        "base",
        "head",
        "search",
        "author",
        "assignee",
        "workflow",
        "branch",
        "status",
        "event",
        "commit",
        "job",
        "milestone",
    ],
    long_path: &[],
};

pub(super) fn gh(places: &Places, words: &[Word]) -> Verdict {
    let list = texts(words);
    // gh も、今いる場所の git の設定から、送り先のリポジトリを決める。
    if !places.tree.owns_git_at(&places.cwd) {
        return Verdict::ask("別の git のフォルダの中で gh を動かす");
    }
    match list.as_slice() {
        ["api", ..] => gh_api(places, &words[1..]),
        ["pr", "view" | "list" | "diff" | "checks" | "status", ..]
        | ["issue", "view" | "list" | "status", ..]
        | ["run", "view" | "list", ..]
        | ["repo", "view", ..]
        | ["label" | "release" | "workflow", "list", ..] => match split(
            &words[2..],
            if ["view", "status"].contains(&list[1]) {
                &GH_READ
            } else if list[..2] == ["run", "list"] {
                &GH_RUN_LIST
            } else {
                &GH_LIST
            },
        ) {
            Ok(args) if !jq_ok(&args) => Verdict::rephrase("`--jq` で環境変数は読めない"),
            // 番号や手順の名前は、そのまま API の道のりになる。
            Ok(args) if list[0] == "run" && !run_names_ok(&args) => {
                Verdict::rephrase("`gh run` の番号は数字だけ、`-w` は `ci.yml` のような名前で書く")
            }
            // gh は検索の語をかっこで包み、`repo:` を付ける。かっこや `OR` で、その外に出られる。
            Ok(args) if !search_ok(&args) => {
                Verdict::rephrase("`gh` の検索に、かっこ・`OR`・（ほかの旗では）引用符は使えない")
            }
            // 検索の語で、ほかのリポジトリを指せる。
            Ok(args)
                if args
                    .values
                    .iter()
                    .filter(|(name, _)| !["q", "jq", "json"].contains(&name.as_str()))
                    .any(|(_, query)| {
                        let query = query.to_ascii_lowercase();
                        ["repo:", "org:", "user:", "owner:"]
                            .iter()
                            .any(|scope| query.contains(scope))
                    }) =>
            {
                Verdict::ask(OTHER_REPO)
            }
            Ok(args) if !repo_decided(places, &args) => name_repo(places),
            Ok(args) if !names_own_repo(places, &args, list[0] == "repo") => {
                Verdict::ask(OTHER_REPO)
            }
            Ok(_) => Verdict::Read,
            Err(flag) => Verdict::rephrase(format!(
                "`gh` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
            )),
        },
        // 終わるまで待つだけ。
        ["run", "watch", id] | ["run", "watch", id, "--exit-status"]
            if id.chars().all(|c| c.is_ascii_digit()) && gh_uses_origin(places) =>
        {
            Verdict::Read
        }
        ["run", "watch"] => {
            Verdict::rephrase("`gh run list` で番号を見て、`gh run watch <番号>` と書く")
        }
        ["auth", "status", ..] => Verdict::rephrase("要らない。`gh pr view` などをそのまま使う"),
        ["pr", "create", ..] => pr_create(places, &words[2..]),
        ["pr", "edit", ..] => pr_edit(places, &words[2..]),
        ["pr", "merge" | "ready" | "review" | "close" | "reopen", ..] => {
            Verdict::ask("PR を先へ進めるか、閉じる")
        }
        ["pr" | "issue", "comment", ..] => Verdict::ask("GitHub にコメントを書く"),
        _ => Verdict::ask("GitHub に書き込むか、Deck が知らない gh の命令"),
    }
}

/// `gh run` に渡した番号が数字だけで、ほかの値が道のりを変えないか。
fn run_names_ok(args: &Args) -> bool {
    let number = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    args.rest.iter().all(|word| number(&word.text))
        && args.values.iter().all(|(name, value)| match name.as_str() {
            "j" | "job" => number(value),
            "w" | "workflow" => !value.contains(['/', '%', '?', '#']),
            _ => true,
        })
}

/// 検索の語と、絞り込みの旗の値が、検索の式を変えないか。
fn search_ok(args: &Args) -> bool {
    args.values.iter().all(|(name, value)| match name.as_str() {
        "S" | "search" => {
            !value.contains(['(', ')'])
                && !value.split_whitespace().any(|word| word == "OR")
                // 数が合わないと、ほかの旗の値が引用符の外に出る。
                && value.matches('"').count() % 2 == 0
        }
        "q" | "jq" | "json" => true,
        _ => !value.contains(['"', '(', ')']),
    })
}

fn jq_ok(args: &Args) -> bool {
    args.values
        .iter()
        .filter(|(name, _)| name == "q" || name == "jq")
        .all(|(_, program)| jq_program_ok(program))
}

/// gh が、送り先を origin と決めるか。`upstream` か `github` という名前の送り先か、gh が覚えた送り先
/// （`gh-resolved`）があると、origin より先に使う。
fn gh_uses_origin(places: &Places) -> bool {
    places.tree.git_config().is_some_and(|config| {
        let github = config
            .iter()
            .any(|(key, value)| key == "remote.origin.url" && value.contains("github.com"));
        !config.iter().any(|(key, _)| {
            key.starts_with("remote.upstream.")
                || key.starts_with("remote.github.")
                || key.ends_with(".gh-resolved")
                // origin が GitHub でなければ、ほかの送り先を使う。
                || (!github && key.starts_with("remote.") && !key.starts_with("remote.origin."))
        })
    })
}

/// 送り先のリポジトリが、書いてあるか、origin に決まるか。
fn repo_decided(places: &Places, args: &Args) -> bool {
    args.has(&["R", "repo"]) || gh_uses_origin(places)
}

fn name_repo(places: &Places) -> Verdict {
    match places.tree.origin_repo() {
        Some(repo) => Verdict::rephrase(format!(
            "送り先が2つ以上あるので、`--repo {repo}` を付けて書く"
        )),
        None => Verdict::ask(OTHER_REPO),
    }
}

/// gh が、今のブランチの PR を、ブランチの名前のとおりに探すか。`push.default` しだいで、取り込み元
/// （`develop` など）のブランチの PR を指す。
fn pr_follows_branch(places: &Places) -> bool {
    // 取り込み元が origin でなければ、fork の同じ名前のブランチの PR を指す。
    let remote = places
        .tree
        .current_branch()
        .map(|now| format!("branch.{}.remote", now.to_ascii_lowercase()));
    places.tree.git_config().is_some_and(|config| {
        !config.iter().any(|(key, value)| {
            (key == "push.default" && ["upstream", "tracking"].contains(&value.as_str()))
                || (Some(key) == remote.as_ref() && value != "origin")
                || ["remote.origin.push", "remote.pushdefault"].contains(&key.as_str())
                || (key.starts_with("branch.") && key.ends_with(".pushremote"))
                || (key.starts_with("branch.")
                    && key.ends_with(".merge")
                    && !value.starts_with("refs/heads/"))
        })
    })
}

const OTHER_REPO: &str = "この作業のほかのリポジトリか、アカウントの情報を GitHub から読む";

/// 作業フォルダの origin のリポジトリか。gh のアカウントは非公開のほかのリポジトリも読めるので、読んだものが
/// この作業の PR などに混ざらないよう、ほかは聞く。
fn is_own_repo(places: &Places, repo: &str) -> bool {
    (repo == "{owner}/{repo}" && gh_uses_origin(places))
        || places.tree.origin_repo() == Some(repo.to_ascii_lowercase())
}

/// `--repo` と、URL や `owner/name` で書いたものが、どれもこの作業のリポジトリか。
fn names_own_repo(places: &Places, args: &Args, rest_is_repo: bool) -> bool {
    let named = args
        .value(&["R", "repo"])
        .is_none_or(|repo| is_own_repo(places, repo));
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    // 知っている形だけ。gh は `http:/other/private/issues/1` のような崩れた URL も、その先のリポジトリとして
    // 読む。
    named
        && args.rest.iter().all(|word| {
            let text = word.text.as_str();
            if rest_is_repo {
                return text.split('/').count() == 2 && is_own_repo(places, text);
            }
            if let Some(path) = text.strip_prefix("https://github.com/") {
                let parts: Vec<&str> = path.split('/').collect();
                return matches!(
                    parts.as_slice(),
                    [owner, name, "pull" | "issues", id]
                        if number(id) && is_own_repo(places, &format!("{owner}/{name}"))
                );
            }
            number(text.strip_prefix('#').unwrap_or(text)) || plain_ref(text)
        })
}

/// `gh api` の読み取り（GET）だけ。値を渡す旗（`-f`・`-F`・`--input`）があると POST になる。
fn gh_api(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short_value: "qHX",
        drops_equals: true,
        long: &["paginate", "slurp"],
        long_value: &["jq", "header", "method"],
        ..Flags::default()
    };
    let args = match split(words, &flags) {
        Ok(args) => args,
        Err(_) => return Verdict::ask("GitHub の API に書き込む"),
    };
    let get = args
        .value(&["X", "method"])
        .is_none_or(|method| method == "GET");
    let headers = args
        .values
        .iter()
        .filter(|(name, _)| name == "H" || name == "header")
        .all(|(_, value)| {
            let name = value.split(':').next().unwrap_or_default();
            ["accept", "x-github-api-version"].contains(&name.to_ascii_lowercase().as_str())
        });
    match args.rest.as_slice() {
        [path]
            if get
                && headers
                && !path.glob
                && !path.text.contains('#')
                && !path.text.contains("graphql")
                && !path.text.contains("://") =>
        {
            let mut parts = path.text.trim_start_matches('/').splitn(4, '/');
            let own = parts.next() == Some("repos")
                && parts.next().zip(parts.next()).is_some_and(|(owner, name)| {
                    let name = name.split('?').next().unwrap_or_default();
                    is_own_repo(places, &format!("{owner}/{name}"))
                })
                && !has_dots(&path.text)
                && !path.text.contains('%');
            if !own {
                Verdict::ask(OTHER_REPO)
            } else if path.text.trim_matches('/').split('/').count() == 3 {
                Verdict::rephrase("リポジトリの情報は `gh repo view --json <欄>` で読む")
            } else if !readable_api(&path.text) {
                Verdict::ask("リポジトリの設定か、秘密の入りうる情報を GitHub から読む")
            } else if is_secret(path.text.split('?').next().unwrap_or_default()) {
                Verdict::ask(SECRET)
            } else if jq_ok(&args) {
                Verdict::Read
            } else {
                Verdict::rephrase("`--jq` で環境変数は読めない")
            }
        }
        _ => Verdict::ask("GitHub の API に書き込む"),
    }
}

/// リポジトリの中の、コードと作業の情報の API か（`secret-scanning` や設定のものは受けない）。
fn readable_api(path: &str) -> bool {
    const KNOWN: [&str; 16] = [
        "branches",
        "check-runs",
        "commits",
        "compare",
        "contents",
        "git",
        "issues",
        "labels",
        "languages",
        "milestones",
        "pulls",
        "readme",
        "releases",
        "statuses",
        "tags",
        "topics",
    ];
    let path = path.split('?').next().unwrap_or_default();
    let mut parts = path.trim_start_matches('/').split('/').skip(3);
    match parts.next().unwrap_or_default() {
        "actions" => parts
            .next()
            .is_some_and(|kind| ["runs", "jobs", "workflows"].contains(&kind)),
        // `compare/main...<ほかの人>:<ブランチ>` は、ほかのリポジトリも読む。
        "compare" => !path.contains(':'),
        kind => KNOWN.contains(&kind) && !path.contains("/protection"),
    }
}

fn pr_create(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short: "df",
        text: true,
        short_value: "tbBHR",
        drops_equals: true,
        short_path: "F",
        long: &["draft", "fill", "fill-first", "fill-verbose"],
        long_value: &["title", "body", "base", "head", "repo"],
        long_path: &["body-file"],
        ..Flags::default()
    };
    let args = match split(words, &flags) {
        Ok(args) => args,
        Err(flag) => {
            return Verdict::ask(format!("PR に、本文と題のほかのもの（`{flag}`）を付ける"));
        }
    };
    if !repo_decided(places, &args) {
        return name_repo(places);
    }
    if !names_own_repo(places, &args, false) {
        return Verdict::ask("ほかのリポジトリに PR を作る");
    }
    let base = args.value(&["B", "base"]);
    let Some(expected) = places.autonomy.pr_base.as_deref() else {
        return Verdict::ask("PR を作る（merge 先が Deck の設定にない）");
    };
    match base {
        None => {
            return Verdict::rephrase(format!("PR の merge 先を `--base {expected}` で書く"));
        }
        Some(base) if base != expected => {
            return Verdict::ask(format!("`{expected}` のほかへの PR を作る"));
        }
        Some(_) => {}
    }
    if !args.has(&["d", "draft"]) {
        return Verdict::rephrase("PR は `--draft` を付けて作る");
    }
    let own = places.tree.branch();
    let head_ok = match args.value(&["H", "head"]) {
        Some(head) => own == Some(head),
        None => on_work_branch(places) && pr_follows_branch(places),
    };
    if !head_ok {
        return Verdict::ask("作業ブランチのほかから PR を作る");
    }
    args.files
        .iter()
        .map(|word| places.read(word))
        .fold(Verdict::Write, Verdict::and)
}

/// 今のブランチの PR の題と本文だけ。番号を書くと、ほかの PR も書き換えられる。
fn pr_edit(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short_value: "tb",
        text: true,
        drops_equals: true,
        short_path: "F",
        long_value: &["title", "body"],
        long_path: &["body-file"],
        ..Flags::default()
    };
    match split(words, &flags) {
        Ok(args) if !args.rest.is_empty() => Verdict::rephrase(
            "番号を書かずに `gh pr edit --body-file <ファイル>` とする（今のブランチの PR が直る）",
        ),
        // `--repo` を付けると番号が要り、番号からはどの PR か分からない。
        Ok(_) if !gh_uses_origin(places) => {
            Verdict::ask("送り先が2つ以上あるのに、PR を書き換える")
        }
        Ok(args) if on_work_branch(places) && pr_follows_branch(places) => args
            .files
            .iter()
            .map(|word| places.read(word))
            .fold(Verdict::Write, Verdict::and),
        Ok(_) => Verdict::ask("作業ブランチのほかの PR を書き換える"),
        Err(flag) => Verdict::ask(format!("PR の、本文と題のほかのもの（`{flag}`）を変える")),
    }
}
