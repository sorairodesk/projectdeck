//! 保存先の移行・バックアップ・復元のコマンド。サービスの切り替えはしない。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use deck_store::{
    AuditLevel, AuditReport, StoreError, audit_database, backup_data_files, backup_database,
    drill_backup, import_legacy, newest_backup, place_backup, prune_backups, restore_database,
};

const USAGE: &str = "使い方:
  deck-store-admin import-legacy <旧 catalog.sqlite3> <新しい保存先.sqlite3>
  deck-store-admin backup <保存先.sqlite3> <バックアップのフォルダ>
  deck-store-admin backup-files <data_dir> <バックアップのフォルダ>
  deck-store-admin place <バックアップ deck-<時刻>.sqlite3> <フォルダ>
  deck-store-admin restore <バックアップ.sqlite3> <新しい保存先.sqlite3>
  deck-store-admin drill <バックアップ.sqlite3 か バックアップのフォルダ>
  deck-store-admin prune <バックアップのフォルダ> <残す数>
  deck-store-admin audit [--json] <バックアップ.sqlite3 か バックアップのフォルダ>
どれも既存のファイルを上書きしない。drill は一時フォルダに復元して開くだけで、元の写しは書き換えない。
place は写しを同じ名前でほかのフォルダに写す（同じディスクに写してから、遅い置き場所へ動かすとき）。
prune は写し（deck-*.sqlite3 と deck-files-<時刻>/）を種類ごとに新しい順に残し、ほかのファイルには触らない
（1時間より前の書きかけ .deck-partial-* は片付ける）。
audit は写しの整合性（SQLite の検査、参照切れ、状態の矛盾）を数えて出すだけで、直さない。--json なら1行の JSON。
SQLite の検査で壊れていたときだけ 0 以外で終わる。";

fn names(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// コマンドの失敗。そのまま出す文と、保存の失敗。
enum Failure {
    Message(String),
    /// 結果は標準出力に出し、0 以外で終わる（壊れていた監査）。
    Report(String),
    Store(StoreError),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Failure::Store(error)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Message(message) | Failure::Report(message) => f.write_str(message),
            Failure::Store(error) => error.fmt(f),
        }
    }
}

/// 使い方に合わない引数なら `Ok(None)`。
fn run(args: &[OsString]) -> Result<Option<String>, Failure> {
    let command = args.first().map(|c| c.to_string_lossy().into_owned());
    let paths: Vec<&Path> = args.iter().skip(1).map(Path::new).collect();
    Ok(Some(match (command.as_deref(), paths.as_slice()) {
        (Some("import-legacy"), [from, to]) => {
            let report = import_legacy(from, to)?;
            format!(
                "移行した: 企画 {}、作業 {}、旧 Codex の紐づけ {}、旧 Claude の紐づけ {}（rev {}）",
                report.projects, report.works, report.codex_links, report.claude_links, report.rev
            )
        }
        (Some("backup"), [from, to]) => {
            format!("バックアップした: {}", backup_database(from, to)?.display())
        }
        (Some("place"), [backup, dir]) => {
            format!("写しを置いた: {}", place_backup(backup, dir)?.display())
        }
        (Some("backup-files"), [data_dir, to]) => {
            let report = backup_data_files(data_dir, to)?;
            let mut message = format!(
                "DB の外のファイルを写した: {}（{}、{} ファイル、{} バイト）",
                report.dir.display(),
                if report.copied.is_empty() {
                    "写すものがなかった".to_owned()
                } else {
                    report.copied.join(", ")
                },
                report.files,
                report.bytes
            );
            if !report.unknown.is_empty() {
                message.push_str(&format!(
                    "\n知らない名前なので写していない: {}",
                    report.unknown.join(", ")
                ));
            }
            if !report.links.is_empty() {
                message.push_str(&format!(
                    "\nsymlink なので写していない（指す先を別に守る）: {}",
                    report.links.join(", ")
                ));
            }
            message
        }
        (Some("restore"), [from, to]) => {
            restore_database(from, to)?;
            format!("復元した: {}", to.display())
        }
        (Some("drill"), [backup]) => {
            // フォルダなら先に写しを選び、どの写しで失敗したかを出す。
            let backup = if backup.is_dir() {
                newest_backup(backup)?
            } else {
                backup.to_path_buf()
            };
            let report = drill_backup(&backup).map_err(|error| {
                Failure::Message(format!(
                    "復元を確かめられなかった（{}）: {error}",
                    backup.display()
                ))
            })?;
            format!(
                "復元を確かめた: {} を一時フォルダに戻して開けた（形 v{} → v{}、rev {}、企画 {}、作業 {}、\
                 セッション {}、開いた判断待ち {}、出来事 {}）",
                report.backup.display(),
                report.backup_version.0,
                report.schema_version.0,
                report.rev,
                report.projects,
                report.works,
                report.sessions,
                report.open_attention,
                report.events
            )
        }
        (Some("audit"), [backup]) => audit(backup, false)?,
        (Some("audit"), [flag, backup]) if flag.as_os_str() == "--json" => audit(backup, true)?,
        (Some("prune"), [dir, keep]) => {
            let keep: usize = keep.to_string_lossy().parse().map_err(|_| {
                StoreError::Conflict(format!("残す数は数で書く: {}", keep.display()))
            })?;
            let report = prune_backups(dir, keep)?;
            let mut message = if report.removed.is_empty() {
                format!("消す写しはなかった（残した {} 個）", report.kept.len())
            } else {
                format!(
                    "古い写しを {} 個消した: {}（残した {} 個）",
                    report.removed.len(),
                    names(&report.removed),
                    report.kept.len()
                )
            };
            if !report.stale.is_empty() {
                message.push_str(&format!(
                    "\n途中で止まって残った書きかけを消した: {}",
                    names(&report.stale)
                ));
            }
            message
        }
        _ => return Ok(None),
    }))
}

/// 監査して、要約か JSON を返す。壊れていたら [`Failure::Report`]。
fn audit(backup: &Path, json: bool) -> Result<String, Failure> {
    let report = audit_database(backup).map_err(|error| {
        Failure::Message(format!("監査できなかった（{}）: {error}", backup.display()))
    })?;
    let text = if json {
        serde_json::to_string(&report)
            .map_err(|error| Failure::Message(format!("JSON にできない: {error}")))?
    } else {
        audit_summary(&report)
    };
    if report.broken() {
        Err(Failure::Report(text))
    } else {
        Ok(text)
    }
}

fn audit_summary(report: &AuditReport) -> String {
    let mut text = format!(
        "監査した: {}（形 v{}、rev {}）。見つけたもの {} 件",
        report.backup.display(),
        report.schema_version,
        report.rev.0,
        report.found()
    );
    for check in report.checks.iter().filter(|c| c.count > 0) {
        let level = match check.level {
            AuditLevel::Broken => "壊れ",
            AuditLevel::Reference => "参照切れ",
            AuditLevel::Contradiction => "矛盾",
        };
        text.push_str(&format!(
            "\n- [{level}] {}: {} 件（例: {}）",
            check.title,
            check.count,
            check.samples.join("、")
        ));
    }
    if report.skipped_references {
        text.push_str("\n壊れていたので、参照切れと状態の矛盾は調べていない。");
    }
    text
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match run(&args) {
        Ok(Some(message)) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Report(report)) => {
            println!("{report}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
