//! 判断待ちの通知（ntfy）の設定（`notify`、#355・#237 をターミナルから使う）。
//!
//! - `notify`（`show`）：`GET /v2/notification-settings`。
//! - `notify on`・`off`・`set`・`reset`：`POST /v2/notification-settings`。省いた項目は変えない。
//!   `reset` は画面で変えた値を消して設定ファイルの値に戻すので、確かめの1行を出す（`--yes` で省く）。
//! - `notify test`：`POST /v2/notification-settings/test`。今の設定でテストの1通を送る。
//! - `notify log`：`GET /v2/renotify-log`。答えのない重い判断待ちを知らせ直した履歴（#237）。
//!
//! 設定を変えるのは利用者の操作なので、画面と同じ口だけを使う（bot の道具には出さない）。鍵（トークン）は
//! 設定ファイルにだけ書けるので、ここでも変えられない。

use deck_api::{
    AttentionStatus, MAX_NOTIFICATION_DELAY_SECS, NotificationAttempt, NotificationSettings,
    RENOTIFY_AFTER_MINUTES_MAX, RENOTIFY_AFTER_MINUTES_MIN, RENOTIFY_LOG_PATH, RENOTIFY_MAX_LIMIT,
    RenotifyLog, RenotifyLogEntry, SetNotificationSettingsRequest, SettingsRoute, percent_encode,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const NOTIFY_USAGE: &str = "deck-cli notify [show] [--json] [--server <URL>]
    判断待ちの通知（ntfy）の今の設定と、最後に送った結果を出す。

deck-cli notify on|off [--json] [--server <URL>]
    判断待ちを知らせる・知らせないを切り替える（送り先の topic がなければ ON にできない）。

deck-cli notify set [--ntfy-server <URL>] [--topic <名前>] [--detail on|off] [--click <URL>]
                    [--delay <秒>] [--renotify-after <分>] [--renotify-max <回>] [--json] [--server <URL>]
    書いた項目だけを変える。--detail on で問いと作業も送る（off は種類だけ）。--click '' で通知を
    押しても何も開かないようにする。--delay は判断待ちが開いてから送るまで（0〜3600 秒）。
    --renotify-after と --renotify-max は、答えのない重い判断待ちを知らせ直す間隔（30〜1440 分）と
    1件あたりの回数（0〜5、0 で知らせ直さない）。鍵（トークン）は設定ファイルでだけ変えられる。

deck-cli notify reset [--yes] [--json] [--server <URL>]
    画面やここで変えた値をすべて消し、設定ファイルの値に戻す。送る前に確かめの1行を出して y を待つ
    （--yes で省く）。

deck-cli notify test [--json] [--server <URL>]
    今の設定でテストの1通を送り、ntfy のサーバーが受け取ったかを出す（スマホに届いたかまでは分からない）。

deck-cli notify log [--attention <判断待ちの ID>] [--limit <件数>] [--json] [--server <URL>]
    答えのない重い判断待ちを知らせ直した履歴を新しい順に出す（既定 20 件）。";

/// `notify log` で出す既定の件数。
pub const NOTIFY_LOG_DEFAULT_LIMIT: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyAction {
    Show,
    /// 設定を変える（`on`・`off`・`set`）。
    Set(SetNotificationSettingsRequest),
    /// 設定ファイルの値に戻す。`yes` で確かめを省く。
    Reset {
        yes: bool,
    },
    Test,
    Log {
        attention: Option<String>,
        limit: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyCommand {
    pub server: Endpoint,
    pub action: NotifyAction,
    pub json: bool,
}

fn number_in(value: &str, min: u32, max: u32) -> Option<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| (min..=max).contains(n))
}

pub fn parse_notify(args: &[String], server: Option<String>) -> Result<NotifyCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{NOTIFY_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "notify" {
        return Err(usage("知らないコマンド"));
    }
    let (action, rest) = match rest.first().map(String::as_str) {
        Some(name) if !name.starts_with("--") => (name, &rest[1..]),
        _ => ("show", rest),
    };
    let (rest, [json, yes]) = args::take_flags(rest, ["--json", "--yes"]);
    if yes && action != "reset" {
        return Err(usage("--yes は reset だけに使う"));
    }
    let (set, log) = (action == "set", action == "log");
    let mut server = server;
    let mut request = SetNotificationSettingsRequest::default();
    let (mut attention, mut limit) = (None, NOTIFY_LOG_DEFAULT_LIMIT);
    let mut bad = None;
    args::split(&rest, false, &usage, |name, value| {
        let mut fail = |message: String| bad = bad.take().or(Some(message));
        match name {
            "--server" => server = Some(value),
            "--ntfy-server" if set => request.server = Some(value),
            "--topic" if set => request.topic = Some(value),
            "--detail" if set => match value.as_str() {
                "on" => request.detail = Some(true),
                "off" => request.detail = Some(false),
                _ => fail(format!("--detail は on か off にする: {value}")),
            },
            "--click" if set => request.click = Some(value),
            "--delay" if set => match number_in(&value, 0, MAX_NOTIFICATION_DELAY_SECS) {
                Some(secs) => request.delay_secs = Some(secs),
                None => fail(format!(
                    "--delay は 0〜{MAX_NOTIFICATION_DELAY_SECS} 秒にする: {value}"
                )),
            },
            "--renotify-after" if set => {
                match number_in(
                    &value,
                    RENOTIFY_AFTER_MINUTES_MIN,
                    RENOTIFY_AFTER_MINUTES_MAX,
                ) {
                    Some(minutes) => request.renotify_after_minutes = Some(minutes),
                    None => fail(format!(
                        "--renotify-after は {RENOTIFY_AFTER_MINUTES_MIN}〜{RENOTIFY_AFTER_MINUTES_MAX} 分にする: {value}"
                    )),
                }
            }
            "--renotify-max" if set => match number_in(&value, 0, RENOTIFY_MAX_LIMIT) {
                Some(count) => request.renotify_max = Some(count),
                None => fail(format!(
                    "--renotify-max は 0〜{RENOTIFY_MAX_LIMIT} 回にする: {value}"
                )),
            },
            "--attention" if log => attention = Some(value),
            "--limit" if log => match value.parse::<usize>() {
                Ok(count) if count > 0 => limit = count,
                _ => fail(format!("--limit は 1 以上の数にする: {value}")),
            },
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let action = match action {
        "show" => NotifyAction::Show,
        "on" | "off" => NotifyAction::Set(SetNotificationSettingsRequest {
            enabled: Some(action == "on"),
            ..Default::default()
        }),
        "set" if request == SetNotificationSettingsRequest::default() => {
            return Err(usage("変える項目を1つ以上書く"));
        }
        "set" => NotifyAction::Set(request),
        "reset" => NotifyAction::Reset { yes },
        "test" => NotifyAction::Test,
        "log" => NotifyAction::Log { attention, limit },
        _ => return Err(usage("知らない操作")),
    };
    Ok(NotifyCommand {
        server: endpoint(server),
        action,
        json,
    })
}

pub fn fetch_notification_settings(server: &Endpoint) -> Result<NotificationSettings, CliError> {
    get_json(server, SettingsRoute::GetNotificationSettings.path())
}

pub fn set_notification_settings(
    server: &Endpoint,
    request: &SetNotificationSettingsRequest,
) -> Result<NotificationSettings, CliError> {
    post_json(
        server,
        SettingsRoute::SetNotificationSettings.path(),
        request,
    )
}

/// 設定ファイルの値に戻す本文。
pub fn notification_reset_request() -> SetNotificationSettingsRequest {
    SetNotificationSettingsRequest {
        reset: true,
        ..Default::default()
    }
}

pub fn send_test_notification(server: &Endpoint) -> Result<NotificationAttempt, CliError> {
    post_json(
        server,
        SettingsRoute::TestNotification.path(),
        &serde_json::json!({}),
    )
}

/// `GET /v2/renotify-log` のパス（判断待ちで絞るときは問い合わせを付ける）。
pub fn renotify_log_path(attention: Option<&str>) -> String {
    match attention {
        Some(id) => format!("{RENOTIFY_LOG_PATH}?attention={}", percent_encode(id)),
        None => RENOTIFY_LOG_PATH.into(),
    }
}

pub fn fetch_renotify_log(
    server: &Endpoint,
    attention: Option<&str>,
) -> Result<RenotifyLog, CliError> {
    get_json(server, &renotify_log_path(attention))
}

/// 戻す前の確かめの1行。
pub fn reset_prompt(settings: &NotificationSettings) -> String {
    if settings.changed_on_screen {
        "画面やここで変えた通知の設定をすべて消し、設定ファイルの値に戻す。戻す？ [y/N] ".into()
    } else {
        "画面で変えた値はないが、設定ファイルの値に戻す。戻す？ [y/N] ".into()
    }
}

/// 送った結果の1行。
pub fn attempt_line(attempt: &NotificationAttempt, offset_secs: i32) -> String {
    let what = if attempt.test {
        "テストの1通"
    } else {
        "判断待ちの知らせ"
    };
    match (attempt.ok, &attempt.error) {
        (true, _) => format!(
            "{} {what}：ntfy のサーバーが受け取った",
            short(attempt.at, offset_secs)
        ),
        (false, Some(error)) => format!(
            "{} {what}：送れなかった（{error}）",
            short(attempt.at, offset_secs)
        ),
        (false, None) => format!("{} {what}：送れなかった", short(attempt.at, offset_secs)),
    }
}

/// 今の設定の行。
pub fn notification_lines(settings: &NotificationSettings, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![match (settings.enabled, &settings.topic) {
        (true, _) => "通知は ON".to_string(),
        (false, None) => "通知は OFF（送り先の topic がまだない）".into(),
        (false, Some(_)) => "通知は OFF".into(),
    }];
    let token = if settings.uses_token {
        "鍵あり"
    } else {
        "鍵なし"
    };
    lines.push(match &settings.topic {
        Some(topic) => format!("送り先：{}/{topic}（{token}）", settings.server),
        None => format!("送り先：{}（topic なし、{token}）", settings.server),
    });
    lines.push(if settings.detail {
        "中身：問いと作業も送る".into()
    } else {
        "中身：種類だけを送る".into()
    });
    lines.push(match &settings.click {
        Some(url) => format!("押したら開く：{url}"),
        None => "押したら開く：なし".into(),
    });
    lines.push(format!(
        "送るまで待つ：{} 秒（その間に答えたものは送らない）",
        settings.delay_secs
    ));
    lines.push(if settings.renotify_max == 0 {
        "知らせ直し：しない".into()
    } else {
        format!(
            "知らせ直し：答えのない重い判断待ちを {} 分おきに、1件あたり最大 {} 回",
            settings.renotify_after_minutes, settings.renotify_max
        )
    });
    if settings.changed_on_screen {
        lines.push("画面で変えた値がある（deck-cli notify reset で設定ファイルの値に戻す）".into());
    }
    if let Some(last) = &settings.last {
        lines.push(format!("最後に送った：{}", attempt_line(last, offset_secs)));
    }
    lines
}

fn status_word(status: AttentionStatus) -> &'static str {
    match status {
        AttentionStatus::Open => "開いている",
        AttentionStatus::Answered => "答えた",
        AttentionStatus::Dismissed => "閉じた",
    }
}

fn log_line(entry: &RenotifyLogEntry, offset_secs: i32) -> String {
    let sent = if entry.sent {
        "送った"
    } else {
        "送れずに諦めた"
    };
    let mut text = format!(
        "{} {} 回目 {sent}  {}",
        short(entry.at, offset_secs),
        entry.round,
        entry
            .title
            .as_deref()
            .and_then(|t| t.lines().next())
            .unwrap_or("（問いが見つからない）")
    );
    match (entry.status, entry.resolved_at) {
        (Some(status), Some(at)) => text.push_str(&format!(
            "（{} {}）",
            status_word(status),
            short(at, offset_secs)
        )),
        (Some(status), None) => text.push_str(&format!("（{}）", status_word(status))),
        _ => {}
    }
    text.push_str(&format!("  [{}]", entry.attention.0));
    text
}

/// 知らせ直しの履歴の行。新しい順に `limit` 件。
pub fn renotify_log_lines(log: &RenotifyLog, limit: usize, offset_secs: i32) -> Vec<String> {
    if log.entries.is_empty() {
        return vec!["知らせ直した判断待ちはない".into()];
    }
    let mut lines: Vec<String> = log
        .entries
        .iter()
        .take(limit)
        .map(|entry| log_line(entry, offset_secs))
        .collect();
    if log.entries.len() > limit {
        lines.push(format!(
            "ほか {} 件（--limit で増やす）",
            log.entries.len() - limit
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{AttentionId, Timestamp};

    use super::*;

    const JST: i32 = 9 * 3600;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    /// 2026-12-14 の日本時間 `h:m`。
    fn jst(h: i64, m: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_797_174_000 + h * 3600 + m * 60).unwrap()
    }

    fn settings() -> NotificationSettings {
        NotificationSettings {
            enabled: true,
            server: "https://ntfy.example".into(),
            topic: Some("deck-x".into()),
            uses_token: false,
            detail: false,
            click: None,
            delay_secs: 60,
            renotify_after_minutes: 240,
            renotify_max: 2,
            changed_on_screen: false,
            last: None,
        }
    }

    #[test]
    fn parse_reads_each_action() {
        let parse = |line: &str| parse_notify(&words(line), None);
        assert_eq!(parse("notify").unwrap().action, NotifyAction::Show);
        assert!(parse("notify show --json").unwrap().json);
        assert_eq!(
            parse("notify on").unwrap().action,
            NotifyAction::Set(SetNotificationSettingsRequest {
                enabled: Some(true),
                ..Default::default()
            })
        );
        assert_eq!(
            parse("notify set --renotify-after 120 --renotify-max 0 --detail on --delay 0")
                .unwrap()
                .action,
            NotifyAction::Set(SetNotificationSettingsRequest {
                detail: Some(true),
                delay_secs: Some(0),
                renotify_after_minutes: Some(120),
                renotify_max: Some(0),
                ..Default::default()
            })
        );
        assert_eq!(
            parse("notify set --topic t --ntfy-server http://127.0.0.1:1")
                .unwrap()
                .action,
            NotifyAction::Set(SetNotificationSettingsRequest {
                topic: Some("t".into()),
                server: Some("http://127.0.0.1:1".into()),
                ..Default::default()
            })
        );
        assert_eq!(
            parse("notify reset --yes").unwrap().action,
            NotifyAction::Reset { yes: true }
        );
        assert_eq!(parse("notify test").unwrap().action, NotifyAction::Test);
        assert_eq!(
            parse("notify log --attention a-1 --limit 5")
                .unwrap()
                .action,
            NotifyAction::Log {
                attention: Some("a-1".into()),
                limit: 5
            }
        );
        let err = |line: &str| match parse(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("notify set").contains("変える項目を1つ以上"));
        assert!(err("notify set --renotify-after 10").contains("30〜1440 分"));
        assert!(err("notify set --renotify-max 6").contains("0〜5 回"));
        assert!(err("notify set --delay 4000").contains("0〜3600 秒"));
        assert!(err("notify set --detail yes").contains("on か off"));
        assert!(err("notify on --topic t").contains("知らない指定 --topic"));
        assert!(err("notify test --yes").contains("--yes は reset"));
        assert!(err("notify log --limit 0").contains("1 以上"));
        assert!(err("notify mute").contains("知らない操作"));
    }

    #[test]
    fn log_path_escapes_the_attention() {
        assert_eq!(renotify_log_path(None), "/v2/renotify-log");
        assert_eq!(
            renotify_log_path(Some("a b")),
            "/v2/renotify-log?attention=a%20b"
        );
    }

    #[test]
    fn settings_lines() {
        assert_eq!(
            notification_lines(&settings(), JST),
            [
                "通知は ON",
                "送り先：https://ntfy.example/deck-x（鍵なし）",
                "中身：種類だけを送る",
                "押したら開く：なし",
                "送るまで待つ：60 秒（その間に答えたものは送らない）",
                "知らせ直し：答えのない重い判断待ちを 240 分おきに、1件あたり最大 2 回",
            ]
        );
        let mut off = settings();
        off.enabled = false;
        off.topic = None;
        off.renotify_max = 0;
        off.changed_on_screen = true;
        off.click = Some("https://deck.example/web/".into());
        off.last = Some(NotificationAttempt {
            at: jst(14, 0),
            test: true,
            ok: false,
            error: Some("届かない".into()),
        });
        let lines = notification_lines(&off, JST);
        assert_eq!(lines[0], "通知は OFF（送り先の topic がまだない）");
        assert_eq!(
            lines[1],
            "送り先：https://ntfy.example（topic なし、鍵なし）"
        );
        assert_eq!(lines[3], "押したら開く：https://deck.example/web/");
        assert_eq!(lines[5], "知らせ直し：しない");
        assert!(lines[6].contains("notify reset"));
        assert_eq!(
            lines[7],
            "最後に送った：12/14 14:00 テストの1通：送れなかった（届かない）"
        );
        assert!(reset_prompt(&off).starts_with("画面やここで変えた"));
        assert!(reset_prompt(&settings()).starts_with("画面で変えた値はない"));
    }

    #[test]
    fn log_lines() {
        let entry = |round: u32, sent: bool| RenotifyLogEntry {
            attention: AttentionId("a-1".into()),
            round,
            at: jst(10 + i64::from(round) * 4, 0),
            sent,
            title: Some("本番に入れる？\n詳しく".into()),
            status: Some(AttentionStatus::Answered),
            resolved_at: Some(jst(20, 0)),
        };
        let log = RenotifyLog {
            entries: vec![entry(2, false), entry(1, true)],
        };
        assert_eq!(
            renotify_log_lines(&log, 1, JST),
            [
                "12/14 18:00 2 回目 送れずに諦めた  本番に入れる？（答えた 12/14 20:00）  [a-1]",
                "ほか 1 件（--limit で増やす）",
            ]
        );
        assert_eq!(
            renotify_log_lines(&RenotifyLog { entries: vec![] }, 5, JST),
            ["知らせ直した判断待ちはない"]
        );
    }
}
