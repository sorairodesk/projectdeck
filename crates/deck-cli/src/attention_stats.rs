//! 判断待ちの集計（`attention stats`、#272③）。注意の予算（いま開いている数・いちばん古い待ち・今日
//! 答えた数、#272①）と、判断パケットの材料不足の割合・出し手ごとの材料の質（#226）をターミナルで見る。
//! `GET /v2/attention-stats` をそのまま読む。

use deck_api::{ATTENTION_STATS_PATH, AttentionStats, PacketGap, Timestamp};

use crate::http::get_json;
use crate::{CliError, Endpoint};

/// 人向けの行に並べる出し手の数の上限。
const SENDERS_SHOWN: usize = 20;

/// `attention stats` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionStatsCommand {
    pub server: Endpoint,
    /// 「今日」を決める時間帯の、UTC との差（秒）。`None` なら手元の時間帯（`date +%z`）を使う。
    pub utc_offset_secs: Option<i32>,
    pub json: bool,
}

/// `+09:00`・`+0900`・`-05:00`・`Z` の形の時差を秒にする（`date +%z` の出力も読める）。±14時間の外は断る。
pub fn parse_utc_offset(text: &str) -> Option<i32> {
    let text = text.trim();
    if text == "Z" || text == "0" {
        return Some(0);
    }
    let (sign, rest) = match text.split_at_checked(1)? {
        ("+", rest) => (1, rest),
        ("-", rest) => (-1, rest),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    if minutes >= 60 || hours * 60 + minutes > 14 * 60 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

/// 手元の時間帯の時差。`date +%z` で読み、読めなければ UTC とする。
pub fn local_utc_offset() -> i32 {
    std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| parse_utc_offset(&text))
        .unwrap_or(0)
}

pub fn fetch_attention_stats(
    server: &Endpoint,
    utc_offset_secs: i32,
) -> Result<AttentionStats, CliError> {
    get_json(
        server,
        &format!("{ATTENTION_STATS_PATH}?utc_offset_secs={utc_offset_secs}"),
    )
}

/// 秒を「2時間15分」「40分」「30秒」のように書く。
pub fn duration_text(secs: u32) -> String {
    match secs {
        s if s < 60 => format!("{s}秒"),
        s if s < 3600 => format!("{}分", s / 60),
        s if s < 86_400 => match (s / 3600, s % 3600 / 60) {
            (h, 0) => format!("{h}時間"),
            (h, m) => format!("{h}時間{m}分"),
        },
        s => format!("{}日{}時間", s / 86_400, s % 86_400 / 3600),
    }
}

fn at(at: Timestamp) -> String {
    at.to_string()
}

/// 画面に出す行。
pub fn attention_stats_lines(stats: &AttentionStats) -> Vec<String> {
    let mut lines = Vec::new();
    match &stats.budget {
        Some(budget) => {
            let oldest = match (budget.oldest_wait_secs, budget.oldest_open_at) {
                (Some(secs), Some(since)) => {
                    format!(
                        "いちばん古い待ち {}（{} から）",
                        duration_text(secs),
                        at(since)
                    )
                }
                _ => "いちばん古い待ち -".into(),
            };
            lines.push(format!(
                "注意の予算：開いている {} 件　{oldest}　今日答えた {} 件（{} から）",
                budget.open,
                budget.answered_today,
                at(budget.day_start)
            ));
        }
        None => lines.push("注意の予算：このサービスの版は出さない（#272① より前）".into()),
    }
    let packets = &stats.packets;
    if packets.checked == 0 {
        lines.push("材料不足：調べた判断待ちはない（bot とクラウドのエージェントの ask_user だけを調べる）".into());
    } else {
        let gaps: Vec<String> = PacketGap::ALL
            .into_iter()
            .map(|gap| {
                let count = packets
                    .gaps
                    .iter()
                    .find(|c| c.gap == gap)
                    .map_or(0, |c| c.count);
                format!("{} {count}", gap.label())
            })
            .collect();
        lines.push(format!(
            "材料不足：調べた {} 件のうち {} 件（{}）　{}",
            packets.checked,
            packets.incomplete,
            packets
                .incomplete_percent
                .map_or_else(|| "-".into(), |p| format!("{p}%")),
            gaps.join("・")
        ));
    }
    if let Some(material) = &stats.material {
        lines.push(format!(
            "材料の質：{}（判断は {}、差し戻しは {} から）",
            material.total.text(),
            at(material.decided_since),
            at(material.sent_back_since)
        ));
        lines.extend(
            material
                .sender_lines(SENDERS_SHOWN)
                .into_iter()
                .map(|line| format!("  {line}")),
        );
    }
    lines.push(format!(
        "数えた範囲：開いているものと、閉じたもの {} 件（新しいものから、上限 {} 件ずつ）",
        stats.closed_counted, stats.closed_limit
    ));
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AskSender, AskSenderKind, AttentionBudget, MaterialCounts, MaterialStats, PacketGapCount,
        PacketStats, SenderMaterial,
    };

    use super::*;

    fn ts(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn stats() -> AttentionStats {
        AttentionStats {
            generated_at: ts("2026-12-01T09:30:00Z"),
            closed_counted: 56,
            closed_limit: 2000,
            tiers: Vec::new(),
            kinds: Vec::new(),
            packets: PacketStats {
                checked: 4,
                incomplete: 1,
                incomplete_percent: Some(25),
                gaps: vec![
                    PacketGapCount {
                        gap: PacketGap::Recommendation,
                        count: 1,
                    },
                    PacketGapCount {
                        gap: PacketGap::Premise,
                        count: 1,
                    },
                ],
            },
            budget: Some(AttentionBudget {
                open: 2,
                oldest_open_at: Some(ts("2026-12-01T08:00:00Z")),
                oldest_wait_secs: Some(5400),
                answered_today: 7,
                day_start: ts("2026-11-30T15:00:00Z"),
            }),
            material: None,
        }
    }

    #[test]
    fn reads_offsets_in_date_format() {
        assert_eq!(parse_utc_offset("+0900\n"), Some(32_400));
        assert_eq!(parse_utc_offset("+09:00"), Some(32_400));
        assert_eq!(parse_utc_offset("-05:30"), Some(-19_800));
        assert_eq!(parse_utc_offset("Z"), Some(0));
        for bad in ["9", "+9", "+1500", "+09:60", "JST", ""] {
            assert_eq!(parse_utc_offset(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(30), "30秒");
        assert_eq!(duration_text(2400), "40分");
        assert_eq!(duration_text(7200), "2時間");
        assert_eq!(duration_text(5400), "1時間30分");
        assert_eq!(duration_text(90_000), "1日1時間");
    }

    #[test]
    fn lines_show_budget_and_packets() {
        let lines = attention_stats_lines(&stats());
        assert_eq!(
            lines[0],
            "注意の予算：開いている 2 件　いちばん古い待ち 1時間30分（2026-12-01T08:00:00Z から）　今日答えた 7 件（2026-11-30T15:00:00Z から）"
        );
        assert_eq!(
            lines[1],
            "材料不足：調べた 4 件のうち 1 件（25%）　選択肢が2つ未満 0・推しなし 1・前提なし 1・期限なし 0"
        );
        assert!(lines[2].contains("56 件"));
    }

    #[test]
    fn older_servers_and_empty_counts_still_read() {
        let mut old = stats();
        old.budget = None;
        old.packets = PacketStats::default();
        let lines = attention_stats_lines(&old);
        assert!(lines[0].contains("出さない"));
        assert!(lines[1].starts_with("材料不足：調べた判断待ちはない"));
    }

    #[test]
    fn lines_show_the_material_of_each_sender() {
        let counts = MaterialCounts {
            asked: 6,
            incomplete: 0,
            incomplete_percent: Some(0),
            decided: 3,
            short: 1,
            ..MaterialCounts::default()
        };
        let sender = |id: usize| SenderMaterial {
            sender: AskSender {
                kind: AskSenderKind::CloudTrack,
                id: format!("t{id}"),
            },
            name: None,
            counts: counts.clone(),
        };
        let mut stats = stats();
        stats.material = Some(MaterialStats {
            total: counts.clone(),
            senders: (0..SENDERS_SHOWN + 2).map(sender).collect(),
            decided_since: ts("2026-11-30T00:00:00Z"),
            sent_back_since: ts("2026-12-01T00:00:00Z"),
        });
        let lines = attention_stats_lines(&stats);
        assert_eq!(
            lines[2],
            "材料の質：判断 3 件のうち、あとで不足 1・出した 6 件のうち、欠け 0（0%）・差し戻し 0（判断は 2026-11-30T00:00:00Z、差し戻しは 2026-12-01T00:00:00Z から）"
        );
        assert!(lines[3].starts_with("  クラウド（t0）：判断 3 件"));
        assert_eq!(lines.len(), 2 + 1 + SENDERS_SHOWN + 1 + 1);
        assert_eq!(lines[3 + SENDERS_SHOWN], "  ほかの出し手 2 件");
    }
}
