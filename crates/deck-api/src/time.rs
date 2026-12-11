use std::borrow::Cow;
use std::fmt;

use chrono::{DateTime, SecondsFormat, Utc};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 時刻。UNIX 時刻の秒で持ち、JSON では RFC 3339 の UTC（`2026-12-01T09:30:00Z`）にする。
///
/// 秒より細かい部分は持たない。並び順は版番号 [`crate::Rev`] と会話の `seq` で決めるので、
/// 時刻の精度に頼らない。秒までにしておくと、Swift の `JSONDecoder.dateDecodingStrategy = .iso8601`
/// でそのまま読める（`.iso8601` は小数の秒を受けない）。
///
/// 読むときは小数の秒や時差つきの RFC 3339 も受け、UTC の秒に切り捨てる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    unix_secs: i64,
}

impl Timestamp {
    /// UNIX 時刻の秒から作る。RFC 3339 で表せない範囲（およそ ±26万年の外）は `None`。
    pub fn from_unix_secs(unix_secs: i64) -> Option<Self> {
        DateTime::from_timestamp(unix_secs, 0).map(|_| Self { unix_secs })
    }

    pub fn unix_secs(self) -> i64 {
        self.unix_secs
    }

    /// RFC 3339 の文字列を読む。
    pub fn parse_rfc3339(text: &str) -> Result<Self, chrono::ParseError> {
        let parsed = DateTime::parse_from_rfc3339(text)?;
        Ok(Self {
            unix_secs: parsed.timestamp(),
        })
    }

    /// `self` から `later` までの秒数。`later` のほうが前なら負になる。
    pub fn secs_until(self, later: Timestamp) -> i64 {
        later.unix_secs - self.unix_secs
    }

    fn to_datetime(self) -> DateTime<Utc> {
        // from_unix_secs と parse_rfc3339 でしか作らないので、範囲内であることが保証されている。
        DateTime::from_timestamp(self.unix_secs, 0).expect("Timestamp は RFC 3339 の範囲内で作る")
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            &self
                .to_datetime()
                .to_rfc3339_opts(SecondsFormat::Secs, true),
        )
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        Timestamp::parse_rfc3339(&text).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Timestamp {
    fn schema_name() -> Cow<'static, str> {
        "Timestamp".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "format": "date-time",
            "pattern": "^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$",
            "description": "RFC 3339 の UTC の時刻（秒まで）。例: 2026-12-01T09:30:00Z"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_seconds() {
        let at = Timestamp::from_unix_secs(1_796_117_400).unwrap();
        assert_eq!(at.to_string(), "2026-12-01T09:30:00Z");
    }

    #[test]
    fn parse_accepts_offset_and_fraction_and_truncates() {
        let at = Timestamp::parse_rfc3339("2026-12-01T18:30:00.900+09:00").unwrap();
        assert_eq!(at.to_string(), "2026-12-01T09:30:00Z");
    }

    #[test]
    fn rejects_non_rfc3339() {
        assert!(Timestamp::parse_rfc3339("2026/12/01 09:30").is_err());
    }
}
