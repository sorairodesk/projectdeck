//! 節目の報告の投稿（`POST /v2/projects/{project}/reports`）。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use deck_api::{NewThread, ReportRoute, percent_encode};

use crate::http::send_file;
use crate::{CliError, Endpoint, args};

/// `--server` も環境変数もないときの送り先（サービスと同じ機械の、本番の入口の API のポート）。
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:18765";
/// 送り先を指定する環境変数。
pub const SERVER_ENV: &str = "PROJECT_DECK_URL";

pub const USAGE: &str = "deck-cli report post --project <企画のID> --title <題> [--summary <説明>]
    [--author <名乗り>] [--issue owner/repo#番号]... [--pr owner/repo#番号]...
    [--server <URL>] [--key <再送の鍵>] <動画 .mp4 か画像 .png .jpg のファイル>";

/// 投稿の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostReport {
    pub server: Endpoint,
    pub project: String,
    pub title: String,
    pub summary: Option<String>,
    pub author: Option<String>,
    pub issues: Vec<String>,
    pub pulls: Vec<String>,
    /// 同じ鍵で送り直しても、報告は増えない。
    pub key: String,
    pub file: PathBuf,
}

/// 引数を読む。`server` は環境変数の値、`now_key` は `--key` がないときの鍵。
pub fn parse(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<PostReport, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "report" || action != "post" {
        return Err(usage("知らないコマンド"));
    }
    let (mut project, mut title, mut summary, mut author, mut key) = (None, None, None, None, None);
    let mut server = server;
    let (mut issues, mut pulls) = (Vec::new(), Vec::new());
    let file = args::split(rest, true, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--title" => title = Some(value),
            "--summary" => summary = Some(value),
            "--author" => author = Some(value),
            "--issue" => issues.push(value),
            "--pr" => pulls.push(value),
            "--server" => server = Some(value),
            "--key" => key = Some(value),
            _ => return false,
        }
        true
    })?;
    Ok(PostReport {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        project: project.ok_or_else(|| usage("--project がない"))?,
        title: title.ok_or_else(|| usage("--title がない"))?,
        summary,
        author,
        issues,
        pulls,
        key: key.unwrap_or_else(now_key),
        file: file.ok_or_else(|| usage("ファイルがない"))?,
    })
}

/// 時刻とプロセス番号から作る、投稿ごとの鍵。
pub fn new_key() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("cli-{nanos:x}-{}", std::process::id())
}

/// ファイルを送り、作成されたスレッドを返す。
pub fn post(report: &PostReport) -> Result<NewThread, CliError> {
    let path = ReportRoute::PostReport
        .path()
        .replace("{project}", &percent_encode(&report.project));
    let (issues, pulls) = (report.issues.join(","), report.pulls.join(","));
    let optional = [
        ("summary", report.summary.as_deref()),
        ("author", report.author.as_deref()),
        ("issues", Some(issues.as_str()).filter(|s| !s.is_empty())),
        ("pulls", Some(pulls.as_str()).filter(|s| !s.is_empty())),
    ];
    let query: Vec<(&str, &str)> = std::iter::once(("title", report.title.as_str()))
        .chain(
            optional
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?))),
        )
        .collect();
    send_file(&report.server, &path, &report.key, &query, &report.file)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use deck_api::{ApiError, ApiErrorKind};

    use super::*;
    use crate::http::content_type;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_read() {
        let parsed = parse(
            &args(&[
                "report",
                "post",
                "--project",
                "p",
                "--title",
                "t",
                "--issue",
                "o/r#1",
                "--issue",
                "o/r#2",
                "a.PNG",
            ]),
            Some("http://example.invalid".into()),
            || "k".into(),
        )
        .unwrap();
        assert_eq!(parsed.server.base_url, "http://example.invalid");
        assert_eq!(parsed.issues, ["o/r#1", "o/r#2"]);
        assert_eq!(parsed.key, "k");
        assert_eq!(content_type(&parsed.file).unwrap(), "image/png");
        for wrong in [
            &["report", "post", "--project", "p", "a.png"][..],
            &["report", "post", "--title", "t", "a.png"],
            &["report", "post", "--project", "p", "--title"],
            &["report"],
        ] {
            assert!(matches!(
                parse(&args(wrong), None, || "k".into()),
                Err(CliError::Usage(_))
            ));
        }
        assert!(content_type(std::path::Path::new("a.gif")).is_err());
    }

    /// 1回だけ要求を受けて `response` を返す仮のサービス。受けた先頭行と本文を返す。
    fn serve(response: String) -> (Endpoint, thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = Endpoint {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
        };
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (mut first, mut length) = (String::new(), 0);
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader.get_mut().write_all(response.as_bytes()).unwrap();
            (first, body)
        });
        (endpoint, server)
    }

    fn answer(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn the_file_is_sent_and_errors_are_returned() {
        let file = std::env::temp_dir().join(format!("deck-cli-{}.png", std::process::id()));
        std::fs::write(&file, b"image").unwrap();
        let fixture = include_str!("../tests/fixtures/new_thread.json");
        let expected: NewThread = serde_json::from_str(fixture).unwrap();
        let mut report = parse(
            &args(&[
                "report",
                "post",
                "--project",
                "a b",
                "--title",
                "節目",
                file.to_str().unwrap(),
            ]),
            None,
            || "k".into(),
        )
        .unwrap();

        let (endpoint, server) = serve(answer("200 OK", fixture));
        report.server = endpoint;
        assert_eq!(post(&report).unwrap(), expected);
        let (first, body) = server.join().unwrap();
        assert!(first.starts_with("POST /v2/projects/a%20b/reports?idempotency_key=k&title="));
        assert_eq!(body, b"image");

        let failure = ApiError {
            hint: None,
            kind: ApiErrorKind::Invalid,
            message: "だめ".into(),
            approval_kind: None,
        };
        let (endpoint, server) = serve(answer(
            "400 Bad Request",
            &serde_json::to_string(&failure).unwrap(),
        ));
        report.server = endpoint;
        assert_eq!(post(&report), Err(CliError::Api(failure)));
        server.join().unwrap();
        std::fs::remove_file(file).unwrap();
    }
}
