//! つなぎ直しに使う、溜めた出力。上限を超えたら古いものから捨てる。
//!
//! 出力には、端末を開いてからの通しの位置（バイト）が付く。画面は受け取った位置を覚えておき、つなぎ
//! 直すときに「ここまで持っている」と伝える。

use std::collections::VecDeque;

/// 溜める量の上限。
pub const CAPACITY: usize = 256 * 1024;
/// 途中から送るとき、行の頭を探す範囲。
const LINE_SEARCH: usize = 4 * 1024;

/// つなぎ直した画面に送るもの。
#[derive(Clone, PartialEq, Eq)]
pub struct Replay {
    /// `true` なら、画面を消してから流し直す。`false` なら、持っている分の続き。
    pub restart: bool,
    /// `bytes` の最初の位置。
    pub start: u64,
    pub bytes: Vec<u8>,
}

/// 出力の中身は出さない（ログに書いても漏れないように）。
impl std::fmt::Debug for Replay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replay")
            .field("restart", &self.restart)
            .field("start", &self.start)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// 溜めた出力。
pub struct Ring {
    capacity: usize,
    bytes: VecDeque<u8>,
    /// これまでに出た量（次の出力の位置）。
    end: u64,
}

/// 出力の中身は出さない（ログに書いても漏れないように）。
impl std::fmt::Debug for Ring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ring")
            .field("end", &self.end)
            .field("len", &self.bytes.len())
            .finish()
    }
}

impl Default for Ring {
    fn default() -> Self {
        Self::with_capacity(CAPACITY)
    }
}

impl Ring {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            bytes: VecDeque::new(),
            end: 0,
        }
    }

    /// 次の出力の位置。
    pub fn end(&self) -> u64 {
        self.end
    }

    /// 残っている最初の位置。
    fn start(&self) -> u64 {
        self.end - self.bytes.len() as u64
    }

    /// 出力を足す。
    pub fn push(&mut self, output: &[u8]) {
        self.end += output.len() as u64;
        let kept = &output[output.len().saturating_sub(self.capacity)..];
        let over = (self.bytes.len() + kept.len()).saturating_sub(self.capacity);
        self.bytes.drain(..over);
        self.bytes.extend(kept);
    }

    /// `after`（画面が持っている所の次の位置。何も持っていなければ `None`）から先を、`max` バイトまでで
    /// 返す。`after` がもう残っていない、`max` に収まらない、この端末にない位置のどれかなら、残っている
    /// 新しいほうから `max` バイトまでを、流し直しとして返す。
    pub fn replay(&self, after: Option<u64>, max: usize) -> Replay {
        if let Some(after) = after
            && (self.start()..=self.end).contains(&after)
            && self.end - after <= max as u64
        {
            let skip = (after - self.start()) as usize;
            return Replay {
                restart: false,
                start: after,
                bytes: self.bytes.range(skip..).copied().collect(),
            };
        }
        let skip = self.bytes.len().saturating_sub(max);
        let mut bytes: Vec<u8> = self.bytes.range(skip..).copied().collect();
        let mut start = self.start() + skip as u64;
        if start > 0 {
            let cut = clean_start(&bytes);
            bytes.drain(..cut);
            start += cut as u64;
        }
        Replay {
            restart: true,
            start,
            bytes,
        }
    }
}

/// 途中で切れた出力の、読み始めてよい位置。色などの記号や文字の途中から始めないように、近くに改行が
/// あればその次から、なければ文字の切れ目から始める。
fn clean_start(bytes: &[u8]) -> usize {
    let near = &bytes[..bytes.len().min(LINE_SEARCH)];
    if let Some(line) = near.iter().position(|b| *b == b'\n') {
        return line + 1;
    }
    // UTF-8 の2バイト目から後ろは 10xxxxxx。1文字は4バイトまでなので、続くのは3つまで。
    bytes
        .iter()
        .take(3)
        .take_while(|b| **b & 0xC0 == 0x80)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(capacity: usize, chunks: &[&str]) -> Ring {
        let mut ring = Ring::with_capacity(capacity);
        for chunk in chunks {
            ring.push(chunk.as_bytes());
        }
        ring
    }

    fn again(start: u64, bytes: &str) -> Replay {
        Replay {
            restart: true,
            start,
            bytes: bytes.as_bytes().to_vec(),
        }
    }

    fn rest(start: u64, bytes: &str) -> Replay {
        Replay {
            restart: false,
            ..again(start, bytes)
        }
    }

    #[test]
    fn a_screen_gets_only_what_it_has_not_seen() {
        let ring = ring(100, &["hello ", "world"]);
        assert_eq!(ring.end(), 11);
        assert_eq!(ring.replay(Some(6), 100), rest(6, "world"));
        assert_eq!(ring.replay(Some(0), 100), rest(0, "hello world"));
        assert_eq!(ring.replay(Some(11), 100), rest(11, ""));
        assert_eq!(ring.replay(None, 100), again(0, "hello world"));
    }

    /// 捨てていないうちは、行の途中を探さず最初の行から返す。
    #[test]
    fn output_that_never_overflowed_is_sent_from_the_first_line() {
        let ring = ring(100, &["$ ls\r\na b\r\n$ "]);
        assert_eq!(ring.replay(None, 100), again(0, "$ ls\r\na b\r\n$ "));
    }

    #[test]
    fn the_default_ring_keeps_256_kb() {
        let mut ring = Ring::default();
        ring.push(&vec![b'a'; 300 * 1024]);
        let replay = ring.replay(None, usize::MAX);
        assert_eq!((replay.start, replay.bytes.len()), (44 * 1024, 256 * 1024));
    }

    #[test]
    fn an_empty_ring_has_nothing_to_send() {
        let ring = Ring::default();
        assert_eq!(ring.replay(None, CAPACITY), again(0, ""));
        assert_eq!(ring.replay(Some(0), CAPACITY), rest(0, ""));
    }

    #[test]
    fn old_output_is_dropped_and_the_screen_starts_over() {
        let ring = ring(8, &["ab\ncd\n", "ef\ngh\n"]);
        // 残っているのは位置 4 からの "d\nef\ngh\n"。
        assert_eq!(ring.replay(Some(4), 8), rest(4, "d\nef\ngh\n"));
        // それより前からは続けられないので、行の頭から流し直す。
        assert_eq!(ring.replay(Some(3), 8), again(6, "ef\ngh\n"));
        assert_eq!(ring.replay(None, 8), again(6, "ef\ngh\n"));
    }

    #[test]
    fn exactly_full_keeps_everything() {
        let ring = ring(6, &["abc", "def"]);
        assert_eq!(ring.replay(None, 6), again(0, "abcdef"));
    }

    #[test]
    fn one_push_larger_than_the_ring_keeps_its_tail() {
        let mut ring = ring(4, &["xy"]);
        ring.push(b"0123456789");
        assert_eq!(ring.end(), 12);
        assert_eq!(ring.bytes.len(), 4);
        assert_eq!(ring.replay(Some(8), 4), rest(8, "6789"));
        ring.push(b"");
        assert_eq!(ring.replay(Some(12), 4), rest(12, ""));
    }

    #[test]
    fn a_position_from_somewhere_else_starts_over() {
        let ring = ring(10, &["abc"]);
        for after in [4, u64::MAX] {
            assert_eq!(ring.replay(Some(after), 10), again(0, "abc"));
        }
    }

    /// 省通信の画面は、少しだけ受け取る。
    #[test]
    fn a_small_limit_sends_the_newest_part() {
        let ring = ring(100, &["one\ntwo\nthree\n"]);
        assert_eq!(ring.replay(Some(8), 6), rest(8, "three\n"));
        assert_eq!(ring.replay(Some(7), 6), again(14, ""));
        assert_eq!(ring.replay(None, 9), again(8, "three\n"));
        assert_eq!(ring.replay(None, 0), again(14, ""));
    }

    #[test]
    fn a_cut_character_is_skipped_when_there_is_no_line_nearby() {
        let mut ring = Ring::with_capacity(7);
        ring.push("あいう".as_bytes());
        // 9 バイトのうち後ろの 7 バイト。「あ」の3バイト目から始まる。
        assert_eq!(ring.replay(None, 7), again(3, "いう"));
        // 4バイトの文字の2バイト目から始まる。
        let mut ring = Ring::with_capacity(4);
        ring.push("🦀b".as_bytes());
        assert_eq!(ring.replay(None, 4), again(4, "b"));
    }
}
