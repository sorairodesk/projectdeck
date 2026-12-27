//! 最初の TLS の記録（ClientHello）から、名乗っている名前（SNI）を読む。
//!
//! 相手のサーバーと読み方が食い違うと、見た名前と違う名前でつながる。少しでも普通でない形は、読めない扱いにする。

/// 記録の頭の長さ。
pub const RECORD_HEAD: usize = 5;
/// 記録の中身の長さの上限。
const MAX_RECORD: usize = 16 * 1024;

const HANDSHAKE: u8 = 22;
const CLIENT_HELLO: u8 = 1;
const SERVER_NAME: u16 = 0;
/// 名前を暗号化して送る欄（ECH）。外から見える名前が、本当の名前ではなくなる。
const ENCRYPTED_HELLO: u16 = 0xfe0d;

/// 記録の頭から、記録の全体の長さ。TLS の始まりでなければ `None`。
pub fn record_size(head: [u8; RECORD_HEAD]) -> Option<usize> {
    let [kind, major, _, high, low] = head;
    let length = usize::from(u16::from_be_bytes([high, low]));
    (kind == HANDSHAKE && major == 3 && (1..=MAX_RECORD).contains(&length))
        .then_some(RECORD_HEAD + length)
}

/// 記録1つ（頭を含む）が名乗る名前。1つの記録に収まらない ClientHello も読まない。
pub fn server_name(record: &[u8]) -> Option<&str> {
    let mut message = Reader(record.get(RECORD_HEAD..)?);
    if message.number::<1>()? != usize::from(CLIENT_HELLO) {
        return None;
    }
    let mut hello = message.block::<3>()?;
    message.end()?;
    // 版と乱数。
    hello.take(2 + 32)?;
    let _session = hello.block::<1>()?;
    let _ciphers = hello.block::<2>()?;
    let _compressions = hello.block::<1>()?;
    let mut extensions = hello.block::<2>()?;
    hello.end()?;

    let mut name = None;
    while extensions.end().is_none() {
        let kind = extensions.number::<2>()?;
        let mut body = extensions.block::<2>()?;
        if kind == usize::from(ENCRYPTED_HELLO) {
            return None;
        }
        if kind != usize::from(SERVER_NAME) {
            continue;
        }
        let mut list = body.block::<2>()?;
        body.end()?;
        // 種類0がホストの名前。
        let host = (list.number::<1>()? == 0).then(|| list.block::<2>())??;
        list.end()?;
        if name.replace(host.0).is_some() {
            return None;
        }
    }
    str::from_utf8(name?).ok()
}

/// 前から順に読む。足りなければ `None`。
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    /// `N` バイトの数。
    fn number<const N: usize>(&mut self) -> Option<usize> {
        let bytes = self.take(N)?;
        Some(bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b)))
    }

    /// 長さ（`N` バイト）と、その中身。
    fn block<const N: usize>(&mut self) -> Option<Reader<'a>> {
        let length = self.number::<N>()?;
        self.take(length).map(Reader)
    }

    /// 余りがない。
    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

/// 試験用の ClientHello。
#[cfg(test)]
pub mod sample {
    fn block(size: usize, body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes()[4 - size..].to_vec();
        out.extend(body);
        out
    }

    pub fn extension(kind: u16, body: &[u8]) -> Vec<u8> {
        [&kind.to_be_bytes(), block(2, body).as_slice()].concat()
    }

    pub fn names(names: &[&str]) -> Vec<u8> {
        let list: Vec<u8> = names
            .iter()
            .flat_map(|n| [vec![0], block(2, n.as_bytes())].concat())
            .collect();
        extension(0, &block(2, &list))
    }

    pub fn record(message: &[u8]) -> Vec<u8> {
        [&[22, 3, 1], block(2, message).as_slice()].concat()
    }

    pub fn message(extensions: &[u8]) -> Vec<u8> {
        let mut hello = vec![3, 3];
        hello.extend([7; 32]);
        hello.extend(block(1, &[9; 32]));
        hello.extend(block(2, &[0x13, 0x01]));
        hello.extend(block(1, &[0]));
        hello.extend(block(2, extensions));
        [vec![1], block(3, &hello)].concat()
    }

    /// `name` を名乗る、ふつうの ClientHello。
    pub fn hello(name: &str) -> Vec<u8> {
        record(&message(
            &[
                extension(10, &[0, 2, 0, 29]),
                names(&[name]),
                extension(43, &[2, 3, 4]),
            ]
            .concat(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::sample::{extension, hello, message, names, record};
    use super::*;

    fn with(extensions: &[Vec<u8>]) -> Vec<u8> {
        record(&message(&extensions.concat()))
    }

    #[test]
    fn the_name_is_read() {
        let bytes = hello("chatgpt.com");
        assert_eq!(server_name(&bytes), Some("chatgpt.com"));
        assert_eq!(
            record_size(bytes[..5].try_into().unwrap()),
            Some(bytes.len())
        );
    }

    #[test]
    fn hidden_missing_or_doubled_names_are_not_read() {
        let one = || names(&["a.example"]);
        assert_eq!(server_name(&with(&[one()])), Some("a.example"));
        assert_eq!(server_name(&with(&[])), None);
        assert_eq!(server_name(&with(&[extension(10, &[])])), None);
        assert_eq!(server_name(&with(&[one(), extension(0xfe0d, &[0])])), None);
        assert_eq!(server_name(&with(&[extension(0xfe0d, &[0]), one()])), None);
        assert_eq!(server_name(&with(&[one(), one()])), None);
        assert_eq!(
            server_name(&with(&[names(&["a.example", "b.example"])])),
            None
        );
        assert_eq!(server_name(&with(&[names(&[])])), None);
        assert_eq!(server_name(&with(&[extension(0, &[])])), None);
        // 種類がホストの名前ではない。
        assert_eq!(
            server_name(&with(&[extension(0, &[0, 4, 1, 0, 1, b'a'])])),
            None
        );
    }

    #[test]
    fn broken_messages_are_not_read() {
        let whole = message(&names(&["a.example"]));
        // どこで切れても、余りがあっても読まない。
        for cut in 0..whole.len() {
            assert_eq!(server_name(&record(&whole[..cut])), None, "{cut}");
        }
        assert_eq!(
            server_name(&record(&[whole.as_slice(), &[0]].concat())),
            None
        );
        // 長さの欄のどれが違っていても、落ちずに断る。
        let good = record(&whole);
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] = bad[at].wrapping_add(1);
            let _ = server_name(&bad);
        }
        let mut other = whole;
        other[0] = 2;
        assert_eq!(server_name(&record(&other)), None);
    }

    #[test]
    fn only_a_tls_record_has_a_size() {
        assert_eq!(record_size([22, 3, 1, 0x40, 0]), Some(5 + 16384));
        for head in [
            [22, 3, 1, 0x40, 1],
            [22, 3, 1, 0, 0],
            [23, 3, 1, 0, 9],
            [22, 2, 0, 0, 9],
            *b"GET /",
        ] {
            assert_eq!(record_size(head), None, "{head:?}");
        }
    }
}
