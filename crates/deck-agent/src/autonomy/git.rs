//! git と gh の判定。
//!
//! 作業ブランチへの commit と push、設定した merge 先への Draft PR までを許す。ほかのブランチ・履歴の
//! 書き換え・削除・設定・PR を先へ進める操作は聞く。未コミットの変更を捨てる操作は、控えを残す書き方に
//! 言い直させる。

use super::Verdict;
use super::args::{Args, Flags, Places, SECRET, has_dots, is_secret, plain, split};
use super::commands::{glob_filter_ok, jq_program_ok};
use super::shell::Word;
use crate::is_own_branch_name;
use crate::risk::is_own_branch_push;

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
        Some(own) => own == now,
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
    if word.glob || text.starts_with('/') {
        return places.read(word);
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
    // 今あるファイルなら、リンクの先まで確かめる（`git diff` は、片方が外だと外のファイルの中身を出す）。
    if places.tree.on_disk(&places.resolve(text)).is_some() {
        return places.read(word);
    }
    Verdict::Read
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
    short_value: "nUSGL",
    short_path: "",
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
    long_value: &["max-count", "skip"],
    long_path: &[],
};

fn read_with(places: &Places, name: &str, words: &[Word], flags: &Flags) -> Verdict {
    match split(words, flags) {
        Ok(args) => revisions(places, &args),
        Err(flag) => Verdict::rephrase(format!(
            "`git {name}` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
        )),
    }
}

pub(super) fn git(places: &Places, words: &[Word]) -> Verdict {
    let words = match words {
        [pager, rest @ ..] if ["--no-pager", "-P"].contains(&pager.text.as_str()) => rest,
        _ => words,
    };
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
    match name {
        "status" => {
            const FLAGS: Flags = Flags {
                short: "sbvz",
                short_value: "u",
                short_path: "",
                number: false,
                long: &["short", "branch", "porcelain", "ignored", "long"],
                long_inline: &["porcelain", "untracked-files", "ignored"],
                long_value: &[],
                long_path: &[],
            };
            read_with(places, name, rest, &FLAGS)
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
                short: "nilvcwEFPIhHoqG",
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
                long_inline: &["format", "sort", "contains", "merged", "no-merged"],
                ..Flags::default()
            },
        ) {
            Ok(args) if args.rest.is_empty() || args.has(&["list", "merged", "no-merged"]) => {
                revisions(places, &args)
            }
            _ => Verdict::ask("ブランチを作る・移す・消す"),
        },
        "tag" => match list.as_slice() {
            [] | ["-l" | "--list", ..] if !list.iter().skip(1).any(|t| t.starts_with('-')) => {
                Verdict::Read
            }
            _ => Verdict::ask("タグを作る・移す・消す"),
        },
        "remote" => match list.as_slice() {
            [] | ["-v" | "--verbose"] => Verdict::Read,
            _ => Verdict::ask("git の送り先を変える"),
        },
        "worktree" => match list.as_slice() {
            ["list"] | ["list", "--porcelain"] => Verdict::Read,
            _ => Verdict::ask("ほかの作業フォルダを作る・消す"),
        },
        "reflog" => match list.as_slice() {
            [] | ["show"] => Verdict::Read,
            ["show", ..] | ["-n", ..] if !list.iter().any(|t| ["expire", "delete"].contains(t)) => {
                read_with(places, name, &rest[1..], &LOG)
            }
            _ => Verdict::ask("git の履歴の記録を消す"),
        },
        "config" => match list.as_slice() {
            ["--get", key]
                if !["url", "header", "helper", "password", "token"]
                    .iter()
                    .any(|part| key.to_ascii_lowercase().contains(part)) =>
            {
                Verdict::Read
            }
            _ => Verdict::ask("git の設定を変えるか、秘密の入りうる設定を読む"),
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
            Ok(args) if on_work_branch(places) => Verdict::Write.and(revisions(places, &args)),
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
            Ok(args) => written(places, &args),
            Err(_) => Verdict::ask("今あるファイルに上書きして移す"),
        },
        "clean" => Verdict::ask("追跡していないファイルをまとめて消す"),
        _ => Verdict::ask("Deck が知らない git の命令"),
    }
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

fn stash(places: &Places, words: &[Word]) -> Verdict {
    let Some((sub, rest)) = words.split_first() else {
        return Verdict::Write;
    };
    match sub.text.as_str() {
        "list" | "show" => read_with(places, "stash", rest, &LOG),
        "push" => match split(
            rest,
            &Flags {
                short: "uq",
                short_value: "m",
                long: &["include-untracked", "quiet", "staged", "keep-index"],
                long_value: &["message"],
                ..Flags::default()
            },
        ) {
            Ok(args) => Verdict::Write.and(revisions(places, &args)),
            Err(_) => Verdict::rephrase("`git stash push -m <題> -- <ファイル>` の形で書く"),
        },
        "apply" if rest.iter().all(|word| !word.text.starts_with('-')) => Verdict::Write,
        "pop" => {
            Verdict::rephrase("控えを消さないよう、`git stash pop` でなく `git stash apply` を使う")
        }
        _ => Verdict::ask("控えた変更（stash）を消す"),
    }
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
    // まとめて入れるときは、秘密が混ざらないかを、実際に入るファイルの一覧で見る。
    let whole = args.has(&["A", "all"]) && args.rest.is_empty();
    let loose = (whole && places.has_loose_secret("."))
        || args.rest.iter().any(|word| {
            places.hits_dir(word) && (word.glob || places.has_loose_secret(&word.text))
        });
    if loose {
        return Verdict::ask("無視していない秘密らしいファイルがあるのに、まとめて git に入れる");
    }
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
}

fn commit(places: &Places, words: &[Word]) -> Verdict {
    let args = match split(
        words,
        &Flags {
            short: "aqsv",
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
    args.files
        .iter()
        .map(|word| places.read(word))
        .fold(Verdict::Write, Verdict::and)
        .and(revisions(places, &args))
}

fn push(places: &Places, list: &[&str]) -> Verdict {
    if is_own_branch_push(&format!("git push {}", list.join(" ")), places.tree) {
        return Verdict::Write;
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

fn fetch(list: &[&str]) -> Verdict {
    let mut names = list
        .iter()
        .filter(|word| !["-q", "--quiet", "-p", "--prune"].contains(word));
    let ok = match names.next() {
        None => true,
        Some(first) => *first == "origin" && names.all(|name| plain_ref(name)),
    };
    if ok {
        Verdict::Write
    } else {
        Verdict::rephrase("`git fetch origin <ブランチ>` の形で書く")
    }
}

fn pull(places: &Places, list: &[&str]) -> Verdict {
    let names: Vec<&str> = list
        .iter()
        .copied()
        .filter(|word| !["-q", "--ff-only", "--no-rebase", "--no-edit"].contains(word))
        .collect();
    match names.as_slice() {
        ["origin", branch] if plain_ref(branch) => {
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
        long: &["no-edit", "no-ff", "ff-only", "abort", "quiet", "continue"],
        ..Flags::default()
    };
    match split(words, &flags) {
        Ok(_) if !on_work_branch(places) => Verdict::ask(NOT_ON_BRANCH),
        Ok(args) if args.rest.iter().all(|word| plain_ref(&word.text)) => Verdict::Write,
        _ => Verdict::rephrase("`git merge --no-edit origin/<ブランチ>` の形で書く"),
    }
}

const GH_READ: Flags = Flags {
    short: "c",
    short_value: "RLqtsBHAlSjb",
    short_path: "",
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
        "template",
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
    match list.as_slice() {
        ["api", ..] => gh_api(places, &words[1..]),
        ["pr", "view" | "list" | "diff" | "checks" | "status", ..]
        | ["issue", "view" | "list" | "status", ..]
        | ["run", "view" | "list", ..]
        | ["repo", "view", ..]
        | ["label" | "release" | "workflow", "list", ..] => match split(&words[2..], &GH_READ) {
            Ok(args) if !jq_ok(&args) => Verdict::rephrase("`--jq` で環境変数は読めない"),
            // 検索の語で、ほかのリポジトリを指せる。
            Ok(args)
                if args.value(&["S", "search"]).is_some_and(|query| {
                    let query = query.to_ascii_lowercase();
                    ["repo:", "org:", "user:", "owner:"]
                        .iter()
                        .any(|scope| query.contains(scope))
                }) =>
            {
                Verdict::ask(OTHER_REPO)
            }
            Ok(args) if !names_own_repo(places, &args, list[0] == "repo") => {
                Verdict::ask(OTHER_REPO)
            }
            Ok(_) => Verdict::Read,
            Err(flag) => Verdict::rephrase(format!(
                "`gh` の旗 `{flag}` は Deck が知らない。旗を減らして書き直す"
            )),
        },
        ["pr", "create", ..] => pr_create(places, &words[2..]),
        ["pr", "edit", ..] => pr_edit(places, &words[2..]),
        ["pr", "merge" | "ready" | "review" | "close" | "reopen", ..] => {
            Verdict::ask("PR を先へ進めるか、閉じる")
        }
        ["pr" | "issue", "comment", ..] => Verdict::ask("GitHub にコメントを書く"),
        _ => Verdict::ask("GitHub に書き込むか、Deck が知らない gh の命令"),
    }
}

fn jq_ok(args: &Args) -> bool {
    args.values
        .iter()
        .filter(|(name, _)| name == "q" || name == "jq")
        .all(|(_, program)| jq_program_ok(program))
}

const OTHER_REPO: &str = "この作業のほかのリポジトリか、アカウントの情報を GitHub から読む";

/// 作業フォルダの origin のリポジトリか。gh のアカウントは非公開のほかのリポジトリも読めるので、読んだものが
/// この作業の PR などに混ざらないよう、ほかは聞く。
fn is_own_repo(places: &Places, repo: &str) -> bool {
    repo == "{owner}/{repo}" || places.tree.origin_repo() == Some(repo.to_ascii_lowercase())
}

/// `--repo` と、URL や `owner/name` で書いたものが、どれもこの作業のリポジトリか。
fn names_own_repo(places: &Places, args: &Args, rest_is_repo: bool) -> bool {
    let named = args
        .value(&["R", "repo"])
        .is_none_or(|repo| is_own_repo(places, repo));
    named
        && args.rest.iter().all(|word| {
            let text = word.text.as_str();
            let repo = match text.strip_prefix("https://github.com/") {
                Some(path) => path,
                None if text.contains("://") => return false,
                None => match text.split_once('#') {
                    Some((repo, _)) if !repo.is_empty() => repo,
                    _ if rest_is_repo => text,
                    _ => return true,
                },
            };
            let repo: Vec<&str> = repo.splitn(3, '/').take(2).collect();
            is_own_repo(places, &repo.join("/"))
        })
}

/// `gh api` の読み取り（GET）だけ。値を渡す旗（`-f`・`-F`・`--input`）があると POST になる。
fn gh_api(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short_value: "qHX",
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
            } else if jq_ok(&args) {
                Verdict::Read
            } else {
                Verdict::rephrase("`--jq` で環境変数は読めない")
            }
        }
        _ => Verdict::ask("GitHub の API に書き込む"),
    }
}

fn pr_create(places: &Places, words: &[Word]) -> Verdict {
    let flags = Flags {
        short: "df",
        short_value: "tbBH",
        short_path: "F",
        long: &["draft", "fill", "fill-first", "fill-verbose"],
        long_value: &["title", "body", "base", "head"],
        long_path: &["body-file"],
        ..Flags::default()
    };
    let args = match split(words, &flags) {
        Ok(args) => args,
        Err(flag) => {
            return Verdict::ask(format!("PR に、本文と題のほかのもの（`{flag}`）を付ける"));
        }
    };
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
        None => on_work_branch(places),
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
        short_path: "F",
        long_value: &["title", "body"],
        long_path: &["body-file"],
        ..Flags::default()
    };
    match split(words, &flags) {
        Ok(args) if !args.rest.is_empty() => Verdict::rephrase(
            "番号を書かずに `gh pr edit --body-file <ファイル>` とする（今のブランチの PR が直る）",
        ),
        Ok(args) if on_work_branch(places) => args
            .files
            .iter()
            .map(|word| places.read(word))
            .fold(Verdict::Write, Verdict::and),
        Ok(_) => Verdict::ask("作業ブランチのほかの PR を書き換える"),
        Err(flag) => Verdict::ask(format!("PR の、本文と題のほかのもの（`{flag}`）を変える")),
    }
}
