//! おやすみモード（`overnight`、#412 をターミナルから使う）。`GET /v2/overnight` で今の状態、
//! `POST /v2/overnight` で ON・OFF、`GET /v2/overnight/summary` で最後に終わった夜のまとめ（戻し方つき）。
//!
//! 切り替えは利用者の操作なので、画面の月のボタンと同じ口だけを使う（bot の道具には出さない）。
//! 終わる時刻は画面と同じく `HH:MM` で選び、既定は次に来る 8:00（画面の既定と同じ）。

use deck_api::{
    AttentionAnswer, AttentionItem, MAX_OVERNIGHT_HOURS, OvernightMode, OvernightSpan,
    OvernightSummary, SetOvernightRequest, SettingsRoute, Timestamp,
};

use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

pub const OVERNIGHT_USAGE: &str = "deck-cli overnight [status] [--json] [--server <URL>]
    おやすみモードが ON か、いつ終わるか、最後に終わった夜を出す。

deck-cli overnight on [--until <HH:MM>] [--utc-offset <+09:00 の形>] [--json] [--server <URL>]
    おやすみモードを ON にする（ON の間なら終わる時刻だけを変える）。終わる時刻は次に来る HH:MM で、
    既定は 08:00、今から 24 時間まで。時刻は --utc-offset の時間帯（省けば手元の時間帯）。

deck-cli overnight off [--json] [--server <URL>]
    おやすみモードを OFF にする（OFF の間なら何もしない）。

deck-cli overnight summary [--json] [--server <URL>]
    最後に終わった夜のまとめ：待っている判断、Deck が決めた判断と戻し方、断った権限の確認、
    期限で閉じた判断、止まりとぶつかりの知らせ。";

/// 終わる時刻の既定（画面の `DEFAULT_CLOCK` と同じ）。
pub const OVERNIGHT_DEFAULT_CLOCK: &str = "08:00";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OvernightAction {
    Status,
    /// 終わる時刻（`HH:MM`）と、その時間帯（UTC からの秒。省けば手元の時間帯）。
    On {
        clock: (i64, i64),
        offset_secs: Option<i32>,
    },
    Off,
    Summary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvernightCommand {
    pub server: Endpoint,
    pub action: OvernightAction,
    pub json: bool,
}

fn parse_clock(value: &str) -> Option<(i64, i64)> {
    let (h, m) = value.split_once(':')?;
    let (h, m) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

pub fn parse_overnight(
    args: &[String],
    server: Option<String>,
) -> Result<OvernightCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{OVERNIGHT_USAGE}"));
    let [command, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "overnight" {
        return Err(usage("知らないコマンド"));
    }
    let (action, rest) = match rest.first().map(String::as_str) {
        Some(name) if !name.starts_with("--") => (name, &rest[1..]),
        _ => ("status", rest),
    };
    let (rest, json) = args::take_flag(rest, "--json");
    let on = action == "on";
    let mut server = server;
    let mut clock = None;
    let mut offset_secs = None;
    let mut bad = None;
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--until" if on => match parse_clock(&value) {
                Some(hm) => clock = Some(hm),
                None => bad = Some(format!("--until は 08:00 の形にする: {value}")),
            },
            "--utc-offset" if on => match crate::parse_utc_offset(&value) {
                Some(offset) => offset_secs = Some(offset),
                None => bad = Some(format!("--utc-offset は +09:00 の形にする: {value}")),
            },
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let action = match action {
        "status" => OvernightAction::Status,
        "on" => OvernightAction::On {
            clock: clock.unwrap_or_else(|| parse_clock(OVERNIGHT_DEFAULT_CLOCK).unwrap_or((8, 0))),
            offset_secs,
        },
        "off" => OvernightAction::Off,
        "summary" => OvernightAction::Summary,
        _ => return Err(usage("知らない操作")),
    };
    Ok(OvernightCommand {
        server: endpoint(server),
        action,
        json,
    })
}

/// `now` のあとで最初に来る、時間帯 `offset_secs` の `h:m`。
pub fn next_clock(now: Timestamp, offset_secs: i32, (h, m): (i64, i64)) -> Option<Timestamp> {
    let offset = i64::from(offset_secs);
    let local = now.unix_secs() + offset;
    let midnight = local - local.rem_euclid(86_400);
    let mut at = midnight + h * 3600 + m * 60;
    if at <= local {
        at += 86_400;
    }
    Timestamp::from_unix_secs(at - offset)
}

/// ON にする本文。終わる時刻が今から [`MAX_OVERNIGHT_HOURS`] 時間を超えるなら断る（次に来る時刻なので
/// ふつうは超えない）。
pub fn overnight_on_request(
    now: Timestamp,
    offset_secs: i32,
    clock: (i64, i64),
) -> Result<SetOvernightRequest, CliError> {
    let until = next_clock(now, offset_secs, clock)
        .filter(|until| now.secs_until(*until) <= MAX_OVERNIGHT_HOURS * 3600)
        .ok_or_else(|| CliError::Usage("終わる時刻を決められない".into()))?;
    Ok(SetOvernightRequest {
        on: true,
        until: Some(until),
    })
}

pub fn fetch_overnight(server: &Endpoint) -> Result<OvernightMode, CliError> {
    get_json(server, SettingsRoute::GetOvernight.path())
}

pub fn set_overnight(
    server: &Endpoint,
    request: &SetOvernightRequest,
) -> Result<OvernightMode, CliError> {
    post_json(server, SettingsRoute::SetOvernight.path(), request)
}

pub fn fetch_overnight_summary(server: &Endpoint) -> Result<OvernightSummary, CliError> {
    get_json(server, SettingsRoute::GetOvernightSummary.path())
}

fn span(night: &OvernightSpan, offset_secs: i32) -> String {
    format!(
        "{} 〜 {}",
        short(night.since, offset_secs),
        short(night.until, offset_secs)
    )
}

/// 今の状態の行。
pub fn overnight_lines(mode: &OvernightMode, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![match &mode.active {
        Some(night) => format!(
            "おやすみモードは ON（{} から {} まで）",
            short(night.since, offset_secs),
            short(night.until, offset_secs)
        ),
        None => "おやすみモードは OFF".into(),
    }];
    if let Some(last) = &mode.last {
        lines.push(format!(
            "最後に終わった夜：{}（まとめは deck-cli overnight summary）",
            span(last, offset_secs)
        ));
    }
    lines
}

fn item_line(item: &AttentionItem) -> String {
    let mark = match item.high_impact {
        Some(true) => "（main・費用・権限・公開にかかわる）",
        _ => "",
    };
    format!(
        "  - {}{mark}  [{}]",
        item.ask.lines().next().unwrap_or(""),
        item.id.0
    )
}

fn chosen(item: &AttentionItem) -> Option<String> {
    let AttentionAnswer::Choice(choice) = item.answer.as_ref()? else {
        return None;
    };
    let picked: Vec<&str> = choice
        .indexes
        .iter()
        .filter_map(|&i| item.options.get(usize::try_from(i).ok()?))
        .map(String::as_str)
        .collect();
    (!picked.is_empty()).then(|| picked.join("、"))
}

/// 夜のまとめの行。中身のない区分は出さない。
pub fn overnight_summary_lines(summary: &OvernightSummary, offset_secs: i32) -> Vec<String> {
    let mut lines = vec![format!("夜：{}", span(&summary.night, offset_secs))];
    let section = |title: &str, items: &[AttentionItem], lines: &mut Vec<String>| {
        if items.is_empty() {
            return;
        }
        lines.push(format!("{title}（{} 件）", items.len()));
        lines.extend(items.iter().map(item_line));
    };
    section("答えを待っている判断", &summary.waiting, &mut lines);
    if !summary.decided.is_empty() {
        lines.push(format!("Deck が決めた判断（{} 件）", summary.decided.len()));
        for item in &summary.decided {
            lines.push(item_line(item));
            if let Some(chosen) = chosen(item) {
                lines.push(format!("    選んだ：{chosen}"));
            }
            match summary.undo.iter().find(|u| u.attention == item.id) {
                Some(undo) => lines.push(format!("    戻し方：{}", undo.how)),
                None => lines.push("    戻し方：書けない（中身を見て決める）".into()),
            }
        }
    }
    section("断った権限の確認", &summary.declined, &mut lines);
    section("期限で閉じた判断", &summary.timed_out, &mut lines);
    section("止まりとぶつかりの知らせ", &summary.notices, &mut lines);
    if lines.len() == 1 {
        lines.push("この夜に開いた・閉じた判断待ちはない".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, AttentionKind, AttentionStatus, ChoiceAnswer, OvernightUndo, TimeoutDefault,
    };

    use super::*;

    const JST: i32 = 9 * 3600;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    /// 2026-12-13 の日本時間 `h:m`。
    fn jst(h: i64, m: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_797_087_600 + h * 3600 + m * 60).unwrap()
    }

    fn item(id: &str, ask: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Answered,
            ask: ask.into(),
            options: vec!["進める".into(), "やめる".into()],
            multi_select: false,
            recommended: Some(0),
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: jst(23, 0),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Proceed,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn parse_reads_each_action() {
        let parse = |line: &str| parse_overnight(&words(line), None);
        assert_eq!(parse("overnight").unwrap().action, OvernightAction::Status);
        assert!(parse("overnight --json").unwrap().json);
        assert_eq!(
            parse("overnight on").unwrap().action,
            OvernightAction::On {
                clock: (8, 0),
                offset_secs: None
            }
        );
        assert_eq!(
            parse("overnight on --until 6:30 --utc-offset +09:00")
                .unwrap()
                .action,
            OvernightAction::On {
                clock: (6, 30),
                offset_secs: Some(JST)
            }
        );
        assert_eq!(parse("overnight off").unwrap().action, OvernightAction::Off);
        assert_eq!(
            parse("overnight summary --json").unwrap().action,
            OvernightAction::Summary
        );
        let err = |line: &str| match parse(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err("overnight on --until 25:00").contains("--until は 08:00 の形"));
        assert!(err("overnight off --until 08:00").contains("知らない指定 --until"));
        assert!(err("overnight sleep").contains("知らない操作"));
    }

    #[test]
    fn on_picks_the_next_clock() {
        // 夜 23 時に 8:00 を選ぶと次の朝。
        let request = overnight_on_request(jst(23, 0), JST, (8, 0)).unwrap();
        assert_eq!(request.until, Some(jst(32, 0)));
        assert!(request.on);
        // 朝 7 時に 8:00 なら今日の 8:00。ちょうど 8:00 なら次の日。
        assert_eq!(next_clock(jst(7, 0), JST, (8, 0)), Some(jst(8, 0)));
        assert_eq!(next_clock(jst(8, 0), JST, (8, 0)), Some(jst(32, 0)));
    }

    #[test]
    fn status_and_summary_lines() {
        let night = OvernightSpan {
            since: jst(23, 0),
            until: jst(32, 0),
        };
        let lines = overnight_lines(
            &OvernightMode {
                active: Some(night),
                last: None,
            },
            JST,
        );
        assert_eq!(
            lines,
            ["おやすみモードは ON（12/13 23:00 から 12/14 08:00 まで）"]
        );
        let off = overnight_lines(&OvernightMode::default(), 0);
        assert_eq!(off, ["おやすみモードは OFF"]);

        let mut decided = item("a-1", "PR を入れる？\n詳しく");
        decided.answer = Some(AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        }));
        let mut about_main = item("w-2", "main に入れる？");
        about_main.high_impact = Some(true);
        let summary = OvernightSummary {
            night,
            waiting: vec![item("w-1", "設計を選ぶ"), about_main],
            decided: vec![decided, item("a-2", "Issue を閉じる？")],
            undo: vec![OvernightUndo {
                attention: AttentionId("a-1".into()),
                how: "PR を revert する".into(),
            }],
            declined: Vec::new(),
            timed_out: Vec::new(),
            notices: Vec::new(),
        };
        assert_eq!(
            overnight_summary_lines(&summary, JST),
            [
                "夜：12/13 23:00 〜 12/14 08:00",
                "答えを待っている判断（2 件）",
                "  - 設計を選ぶ  [w-1]",
                "  - main に入れる？（main・費用・権限・公開にかかわる）  [w-2]",
                "Deck が決めた判断（2 件）",
                "  - PR を入れる？  [a-1]",
                "    選んだ：進める",
                "    戻し方：PR を revert する",
                "  - Issue を閉じる？  [a-2]",
                "    戻し方：書けない（中身を見て決める）",
            ]
        );
    }
}
