//! 稼働状況の画面の「Claude の利用枠（5時間）」の値（`HostStatus::claude_usage`、#99）。
//! 出す文と棒の長さをここで作り、画面（`view::host_load`）は描くだけにする。ブラウザなしで試験できる。

use deck_api::{ClaudeUsage, ClaudeUsageBlock, Timestamp};

/// 見込みが目安のこの百分率以上なら、注意の色にする。
pub const WARN_PERCENT: i64 = 100;
/// 出す終わったブロックの数。
const FINISHED_SHOWN: usize = 5;

/// 利用枠の欄に出すもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsagePanel {
    /// いまのブロック。直近5時間に使っていなければ `None`。
    pub current: Option<CurrentBlock>,
    /// いまのブロックがないときの1行。
    pub idle: Option<String>,
    /// 終わったブロック（新しい順）。
    pub finished: Vec<FinishedRow>,
}

/// いまのブロック。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBlock {
    /// 右に大きく出す合計（「2,370万」）。
    pub total: String,
    /// 合計の後ろに小さく出す文（「/ 目安 4,366万」）。
    pub of: String,
    /// 棒。目安（なければ見込み）を全体とする。
    pub bar: UsageBar,
    /// 残り・速さ・見込みなど（名前と値）。
    pub facts: Vec<(&'static str, String)>,
    /// トークンの内訳（名前と値）。
    pub breakdown: Vec<(&'static str, String)>,
    /// 見込みが目安を超える。
    pub warn: bool,
}

/// 利用枠の棒。長さは千分率。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageBar {
    /// 使った分。
    pub used: u32,
    /// 今の速さが続いたときに、終わりまでに増える分（使った分の後ろに続ける）。
    pub projected: u32,
    /// 読み上げと、かざしたときに出す文。
    pub label: String,
}

/// 終わったブロックの1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedRow {
    pub key: String,
    /// 「12/13 1:00〜6:00」。
    pub window: String,
    pub total: String,
    pub requests: String,
    /// 目安（最大）にしたブロック。
    pub largest: bool,
}

/// 欄の値を作る。`offset_secs` は利用者の時間帯の UTC からのずれ。
pub fn usage_panel(usage: &ClaudeUsage, now: Timestamp, offset_secs: i64) -> UsagePanel {
    let reference = usage.largest_finished_tokens.filter(|tokens| *tokens > 0);
    let current = usage
        .current
        .as_ref()
        .map(|block| current_block(block, reference, now, offset_secs));
    let idle = current.is_none().then(|| match usage.finished.first() {
        Some(last) => format!(
            "直近の5時間は使っていません。最後に使ったのは {} です。",
            date_time(last.last_used_at, offset_secs)
        ),
        None => "直近の3日は使っていません。".to_owned(),
    });
    let mut largest_marked = false;
    let finished = usage
        .finished
        .iter()
        .take(FINISHED_SHOWN)
        .map(|block| {
            let total = block.tokens.total();
            let largest = !largest_marked && Some(total) == reference;
            largest_marked |= largest;
            FinishedRow {
                key: block.started_at.unix_secs().to_string(),
                window: window(block, offset_secs),
                total: tokens(total),
                requests: format!("{}回", grouped(i64::from(block.requests))),
                largest,
            }
        })
        .collect();
    UsagePanel {
        current,
        idle,
        finished,
    }
}

fn current_block(
    block: &ClaudeUsageBlock,
    reference: Option<i64>,
    now: Timestamp,
    offset_secs: i64,
) -> CurrentBlock {
    let total = block.tokens.total();
    let projected = block.projected_tokens.unwrap_or(total).max(total);
    let scale = reference
        .unwrap_or(projected)
        .max(projected)
        .max(total)
        .max(1);
    let used = permille(total, scale);
    let ahead = permille(projected, scale).saturating_sub(used);

    let mut facts = vec![(
        "残り",
        format!(
            "{}（{} まで）",
            duration(block.secs_left(now)),
            hm(block.ends_at, offset_secs)
        ),
    )];
    if let Some(rate) = block.tokens_per_minute {
        facts.push(("速さ", format!("{}/分", tokens(rate))));
    }
    if block.projected_tokens.is_some() {
        let share = reference.map(|reference| projected.saturating_mul(100) / reference);
        let value = match share {
            Some(share) => format!("{}（目安の {share}%）", tokens(projected)),
            None => tokens(projected),
        };
        facts.push(("終わりの見込み", value));
    }
    facts.push(("応答", format!("{}回", grouped(i64::from(block.requests)))));
    if !block.models.is_empty() {
        facts.push(("モデル", block.models.join("・")));
    }
    let warn = reference
        .is_some_and(|reference| projected.saturating_mul(100) >= reference * WARN_PERCENT);

    let mut label = vec![format!("使った {}", tokens(total))];
    if block.projected_tokens.is_some() {
        label.push(format!("終わりの見込み {}", tokens(projected)));
    }
    match reference {
        Some(reference) => label.push(format!("目安 {}", tokens(reference))),
        None => label.push("目安はまだありません".to_owned()),
    }

    CurrentBlock {
        total: tokens(total),
        of: match reference {
            Some(reference) => format!("/ 目安 {}", tokens(reference)),
            None => "/ 目安なし".to_owned(),
        },
        bar: UsageBar {
            used,
            projected: ahead,
            label: label.join("・"),
        },
        facts,
        breakdown: vec![
            ("入力", tokens(block.tokens.input)),
            ("出力", tokens(block.tokens.output)),
            ("キャッシュ作成", tokens(block.tokens.cache_creation)),
            ("キャッシュ読み", tokens(block.tokens.cache_read)),
        ],
        warn,
    }
}

fn permille(part: i64, whole: i64) -> u32 {
    if whole <= 0 {
        return 0;
    }
    let value = part.max(0).saturating_mul(1000) / whole;
    u32::try_from(value.min(1000)).unwrap_or(1000)
}

/// トークン数を「8,520」「2,370万」「1.25億」にする。
pub fn tokens(count: i64) -> String {
    let count = count.max(0);
    if count < 10_000 {
        grouped(count)
    } else if count < 100_000_000 {
        format!("{}万", grouped((count + 5_000) / 10_000))
    } else {
        let hundredths = (count + 500_000) / 1_000_000;
        format!("{}.{:02}億", hundredths / 100, hundredths % 100)
    }
}

/// 3桁ごとにカンマを入れる。
fn grouped(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if value < 0 { format!("-{out}") } else { out }
}

/// 秒を「2時間31分」「12分」にする。
fn duration(secs: i64) -> String {
    let minutes = secs.max(0) / 60;
    match minutes {
        m if m < 60 => format!("{m}分"),
        m => format!("{}時間{}分", m / 60, m % 60),
    }
}

/// 「6:00」。
fn hm(at: Timestamp, offset_secs: i64) -> String {
    let secs = (at.unix_secs() + offset_secs).rem_euclid(86_400);
    format!("{}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// 「12/13 6:00」。
fn date_time(at: Timestamp, offset_secs: i64) -> String {
    format!("{} {}", month_day(at, offset_secs), hm(at, offset_secs))
}

/// 「12/13 1:00〜6:00」。
fn window(block: &ClaudeUsageBlock, offset_secs: i64) -> String {
    format!(
        "{} {}〜{}",
        month_day(block.started_at, offset_secs),
        hm(block.started_at, offset_secs),
        hm(block.ends_at, offset_secs)
    )
}

/// 「12/13」。
fn month_day(at: Timestamp, offset_secs: i64) -> String {
    // 1970-01-01 からの日数を暦の月日にする（Howard Hinnant の civil_from_days）。
    let days = (at.unix_secs() + offset_secs).div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{month}/{day}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::ClaudeTokens;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_rfc3339(text).unwrap()
    }

    fn block(start: &str, end: &str, last: &str, cache_read: i64) -> ClaudeUsageBlock {
        ClaudeUsageBlock {
            started_at: at(start),
            ends_at: at(end),
            first_used_at: at(start),
            last_used_at: at(last),
            tokens: ClaudeTokens {
                input: 1_000,
                output: 9_000,
                cache_creation: 0,
                cache_read,
            },
            requests: 1_284,
            models: vec!["claude-a".into()],
            tokens_per_minute: None,
            projected_tokens: None,
            cost_micro_usd: 0,
            projected_cost_micro_usd: None,
            unpriced_requests: 0,
            breakdown: None,
        }
    }

    const JST: i64 = 9 * 3600;

    #[test]
    fn formats_token_counts() {
        assert_eq!(tokens(8_520), "8,520");
        assert_eq!(tokens(23_704_000), "2,370万");
        assert_eq!(tokens(125_400_000), "1.25億");
        assert_eq!(tokens(-3), "0");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(duration(2 * 3600 + 31 * 60 + 5), "2時間31分");
        assert_eq!(duration(-1), "0分");
        assert_eq!(month_day(at("2026-12-31T15:30:00Z"), JST), "1/1");
        assert_eq!(month_day(at("2024-02-29T00:00:00Z"), 0), "2/29");
    }

    #[test]
    fn shows_current_block_against_the_largest_finished() {
        let mut current = block(
            "2026-12-13T01:00:00Z",
            "2026-12-13T06:00:00Z",
            "2026-12-13T03:00:00Z",
            19_990_000,
        );
        current.tokens_per_minute = Some(200_000);
        current.projected_tokens = Some(50_000_000);
        let finished = block(
            "2026-12-12T19:00:00Z",
            "2026-12-13T00:00:00Z",
            "2026-12-12T23:58:00Z",
            39_990_000,
        );
        let usage = ClaudeUsage {
            counted_since: at("2026-12-10T03:00:00Z"),
            current: Some(current),
            finished: vec![finished],
            largest_finished_tokens: Some(40_000_000),
            range: Default::default(),
        };
        let panel = usage_panel(&usage, at("2026-12-13T03:29:00Z"), JST);
        assert_eq!(panel.idle, None);
        let current = panel.current.unwrap();
        assert_eq!(current.total, "2,000万");
        assert_eq!(current.of, "/ 目安 4,000万");
        // 目安より見込みが大きいので、見込みを全体にする。
        assert_eq!(current.bar.used, 400);
        assert_eq!(current.bar.projected, 600);
        assert!(current.warn);
        assert_eq!(
            current.facts,
            vec![
                ("残り", "2時間31分（15:00 まで）".to_owned()),
                ("速さ", "20万/分".to_owned()),
                ("終わりの見込み", "5,000万（目安の 125%）".to_owned()),
                ("応答", "1,284回".to_owned()),
                ("モデル", "claude-a".to_owned()),
            ]
        );
        assert_eq!(
            current.breakdown[3],
            ("キャッシュ読み", "1,999万".to_owned())
        );
        assert_eq!(
            current.bar.label,
            "使った 2,000万・終わりの見込み 5,000万・目安 4,000万"
        );
        assert_eq!(panel.finished.len(), 1);
        assert_eq!(panel.finished[0].window, "12/13 4:00〜9:00");
        assert_eq!(panel.finished[0].total, "4,000万");
        assert!(panel.finished[0].largest);
    }

    #[test]
    fn without_reference_or_rate() {
        let current = block(
            "2026-12-13T01:00:00Z",
            "2026-12-13T06:00:00Z",
            "2026-12-13T01:10:00Z",
            0,
        );
        let usage = ClaudeUsage {
            counted_since: at("2026-12-10T03:00:00Z"),
            current: Some(current),
            finished: vec![],
            largest_finished_tokens: None,
            range: Default::default(),
        };
        let current = usage_panel(&usage, at("2026-12-13T05:59:00Z"), 0)
            .current
            .unwrap();
        assert_eq!(current.of, "/ 目安なし");
        assert_eq!((current.bar.used, current.bar.projected), (1000, 0));
        assert!(!current.warn);
        assert_eq!(current.facts[0], ("残り", "1分（6:00 まで）".to_owned()));
        assert_eq!(current.facts[1].0, "応答");
        assert!(current.bar.label.ends_with("目安はまだありません"));
    }

    #[test]
    fn idle_lines() {
        let finished = block(
            "2026-12-12T19:00:00Z",
            "2026-12-13T00:00:00Z",
            "2026-12-12T21:40:00Z",
            0,
        );
        let mut usage = ClaudeUsage {
            counted_since: at("2026-12-10T03:00:00Z"),
            current: None,
            finished: vec![finished],
            largest_finished_tokens: Some(10_000),
            range: Default::default(),
        };
        let panel = usage_panel(&usage, at("2026-12-13T05:00:00Z"), JST);
        assert_eq!(
            panel.idle.as_deref(),
            Some("直近の5時間は使っていません。最後に使ったのは 12/13 6:40 です。")
        );
        usage.finished.clear();
        let panel = usage_panel(&usage, at("2026-12-13T05:00:00Z"), JST);
        assert_eq!(panel.idle.as_deref(), Some("直近の3日は使っていません。"));
    }
}
