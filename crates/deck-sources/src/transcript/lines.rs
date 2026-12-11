//! 大きなファイルを、行の単位で末尾からでも先頭からでも読む。行の位置はファイル内のバイト数。

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

/// これより長い行は中身を持たずに読み飛ばす。実際の記録には画像を含む数十 MB の行がある。
pub(super) const MAX_LINE: usize = 16 * 1024 * 1024;

const CHUNK: usize = 64 * 1024;

/// 1行。`offset` は行の先頭の位置。改行は含まない。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// `[0, end)` の行を、後ろから順に返す。`end` が行の途中なら、その切れ端も1行として返す。
pub(super) struct ReverseLines<R> {
    reader: R,
    /// ここより前は読まない（[`ReverseLines::between`]）。ここが行の途中なら、そこからの切れ端を
    /// 最後の1行として返す。
    floor: u64,
    /// `buf` の先頭のファイル内の位置。
    start: u64,
    /// まだ返していない `[start, …)`。
    buf: Vec<u8>,
    max_line: usize,
}

impl<R: Read + Seek> ReverseLines<R> {
    pub fn new(reader: R, end: u64) -> Self {
        Self::with_max(reader, end, MAX_LINE)
    }

    /// `[floor, end)` の行を、後ろから順に返す。読む量を `end - floor` までに抑える。
    pub fn between(reader: R, floor: u64, end: u64) -> Self {
        let mut lines = Self::new(reader, end);
        lines.floor = floor.min(end);
        lines
    }

    fn with_max(reader: R, end: u64, max_line: usize) -> Self {
        Self {
            reader,
            floor: 0,
            start: end,
            buf: Vec::new(),
            max_line,
        }
    }

    /// `size` バイト前まで読んで返す。
    fn read_before(&mut self, size: usize) -> io::Result<Vec<u8>> {
        let size = (size as u64).min(self.start - self.floor);
        self.start -= size;
        self.reader.seek(SeekFrom::Start(self.start))?;
        let mut chunk = vec![0; size as usize];
        self.reader.read_exact(&mut chunk)?;
        Ok(chunk)
    }

    /// 長すぎる行の先頭まで、中身を持たずに戻る。改行より前は `buf` に残す。
    fn skip_long_line(&mut self) -> io::Result<()> {
        self.buf.clear();
        while self.start > self.floor {
            let mut chunk = self.read_before(CHUNK)?;
            if let Some(newline) = chunk.iter().rposition(|&b| b == b'\n') {
                chunk.truncate(newline + 1);
                self.buf = chunk;
                break;
            }
        }
        Ok(())
    }

    fn next_line(&mut self) -> io::Result<Option<Line>> {
        loop {
            if self.buf.is_empty() {
                if self.start == self.floor {
                    return Ok(None);
                }
                self.buf = self.read_before(CHUNK)?;
            }
            let end = self.buf.len() - usize::from(self.buf.ends_with(b"\n"));
            let newline = self.buf[..end].iter().rposition(|&b| b == b'\n');
            let from = match newline {
                Some(newline) => newline + 1,
                None if self.start == self.floor => 0,
                None if end > self.max_line => {
                    self.skip_long_line()?;
                    continue;
                }
                None => {
                    // 読む量を倍にして、長い行でもつなぎ直しの回数を抑える。
                    let mut joined = self.read_before(self.buf.len().max(CHUNK))?;
                    joined.append(&mut self.buf);
                    self.buf = joined;
                    continue;
                }
            };
            let line = Line {
                offset: self.start + from as u64,
                bytes: self.buf[from..end].to_vec(),
            };
            self.buf.truncate(from);
            if line.bytes.len() > self.max_line {
                continue;
            }
            return Ok(Some(line));
        }
    }
}

impl<R: Read + Seek> Iterator for ReverseLines<R> {
    type Item = io::Result<Line>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_line().transpose()
    }
}

/// `start` から後ろの行を順に返す。`start` が行の途中なら、そこからの切れ端を最初の行にする。
pub(super) struct ForwardLines<R> {
    reader: BufReader<R>,
    offset: u64,
    max_line: usize,
}

impl<R: Read + Seek> ForwardLines<R> {
    pub fn new(reader: R, start: u64) -> io::Result<Self> {
        Self::with_max(reader, start, MAX_LINE)
    }

    fn with_max(mut reader: R, start: u64, max_line: usize) -> io::Result<Self> {
        reader.seek(SeekFrom::Start(start))?;
        Ok(Self {
            reader: BufReader::new(reader),
            offset: start,
            max_line,
        })
    }

    fn next_line(&mut self) -> io::Result<Option<Line>> {
        loop {
            let offset = self.offset;
            let mut bytes = Vec::new();
            let limit = self.max_line as u64 + 1;
            let read = (&mut self.reader)
                .take(limit)
                .read_until(b'\n', &mut bytes)?;
            if read == 0 {
                return Ok(None);
            }
            self.offset += read as u64;
            if bytes.ends_with(b"\n") {
                bytes.pop();
            } else if bytes.len() > self.max_line {
                self.offset += self.reader.skip_until(b'\n')? as u64;
                continue;
            }
            return Ok(Some(Line { offset, bytes }));
        }
    }
}

impl<R: Read + Seek> Iterator for ForwardLines<R> {
    type Item = io::Result<Line>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_line().transpose()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn text(line: &Line) -> (u64, String) {
        (
            line.offset,
            String::from_utf8_lossy(&line.bytes).into_owned(),
        )
    }

    fn reverse(data: &[u8], end: u64, max: usize) -> Vec<(u64, String)> {
        ReverseLines::with_max(Cursor::new(data), end, max)
            .map(|line| text(&line.unwrap()))
            .collect()
    }

    fn forward(data: &[u8], start: u64, max: usize) -> Vec<(u64, String)> {
        ForwardLines::with_max(Cursor::new(data), start, max)
            .unwrap()
            .map(|line| text(&line.unwrap()))
            .collect()
    }

    fn expect(lines: &[(u64, &str)]) -> Vec<(u64, String)> {
        lines.iter().map(|&(o, t)| (o, t.to_string())).collect()
    }

    #[test]
    fn both_directions_with_and_without_final_newline() {
        for data in [&b"aa\n\nbbb\n"[..], &b"aa\n\nbbb"[..]] {
            let all = expect(&[(0, "aa"), (3, ""), (4, "bbb")]);
            assert_eq!(forward(data, 0, 100), all);
            let mut back = reverse(data, data.len() as u64, 100);
            back.reverse();
            assert_eq!(back, all);
        }
        assert!(reverse(b"", 0, 100).is_empty());
        assert!(forward(b"", 0, 100).is_empty());
    }

    #[test]
    fn end_at_a_line_start_returns_only_earlier_lines() {
        assert_eq!(
            reverse(b"aa\nbb\ncc\n", 6, 100),
            expect(&[(3, "bb"), (0, "aa")])
        );
        assert_eq!(forward(b"aa\nbb\ncc\n", 6, 100), expect(&[(6, "cc")]));
    }

    #[test]
    fn lines_longer_than_a_chunk_are_joined() {
        let long = "x".repeat(CHUNK * 3 + 7);
        let data = format!("a\n{long}\nz\n");
        let back = reverse(data.as_bytes(), data.len() as u64, MAX_LINE);
        assert_eq!(back.len(), 3);
        assert_eq!(back[1], (2, long));
    }

    #[test]
    fn between_stops_at_the_floor() {
        let data = b"aa\nbb\ncc\n";
        let lines: Vec<_> = ReverseLines::between(Cursor::new(&data[..]), 4, data.len() as u64)
            .map(|line| text(&line.unwrap()))
            .collect();
        // 床が行の途中なら、そこからの切れ端を返す。
        assert_eq!(lines, expect(&[(6, "cc"), (4, "b")]));
        let lines: Vec<_> = ReverseLines::between(Cursor::new(&data[..]), 3, data.len() as u64)
            .map(|line| text(&line.unwrap()))
            .collect();
        assert_eq!(lines, expect(&[(6, "cc"), (3, "bb")]));
    }

    #[test]
    fn too_long_lines_are_skipped_in_both_directions() {
        for size in [20, CHUNK * 2 + 1] {
            let long = "x".repeat(size);
            for data in [
                format!("a\n{long}\nz\n"),
                format!("{long}\nz\n"),
                format!("a\n{long}"),
            ] {
                let mut back = reverse(data.as_bytes(), data.len() as u64, 10);
                back.reverse();
                let front = forward(data.as_bytes(), 0, 10);
                assert_eq!(back, front, "{size}");
                assert!(front.iter().all(|(_, t)| t.len() <= 10));
                assert!(!front.is_empty());
            }
        }
    }
}
