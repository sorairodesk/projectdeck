//! Orca から Deck へ引き継ぐための書き出し。Orca が入っている PC で1回だけ動かす道具で、Deck の
//! サービスには組み込まない（`cargo run -p deck-sources --features orca-import --bin deck-orca-export`）。
//!
//! Orca の CLI の読み取りだけを呼び、見せてよいもの（[`PathPolicy`] で絞ったもの）を JSON に書く。
//! Orca にも Deck にも書き込まない。
//!
//! 書くもの（`--out` のフォルダ）：
//!
//! - `inventory.json`：bot と、エージェント（開いているものと bot の閉じたチャット）の一覧
//! - `questions.json`：bot の Needs you
//! - `conversations/<エージェントの ID>.json`：エージェントごとの会話（Orca の CLI は最新の100件まで）
//!
//! 使い方：
//!
//! ```text
//! deck-orca-export --out <フォルダ> [--program <Orca の CLI>] [--allow <フォルダ>]...
//!                  [--exclude <フォルダ>]... [--exclude-name <名前>]... [--exclude-bot <名前>]...
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deck_api::Timestamp;
use deck_sources::{OrcaCli, PathPolicy, SystemRunner};
use serde_json::{Value, json};

/// Orca の CLI の既定の場所。PATH の `orca` は GNOME の読み上げソフトのことがある。
const DEFAULT_PROGRAM: &str = "/opt/Orca/resources/bin/orca-ide";

const USAGE: &str = "使い方: deck-orca-export --out <フォルダ> [--program <Orca の CLI>] \
[--allow <フォルダ>]... [--exclude <フォルダ>]... [--exclude-name <名前>]... [--exclude-bot <名前>]...";

#[derive(Debug, Default, PartialEq)]
struct Args {
    out: Option<PathBuf>,
    program: Option<String>,
    allow: Vec<PathBuf>,
    exclude: Vec<PathBuf>,
    exclude_names: Vec<String>,
    exclude_bots: Vec<String>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|value| !value.starts_with("--"))
                .ok_or_else(|| format!("{flag} の値がない"))
        };
        match flag.as_str() {
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            "--program" => parsed.program = Some(value()?),
            "--allow" => parsed.allow.push(PathBuf::from(value()?)),
            "--exclude" => parsed.exclude.push(PathBuf::from(value()?)),
            "--exclude-name" => parsed.exclude_names.push(value()?),
            "--exclude-bot" => parsed.exclude_bots.push(value()?),
            _ => return Err(format!("知らない引数: {flag}")),
        }
    }
    Ok(parsed)
}

fn now() -> Timestamp {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    Timestamp::from_unix_secs(secs).expect("OS の時計は RFC 3339 の範囲内")
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    fs::write(path, text + "\n").map_err(|error| format!("{} に書けない: {error}", path.display()))
}

fn export(args: Args) -> Result<(), String> {
    let out = args.out.ok_or("--out が要る")?;
    let home = std::env::var_os("HOME").ok_or("除外する場所を決めるための HOME が要る")?;
    let policy = PathPolicy::new(Path::new(&home), args.allow, args.exclude)
        .with_excluded_names(args.exclude_names)
        .without_bots(args.exclude_bots);
    let runner = SystemRunner {
        timeout: Duration::from_secs(60),
        ..SystemRunner::reads()
    };
    let cli = OrcaCli::new(
        args.program.unwrap_or_else(|| DEFAULT_PROGRAM.to_string()),
        Arc::new(runner),
        policy,
    );

    let fetched_at = now();
    let inventory = cli
        .inventory(fetched_at)
        .map_err(|error| error.to_string())?;
    let conversations = out.join("conversations");
    fs::create_dir_all(&conversations)
        .map_err(|error| format!("{} を作れない: {error}", conversations.display()))?;
    write_json(
        &out.join("inventory.json"),
        &json!({
            "fetched_at": fetched_at,
            "bots": inventory.bots,
            "agents": inventory.agents,
        }),
    )?;

    let questions = cli
        .questions(&inventory)
        .map_err(|error| error.to_string())?;
    let questions: Vec<Value> = questions
        .into_iter()
        .map(|item| json!({ "question": item.question, "gist": item.gist }))
        .collect();
    write_json(&out.join("questions.json"), &Value::Array(questions))?;

    let mut written = 0;
    for agent in &inventory.agents {
        match cli.conversation(&inventory, &agent.id) {
            Ok(Some(transcript)) => {
                write_json(
                    &conversations.join(format!("{}.json", agent.id)),
                    &json!({
                        "agent": agent,
                        "entries": transcript.entries,
                        "limited": transcript.limited,
                    }),
                )?;
                written += 1;
            }
            Ok(None) => {}
            // 1件読めなくても、ほかの会話は書く。
            Err(error) => eprintln!("{} の会話を読めない: {error}", agent.id),
        }
    }
    eprintln!(
        "{} に書いた：bot {} 件、エージェント {} 件、会話 {written} 件",
        out.display(),
        inventory.bots.len(),
        inventory.agents.len(),
    );
    Ok(())
}

fn main() -> ExitCode {
    match parse(std::env::args().skip(1)).and_then(export) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn parses_repeated_flags() {
        let args = parse(strings(&[
            "--out",
            "/tmp/x",
            "--exclude-name",
            "work",
            "--exclude-name",
            "client",
            "--exclude-bot",
            "b",
        ]))
        .unwrap();
        assert_eq!(args.out, Some(PathBuf::from("/tmp/x")));
        assert_eq!(args.exclude_names, ["work", "client"]);
        assert_eq!(args.exclude_bots, ["b"]);
    }

    #[test]
    fn rejects_unknown_and_missing_values() {
        assert!(parse(strings(&["--from", "x"])).is_err());
        assert!(parse(strings(&["--out"])).is_err());
        assert!(parse(strings(&["--out", "--program"])).is_err());
    }

    #[test]
    fn needs_out() {
        assert_eq!(
            export(Args::default()).unwrap_err(),
            "--out が要る".to_string()
        );
    }
}
