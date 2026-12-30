//! 作業の worktree のチェックポイント（#100）を git で残し、並べ、戻す。どのセッションのどのフォルダなら
//! 扱ってよいかは `service/checkpoints.rs` が決める。
//!
//! git は変更を読むとき（[`crate::worktree_diff`]）と同じ守りの設定で動かす（決まった引数、シェルを
//! 通さない、呼んだ側の `GIT_*` を消す、フィルター・属性・外の道具・fsmonitor をふさぐ、締め切りで
//! プロセスグループごと止める）。ここで足すのは次のもの。
//!
//! - 利用者の索引・`HEAD`・ブランチに触らない。tree は一時のフォルダに置いた索引（`GIT_INDEX_FILE`、
//!   [`Git::with_index`] だけが置く）で作る：利用者の索引の写し（[`seed_index`]。stat の情報があるので、
//!   変わっていないファイルを読み直さない。写せないときは `read-tree HEAD`）→ `add -A`（git が無視しない
//!   ものを全部）→ `write-tree`。それを `HEAD` を親にした `commit-tree` にし、`update-ref` で
//!   `refs/deck/checkpoints/<セッション>/<番号>` に置く（同じ名前がもうあれば断る）。コミットの名前の人は
//!   決まった値にし、署名はしない（`commit.gpgSign` から外のコマンドを起こさない）。索引を書く `git` には
//!   分けた索引と sparse checkout を使わせず、LFS のフィルターも動かさない（[`INDEX_CONFIG`]）。
//! - 無視するファイルは、リポジトリの決まり（`.gitignore`・`info/exclude`・リポジトリの設定の
//!   `core.excludesFile`）に加えて、利用者の git の設定にある `core.excludesFile`（[`UserExcludes`]。
//!   守りのため利用者の設定は読まないので、そこだけを読んで渡す）と、既定の `~/.config/git/ignore` に従う
//!   （`.env` などを残さない）。
//! - 索引にある中のリポジトリ（gitlink）は `add` から外し、その `HEAD` を `rev-parse` で読んで
//!   `update-index` で入れる（[`put_gitlink`]）。`add` に任せると、中のリポジトリで `git status` を
//!   起こし、それは中のリポジトリの設定（フィルターなど）で動くため。
//! - 追跡していないファイルが大きすぎれば残さない（[`MAX_UNTRACKED_FILE_BYTES`]・
//!   [`MAX_UNTRACKED_TOTAL_BYTES`]。オブジェクトとして `.git` に積まれるため）。
//! - 締め切りは `git` を1回動かすごとに [`STEP_TIMEOUT`]（[`Git::per_step`]）。前の手順が時間を使っても、
//!   worktree を書き換える手順が途中で止められないように。
//! - 戻すときは、今の状態の tree（「戻す前」として残すもの）から戻す先の tree への2つの tree の
//!   `read-tree -m -u` を、今の状態の一時の索引で動かす。変わったファイルだけを書き（変わらないファイルの
//!   更新時刻を変えない。cargo などが全部を作り直さないように）、今あって戻す先にないファイル（追跡して
//!   いるものと、無視されない追跡していないもの）を消す。git が無視するファイルは、git の
//!   `read-tree -u` では、戻す先のファイルやフォルダと場所がぶつかると消されることがあるので、
//!   先に自分で確かめ（[`ignored_in_the_way`]）、ぶつかるなら何も書き換えずに断る。中に別の git
//!   リポジトリ（gitlink）があり、戻す先にそれがないときも断る（中身ごと消えうるため）。確かめと
//!   「戻す前」の記録を済ませてから書き換えるので、書き換えが途中で止まっても「戻す前」へ戻せる。
//!   確かめ（[`plan_restore`]）と書き換え（[`RestorePlan::apply`]）は分けてあり、呼ぶ側はその間に
//!   セッションが作業中でないことを確かめ直す。
//! - 差分（[`compare`]、`worktree_checkpoint/diff.rs`）は読むだけで、書くオブジェクトは使い捨ての場所に
//!   置く。
//! - 一覧は ref とコミットのメッセージだけを読み、worktree は読まない（ファイルを読み直さず、
//!   オブジェクトも増やさない）。
//!
//! 残るもの：確かめてから書き換えるまでの短い間に、利用者やほかのプログラムが無視されるファイルを
//! 置くと防げない（エージェントは作業中でないことを確かめてから戻す）。

mod diff;

pub(crate) use diff::compare;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deck_api::{Checkpoint, CheckpointKind, MAX_CHECKPOINT_LABEL_CHARS, Timestamp, is_plain_id};

use crate::worktree_diff::{Git, ObjectDirs, Prepared, ReadError, is_sha, prepare};

/// `git` を1回動かしてよい時間（手順ごと。[`Git::per_step`]）。
pub(crate) const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// 写してよい利用者の索引の大きさの上限。超えたら写さずに `read-tree HEAD` から作る。
const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;
/// チェックポイントを置く ref の名前の頭。
pub(crate) const REF_PREFIX: &str = "refs/deck/checkpoints/";
/// 残すときに受ける、追跡していないファイル1つの大きさの上限。
pub(crate) const MAX_UNTRACKED_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// 残すときに受ける、追跡していないファイルの大きさの合計の上限。
pub(crate) const MAX_UNTRACKED_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// 戻す前に、ぶつかるものがないかを確かめるために見るフォルダの中身の数の上限。超えたら断る。
const MAX_WALK_ENTRIES: usize = 20_000;
/// 一覧で読む ref の数の上限（持てる数より少し多め。エージェントが ref を足しても読みすぎない）。
const MAX_LISTED_REFS: usize = deck_api::MAX_CHECKPOINTS_PER_SESSION as usize + 20;
/// コミットのメッセージの、Deck のチェックポイントの印。
const MARKER: &str = "Deck-Checkpoint: 1";
/// コミットのメッセージの件名の頭（ref を読むときに、Deck のチェックポイントでないものを先に除く）。
const SUBJECT: &str = "Deck のチェックポイント: ";
/// 今の状態のコミット（[`state_commit`]。ref に置かない）のメッセージ。
const STATE_SUBJECT: &str = "Deck が重なりを確かめるための、作業フォルダの今の状態";
/// コミットの名前の人（利用者の設定は読まないので、決まった値を渡す）。
const IDENTITY: [&str; 4] = [
    "-c",
    "user.name=Project Deck",
    "-c",
    "user.email=deck@localhost",
];
/// 索引を書く `git` に渡す設定。分けた索引は `.git` に共有のファイルを残すので使わない。sparse checkout
/// の決まりは使わない（`read-tree -u` が決まりの外のファイルを worktree から消すため。ディスクにある
/// ファイルをそのまま残し、そのまま戻す）。
/// LFS のフィルターも空にする（属性をどこから読んでも、大きなファイルを取りに行ったり、中身を
/// オブジェクトとして積み直したりしない。[`crate::worktree_diff::prepare`] が名前を見つけたときと同じ）。
const INDEX_CONFIG: [&str; 16] = [
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.sparseCheckout=false",
    "-c",
    "core.sparseCheckoutCone=false",
    "-c",
    "index.sparse=false",
    "-c",
    "filter.lfs.clean=",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.process=",
    "-c",
    "filter.lfs.required=false",
];
/// gitlink（中の別の git リポジトリ）の mode。
const GITLINK: &str = "160000";

/// 扱えなかったわけ。`shown` は応答に出す文、`detail` は記録にだけ残す（git の stderr など）。
#[derive(Debug)]
pub(crate) struct CheckpointError {
    pub kind: ErrorKind,
    pub shown: String,
    pub detail: String,
}

/// 応答の種類を決めるための、わけの分け方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// そのチェックポイントがない。
    NotFound,
    /// 今の状態ではできない（コミットがまだない、大きすぎる、無視するファイルとぶつかるなど）。
    Conflict,
    /// git が失敗した、時間内に終わらなかった。
    Git,
}

impl CheckpointError {
    fn conflict(shown: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Conflict,
            shown: shown.into(),
            detail: detail.into(),
        }
    }

    fn git(detail: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Git,
            shown: "git でチェックポイントを扱えなかった".into(),
            detail: detail.into(),
        }
    }
}

impl From<ReadError> for CheckpointError {
    fn from(error: ReadError) -> Self {
        let shown = match error.shown {
            "git で変更を読めなかった" => "git でチェックポイントを扱えなかった",
            shown => shown,
        };
        Self {
            kind: ErrorKind::Git,
            shown: shown.into(),
            detail: error.detail,
        }
    }
}

/// コミットのメッセージに書く、チェックポイントの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Meta {
    pub label: Option<String>,
    pub kind: CheckpointKind,
    pub created_at: Timestamp,
    pub message_seq: Option<u32>,
    pub message_uuid: Option<String>,
}

/// ref から読んだチェックポイント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub number: u32,
    pub commit: String,
    /// 残したときの `HEAD`（コミットの親）。
    pub head: String,
    pub tree: String,
    pub meta: Meta,
}

impl Found {
    /// API の形。今の worktree との違い（`changes`）は数えない（一覧も worktree を読まないため）。
    pub(crate) fn to_api(&self) -> Checkpoint {
        Checkpoint {
            number: self.number,
            commit: short(&self.commit),
            head: short(&self.head),
            label: self.meta.label.clone(),
            kind: self.meta.kind,
            created_at: self.meta.created_at,
            message_seq: self.meta.message_seq,
            message_uuid: self.meta.message_uuid.clone(),
            changes: None,
        }
    }
}

fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// 名前を整える。前後の空白を落とし、制御文字は空白にし、[`MAX_CHECKPOINT_LABEL_CHARS`] 文字で切る。
/// 空なら `None`。
pub(crate) fn clean_label(label: &str) -> Option<String> {
    let flat: String = label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cut: String = flat
        .trim()
        .chars()
        .take(MAX_CHECKPOINT_LABEL_CHARS as usize)
        .collect();
    let cut = cut.trim_end().to_string();
    (!cut.is_empty()).then_some(cut)
}

/// ref の名前に使うセッションの部分。ID の形（[`is_plain_id`]）で、git の ref の名前として使えるもの
/// だけを受ける。
fn session_part(session: &str) -> Result<&str, CheckpointError> {
    let fine = is_plain_id(session)
        && !session.contains("..")
        && !session.ends_with('.')
        && !session.ends_with(".lock");
    if fine {
        Ok(session)
    } else {
        Err(CheckpointError::conflict(
            "このセッションの ID はチェックポイントの名前に使えない",
            format!("{session:?}"),
        ))
    }
}

/// メッセージを書く。
fn message(session: &str, meta: &Meta) -> String {
    let title = match (&meta.label, meta.kind) {
        (Some(label), _) => label.clone(),
        (None, CheckpointKind::BeforeRestore) => "戻す前".into(),
        (None, CheckpointKind::Manual) => "名前なし".into(),
    };
    let kind = match meta.kind {
        CheckpointKind::Manual => "manual",
        CheckpointKind::BeforeRestore => "before_restore",
    };
    let mut text = format!(
        "{SUBJECT}{title}\n\n{MARKER}\nDeck-Session: {session}\nDeck-Kind: {kind}\nDeck-Created-At: {}\n",
        meta.created_at.unix_secs()
    );
    if let Some(label) = &meta.label {
        text.push_str(&format!("Deck-Label: {label}\n"));
    }
    if let Some(seq) = meta.message_seq {
        text.push_str(&format!("Deck-Message-Seq: {seq}\n"));
    }
    if let Some(uuid) = &meta.message_uuid {
        text.push_str(&format!("Deck-Message-Uuid: {uuid}\n"));
    }
    text
}

/// `git cat-file commit` の出力から、tree・親・中身を読む。Deck の印がない、セッションが違う、形が
/// 合わないものは `None`（エージェントも ref を書けるので、読んだものは確かめてから使う）。
fn parse_commit(session: &str, number: u32, commit: &str, raw: &str) -> Option<Found> {
    let (header, body) = raw.split_once("\n\n")?;
    let mut tree = None;
    let mut head = None;
    for line in header.lines() {
        if let Some(sha) = line.strip_prefix("tree ") {
            tree = Some(sha.trim());
        } else if let Some(sha) = line.strip_prefix("parent ") {
            // 親は1つだけ（Deck は1つで作る）。
            if head.is_some() {
                return None;
            }
            head = Some(sha.trim());
        }
    }
    let (tree, head) = (tree.filter(|t| is_sha(t))?, head.filter(|h| is_sha(h))?);
    let mut marked = false;
    let mut kind = None;
    let mut created_at = None;
    let mut label = None;
    let mut seq = None;
    let mut uuid = None;
    let mut owner = None;
    for line in body.lines() {
        if line == MARKER {
            marked = true;
        } else if let Some(value) = line.strip_prefix("Deck-Session: ") {
            owner = Some(value);
        } else if let Some(value) = line.strip_prefix("Deck-Kind: ") {
            kind = match value {
                "manual" => Some(CheckpointKind::Manual),
                "before_restore" => Some(CheckpointKind::BeforeRestore),
                _ => None,
            };
        } else if let Some(value) = line.strip_prefix("Deck-Created-At: ") {
            created_at = value
                .parse::<i64>()
                .ok()
                .and_then(Timestamp::from_unix_secs);
        } else if let Some(value) = line.strip_prefix("Deck-Label: ") {
            label = clean_label(value);
        } else if let Some(value) = line.strip_prefix("Deck-Message-Seq: ") {
            seq = value.parse::<u32>().ok();
        } else if let Some(value) = line.strip_prefix("Deck-Message-Uuid: ") {
            uuid = Some(value.to_string()).filter(|uuid| is_plain_id(uuid));
        }
    }
    if !marked || owner != Some(session) {
        return None;
    }
    Some(Found {
        number,
        commit: commit.to_string(),
        head: head.to_string(),
        tree: tree.to_string(),
        meta: Meta {
            label,
            kind: kind?,
            created_at: created_at?,
            message_seq: seq,
            message_uuid: uuid,
        },
    })
}

/// チェックポイントの番号（ref の名前の最後とパスの `{checkpoint}`）を読む。数字だけで、先頭の 0 が
/// なく、`u32` に入るもの。ほかは `None`（大きすぎる数もあふれさせずに捨てる）。
pub(crate) fn parse_number(raw: &str) -> Option<u32> {
    let fine = !raw.is_empty()
        && raw.len() <= 10
        && !raw.starts_with('0')
        && raw.bytes().all(|b| b.is_ascii_digit());
    fine.then(|| raw.parse::<u32>().ok()).flatten()
}

/// チェックポイントの場所にある ref。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckpointRef {
    number: u32,
    sha: String,
    /// Deck のチェックポイントらしいもの（コミットを指し、件名が Deck のもの）。中身はまだ確かめて
    /// いない（[`parse_commit`]）。
    deck: bool,
}

/// 次に使う番号。Deck のチェックポイントらしいものの一番大きい番号の次から、どの ref も使っていない
/// 番号（エージェントが置いた ref は上書きしない。大きな番号の ref を置かれても、Deck のものの番号は
/// 順に増え続け、新しい順に並ぶ）。それがあふれるなら、使っていない一番小さい番号。
fn next_number(existing: &[CheckpointRef]) -> u32 {
    let used: HashSet<u32> = existing.iter().map(|found| found.number).collect();
    let largest = existing
        .iter()
        .filter(|found| found.deck)
        .map(|found| found.number)
        .max()
        .unwrap_or(0);
    let free = |from: u32| (from..=u32::MAX).find(|number| !used.contains(number));
    largest
        .checked_add(1)
        .and_then(free)
        .or_else(|| free(1))
        .unwrap_or(u32::MAX)
}

/// セッションのチェックポイントの場所にある ref（番号の名前のものだけ）。番号の大きい順。
fn refs(git: &Git<'_>, session: &str) -> Result<Vec<CheckpointRef>, CheckpointError> {
    let prefix = format!("{REF_PREFIX}{session}/");
    let out = git.run(&[
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(contents:subject)",
        &prefix,
    ])?;
    if !out.ok() || out.cut {
        return Err(CheckpointError::git(format!(
            "git for-each-ref: {}",
            out.stderr.trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found: Vec<CheckpointRef> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\0');
            let name = fields.next()?;
            let sha = fields.next()?;
            let kind = fields.next().unwrap_or_default();
            let subject = fields.next().unwrap_or_default();
            let number = parse_number(name.strip_prefix(&prefix)?)?;
            if !is_sha(sha) {
                return None;
            }
            Some(CheckpointRef {
                number,
                sha: sha.to_string(),
                deck: kind == "commit" && subject.starts_with(SUBJECT),
            })
        })
        .collect();
    found.sort_by_key(|found| std::cmp::Reverse(found.number));
    Ok(found)
}

/// `found` が、このセッションの Deck のチェックポイントなら、その中身。
fn read_found(git: &Git<'_>, session: &str, found: &CheckpointRef) -> Option<Found> {
    let raw = git.text(&["cat-file", "commit", &found.sha]).ok()?;
    parse_commit(session, found.number, &found.sha, &raw)
}

/// 読めるチェックポイント。番号の大きい順。Deck のものらしくない ref は数える前に除く（エージェントが
/// 大きな番号の ref をいくつも置いても、本物が上限の外に押し出されないように）。
fn found_all(git: &Git<'_>, session: &str) -> Result<Vec<Found>, CheckpointError> {
    Ok(refs(git, session)?
        .iter()
        .filter(|found| found.deck)
        .take(MAX_LISTED_REFS)
        .filter_map(|found| read_found(git, session, found))
        .collect())
}

/// 今の `HEAD` のコミット。まだコミットがなければ断る。
fn head(git: &Git<'_>) -> Result<String, CheckpointError> {
    let out = git.run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.ok() || !is_sha(&sha) {
        return Err(CheckpointError::conflict(
            "この worktree にはまだコミットがないので、チェックポイントを残せない",
            out.stderr.trim().to_string(),
        ));
    }
    Ok(sha)
}

/// 追跡していないファイルが大きすぎないことを確かめ、残さない、追跡していない中の git リポジトリ
/// （まだコミットがないもの）のパスを返す。
///
/// `ls-files --others` は、追跡していない中の git リポジトリを中へ進まずに `path/` と出す。コミットの
/// ないものは `add --all` が「does not have a commit checked out」で断るので、残す tree から外す
/// （[`snapshot`]）。外したものは今の tree にも戻す先の tree にもないので、戻すときも触らない。
/// コミットのあるものは、これまでどおり gitlink として残す。
fn check_untracked(git: &Git<'_>, dir: &Path) -> Result<Vec<String>, CheckpointError> {
    let out = git.run(&["ls-files", "--others", "--exclude-standard", "-z", "--"])?;
    if !out.ok() || out.cut {
        return Err(CheckpointError::git(format!(
            "git ls-files: {}",
            out.stderr.trim()
        )));
    }
    let mut total: u64 = 0;
    let mut empty_repos = Vec::new();
    for name in out.stdout.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        if let Some(repo) = name.strip_suffix(b"/") {
            if let Some(found) = empty_repo(git, dir, repo)? {
                empty_repos.push(found);
            }
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(dir.join(rel_path(name))) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let shown = String::from_utf8_lossy(name);
        if meta.len() > MAX_UNTRACKED_FILE_BYTES {
            return Err(CheckpointError::conflict(
                format!(
                    "追跡していない大きなファイル（{shown}、{} MiB 超）があるので残さない。.gitignore に足すか、消してから残す",
                    MAX_UNTRACKED_FILE_BYTES / 1024 / 1024
                ),
                format!("{shown}: {} bytes", meta.len()),
            ));
        }
        total = total.saturating_add(meta.len());
        if total > MAX_UNTRACKED_TOTAL_BYTES {
            return Err(CheckpointError::conflict(
                format!(
                    "追跡していないファイルが合わせて {} MiB を超えるので残さない。.gitignore に足すか、消してから残す",
                    MAX_UNTRACKED_TOTAL_BYTES / 1024 / 1024
                ),
                format!("合計 {total} bytes"),
            ));
        }
    }
    Ok(empty_repos)
}

/// 追跡していない中の git リポジトリ `repo`（worktree の中の相対パス）に、まだコミットがない
/// （`HEAD` がコミットを指さない）なら、そのパス。コミットがある、中に `.git` がないときは `None`。
/// パスが UTF-8 でなく git に渡せないときは断る。
fn empty_repo(git: &Git<'_>, dir: &Path, repo: &[u8]) -> Result<Option<String>, CheckpointError> {
    if repo.is_empty() || fs::symlink_metadata(dir.join(rel_path(repo)).join(".git")).is_err() {
        return Ok(None);
    }
    let Ok(path) = std::str::from_utf8(repo) else {
        return Err(CheckpointError::conflict(
            format!(
                "名前を扱えない、中の git リポジトリ（{}）があるので残さない。動かすか消してから残す",
                String::from_utf8_lossy(repo)
            ),
            String::new(),
        ));
    };
    let git_dir = format!("--git-dir={path}/.git");
    let out = git.run(&[
        &git_dir,
        "rev-parse",
        "--verify",
        "--quiet",
        "HEAD^{commit}",
    ])?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.ok() && is_sha(&sha) {
        return Ok(None);
    }
    eprintln!(
        "deck-service: まだコミットのない、中の git リポジトリ {path} はチェックポイントに残さない"
    );
    Ok(Some(path.to_string()))
}

/// 今の worktree の状態の tree を、一時の索引（`index`）で作る。利用者の索引には触らない。`read` は
/// 利用者の索引と追跡していないファイルを読む `git`（元のリポジトリの）、`write` は一時の索引に足して
/// tree を書く `git`（同じものか、使い捨てのリポジトリを借りるもの [`Git::borrowing`]）。`head` は今の
/// `HEAD` のコミット。
fn snapshot(
    read: &Git<'_>,
    write: &Git<'_>,
    dir: &Path,
    index: &Path,
    head: &str,
) -> Result<String, CheckpointError> {
    let empty_repos = check_untracked(read, dir)?;
    let temp = write.with_index(index);
    let step = |args: &[&str]| -> Result<(), CheckpointError> {
        let mut all: Vec<&str> = INDEX_CONFIG.to_vec();
        all.extend_from_slice(args);
        let out = temp.run(&all)?;
        if out.ok() {
            return Ok(());
        }
        Err(CheckpointError::git(format!(
            "git {}: {}",
            args[0],
            out.stderr.trim()
        )))
    };
    // 索引にある中のリポジトリ（gitlink）は `add` から外し、その `HEAD` を自分で読んで入れる。`add` は
    // gitlink の場所が変わっていると、中のリポジトリで `git status` を起こし、それは中のリポジトリの設定
    // （フィルターなど）で動くため。まだコミットのない、追跡していない中のリポジトリも外す（`dir` は
    // worktree の一番上なので、`.` が全部）。
    let add_all = || -> Result<(), CheckpointError> {
        let links = gitlinks(&temp)?;
        let excludes: Vec<String> = empty_repos
            .iter()
            .chain(&links)
            .map(|path| format!(":(exclude,literal){path}"))
            .collect();
        let mut add: Vec<&str> = vec!["add", "--all", "--", "."];
        add.extend(excludes.iter().map(String::as_str));
        step(&add)?;
        for link in &links {
            put_gitlink(read, &step, dir, link)?;
        }
        Ok(())
    };
    let seeded = seed_index(read, dir, index)
        && add_all()
            .map_err(|error| {
                eprintln!(
                    "deck-service: 写した索引でチェックポイントを作れないので、HEAD から作り直す: {}",
                    error.detail
                );
            })
            .is_ok();
    if !seeded {
        // 写しかけの索引は使わない。
        let _ = fs::remove_file(index);
        step(&["read-tree", head])?;
        add_all()?;
    }
    let tree = temp.text(&["write-tree"])?.trim().to_string();
    if !is_sha(&tree) {
        return Err(CheckpointError::git(format!("git write-tree: {tree:?}")));
    }
    Ok(tree)
}

/// 一時の索引にある中のリポジトリ（gitlink。モード 160000）のパス。
fn gitlinks(temp: &Git<'_>) -> Result<Vec<String>, CheckpointError> {
    let out = temp.run(&["ls-files", "--stage", "-z", "--"])?;
    if !out.ok() || out.cut {
        return Err(CheckpointError::git(format!(
            "git ls-files: {}",
            out.stderr.trim()
        )));
    }
    let mut links = Vec::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some(rest) = entry.strip_prefix(b"160000 ") else {
            continue;
        };
        let Some(tab) = rest.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let Ok(path) = std::str::from_utf8(&rest[tab + 1..]) else {
            return Err(CheckpointError::conflict(
                format!(
                    "名前を扱えない、中の git リポジトリ（{}）があるので残さない",
                    String::from_utf8_lossy(&rest[tab + 1..])
                ),
                String::new(),
            ));
        };
        links.push(path.to_string());
    }
    Ok(links)
}

/// 索引の中のリポジトリ `link` を、今の worktree どおりにする。なくなっていれば索引から外し、中に
/// コミットのある `.git` があればその `HEAD` を入れる（`rev-parse` で読むだけで、中のリポジトリでは
/// 何も起こさない）。読めなければ、索引のままにする。
fn put_gitlink(
    read: &Git<'_>,
    step: &dyn Fn(&[&str]) -> Result<(), CheckpointError>,
    dir: &Path,
    link: &str,
) -> Result<(), CheckpointError> {
    let place = dir.join(rel_path(link.as_bytes()));
    if fs::symlink_metadata(&place).is_err() {
        return step(&["update-index", "--force-remove", "--", link]);
    }
    if fs::symlink_metadata(place.join(".git")).is_err() {
        return Ok(());
    }
    let git_dir = format!("--git-dir={link}/.git");
    let out = read.run(&[
        &git_dir,
        "rev-parse",
        "--verify",
        "--quiet",
        "HEAD^{commit}",
    ])?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.ok() || !is_sha(&sha) {
        return Ok(());
    }
    step(&["update-index", "--cacheinfo", "160000", &sha, link])
}

/// 利用者の索引（`git rev-parse --git-path index`）を、一時の索引 `index` へ写す。写せたら `true`。
///
/// 索引には、ファイルごとの stat の情報（大きさ・更新時刻など）が入っているので、写しから `add -A`
/// すると、変わっていないファイルを読み直さない（`read-tree HEAD` から作ると全部を読み、LFS で
/// 中身に置き換わった大きなファイルまでオブジェクトとして積む）。`add -A` のあとの中身は worktree の
/// ファイルどおりなので、利用者がステージしたかどうかでは変わらない。
///
/// 写すのは版 2 の索引だけ（版 3 からは、sparse checkout の skip-worktree や intent-to-add の印が
/// 入りうるため）。更新時刻も写す（git が、索引を書いたのと同じ時刻に変わったファイルを読み直して
/// 確かめる仕組み（racy git）が、写しでも同じように働くように）。普通のファイルでない、大きすぎる、
/// 形が違うときは写さない。
fn seed_index(git: &Git<'_>, dir: &Path, index: &Path) -> bool {
    let Ok(found) = git.text(&["rev-parse", "--git-path", "index"]) else {
        return false;
    };
    let found = found.trim_end_matches(['\n', '\r']);
    if found.is_empty() {
        return false;
    }
    match copy_index(&dir.join(found), index) {
        Ok(copied) => copied,
        Err(error) => {
            eprintln!("deck-service: チェックポイントのために索引を写せない: {error}");
            let _ = fs::remove_file(index);
            false
        }
    }
}

fn copy_index(source: &Path, dest: &Path) -> io::Result<bool> {
    let Some(mut file) = open_plain(source)? else {
        return Ok(false);
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() < 12 || meta.len() > MAX_INDEX_BYTES {
        return Ok(false);
    }
    let mut head = [0u8; 8];
    file.read_exact(&mut head)?;
    let version = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
    if &head[..4] != b"DIRC" || version != 2 {
        return Ok(false);
    }
    let mut out = File::create(dest)?;
    out.write_all(&head)?;
    io::copy(&mut file.take(MAX_INDEX_BYTES), &mut out)?;
    out.flush()?;
    if let Ok(modified) = meta.modified() {
        out.set_modified(modified)?;
    }
    Ok(true)
}

/// symlink をたどらず、FIFO で止まらずにファイルを開く。無ければ `None`。
#[cfg(unix)]
pub(crate) fn open_plain(path: &Path) -> io::Result<Option<File>> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use rustix::io::Errno;
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    match openat(CWD, path, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(Errno::NOENT | Errno::LOOP | Errno::NXIO) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
pub(crate) fn open_plain(path: &Path) -> io::Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => File::open(path).map(Some),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 利用者の git の設定の場所（`core.excludesFile` を読むためだけに使う）。
#[derive(Debug, Clone, Default)]
pub(crate) struct UserExcludes {
    /// 利用者の設定のファイル（読む順。あとのものが勝つ）。
    pub configs: Vec<PathBuf>,
}

impl UserExcludes {
    /// サービスの環境から決める。`GIT_CONFIG_GLOBAL` があればそれだけ、なければ git と同じく
    /// `$XDG_CONFIG_HOME/git/config`（なければ `~/.config/git/config`）と `~/.gitconfig`。
    pub(crate) fn from_env() -> Self {
        if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL").filter(|v| !v.is_empty()) {
            return Self {
                configs: vec![PathBuf::from(global)],
            };
        }
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".config")));
        let mut configs = Vec::new();
        configs.extend(xdg.map(|xdg| xdg.join("git").join("config")));
        configs.extend(home.map(|home| home.join(".gitconfig")));
        Self { configs }
    }

    /// 利用者の設定にある `core.excludesFile`（`~` を広げた絶対パス）。リポジトリの設定に
    /// `core.excludesFile` があれば git はそちらを使うので `None`。読むのは設定のファイルだけで、
    /// コマンドは起こさない（`git config --file`）。
    fn find(&self, git: &Git<'_>) -> Option<String> {
        let repo = git.run(&["config", "--get", "core.excludesFile"]).ok()?;
        if repo.ok() {
            return None;
        }
        let mut found = None;
        for config in &self.configs {
            if !config.is_file() {
                continue;
            }
            let Some(path) = config.to_str() else {
                continue;
            };
            let Ok(out) = git.run(&[
                "config",
                "--file",
                path,
                "--includes",
                "--type=path",
                "--get",
                "core.excludesFile",
            ]) else {
                continue;
            };
            if !out.ok() || out.cut {
                continue;
            }
            let Ok(value) = String::from_utf8(out.stdout) else {
                continue;
            };
            let value = value.trim_end_matches(['\n', '\r']);
            if !value.is_empty() && !value.contains(['\n', '\0']) && Path::new(value).is_absolute()
            {
                found = Some(value.to_string());
            }
        }
        found
    }
}

/// チェックポイントの `git`：守りの設定（[`prepare`]）に、手順ごとの締め切りと、利用者の
/// `core.excludesFile` を足したもの。
fn checkpoint_git<'a>(dir: &'a Path, user: &UserExcludes) -> Result<Git<'a>, CheckpointError> {
    let Prepared { git, .. } = prepare(dir, Instant::now() + STEP_TIMEOUT)?;
    let mut git = git.per_step(STEP_TIMEOUT);
    if let Some(excludes) = user.find(&git) {
        git.add_config(format!("core.excludesFile={excludes}"));
    }
    Ok(git)
}

/// `tree` を `head` を親にしたコミットにし、次の番号の ref に置く。そのあと、持てる数（`keep`）を
/// 超えた古いものを消す（`protect` の番号は消さない）。
fn record(
    git: &Git<'_>,
    session: &str,
    tree: &str,
    head: &str,
    meta: &Meta,
    keep: usize,
    protect: Option<u32>,
) -> Result<Found, CheckpointError> {
    let text = message(session, meta);
    let mut args: Vec<&str> = IDENTITY.to_vec();
    args.extend([
        "-c",
        "commit.gpgSign=false",
        "commit-tree",
        "--no-gpg-sign",
        "-p",
        head,
        "-m",
        &text,
        tree,
    ]);
    let commit = git.text(&args)?.trim().to_string();
    if !is_sha(&commit) {
        return Err(CheckpointError::git(format!("git commit-tree: {commit:?}")));
    }
    let existing = refs(git, session)?;
    let number = next_number(&existing);
    let name = format!("{REF_PREFIX}{session}/{number}");
    // 古い値に空を渡すと、同じ名前がもうあれば断る（同時に残したときに上書きしない）。
    let out = git.run(&["update-ref", "--no-deref", &name, &commit, ""])?;
    if !out.ok() {
        return Err(CheckpointError::conflict(
            "同じときに別のチェックポイントを残していたので、残せなかった。もう一度試す",
            format!("git update-ref: {}", out.stderr.trim()),
        ));
    }
    // 新しく置いたものを1つと数える。`protect` は数えずに残す。Deck のものらしくない ref は数えず、
    // 消しもしない。残す数に入れるものは、中身まで確かめる。
    let mut kept = 1;
    for old in existing.iter().filter(|old| old.deck) {
        if Some(old.number) == protect {
            continue;
        }
        if kept < keep {
            if read_found(git, session, old).is_some() {
                kept += 1;
            }
            continue;
        }
        let name = format!("{REF_PREFIX}{session}/{}", old.number);
        // 消せなくても、残したことは成り立っている。次に残すときにまた消す。
        if let Ok(out) = git.run(&["update-ref", "--no-deref", "-d", &name, &old.sha])
            && !out.ok()
        {
            eprintln!(
                "deck-service: 古いチェックポイント {name} を消せない: {}",
                out.stderr.trim()
            );
        }
    }
    Ok(Found {
        number,
        commit,
        head: head.to_string(),
        tree: tree.to_string(),
        meta: meta.clone(),
    })
}

/// 一時の索引を置くフォルダ。終わったら消す。
fn temp_index() -> Result<(tempfile::TempDir, PathBuf), CheckpointError> {
    let dir = tempfile::Builder::new()
        .prefix("deck-checkpoint-")
        .tempdir()
        .map_err(|error| CheckpointError::git(format!("一時のフォルダを作れない: {error}")))?;
    let index = dir.path().join("index");
    Ok((dir, index))
}

/// 今の worktree の状態を残す。`keep` は持てる数。
pub(crate) fn create(
    dir: &Path,
    session: &str,
    meta: &Meta,
    keep: usize,
) -> Result<Found, CheckpointError> {
    create_with(dir, session, meta, keep, &UserExcludes::from_env())
}

/// [`create`] の、利用者の設定の場所を渡すもの。
pub(crate) fn create_with(
    dir: &Path,
    session: &str,
    meta: &Meta,
    keep: usize,
    user: &UserExcludes,
) -> Result<Found, CheckpointError> {
    let session = session_part(session)?;
    let git = checkpoint_git(dir, user)?;
    let head = head(&git)?;
    let (_temp, index) = temp_index()?;
    let tree = snapshot(&git, &git, dir, &index, &head)?;
    record(&git, session, &tree, &head, meta, keep, None)
}

/// 元のリポジトリの設定から、使い捨てのリポジトリを借りて tree を作るときに写す設定（`-c` の値）。
/// 無視するファイル（`core.excludesFile`）と、改行・ファイルの扱い（`core.autocrlf` など。worktree の
/// ファイルを索引に入れるときの中身が変わるため）だけで、どれもコマンドを起こさない。値は形を確かめる。
fn repo_settings(git: &Git<'_>, dir: &Path) -> Vec<String> {
    let Ok(out) = git.run(&[
        "config",
        "-z",
        "--type=path",
        "--get-regexp",
        r"^core\.(excludesfile|autocrlf|eol|safecrlf|filemode|symlinks|ignorecase|precomposeunicode|checkroundtripencoding)$",
    ]) else {
        return Vec::new();
    };
    if !out.ok() || out.cut {
        return Vec::new();
    }
    let mut settings = Vec::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((key, value)) = entry.split_once('\n') else {
            continue;
        };
        if key == "core.excludesfile" {
            // 相対のパスは worktree の一番上から読む（元のリポジトリの git と同じ）。
            let path = dir.join(value);
            if let Some(path) = path.to_str().filter(|p| !p.contains(['\n', '\0'])) {
                settings.push(format!("{key}={path}"));
            }
            continue;
        }
        let fine = !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ','));
        if fine {
            settings.push(format!("{key}={value}"));
        }
    }
    settings
}

/// 今の worktree の状態（まだコミットしていない変更と、git が無視しない追跡していないファイルを含む）を、
/// `HEAD` を親にしたコミットにする。ref には置かない（利用者の索引・`HEAD`・ブランチに触らない）。並列の
/// 作業がぶつかるかを確かめるため（`worktree_overlap.rs`）。
///
/// 見張りはエージェントの worktree を、利用者が何もしなくても定期に読む。そこでファイルを足して tree を
/// 書く `git` は、元のリポジトリの `.git` ではなく、使い捨てのリポジトリ `git_dir`（空の設定で、属性も
/// フックもない）を借りて動かす（[`Git::borrowing`]）。フィルターを名前で空にするだけでは、名前を
/// 集めたあとに足されたフィルターを防げないため（[`crate::worktree_diff`]）。元のリポジトリの設定からは、
/// 無視するファイルと改行・ファイルの扱いの決まりだけを値として写す（[`repo_settings`]。コマンドを
/// 起こす設定は写さない）。`info/exclude` は、呼ぶ側が `git_dir` に写しておく。書くオブジェクトは
/// `objects.write`（使い捨ての場所）に置き、元のリポジトリの `.git` には積まない。
pub(crate) fn state_commit(
    dir: &Path,
    git_dir: &Path,
    objects: ObjectDirs,
) -> Result<String, CheckpointError> {
    let dir = fs::canonicalize(dir)
        .map_err(|error| CheckpointError::git(format!("{}: {error}", dir.display())))?;
    let git = checkpoint_git(&dir, &UserExcludes::from_env())?;
    let head = head(&git)?;
    let write = borrowed(&git, &dir, git_dir, objects);
    let (_temp, index) = temp_index()?;
    let tree = snapshot(&git, &write, &dir, &index, &head)?;
    let git = write;
    let mut args: Vec<&str> = IDENTITY.to_vec();
    args.extend([
        "-c",
        "commit.gpgSign=false",
        "commit-tree",
        "--no-gpg-sign",
        "-p",
        &head,
        "-m",
        STATE_SUBJECT,
        &tree,
    ]);
    let commit = git.text(&args)?.trim().to_string();
    if !is_sha(&commit) {
        return Err(CheckpointError::git(format!("git commit-tree: {commit:?}")));
    }
    Ok(commit)
}

/// 使い捨てのリポジトリ `git_dir` を借りて動かす `git`。元のリポジトリの設定は、[`repo_settings`] の分
/// だけを写す。
fn borrowed<'a>(git: &Git<'a>, dir: &Path, git_dir: &Path, objects: ObjectDirs) -> Git<'a> {
    let mut write = git.borrowing(git_dir.to_path_buf(), objects);
    for setting in repo_settings(git, dir) {
        write.add_config(setting);
    }
    write
}

/// チェックポイントの一覧（番号の大きい順）。ref とコミットのメッセージだけを読み、worktree は
/// 読まない。
pub(crate) fn list(dir: &Path, session: &str) -> Result<Vec<Found>, CheckpointError> {
    let session = session_part(session)?;
    let Prepared { git, .. } = prepare(dir, Instant::now() + STEP_TIMEOUT)?;
    found_all(&git.per_step(STEP_TIMEOUT), session)
}

/// 戻した結果。
#[derive(Debug)]
pub(crate) struct Restored {
    pub target: Found,
    pub kept: Found,
}

/// 確かめ終えた、戻す手順（[`plan_restore`]）。[`RestorePlan::apply`] で「戻す前」を残して書き換える。
pub(crate) struct RestorePlan<'a> {
    git: Git<'a>,
    session: &'a str,
    target: Found,
    head: String,
    /// 今の状態の tree（「戻す前」として残すもの）。
    now: String,
    /// 今の状態の一時の索引（`_temp` の中）。
    index: PathBuf,
    _temp: tempfile::TempDir,
}

impl RestorePlan<'_> {
    /// 今の状態を `before` で残してから、worktree のファイルを戻す先へ書き換える。書き換えが途中で
    /// 止まっても（時間切れなど）、残した「戻す前」へ戻せる。
    pub(crate) fn apply(self, before: &Meta, keep: usize) -> Result<Restored, CheckpointError> {
        let kept = record(
            &self.git,
            self.session,
            &self.now,
            &self.head,
            before,
            keep,
            Some(self.target.number),
        )?;
        if let Err(error) = merge(&self.git, &self.index, &self.now, &self.target.tree, false) {
            return Err(CheckpointError {
                shown: format!(
                    "{}。戻す前の状態はチェックポイント {} に残してあるので、そこへ戻せる",
                    error.shown, kept.number
                ),
                ..error
            });
        }
        Ok(Restored {
            target: self.target,
            kept,
        })
    }
}

/// `now` から `to` への2つの tree の `read-tree -m -u` を、今の状態の一時の索引で動かす。`dry` なら
/// 試すだけ（`-n`）。
fn merge(
    git: &Git<'_>,
    index: &Path,
    now: &str,
    to: &str,
    dry: bool,
) -> Result<(), CheckpointError> {
    let temp = git.with_index(index);
    let mut args: Vec<&str> = INDEX_CONFIG.to_vec();
    args.extend(["read-tree", "-m", "-u"]);
    if dry {
        args.push("-n");
    }
    args.extend([now, to]);
    let out = temp.run(&args)?;
    if out.ok() {
        return Ok(());
    }
    Err(CheckpointError::conflict(
        "ファイルを書き換えられないので戻さない（戻している間にファイルが変わったかもしれない）",
        format!("git read-tree: {}", out.stderr.trim()),
    ))
}

/// worktree のファイルを `number` のチェックポイントの時点へ戻す。先に今の状態を `before` で残す。
/// 戻すのはファイルだけで、`HEAD`・ブランチ・利用者の索引には触らない。
#[cfg(test)]
pub(crate) fn restore(
    dir: &Path,
    session: &str,
    number: u32,
    before: &Meta,
    keep: usize,
) -> Result<Restored, CheckpointError> {
    plan_restore(dir, session, number, &UserExcludes::from_env())?.apply(before, keep)
}

/// `number` のチェックポイントへ戻す前の確かめ（今の状態を一時の索引で作り、中の別のリポジトリ・
/// 無視されるファイルとぶつからないか、git が書き換えられるかを試す）。worktree はまだ書き換えない。
pub(crate) fn plan_restore<'a>(
    dir: &'a Path,
    session: &'a str,
    number: u32,
    user: &UserExcludes,
) -> Result<RestorePlan<'a>, CheckpointError> {
    let session = session_part(session)?;
    let git = checkpoint_git(dir, user)?;
    let target = found_all(&git, session)?
        .into_iter()
        .find(|found| found.number == number)
        .ok_or_else(|| CheckpointError {
            kind: ErrorKind::NotFound,
            shown: format!("チェックポイント {number} はない"),
            detail: String::new(),
        })?;
    let head = head(&git)?;
    let (temp, index) = temp_index()?;
    let now = snapshot(&git, &git, dir, &index, &head)?;

    // 書き換える前に確かめる：中の別のリポジトリ、無視されるファイルとぶつからないか、git が書き換え
    // られるか（`-n` で試すだけ）。
    let now_entries = tree_entries(&git, &now)?;
    let target_entries = tree_entries(&git, &target.tree)?;
    let target_modes: HashMap<&[u8], &str> = target_entries
        .iter()
        .map(|(path, mode)| (path.as_slice(), mode.as_str()))
        .collect();
    for (path, mode) in &now_entries {
        if mode == GITLINK && target_modes.get(path.as_slice()) != Some(&GITLINK) {
            return Err(CheckpointError::conflict(
                format!(
                    "中に別の git リポジトリ（{}）があり、戻す先にはないので戻さない",
                    String::from_utf8_lossy(path)
                ),
                String::new(),
            ));
        }
    }
    let now_paths: HashSet<&[u8]> = now_entries.iter().map(|(p, _)| p.as_slice()).collect();
    if let Some(problem) = ignored_in_the_way(dir, &now_paths, &target_entries)? {
        return Err(CheckpointError::conflict(
            format!(
                "git が無視するファイル（{}）が、戻す先のファイルやフォルダと同じ場所にあるので戻さない。動かすか消してから戻す",
                String::from_utf8_lossy(&problem)
            ),
            String::new(),
        ));
    }
    merge(&git, &index, &now, &target.tree, true)?;
    Ok(RestorePlan {
        git,
        session,
        target,
        head,
        now,
        index,
        _temp: temp,
    })
}

/// tree のファイル（と gitlink）の、パスと mode。
fn tree_entries(git: &Git<'_>, tree: &str) -> Result<Vec<(Vec<u8>, String)>, CheckpointError> {
    let out = git.run(&["ls-tree", "-r", "-z", "--full-tree", tree])?;
    if out.cut {
        return Err(CheckpointError::conflict(
            "ファイルが多すぎて確かめられないので戻さない",
            "git ls-tree の出力が上限を超えた",
        ));
    }
    if !out.ok() {
        return Err(CheckpointError::git(format!(
            "git ls-tree: {}",
            out.stderr.trim()
        )));
    }
    let mut entries = Vec::new();
    for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        // `<mode> <type> <object>\t<path>`
        let Some(tab) = record.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let head = String::from_utf8_lossy(&record[..tab]);
        let Some(mode) = head.split(' ').next() else {
            continue;
        };
        entries.push((record[tab + 1..].to_vec(), mode.to_string()));
    }
    Ok(entries)
}

/// worktree の中の相対パス（git の出力のバイト列）。
fn rel_path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// パスの要素の名前のバイト列。
fn name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().into_owned().into_bytes()
    }
}

/// 戻す先（`target`）のファイルを書くと、git が無視するファイル（今の状態の tree `now` にないもの）を
/// 消したり上書きしたりしてしまう場所。最初に見つけたものを返す。
///
/// - 戻す先の `a/b/c` の途中（`a`・`a/b`）に、今の tree にないフォルダでないもの（無視されるファイルや
///   symlink）がある。今の tree にあるものは git が消して作り直すので構わない。フォルダはそのまま
///   中へ進む（symlink はたどらない）。
/// - 戻す先の `a/b/c` の場所に、今の tree にないものがある。フォルダなら、中に今の tree にないもの
///   （無視されるファイル）が1つでもあればぶつかる（git はフォルダごと消すため）。
pub(crate) fn ignored_in_the_way(
    dir: &Path,
    now: &HashSet<&[u8]>,
    target: &[(Vec<u8>, String)],
) -> Result<Option<Vec<u8>>, CheckpointError> {
    // 確かめ終えた途中のフォルダ（`dirs`：本物のフォルダで中へ進んでよい。`fresh`：今は無いか、今の
    // tree のファイルで、git が消して作り直すので、その先は新しく作られる）。
    let mut dirs: HashSet<Vec<u8>> = HashSet::new();
    let mut fresh: HashSet<Vec<u8>> = HashSet::new();
    let mut walked = 0usize;
    for (path, mode) in target {
        let mut clear = false;
        for (at, _) in path.iter().enumerate().filter(|(_, b)| **b == b'/') {
            let prefix = &path[..at];
            if fresh.contains(prefix) {
                clear = true;
                break;
            }
            if dirs.contains(prefix) {
                continue;
            }
            if now.contains(prefix) {
                fresh.insert(prefix.to_vec());
                clear = true;
                break;
            }
            // 途中は全部本物のフォルダと確かめてあるので、ここで symlink をたどることはない。
            match fs::symlink_metadata(dir.join(rel_path(prefix))) {
                Err(_) => {
                    fresh.insert(prefix.to_vec());
                    clear = true;
                    break;
                }
                Ok(meta) if meta.is_dir() => {
                    dirs.insert(prefix.to_vec());
                }
                Ok(_) => return Ok(Some(prefix.to_vec())),
            }
        }
        if clear || now.contains(path.as_slice()) {
            continue;
        }
        let full = dir.join(rel_path(path));
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.is_dir() {
            return Ok(Some(path.clone()));
        }
        if mode == GITLINK {
            continue;
        }
        // フォルダの中身が、全部今の tree にある（git が消す）ものか。
        let mut stack = vec![(full, path.clone())];
        while let Some((folder, rel)) = stack.pop() {
            let entries = fs::read_dir(&folder).map_err(|error| {
                CheckpointError::conflict(
                    format!(
                        "{} の中を確かめられないので戻さない",
                        String::from_utf8_lossy(&rel)
                    ),
                    error.to_string(),
                )
            })?;
            for entry in entries {
                walked += 1;
                if walked > MAX_WALK_ENTRIES {
                    return Err(CheckpointError::conflict(
                        "戻す先とぶつかるフォルダの中身が多すぎて確かめられないので戻さない",
                        String::from_utf8_lossy(&rel).into_owned(),
                    ));
                }
                let entry = entry.map_err(|error| CheckpointError::git(error.to_string()))?;
                let mut child = rel.clone();
                child.push(b'/');
                child.extend(name_bytes(&entry.file_name()));
                let kind = entry
                    .file_type()
                    .map_err(|error| CheckpointError::git(error.to_string()))?;
                if kind.is_dir() {
                    stack.push((entry.path(), child));
                } else if !now.contains(child.as_slice()) {
                    return Ok(Some(child));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
