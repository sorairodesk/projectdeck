//! 作っているアプリのページで選んだ要素の、ソースのファイル（#102）。ページが言うパスを、Track の worktree の
//! ファイルと突き合わせ、行の前後を読む。
//!
//! ページの言うことは信じない。
//!
//! - 使うのは `git` が並べるファイル（追跡しているか、無視していないもの）だけ。`.env` など無視している
//!   もの、`node_modules`、`.git`、worktree の外は出ない。
//! - 開くのは [`Root`]（途中の symlink をたどらない）から。
//! - 中身は伏字にしてから返す。返すのは Deck の画面にだけで、アプリのページには渡さない。

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use crate::worktree_diff::{self, Prepared, REQUEST_TIMEOUT, ReadError, Root};

use super::*;

/// 読むファイルの大きさの上限。
const FILE_MAX: u64 = 1024 * 1024;
/// 返す1行の長さの上限（文字）。
const LINE_CHARS: usize = 500;

impl Service {
    /// ページが言うパスを、worktree のファイルと突き合わせる（[`PREVIEW_SOURCE_RESOLVE_PATH`]）。
    pub fn resolve_preview_source(
        &self,
        request: &ResolvePreviewSourceRequest,
    ) -> Result<PreviewSourceMatches, ApiError> {
        if request.files.len() > PREVIEW_SOURCE_FILES_MAX {
            return Err(invalid(format!(
                "パスは {PREVIEW_SOURCE_FILES_MAX} 件までにする"
            )));
        }
        let place = self.preview_source_place(&request.track)?;
        let mut tops = vec![place.dir.display().to_string()];
        tops.extend(place.names);
        let said: Vec<Option<Said>> = request
            .files
            .iter()
            .map(|file| Said::read(file, &tops))
            .collect();
        let files = if said.iter().all(Option::is_none) {
            vec![PreviewSourceMatch::default(); said.len()]
        } else {
            listed(&place.dir, |root, names| {
                said.iter()
                    .map(|said| match said {
                        Some(said) => said.find(names, |name| root.open_file(name).is_some()),
                        None => PreviewSourceMatch::default(),
                    })
                    .collect()
            })?
        };
        Ok(PreviewSourceMatches {
            track: request.track.clone(),
            sessions: place.sessions,
            files,
        })
    }

    /// ソースの、ある行の前後（[`PREVIEW_SOURCE_PATH`]）。
    pub fn preview_source(&self, query: &PreviewSourceQuery) -> Result<PreviewSource, ApiError> {
        let place = self.preview_source_place(&query.track)?;
        let file = listed(&place.dir, |root, names| {
            names
                .contains(query.path.as_str())
                .then(|| root.open_file(&query.path))
                .flatten()
        })?;
        let Some((file, len)) = file else {
            return Err(api_error(
                ApiErrorKind::NotFound,
                "そのファイルは、この作業のフォルダにない（消したか、git が無視しているもの）",
            ));
        };
        let unshown =
            || conflict("このファイルは大きすぎるか、文字のファイルではないので見せられない");
        if len > FILE_MAX {
            return Err(unshown());
        }
        let mut bytes = Vec::new();
        file.take(FILE_MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                eprintln!("deck-service: アプリのソースを読めない: {error}");
                internal("ファイルを読めない")
            })?;
        if bytes.len() as u64 > FILE_MAX || bytes.contains(&0) {
            return Err(unshown());
        }
        let text = String::from_utf8(bytes).map_err(|_| unshown())?;
        Ok(excerpt(place.sessions, &query.path, &text, query.line))
    }
}

/// `git` が並べる `dir` のファイル（重なりを除く）と、開くための一番上のハンドルを `run` に渡す。
fn listed<T>(dir: &Path, run: impl FnOnce(&Root, &BTreeSet<&str>) -> T) -> Result<T, ApiError> {
    let failed = |error: ReadError| {
        eprintln!(
            "deck-service: アプリのソースの一覧を読めない: {}: {}",
            error.shown, error.detail
        );
        api_error(ApiErrorKind::Upstream, error.shown)
    };
    let Prepared { git, root } =
        worktree_diff::prepare(dir, Instant::now() + REQUEST_TIMEOUT).map_err(failed)?;
    let out = git
        .run(&[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .map_err(failed)?;
    if out.cut {
        // 途中までの一覧では、1つに決まったと言えない。
        return Err(conflict("ファイルが多すぎて、ソースを探せない"));
    }
    if !out.ok() {
        return Err(failed(ReadError::git(format!(
            "git ls-files: {}",
            out.stderr.trim()
        ))));
    }
    // マージの衝突の途中では、同じファイルが段ごとに並ぶ。
    let names = out
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
        .filter(|name| !name.is_empty())
        .collect();
    Ok(run(&root, &names))
}

/// ページが言うパス。
#[derive(Debug, PartialEq, Eq)]
struct Said {
    path: String,
    /// `path` が worktree の一番上からのものだと分かっている（worktree の絶対パスで始まっていた）。
    from_top: bool,
}

impl Said {
    /// 形を確かめてそろえる。使えない形なら `None`。`tops` は worktree の一番上の絶対パス。
    fn read(file: &str, tops: &[String]) -> Option<Self> {
        if file.chars().count() > PREVIEW_SOURCE_PATH_CHARS
            || file.contains(|c: char| c.is_control() || c == '\\')
        {
            return None;
        }
        let file = file.strip_prefix("file://").unwrap_or(file);
        let inside = tops.iter().find_map(|top| {
            let top = top.trim_end_matches('/');
            (!top.is_empty())
                .then(|| file.strip_prefix(top)?.strip_prefix('/'))
                .flatten()
        });
        let mut path = inside.unwrap_or_else(|| file.trim_start_matches('/'));
        while let Some(rest) = path.strip_prefix("./") {
            path = rest;
        }
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            from_top: inside.is_some(),
        })
    }

    /// 当たるファイル。一番上からと分かっていなければ、そのままの一致も、後ろの一致の1つに数える（dev
    /// server が `web/` で動くと `src/main.ts` は `web/src/main.ts` のことなので、一番上の `src/main.ts` に
    /// 決めない）。`there` は、今も開けるか（消したばかりのファイルも一覧に残る）。開けないものは返さないが、
    /// 残りの1つに決まったとも言わない（`more`）。
    fn find(&self, names: &BTreeSet<&str>, there: impl Fn(&str) -> bool) -> PreviewSourceMatch {
        let mut out = PreviewSourceMatch::default();
        let fits = |name: &&&str| match name.strip_suffix(self.path.as_str()) {
            Some("") => true,
            Some(before) => !self.from_top && before.ends_with('/'),
            None => false,
        };
        for name in names.iter().filter(fits) {
            if out.paths.len() == PREVIEW_SOURCE_PATHS_MAX {
                out.more = true;
                break;
            }
            match there(name) {
                true => out.paths.push((*name).to_owned()),
                false => out.more = true,
            }
        }
        out
    }
}

/// `line` の前後（なければ頭から）を、伏字にして切り出す。
fn excerpt(sessions: Vec<SessionId>, path: &str, text: &str, line: Option<u32>) -> PreviewSource {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    crate::redact::redact_lines(&mut lines);
    let total = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    let line = line.filter(|line| (1..=total).contains(line));
    let start = line
        .unwrap_or(1)
        .saturating_sub(PREVIEW_SOURCE_AROUND)
        .max(1);
    let end = line.unwrap_or(PREVIEW_SOURCE_AROUND) + PREVIEW_SOURCE_AROUND;
    let lines = lines
        .into_iter()
        .take(end as usize)
        .skip(start as usize - 1)
        .map(|mut line| {
            if let Some((at, _)) = line.char_indices().nth(LINE_CHARS) {
                line.truncate(at);
                line.push('…');
            }
            line
        })
        .collect();
    PreviewSource {
        sessions,
        path: path.to_owned(),
        line,
        start,
        lines,
        total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(file: &str) -> Option<(String, bool)> {
        let tops = ["/real/w".to_owned(), "/w/".to_owned()];
        Said::read(file, &tops).map(|said| (said.path, said.from_top))
    }

    #[test]
    fn a_path_from_the_page_is_put_in_shape_or_refused() {
        let ok = |file: &str, path: &str, from_top: bool| {
            assert_eq!(said(file), Some((path.to_owned(), from_top)), "{file}");
        };
        ok("/src/App.tsx", "src/App.tsx", false);
        ok("./src/App.tsx", "src/App.tsx", false);
        ok("/real/w/src/App.tsx", "src/App.tsx", true);
        ok("file:///w/src/App.tsx", "src/App.tsx", true);
        // 名前の途中までが同じ、隣のフォルダ。
        ok("/w-other/src/App.tsx", "w-other/src/App.tsx", false);
        ok("app/(shop)/100%.tsx", "app/(shop)/100%.tsx", false);
        for bad in [
            "",
            "/",
            "/w/",
            "/w/../secret",
            "src/../../secret",
            "src//App.tsx",
            "src/./App.tsx",
            "src/",
            "C:\\a.tsx",
            "a\nb",
            "a\0b",
        ] {
            assert_eq!(said(bad), None, "{bad:?}");
        }
        assert_eq!(said(&"a".repeat(PREVIEW_SOURCE_PATH_CHARS + 1)), None);
        // ほどかないので、ただの名前として探す（一覧にはない）。
        ok("%2e%2e/secret", "%2e%2e/secret", false);
    }

    #[test]
    fn a_path_is_decided_only_when_one_file_fits() {
        let names = BTreeSet::from([
            "index.ts",
            "src/main.ts",
            "web/src/main.ts",
            "web/src/only.ts",
            "web/src/gone.ts",
            "web/src/xonly.ts",
        ]);
        let find = |file: &str, from_top: bool| {
            let said = Said {
                path: file.to_owned(),
                from_top,
            };
            said.find(&names, |name| !name.ends_with("gone.ts")).paths
        };
        assert_eq!(find("src/only.ts", false), ["web/src/only.ts"]);
        // 一番上にもあるからといって、そちらに決めない。
        assert_eq!(
            find("src/main.ts", false),
            ["src/main.ts", "web/src/main.ts"]
        );
        assert_eq!(find("src/main.ts", true), ["src/main.ts"]);
        assert!(find("src/only.ts", true).is_empty());
        assert!(find("src/gone.ts", false).is_empty());
        // 消したばかりのものがあれば、残りの1つに決まったとも言わない。
        let main = Said {
            path: "src/main.ts".to_owned(),
            from_top: false,
        };
        let found = main.find(&names, |name| !name.starts_with("web/"));
        assert_eq!((found.paths.len(), found.more), (1, true));
        assert!(find("nly.ts", false).is_empty());

        let many: Vec<String> = (0..7).map(|n| format!("p{n}/index.ts")).collect();
        let many: BTreeSet<&str> = many.iter().map(String::as_str).collect();
        let said = Said {
            path: "index.ts".to_owned(),
            from_top: false,
        };
        let found = said.find(&many, |_| true);
        assert_eq!(
            (found.paths.len(), found.more),
            (PREVIEW_SOURCE_PATHS_MAX, true)
        );
    }

    fn shown(text: &str, line: Option<u32>) -> PreviewSource {
        excerpt(Vec::new(), "a", text, line)
    }

    /// 頭の行に見えるものが並ぶ長い行でも、時間をかけない（読む枠を塞がないように）。
    #[test]
    fn a_long_line_of_key_heads_is_quick() {
        let heads = format!("{}BEGIN", "-".repeat(5)).repeat(FILE_MAX as usize / 10);
        let started = Instant::now();
        shown(&heads, None);
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn lines_around_keep_their_numbers() {
        let text: String = (1..=100).map(|n| format!("{n}\n")).collect();
        let part = shown(&text, Some(50));
        assert_eq!((part.start, part.total, part.line), (30, 100, Some(50)));
        assert_eq!((part.lines[0].as_str(), part.lines.len()), ("30", 41));
        assert_eq!(part.lines[20], "50");
        let near = shown(&text, Some(95));
        assert_eq!((near.start, near.lines.len()), (75, 26));
        for line in [None, Some(0), Some(101), Some(u32::MAX)] {
            let head = shown(&text, line);
            assert_eq!((head.line, head.start, head.lines.len()), (None, 1, 40));
        }
        let empty = shown("", Some(1));
        assert_eq!((empty.total, empty.lines.len(), empty.start), (0, 0, 1));
        let long = shown(&"あ".repeat(LINE_CHARS + 1), None);
        assert_eq!(long.lines[0].chars().count(), LINE_CHARS + 1);
        assert!(long.lines[0].ends_with('…'));
    }

    /// 切り出す所が鍵の途中でも伏せ、鍵のあとの行の番号はずれない。
    #[test]
    fn a_key_is_hidden_even_from_its_middle() {
        let dashes = "-".repeat(5);
        let mut lines = vec![format!("{dashes}BEGIN PRIVATE KEY{dashes}")];
        lines.extend((0..60).map(|n| format!("MIIEvsecret{n}")));
        lines.push(format!("{dashes}END PRIVATE KEY{dashes}"));
        lines.push("after".to_owned());
        let part = shown(&lines.join("\n"), Some(50));
        assert!(!part.lines.iter().any(|line| line.contains("secret")));
        assert_eq!(part.total, 63);
        assert_eq!(part.lines.last().unwrap(), "after");
        assert_eq!(part.start as usize + part.lines.len() - 1, 63);

        // 前のものの終わりと、鍵の頭が1行につながっている。
        let joined = format!(
            "{dashes}END CERTIFICATE{dashes}{dashes}BEGIN PRIVATE KEY{dashes}\nMIIEvsecret\n{dashes}END PRIVATE KEY{dashes}\nafter"
        );
        let part = shown(&joined, None);
        assert!(!part.lines.iter().any(|line| line.contains("secret")));
        assert_eq!(part.lines[3], "after");
    }
}
