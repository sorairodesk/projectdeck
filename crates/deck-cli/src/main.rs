//! `deck-cli`：サービスの API を呼ぶ。使い方は [`deck_cli::USAGE`] と [`deck_cli::THREAD_USAGE`]。

use std::process::ExitCode;

use deck_api::TOKEN_FILE_ENV;

use deck_cli::{
    ATTENTION_USAGE, AttentionCommand, BOARD_USAGE, BoardCommand, CliError, REVIEW_SCORES_USAGE,
    SERVER_ENV, THREAD_USAGE, TRACK_USAGE, ThreadCommand, TrackCommand, USAGE, attention_lines,
    drift_lines, fetch_drift, fetch_review_scores, fetch_state, find_track, listed_tracks, new_key,
    open_attention, parse, parse_attention, parse_board, parse_review_scores, parse_thread,
    parse_track, post, review_score_lines, run_answer, run_take, run_thread_draft, run_thread_new,
    run_thread_post, track_detail, track_lines,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!(
            "{USAGE}\n\n{THREAD_USAGE}\n\n{BOARD_USAGE}\n\n{ATTENTION_USAGE}\n\n{TRACK_USAGE}\n\n{REVIEW_SCORES_USAGE}\n\n環境変数: {SERVER_ENV}（送り先の URL）、{TOKEN_FILE_ENV}（サービスの API のトークンを書いたファイル。サービスが api_token_file を設定しているときに要る）"
        );
        return ExitCode::SUCCESS;
    }
    let server = std::env::var(SERVER_ENV).ok().filter(|s| !s.is_empty());
    let first = args.first().map(String::as_str);
    if first == Some("board") {
        return run_board(&args, server);
    }
    if first == Some("attention") {
        return finish(run_attention(&args, server));
    }
    if first == Some("track") {
        return finish(run_track(&args, server));
    }
    if first == Some("review-scores") {
        return match parse_review_scores(&args, server).and_then(|cmd| fetch_review_scores(&cmd)) {
            Ok(scores) => {
                for line in review_score_lines(&scores) {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("deck-cli: {error}");
                ExitCode::from(exit_code(&error))
            }
        };
    }
    if first == Some("thread") {
        return match parse_thread(&args, server, new_key) {
            Ok(ThreadCommand::New(cmd)) => match run_thread_new(&cmd) {
                Ok(new_thread) => {
                    println!(
                        "スレッドを作った: {} （{}）",
                        new_thread.title, new_thread.thread.0
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("deck-cli: {error}");
                    ExitCode::from(exit_code(&error))
                }
            },
            Ok(ThreadCommand::Post(cmd)) => match run_thread_post(&cmd) {
                Ok(post) => {
                    println!("投稿した: {} 番目（{}）", post.pos + 1, post.id.0);
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("deck-cli: {error}");
                    ExitCode::from(exit_code(&error))
                }
            },
            Ok(ThreadCommand::Draft(cmd)) => match run_thread_draft(&cmd) {
                Ok(post) => {
                    println!("下書きを保存した: {}", post.id.0);
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("deck-cli: {error}");
                    ExitCode::from(exit_code(&error))
                }
            },
            Err(error) => {
                eprintln!("deck-cli: {error}");
                ExitCode::from(exit_code(&error))
            }
        };
    }
    match parse(&args, server, new_key).and_then(|report| post(&report)) {
        Ok(new_thread) => {
            println!(
                "スレッドを作った: {} （{}）",
                new_thread.title, new_thread.thread.0
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("deck-cli: {error}");
            ExitCode::from(exit_code(&error))
        }
    }
}

fn run_board(args: &[String], server: Option<String>) -> ExitCode {
    let result = parse_board(args, server, new_key).and_then(|command| match command {
        BoardCommand::Drift(cmd) => {
            let list = fetch_drift(&cmd.server)?;
            for line in drift_lines(&list, cmd.project.as_deref()) {
                println!("{line}");
            }
            Ok(())
        }
        BoardCommand::Take(cmd) => run_take(&cmd, |id, moved| match moved {
            Some(track) => println!("取り込んだ: {}「{}」", track.id.0, track.title),
            None => println!("ずれはない（もう取り込んだか、ID が違う）: {}", id.0),
        }),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("deck-cli: {error}");
            ExitCode::from(exit_code(&error))
        }
    }
}

fn run_attention(args: &[String], server: Option<String>) -> Result<(), CliError> {
    match parse_attention(args, server, new_key)? {
        AttentionCommand::List(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let items = open_attention(&state, cmd.project.as_deref());
            if cmd.json {
                print_json(&items)
            } else {
                print_lines(attention_lines(&items));
                Ok(())
            }
        }
        AttentionCommand::Answer(cmd) => {
            let item = run_answer(&cmd)?;
            if cmd.json {
                return print_json(&item);
            }
            let summary = item
                .display
                .as_ref()
                .and_then(|d| d.answer_summary.as_deref())
                .map(|s| format!("（{s}）"))
                .unwrap_or_default();
            println!("答えた: {}「{}」{summary}", item.id.0, item.ask);
            Ok(())
        }
    }
}

fn run_track(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let command = parse_track(args, server)?;
    match command {
        TrackCommand::List(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let cards = listed_tracks(&state, cmd.project.as_deref(), cmd.column);
            if cmd.json {
                print_json(&cards)
            } else {
                print_lines(track_lines(&cards));
                Ok(())
            }
        }
        TrackCommand::Show(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let card = find_track(&state, &cmd.id)?;
            if cmd.json {
                print_json(card)
            } else {
                print_lines(track_detail(card));
                Ok(())
            }
        }
    }
}

fn print_lines(lines: Vec<String>) {
    for line in lines {
        println!("{line}");
    }
}

/// `--json` の出力。API の型をそのまま出す（スクリプトは deck-api の Schema で読める）。
fn print_json(value: &impl serde::Serialize) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| CliError::Unreachable(format!("JSON にできない: {e}")))?;
    println!("{text}");
    Ok(())
}

fn finish(result: Result<(), CliError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("deck-cli: {error}");
            ExitCode::from(exit_code(&error))
        }
    }
}

fn exit_code(error: &CliError) -> u8 {
    match error {
        CliError::Usage(_) => 2,
        CliError::Unreachable(_) | CliError::Api(_) | CliError::Rejected(_) => 1,
    }
}
