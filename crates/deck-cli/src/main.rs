//! `deck-cli`：サービスの API を呼ぶ。使い方は [`deck_cli::USAGE`] と [`deck_cli::THREAD_USAGE`]。

use std::process::ExitCode;

use deck_api::TOKEN_FILE_ENV;

use deck_cli::{
    ATTENTION_USAGE, AttentionCommand, BOARD_USAGE, BoardCommand, COMPLETION_USAGE, COST_USAGE,
    CliError, DEFAULT_SERVER, EXPORT_USAGE, Endpoint, IDEA_USAGE, IdeaCommand, MEASUREMENT_USAGE,
    MeasurementCommand, PERF_USAGE, REVIEW_SCORES_USAGE, SEARCH_STATS_USAGE, SEARCH_USAGE,
    SERVER_ENV, THREAD_USAGE, TRACK_USAGE, ThreadCommand, TrackCommand, USAGE, WEEKLY_USAGE,
    attention_lines, attention_stats_lines, bash_script, cost_lines, default_export_file,
    drift_lines, export_lines, fetch_attention_stats, fetch_cost, fetch_drift, fetch_export,
    fetch_idea, fetch_ideas, fetch_measurements, fetch_perf, fetch_review_scores,
    fetch_search_stats, fetch_state, fetch_weekly, find_track, idea_detail, idea_lines,
    listed_attention, listed_ideas, listed_tracks, local_utc_offset, measurement_lines,
    measurement_list_lines, new_key, open_attention, parse, parse_attention, parse_board,
    parse_cost, parse_export, parse_idea, parse_measurement, parse_perf, parse_review_scores,
    parse_search, parse_search_stats, parse_thread, parse_track, parse_weekly, perf_lines, post,
    read_export, record_search, remove_measurement, review_score_lines, run_answer, run_idea_add,
    run_take, run_thread_draft, run_thread_new, run_thread_post, search, search_lines,
    search_stats_lines, set_measurement, target_text, terminal_search_event, track_detail,
    track_lines, weekly_lines, write_export, zsh_script,
};
use deck_cli::{
    BOT_USAGE, BotAction, bot_lines, bot_release_command, change_bot, fetch_bot, parse_bot,
    send_bot,
};
use deck_cli::{
    GATEWAY_READS_USAGE, gateway_reads_lines, parse_gateway_reads, run_gateway_reads_request,
};
use deck_cli::{
    HARNESS_USAGE, RUN_TALLY_USAGE, TIME_USE_USAGE, attention_limits_lines, fetch_attention_limits,
    fetch_harnesses, fetch_model_suggestion, fetch_provenance, fetch_run_tally, fetch_time_use,
    harness_lines, model_suggestion_lines, parse_harness, parse_run_tally, parse_time_use,
    provenance_lines, run_tally_lines, set_attention_limit, set_limit_summary, time_use_lines,
};
use deck_cli::{
    HOSTS_USAGE, HostsAction, MCP_SERVERS_USAGE, McpImportFrom, McpImportPick, McpServersAction,
    NOTIFY_USAGE, NotifyAction, attempt_line, fetch_host_capacity, fetch_host_status,
    fetch_mcp_servers, fetch_notification_settings, fetch_renotify_log, find_mcp_server,
    host_capacity_lines, host_status_lines, import_mcp_servers, mcp_import_lines,
    mcp_import_request, mcp_server_lines, mcp_test_lines, notification_lines,
    notification_reset_request, parse_hosts, parse_mcp_servers, parse_notify, picked_candidates,
    preview_mcp_import, remove_mcp_prompt, remove_mcp_server, renotify_log_lines, replace_prompt,
    reset_prompt, send_test_notification, set_notification_settings, test_mcp_server,
};
use deck_cli::{
    MCP_CALLS_USAGE, OVERNIGHT_USAGE, OvernightAction, ProjectCallers, QUEUE_USAGE, QueueCommand,
    collect_mcp_calls, confirmed, fetch_coordinators, fetch_mcp_call_page, fetch_overnight,
    fetch_overnight_summary, listed_queue, mcp_calls_lines, move_queue_entry, overnight_lines,
    overnight_on_request, overnight_summary_lines, parse_mcp_calls, parse_overnight, parse_queue,
    picked_entry, queue_entry_title, queue_lines, remove_prompt, remove_queue_entry, set_overnight,
};
use deck_cli::{ProvenanceOf, fetch_pr_provenance, pr_provenance_lines};
use deck_cli::{calibration_lines, fetch_calibration};
use deck_cli::{
    fetch_measurement_results, measurement_result_lines, measurement_results_lines,
    record_measurement,
};
use deck_cli::{fetch_track_places, track_places_lines};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!(
            "{USAGE}\n\n{THREAD_USAGE}\n\n{BOARD_USAGE}\n\n{ATTENTION_USAGE}\n\n{TRACK_USAGE}\n\n{REVIEW_SCORES_USAGE}\n\n{IDEA_USAGE}\n\n{SEARCH_USAGE}\n\n{SEARCH_STATS_USAGE}\n\n{PERF_USAGE}\n\n{EXPORT_USAGE}\n\n{WEEKLY_USAGE}\n\n{COST_USAGE}\n\n{RUN_TALLY_USAGE}\n\n{TIME_USE_USAGE}\n\n{HARNESS_USAGE}\n\n{MEASUREMENT_USAGE}\n\n{QUEUE_USAGE}\n\n{MCP_CALLS_USAGE}\n\n{OVERNIGHT_USAGE}\n\n{BOT_USAGE}\n\n{HOSTS_USAGE}\n\n{NOTIFY_USAGE}\n\n{MCP_SERVERS_USAGE}\n\n{GATEWAY_READS_USAGE}\n\n{COMPLETION_USAGE}\n\n環境変数: {SERVER_ENV}（送り先の URL）、{TOKEN_FILE_ENV}（サービスの API のトークンを書いたファイル。サービスが api_token_file を設定しているときに要る）"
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
    if first == Some("idea") {
        return finish(run_idea(&args, server));
    }
    if first == Some("search") {
        return finish(run_search(&args, server));
    }
    if first == Some("search-stats") {
        return finish(run_search_stats(&args, server));
    }
    if first == Some("perf") {
        return finish(run_perf(&args, server));
    }
    if first == Some("weekly") {
        return finish(run_weekly(&args, server));
    }
    if first == Some("cost") {
        return finish(run_cost(&args, server));
    }
    if first == Some("run-tally") {
        return finish(run_run_tally(&args, server));
    }
    if first == Some("time-use") {
        return finish(run_time_use(&args, server));
    }
    if first == Some("harness") {
        return finish(run_harness(&args, server));
    }
    if first == Some("measurement") {
        return finish(run_measurement(&args, server));
    }
    if first == Some("queue") {
        return finish(run_queue(&args, server));
    }
    if first == Some("mcp-calls") {
        return finish(run_mcp_calls(&args, server));
    }
    if first == Some("overnight") {
        return finish(run_overnight(&args, server));
    }
    if first == Some("bot") {
        return finish(run_bot(&args, server));
    }
    if first == Some("hosts") {
        return finish(run_hosts(&args, server));
    }
    if first == Some("notify") {
        return finish(run_notify(&args, server));
    }
    if first == Some("mcp-servers") {
        return finish(run_mcp_servers(&args, server));
    }
    if first == Some("gateway-reads") {
        return finish(run_gateway_reads(&args, server));
    }
    if first == Some("export") {
        return finish(run_export(&args, server));
    }
    if first == Some("completion") {
        return finish(run_completion(&args));
    }
    if first == Some("__ids") {
        print_ids(&args, server);
        return ExitCode::SUCCESS;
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
                print_json(&listed_attention(&items))
            } else {
                print_lines(attention_lines(&items));
                Ok(())
            }
        }
        AttentionCommand::Stats(cmd) => {
            let offset = cmd.utc_offset_secs.unwrap_or_else(local_utc_offset);
            let stats = fetch_attention_stats(&cmd.server, offset)?;
            if cmd.json {
                print_json(&stats)
            } else {
                print_lines(attention_stats_lines(&stats));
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
        AttentionCommand::Limits(cmd) => {
            let limits = fetch_attention_limits(&cmd.server)?;
            if cmd.json {
                print_json(&limits)
            } else {
                print_lines(attention_limits_lines(&limits, local_utc_offset()));
                Ok(())
            }
        }
        AttentionCommand::Calibration(cmd) => {
            let stats = fetch_calibration(&cmd)?;
            if cmd.json {
                print_json(&stats)
            } else {
                print_lines(calibration_lines(&stats, local_utc_offset()));
                Ok(())
            }
        }
        AttentionCommand::SetLimit(cmd) => {
            let limits = set_attention_limit(&cmd)?;
            if cmd.json {
                return print_json(&limits);
            }
            println!("{}", set_limit_summary(&cmd, &limits));
            print_lines(attention_limits_lines(&limits, local_utc_offset()));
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
        TrackCommand::Provenance(cmd) => {
            match &cmd.of {
                ProvenanceOf::Track(id) => {
                    let found = fetch_provenance(&cmd.server, id)?;
                    if cmd.json {
                        return print_json(&found);
                    }
                    print_lines(provenance_lines(&found, local_utc_offset()));
                }
                ProvenanceOf::Pr { repo, number } => {
                    let found = fetch_pr_provenance(&cmd.server, repo, *number)?;
                    if cmd.json {
                        return print_json(&found);
                    }
                    print_lines(pr_provenance_lines(&found, local_utc_offset()));
                }
            }
            Ok(())
        }
        TrackCommand::Places(cmd) => {
            let places = fetch_track_places(&cmd)?;
            if cmd.json {
                print_json(&places)
            } else {
                print_lines(track_places_lines(&places));
                Ok(())
            }
        }
        TrackCommand::ModelSuggestion(cmd) => {
            let suggestion = fetch_model_suggestion(&cmd)?;
            if cmd.json {
                print_json(&suggestion)
            } else {
                print_lines(model_suggestion_lines(&suggestion));
                Ok(())
            }
        }
    }
}

fn run_idea(args: &[String], server: Option<String>) -> Result<(), CliError> {
    match parse_idea(args, server, new_key)? {
        IdeaCommand::Add(cmd) => {
            let idea = run_idea_add(&cmd)?;
            if cmd.json {
                return print_json(&idea);
            }
            println!("Idea を保存した: {}", idea.id.0);
            Ok(())
        }
        IdeaCommand::List(cmd) => {
            let list = fetch_ideas(&cmd.server)?;
            let ideas = listed_ideas(&list, cmd.state, cmd.project.as_deref());
            if cmd.json {
                print_json(&ideas)
            } else {
                print_lines(idea_lines(&ideas));
                Ok(())
            }
        }
        IdeaCommand::Show(cmd) => {
            let idea = fetch_idea(&cmd.server, &cmd.id)?;
            if cmd.json {
                print_json(&idea)
            } else {
                print_lines(idea_detail(&idea));
                Ok(())
            }
        }
    }
}

fn run_search(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_search(args, server)?;
    let state = fetch_state(&cmd.server)?;
    let ideas = fetch_ideas(&cmd.server)?;
    let result = search(&state, &ideas, &cmd.words, cmd.project.as_deref());
    // 人が打った検索だけを記録する（#218）。--json は道具や bot が読むことが多いので数えない。
    if !cmd.json {
        let hits = result.tracks.len() + result.ideas.len() + result.attention.len();
        record_search(&cmd.server, terminal_search_event(&cmd.words, hits));
    }
    if cmd.json {
        print_json(&result)
    } else {
        print_lines(search_lines(&result));
        Ok(())
    }
}

fn run_search_stats(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_search_stats(args, server)?;
    print_lines(search_stats_lines(&fetch_search_stats(&cmd)?));
    Ok(())
}

fn run_perf(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_perf(args, server)?;
    let report = fetch_perf(&cmd)?;
    if cmd.json {
        print_json(&report)
    } else {
        print_lines(perf_lines(&report));
        Ok(())
    }
}

fn run_weekly(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_weekly(args, server)?;
    let review = fetch_weekly(&cmd)?;
    if cmd.json {
        print_json(&review)
    } else {
        print_lines(weekly_lines(&review, local_utc_offset()));
        Ok(())
    }
}

/// この機械の今の時刻。
fn now() -> deck_api::Timestamp {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    deck_api::Timestamp::from_unix_secs(secs)
        .unwrap_or_else(|| deck_api::Timestamp::from_unix_secs(0).unwrap())
}

fn run_cost(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_cost(args, server)?;
    let ledger = fetch_cost(&cmd, now())?;
    if cmd.json {
        print_json(&ledger)
    } else {
        print_lines(cost_lines(
            &ledger,
            cmd.project.as_deref(),
            local_utc_offset(),
        ));
        Ok(())
    }
}

fn run_harness(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_harness(args, server)?;
    let response = fetch_harnesses(&cmd)?;
    if cmd.json {
        print_json(&response)
    } else {
        print_lines(harness_lines(
            &response,
            cmd.project.as_deref(),
            local_utc_offset(),
        ));
        Ok(())
    }
}

fn run_run_tally(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_run_tally(args, server)?;
    let table = fetch_run_tally(&cmd, now())?;
    if cmd.json {
        print_json(&table)
    } else {
        print_lines(run_tally_lines(&table, cmd.project.as_deref(), cmd.days));
        Ok(())
    }
}

fn run_time_use(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_time_use(args, server)?;
    let report = fetch_time_use(&cmd, now())?;
    if cmd.json {
        print_json(&report)
    } else {
        print_lines(time_use_lines(&report, local_utc_offset()));
        Ok(())
    }
}

fn run_measurement(args: &[String], server: Option<String>) -> Result<(), CliError> {
    match parse_measurement(args, server, new_key)? {
        MeasurementCommand::List(cmd) => {
            let list = fetch_measurements(&cmd.server)?;
            if cmd.json {
                return print_json(&list);
            }
            print_lines(measurement_list_lines(&list, local_utc_offset()));
            Ok(())
        }
        MeasurementCommand::Set(cmd) => {
            let attached = set_measurement(&cmd)?;
            if cmd.json {
                return print_json(&attached);
            }
            println!("計測の契約を付けた:");
            print_lines(measurement_lines(&attached, local_utc_offset()));
            Ok(())
        }
        MeasurementCommand::Remove(cmd) => {
            remove_measurement(&cmd)?;
            println!(
                "{} の計測の契約を外した（付いていなければ何もしていない）",
                target_text(&cmd.target)
            );
            Ok(())
        }
        MeasurementCommand::Record(cmd) => {
            let result = record_measurement(&cmd)?;
            if cmd.json {
                return print_json(&result);
            }
            println!("計測の結果を残した:");
            print_lines(measurement_result_lines(&result, local_utc_offset()));
            Ok(())
        }
        MeasurementCommand::Results(cmd) => {
            let list = fetch_measurement_results(&cmd)?;
            if cmd.json {
                return print_json(&list);
            }
            print_lines(measurement_results_lines(&list, local_utc_offset()));
            Ok(())
        }
    }
}

fn run_queue(args: &[String], server: Option<String>) -> Result<(), CliError> {
    match parse_queue(args, server, new_key)? {
        QueueCommand::List(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let entries = listed_queue(&state, cmd.project.as_deref(), cmd.all);
            if cmd.json {
                return print_json(&entries);
            }
            print_lines(queue_lines(&entries, local_utc_offset()));
            Ok(())
        }
        QueueCommand::Move(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let id = picked_entry(&state, &cmd.pick)?.id.clone();
            let moved = move_queue_entry(&cmd, &id)?;
            if cmd.json {
                return print_json(&moved);
            }
            println!("{} を {} 番目にした", queue_entry_title(&moved), cmd.to);
            Ok(())
        }
        QueueCommand::Remove(cmd) => {
            let state = fetch_state(&cmd.server)?;
            let entry = picked_entry(&state, &cmd.pick)?;
            if !cmd.yes && !ask(&remove_prompt(entry)) {
                return Err(CliError::Rejected("外さなかった".into()));
            }
            let id = entry.id.clone();
            let removed = remove_queue_entry(&cmd, &id)?;
            if cmd.json {
                return print_json(&removed);
            }
            println!("{} をキューから外した", queue_entry_title(&removed));
            Ok(())
        }
    }
}

fn run_mcp_calls(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_mcp_calls(args, server)?;
    let project = match &cmd.project {
        Some(project) => Some(ProjectCallers::new(
            project,
            &fetch_state(&cmd.server)?,
            &fetch_coordinators(&cmd.server)?,
        )),
        None => None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let since = deck_api::Timestamp::from_unix_secs(now - i64::from(cmd.days) * 86_400)
        .ok_or_else(|| CliError::Usage("今の時刻を読めない".into()))?;
    let page = collect_mcp_calls(&cmd, since, project.as_ref(), |query| {
        fetch_mcp_call_page(&cmd.server, query)
    })?;
    if cmd.json {
        return print_json(&page);
    }
    print_lines(mcp_calls_lines(&page, cmd.days, local_utc_offset()));
    Ok(())
}

/// 窓口から読んでよい企画（#646）。
fn run_gateway_reads(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_gateway_reads(args, server)?;
    let view = run_gateway_reads_request(&cmd)?;
    if cmd.json {
        return print_json(&view);
    }
    print_lines(gateway_reads_lines(&view));
    Ok(())
}

fn run_overnight(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_overnight(args, server)?;
    let offset = local_utc_offset();
    let mode = match cmd.action {
        OvernightAction::Status => fetch_overnight(&cmd.server)?,
        OvernightAction::On { clock, offset_secs } => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let now = deck_api::Timestamp::from_unix_secs(now)
                .ok_or_else(|| CliError::Usage("今の時刻を読めない".into()))?;
            let request = overnight_on_request(now, offset_secs.unwrap_or(offset), clock)?;
            set_overnight(&cmd.server, &request)?
        }
        OvernightAction::Off => set_overnight(
            &cmd.server,
            &deck_api::SetOvernightRequest {
                on: false,
                until: None,
            },
        )?,
        OvernightAction::Summary => {
            let summary = fetch_overnight_summary(&cmd.server)?;
            if cmd.json {
                return print_json(&summary);
            }
            print_lines(overnight_summary_lines(&summary, offset));
            return Ok(());
        }
    };
    if cmd.json {
        return print_json(&mode);
    }
    print_lines(overnight_lines(&mode, offset));
    Ok(())
}

fn run_bot(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_bot(args, server)?;
    let status = match cmd.action {
        BotAction::Status => fetch_bot(&cmd.server)?,
        BotAction::Change { op, note, yes } => change_bot(
            op,
            note,
            || fetch_bot(&cmd.server),
            |command| send_bot(&cmd.server, command),
            |text| yes || ask(text),
            new_key,
        )?,
        BotAction::Release { item, evidence } => {
            let seen = fetch_bot(&cmd.server)?;
            let command = bot_release_command(&seen, &item, evidence, new_key())?;
            send_bot(&cmd.server, &command)?.status
        }
    };
    if cmd.json {
        return print_json(&status);
    }
    print_lines(bot_lines(&status, local_utc_offset()));
    Ok(())
}

fn run_export(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_export(args, server)?;
    let body = fetch_export(&cmd)?;
    if cmd.json {
        println!("{body}");
        return Ok(());
    }
    let export = read_export(&body);
    let file = match (&cmd.out, &export) {
        (Some(file), _) => file.clone(),
        (None, Ok(export)) => default_export_file(export),
        (None, Err(_)) => "deck-export.json".into(),
    };
    write_export(&file, &body)?;
    println!(
        "書き出した: {}（{} バイト）",
        file.display(),
        body.len() + 1
    );
    match export {
        Ok(export) => print_lines(export_lines(&export)),
        // ファイルは書けたので失敗にはしない。件数だけ出せない。
        Err(error) => println!("中身を読めず、件数は出せない: {error}"),
    }
    Ok(())
}

fn run_completion(args: &[String]) -> Result<(), CliError> {
    match args.get(1).map(String::as_str) {
        Some("bash") if args.len() == 2 => print!("{}", bash_script()),
        Some("zsh") if args.len() == 2 => print!("{}", zsh_script()),
        _ => return Err(CliError::Usage(COMPLETION_USAGE.into())),
    }
    Ok(())
}

/// 補完のための隠しコマンド（`__ids attention|track|idea|queue`）。今ある ID を1行ずつ出す。補完の
/// 途中で失敗を見せないよう、届かないときも何も出さずに終わる。
fn print_ids(args: &[String], server: Option<String>) {
    let server = Endpoint {
        base_url: server.unwrap_or_else(|| DEFAULT_SERVER.into()),
    };
    let ids: Vec<String> = match args.get(1).map(String::as_str) {
        Some("attention") => fetch_state(&server)
            .map(|s| s.attention.into_iter().map(|a| a.id.0).collect())
            .unwrap_or_default(),
        Some("track") => fetch_state(&server)
            .map(|s| {
                s.tracks
                    .into_iter()
                    .filter(|c| c.track.archived_at.is_none())
                    .map(|c| c.track.id.0)
                    .collect()
            })
            .unwrap_or_default(),
        Some("queue") => fetch_state(&server)
            .map(|s| {
                s.merge_queue
                    .into_iter()
                    .filter(|e| e.state == deck_api::MergeQueueState::Waiting)
                    .map(|e| e.id.0)
                    .collect()
            })
            .unwrap_or_default(),
        Some("mcp-servers") => fetch_mcp_servers(&server)
            .map(|l| l.servers.into_iter().map(|s| s.name).collect())
            .unwrap_or_default(),
        Some("idea") => fetch_ideas(&server)
            .map(|l| l.ideas.into_iter().map(|i| i.id.0).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    for id in ids {
        println!("{id}");
    }
}

fn run_hosts(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_hosts(args, server)?;
    let offset = local_utc_offset();
    match cmd.action {
        HostsAction::List => {
            let list = fetch_host_capacity(&cmd.server)?;
            if cmd.json {
                return print_json(&list);
            }
            print_lines(host_capacity_lines(&list, offset));
        }
        HostsAction::Status { jobs } => {
            let status = fetch_host_status(&cmd.server)?;
            if cmd.json {
                return print_json(&status);
            }
            print_lines(host_status_lines(&status, jobs, offset));
        }
    }
    Ok(())
}

fn run_notify(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_notify(args, server)?;
    let offset = local_utc_offset();
    let settings = match cmd.action {
        NotifyAction::Show => fetch_notification_settings(&cmd.server)?,
        NotifyAction::Set(request) => set_notification_settings(&cmd.server, &request)?,
        NotifyAction::Reset { yes } => {
            if !yes {
                let current = fetch_notification_settings(&cmd.server)?;
                if !ask(&reset_prompt(&current)) {
                    return Err(CliError::Rejected("戻さなかった".into()));
                }
            }
            set_notification_settings(&cmd.server, &notification_reset_request())?
        }
        NotifyAction::Test => {
            let attempt = send_test_notification(&cmd.server)?;
            if cmd.json {
                return print_json(&attempt);
            }
            println!("{}", attempt_line(&attempt, offset));
            return if attempt.ok {
                Ok(())
            } else {
                Err(CliError::Rejected("テストの1通を送れなかった".into()))
            };
        }
        NotifyAction::Log { attention, limit } => {
            let log = fetch_renotify_log(&cmd.server, attention.as_deref())?;
            if cmd.json {
                return print_json(&log);
            }
            print_lines(renotify_log_lines(&log, limit, offset));
            return Ok(());
        }
    };
    if cmd.json {
        return print_json(&settings);
    }
    print_lines(notification_lines(&settings, offset));
    Ok(())
}

/// 取り込みの元の中身を読む（Claude Code の設定はサービスの PC で読むので `None`）。
fn import_text(from: &McpImportFrom) -> Result<Option<String>, CliError> {
    match from {
        McpImportFrom::ClaudeCode => Ok(None),
        McpImportFrom::File(path) => std::fs::read_to_string(path)
            .map(Some)
            .map_err(|e| CliError::Usage(format!("{} を読めない: {e}", path.display()))),
        McpImportFrom::Stdin => {
            use std::io::Read;
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| CliError::Usage(format!("標準入力を読めない: {e}")))?;
            Ok(Some(text))
        }
    }
}

fn run_mcp_servers(args: &[String], server: Option<String>) -> Result<(), CliError> {
    let cmd = parse_mcp_servers(args, server)?;
    let offset = local_utc_offset();
    match cmd.action {
        McpServersAction::List => {
            let list = fetch_mcp_servers(&cmd.server)?;
            if cmd.json {
                return print_json(&list);
            }
            print_lines(mcp_server_lines(&list, offset));
        }
        McpServersAction::Test { name } => {
            let test = test_mcp_server(&cmd.server, &name)?;
            if cmd.json {
                return print_json(&test);
            }
            print_lines(mcp_test_lines(&name, &test));
            if !test.ok {
                return Err(CliError::Rejected(format!("{name} につながらなかった")));
            }
        }
        McpServersAction::Remove { name } => {
            let list = fetch_mcp_servers(&cmd.server)?;
            let found = find_mcp_server(&list, &name)?;
            if !cmd.yes && !ask(&remove_mcp_prompt(found)) {
                return Err(CliError::Rejected("消さなかった".into()));
            }
            let list = remove_mcp_server(&cmd.server, &name)?;
            if cmd.json {
                return print_json(&list);
            }
            println!("MCP サーバー {name} を消した");
        }
        McpServersAction::Import { from, pick } => {
            let text = import_text(&from)?;
            let preview =
                preview_mcp_import(&cmd.server, &mcp_import_request(text.clone(), Vec::new()))?;
            if pick == McpImportPick::Preview {
                if cmd.json {
                    return print_json(&preview);
                }
                print_lines(mcp_import_lines(&preview));
                return Ok(());
            }
            let picked = picked_candidates(&preview, &pick)?;
            if !cmd.yes
                && let Some(prompt) = replace_prompt(&picked)
            {
                if from == McpImportFrom::Stdin {
                    return Err(CliError::Rejected(
                        "標準入力から読んだので確かめに答えられない。置き換えてよければ --yes を付ける".into(),
                    ));
                }
                if !ask(&prompt) {
                    return Err(CliError::Rejected("取り込まなかった".into()));
                }
            }
            let names: Vec<String> = picked.iter().map(|c| c.name.clone()).collect();
            let keys = picked.iter().map(|c| c.key.clone()).collect();
            let list = import_mcp_servers(&cmd.server, &mcp_import_request(text, keys))?;
            if cmd.json {
                return print_json(&list);
            }
            println!("取り込んだ: {}", names.join("、"));
        }
    }
    Ok(())
}

/// 確かめの1行を標準エラーに出し、標準入力の答えが「はい」か。
fn ask(prompt: &str) -> bool {
    use std::io::Write;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && confirmed(&answer)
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

/// 終わりの値。台本が失敗の種類を見分けるのに使うので、決めた番号は変えない（一覧は docs/cli.md の
/// 「終わりの値」）。1 は、API の失敗でないもの（送る前に今の状態を見て止めた、利用者がやめた など）。
fn exit_code(error: &CliError) -> u8 {
    use deck_api::ApiErrorKind::*;
    match error {
        CliError::Rejected(_) => 1,
        CliError::Usage(_) => 2,
        CliError::Unreachable(_) => 3,
        CliError::Api(error) => match error.kind {
            NotFound => 4,
            NotFetched => 5,
            Invalid => 6,
            Forbidden => 7,
            Conflict => 8,
            Upstream => 9,
            StorageFull => 10,
            Internal => 11,
        },
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{ApiError, ApiErrorKind};

    use super::*;

    /// 失敗の種類ごとの終わりの値。台本が見分けに使うので、変えない（#2075）。docs/cli.md の表と同じ。
    const KINDS: [(ApiErrorKind, u8); 8] = [
        (ApiErrorKind::NotFound, 4),
        (ApiErrorKind::NotFetched, 5),
        (ApiErrorKind::Invalid, 6),
        (ApiErrorKind::Forbidden, 7),
        (ApiErrorKind::Conflict, 8),
        (ApiErrorKind::Upstream, 9),
        (ApiErrorKind::StorageFull, 10),
        (ApiErrorKind::Internal, 11),
    ];

    #[test]
    fn each_kind_of_failure_ends_with_its_own_code() {
        assert_eq!(exit_code(&CliError::Usage("x".into())), 2);
        assert_eq!(exit_code(&CliError::Rejected("やめた".into())), 1);
        assert_eq!(exit_code(&CliError::Unreachable("x".into())), 3);
        for (kind, code) in KINDS {
            let error = CliError::Api(ApiError::new(kind, "x"));
            assert_eq!(exit_code(&error), code, "{kind:?}");
        }
    }
}
