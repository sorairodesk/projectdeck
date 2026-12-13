//! `deck-cli`：サービスの API を呼ぶ。使い方は [`deck_cli::USAGE`] と [`deck_cli::THREAD_USAGE`]。

use std::process::ExitCode;

use deck_api::TOKEN_FILE_ENV;

use deck_cli::{
    BOARD_USAGE, BoardCommand, CliError, REVIEW_SCORES_USAGE, SEARCH_STATS_USAGE, SERVER_ENV,
    THREAD_USAGE, ThreadCommand, USAGE, drift_lines, fetch_drift, fetch_review_scores,
    fetch_search_stats, new_key, parse, parse_board, parse_review_scores, parse_search_stats,
    parse_thread, post, review_score_lines, run_take, run_thread_draft, run_thread_new,
    run_thread_post, search_stats_lines,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!(
            "{USAGE}\n\n{THREAD_USAGE}\n\n{BOARD_USAGE}\n\n{REVIEW_SCORES_USAGE}\n\n{SEARCH_STATS_USAGE}\n\n環境変数: {SERVER_ENV}（送り先の URL）、{TOKEN_FILE_ENV}（サービスの API のトークンを書いたファイル。サービスが api_token_file を設定しているときに要る）"
        );
        return ExitCode::SUCCESS;
    }
    let server = std::env::var(SERVER_ENV).ok().filter(|s| !s.is_empty());
    let first = args.first().map(String::as_str);
    if first == Some("board") {
        return run_board(&args, server);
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
    if first == Some("search-stats") {
        return match parse_search_stats(&args, server).and_then(|cmd| fetch_search_stats(&cmd)) {
            Ok(stats) => {
                for line in search_stats_lines(&stats) {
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

fn exit_code(error: &CliError) -> u8 {
    match error {
        CliError::Usage(_) => 2,
        CliError::Unreachable(_) | CliError::Api(_) => 1,
    }
}
