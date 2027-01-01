//! 隣接タグ（`#[serde(tag = "kind", content = "data")]`）の enum の読み取り（#745）。
//!
//! serde の derive は、`data` が `kind` より先に来たときのために、中身をいったん `Content` に
//! 溜めて読み直す道を、すべての variant の型について作る。Web の WASM ではこれが大きい
//! （`docs/wasm-size.md`）。ここでは `kind` が先なら `data` をその種類の型で直接読み、`data` が
//! 先のときだけ `data` を JSON の文字列（`RawValue`）で受けて、種類が分かってから読む。
//!
//! 受け付ける形は derive と同じ：
//! - `{"kind": …, "data": …}` を、キーの順を問わずに読む。ほかのキーは読み飛ばす。
//! - `[kind, data]` の並びも読む（中身のない variant でも2つ要る）。
//! - 中身のない variant は `data` がなくてよい（あれば `null`）。中身のある variant は `data` が要る。
//! - `kind` は名前（文字列）か、並びの番号。知らない名前は `unknown variant` の誤りにする。
//!
//! `data` が先の形を読めるのは、serde_json の読み取り（文字列・バイト列・`Value`）だけ。
//! deck-api の型は JSON でしか読み書きしないので、これで足りる。
//!
//! 書き出しは derive のまま（`kind` を先に書く）。

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

/// 隣接タグの enum。[`adjacent_deserialize!`] が実装する。
pub(crate) trait Adjacent: Sized {
    /// 型の名前（誤りの文に使う）。
    const NAME: &'static str;
    /// 中身のキー（ふつうは `data`）。
    const CONTENT: &'static str;
    /// `kind` の名前。variant の並びの順。
    const KINDS: &'static [&'static str];

    /// `index` 番目の variant を、`data` から読む。
    fn read<'de, D: Deserializer<'de>>(index: usize, data: D) -> Result<Self, D::Error>;

    /// `data` がないときの値。中身のない variant だけ `Some`。
    fn without_data(index: usize) -> Option<Self>;
}

/// `T` を読む。手書きの `Deserialize` から呼ぶ。
pub(crate) fn deserialize<'de, T: Adjacent, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    deserializer.deserialize_struct(T::NAME, &["kind", "data"], AdjacentVisitor(PhantomData))
}

struct AdjacentVisitor<T>(PhantomData<T>);

impl<'de, T: Adjacent> Visitor<'de> for AdjacentVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "adjacently tagged enum {}", T::NAME)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<T, A::Error> {
        let mut kind: Option<usize> = None;
        // `data` が `kind` より先に来たときだけ使う。
        let mut early: Option<Box<RawValue>> = None;
        let mut value: Option<T> = None;
        while let Some(key) = map.next_key_seed(KeySeed(T::CONTENT))? {
            match key {
                Key::Kind => {
                    if kind.is_some() {
                        return Err(de::Error::duplicate_field("kind"));
                    }
                    let index = map.next_value_seed(KindSeed(T::KINDS))?;
                    if let Some(raw) = early.take() {
                        value = Some(from_raw(index, &raw)?);
                    }
                    kind = Some(index);
                }
                Key::Data => {
                    if value.is_some() || early.is_some() {
                        return Err(de::Error::duplicate_field(T::CONTENT));
                    }
                    match kind {
                        Some(index) => {
                            value = Some(map.next_value_seed(DataSeed::<T>::new(index))?)
                        }
                        None => early = Some(map.next_value()?),
                    }
                }
                Key::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let Some(index) = kind else {
            return Err(de::Error::missing_field("kind"));
        };
        match value {
            Some(value) => Ok(value),
            None => T::without_data(index).ok_or_else(|| de::Error::missing_field(T::CONTENT)),
        }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<T, A::Error> {
        let Some(index) = seq.next_element_seed(KindSeed(T::KINDS))? else {
            return Err(de::Error::invalid_length(0, &self));
        };
        seq.next_element_seed(DataSeed::<T>::new(index))?
            .ok_or_else(|| de::Error::invalid_length(1, &self))
    }
}

/// 先に受けた `data` を、種類が分かってから読む。
fn from_raw<T: Adjacent, E: de::Error>(index: usize, raw: &RawValue) -> Result<T, E> {
    let mut reader = serde_json::Deserializer::from_str(raw.get());
    T::read(index, &mut reader)
        .and_then(|value| reader.end().map(|()| value))
        .map_err(E::custom)
}

struct DataSeed<T>(usize, PhantomData<T>);

impl<T> DataSeed<T> {
    fn new(index: usize) -> Self {
        Self(index, PhantomData)
    }
}

impl<'de, T: Adjacent> DeserializeSeed<'de> for DataSeed<T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        T::read(self.0, deserializer)
    }
}

enum Key {
    Kind,
    Data,
    Other,
}

/// キーを `kind`・中身・そのほかに分ける。
struct KeySeed(&'static str);

impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = Key;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Key, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl<'de> Visitor<'de> for KeySeed {
    type Value = Key;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "\"kind\" or {:?}", self.0)
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Key, E> {
        Ok(if key == "kind" {
            Key::Kind
        } else if key == self.0 {
            Key::Data
        } else {
            Key::Other
        })
    }

    fn visit_bytes<E: de::Error>(self, key: &[u8]) -> Result<Key, E> {
        match std::str::from_utf8(key) {
            Ok(key) => self.visit_str(key),
            Err(_) => Ok(Key::Other),
        }
    }
}

/// `kind` を variant の番号にする。
struct KindSeed(&'static [&'static str]);

impl<'de> DeserializeSeed<'de> for KindSeed {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<usize, D::Error> {
        deserializer.deserialize_identifier(self)
    }
}

impl<'de> Visitor<'de> for KindSeed {
    type Value = usize;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("variant identifier")
    }

    fn visit_str<E: de::Error>(self, kind: &str) -> Result<usize, E> {
        self.0
            .iter()
            .position(|known| *known == kind)
            .ok_or_else(|| E::unknown_variant(kind, self.0))
    }

    fn visit_bytes<E: de::Error>(self, kind: &[u8]) -> Result<usize, E> {
        match std::str::from_utf8(kind) {
            Ok(kind) => self.visit_str(kind),
            Err(_) => Err(E::invalid_value(de::Unexpected::Bytes(kind), &self)),
        }
    }

    fn visit_u64<E: de::Error>(self, index: u64) -> Result<usize, E> {
        usize::try_from(index)
            .ok()
            .filter(|index| *index < self.0.len())
            .ok_or_else(|| E::invalid_value(de::Unexpected::Unsigned(index), &"variant index"))
    }
}

/// 隣接タグの enum に、[`Adjacent`] と `Deserialize` を実装する。
///
/// 中身のある variant は `名前(型)`、中身のない variant は `名前` で、enum の並びの順に書く。
/// `kind` の名前は derive の `rename_all = "snake_case"` と同じものを書く（試験で JSON Schema と
/// 突き合わせる）。
macro_rules! adjacent_deserialize {
    (
        $enum:ident, content = $content:literal,
        { $( $kind:literal => $variant:ident $( ( $ty:ty ) )? ),+ $(,)? }
    ) => {
        impl $crate::adjacent::Adjacent for $enum {
            const NAME: &'static str = stringify!($enum);
            const CONTENT: &'static str = $content;
            const KINDS: &'static [&'static str] = &[$($kind),+];

            #[allow(unused_assignments, unused_mut, unused_variables)]
            fn read<'de, D: ::serde::Deserializer<'de>>(
                index: usize,
                data: D,
            ) -> ::std::result::Result<Self, D::Error> {
                let mut at = 0usize;
                $(
                    if index == at {
                        return $crate::adjacent::adjacent_deserialize!(@read $variant data $( $ty )?);
                    }
                    at += 1;
                )+
                ::std::result::Result::Err(<D::Error as ::serde::de::Error>::custom(
                    "variant index out of range",
                ))
            }

            #[allow(unused_assignments, unused_mut)]
            fn without_data(index: usize) -> ::std::option::Option<Self> {
                let mut at = 0usize;
                $(
                    if index == at {
                        return $crate::adjacent::adjacent_deserialize!(@unit $variant $( $ty )?);
                    }
                    at += 1;
                )+
                ::std::option::Option::None
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $enum {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> ::std::result::Result<Self, D::Error> {
                $crate::adjacent::deserialize(deserializer)
            }
        }
    };
    (@read $variant:ident $data:ident $ty:ty) => {
        <$ty as ::serde::Deserialize>::deserialize($data).map(Self::$variant)
    };
    (@read $variant:ident $data:ident) => {
        <() as ::serde::Deserialize>::deserialize($data).map(|()| Self::$variant)
    };
    (@unit $variant:ident $ty:ty) => {
        ::std::option::Option::None
    };
    (@unit $variant:ident) => {
        ::std::option::Option::Some(Self::$variant)
    };
}

pub(crate) use adjacent_deserialize;

#[cfg(test)]
mod tests {
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};

    use super::Adjacent;
    use crate::*;

    /// 手書きの読み取りを使う、試験用の enum。
    #[derive(Debug, PartialEq, Serialize)]
    #[serde(tag = "kind", content = "data", rename_all = "snake_case")]
    enum Mine {
        Empty,
        Text(String),
        Pair(Inner),
    }
    adjacent_deserialize!(Mine, content = "data", {
        "empty" => Empty,
        "text" => Text(String),
        "pair" => Pair(Inner),
    });

    /// 同じ形を derive で読む、比べる相手。
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "kind", content = "data", rename_all = "snake_case")]
    enum Derived {
        Empty,
        Text(String),
        Pair(Inner),
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Inner {
        a: u32,
    }

    fn same(mine: &Mine, derived: &Derived) -> bool {
        serde_json::to_value(mine).unwrap() == serde_json::to_value(derived).unwrap()
    }

    #[test]
    fn reads_what_the_derive_reads() {
        let inputs = [
            r#"{"kind":"empty"}"#,
            r#"{"kind":"empty","data":null}"#,
            r#"{"data":null,"kind":"empty"}"#,
            r#"{"kind":"text","data":"x"}"#,
            r#"{"data":"x","kind":"text"}"#,
            r#"{"kind":"pair","data":{"a":1}}"#,
            r#"{"data":{"a":1},"kind":"pair"}"#,
            r#"{"other":[1,2],"data":{"a":1},"kind":"pair","more":{}}"#,
            r#"["text","x"]"#,
            r#"["empty"]"#,
            r#"[2,{"a":3}]"#,
            // 断るもの
            r#"{"kind":"text"}"#,
            r#"{"data":"x"}"#,
            r#"{"kind":"nope","data":1}"#,
            r#"{"data":1,"kind":"nope"}"#,
            r#"{"kind":"text","data":1}"#,
            r#"{"data":1,"kind":"text"}"#,
            r#"{"kind":"text","kind":"text","data":"x"}"#,
            r#"{"kind":"text","data":"x","data":"y"}"#,
            r#"{"kind":"empty","data":1}"#,
            r#"["text"]"#,
            r#"[]"#,
            r#"[9,1]"#,
            r#""text""#,
        ];
        for input in inputs {
            let mine = serde_json::from_str::<Mine>(input);
            let derived = serde_json::from_str::<Derived>(input);
            match (&mine, &derived) {
                (Ok(m), Ok(d)) => assert!(same(m, d), "{input}: {m:?} と {d:?}"),
                (Err(_), Err(_)) => {}
                _ => panic!("{input}: 手書き {mine:?}、derive {derived:?}"),
            }
            // `Value` から読んでも同じ（キーが名前の順になるので、`data` が先の道を通る）。
            if let Ok(value) = serde_json::from_str::<Value>(input) {
                let mine = serde_json::from_value::<Mine>(value.clone());
                let derived = serde_json::from_value::<Derived>(value);
                match (&mine, &derived) {
                    (Ok(m), Ok(d)) => assert!(same(m, d), "{input}（Value）: {m:?} と {d:?}"),
                    (Err(_), Err(_)) => {}
                    _ => panic!("{input}（Value）: 手書き {mine:?}、derive {derived:?}"),
                }
            }
        }
    }

    #[test]
    fn unknown_kind_names_the_known_ones() {
        let error = serde_json::from_str::<Mine>(r#"{"kind":"nope","data":1}"#).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unknown variant `nope`, expected one of `empty`, `text`, `pair`"),
            "{error}"
        );
    }

    #[test]
    fn reads_inside_structs_and_lists() {
        #[derive(Debug, PartialEq, Deserialize)]
        struct Outer {
            items: Vec<Mine>,
            one: Option<Mine>,
        }
        let outer: Outer = serde_json::from_str(
            r#"{"one":{"data":{"a":7},"kind":"pair"},"items":[{"kind":"empty"},{"data":"y","kind":"text"}]}"#,
        )
        .unwrap();
        assert_eq!(
            outer,
            Outer {
                items: vec![Mine::Empty, Mine::Text("y".into())],
                one: Some(Mine::Pair(Inner { a: 7 })),
            }
        );
    }

    #[test]
    fn content_key_follows_the_enum() {
        let target = MeasurementTarget::Track(TrackId("t1".to_string()));
        let text = serde_json::to_string(&target).unwrap();
        assert_eq!(text, r#"{"kind":"track","id":"t1"}"#);
        assert_eq!(
            serde_json::from_str::<MeasurementTarget>(&text).unwrap(),
            target
        );
        assert_eq!(
            serde_json::from_value::<MeasurementTarget>(json!({"id": "t1", "kind": "track"}))
                .unwrap(),
            target
        );
        assert!(
            serde_json::from_str::<MeasurementTarget>(r#"{"kind":"track","data":"t1"}"#).is_err()
        );
    }

    /// `kind` の名前を、型から書き出した JSON Schema と突き合わせる。
    fn schema_kinds<T: JsonSchema>() -> Vec<String> {
        let schema = schemars::schema_for!(T);
        let value = serde_json::to_value(&schema).unwrap();
        value["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("{} に oneOf がない", T::schema_name()))
            .iter()
            .map(|variant| {
                variant["properties"]["kind"]["const"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    fn check<T: Adjacent + JsonSchema>() {
        assert_eq!(schema_kinds::<T>(), T::KINDS, "{} の kind の一覧", T::NAME);
    }

    #[test]
    fn every_kind_matches_the_schema() {
        check::<AttentionAnswer>();
        check::<ContentBlock>();
        check::<WorkHostChoice>();
        check::<DataHostChoice>();
        check::<DeckEvent>();
        check::<IdeaDraft>();
        check::<TriageDecision>();
        check::<MeasurementTarget>();
        check::<HistoryContent>();
        check::<ProgressContent>();
        check::<Ownership>();
        check::<BindingTarget>();
        check::<SettingsTarget>();
        check::<ChannelRef>();
        check::<TrackItem>();
        check::<TrackActor>();
        check::<SlowRunThreshold>();
        check::<NoteDelivery>();
        check::<ModConfig>();
        check::<PageMatch>();
    }

    /// deck-api の隣接タグの enum が、どれも手書きの読み取りを使っていること。
    #[test]
    fn no_adjacent_enum_uses_the_derive() {
        let mut dirs = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src"
        ))];
        let mut files = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        let mut found = 0;
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (at, line) in lines.iter().enumerate() {
                if !line.starts_with("#[serde(tag = \"kind\", content = ") {
                    continue;
                }
                found += 1;
                let derive = lines[..at]
                    .iter()
                    .rev()
                    .take_while(|line| !line.trim().is_empty() && !line.starts_with("///"))
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" ");
                assert!(
                    !derive.contains("Deserialize"),
                    "{}: 隣接タグの enum は adjacent_deserialize! で読む: {derive}",
                    path.display()
                );
            }
        }
        assert_eq!(
            found, 19,
            "隣接タグの enum の数が変わった（every_kind_matches_the_schema にも足す）"
        );
    }
}
