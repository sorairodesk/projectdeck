//! Claude のモデルごとの単価（#526）。使った量を金額の目安にするのに使う。
//!
//! 組み込みの表は Anthropic の公開価格（<https://platform.claude.com/docs/en/about-claude/pricing>、
//! 2026-12-22 に読んだもの）。設定の隣の `claude-prices.json` で、モデルごとに上書き・追加できる。
//!
//! - 単価は「1トークンあたりの 10億分の1ドル」で持つ。100万トークンあたり $0.01 も整数で表せる。
//! - キャッシュの書き込みは5分と1時間で単価が違う。記録が分けていなければ5分として数える（ccusage と同じ）。
//! - 高速モード（`usage.speed` が `"fast"`）は入力と出力の単価が上がり、キャッシュの単価も同じ割合で
//!   上がる（キャッシュの倍率は高速モードの単価の上に重なる）。
//! - Haiku 5.5 は、入力（キャッシュを含む）が10万トークンを超える応答は高い単価になる。
//! - モデルの名前は、`claude-` から後ろを、表の名前の前方一致で探す。名前の後ろに続いてよいのは、
//!   日付（`-20251001`）か `@`・`[`・`:` から始まるものだけ（`claude-opus-4` が未知の `claude-opus-4-9` に
//!   当たらないように）。

use std::collections::BTreeMap;

/// 1トークンあたりの単価（10億分の1ドル）。100万トークンあたりのドルの 1000 倍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rates {
    pub input: i64,
    pub cache_write_5m: i64,
    pub cache_write_1h: i64,
    pub cache_read: i64,
    pub output: i64,
}

/// モデル1つの単価。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelPrice {
    pub standard: Rates,
    /// 高速モードの入力と出力。なければ高速モードでも通常の単価。
    pub fast: Option<(i64, i64)>,
    /// 入力（キャッシュを含む）がこのトークン数を超えたら使う単価（Haiku 5.5）。
    pub long: Option<(i64, Rates)>,
}

/// 応答1つの使用（単価を当てる分）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Billable {
    pub input: i64,
    pub output: i64,
    /// キャッシュの書き込みのうち、1時間の分。残りは5分の分。
    pub cache_write_1h: i64,
    pub cache_write: i64,
    pub cache_read: i64,
    pub fast: bool,
}

/// 100万トークンあたりのドルから、1トークンあたりの 10億分の1ドルにする。
pub fn per_mtok(usd: f64) -> i64 {
    (usd * 1000.0).round() as i64
}

const fn rates(input: i64, write_5m: i64, write_1h: i64, read: i64, output: i64) -> Rates {
    Rates {
        input,
        cache_write_5m: write_5m,
        cache_write_1h: write_1h,
        cache_read: read,
        output,
    }
}

const fn plain(rates: Rates) -> ModelPrice {
    ModelPrice {
        standard: rates,
        fast: None,
        long: None,
    }
}

/// 組み込みの表（モデルの名前の先頭、単価）。値は 100万トークンあたりのドルの 1000 倍。
pub fn builtin() -> Vec<(&'static str, ModelPrice)> {
    let fable_5_2 = rates(8_000, 10_000, 16_000, 200, 40_000);
    let fable_5_1 = rates(10_000, 12_500, 20_000, 250, 50_000);
    let fable_5 = rates(10_000, 12_500, 20_000, 1_000, 50_000);
    let opus_5_5 = rates(4_000, 5_000, 8_000, 200, 20_000);
    let opus_5 = rates(5_000, 6_250, 10_000, 500, 25_000);
    let opus_4 = rates(15_000, 18_750, 30_000, 1_500, 75_000);
    let sonnet_5_5 = rates(2_000, 2_500, 4_000, 100, 10_000);
    let sonnet_4 = rates(3_000, 3_750, 6_000, 300, 15_000);
    let fast = |price: ModelPrice, input: i64, output: i64| ModelPrice {
        fast: Some((input, output)),
        ..price
    };
    vec![
        ("claude-fable-5-2", fast(plain(fable_5_2), 16_000, 80_000)),
        ("claude-mythos-5-2", fast(plain(fable_5_2), 16_000, 80_000)),
        ("claude-fable-5-1", plain(fable_5_1)),
        ("claude-mythos-5-1", plain(fable_5_1)),
        ("claude-fable-5", plain(fable_5)),
        ("claude-mythos-5", plain(fable_5)),
        ("claude-opus-5-6", fast(plain(opus_5_5), 8_000, 40_000)),
        ("claude-opus-5-5", fast(plain(opus_5_5), 8_000, 40_000)),
        ("claude-opus-5", fast(plain(opus_5), 10_000, 50_000)),
        ("claude-opus-4-8", plain(opus_5)),
        ("claude-opus-4-7", plain(opus_5)),
        ("claude-opus-4-6", plain(opus_5)),
        ("claude-opus-4-5", plain(opus_5)),
        ("claude-opus-4-1", plain(opus_4)),
        ("claude-opus-4", plain(opus_4)),
        ("claude-sonnet-5-6", plain(sonnet_5_5)),
        ("claude-sonnet-5-5", plain(sonnet_5_5)),
        (
            "claude-sonnet-5",
            plain(rates(2_000, 2_500, 4_000, 200, 10_000)),
        ),
        ("claude-sonnet-4-6", plain(sonnet_4)),
        ("claude-sonnet-4-5", plain(sonnet_4)),
        ("claude-sonnet-4", plain(sonnet_4)),
        (
            "claude-haiku-5-5",
            ModelPrice {
                standard: rates(100, 125, 200, 10, 500),
                fast: None,
                long: Some((100_000, rates(500, 625, 1_000, 50, 2_500))),
            },
        ),
        (
            "claude-haiku-4-5",
            plain(rates(1_000, 1_250, 2_000, 100, 5_000)),
        ),
    ]
}

/// 上書き・追加するモデルの単価（設定の隣の `claude-prices.json`）。値は1トークンあたりの 10億分の1ドル
/// （[`per_mtok`] で 100万トークンあたりのドルから直す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudePrice {
    pub input: i64,
    pub output: i64,
    /// 省くと入力の 1.25 倍。
    pub cache_write_5m: Option<i64>,
    /// 省くと入力の 2 倍。
    pub cache_write_1h: Option<i64>,
    /// 省くと入力の 0.1 倍。
    pub cache_read: Option<i64>,
    /// 高速モードの入力と出力。省くと高速モードでも通常の単価。
    pub fast: Option<(i64, i64)>,
}

impl From<ClaudePrice> for ModelPrice {
    fn from(price: ClaudePrice) -> Self {
        let input = price.input;
        ModelPrice {
            standard: Rates {
                input,
                cache_write_5m: price.cache_write_5m.unwrap_or(input.saturating_mul(5) / 4),
                cache_write_1h: price.cache_write_1h.unwrap_or(input.saturating_mul(2)),
                cache_read: price.cache_read.unwrap_or(input / 10),
                output: price.output,
            },
            fast: price.fast,
            long: None,
        }
    }
}

/// 単価表。組み込みの表に、設定の上書きを重ねたもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceTable {
    /// 名前の先頭と単価。長い名前から探す。
    entries: BTreeMap<String, ModelPrice>,
}

impl Default for PriceTable {
    fn default() -> Self {
        Self::with_overrides(Vec::new())
    }
}

impl PriceTable {
    /// 組み込みの表に、`overrides`（名前の先頭、単価）を重ねる。同じ名前は上書きする。
    pub fn with_overrides(overrides: Vec<(String, ModelPrice)>) -> Self {
        let mut entries: BTreeMap<String, ModelPrice> = builtin()
            .into_iter()
            .map(|(name, price)| (name.to_owned(), price))
            .collect();
        entries.extend(overrides);
        Self { entries }
    }

    /// モデルの単価を探す。分からなければ `None`。
    pub fn find(&self, model: &str) -> Option<&ModelPrice> {
        let name = model.find("claude-").map_or(model, |at| &model[at..]);
        self.entries
            .iter()
            .filter(|(prefix, _)| fits(name, prefix))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, price)| price)
    }

    /// 応答1つの金額（10億分の1ドル）。単価が分からなければ `None`。
    pub fn cost_nano_usd(&self, model: &str, usage: &Billable) -> Option<i64> {
        self.find(model).map(|price| price.cost(usage))
    }
}

/// `name` が `prefix` の名前か（後ろに日付などが続いてもよい）。
fn fits(name: &str, prefix: &str) -> bool {
    let Some(rest) = name.strip_prefix(prefix) else {
        return false;
    };
    if rest.is_empty() || rest.starts_with(['@', '[', ':']) {
        return true;
    }
    rest.strip_prefix('-').is_some_and(|date| {
        let digits = date.split(['@', '[', ':', '-']).next().unwrap_or_default();
        digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

impl ModelPrice {
    /// 応答1つの金額（10億分の1ドル）。
    pub fn cost(&self, usage: &Billable) -> i64 {
        let prompt = usage
            .input
            .saturating_add(usage.cache_write)
            .saturating_add(usage.cache_read);
        let mut rates = match self.long {
            Some((threshold, long)) if prompt > threshold => long,
            _ => self.standard,
        };
        if usage.fast
            && let Some((input, output)) = self.fast
        {
            // キャッシュの倍率は高速モードの単価の上に重なるので、入力と同じ割合で上げる。
            let scale = |value: i64| {
                if rates.input == 0 {
                    value
                } else {
                    value.saturating_mul(input) / rates.input
                }
            };
            rates = Rates {
                input,
                cache_write_5m: scale(rates.cache_write_5m),
                cache_write_1h: scale(rates.cache_write_1h),
                cache_read: scale(rates.cache_read),
                output,
            };
        }
        let write_1h = usage.cache_write_1h.clamp(0, usage.cache_write.max(0));
        let write_5m = usage.cache_write.max(0) - write_1h;
        [
            (usage.input, rates.input),
            (write_5m, rates.cache_write_5m),
            (write_1h, rates.cache_write_1h),
            (usage.cache_read, rates.cache_read),
            (usage.output, rates.output),
        ]
        .iter()
        .map(|(tokens, rate)| tokens.max(&0).saturating_mul(*rate))
        .fold(0_i64, i64::saturating_add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_models_by_name_with_dates_and_suffixes() {
        let table = PriceTable::default();
        let opus = table.find("claude-opus-5-5").unwrap();
        assert_eq!(opus.standard.input, 4_000);
        assert_eq!(table.find("claude-opus-5-5[1m]").unwrap(), opus);
        assert_eq!(table.find("us.anthropic.claude-opus-5-5").unwrap(), opus);
        assert_eq!(
            table
                .find("claude-haiku-4-5-20251001")
                .unwrap()
                .standard
                .input,
            1_000
        );
        assert_eq!(
            table.find("claude-opus-4-20250514").unwrap().standard.input,
            15_000
        );
        assert_eq!(table.find("claude-opus-5").unwrap().standard.input, 5_000);
        // 知らない版は、短い名前に当てない。
        assert!(table.find("claude-opus-4-9").is_none());
        assert!(table.find("gpt-5").is_none());
        assert!(table.find("<synthetic>").is_none());
    }

    #[test]
    fn prices_cache_writes_fast_mode_and_long_prompts() {
        let table = PriceTable::default();
        // Opus 5.5：入力 100万（$4）、5分の書き込み 50万（$2.5）、1時間の書き込み 50万（$4）、
        // 読み 100万（$0.2）、出力 10万（$2）。
        let usage = Billable {
            input: 1_000_000,
            output: 100_000,
            cache_write_1h: 500_000,
            cache_write: 1_000_000,
            cache_read: 1_000_000,
            fast: false,
        };
        assert_eq!(
            table.cost_nano_usd("claude-opus-5-5", &usage),
            Some(12_700_000_000)
        );
        // 高速モードは入力と出力が2倍、キャッシュも同じ割合で2倍。
        let fast = Billable {
            fast: true,
            ..usage
        };
        assert_eq!(
            table.cost_nano_usd("claude-opus-5-5", &fast),
            Some(25_400_000_000)
        );
        // 高速モードのないモデルは、通常の単価のまま。
        assert_eq!(
            table.cost_nano_usd("claude-sonnet-4-6", &fast),
            table.cost_nano_usd("claude-sonnet-4-6", &usage)
        );
        // Haiku 5.5 は、入力が10万トークンを超えると高い単価。
        let small = Billable {
            input: 100_000,
            output: 1_000_000,
            ..Billable::default()
        };
        assert_eq!(
            table.cost_nano_usd("claude-haiku-5-5", &small),
            Some(10_000_000 + 500_000_000)
        );
        let large = Billable {
            input: 100_001,
            ..small
        };
        assert_eq!(
            table.cost_nano_usd("claude-haiku-5-5", &large),
            Some(50_000_500 + 2_500_000_000)
        );
        assert_eq!(table.cost_nano_usd("claude-unknown-1", &usage), None);
    }

    /// `opus` と `sonnet` の別名がいま指す版（<https://code.claude.com/docs/en/model-config>）の単価。
    /// 前の版の `claude-opus-5` などには当てない（単価が違う）。
    #[test]
    fn prices_the_versions_the_aliases_point_to() {
        let table = PriceTable::default();
        // 入力 100万・5分の書き込み 100万・1時間の書き込み 100万・読み 100万・出力 100万。
        let usage = Billable {
            input: 1_000_000,
            output: 1_000_000,
            cache_write_1h: 1_000_000,
            cache_write: 2_000_000,
            cache_read: 1_000_000,
            fast: false,
        };
        // Opus 5.6：$4 + $5 + $8 + $0.2 + $20。
        assert_eq!(
            table.cost_nano_usd("claude-opus-5-6", &usage),
            Some(37_200_000_000)
        );
        assert_eq!(
            table.find("claude-opus-5-6[1m]"),
            table.find("claude-opus-5-6")
        );
        assert_eq!(
            table.find("claude-opus-5-6").unwrap().fast,
            Some((8_000, 40_000))
        );
        // Sonnet 5.6：$2 + $2.5 + $4 + $0.1 + $10。
        assert_eq!(
            table.cost_nano_usd("claude-sonnet-5-6", &usage),
            Some(18_600_000_000)
        );
    }

    #[test]
    fn config_prices_fill_cache_rates_from_input() {
        let price = ModelPrice::from(ClaudePrice {
            input: per_mtok(5.0),
            output: per_mtok(25.0),
            cache_write_5m: None,
            cache_write_1h: None,
            cache_read: None,
            fast: None,
        });
        let opus = *PriceTable::default().find("claude-opus-5").unwrap();
        assert_eq!(price.standard, opus.standard);
        let price = ModelPrice::from(ClaudePrice {
            cache_read: Some(1),
            fast: Some((2, 3)),
            ..ClaudePrice {
                input: 10,
                output: 20,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_read: None,
                fast: None,
            }
        });
        assert_eq!(price.standard.cache_read, 1);
        assert_eq!(price.fast, Some((2, 3)));
    }

    #[test]
    fn overrides_replace_and_add_models() {
        let custom = plain(rates(1, 1, 1, 1, 1));
        let table = PriceTable::with_overrides(vec![
            ("claude-opus-5-5".into(), custom),
            ("claude-private-1".into(), custom),
        ]);
        assert_eq!(table.find("claude-opus-5-5"), Some(&custom));
        assert_eq!(table.find("claude-private-1-20261201"), Some(&custom));
        assert_eq!(per_mtok(0.125), 125);
        assert_eq!(per_mtok(4.0), 4_000);
    }
}
