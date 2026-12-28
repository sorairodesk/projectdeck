//! 稼働状況の画面の「Claude の利用枠（5時間）」の値（`HostStatus::claude_usage`、#99）。
//! 出す文と棒の長さをここで作り、画面（`view::host_load`）は描くだけにする。ブラウザなしで試験できる。
//!
//! 金額（#526）は API の単価に直した目安で、サブスクリプションで払う額ではない。内訳は Track・
//! セッション・モデルごとに出す（[`usage_shares`]）。

use crate::sort::SmallSort;
use std::collections::HashMap;

use deck_api::{
    ClaudeAccountUsage, ClaudeUsage, ClaudeUsageBlock, ClaudeUsageBreakdown, ClaudeUsageShare,
    ClaudeUsageShareKind, ProjectId, Timestamp, TrackId,
};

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
    /// 金額の目安（「$18.42」）。
    pub cost: String,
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
                cost: cost_with_unpriced(block.cost_micro_usd, block.unpriced_requests),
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

/// アカウントごとの行（#646）。終わったブロックの表と同じ形で、1列目にアカウントといまのブロック、
/// 4列目に終わりの見込みを入れる。枠はアカウントごとに別なので、合計の行は作らない。
pub fn account_rows(accounts: &[ClaudeAccountUsage], offset_secs: i64) -> Vec<FinishedRow> {
    accounts
        .iter()
        .map(|account| {
            let name = account.account.as_deref().unwrap_or("既定のログイン");
            let (window, total, cost, ahead) = match &account.current {
                _ if account.no_records => (
                    "この PC では使っていない".to_owned(),
                    "—".to_owned(),
                    "—".to_owned(),
                    "—".to_owned(),
                ),
                Some(block) => (
                    window(block, offset_secs),
                    tokens(block.tokens.total()),
                    cost_with_unpriced(block.cost_micro_usd, block.unpriced_requests),
                    match (block.projected_tokens, block.projected_cost_micro_usd) {
                        (Some(t), Some(c)) => format!("{}（{}）", tokens(t), usd(c)),
                        (Some(t), None) => tokens(t),
                        _ => "—".to_owned(),
                    },
                ),
                None => (
                    match account.last_used_at {
                        Some(last) => format!("最後は {}", date_time(last, offset_secs)),
                        None => "直近の3日は使っていない".to_owned(),
                    },
                    "—".to_owned(),
                    "—".to_owned(),
                    "—".to_owned(),
                ),
            };
            FinishedRow {
                key: name.to_owned(),
                window: format!("{name}・{window}"),
                total,
                cost,
                requests: ahead,
                largest: false,
            }
        })
        .collect()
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
    let projected_cost = block
        .projected_cost_micro_usd
        .map(|projected| format!("（終わりの見込み {}）", usd(projected)))
        .unwrap_or_default();
    facts.push((
        "金額の目安",
        format!("{}{projected_cost}", usd(block.cost_micro_usd)),
    ));
    if block.unpriced_requests > 0 {
        facts.push((
            "単価の分からない応答",
            format!("{}回", grouped(i64::from(block.unpriced_requests))),
        ));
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

/// 内訳の範囲。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareScope {
    /// いまの5時間のブロック。
    Current,
    /// 数えた範囲（直近3日）。
    Range,
}

/// 内訳の欄に出すもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageShares {
    /// 合計の1行（「$18.42・2,370万トークン・1,284回」）。
    pub total: String,
    pub by_track: Vec<ShareRow>,
    pub by_session: Vec<ShareRow>,
    pub by_model: Vec<ShareRow>,
}

/// 内訳の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRow {
    pub key: String,
    pub label: String,
    /// 名前の後ろに小さく出す文（企画の名前など）。
    pub sub: Option<String>,
    pub cost: String,
    pub tokens: String,
    pub requests: String,
    /// 合計に占める割合（千分率）。金額がなければトークン数で比べる。
    pub share: u32,
    /// Deck の外・ほか・Track なしなど、まとめた行。
    pub muted: bool,
}

/// 内訳を作る。`scope` の内訳がなければ（いまのブロックがない）`None`。
pub fn usage_shares(
    usage: &ClaudeUsage,
    scope: ShareScope,
    tracks: &HashMap<TrackId, String>,
    projects: &HashMap<ProjectId, String>,
) -> Option<UsageShares> {
    let breakdown = match scope {
        ShareScope::Current => usage.current.as_ref()?.breakdown.as_ref()?,
        ShareScope::Range => &usage.range,
    };
    if breakdown.requests == 0 {
        return None;
    }
    let by_cost = breakdown.cost_micro_usd > 0;
    let row =
        |key: String, label: String, sub: Option<String>, part: &Part, muted: bool| ShareRow {
            key,
            label,
            sub,
            cost: cost_with_unpriced(part.cost, part.unpriced),
            tokens: tokens(part.tokens),
            requests: format!("{}回", grouped(i64::from(part.requests))),
            share: if by_cost {
                permille(part.cost, breakdown.cost_micro_usd)
            } else {
                permille(part.tokens, breakdown.tokens.total())
            },
            muted,
        };

    let by_model = breakdown
        .by_model
        .iter()
        .map(|share| {
            row(
                format!("model-{}", share.label),
                share.label.clone(),
                None,
                &Part::of(share),
                false,
            )
        })
        .collect();

    let by_session = breakdown
        .by_session
        .iter()
        .enumerate()
        .map(|(index, share)| {
            let key = share
                .session
                .as_ref()
                .map_or_else(|| format!("other-{index}"), |id| id.0.clone());
            let sub = match (&share.track, &share.project) {
                (Some(track), _) => Some(track_name(track, tracks)),
                (None, Some(project)) => Some(
                    projects
                        .get(project)
                        .cloned()
                        .unwrap_or_else(|| project.0.clone()),
                ),
                (None, None) => None,
            };
            let muted = share.kind != ClaudeUsageShareKind::Session;
            row(key, share.label.clone(), sub, &Part::of(share), muted)
        })
        .collect();

    Some(UsageShares {
        total: format!(
            "{}・{}トークン・{}回",
            cost_with_unpriced(breakdown.cost_micro_usd, breakdown.unpriced_requests),
            tokens(breakdown.tokens.total()),
            grouped(i64::from(breakdown.requests))
        ),
        by_track: track_rows(breakdown, tracks, projects)
            .into_iter()
            .map(|(key, label, sub, part, muted)| row(key, label, sub, &part, muted))
            .collect(),
        by_session,
        by_model,
    })
}

/// 行の合計。
#[derive(Default)]
struct Part {
    cost: i64,
    tokens: i64,
    requests: u32,
    unpriced: u32,
}

impl Part {
    fn of(share: &ClaudeUsageShare) -> Self {
        Self {
            cost: share.cost_micro_usd,
            tokens: share.tokens.total(),
            requests: share.requests,
            unpriced: share.unpriced_requests,
        }
    }

    fn add(&mut self, share: &ClaudeUsageShare) {
        self.cost = self.cost.saturating_add(share.cost_micro_usd);
        self.tokens = self.tokens.saturating_add(share.tokens.total());
        self.requests = self.requests.saturating_add(share.requests);
        self.unpriced = self.unpriced.saturating_add(share.unpriced_requests);
    }
}

/// セッションの行を Track ごとにまとめる。Track の行は金額の多い順、その後ろに「Track なし」
/// 「ほかのセッション」「Deck の外」を置く。
fn track_rows(
    breakdown: &ClaudeUsageBreakdown,
    tracks: &HashMap<TrackId, String>,
    projects: &HashMap<ProjectId, String>,
) -> Vec<(String, String, Option<String>, Part, bool)> {
    let mut by_track: HashMap<&TrackId, (Part, Option<&ProjectId>)> = HashMap::new();
    let mut no_track = Part::default();
    let mut rest = Part::default();
    let mut outside = Part::default();
    for share in &breakdown.by_session {
        match (share.kind, &share.track) {
            (ClaudeUsageShareKind::Session, Some(track)) => {
                let entry = by_track.entry(track).or_default();
                entry.0.add(share);
                entry.1 = entry.1.or(share.project.as_ref());
            }
            (ClaudeUsageShareKind::Session, None) => no_track.add(share),
            (ClaudeUsageShareKind::Outside, _) => outside.add(share),
            _ => rest.add(share),
        }
    }
    let mut rows: Vec<(String, String, Option<String>, Part, bool)> = by_track
        .into_iter()
        .map(|(track, (part, project))| {
            let sub = project.map(|project| {
                projects
                    .get(project)
                    .cloned()
                    .unwrap_or_else(|| project.0.clone())
            });
            (track.0.clone(), track_name(track, tracks), sub, part, false)
        })
        .collect();
    rows.small_sort_by(|a, b| {
        b.3.cost
            .cmp(&a.3.cost)
            .then_with(|| b.3.tokens.cmp(&a.3.tokens))
            .then_with(|| a.1.cmp(&b.1))
    });
    for (key, label, part) in [
        ("no-track", "Track なし", no_track),
        ("rest", "ほかのセッション", rest),
        ("outside", "Deck の外", outside),
    ] {
        if part.requests > 0 {
            rows.push((key.to_owned(), label.to_owned(), None, part, true));
        }
    }
    rows
}

fn track_name(track: &TrackId, tracks: &HashMap<TrackId, String>) -> String {
    tracks
        .get(track)
        .cloned()
        .unwrap_or_else(|| "（消えた Track）".to_owned())
}

/// 100万分の1ドルを「$18.42」にする。$1,000 からはドルまで（「$1,235」）。1セント未満で 0 でなければ「$0.01 未満」。
pub fn usd(micro: i64) -> String {
    let micro = micro.max(0);
    if micro == 0 {
        return "$0".to_owned();
    }
    let cents = (micro + 5_000) / 10_000;
    if cents == 0 {
        return "$0.01 未満".to_owned();
    }
    if cents >= 100_000 {
        return format!("${}", grouped((cents + 50) / 100));
    }
    format!("${}.{:02}", grouped(cents / 100), cents % 100)
}

/// 金額と、単価の分からない応答の数（「$18.42（単価不明 3回）」）。
fn cost_with_unpriced(micro: i64, unpriced: u32) -> String {
    if unpriced == 0 {
        usd(micro)
    } else {
        format!(
            "{}（単価不明 {}回）",
            usd(micro),
            grouped(i64::from(unpriced))
        )
    }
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
pub fn month_day(at: Timestamp, offset_secs: i64) -> String {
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
    fn lists_each_account_on_its_own_row() {
        let mut now = block(
            "2026-12-14T05:00:00Z",
            "2026-12-14T10:00:00Z",
            "2026-12-14T06:10:00Z",
            1_190_000,
        );
        now.projected_tokens = Some(9_000_000);
        now.projected_cost_micro_usd = Some(9_870_000);
        now.cost_micro_usd = 1_230_000;
        now.unpriced_requests = 2;
        let accounts = vec![
            ClaudeAccountUsage {
                account: None,
                no_records: false,
                current: Some(now),
                largest_finished_tokens: Some(30_000_000),
                last_used_at: Some(at("2026-12-14T06:10:00Z")),
            },
            ClaudeAccountUsage {
                account: Some("lab".into()),
                no_records: false,
                current: None,
                largest_finished_tokens: Some(12_400_000),
                last_used_at: Some(at("2026-12-14T00:05:00Z")),
            },
            ClaudeAccountUsage {
                account: Some("work".into()),
                no_records: true,
                current: None,
                largest_finished_tokens: None,
                last_used_at: None,
            },
        ];
        let rows = account_rows(&accounts, JST);
        let cells: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.key.as_str(),
                    r.window.as_str(),
                    r.total.as_str(),
                    r.cost.as_str(),
                    r.requests.as_str(),
                )
            })
            .collect();
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[0].0, "既定のログイン");
        assert!(cells[0].1.starts_with("既定のログイン・"), "{}", cells[0].1);
        assert_eq!(cells[0].2, "120万");
        assert_eq!(cells[0].3, "$1.23（単価不明 2回）");
        assert_eq!(cells[0].4, "900万（$9.87）");
        assert_eq!(cells[1], ("lab", "lab・最後は 12/14 9:05", "—", "—", "—"));
        assert_eq!(
            cells[2],
            ("work", "work・この PC では使っていない", "—", "—", "—")
        );
        assert!(rows.iter().all(|r| !r.largest));
    }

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
        current.cost_micro_usd = 18_424_000;
        current.projected_cost_micro_usd = Some(46_250_000);
        current.unpriced_requests = 3;
        let mut finished = block(
            "2026-12-12T19:00:00Z",
            "2026-12-13T00:00:00Z",
            "2026-12-12T23:58:00Z",
            39_990_000,
        );
        finished.cost_micro_usd = 29_870_000;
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
                ("金額の目安", "$18.42（終わりの見込み $46.25）".to_owned()),
                ("単価の分からない応答", "3回".to_owned()),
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
        assert_eq!(panel.finished[0].cost, "$29.87");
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
        assert_eq!(current.facts[1], ("金額の目安", "$0".to_owned()));
        assert_eq!(current.facts[2].0, "応答");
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

    #[test]
    fn formats_dollars() {
        assert_eq!(usd(0), "$0");
        assert_eq!(usd(-5), "$0");
        assert_eq!(usd(4_000), "$0.01 未満");
        assert_eq!(usd(5_000), "$0.01");
        assert_eq!(usd(18_424_000), "$18.42");
        assert_eq!(usd(999_994_000), "$999.99");
        // $1,000 からはドルまで。
        assert_eq!(usd(1_234_567_000), "$1,235");
        assert_eq!(cost_with_unpriced(1_000_000, 2), "$1.00（単価不明 2回）");
    }

    fn share(
        kind: ClaudeUsageShareKind,
        label: &str,
        session: Option<&str>,
        track: Option<&str>,
        cost: i64,
    ) -> ClaudeUsageShare {
        ClaudeUsageShare {
            kind,
            label: label.into(),
            session: session.map(|id| deck_api::SessionId(id.into())),
            project: Some(ProjectId("p".into())),
            track: track.map(|id| TrackId(id.into())),
            tokens: ClaudeTokens {
                output: cost / 10,
                ..ClaudeTokens::default()
            },
            cost_micro_usd: cost,
            requests: 2,
            unpriced_requests: 0,
        }
    }

    #[test]
    fn breaks_down_by_track_session_and_model() {
        use ClaudeUsageShareKind::*;
        let breakdown = ClaudeUsageBreakdown {
            tokens: ClaudeTokens {
                output: 10_000_000,
                ..ClaudeTokens::default()
            },
            cost_micro_usd: 100_000_000,
            requests: 10,
            unpriced_requests: 1,
            by_model: vec![share(Model, "claude-opus-5-5", None, None, 100_000_000)],
            by_session: vec![
                share(Session, "作業 a", Some("a"), Some("t1"), 40_000_000),
                share(Session, "作業 b", Some("b"), Some("t2"), 25_000_000),
                share(Session, "作業 c", Some("c"), Some("t1"), 15_000_000),
                share(Session, "会話", Some("d"), None, 5_000_000),
                share(Rest, "ほかの 2 セッション", None, None, 5_000_000),
                share(Outside, "Deck の外", None, None, 10_000_000),
            ],
        };
        let mut block = block(
            "2026-12-13T01:00:00Z",
            "2026-12-13T06:00:00Z",
            "2026-12-13T03:00:00Z",
            0,
        );
        block.breakdown = Some(breakdown.clone());
        let usage = ClaudeUsage {
            counted_since: at("2026-12-10T03:00:00Z"),
            current: Some(block),
            finished: vec![],
            largest_finished_tokens: None,
            range: ClaudeUsageBreakdown::default(),
        };
        let tracks = HashMap::from([(TrackId("t1".into()), "看板の同期".to_owned())]);
        let projects = HashMap::from([(ProjectId("p".into()), "ProjectDeck".to_owned())]);
        // 直近3日に使っていなければ出さない。
        assert_eq!(
            usage_shares(&usage, ShareScope::Range, &tracks, &projects),
            None
        );
        let shares = usage_shares(&usage, ShareScope::Current, &tracks, &projects).unwrap();
        assert_eq!(
            shares.total,
            "$100.00（単価不明 1回）・1,000万トークン・10回"
        );
        let tracks: Vec<_> = shares
            .by_track
            .iter()
            .map(|row| (row.label.as_str(), row.cost.as_str(), row.share, row.muted))
            .collect();
        assert_eq!(
            tracks,
            vec![
                ("看板の同期", "$55.00", 550, false),
                ("（消えた Track）", "$25.00", 250, false),
                ("Track なし", "$5.00", 50, true),
                ("ほかのセッション", "$5.00", 50, true),
                ("Deck の外", "$10.00", 100, true),
            ]
        );
        assert_eq!(shares.by_track[0].sub.as_deref(), Some("ProjectDeck"));
        assert_eq!(shares.by_track[0].requests, "4回");
        assert_eq!(shares.by_session.len(), 6);
        assert_eq!(shares.by_session[0].key, "a");
        assert_eq!(shares.by_session[0].sub.as_deref(), Some("看板の同期"));
        assert_eq!(shares.by_session[3].sub.as_deref(), Some("ProjectDeck"));
        assert!(shares.by_session[5].muted);
        assert_eq!(shares.by_model[0].label, "claude-opus-5-5");
        assert_eq!(shares.by_model[0].share, 1000);
        assert_eq!(shares.by_model[0].tokens, "1,000万");
    }
}
