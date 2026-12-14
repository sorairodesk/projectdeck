//! 区画の表（`docs/lanes.md`）を読み、ファイルを区画に直す（#248 の続き）。
//!
//! 読み方は `docs/lanes.md` の「読み方」と、CI の `.github/scripts/lanes_unlisted.py` に合わせる。
//!
//! - 見出しの1列目が「区画」で始まる表だけを読む。1列目の最初の `...` が区画の名前、「範囲」で始まる
//!   列の `...` が範囲。見出しの「範囲（`crates/x/` から）」の `crates/x/` を範囲の頭に付ける。
//!   「（リポジトリの直下の）」が続くものと `crates/` で始まるものは、リポジトリの直下からのまま読む。
//! - `**` で終わる範囲は、そのフォルダの中をすべて含む。`x.rs` は同じ名前のフォルダ `x/` の中も含む
//!   （ただし `x/` の中のほかのファイルを表が書いているときは含まない）。
//! - deck-web の `src/x.rs` は対の `src/view/x.rs` も含む。deck-service の `tests/api/<名前>.rs` は、
//!   `src` の中の同じ名前のファイルの区画に入る。
//! - 範囲が重なるときは、より細かい範囲の区画に入る（同じ名前 → `x.rs` のフォルダ → `**` の順。
//!   同じ種類なら長い範囲）。
//! - 表にない deck-service のファイルは `core`、deck-web のファイルは `web.shell` に入る。そのほかの
//!   表にないファイルは区画なし（[`Lane::Unlisted`]）。

use std::collections::BTreeSet;

const ROOT_NOTE: &str = "（リポジトリの直下の）";
const WEB_BASE: &str = "crates/deck-web/";
const SERVICE_BASE: &str = "crates/deck-service/";

/// ファイルの区画。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Lane {
    /// 表の区画（または表にないときの既定の区画）。
    Named(String),
    /// 表にも既定にもない。
    Unlisted,
}

/// 読んだ表。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaneTable {
    /// 区画の名前と範囲（リポジトリの直下からの道のり。読み方の決まりで足したものを含む）。
    entries: Vec<(String, String)>,
    /// 表がほかのファイルを書いているフォルダ（`x.rs` の決まりで含めないもの）。
    shared: BTreeSet<String>,
}

fn cells(line: &str) -> Vec<&str> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

/// `...` で囲んだ部分と、その後ろの文字。
fn ticks(cell: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = cell;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        out.push((&after[..end], &after[end + 1..]));
        rest = &after[end + 1..];
    }
    out
}

fn is_rule(cell: &str) -> bool {
    !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':' | ' '))
}

impl LaneTable {
    /// `docs/lanes.md` の本文を読む。
    pub(crate) fn parse(text: &str) -> Self {
        let mut raw: Vec<(String, String)> = Vec::new();
        // 今の表の、区画の列があるか・範囲の列・範囲の頭。
        let mut header: Option<Option<(usize, String)>> = None;
        for line in text.lines() {
            if !line.trim_start().starts_with('|') {
                header = None;
                continue;
            }
            let row = cells(line);
            let Some(current) = &header else {
                let lane_table = row.first().is_some_and(|c| c.starts_with("区画"));
                let column = row.iter().position(|c| c.starts_with("範囲"));
                header = Some(match (lane_table, column) {
                    (true, Some(column)) => {
                        let base = ticks(row[column])
                            .first()
                            .map(|(path, _)| path.to_string())
                            .unwrap_or_default();
                        Some((column, base))
                    }
                    _ => None,
                });
                continue;
            };
            let Some((column, base)) = current else {
                continue;
            };
            let (Some(name_cell), Some(cell)) = (row.first(), row.get(*column)) else {
                continue;
            };
            if is_rule(cell) {
                continue;
            }
            let Some((lane, _)) = ticks(name_cell).first().copied() else {
                continue;
            };
            for (path, after) in ticks(cell) {
                let rooted = after.starts_with(ROOT_NOTE) || path.starts_with("crates/");
                let full = if rooted {
                    path.to_string()
                } else {
                    format!("{base}{path}")
                };
                raw.push((lane.to_string(), full));
            }
        }
        let mut entries = raw.clone();
        for (lane, entry) in &raw {
            if let Some(rest) = entry.strip_prefix(&format!("{WEB_BASE}src/"))
                && entry.ends_with(".rs")
                && !rest.starts_with("view/")
            {
                entries.push((lane.clone(), format!("{WEB_BASE}src/view/{rest}")));
            }
            if let Some(rest) = entry.strip_prefix(&format!("{SERVICE_BASE}src/"))
                && let Some(stem) = rest.rsplit('/').next().and_then(|f| f.strip_suffix(".rs"))
            {
                entries.push((lane.clone(), format!("{SERVICE_BASE}tests/api/{stem}.rs")));
            }
        }
        let folders: BTreeSet<String> = entries
            .iter()
            .filter_map(|(_, e)| e.strip_suffix(".rs").map(|stem| format!("{stem}/")))
            .collect();
        let shared = folders
            .into_iter()
            .filter(|dir| entries.iter().any(|(_, e)| e.starts_with(dir.as_str())))
            .collect();
        Self { entries, shared }
    }

    /// 表に区画があるか（読めた表が空でないか）。
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// ファイル（リポジトリの直下からの道のり）の区画。
    pub(crate) fn lane_of(&self, path: &str) -> Lane {
        // (細かさの段、範囲の長さ)。大きいほど細かい。
        let mut best: Option<((u8, usize), &str)> = None;
        for (lane, entry) in &self.entries {
            let rank = if path == entry {
                Some(3)
            } else if let Some(dir) = entry.strip_suffix("/**") {
                path.starts_with(&format!("{dir}/")).then_some(1)
            } else if let Some(stem) = entry.strip_suffix(".rs") {
                let dir = format!("{stem}/");
                (path.starts_with(&dir) && !self.shared.contains(&dir)).then_some(2)
            } else {
                None
            };
            if let Some(rank) = rank {
                let key = (rank, entry.len());
                if best.is_none_or(|(b, _)| key > b) {
                    best = Some((key, lane));
                }
            }
        }
        match best {
            Some((_, lane)) => Lane::Named(lane.to_string()),
            None if path.starts_with(SERVICE_BASE) => Lane::Named("core".into()),
            None if path.starts_with(WEB_BASE) => Lane::Named("web.shell".into()),
            None => Lane::Unlisted,
        }
    }
}

/// 区画を持たなくてよい変更のファイル（`docs/lanes.md`「区画を持たなくてよい変更」）。行を足すだけの
/// 変更かは見分けず、ファイルで外す（見逃しはあり得るが、知らせすぎない側に倒す）。
pub(crate) fn exempt(path: &str) -> bool {
    path == "docs/lanes.md"
        || path.strip_prefix("crates/").is_some_and(|rest| {
            rest.split_once('/')
                .is_some_and(|(_, inner)| inner == "src/lib.rs")
        })
        || matches!(
            path,
            "crates/deck-service/src/service.rs"
                | "crates/deck-service/src/http/mod.rs"
                | "crates/deck-service/tests/api/main.rs"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
# 区画の表

| 区画 | 範囲 | 持つ作業 |
|---|---|---|
| `api` | `crates/deck-api/**`、`schema/api/**` | 型 |
| `docs` | `docs/**`（ほかの区画に書いたものを除く）、`README.md` | 文書 |
| `ci` | `.github/**`、`Cargo.toml`（リポジトリの直下の）、`Cargo.lock` | CI |

| 区画 | 責任 | 範囲（`crates/deck-service/` から） |
|---|---|---|
| `attention` | 判断待ち | `src/attention.rs`、`src/service/attention.rs`、`src/service/calibration.rs` |
| `tracks` | Track | `src/service/tracks.rs`、`src/service/lane_lock.rs`、`src/service/merge_queue.rs` |
| `merge` | キュー | `src/service/merge_queue/run.rs` |
| `core` | 土台 | `src/service.rs`、`src/lib.rs` |

| 区画 | 責任 | 範囲（`crates/deck-web/` から） |
|---|---|---|
| `web.board` | 看板 | `src/board.rs`、`style/200-board.css` |

| ほか | 範囲 |
|---|---|
| `x` | `src/never.rs` |
";

    fn lane(name: &str) -> Lane {
        Lane::Named(name.into())
    }

    #[test]
    fn files_are_put_in_the_finest_lane() {
        let table = LaneTable::parse(TEXT);
        let of = |p: &str| table.lane_of(p);
        assert_eq!(of("crates/deck-api/src/track.rs"), lane("api"));
        assert_eq!(of("Cargo.toml"), lane("ci"));
        assert_eq!(of("docs/attention.md"), lane("docs"));
        assert_eq!(
            of("crates/deck-service/src/service/calibration.rs"),
            lane("attention")
        );
        // テストは src の同じ名前のファイルの区画。
        assert_eq!(
            of("crates/deck-service/tests/api/calibration.rs"),
            lane("attention")
        );
        // `x.rs` はフォルダの中も含むが、ほかの区画が中に書かれていればそちらが細かい。
        assert_eq!(
            of("crates/deck-service/src/service/tracks/triage.rs"),
            lane("tracks")
        );
        assert_eq!(
            of("crates/deck-service/src/service/merge_queue/run.rs"),
            lane("merge")
        );
        // 中にほかの区画があるフォルダのほかのファイルは、`x.rs` に含めない（表にないので core）。
        assert_eq!(
            of("crates/deck-service/src/service/merge_queue/tests.rs"),
            lane("core")
        );
        // `src/service.rs` のフォルダにはほかの区画があるので、表にないものは core（既定）。
        assert_eq!(
            of("crates/deck-service/src/service/new_thing.rs"),
            lane("core")
        );
        // deck-web の src/x.rs は view/x.rs も含む。表にないものは web.shell。
        assert_eq!(of("crates/deck-web/src/view/board.rs"), lane("web.board"));
        assert_eq!(of("crates/deck-web/src/nothing.rs"), lane("web.shell"));
        assert_eq!(of("deploy/run.sh"), Lane::Unlisted);
        // 1列目が「区画」でない表は読まない。
        assert_eq!(of("src/never.rs"), Lane::Unlisted);
    }

    #[test]
    fn declaration_files_and_the_table_itself_are_exempt() {
        assert!(exempt("docs/lanes.md"));
        assert!(exempt("crates/deck-cli/src/lib.rs"));
        assert!(exempt("crates/deck-service/src/service.rs"));
        assert!(exempt("crates/deck-service/tests/api/main.rs"));
        assert!(!exempt("crates/deck-service/src/service/tracks.rs"));
        assert!(!exempt("docs/attention.md"));
    }

    #[test]
    fn the_real_table_reads() {
        let text = include_str!("../../../../../docs/lanes.md");
        let table = LaneTable::parse(text);
        assert!(!table.is_empty());
        assert_eq!(
            table.lane_of("crates/deck-service/src/service/lane_drift.rs"),
            lane("tracks")
        );
        assert_eq!(
            table.lane_of("crates/deck-service/src/service/lane_drift/table.rs"),
            lane("tracks")
        );
        assert_eq!(table.lane_of("crates/deck-cli/src/cost.rs"), lane("cli"));
        assert_eq!(table.lane_of("crates/deck-api/src/track.rs"), lane("api"));
    }
}
