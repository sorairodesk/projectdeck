//! 組み立てに使うソースの見分け：どの crate を使うかと、前に組み立てたときから変わったか。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// ファイル（リポジトリの根からの道のり）ごとの更新時刻と大きさ。前のものと同じなら、変わっていない
/// （消えたファイルと、古い時刻のファイルに置き換わったものも分かる）。
pub type Snapshot = BTreeMap<PathBuf, (SystemTime, u64)>;

/// 控えから読んだもの：道のりごとの更新時刻（ナノ秒）と大きさ。
type Noted = BTreeMap<String, (u64, u64)>;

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
        && let Ok(changed) = meta.modified()
        && let Ok(rel) = file.strip_prefix(root)
    {
        out.insert(rel.to_owned(), (changed, meta.len()));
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
    /// 控えを書く。`until` は組み立てが終わった時刻（始める前に書くときは `None`）。
    pub fn write(&self, sources: &Snapshot, until: Option<SystemTime>) -> io::Result<()> {
        let mut text = format!("{}\n", until.map_or(u64::MAX, nanos));
        for (file, (changed, len)) in sources {
            text.push_str(&format!("{} {len} {}\n", nanos(*changed), file.display()));
        }
        fs::write(&self.file, text)
    }

    /// `now` を組み立てるとき、cargo が変わったと気づかないかもしれない crate。控えがなければ `first` が使う
    /// crate の全部。
    pub fn distrusted(&self, root: &Path, first: &str, now: &Snapshot) -> Vec<String> {
        let Some((until, before)) = self.read() else {
            return crates_used_by(root, first).into_iter().collect();
        };
        let crates: BTreeSet<&str> = now
            .iter()
            .filter(|(_, (changed, _))| nanos(*changed) <= until)
            .filter(|(file, (changed, len))| {
                before.get(&file.display().to_string()) != Some(&(nanos(*changed), *len))
            })
            .filter_map(|(file, _)| file.strip_prefix("crates").ok()?.iter().next()?.to_str())
            .collect();
        crates.into_iter().map(str::to_owned).collect()
    }

    fn read(&self) -> Option<(u64, Noted)> {
        let text = fs::read_to_string(&self.file).ok()?;
        let mut lines = text.lines();
        let until = lines.next()?.parse().ok()?;
        let files = lines
            .map(|line| {
                let mut parts = line.splitn(3, ' ');
                let numbers = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
                Some((parts.next()?.to_owned(), numbers))
            })
            .collect::<Option<_>>()?;
        Some((until, files))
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
