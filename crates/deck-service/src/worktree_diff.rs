//! 作業用の worktree の変更を読む（`GET /v2/sessions/{session}/diff`）。
//!
//! 起点のブランチとの分かれ目（`git merge-base`）から今の作業フォルダまでを `git diff <分かれ目>` で
//! 読み（ブランチに積んだコミットと、まだコミットしていない変更が1度に出る）、git が無視しない追跡して
//! いないファイルを `git ls-files --others --exclude-standard` で足す。
//!
//! # 守るもの（threat model）
//!
//! worktree の中身は、そこで動くエージェント（作業用のセッション）が自由に書き換えられる。worktree の
//! `.gitattributes` だけでなく、clone の `.git/config`・`.git/info/attributes`、worktree の
//! `config.worktree` も書ける。一方この読み取りは、利用者が画面の「変更」を開いたときに、サービスの
//! 権限（Deck の API のトークン、GitHub の資格、ほかの企画の worktree とデータ）で動く。エージェントが
//! 閉じ込められて（sandbox）いても、サービスに git を動かさせて設定に書いたコマンドを走らせれば、その
//! 閉じ込めの外でサービスとして好きなコマンドを動かせてしまう。開くだけでそうならないように、次を守る。
//!
//! - git が設定から外のコマンドを起こす口をふさぐ。
//!   - clean・smudge・process のフィルター（`filter.<名前>.*`）。`git diff` は作業フォルダのファイルを
//!     比べるときに clean を走らせる。要求ごとに、設定にある名前（`git config --get-regexp '^filter\.'`）と、
//!     `info/attributes`・一番上の `.gitattributes` が指す名前を集め、`-c filter.<名前>.clean=` などで
//!     空にする（`required=false` にして、空でも止まらないように）。
//!   - 属性の置き場所。`core.attributesFile=/dev/null`・`GIT_ATTR_NOSYSTEM=1`。git 2.40 からは
//!     `--attr-source=<空の tree>` で worktree の `.gitattributes` も読まない。
//!   - 差分の外の道具と textconv（`--no-ext-diff`・`--no-textconv`・`diff.external=`）、fsmonitor
//!     （`core.fsmonitor=false`）、取りに行くこと（部分 clone の無い物を取りに行かない
//!     `GIT_NO_LAZY_FETCH=1`・`protocol.allow=never`・`core.sshCommand=false`・`credential.helper=`）。
//!   - 呼んだ側の環境の `GIT_*` は全部消し、システムと利用者の設定も読まない（`GIT_CONFIG_NOSYSTEM=1`・
//!     `GIT_CONFIG_GLOBAL=/dev/null`）。worktree はサービスが自分で作るので、持ち主の確かめ
//!     （`safe.directory`）に利用者の設定は要らない。
//! - シェルを通さず、決まった引数で、その worktree（`-C`）の中だけで動かす。起点の名前は形を確かめて
//!   から渡す。読むだけで、索引の鍵も取らない（`GIT_OPTIONAL_LOCKS=0`）。
//! - 時間（要求ごとに [`REQUEST_TIMEOUT`]。どの `git` もその残りの中で動かす）と量で打ち切る。`git` は
//!   自分のプロセスグループで起こし、打ち切るときは孫ごと止める。
//! - 追跡していないファイルは、worktree から要素ごとに `O_NOFOLLOW` で開き直して読む（確かめたあとに
//!   途中を symlink に替えられても外へ出ない）。FIFO で止まらないよう `O_NONBLOCK` で開き、開いた
//!   ハンドルで普通のファイルと確かめたものだけを読む。
//! - 出力（パス・行の本文）は見せるデータとしてだけ扱う。git の stderr は応答に入れず、記録にだけ残す。
//!
//! 残るもの：名前を集めてから `git diff` が設定を読むまでの短い間に、新しい名前のフィルターとそれを
//! 指す属性を足されると防げない（git に「フィルターを全部使わない」設定がないため）。防ぎ切るには、空の
//! 設定を置いた別の `GIT_DIR` を作り、オブジェクト（`GIT_OBJECT_DIRECTORY`）と索引だけを借りて読む形に
//! する。
//!
//! 返す量は deck-api の上限（[`deck_api::MAX_DIFF_FILES`] など）で切って `truncated` で示す。
//!
//! 守りの設定を置いた `git`（[`prepare`] と [`Git`]）は、チェックポイント（[`crate::worktree_checkpoint`]）
//! も使う。チェックポイントは利用者の索引に触らないよう一時の索引で動かすので、[`Git::with_index`] だけが
//! `GIT_INDEX_FILE` を置ける（ほかの `GIT_*` は今までどおり全部消す）。

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use deck_api::{
    DiffFile, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, MAX_DIFF_FILES,
    MAX_DIFF_LINE_CHARS, MAX_DIFF_LINES_PER_FILE, MAX_DIFF_TOTAL_BYTES, MAX_DIFF_TOTAL_LINES,
};

/// 1つの要求で `git` を動かしてよい時間の合計。
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `git version` を待つ時間（プロセスで1回だけ）。
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// `git` の出力を読む量の上限。超えたら読むのをやめ、`git` を止める。
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// stderr を読む量の上限（記録に残す分）。
const MAX_STDERR_BYTES: u64 = 16 * 1024;
/// 追跡していないファイル1つを読む量の上限。超えたファイルは頭だけを出す。
pub(crate) const MAX_UNTRACKED_BYTES: u64 = 512 * 1024;
/// フィルターの名前を探す属性のファイルを読む量の上限。
const MAX_ATTRIBUTES_BYTES: u64 = 64 * 1024;
/// バイナリかどうかを見る頭の大きさ（git と同じ）。
pub(crate) const BINARY_PROBE_BYTES: usize = 8_000;
/// 1行ごとに、本文のほかに応答で増える大きさ（JSON の枠・種類・行番号）の見積もり。
const LINE_OVERHEAD: usize = 48;
/// 空の tree（SHA-1 と SHA-256）。git は オブジェクトが無くても知っている。
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// どの `git` にも渡す設定（`-c`）。外のコマンドを起こす口をふさぎ、出力の形を決める。
const SAFE_CONFIG: &[&str] = &[
    "core.quotepath=false",
    "core.fsmonitor=false",
    "core.attributesFile=/dev/null",
    "core.hooksPath=/dev/null",
    "core.sshCommand=false",
    "core.pager=cat",
    "core.untrackedCache=false",
    "credential.helper=",
    "protocol.allow=never",
    "submodule.recurse=false",
    "color.ui=false",
    "diff.external=",
    "diff.noprefix=false",
    "diff.mnemonicPrefix=false",
    "diff.relative=false",
];

/// `git` の環境。呼んだ側の `GIT_*` は全部消してから、これだけを置く。
const SAFE_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_PAGER", "cat"),
];

/// 読んだ変更。
#[derive(Debug, Default)]
pub(crate) struct WorktreeDiff {
    /// 比べた起点（`origin/develop` など）。
    pub base: Option<String>,
    /// 起点との分かれ目（短い形）。
    pub merge_base: Option<String>,
    pub branch: Option<String>,
    pub files: Vec<DiffFile>,
    pub omitted_files: u32,
    pub truncated: bool,
}

/// 読めなかったわけ。`shown` は応答に出す決まった文、`detail` は記録にだけ残す（git の stderr など）。
#[derive(Debug)]
pub(crate) struct ReadError {
    pub shown: &'static str,
    pub detail: String,
}

impl ReadError {
    pub(crate) fn git(detail: impl Into<String>) -> Self {
        Self {
            shown: "git で変更を読めなかった",
            detail: detail.into(),
        }
    }
}

/// 返す量の上限。試験では小さくする。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub files: u32,
    pub lines_per_file: u32,
    pub total_lines: u32,
    pub total_bytes: usize,
    pub line_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            files: MAX_DIFF_FILES,
            lines_per_file: MAX_DIFF_LINES_PER_FILE,
            total_lines: MAX_DIFF_TOTAL_LINES,
            total_bytes: MAX_DIFF_TOTAL_BYTES as usize,
            line_chars: MAX_DIFF_LINE_CHARS as usize,
        }
    }
}

/// `dir`（worktree の一番上）の変更を読む。`bases` は起点の候補（`origin/develop` など）で、あるものの
/// うち、分かれ目が `HEAD` に一番近いもの（同じなら先のもの）を使う。どれもなければ `HEAD` と比べる。
pub(crate) fn read(
    dir: &Path,
    bases: &[String],
    limits: Limits,
) -> Result<WorktreeDiff, ReadError> {
    let Prepared { git, root } = prepare(dir, Instant::now() + REQUEST_TIMEOUT)?;

    let branch = git
        .text(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    let mut out = WorktreeDiff {
        branch,
        ..WorktreeDiff::default()
    };
    let mut since = "HEAD".to_string();
    if let Some(picked) = pick_base(&git, bases)? {
        out.base = Some(picked.shown);
        out.merge_base = Some(picked.merge_base.chars().take(12).collect());
        since = picked.merge_base;
    }

    let mut budget = Budget::new(limits);
    out.files = diff_files(&git, &[&since], &mut budget)?;

    let untracked = git.run(&["ls-files", "--others", "--exclude-standard", "-z", "--"])?;
    if !untracked.ok() && !untracked.cut {
        return Err(ReadError::git(format!(
            "git ls-files: {}",
            untracked.stderr.trim()
        )));
    }
    if untracked.cut {
        budget.truncated = true;
    }
    let mut names: Vec<&[u8]> = untracked
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    // 読み切らなかった最後の名前は途中で切れているので使わない。
    if untracked.cut {
        names.pop();
    }
    for name in names {
        let name = String::from_utf8_lossy(name).into_owned();
        if !budget.take_file() {
            continue;
        }
        if let Some(file) = untracked_file(&root, &name, &mut budget) {
            out.files.push(file);
        }
    }
    out.omitted_files = budget.omitted_files;
    out.truncated = budget.truncated;
    Ok(out)
}

/// `git diff <revs>` を読んで、上限（`budget`）で切ったファイルの一覧にする。`revs` はコミットか tree を
/// 1つ（作業フォルダと比べる）か2つ（その2つを比べる）。
pub(crate) fn diff_files(
    git: &Git<'_>,
    revs: &[&str],
    budget: &mut Budget,
) -> Result<Vec<DiffFile>, ReadError> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--find-renames",
        "--submodule=short",
        "--ignore-submodules=dirty",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--unified=3",
    ];
    args.extend_from_slice(revs);
    args.push("--");
    let diff = git.run(&args)?;
    if !diff.ok() && !diff.cut {
        return Err(ReadError::git(format!("git diff: {}", diff.stderr.trim())));
    }
    let files = parse(complete_lines(&diff.stdout, diff.cut), budget);
    if diff.cut {
        budget.truncated = true;
    }
    Ok(files)
}

/// 守りの設定を置いた、1つの要求の `git` と、worktree の一番上のハンドル。
pub(crate) struct Prepared<'a> {
    pub git: Git<'a>,
    pub root: Root,
}

/// `dir` が worktree の一番上であることを確かめ、フィルターを空にする設定（[`Git::extra`]）を置いた `git`
/// を作る。どの `git` も `deadline` までに終わらせる。
pub(crate) fn prepare(dir: &Path, deadline: Instant) -> Result<Prepared<'_>, ReadError> {
    let version = git_version();
    let attr_source = version.is_some_and(|version| version >= (2, 40));
    let mut git = Git {
        dir,
        deadline,
        step: None,
        extra: Vec::new(),
        index: None,
        objects: None,
        git_dir: None,
    };
    let mut ask = vec!["rev-parse", "--show-toplevel", "--git-common-dir"];
    if attr_source {
        ask.push("--show-object-format");
    }
    let found = git.text(&ask)?;
    let mut found = found.lines();
    let top = found.next().unwrap_or_default();
    let common_dir = dir.join(found.next().unwrap_or_default());
    let object_format = found.next().unwrap_or("sha1");
    let same = match (fs::canonicalize(top), fs::canonicalize(dir)) {
        (Ok(top), Ok(dir)) => top == dir,
        _ => false,
    };
    if !same {
        return Err(ReadError {
            shown: "作業フォルダが worktree の一番上ではない",
            detail: format!("{} の一番上は {top}", dir.display()),
        });
    }
    let canonical_dir = fs::canonicalize(dir).map_err(|error| ReadError::git(error.to_string()))?;
    let root = Root::at(&canonical_dir).map_err(|error| ReadError::git(error.to_string()))?;

    // フィルターを空にする。ここから先の `git` は、全部この設定で動かす。
    let mut names = configured_filters(&git)?;
    if let Ok(common) = Root::at(&common_dir) {
        names.extend(attribute_filters(&common, &["info", "attributes"]));
    }
    names.extend(attribute_filters(&root, &[".gitattributes"]));
    names.sort();
    names.dedup();
    for name in &names {
        if name.contains(['=', '\n', '\0']) {
            return Err(ReadError {
                shown: "扱えない名前のフィルターが設定にあるので、変更を読まない",
                detail: format!("filter.{name:?}"),
            });
        }
        for (key, value) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            git.extra.push("-c".into());
            git.extra.push(format!("filter.{name}.{key}={value}"));
        }
    }
    if attr_source {
        git.extra.push(empty_attributes(object_format));
    }

    Ok(Prepared { git, root })
}

/// 選んだ起点。
pub(crate) struct Picked {
    /// 見せる名前（`origin/HEAD` は指している先の名前）。
    pub shown: String,
    pub merge_base: String,
}

/// 起点の候補のうち、ある（`refs/remotes/` の）もので、`HEAD` に一番近いものを選ぶ。近さは、`HEAD` に
/// あって候補に無いコミットの数（分かれ目から `HEAD` までの数）。同じなら `bases` の先のもの。
pub(crate) fn pick_base(git: &Git<'_>, bases: &[String]) -> Result<Option<Picked>, ReadError> {
    let refs = git.run(&[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)",
        "refs/remotes/",
    ])?;
    if !refs.ok() {
        return Err(ReadError::git(format!(
            "git for-each-ref: {}",
            refs.stderr.trim()
        )));
    }
    let refs = String::from_utf8_lossy(&refs.stdout);
    let known: Vec<(&str, &str, &str)> = refs
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\0');
            Some((parts.next()?, parts.next()?, parts.next().unwrap_or("")))
        })
        .collect();
    // (近さ, 候補の順, 見せる名前, コミット)。同じコミットを指す候補は先のものだけ。
    let mut candidates: Vec<(u64, usize, String, String)> = Vec::new();
    for (order, base) in bases.iter().filter(|base| safe_ref(base)).enumerate() {
        let full = format!("refs/remotes/{base}");
        let Some((_, sha, symref)) = known.iter().find(|(name, _, _)| *name == full) else {
            continue;
        };
        if !is_sha(sha) || candidates.iter().any(|(_, _, _, known)| known == sha) {
            continue;
        }
        let Ok(ahead) = git.text(&["rev-list", "--count", "HEAD", &format!("^{sha}")]) else {
            continue;
        };
        let Ok(ahead) = ahead.trim().parse::<u64>() else {
            continue;
        };
        let shown = symref
            .strip_prefix("refs/remotes/")
            .filter(|name| !name.is_empty())
            .unwrap_or(base)
            .to_string();
        candidates.push((ahead, order, shown, sha.to_string()));
    }
    candidates.sort_by_key(|a| (a.0, a.1));
    // 分かれ目が求まらなければ（履歴がつながらないなど）、次に近いものを見る。
    for (_, _, shown, sha) in candidates {
        let Ok(merge_base) = git.text(&["merge-base", &sha, "HEAD"]) else {
            continue;
        };
        let merge_base = merge_base.trim();
        if is_sha(merge_base) {
            return Ok(Some(Picked {
                shown,
                merge_base: merge_base.to_string(),
            }));
        }
    }
    Ok(None)
}

/// 設定にあるフィルターの名前（`filter.<名前>.<鍵>` の `<名前>`）。
fn configured_filters(git: &Git<'_>) -> Result<Vec<String>, ReadError> {
    let out = git.run(&["config", "-z", "--name-only", "--get-regexp", r"^filter\."])?;
    // 1 は「ひとつも無い」。
    let none = out.code() == Some(1) && out.stdout.is_empty();
    if out.cut || (!out.ok() && !none) {
        return Err(ReadError::git(format!("git config: {}", out.stderr.trim())));
    }
    let mut names = Vec::new();
    for entry in out.stdout.split(|byte| *byte == 0) {
        let entry = entry.strip_suffix(b"\n").unwrap_or(entry);
        let Some(rest) = entry.strip_prefix(b"filter.") else {
            continue;
        };
        let Some(dot) = rest.iter().rposition(|byte| *byte == b'.') else {
            continue;
        };
        // UTF-8 でない名前は `-c` で正しく渡せないので、読まない。
        let Ok(name) = std::str::from_utf8(&rest[..dot]) else {
            return Err(ReadError {
                shown: "扱えない名前のフィルターが設定にあるので、変更を読まない",
                detail: String::from_utf8_lossy(entry).into_owned(),
            });
        };
        names.push(name.to_string());
    }
    Ok(names)
}

/// 属性のファイルが指すフィルターの名前（`filter=<名前>`）。読めなければ空。
fn attribute_filters(root: &Root, parts: &[&str]) -> Vec<String> {
    let Opened::File(file, _) = root.open(parts) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_ATTRIBUTES_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Vec::new();
    }
    named_filters(&bytes)
}

/// 属性の文が指すフィルターの名前。
pub(crate) fn named_filters(attributes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(attributes)
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
        .filter_map(|token| token.strip_prefix("filter="))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// 起点の名前として受けるもの（`origin/develop` など）。引数に見えるもの、`..` を含むものは受けない。
fn safe_ref(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

pub(crate) fn is_sha(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 読み切らなかった出力は、途中で切れた最後の行を落とす。
fn complete_lines(out: &[u8], cut: bool) -> &[u8] {
    if !cut {
        return out;
    }
    match out.iter().rposition(|byte| *byte == b'\n') {
        Some(end) => &out[..=end],
        None => &[],
    }
}

/// 残りの量。
pub(crate) struct Budget {
    limits: Limits,
    files: u32,
    lines: u32,
    bytes: usize,
    pub(crate) omitted_files: u32,
    pub(crate) truncated: bool,
    /// 全体の行の数か大きさの上限に達した。これより後のファイルは行を出さない。
    pub(crate) exhausted: bool,
}

impl Budget {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            files: 0,
            lines: 0,
            bytes: 0,
            omitted_files: 0,
            truncated: false,
            exhausted: false,
        }
    }

    /// ファイルを1つ並べてよいか。上限を超えたら数えて `false`。
    fn take_file(&mut self) -> bool {
        if self.files >= self.limits.files {
            self.omitted_files += 1;
            self.truncated = true;
            return false;
        }
        self.files += 1;
        true
    }

    /// 行を1つ足してよいか。足すなら、本文と1行の枠の大きさを数える。
    fn take_line(&mut self, shown: u32, text: &str) -> bool {
        if shown >= self.limits.lines_per_file {
            self.truncated = true;
            return false;
        }
        let size = text.len() + LINE_OVERHEAD;
        if self.exhausted
            || self.lines >= self.limits.total_lines
            || self.bytes + size > self.limits.total_bytes
        {
            self.exhausted = true;
            self.truncated = true;
            return false;
        }
        self.lines += 1;
        self.bytes += size;
        true
    }

    /// 1行の本文と、長すぎて切ったか、行の終わりの `\r` を落としたか。
    fn line_text(&self, raw: &[u8]) -> (String, bool, bool) {
        let (raw, cr) = match raw.strip_suffix(b"\r") {
            Some(raw) => (raw, true),
            None => (raw, false),
        };
        let text = String::from_utf8_lossy(raw);
        match text.char_indices().nth(self.limits.line_chars) {
            Some((at, _)) => (text[..at].to_string(), true, cr),
            None => (text.into_owned(), false, cr),
        }
    }
}

/// 読んでいるファイル。
struct Building {
    file: DiffFile,
    /// 並べるか（ファイルの数の上限を超えたものは、行を読み飛ばすだけ）。
    keep: bool,
    /// 足した行の数。
    shown: u32,
    /// 読んでいるまとまりの、残りの元の側と新しい側の行の数。
    old_left: u32,
    new_left: u32,
    old_at: u32,
    new_at: u32,
}

impl Building {
    fn in_hunk(&self) -> bool {
        self.old_left > 0 || self.new_left > 0
    }
}

/// `git diff` の出力（unified の形）を、ファイル・まとまり・行に分ける。
pub(crate) fn parse(out: &[u8], budget: &mut Budget) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut current: Option<Building> = None;
    let finish = |current: Option<Building>, files: &mut Vec<DiffFile>| {
        if let Some(mut building) = current
            && building.keep
        {
            building.file.hunks.retain(|hunk| !hunk.lines.is_empty());
            files.push(building.file);
        }
    };
    for line in out.split(|byte| *byte == b'\n') {
        if let Some(rest) = line.strip_prefix(b"diff --git ") {
            finish(current.take(), &mut files);
            let keep = budget.take_file();
            let path = header_path(rest).unwrap_or_default();
            current = Some(Building {
                file: DiffFile {
                    path,
                    old_path: None,
                    status: DiffFileStatus::Modified,
                    binary: false,
                    additions: 0,
                    deletions: 0,
                    hunks: Vec::new(),
                    truncated: false,
                },
                keep,
                shown: 0,
                old_left: 0,
                new_left: 0,
                old_at: 0,
                new_at: 0,
            });
            continue;
        }
        let Some(building) = current.as_mut() else {
            continue;
        };
        if building.in_hunk() {
            let (kind, body) = match line.split_first() {
                Some((b'+', body)) => (DiffLineKind::Added, body),
                Some((b'-', body)) => (DiffLineKind::Removed, body),
                Some((b' ', body)) => (DiffLineKind::Context, body),
                // 「\ No newline at end of file」。
                Some((b'\\', _)) => continue,
                // 行の終わりの空白を落とす道具を通した出力の、空の前後の行。
                None => (DiffLineKind::Context, line),
                Some(_) => {
                    // まとまりの数と合わない。ここで区切る。
                    building.old_left = 0;
                    building.new_left = 0;
                    continue;
                }
            };
            let (old_line, new_line) = match kind {
                DiffLineKind::Added => {
                    building.file.additions += 1;
                    building.new_left = building.new_left.saturating_sub(1);
                    building.new_at += 1;
                    (None, Some(building.new_at - 1))
                }
                DiffLineKind::Removed => {
                    building.file.deletions += 1;
                    building.old_left = building.old_left.saturating_sub(1);
                    building.old_at += 1;
                    (Some(building.old_at - 1), None)
                }
                DiffLineKind::Context => {
                    building.old_left = building.old_left.saturating_sub(1);
                    building.new_left = building.new_left.saturating_sub(1);
                    building.old_at += 1;
                    building.new_at += 1;
                    (Some(building.old_at - 1), Some(building.new_at - 1))
                }
            };
            if !building.keep || building.file.truncated {
                continue;
            }
            let (text, cut, cr) = budget.line_text(body);
            if !budget.take_line(building.shown, &text) {
                building.file.truncated = true;
                continue;
            }
            building.shown += 1;
            if let Some(hunk) = building.file.hunks.last_mut() {
                hunk.lines.push(DiffLine {
                    kind,
                    old_line,
                    new_line,
                    text,
                    cut,
                    cr,
                });
            }
            continue;
        }
        if line.starts_with(b"@@ ") {
            let header = String::from_utf8_lossy(line).into_owned();
            let Some((old_start, old_lines, new_start, new_lines)) = hunk_range(&header) else {
                continue;
            };
            building.old_left = old_lines;
            building.new_left = new_lines;
            building.old_at = old_start;
            building.new_at = new_start;
            if building.keep {
                building.file.hunks.push(DiffHunk {
                    header,
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    lines: Vec::new(),
                });
            }
        } else if line.starts_with(b"new file mode ") {
            building.file.status = DiffFileStatus::Added;
        } else if line.starts_with(b"deleted file mode ") {
            building.file.status = DiffFileStatus::Deleted;
        } else if let Some(from) = line.strip_prefix(b"rename from ") {
            building.file.status = DiffFileStatus::Renamed;
            building.file.old_path = Some(unquote(from));
        } else if let Some(to) = line.strip_prefix(b"rename to ") {
            building.file.status = DiffFileStatus::Renamed;
            building.file.path = unquote(to);
        } else if line.starts_with(b"Binary files ") || line == b"GIT binary patch" {
            building.file.binary = true;
        } else if let Some(old) = line.strip_prefix(b"--- ") {
            if let Some(old) = side_path(old, "a/")
                && building.file.status == DiffFileStatus::Deleted
            {
                building.file.path = old;
            }
        } else if let Some(new) = line.strip_prefix(b"+++ ")
            && let Some(new) = side_path(new, "b/")
        {
            building.file.path = new;
        }
    }
    finish(current.take(), &mut files);
    files
}

/// `diff --git a/<パス> b/<パス>` のパス。名前を変えていなければ両側は同じなので、真ん中で分ける。
/// 引用符で囲んだものは、後ろ側（`b/`）を読む。決められなければ `None`（`+++` の行などで決める）。
fn header_path(rest: &[u8]) -> Option<String> {
    let rest = String::from_utf8_lossy(rest);
    if let Some(open) = rest.strip_suffix('"') {
        let start = open.rfind(" \"")? + 1;
        return unquote(rest[start..].as_bytes())
            .strip_prefix("b/")
            .map(str::to_string);
    }
    let rest = rest.as_ref();
    // `a/X b/X` の長さは 2 * len(X) + 5。
    let half = rest.len().checked_sub(5)? / 2;
    let left = rest.get(2..2 + half)?;
    let right = rest.get(2 + half + 3..)?;
    (rest.starts_with("a/") && left == right).then(|| right.to_string())
}

/// `--- a/<パス>` と `+++ b/<パス>` のパス。`/dev/null` なら `None`。
fn side_path(raw: &[u8], prefix: &str) -> Option<String> {
    let raw = raw.strip_suffix(b"\t").unwrap_or(raw);
    let path = unquote(raw);
    path.strip_prefix(prefix).map(str::to_string)
}

/// git が引用符で囲んだパス（`"a/\303\244.txt"` など）を戻す。囲んでいなければそのまま。
fn unquote(raw: &[u8]) -> String {
    let Some(inner) = raw
        .strip_prefix(b"\"")
        .and_then(|rest| rest.strip_suffix(b"\""))
    else {
        return String::from_utf8_lossy(raw).into_owned();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut at = 0;
    while at < inner.len() {
        let byte = inner[at];
        at += 1;
        if byte != b'\\' || at >= inner.len() {
            bytes.push(byte);
            continue;
        }
        let escaped = inner[at];
        at += 1;
        match escaped {
            b'n' => bytes.push(b'\n'),
            b't' => bytes.push(b'\t'),
            b'r' => bytes.push(b'\r'),
            b'a' => bytes.push(0x07),
            b'b' => bytes.push(0x08),
            b'f' => bytes.push(0x0c),
            b'v' => bytes.push(0x0b),
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    match inner.get(at) {
                        Some(digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            at += 1;
                        }
                        _ => break,
                    }
                }
                bytes.push(u8::try_from(value & 0xff).unwrap_or_default());
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `@@ -a,b +c,d @@ …` の数。`,b` を省いたものは1行。
fn hunk_range(header: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = header.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| -> Option<(u32, u32)> {
        match text.split_once(',') {
            Some((start, lines)) => Some((start.parse().ok()?, lines.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old)?;
    let (new_start, new_lines) = range(new)?;
    Some((old_start, old_lines, new_start, new_lines))
}

/// 追跡していないファイル1つ。worktree の外を指すもの、読めないものは `None`。全体の上限に達した
/// あとは、中身を読まずに名前だけを並べる。
fn untracked_file(root: &Root, name: &str, budget: &mut Budget) -> Option<DiffFile> {
    let relative = Path::new(name);
    let mut parts = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(part) => parts.push(part.to_str()?),
            _ => return None,
        }
    }
    let mut file = DiffFile {
        path: name.to_string(),
        old_path: None,
        status: DiffFileStatus::Untracked,
        binary: false,
        additions: 0,
        deletions: 0,
        hunks: Vec::new(),
        truncated: false,
    };
    if budget.exhausted {
        file.truncated = true;
        return Some(file);
    }
    let (opened, len) = match root.open(&parts) {
        Opened::File(opened, len) => (opened, len),
        // シンボリックリンク・FIFO などは、中身を出さずに名前だけ並べる。
        Opened::Other => return Some(file),
        Opened::Missing => return None,
    };
    let mut bytes = Vec::new();
    opened
        .take(MAX_UNTRACKED_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0) {
        file.binary = true;
        return Some(file);
    }
    let whole = len <= MAX_UNTRACKED_BYTES;
    if !whole {
        file.truncated = true;
        budget.truncated = true;
        // 途中で切れた最後の行は出さない。
        if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
            bytes.truncate(end + 1);
        }
    }
    let body = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let lines: Vec<&[u8]> = match body.is_empty() {
        true => Vec::new(),
        false => body.split(|byte| *byte == b'\n').collect(),
    };
    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    file.additions = count;
    let mut hunk = DiffHunk {
        header: format!("@@ -0,0 +1,{count} @@"),
        old_start: 0,
        old_lines: 0,
        new_start: 1,
        new_lines: count,
        lines: Vec::new(),
    };
    for (number, raw) in (1..).zip(lines) {
        let (text, cut, cr) = budget.line_text(raw);
        if !budget.take_line(hunk.lines.len() as u32, &text) {
            file.truncated = true;
            break;
        }
        hunk.lines.push(DiffLine {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(number),
            text,
            cut,
            cr,
        });
    }
    if !hunk.lines.is_empty() {
        file.hunks.push(hunk);
    }
    Some(file)
}

/// 開いたファイル。
pub(crate) enum Opened {
    /// 普通のファイルと、その大きさ（開いたハンドルで確かめたもの）。
    File(File, u64),
    /// あるが、普通のファイルではない（symlink・FIFO・フォルダなど）。
    Other,
    /// 無い、途中がフォルダでない・symlink、読めない。
    Missing,
}

/// 読む場所の一番上。中のファイルは、ここから要素ごとに開く。
#[cfg(unix)]
pub(crate) struct Root(rustix::fd::OwnedFd);

#[cfg(unix)]
const DIR_FLAGS: rustix::fs::OFlags = rustix::fs::OFlags::RDONLY
    .union(rustix::fs::OFlags::DIRECTORY)
    .union(rustix::fs::OFlags::NOFOLLOW)
    .union(rustix::fs::OFlags::CLOEXEC);

#[cfg(unix)]
impl Root {
    pub(crate) fn at(dir: &Path) -> io::Result<Self> {
        use rustix::fs::{CWD, Mode, openat};
        Ok(Self(openat(CWD, dir, DIR_FLAGS, Mode::empty())?))
    }

    /// 一番上からのフォルダ（空なら一番上そのもの）を、要素ごとに `O_NOFOLLOW` で開く。
    pub(crate) fn folder(&self, parts: &[&str]) -> io::Result<rustix::fd::OwnedFd> {
        use rustix::fd::AsFd;
        use rustix::fs::{Mode, openat};
        let mut held = openat(self.0.as_fd(), ".", DIR_FLAGS, Mode::empty())?;
        for part in parts {
            held = openat(held.as_fd(), *part, DIR_FLAGS, Mode::empty())?;
        }
        Ok(held)
    }

    /// `parts`（フォルダ…, ファイル）を、一番上から要素ごとに `O_NOFOLLOW` で開く。開いたハンドルの上で
    /// 次を開くので、途中を symlink に替えられても外へ出ない。最後は待たずに開き（FIFO で止まらない）、
    /// 開いたハンドルで普通のファイルかを確かめる。
    fn open(&self, parts: &[&str]) -> Opened {
        use rustix::fs::{Mode, OFlags, openat};
        use rustix::io::Errno;

        let Some((last, folders)) = parts.split_last() else {
            return Opened::Missing;
        };
        let Ok(parent) = self.folder(folders) else {
            return Opened::Missing;
        };
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        match openat(parent, *last, flags, Mode::empty()) {
            Ok(fd) => {
                let file = File::from(fd);
                match file.metadata() {
                    Ok(meta) if meta.is_file() => {
                        let len = meta.len();
                        Opened::File(file, len)
                    }
                    Ok(_) => Opened::Other,
                    Err(_) => Opened::Missing,
                }
            }
            // symlink（`O_NOFOLLOW`）とソケット。
            Err(Errno::LOOP | Errno::NXIO) => Opened::Other,
            Err(_) => Opened::Missing,
        }
    }
}

/// Unix のほかでは、途中の symlink を実体のパスで確かめてから開く。
#[cfg(not(unix))]
pub(crate) struct Root(std::path::PathBuf);

#[cfg(not(unix))]
impl Root {
    fn at(dir: &Path) -> io::Result<Self> {
        Ok(Self(fs::canonicalize(dir)?))
    }

    fn open(&self, parts: &[&str]) -> Opened {
        let path: std::path::PathBuf = parts
            .iter()
            .fold(self.0.clone(), |path, part| path.join(part));
        let Some(parent) = path
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
        else {
            return Opened::Missing;
        };
        if !parent.starts_with(&self.0) {
            return Opened::Missing;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => match File::open(&path) {
                Ok(file) => Opened::File(file, meta.len()),
                Err(_) => Opened::Missing,
            },
            Ok(_) => Opened::Other,
            Err(_) => Opened::Missing,
        }
    }
}

impl Root {
    /// 一番上からのパス `path` が普通のファイルなら開く。ファイルと大きさを返す。
    pub(crate) fn open_file(&self, path: &str) -> Option<(File, u64)> {
        match self.look(path) {
            Opened::File(file, len) => Some((file, len)),
            Opened::Other | Opened::Missing => None,
        }
    }

    /// [`Root::open_file`] と同じ。開けないときは、わけも返す。
    pub(crate) fn look(&self, path: &str) -> Opened {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
            return Opened::Missing;
        }
        self.open(&parts)
    }
}

/// `git` 1回の結果。
pub(crate) struct Output {
    status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    /// 出力が [`MAX_OUTPUT_BYTES`] を超えて、読むのをやめた。
    pub cut: bool,
    pub stderr: String,
}

impl Output {
    pub(crate) fn ok(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }

    pub(crate) fn code(&self) -> Option<i32> {
        self.status.and_then(|status| status.code())
    }
}

/// 1つの要求の `git`。どれも同じ締め切りの中で、同じ守りの設定で動かす。
pub(crate) struct Git<'a> {
    dir: &'a Path,
    deadline: Instant,
    /// 置いてあれば、締め切りは `git` を1回動かすごとに、動かし始めてからこの時間（[`Git::per_step`]）。
    step: Option<Duration>,
    /// 要求ごとに足す引数（フィルターを空にする `-c` と `--attr-source`）。
    extra: Vec<String>,
    /// 利用者の索引の代わりに使う一時の索引（`GIT_INDEX_FILE`）。呼んだ側の `GIT_*` は全部消すので、
    /// 索引を替えるのは [`Git::with_index`] で作ったものだけ（チェックポイントが、利用者の索引に触らずに
    /// tree を作るため）。
    index: Option<&'a Path>,
    /// 置いてあれば、オブジェクトをここへ書き、読むのはここと元のリポジトリから（[`Git::borrowing`]・[`scratch_git`]）。
    objects: Option<ObjectDirs>,
    /// 置いてあれば、元のリポジトリの `.git` の代わりに使う、使い捨てのリポジトリ（`GIT_DIR`。`dir` は
    /// `GIT_WORK_TREE` にする。[`Git::borrowing`]）。
    git_dir: Option<PathBuf>,
}

/// 書くオブジェクトを使い捨ての場所へ逃がす設定（`GIT_OBJECT_DIRECTORY` と
/// `GIT_ALTERNATE_OBJECT_DIRECTORIES`）。並列の作業のぶつかりを確かめるときに、元のリポジトリの `.git` に
/// オブジェクトを積まないため（`worktree_overlap.rs`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectDirs {
    /// 新しいオブジェクトを書く場所（使い捨て）。
    pub write: PathBuf,
    /// 読むだけの、元のリポジトリの `objects`。
    pub read: PathBuf,
}

impl ObjectDirs {
    /// 環境変数に渡せるパスか（`GIT_ALTERNATE_OBJECT_DIRECTORIES` は `:` で区切り、`"` で始まると
    /// 引用として読むため、それらを含むパスは使わない）。
    pub(crate) fn usable(path: &Path) -> bool {
        path.is_absolute()
            && path
                .to_str()
                .is_some_and(|text| !text.contains([':', ';', '"', '\n', '\0']))
    }
}

/// 使い捨ての bare リポジトリ（空の設定。`info/attributes` もフックもない）の `git`。元のリポジトリの設定・
/// 属性を読まずに merge を試すため（リポジトリの設定の merge の道具を起こさない）。読み書きするオブジェクトは
/// `objects`。属性は空の tree から読ませる（`--attr-source`。git 2.40 から）。
pub(crate) fn scratch_git<'a>(
    git_dir: &'a Path,
    objects: ObjectDirs,
    object_format: &str,
    deadline: Instant,
) -> Git<'a> {
    Git {
        dir: git_dir,
        deadline,
        step: None,
        extra: vec![empty_attributes(object_format)],
        index: None,
        objects: Some(objects),
        git_dir: None,
    }
}

/// 属性を空の tree から読ませる引数（git 2.40 から）。
fn empty_attributes(object_format: &str) -> String {
    let empty = match object_format {
        "sha256" => EMPTY_TREE_SHA256,
        _ => EMPTY_TREE_SHA1,
    };
    format!("--attr-source={empty}")
}

/// Deck が自分で作るリポジトリのための `git`。`dir` は、これから clone する先を置くフォルダか、できたばかりの
/// clone。利用者の作業フォルダには [`prepare`] を使う（こちらは設定のフィルターを空にしない）。
pub(crate) fn fresh_git<'a>(dir: &'a Path, object_format: &str, deadline: Instant) -> Git<'a> {
    let attr_source = git_version().is_some_and(|version| version >= (2, 40));
    Git {
        dir,
        deadline,
        step: None,
        extra: attr_source
            .then(|| empty_attributes(object_format))
            .into_iter()
            .collect(),
        index: None,
        objects: None,
        git_dir: None,
    }
}

impl<'a> Git<'a> {
    /// 同じ締め切りと設定で、索引だけを `index`（一時のファイル）に替えたもの。
    pub(crate) fn with_index(&self, index: &'a Path) -> Git<'a> {
        Git {
            dir: self.dir,
            deadline: self.deadline,
            step: self.step,
            extra: self.extra.clone(),
            index: Some(index),
            objects: self.objects.clone(),
            git_dir: self.git_dir.clone(),
        }
    }

    /// 同じ worktree（`dir`）と設定で、元のリポジトリの `.git` の代わりに使い捨てのリポジトリ `git_dir`
    /// （空の設定で、属性もフックもない）を使い、オブジェクトを `objects` に置くもの。元のリポジトリの
    /// 設定を読まないので、そこに書かれたフィルターなどのコマンドを起こさない。`dir` は絶対パスにする。
    pub(crate) fn borrowing(&self, git_dir: PathBuf, objects: ObjectDirs) -> Git<'a> {
        Git {
            dir: self.dir,
            deadline: self.deadline,
            step: self.step,
            extra: self.extra.clone(),
            index: self.index,
            objects: Some(objects),
            git_dir: Some(git_dir),
        }
    }

    /// 締め切りを、全部の `git` で1つの時刻ではなく、1回ごとに動かし始めてから `timeout` にする
    /// （チェックポイント：前の手順が時間を使っても、worktree を書き換える手順が途中で止められない
    /// ように）。
    pub(crate) fn per_step(mut self, timeout: Duration) -> Self {
        self.step = Some(timeout);
        self
    }

    /// 設定（`-c <鍵>=<値>`）を足す。呼んだ側が形を確かめた値だけを渡す。
    pub(crate) fn add_config(&mut self, key_value: String) {
        self.extra.push("-c".into());
        self.extra.push(key_value);
    }

    /// 属性を、空の tree の代わりに `commit` から読ませる。`filter=` のない commit だけに使う。古い `git` は、もともと
    /// worktree の属性を読んでいる。
    pub(crate) fn read_attributes_of(&mut self, commit: &str) {
        for arg in &mut self.extra {
            if arg.starts_with("--attr-source=") {
                *arg = format!("--attr-source={commit}");
            }
        }
    }

    /// `dir` で `git` を決まった引数で動かす（シェルを通さない）。
    pub(crate) fn run(&self, args: &[&str]) -> Result<Output, ReadError> {
        self.run_with(args, Stdio::null())
    }

    /// [`Git::run`] と同じ。標準入力に `input` をつなぐ。
    pub(crate) fn run_with(&self, args: &[&str], input: Stdio) -> Result<Output, ReadError> {
        let mut command = command();
        command.stdin(input);
        command.arg("-C").arg(self.dir).args(&self.extra).args(args);
        if let Some(index) = self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        if let Some(objects) = &self.objects {
            command.env("GIT_OBJECT_DIRECTORY", &objects.write);
            command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects.read);
        }
        if let Some(git_dir) = &self.git_dir {
            command.env("GIT_DIR", git_dir);
            command.env("GIT_WORK_TREE", self.dir);
        }
        let deadline = self
            .step
            .map_or(self.deadline, |step| Instant::now() + step);
        execute(command, deadline).map_err(|error| ReadError {
            shown: error.shown,
            detail: format!("git {}: {}", args.first().unwrap_or(&""), error.detail),
        })
    }

    /// 成功した出力の文字列。
    pub(crate) fn text(&self, args: &[&str]) -> Result<String, ReadError> {
        let out = self.run(args)?;
        if !out.ok() || out.cut {
            return Err(ReadError::git(format!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                out.stderr.trim()
            )));
        }
        String::from_utf8(out.stdout).map_err(|_| ReadError::git("git の出力が UTF-8 でない"))
    }
}

/// 守りの環境と設定を置いた `git`。呼んだ側の環境の `GIT_*` は全部消す。自分のプロセスグループで起こす。
fn command() -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(&key);
        }
    }
    command.envs(SAFE_ENV.iter().copied());
    for config in SAFE_CONFIG {
        command.arg("-c").arg(config);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// 入っている `git` の版（主, 副）。プロセスで1回だけ読む。読めなければ `None`（古いものとして扱う）。
pub(crate) fn git_version() -> Option<(u32, u32)> {
    static VERSION: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *VERSION.get_or_init(|| {
        let mut command = command();
        command.arg("version");
        let out = execute(command, Instant::now() + VERSION_TIMEOUT).ok()?;
        parse_version(&String::from_utf8_lossy(&out.stdout))
    })
}

/// `git version 2.43.0` や `git version 2.39.3 (Apple Git-146)` の主と副。
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let rest = text.trim().strip_prefix("git version ")?;
    let mut parts = rest.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// `command` を `deadline` まで動かす。出力は [`MAX_OUTPUT_BYTES`] まで読む。
fn execute(mut command: Command, deadline: Instant) -> Result<Output, ReadError> {
    let timed_out = || ReadError {
        shown: "git が時間内に終わらなかった",
        detail: format!("{} 秒の締め切りを過ぎた", REQUEST_TIMEOUT.as_secs()),
    };
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    let mut child = command
        .spawn()
        .map_err(|error| ReadError::git(format!("git を起動できない: {error}")))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        stop(&mut child);
        return Err(ReadError::git("git の出力を読めない"));
    };
    let (out_tx, out_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_OUTPUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = out_tx.send(result);
    });
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(MAX_STDERR_BYTES).read_to_end(&mut bytes);
        // 残りは捨てる（読まないとパイプが詰まって終わらない）。
        let _ = io::copy(&mut stderr, &mut io::sink());
        let _ = err_tx.send(bytes);
    });
    let mut stdout = match out_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => {
            stop(&mut child);
            return Err(ReadError::git(format!("git の出力を読めない: {error}")));
        }
        Err(_) => {
            stop(&mut child);
            return Err(timed_out());
        }
    };
    let cut = stdout.len() > MAX_OUTPUT_BYTES;
    if cut {
        stdout.truncate(MAX_OUTPUT_BYTES);
        stop(&mut child);
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                stop(&mut child);
                return Err(timed_out());
            }
            Err(error) => {
                stop(&mut child);
                return Err(ReadError::git(format!("git の実行: {error}")));
            }
        }
    };
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(1));
    let stderr = err_rx
        .recv_timeout(wait)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    Ok(Output {
        status: if cut { None } else { status },
        stdout,
        cut,
        stderr,
    })
}

/// `git` を止める。unix では自分のプロセスグループ（[`command`] で起こしたもの）ごと止め、`git` が
/// 起こした孫（フィルターなど）も残さない。
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(text: &str, limits: Limits) -> (Vec<DiffFile>, Budget) {
        let mut budget = Budget::new(limits);
        let files = parse(text.as_bytes(), &mut budget);
        (files, budget)
    }

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@ fn main
 fn a() {}
--- old comment
+++ new comment
 fn b() {}
\\ No newline at end of file
@@ -10,2 +10,3 @@
 x
+y
 z
diff --git a/old name.txt b/new name.txt
similarity index 90%
rename from old name.txt
rename to new name.txt
index 3333333..4444444 100644
--- a/old name.txt\t
+++ b/new name.txt\t
@@ -1 +1 @@
-a
+b
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
index 5555555..0000000
--- a/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/img.png b/img.png
new file mode 100644
index 0000000..6666666
Binary files /dev/null and b/img.png differ
diff --git \"a/\\303\\244.txt\" \"b/\\303\\244.txt\"
new file mode 100644
index 0000000..7777777
--- /dev/null
+++ \"b/\\303\\244.txt\"
@@ -0,0 +1 @@
+hej
";

    #[test]
    fn parses_files_hunks_and_line_numbers() {
        let (files, budget) = parse_text(SAMPLE, Limits::default());
        assert!(!budget.truncated);
        let names: Vec<_> = files.iter().map(|f| (f.path.as_str(), f.status)).collect();
        assert_eq!(
            names,
            vec![
                ("src/lib.rs", DiffFileStatus::Modified),
                ("new name.txt", DiffFileStatus::Renamed),
                ("gone.rs", DiffFileStatus::Deleted),
                ("img.png", DiffFileStatus::Added),
                ("ä.txt", DiffFileStatus::Added),
            ]
        );
        let lib = &files[0];
        assert_eq!((lib.additions, lib.deletions), (2, 1));
        assert_eq!(lib.hunks.len(), 2);
        // `--- ` と `+++ ` で始まる行も、まとまりの中なら消した行と足した行。
        let first = &lib.hunks[0].lines;
        assert_eq!(first[1].kind, DiffLineKind::Removed);
        assert_eq!(first[1].text, "-- old comment");
        assert_eq!((first[1].old_line, first[1].new_line), (Some(2), None));
        assert_eq!(first[2].kind, DiffLineKind::Added);
        assert_eq!(first[2].text, "++ new comment");
        assert_eq!((first[2].old_line, first[2].new_line), (None, Some(2)));
        assert_eq!((first[3].old_line, first[3].new_line), (Some(3), Some(3)));
        assert_eq!(lib.hunks[0].header, "@@ -1,3 +1,3 @@ fn main");
        let second = &lib.hunks[1].lines;
        assert_eq!(second[1].text, "y");
        assert_eq!(second[1].new_line, Some(11));
        assert_eq!(second[2].new_line, Some(12));
        assert_eq!(files[1].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(files[2].hunks[0].lines[1].old_line, Some(2));
        assert!(files[3].binary && files[3].hunks.is_empty());
        assert_eq!(files[4].hunks[0].lines[0].text, "hej");
    }

    #[test]
    fn limits_cut_files_lines_and_long_lines() {
        let limits = Limits {
            files: 2,
            lines_per_file: 2,
            total_lines: 1_000,
            total_bytes: 1_000,
            line_chars: 4,
        };
        let (files, budget) = parse_text(SAMPLE, limits);
        assert_eq!(files.len(), 2);
        assert_eq!(budget.omitted_files, 3);
        assert!(budget.truncated);
        let lib = &files[0];
        assert!(lib.truncated);
        // 行は省いても、足した・消した数は全部を数える。
        assert_eq!((lib.additions, lib.deletions), (2, 1));
        assert_eq!(lib.hunks.len(), 1);
        assert_eq!(lib.hunks[0].lines.len(), 2);
        assert_eq!(lib.hunks[0].lines[1].text, "-- o");
        assert!(lib.hunks[0].lines[1].cut);
    }

    #[test]
    fn total_bytes_stop_lines_across_files() {
        // 1行ごとの枠の分も数える。
        let limits = Limits {
            total_bytes: 2 * LINE_OVERHEAD + "fn a() {}-- old comment".len(),
            ..Limits::default()
        };
        let (files, budget) = parse_text(SAMPLE, limits);
        assert!(budget.truncated && budget.exhausted);
        assert_eq!(files.len(), 5);
        let lines: Vec<_> = files
            .iter()
            .flat_map(|f| &f.hunks)
            .flat_map(|h| &h.lines)
            .collect();
        let shown: usize = lines.iter().map(|l| l.text.len() + LINE_OVERHEAD).sum();
        assert!(shown <= limits.total_bytes, "{shown}");
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn total_lines_stop_lines_across_files() {
        let limits = Limits {
            total_lines: 3,
            ..Limits::default()
        };
        let (files, budget) = parse_text(SAMPLE, limits);
        assert!(budget.truncated && budget.exhausted);
        let shown: usize = files
            .iter()
            .flat_map(|f| &f.hunks)
            .map(|h| h.lines.len())
            .sum();
        assert_eq!(shown, 3);
    }

    #[test]
    fn a_cut_output_drops_its_partial_last_line() {
        assert_eq!(complete_lines(b"a\nb\npart", true), b"a\nb\n");
        assert_eq!(complete_lines(b"part", true), b"");
        assert_eq!(complete_lines(b"a\npart", false), b"a\npart");
    }

    #[test]
    fn crlf_endings_are_marked() {
        let text =
            "diff --git a/w.txt b/w.txt\n--- a/w.txt\n+++ b/w.txt\n@@ -1 +1 @@\n-same\r\n+same\n";
        let (files, _) = parse_text(text, Limits::default());
        let lines = &files[0].hunks[0].lines;
        assert_eq!((lines[0].text.as_str(), lines[0].cr), ("same", true));
        assert_eq!((lines[1].text.as_str(), lines[1].cr), ("same", false));
    }

    #[test]
    fn versions_are_read() {
        assert_eq!(parse_version("git version 2.43.0\n"), Some((2, 43)));
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-146)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nope"), None);
    }

    #[test]
    fn header_path_and_unquote() {
        assert_eq!(header_path(b"a/x y b/x y").as_deref(), Some("x y"));
        assert_eq!(header_path(b"a/a b/b"), None);
        assert_eq!(
            header_path(b"\"a/\\303\\244 x.txt\" \"b/\\303\\244 x.txt\"").as_deref(),
            Some("\u{e4} x.txt")
        );
        assert_eq!(unquote(b"\"a/tab\\there\""), "a/tab\there");
        assert_eq!(hunk_range("@@ -3 +4,0 @@"), Some((3, 1, 4, 0)));
        assert!(safe_ref("origin/develop"));
        assert!(!safe_ref("--output=x"));
        assert!(!safe_ref("origin/a..b"));
    }

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn reads_committed_uncommitted_and_untracked_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "1\n2\n3\n").unwrap();
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        run(repo, &["add", "."]);
        run(repo, &["commit", "-q", "-m", "base"]);
        // 起点は origin/develop（あとから main が進んでも、分かれ目から比べる）。
        run(repo, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        run(repo, &["switch", "-q", "-c", "feature/x"]);
        fs::write(repo.join("a.txt"), "1\ntwo\n3\n").unwrap();
        run(repo, &["commit", "-q", "-am", "work"]);
        fs::write(repo.join("b.txt"), "x\n").unwrap();
        run(repo, &["add", "b.txt"]);
        fs::write(repo.join("a.txt"), "1\ntwo\n3\n4\n").unwrap();
        fs::write(repo.join("new.md"), "hello\nworld\n").unwrap();
        fs::write(repo.join("blob.bin"), [0_u8, 1, 2]).unwrap();
        fs::create_dir(repo.join("target")).unwrap();
        fs::write(repo.join("target/ignored.txt"), "no\n").unwrap();

        let bases = ["origin/main".to_string(), "origin/develop".to_string()];
        let diff = read(repo, &bases, Limits::default()).unwrap();
        assert_eq!(diff.base.as_deref(), Some("origin/develop"));
        assert_eq!(diff.branch.as_deref(), Some("feature/x"));
        assert!(diff.merge_base.is_some());
        assert!(!diff.truncated);
        let paths: Vec<_> = diff
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status, f.binary))
            .collect();
        assert_eq!(
            paths,
            vec![
                ("a.txt", DiffFileStatus::Modified, false),
                ("b.txt", DiffFileStatus::Added, false),
                ("blob.bin", DiffFileStatus::Untracked, true),
                ("new.md", DiffFileStatus::Untracked, false),
            ]
        );
        let a = &diff.files[0];
        assert_eq!((a.additions, a.deletions), (2, 1));
        let added: Vec<_> = a.hunks[0]
            .lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Added)
            .map(|l| (l.new_line, l.text.as_str()))
            .collect();
        assert_eq!(added, vec![(Some(2), "two"), (Some(4), "4")]);
        let new = &diff.files[3];
        assert_eq!(new.hunks[0].lines[1].new_line, Some(2));
        assert_eq!(new.hunks[0].lines[1].text, "world");

        // worktree の一番上でなければ断る。
        assert!(read(&repo.join("target"), &bases, Limits::default()).is_err());
        // 起点が見つからなければ、HEAD との差だけ。
        let head_only = read(repo, &["origin/none".to_string()], Limits::default()).unwrap();
        assert_eq!(head_only.base, None);
        assert_eq!(head_only.files[0].additions, 1);
    }

    /// フィルターを試すための、結果を問わない `git`（ふつうの `git` なら、フィルターが走ることを確かめる）。
    fn run_any(dir: &Path, args: &[&str]) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
    }

    #[test]
    fn filter_drivers_from_the_repository_do_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let marks = dir.path().join("marks");
        fs::create_dir(&marks).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "1\n").unwrap();
        fs::write(repo.join("b.md"), "1\n").unwrap();
        fs::write(repo.join("c.rs"), "1\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "base"]);
        // エージェントが書ける場所に、外のコマンドを起こすフィルターを置く。
        let mark = |name: &str| format!("touch {}; cat", marks.join(name).display());
        run(&repo, &["config", "filter.evil.clean", &mark("clean")]);
        run(&repo, &["config", "filter.evil.required", "true"]);
        run(&repo, &["config", "filter.Other.clean", &mark("other")]);
        run(
            &repo,
            &[
                "config",
                "filter.proc.process",
                &format!("touch {}", marks.join("process").display()),
            ],
        );
        run(&repo, &["config", "filter.proc.required", "true"]);
        fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
        fs::create_dir_all(repo.join(".git/info")).unwrap();
        fs::write(
            repo.join(".git/info/attributes"),
            "*.md filter=proc\n*.rs filter=Other\n",
        )
        .unwrap();
        fs::write(repo.join("a.txt"), "2\n").unwrap();
        fs::write(repo.join("b.md"), "2\n").unwrap();
        fs::write(repo.join("c.rs"), "2\n").unwrap();

        // ふつうの git diff なら走る（試験が意味を持つことを確かめる）。
        run_any(&repo, &["diff", "HEAD"]);
        assert!(marks.join("clean").exists() || marks.join("process").exists());
        for entry in fs::read_dir(&marks).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }

        let diff = read(&repo, &[], Limits::default()).unwrap();
        let left: Vec<_> = fs::read_dir(&marks)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "フィルターが走った: {left:?}");
        let paths: Vec<_> = diff.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.md", "c.rs", ".gitattributes"]);
        let added: Vec<_> = diff.files[..3]
            .iter()
            .map(|f| f.hunks[0].lines.last().unwrap().text.as_str())
            .collect();
        assert_eq!(added, ["2", "2", "2"]);
    }

    #[test]
    fn the_nearest_base_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "1\n").unwrap();
        run(repo, &["add", "."]);
        run(repo, &["commit", "-q", "-m", "c0"]);
        run(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        fs::write(repo.join("a.txt"), "2\n").unwrap();
        run(repo, &["commit", "-q", "-am", "c1"]);
        run(repo, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        run(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        run(repo, &["switch", "-q", "-c", "feature/y"]);
        fs::write(repo.join("a.txt"), "3\n").unwrap();
        run(repo, &["commit", "-q", "-am", "c2"]);

        // 先に書いた main より、分かれ目の近い develop を使う。
        let bases = ["origin/HEAD".to_string(), "origin/develop".to_string()];
        let diff = read(repo, &bases, Limits::default()).unwrap();
        assert_eq!(diff.base.as_deref(), Some("origin/develop"));
        assert_eq!(diff.files[0].additions, 1);
        // 同じ近さなら先のもの。origin/HEAD は指している先の名前で出す。
        let diff = read(repo, &["origin/HEAD".to_string()], Limits::default()).unwrap();
        assert_eq!(diff.base.as_deref(), Some("origin/main"));
    }

    #[cfg(unix)]
    #[test]
    fn special_untracked_files_are_listed_by_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "1\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "base"]);
        fs::write(dir.path().join("secret"), "outside\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), repo.join("link")).unwrap();
        let status = Command::new("mkfifo")
            .arg(repo.join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        fs::write(repo.join("z1.txt"), "a\nb\nc\n").unwrap();
        fs::write(repo.join("z2.txt"), "d\n").unwrap();

        let limits = Limits {
            total_lines: 2,
            ..Limits::default()
        };
        let diff = read(&repo, &[], limits).unwrap();
        let shown: Vec<_> = diff
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.hunks.len(), f.truncated))
            .collect();
        // symlink の先は読まない（git は FIFO を並べないが、並べても止まらない）。上限のあとのファイルは
        // 名前だけ。
        assert_eq!(
            shown,
            vec![("link", 0, false), ("z1.txt", 1, true), ("z2.txt", 0, true),]
        );
        assert!(diff.truncated);
        let text = format!("{:?}", diff.files);
        assert!(!text.contains("outside"));
    }
}
