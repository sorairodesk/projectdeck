//! 判断の記録の書き出し（`export`、#207）。`GET /v2/export` の応答をファイルに書き、種類ごとの件数を出す。
//!
//! ファイルには応答の本文をそのまま書く。型に通してから書き直すと、この CLI より新しいサービスが
//! 足した欄が落ちるため。件数を数えるときだけ [`DeckExport`] として読む。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use deck_api::{
    AttentionStatus, DeckExport, EXPORT_DECISIONS_MAX, EXPORT_FORMAT, export_paths, percent_encode,
};

use crate::http::get_text;
use crate::{CliError, Endpoint, args};

pub const EXPORT_USAGE: &str =
    "deck-cli export [--project <企画のID>] [--out <ファイル>] [--json] [--server <URL>]
    Idea・閉じた判断待ち・Track・レビューの採点を1つの JSON に書き出し、種類ごとの件数を出す。
    ファイルは既定で今のフォルダの deck-export-<書き出した時刻>.json。あるファイルは上書きしない。
    --json はファイルに書かず、JSON をそのまま標準出力に出す（--out とは一緒に使えない）。
    --decision-packs は判断の説明パック（decision_explanation_packs、#246）も入れる。サーバーが返した
    JSON を落とすだけで、ローカルの保管ファイルや権限外の記録は結合しない。";

/// 読める書き出しの大きさの上限（256 MiB）。書き出しは記録がたまるほど大きくなるので、HTTP の道具の
/// 既定（10 MiB、ほかの呼び出しはこのまま）より上げる（#951）。
const EXPORT_MAX_BYTES: u64 = 256 * MIB;
const MIB: u64 = 1024 * 1024;

/// `export` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportCommand {
    pub server: Endpoint,
    pub project: Option<String>,
    pub out: Option<PathBuf>,
    pub json: bool,
    /// 判断の説明パックも書き出す（`?decision_packs=true`）。
    pub decision_packs: bool,
}

pub fn parse_export(args: &[String], server: Option<String>) -> Result<ExportCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{EXPORT_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "export" {
        return Err(usage("知らないコマンド"));
    }
    let (rest, [json, decision_packs]) = args::take_flags(rest, ["--json", "--decision-packs"]);
    let (mut server, mut project, mut out) = (server, None, None);
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--out" => out = Some(PathBuf::from(value)),
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    if json && out.is_some() {
        return Err(usage("--json と --out は一緒に使えない"));
    }
    Ok(ExportCommand {
        server: crate::board::endpoint(server),
        project,
        out,
        json,
        decision_packs,
    })
}

/// 書き出しを取る。本文はサービスが返したまま。[`EXPORT_MAX_BYTES`] を超えたら、取り方を添えて失敗にする。
pub fn fetch_export(cmd: &ExportCommand) -> Result<String, CliError> {
    fetch_export_within(cmd, EXPORT_MAX_BYTES)
}

fn fetch_export_within(cmd: &ExportCommand, limit: u64) -> Result<String, CliError> {
    let mut query = Vec::new();
    if let Some(project) = &cmd.project {
        query.push(format!("project={}", percent_encode(project)));
    }
    if cmd.decision_packs {
        query.push("decision_packs=true".to_string());
    }
    let path = match query.is_empty() {
        true => export_paths::EXPORT.to_string(),
        false => format!("{}?{}", export_paths::EXPORT, query.join("&")),
    };
    get_text(&cmd.server, &path, limit)?
        .ok_or_else(|| CliError::Rejected(too_large(cmd, &path, limit)))
}

/// 書き出しが `limit` を超えたときの文。企画で絞る方法（まだ絞っていないときだけ）と、同じものを
/// `curl` でファイルに取る方法を示す。
fn too_large(cmd: &ExportCommand, path: &str, limit: u64) -> String {
    let narrow = match &cmd.project {
        Some(_) => "",
        None => "--project <企画のID> で1つの企画に絞るか、",
    };
    format!(
        "書き出しが、deck-cli の読める大きさ（{} MiB）を超えた。{narrow}curl でファイルに取る:
  curl -fsS -o deck-export.json '{}'
  （API のトークンを設定しているときは、-H \"Authorization: Bearer $(cat <トークンのファイル>)\" も付ける）",
        limit / MIB,
        cmd.server.url(path)
    )
}

/// 書き出しを読む。読めなければ、ファイルには書けても件数は出せない。
pub fn read_export(body: &str) -> Result<DeckExport, String> {
    serde_json::from_str(body).map_err(|error| error.to_string())
}

/// 既定のファイル名。書き出した時刻（UTC）から `-` と `:` を除いたもの。
pub fn default_export_file(export: &DeckExport) -> PathBuf {
    let stamp: String = export
        .exported_at
        .to_string()
        .chars()
        .filter(|c| !matches!(c, '-' | ':'))
        .collect();
    PathBuf::from(format!("deck-export-{stamp}.json"))
}

/// `body` を `file` に書く。あるファイルは上書きしない。途中で失敗したら、書きかけのファイルを消す。
pub fn write_export(file: &Path, body: &str) -> Result<(), CliError> {
    let shown = file.display();
    let mut opened = match OpenOptions::new().write(true).create_new(true).open(file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(CliError::Rejected(format!(
                "{shown} はもうある（上書きしない。--out で別の名前にする）"
            )));
        }
        Err(error) => return Err(CliError::Usage(format!("{shown}: {error}"))),
    };
    let written = opened
        .write_all(body.as_bytes())
        .and_then(|()| opened.write_all(b"\n"))
        .and_then(|()| opened.sync_all());
    if let Err(error) = written {
        drop(opened);
        let _ = std::fs::remove_file(file);
        return Err(CliError::Usage(format!("{shown}: {error}")));
    }
    Ok(())
}

/// 書き出しの件数を、種類ごとに1行ずつ。
pub fn export_lines(export: &DeckExport) -> Vec<String> {
    let mut lines = Vec::new();
    let scope = match &export.project {
        Some(project) => format!("企画 {}", project.0),
        None => "すべての企画".to_string(),
    };
    lines.push(format!(
        "{scope}・{} に書き出した（形の版 {}）",
        export.exported_at, export.format
    ));
    if export.format != EXPORT_FORMAT {
        lines.push(format!(
            "  この CLI が知っている形の版は {EXPORT_FORMAT}。件数は読めた欄だけで数えた"
        ));
    }
    let with_issue = export.ideas.iter().filter(|i| i.issue.is_some()).count();
    lines.push(format!(
        "Idea: {} 件（Issue にしたもの {with_issue} 件）",
        export.ideas.len()
    ));
    let answered = export
        .decisions
        .iter()
        .filter(|d| d.status == AttentionStatus::Answered)
        .count();
    let dismissed = export
        .decisions
        .iter()
        .filter(|d| d.status == AttentionStatus::Dismissed)
        .count();
    let mut decisions = format!(
        "閉じた判断待ち: {} 件（答えた {answered}・答えずに閉じた {dismissed}）",
        export.decisions.len()
    );
    if export.decisions_truncated {
        decisions.push_str(&format!(
            "。上限 {EXPORT_DECISIONS_MAX} 件を超えた古いものは入っていない"
        ));
    }
    lines.push(decisions);
    let with_pr = export.tracks.iter().filter(|t| t.pr.is_some()).count();
    lines.push(format!(
        "Track: {} 件（PR をつないだもの {with_pr} 件）",
        export.tracks.len()
    ));
    let scores = &export.review_scores;
    let mut review = format!(
        "レビューの採点: {} 人分（{}〜{}）",
        scores.reviewers.len(),
        scores.since,
        scores.until
    );
    if let Some(error) = &scores.error {
        review.push_str(&format!("。記録を読めなかった: {error}"));
    }
    lines.push(review);
    lines
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_are_read() {
        let cmd = parse_export(
            &strings(&["export", "--project", "deck", "--out", "a.json"]),
            None,
        )
        .unwrap();
        assert_eq!(cmd.project.as_deref(), Some("deck"));
        assert_eq!(cmd.out, Some(PathBuf::from("a.json")));
        assert!(!cmd.json);
        let cmd = parse_export(&strings(&["export", "--json"]), None).unwrap();
        assert!(cmd.json);
        assert!(parse_export(&strings(&["export", "--json", "--out", "a.json"]), None).is_err());
        assert!(parse_export(&strings(&["export", "--days", "3"]), None).is_err());
        assert!(!cmd.decision_packs);
        let packs = parse_export(
            &strings(&["export", "--decision-packs", "--project", "p"]),
            None,
        )
        .unwrap();
        assert!(packs.decision_packs);
        assert_eq!(packs.project.as_deref(), Some("p"));
    }

    fn sample() -> String {
        serde_json::json!({
            "format": 1,
            "exported_at": "2026-12-14T00:28:00Z",
            "ideas": [],
            "decisions": [],
            "tracks": [],
            "review_scores": {
                "since": "2026-06-17T00:28:00Z",
                "until": "2026-12-14T00:28:00Z",
                "reviewers": []
            },
            "added_by_a_newer_service": true
        })
        .to_string()
    }

    #[test]
    fn an_empty_export_is_counted_and_named_from_its_time() {
        let export = read_export(&sample()).unwrap();
        assert_eq!(
            default_export_file(&export),
            PathBuf::from("deck-export-20261214T002800Z.json")
        );
        let lines = export_lines(&export);
        assert_eq!(
            lines[0],
            "すべての企画・2026-12-14T00:28:00Z に書き出した（形の版 1）"
        );
        assert_eq!(lines[1], "Idea: 0 件（Issue にしたもの 0 件）");
        assert_eq!(
            lines[2],
            "閉じた判断待ち: 0 件（答えた 0・答えずに閉じた 0）"
        );
        assert_eq!(lines[3], "Track: 0 件（PR をつないだもの 0 件）");
        assert!(lines[4].starts_with("レビューの採点: 0 人分"));
    }

    /// 計測の結果（#205）の欄は、あってもなくても読め、件数の行は変わらない。
    #[test]
    fn measurement_results_are_read_when_present() {
        let old = read_export(&sample()).unwrap();
        assert_eq!(old.measurement_results, None);
        let mut body: serde_json::Value = serde_json::from_str(&sample()).unwrap();
        body["measurement_results"] = serde_json::json!({
            "items": [{
                "target": { "kind": "track", "id": "t-1" },
                "candidate": "索引を足す",
                "samples": [98.0],
                "value": 98.0,
                "measured_at": "2026-12-14T00:00:00Z",
                "measured_by": "bot",
                "recorded_at": "2026-12-14T00:00:00Z",
                "verdict": "exception",
                "reasons": ["no_contract"]
            }],
            "unreadable": 1
        });
        let new = read_export(&body.to_string()).unwrap();
        let results = new.measurement_results.as_ref().unwrap();
        assert_eq!(results.items[0].candidate, "索引を足す");
        assert_eq!(results.unreadable, 1);
        assert_eq!(export_lines(&new), export_lines(&old));
    }

    #[test]
    fn the_file_keeps_the_body_and_is_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("deck-cli-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.json");
        let _ = std::fs::remove_file(&file);
        let body = sample();
        write_export(&file, &body).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved.trim_end(), body);
        assert!(saved.contains("added_by_a_newer_service"));
        assert!(matches!(
            write_export(&file, "{}"),
            Err(CliError::Rejected(_))
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 1回だけ GET を受けて `body`（200 の JSON）を返す仮のサービス。受けた要求の1行目を返す。
    fn serve(body: String) -> (Endpoint, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = Endpoint {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
        };
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            reader.get_mut().write_all(head.as_bytes()).unwrap();
            // 上限を超えた応答は、受ける側が途中で切る。
            let _ = reader.get_mut().write_all(body.as_bytes());
            first
        });
        (endpoint, server)
    }

    fn command(args: &[&str], server: Endpoint) -> ExportCommand {
        parse_export(&strings(args), Some(server.base_url)).unwrap()
    }

    /// HTTP の道具の既定の上限（10 MiB）を超える書き出しも、そのままファイルに書ける（#951）。
    #[test]
    fn an_export_over_ten_mib_is_written_to_the_file() {
        let mut body: serde_json::Value = serde_json::from_str(&sample()).unwrap();
        body["added_by_a_newer_service"] = "あ".repeat(4 * 1024 * 1024).into();
        let body = body.to_string();
        assert!(body.len() as u64 > 11 * MIB);

        let (endpoint, server) = serve(body.clone());
        let fetched = fetch_export(&command(&["export"], endpoint)).unwrap();
        assert_eq!(server.join().unwrap(), "GET /v2/export HTTP/1.1\r\n");
        // 大きいので、違っていても中身は出さない。
        assert!(fetched == body);

        let dir = std::env::temp_dir().join(format!("deck-cli-export-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.json");
        let _ = std::fs::remove_file(&file);
        write_export(&file, &fetched).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().trim_end() == body);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_export_over_the_limit_tells_how_to_get_it() {
        let over = || "x".repeat(MIB as usize + 1);

        let (endpoint, server) = serve(over());
        let url = format!("{}/v2/export", endpoint.base_url);
        let error = fetch_export_within(&command(&["export"], endpoint), MIB).unwrap_err();
        server.join().unwrap();
        assert!(matches!(error, CliError::Rejected(_)));
        let shown = error.to_string();
        assert!(shown.contains("（1 MiB）を超えた"), "{shown}");
        assert!(shown.contains("--project <企画のID>"), "{shown}");
        let curl = format!("curl -fsS -o deck-export.json '{url}'");
        assert!(shown.contains(&curl), "{shown}");

        // もう絞っているときは、絞る方法は出さず、curl の URL も絞ったまま。
        let (endpoint, server) = serve(over());
        let cmd = command(
            &["export", "--project", "a b", "--decision-packs"],
            endpoint,
        );
        let shown = fetch_export_within(&cmd, MIB).unwrap_err().to_string();
        server.join().unwrap();
        assert!(!shown.contains("--project"), "{shown}");
        assert!(
            shown.contains("/v2/export?project=a%20b&decision_packs=true'"),
            "{shown}"
        );
    }

    /// 上限ちょうどの書き出しは読める。
    #[test]
    fn an_export_of_exactly_the_limit_is_read() {
        let (endpoint, server) = serve("x".repeat(MIB as usize));
        let body = fetch_export_within(&command(&["export"], endpoint), MIB).unwrap();
        server.join().unwrap();
        assert_eq!(body.len() as u64, MIB);
    }
}
