//! 並べ替え。標準の `sort_by` は、要素の型と比べ方の組ごとに一式（4 KB ほど）が WASM に入り、画面の
//! 50 か所あまりで全体の約 3% になっていた。ここでは要素の番号だけを1つの共通の処理で並べ、要素はそのあとで
//! 動かすので、型ごとに増えるのは動かす所だけになる（docs/wasm-size.md）。
//!
//! 並びは標準の `sort`・`sort_by`・`sort_by_key` と同じ（同じ大きさのものは、元の順のまま）。画面の一覧は
//! 長くて数千件なので、番号の並びを1つ余分に作っても待たない。

use std::cmp::Ordering;

/// `sort`・`sort_by`・`sort_by_key` の、WASM が小さいほう。画面のコードではこちらを使う。
pub trait SmallSort<T> {
    fn small_sort_by(&mut self, compare: impl FnMut(&T, &T) -> Ordering);

    fn small_sort_by_key<K: Ord>(&mut self, mut key: impl FnMut(&T) -> K) {
        self.small_sort_by(|a, b| key(a).cmp(&key(b)));
    }

    fn small_sort(&mut self)
    where
        T: Ord,
    {
        self.small_sort_by(T::cmp);
    }
}

impl<T> SmallSort<T> for [T] {
    fn small_sort_by(&mut self, mut compare: impl FnMut(&T, &T) -> Ordering) {
        let mut order = sorted_order(self.len(), &mut |a, b| compare(&self[a], &self[b]));
        // order[i] は、i 番目に来る要素の今の場所。輪になっている分を順に入れ替え、済んだ所は自分を指すようにする。
        for start in 0..order.len() {
            let mut at = start;
            loop {
                let from = std::mem::replace(&mut order[at], at);
                if from == start {
                    break;
                }
                self.swap(at, from);
                at = from;
            }
        }
    }
}

/// 0 から len までの番号を、compare の順に並べる。要素の型によらず1つだけ作られるよう、比べ方は `dyn` で受ける。
fn sorted_order(len: usize, compare: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    order.sort_by(|a, b| compare(*a, *b));
    order
}

#[cfg(test)]
mod tests {
    use super::SmallSort;

    /// 長さ・重なり・向きを変えて、標準の並べ替えと同じになるかを見る。要素は写しを作れない型にし、
    /// 元の場所を持たせて、同じ大きさのものの順も比べる。
    #[test]
    fn sorts_like_the_standard_one() {
        #[derive(Debug, PartialEq)]
        struct Row(u32, usize, String);
        let mut seed = 7u32;
        for len in (0..40).chain([100, 1000]) {
            for spread in [1, 3, 10_000] {
                let numbers: Vec<u32> = (0..len)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                        (seed >> 16) % spread
                    })
                    .collect();
                let rows = || -> Vec<Row> {
                    numbers
                        .iter()
                        .enumerate()
                        .map(|(i, n)| Row(*n, i, format!("{n}-{i}")))
                        .collect()
                };
                let (mut small, mut standard) = (rows(), rows());
                small.small_sort_by_key(|row| row.0);
                standard.sort_by_key(|row| row.0);
                assert_eq!(small, standard);
                small.small_sort_by(|a, b| b.0.cmp(&a.0));
                standard.sort_by_key(|row| std::cmp::Reverse(row.0));
                assert_eq!(small, standard);
                let (mut small, mut standard) = (numbers.clone(), numbers);
                small.small_sort();
                standard.sort_unstable();
                assert_eq!(small, standard);
            }
        }
    }
}
