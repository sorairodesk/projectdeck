//! 組み立てに使うソースの見分け：どの crate を使うかと、前に組み立てたときから変わったか。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// ファイル（リポジトリの根からの道のり）ごとの様子。前のものと同じなら、変わっていない（消えたファイルと、
/// 古い時刻のファイルに置き換わったものも分かる）。
pub type Snapshot = BTreeMap<PathBuf, Seen>;

/// 1つのファイルの様子。時刻はナノ秒。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// 更新時刻。`mv` や `cp -p` は、元のファイルのものを引き継ぐ。
    written: u64,
    /// inode の変更時刻。`mv` や `cp -p` でも、置いた時刻になる。
    placed: u64,
    len: u64,
}

/// 更新時刻と置いた時刻が、これより離れていたら、別の所で書いたものを置いたと見る。
const PLACED_LATER: u64 = 20_000_000;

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

/// `firsts` と、それが使う crate のソースと、全部の crate に効くファイルの今の様子。依存は途中で増える
/// ので、毎回たどり直す。
pub fn snapshot(root: &Path, firsts: &[&str]) -> Snapshot {
    let mut out = Snapshot::new();
    for file in SHARED {
        note(root, &root.join(file), &mut out);
    }
    let crates: BTreeSet<String> = firsts
        .iter()
        .flat_map(|first| crates_used_by(root, first))
        .collect();
    for name in crates {
        walk(root, &root.join("crates").join(name), &mut out);
    }
    out
}

fn note(root: &Path, file: &Path, out: &mut Snapshot) {
    if let Ok(meta) = fs::symlink_metadata(file)
        && let Ok(rel) = file.strip_prefix(root)
    {
        let nanos = |secs: i64, rest: i64| (secs * 1_000_000_000 + rest) as u64;
        let seen = Seen {
            written: nanos(meta.mtime(), meta.mtime_nsec()),
            placed: nanos(meta.ctime(), meta.ctime_nsec()),
            len: meta.len(),
        };
        out.insert(rel.to_owned(), seen);
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Snapshot) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        // エディタの書きかけ（`.x.swp`）と、検査の道具の置き場所は見ない。
        if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" || name == "target" {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => walk(root, &entry.path(), out),
            Ok(_) => note(root, &entry.path(), out),
            Err(_) => {}
        }
    }
}

/// 最後の組み立てで cargo に見せたソースの控え（組み立てた物と一緒に置き、始め直しても使う）。
///
/// cargo は、ソースの更新時刻が前の組み立てより新しいときだけ組み立て直す。控えを戻す `mv` や `cp -p` は
/// 古い時刻のまま中身を替えるので、任せると前の中身のものが「組み立て済み」として出てくる。その crate を
/// ここで見つけ、組み立てた物を先に消させる（[`Record::distrusted`]）。
pub struct Record {
    pub file: PathBuf,
}

impl Record {
    /// 控えを書く。`began` は組み立てを始めた時刻（終わる前に書くときは `None`）。
    pub fn write(&self, sources: &Snapshot, began: Option<SystemTime>) -> io::Result<()> {
        let mut text = format!("{}\n", began.map_or(u64::MAX, nanos));
        for (file, seen) in sources {
            let Seen {
                written,
                placed,
                len,
            } = seen;
            text.push_str(&format!("{written} {placed} {len} {}\n", file.display()));
        }
        fs::write(&self.file, text)
    }

    /// `now` を組み立てるとき、cargo が変わったと気づかないかもしれない crate。控えがなければ `first` が使う
    /// crate の全部。
    ///
    /// その場で書いたファイル（更新時刻と置いた時刻が同じ）は疑わない：前の組み立ての始まりより新しければ、
    /// cargo が自分で気づくか、もう新しい中身を読んでいる。
    pub fn distrusted(&self, root: &Path, first: &str, now: &Snapshot) -> Vec<String> {
        let Some((began, before)) = self.read() else {
            return crates_used_by(root, first).into_iter().collect();
        };
        let crates: BTreeSet<&str> = now
            .iter()
            .filter(|(file, seen)| before.get(&file.display().to_string()) != Some(seen))
            .filter(|(_, seen)| {
                seen.written <= began || seen.placed > seen.written.saturating_add(PLACED_LATER)
            })
            .filter_map(|(file, _)| file.strip_prefix("crates").ok()?.iter().next()?.to_str())
            .collect();
        crates.into_iter().map(str::to_owned).collect()
    }

    fn read(&self) -> Option<(u64, BTreeMap<String, Seen>)> {
        let text = fs::read_to_string(&self.file).ok()?;
        let mut lines = text.lines();
        let began = lines.next()?.parse().ok()?;
        let files = lines
            .map(|line| {
                let mut parts = line.splitn(4, ' ');
                let seen = Seen {
                    written: parts.next()?.parse().ok()?,
                    placed: parts.next()?.parse().ok()?,
                    len: parts.next()?.parse().ok()?,
                };
                Some((parts.next()?.to_owned(), seen))
            })
            .collect::<Option<_>>()?;
        Some((began, files))
    }
}

fn nanos(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos() as u64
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
