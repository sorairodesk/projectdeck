//! 作業フォルダの重なり。

use std::path::{Path, PathBuf};

/// `dir` が、`dirs`（[`both_paths`] で作る）のどれかと同じか、その中か、その外側か。`dirs` が空なら、ファイルを見ない。
pub fn overlaps<'a>(dirs: impl IntoIterator<Item = &'a PathBuf>, dir: &Path) -> bool {
    let mut dirs = dirs.into_iter().peekable();
    if dirs.peek().is_none() {
        return false;
    }
    let ours = both_paths(dir);
    dirs.any(|theirs| {
        ours.iter()
            .any(|ours| ours.starts_with(theirs) || theirs.starts_with(ours))
    })
}

/// 書いてあるパスと、リンクをたどったパス。まだないフォルダは、ある親までたどる。
pub fn both_paths(dir: &Path) -> [PathBuf; 2] {
    let real = dir.ancestors().find_map(|found| {
        let real = std::fs::canonicalize(found).ok()?;
        let rest = dir.strip_prefix(found).ok()?;
        Some(match rest.as_os_str().is_empty() {
            true => real,
            false => real.join(rest),
        })
    });
    [dir.to_path_buf(), real.unwrap_or_else(|| dir.to_path_buf())]
}
