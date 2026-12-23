//! 組み立てに使うソースの見分け：どの crate を使うかと、前に組み立てたときから変わったか。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// ファイルごとの更新時刻と大きさ。前のものと同じなら、変わっていない（消えたファイルと、古い時刻の
/// ファイルに置き換わったものも分かる）。
pub type Snapshot = BTreeMap<PathBuf, (SystemTime, u64)>;

/// 全部の crate に効くファイル。
const SHARED: [&str; 2] = ["Cargo.toml", "Cargo.lock"];

/// `first` と、それが使うこのリポジトリの crate の名前（`Cargo.toml` の依存の行をたどる）。
pub fn crates_used_by(root: &Path, first: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut left = vec![first.to_owned()];
    while let Some(name) = left.pop() {
        let Ok(text) = fs::read_to_string(root.join("crates").join(&name).join("Cargo.toml"))
        else {
            continue;
        };
        left.extend(
            text.lines()
                .filter(|line| line.starts_with("deck-"))
                .filter_map(|line| line.split(['.', '=', ' ']).next())
                .filter(|used| !found.contains(*used))
                .map(str::to_owned),
        );
        found.insert(name);
    }
    found
}

/// `crates` のソースと、全部の crate に効くファイルの今の様子。
pub fn snapshot(root: &Path, crates: &BTreeSet<String>) -> Snapshot {
    let mut out = Snapshot::new();
    for file in SHARED {
        note(&root.join(file), &mut out);
    }
    for name in crates {
        walk(&root.join("crates").join(name), &mut out);
    }
    out
}

fn note(file: &Path, out: &mut Snapshot) {
    if let Ok(meta) = fs::symlink_metadata(file)
        && let Ok(changed) = meta.modified()
    {
        out.insert(file.to_owned(), (changed, meta.len()));
    }
}

fn walk(dir: &Path, out: &mut Snapshot) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        // エディタの書きかけ（`.x.swp`）と、検査の道具の置き場所は見ない。
        if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" || name == "target" {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => walk(&entry.path(), out),
            Ok(_) => note(&entry.path(), out),
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本物の `Cargo.toml` から、画面が使う crate が出る。
    #[test]
    fn finds_the_crates_the_screen_uses() {
        let web = crates_used_by(&crate::build::repo_root(), "deck-web");
        let web: Vec<String> = web.into_iter().collect();
        assert_eq!(web, ["deck-api", "deck-pick", "deck-web"]);
    }
}
