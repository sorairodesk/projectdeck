//! 保存先の移行・バックアップ・復元のコマンド。サービスの切り替えはしない。

use std::path::Path;
use std::process::ExitCode;

use deck_store::{StoreError, backup_database, import_legacy, restore_database};

const USAGE: &str = "使い方:
  deck-store-admin import-legacy <旧 catalog.sqlite3> <新しい保存先.sqlite3>
  deck-store-admin backup <保存先.sqlite3> <バックアップのフォルダ>
  deck-store-admin restore <バックアップ.sqlite3> <新しい保存先.sqlite3>
どれも既存のファイルを上書きしない。";

fn run(command: &str, from: &Path, to: &Path) -> Result<Option<String>, StoreError> {
    Ok(Some(match command {
        "import-legacy" => {
            let report = import_legacy(from, to)?;
            format!(
                "移行した: 企画 {}、作業 {}、旧 Codex の紐づけ {}、旧 Claude の紐づけ {}（rev {}）",
                report.projects, report.works, report.codex_links, report.claude_links, report.rev
            )
        }
        "backup" => format!("バックアップした: {}", backup_database(from, to)?.display()),
        "restore" => {
            restore_database(from, to)?;
            format!("復元した: {}", to.display())
        }
        _ => return Ok(None),
    }))
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [command, from, to] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&command.to_string_lossy(), Path::new(from), Path::new(to)) {
        Ok(Some(message)) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
