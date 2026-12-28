//! 一覧の行のキーの型を隠す。`view/small.rs` の `For` が、どの型のキーでも同じ1つの処理で行を並べるために使う。

use std::any::Any;
use std::hash::{Hash, Hasher};

/// 型を隠したキー。中の型と値が同じときだけ等しく、ハッシュは元のキーのもの。
pub struct RowKey(Box<dyn AnyKey>);

impl RowKey {
    pub fn new<K: Eq + Hash + 'static>(key: K) -> Self {
        Self(Box::new(key))
    }
}

trait AnyKey: Any {
    fn same(&self, other: &dyn Any) -> bool;
    fn hash_into(&self, state: &mut dyn Hasher);
}

impl<K: Eq + Hash + 'static> AnyKey for K {
    fn same(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<K>().is_some_and(|other| self == other)
    }

    fn hash_into(&self, mut state: &mut dyn Hasher) {
        self.hash(&mut state);
    }
}

impl PartialEq for RowKey {
    fn eq(&self, other: &Self) -> bool {
        let other: &dyn AnyKey = &*other.0;
        self.0.same(other)
    }
}

impl Eq for RowKey {}

impl Hash for RowKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash_into(state);
    }
}

#[cfg(test)]
mod tests {
    use super::RowKey;
    use std::collections::HashSet;

    #[test]
    fn equal_only_when_the_type_and_the_value_are_equal() {
        let id = |n: &str| (n.to_owned(), Some(1u32));
        assert!(RowKey::new(id("a")) == RowKey::new(id("a")));
        assert!(RowKey::new(id("a")) != RowKey::new(id("b")));
        assert!(RowKey::new(1u32) != RowKey::new(1u64));
        let seen: HashSet<RowKey> = ["a", "b", "a"].map(|n| RowKey::new(id(n))).into();
        assert_eq!(seen.len(), 2);
        assert!(seen.contains(&RowKey::new(id("b"))));
        assert!(!seen.contains(&RowKey::new("b".to_owned())));
    }
}
