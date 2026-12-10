//! スレッドの操作（`thread new` と `thread post`）。

use std::path::PathBuf;

use deck_api::{
    NewThread, ThreadId, ThreadPost, ThreadPostId, ThreadRoute, UpdateDraftRequest, percent_encode,
};

use crate::http::{put_json, send_file};
use crate::{CliError, DEFAULT_SERVER, Endpoint, args};

pub const THREAD_USAGE: &str =
    "deck-cli thread new --project <企画のID> --title <題> [--body <説明>] [--author <名乗り>]
    [--server <URL>] [--key <再送の鍵>] <動画 .mp4 か画像 .png .jpg のファイル>

deck-cli thread post --thread <スレッドID> [--body <説明>] [--author <名乗り>]
    [--server <URL>] [--key <再送の鍵>] <動画 .mp4 か画像 .png .jpg のファイル>

deck-cli thread draft --post <投稿のID> (--text <報告文> | --file <ファイルのパス>)
    [--server <URL>]";

/// `thread new` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThreadCommand {
    pub server: Endpoint,
    pub project: String,
    pub title: String,
    pub body: Option<String>,
    pub author: Option<String>,
    pub key: String,
    pub file: PathBuf,
}

/// `thread post` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPostCommand {
    pub server: Endpoint,
    pub thread: String,
    pub body: Option<String>,
    pub author: Option<String>,
    pub key: String,
    pub file: PathBuf,
}

/// `thread draft` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftCommand {
    pub server: Endpoint,
    pub post: String,
    pub text: String,
}

pub enum ThreadCommand {
    New(NewThreadCommand),
    Post(AddPostCommand),
    Draft(DraftCommand),
}

pub fn parse_thread(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<ThreadCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{THREAD_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "thread" {
        return Err(usage("知らないコマンド"));
    }
    match action.as_str() {
        "new" => parse_thread_new(rest, server, now_key).map(ThreadCommand::New),
        "post" => parse_thread_post(rest, server, now_key).map(ThreadCommand::Post),
        "draft" => parse_thread_draft(rest, server).map(ThreadCommand::Draft),
        _ => Err(usage("知らないコマンド")),
    }
}

fn parse_thread_new(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<NewThreadCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{THREAD_USAGE}"));
    let (mut project, mut title, mut body, mut author, mut key) = (None, None, None, None, None);
    let mut server = server;
    let file = args::split(args, true, &usage, |name, value| {
        match name {
            "--project" => project = Some(value),
            "--title" => title = Some(value),
            "--body" => body = Some(value),
            "--author" => author = Some(value),
            "--server" => server = Some(value),
            "--key" => key = Some(value),
            _ => return false,
        }
        true
    })?;
    Ok(NewThreadCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        project: project.ok_or_else(|| usage("--project がない"))?,
        title: title.ok_or_else(|| usage("--title がない"))?,
        body,
        author,
        key: key.unwrap_or_else(now_key),
        file: file.ok_or_else(|| usage("ファイルがない"))?,
    })
}

fn parse_thread_post(
    args: &[String],
    server: Option<String>,
    now_key: impl FnOnce() -> String,
) -> Result<AddPostCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{THREAD_USAGE}"));
    let (mut thread, mut body, mut author, mut key) = (None, None, None, None);
    let mut server = server;
    let file = args::split(args, true, &usage, |name, value| {
        match name {
            "--thread" => thread = Some(value),
            "--body" => body = Some(value),
            "--author" => author = Some(value),
            "--server" => server = Some(value),
            "--key" => key = Some(value),
            _ => return false,
        }
        true
    })?;
    Ok(AddPostCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        thread: thread.ok_or_else(|| usage("--thread がない"))?,
        body,
        author,
        key: key.unwrap_or_else(now_key),
        file: file.ok_or_else(|| usage("ファイルがない"))?,
    })
}

pub fn run_thread_new(cmd: &NewThreadCommand) -> Result<NewThread, CliError> {
    let path = ThreadRoute::CreateThread
        .path()
        .replace("{project}", &percent_encode(&cmd.project));
    let query = [
        ("body", cmd.body.as_deref()),
        ("author", cmd.author.as_deref()),
        ("title", Some(cmd.title.as_str())),
    ];
    send_file(&cmd.server, &path, &cmd.key, &present(&query), &cmd.file)
}

/// 値のある組だけを残す。
fn present<'a>(query: &[(&'a str, Option<&'a str>)]) -> Vec<(&'a str, &'a str)> {
    query
        .iter()
        .filter_map(|&(name, value)| Some((name, value?)))
        .collect()
}

fn parse_thread_draft(args: &[String], server: Option<String>) -> Result<DraftCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{THREAD_USAGE}"));
    let (mut post, mut text, mut file) = (None::<String>, None::<String>, None::<PathBuf>);
    let mut server = server;
    args::split(args, false, &usage, |name, value| {
        match name {
            "--post" => post = Some(value),
            "--text" => text = Some(value),
            "--file" => file = Some(PathBuf::from(value)),
            "--server" => server = Some(value),
            _ => return false,
        }
        true
    })?;
    let text = match (text, file) {
        (Some(t), None) => t,
        (None, Some(path)) => std::fs::read_to_string(&path)
            .map_err(|e| CliError::Usage(format!("{}: {e}", path.display())))?,
        (Some(_), Some(_)) => return Err(usage("--text と --file は一緒に使えない")),
        (None, None) => return Err(usage("--text か --file が必要")),
    };
    Ok(DraftCommand {
        server: Endpoint {
            base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
        },
        post: post.ok_or_else(|| usage("--post がない"))?,
        text,
    })
}

pub fn run_thread_draft(cmd: &DraftCommand) -> Result<ThreadPost, CliError> {
    let post_id = ThreadPostId(cmd.post.clone());
    let path = ThreadRoute::UpdateThreadPostDraft
        .path()
        .replace("{post}", &percent_encode(&post_id.0));
    let req = UpdateDraftRequest {
        text: cmd.text.clone(),
    };
    put_json(&cmd.server, &path, &req)
}

pub fn run_thread_post(cmd: &AddPostCommand) -> Result<ThreadPost, CliError> {
    let thread_id = ThreadId(cmd.thread.clone());
    let path = ThreadRoute::AddThreadPost
        .path()
        .replace("{thread}", &percent_encode(&thread_id.0));
    let query = [
        ("body", cmd.body.as_deref()),
        ("author", cmd.author.as_deref()),
    ];
    send_file(&cmd.server, &path, &cmd.key, &present(&query), &cmd.file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn draft_arguments_are_read() {
        let parsed = match parse_thread(
            &args(&[
                "thread",
                "draft",
                "--post",
                "tp-abc",
                "--text",
                "下書きの文",
            ]),
            Some("http://example.invalid".into()),
            || "k".into(),
        )
        .unwrap()
        {
            ThreadCommand::Draft(cmd) => cmd,
            _ => panic!("Draft が来るはず"),
        };
        assert_eq!(parsed.server.base_url, "http://example.invalid");
        assert_eq!(parsed.post, "tp-abc");
        assert_eq!(parsed.text, "下書きの文");

        // --text と --file は同時に使えない。
        for wrong in [
            &["thread", "draft", "--post", "tp-abc"][..],
            &["thread", "draft", "--text", "文"],
            &[
                "thread", "draft", "--post", "tp-abc", "--text", "文", "--file", "f.txt",
            ],
        ] {
            assert!(
                matches!(
                    parse_thread(&args(wrong), None, || "k".into()),
                    Err(CliError::Usage(_))
                ),
                "エラーになるはず: {wrong:?}"
            );
        }
    }
}
