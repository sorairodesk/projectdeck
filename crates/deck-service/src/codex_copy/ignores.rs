//! 控えの時の `.gitignore` で無視されるもの。Codex がビルドした物（`target/` など）を、読まずに外すため。

use std::collections::HashSet;
use std::fs;
use std::io::{Seek, Write};
use std::time::Instant;

use tempfile::TempDir;

use super::walk::Listed;
use super::{Base, CopyError, NotSeen, failed};
use crate::worktree_diff::{Git, REQUEST_TIMEOUT, fresh_git};

/// `git` に一度に聞く数。道のりがどれも一番長くても、答えが出力の上限に収まる。
const ASK_AT_ONCE: usize = 1_000;

/// 控えの `.gitignore` だけを置いた、使い捨てのリポジトリ。
pub struct IgnoreRules {
    dir: TempDir,
    /// 控えにあるファイルと、その途中のフォルダ。無視の決まりに当たっても外さない。
    tracked: HashSet<String>,
}

impl Base {
    /// [`walk`](super::walk()) に渡す、無視の決まり。
    pub fn ignore_rules(&self) -> Result<IgnoreRules, CopyError> {
        let dir = tempfile::tempdir().map_err(failed(&std::env::temp_dir()))?;
        git(&dir, Instant::now() + REQUEST_TIMEOUT).text(&[
            "init",
            "--quiet",
            "--template=",
            // 下の `git` の、属性を読ませない印（空の tree の番号）と合わせる。
            "--object-format=sha1",
        ])?;
        for ignore in &self.ignores {
            let path = dir.path().join(&ignore.path);
            let folder = path.parent().unwrap_or(dir.path());
            fs::create_dir_all(folder).map_err(failed(folder))?;
            fs::write(&path, &ignore.text).map_err(failed(&path))?;
        }
        let mut tracked = HashSet::new();
        for found in &self.files {
            let folders = found.path.match_indices('/').map(|(at, _)| at);
            tracked.extend(folders.map(|end| found.path[..end].to_string()));
            tracked.insert(found.path.clone());
        }
        Ok(IgnoreRules { dir, tracked })
    }
}

fn git(dir: &TempDir, until: Instant) -> Git<'_> {
    let mut git = fresh_git(dir.path(), "sha1", until);
    // 置かないと、利用者の `~/.config/git/ignore` を読む。
    git.add_config("core.excludesFile=/dev/null".into());
    git
}

impl IgnoreRules {
    /// `listed` のうち、無視されるものの道のり。
    pub(super) fn ignored(
        &self,
        listed: &[Listed],
        until: Instant,
    ) -> Result<HashSet<String>, NotSeen> {
        let asked: Vec<&Listed> = listed
            .iter()
            .filter(|one| !self.tracked.contains(&one.path))
            .collect();
        let mut ignored = HashSet::new();
        for asked in asked.chunks(ASK_AT_ONCE) {
            // 頭の `./` は、`:` で始まる名前を git の特別な書き方と読ませないため。終わりの `/` は、フォルダの印。
            let names: String = asked
                .iter()
                .map(|one| format!("./{}{}\0", one.path, if one.folder { "/" } else { "" }))
                .collect();
            let answer = self.ask(&names, until)?;
            for name in answer
                .split('\0')
                .filter_map(|name| name.strip_prefix("./"))
            {
                ignored.insert(name.trim_end_matches('/').to_string());
            }
        }
        Ok(ignored)
    }

    fn ask(&self, names: &str, until: Instant) -> Result<String, NotSeen> {
        let put = || {
            let mut file = tempfile::tempfile()?;
            file.write_all(names.as_bytes())?;
            file.rewind()?;
            Ok(file)
        };
        let names = put().map_err(|error: std::io::Error| NotSeen::Failed(error.to_string()))?;
        let args = ["check-ignore", "--stdin", "-z", "--no-index"];
        let out = match git(&self.dir, until).run_with(&args, names.into()) {
            Ok(out) => out,
            Err(_) if Instant::now() >= until => return Err(NotSeen::TooSlow),
            Err(error) => return Err(NotSeen::Failed(error.shown.into())),
        };
        // 1 は「ひとつも無視されない」。
        if !matches!(out.code(), Some(0 | 1)) {
            return Err(NotSeen::Failed(format!(
                "git check-ignore: {}",
                out.stderr.trim()
            )));
        }
        String::from_utf8(out.stdout)
            .map_err(|_| NotSeen::Failed("git check-ignore の答えを読み解けない".into()))
    }
}
