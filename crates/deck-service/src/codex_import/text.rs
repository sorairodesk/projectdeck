//! 見せる行の差分。使い捨てのリポジトリに両側を番号の名前で置いて、`git diff` で作る（元の名前で置くと、
//! `.gitattributes` などが効き得る）。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use deck_api::DiffFile;

use super::originals::{Originals, soon};
use super::secrets::{Seen, masked};
use super::{Change, ImportError, Kind, Lines, Mark, Sort, Stash, failed};
use crate::codex_copy::CopyError;
use crate::hidden::visible;
use crate::worktree_diff::{Budget, Limits, fresh_git, parse};

/// 一度に比べる、両側の大きさの合計と数。`git` の出力が上限に収まるように。
const COMPARE_AT_ONCE: u64 = 2 * 1024 * 1024;
const COUNT_AT_ONCE: usize = 100;

/// 行の差分を付ける。全部は見せられないものは、目立たせる。
pub(super) fn add_lines(
    changes: &mut [Change],
    before: &HashMap<String, Seen>,
    after: &HashMap<String, Seen>,
    originals: &Originals<'_>,
    stash: &Stash,
) -> Result<(), ImportError> {
    let is_text = |change: &Change| {
        [before, after]
            .into_iter()
            .filter_map(|seen| seen.get(&change.path))
            .all(|seen| !seen.binary && !seen.not_utf8 && seen.can_mask())
    };
    let mut group = Vec::new();
    let mut bytes = 0;
    let mut budget = Budget::new(Limits::default());
    for at in 0..changes.len() {
        let change = &mut changes[at];
        if change.is_refused() {
            continue;
        }
        if change.is_big() {
            change.mark(Mark::Big);
        } else if is_text(change) {
            let size = 2 * change.bytes();
            if bytes + size > COMPARE_AT_ONCE || group.len() >= COUNT_AT_ONCE {
                compare(changes, &group, originals, stash, &mut budget)?;
                group.clear();
                bytes = 0;
            }
            bytes += size;
            group.push(at);
        }
    }
    compare(changes, &group, originals, stash, &mut budget)?;
    mark_unshown(changes);
    Ok(())
}

/// 行を見せられないのに、いつも取り込むものを残さない。
pub(super) fn mark_unshown(changes: &mut [Change]) {
    for change in changes {
        if change.sort == Sort::Plain && change.lines.is_none() {
            change.mark(Mark::Big);
        }
    }
}

fn compare(
    changes: &mut [Change],
    group: &[usize],
    originals: &Originals<'_>,
    stash: &Stash,
    budget: &mut Budget,
) -> Result<(), ImportError> {
    let mut lines = match budget.exhausted {
        true => HashMap::new(),
        false => read(changes, group, originals, stash, budget)?,
    };
    for at in group {
        let change = &mut changes[*at];
        change.lines = lines.remove(at);
        if change.lines.as_ref().is_none_or(|lines| lines.truncated) {
            change.mark(Mark::Big);
        }
    }
    Ok(())
}

/// 置く名前。`git` が道のりの順に出し、上限が後ろのものから掛かるように、桁をそろえる。
fn number(at: usize) -> String {
    format!("{at:09}")
}

/// 番号ごとの差分。上限で出さなかったものは入らない。
fn read(
    changes: &[Change],
    group: &[usize],
    originals: &Originals<'_>,
    stash: &Stash,
    budget: &mut Budget,
) -> Result<HashMap<usize, Lines>, ImportError> {
    let scratch = tempfile::tempdir().map_err(failed(&std::env::temp_dir()))?;
    let (old, new) = (scratch.path().join("a"), scratch.path().join("b"));
    for dir in [&old, &new] {
        fs::create_dir(dir).map_err(failed(dir))?;
    }
    let places: HashMap<&str, usize> = group
        .iter()
        .map(|at| (changes[*at].path.as_str(), *at))
        .collect();
    let mut lines: HashMap<usize, Lines> = group.iter().map(|at| (*at, Lines::default())).collect();
    let is_open = |bytes: &[u8]| bytes.last().is_some_and(|byte| *byte != b'\n');
    let mut put = Ok(());
    let wanted: Vec<&Change> = group.iter().map(|at| &changes[*at]).collect();
    originals.read(&wanted, &mut |path, bytes| {
        let at = places[path];
        lines.entry(at).or_default().open_end_before = is_open(bytes);
        let place = old.join(number(at));
        if let Err(error) = fs::write(&place, bytes) {
            put = Err(failed(&place)(error));
        }
    })?;
    put?;
    for at in group {
        if let Some(Kind::File { sha256, .. }) = &changes[*at].after {
            let place = stash.place(sha256);
            let bytes = fs::read(&place).map_err(failed(&place))?;
            lines.entry(*at).or_default().open_end_after = is_open(&bytes);
            let place = new.join(number(*at));
            fs::write(&place, bytes).map_err(failed(&place))?;
        }
    }

    for file in diff(scratch.path(), budget)? {
        let at = file.path.rsplit('/').next().and_then(|n| n.parse().ok());
        if let Some(lines) = at.and_then(|at: usize| lines.get_mut(&at)) {
            fill(lines, file);
        }
    }
    // 上限で並べなかったファイルは、「行の変化がない」と見分ける。
    let differs = |at: &usize| match (&changes[*at].before, &changes[*at].after) {
        (Some(Kind::File { sha256: a, .. }), Some(Kind::File { sha256: b, .. })) => a != b,
        (Some(Kind::File { bytes, .. }), None) | (None, Some(Kind::File { bytes, .. })) => {
            *bytes > 0
        }
        _ => true,
    };
    lines.retain(|at, lines| lines.truncated || !lines.hunks.is_empty() || !differs(at));
    Ok(lines)
}

fn diff(scratch: &Path, budget: &mut Budget) -> Result<Vec<DiffFile>, ImportError> {
    let git = fresh_git(scratch, "sha1", soon());
    git.text(&["init", "--quiet", "--template=", "--object-format=sha1"])
        .map_err(CopyError::from)?;
    let args = [
        "diff",
        "--no-index",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        // 文字かどうかは、もう見た。
        "--text",
        "--",
        "a",
        "b",
    ];
    let out = git.run(&args).map_err(CopyError::from)?;
    // 1 は「違いがある」。
    if out.cut || !matches!(out.code(), Some(0 | 1)) {
        let detail = format!("git diff: {}", out.stderr.trim());
        return Err(CopyError::from(crate::worktree_diff::ReadError::git(detail)).into());
    }
    Ok(parse(&out.stdout, budget))
}

fn fill(lines: &mut Lines, file: DiffFile) {
    lines.additions = file.additions;
    lines.deletions = file.deletions;
    lines.truncated = file.truncated;
    lines.hunks = file.hunks;
    for hunk in &mut lines.hunks {
        // `git` は、ここに近くの行を切って入れる。伏せそこなうので、数だけにする。
        hunk.header = format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        );
        for line in &mut hunk.lines {
            line.text = visible(&masked(&line.text), &['\t']);
        }
    }
}
