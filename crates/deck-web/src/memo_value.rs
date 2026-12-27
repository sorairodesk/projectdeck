//! 計算した値（`Memo`）の型を隠す。`view/small.rs` の `Memo` が、どの型の値でも同じ1つの処理で、計算し直し・比べ・
//! 読むために使う。

use std::any::Any;

/// 型を隠した値。中の型と値が同じときだけ等しい。
pub struct MemoValue(Box<dyn AnyValue>);

impl MemoValue {
    pub fn new<T: PartialEq + Send + Sync + 'static>(value: T) -> Self {
        Self(Box::new(value))
    }

    /// 中の値。入れたときと同じ型で読む（違う型で読むのは書き間違いで、止まる）。
    pub fn get<T: 'static>(&self) -> &T {
        let value: &dyn Any = &*self.0;
        value.downcast_ref().expect("入れたときと同じ型")
    }
}

trait AnyValue: Any + Send + Sync {
    fn same(&self, other: &dyn Any) -> bool;
}

impl<T: PartialEq + Send + Sync + 'static> AnyValue for T {
    fn same(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<T>().is_some_and(|other| self == other)
    }
}

impl PartialEq for MemoValue {
    fn eq(&self, other: &Self) -> bool {
        let other: &dyn AnyValue = &*other.0;
        self.0.same(other)
    }
}

#[cfg(test)]
mod tests {
    use super::MemoValue;

    #[test]
    fn equal_only_when_the_type_and_the_value_are_equal() {
        let rows = |n: &str| Some(vec![(n.to_owned(), 1u32)]);
        assert!(MemoValue::new(rows("a")) == MemoValue::new(rows("a")));
        assert!(MemoValue::new(rows("a")) != MemoValue::new(rows("b")));
        assert!(MemoValue::new(1u32) != MemoValue::new(1u64));
        // `==` の意味は、元の型のまま（NaN は自分とも等しくない）。
        assert!(MemoValue::new(f64::NAN) != MemoValue::new(f64::NAN));
    }

    #[test]
    fn reads_the_value_back() {
        let value = MemoValue::new(Some("a".to_owned()));
        assert_eq!(value.get::<Option<String>>().as_deref(), Some("a"));
        // `Box` のまま入れた値は、`Box` のまま読める（中の型まで開けない）。
        let boxed = MemoValue::new(Box::new(3u8));
        assert_eq!(**boxed.get::<Box<u8>>(), 3);
    }

    #[test]
    #[should_panic(expected = "入れたときと同じ型")]
    fn reading_as_another_type_stops() {
        MemoValue::new(1u32).get::<u64>();
    }
}
