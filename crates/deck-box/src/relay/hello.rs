//! TLS の始まりの記録を読む。ClientHello が名乗る名前（SNI）と、相手が選び直しを求めたか。
//!
//! 相手のサーバーと読み方が食い違うと、見た名前と違う名前でつながる。少しでも普通でない形は、読めない扱いにする。

/// 記録の頭の長さ。
pub const RECORD_HEAD: usize = 5;
/// 記録の中身の長さの上限。
const MAX_RECORD: usize = 16 * 1024;

/// 記録の種類。
pub const ALERT: u8 = 21;
pub const HANDSHAKE: u8 = 22;
const CHANGE_CIPHER_SPEC: u8 = 20;
const APPLICATION_DATA: u8 = 23;
/// 暗号化した中身に付く余り。
const SEAL: usize = 256;

const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
/// ServerHello の乱数がこの値なら、中身は選び直しの求め（HelloRetryRequest。RFC 8446 の 4.1.3）。
const RETRY: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];
const SERVER_NAME: u16 = 0;
/// 名前を暗号化して送る欄（ECH）。外から見える名前が、本当の名前ではなくなる。
const ENCRYPTED_HELLO: u16 = 0xfe0d;

/// 記録の頭から、記録の全体の長さ。TLS の記録でなければ `None`。
pub fn record_size(head: [u8; RECORD_HEAD]) -> Option<usize> {
    let [kind, major, _, high, low] = head;
    let length = usize::from(u16::from_be_bytes([high, low]));
    let most = match kind {
        CHANGE_CIPHER_SPEC | ALERT | HANDSHAKE => MAX_RECORD,
        APPLICATION_DATA => MAX_RECORD + SEAL,
        _ => return None,
    };
    (major == 3 && (1..=most).contains(&length)).then_some(RECORD_HEAD + length)
}

/// 記録（頭を含む）の種類。
pub fn kind(record: &[u8]) -> u8 {
    record[0]
}

/// 相手の答えの記録1つ（頭を含む）が、選び直しを求めているか。ServerHello で始まらなければ `None`。
pub fn asks_again(record: &[u8]) -> Option<bool> {
    let mut message = handshake(record)?;
    if message.number::<1>()? != usize::from(SERVER_HELLO) {
        return None;
    }
    // 長さと版。
    message.take(3 + 2)?;
    Some(message.take(RETRY.len())? == RETRY)
}

/// やりとり（handshake）の記録の中身。
fn handshake(record: &[u8]) -> Option<Reader<'_>> {
    let (head, body) = record.split_at_checked(RECORD_HEAD)?;
    (head[0] == HANDSHAKE).then_some(Reader(body))
}

/// 記録1つ（頭を含む）が名乗る名前。1つの記録に収まらない ClientHello も読まない。
pub fn server_name(record: &[u8]) -> Option<&str> {
    let mut message = handshake(record)?;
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

    /// 相手の答え。
    pub fn server_hello(random: [u8; 32]) -> Vec<u8> {
        let mut hello = vec![3, 3];
        hello.extend(random);
        hello.extend(block(1, &[9; 32]));
        hello.extend([0x13, 0x01, 0]);
        hello.extend(block(2, &extension(43, &[3, 4])));
        record(&[vec![2], block(3, &hello)].concat())
    }

    /// 選び直しの求め。
    pub fn retry() -> Vec<u8> {
        server_hello(super::RETRY)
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
        let mut other = whole.clone();
        other[0] = 2;
        assert_eq!(server_name(&record(&other)), None);
        // 欄の並びの後ろに余り（長さは合っている）。
        let mut long = [whole.as_slice(), &[0]].concat();
        long[3] += 1;
        assert_eq!(server_name(&record(&long)), None);
        // 記録の種類が違う。
        let mut sealed = good;
        sealed[0] = APPLICATION_DATA;
        assert_eq!(server_name(&sealed), None);
    }

    #[test]
    fn only_the_special_random_asks_again() {
        assert_eq!(asks_again(&sample::retry()), Some(true));
        assert_eq!(asks_again(&sample::server_hello([7; 32])), Some(false));
        assert_eq!(asks_again(&hello("a.example")), None);
        // 乱数の途中で切れた記録も、種類の違う記録も読まない。
        let whole = sample::retry();
        for cut in 0..RECORD_HEAD + 38 {
            assert_eq!(asks_again(&whole[..cut]), None, "{cut}");
        }
        let mut other = whole;
        other[0] = ALERT;
        assert_eq!(asks_again(&other), None);
    }

    #[test]
    fn only_a_tls_record_has_a_size() {
        assert_eq!(record_size([22, 3, 1, 0x40, 0]), Some(5 + 16384));
        assert_eq!(record_size([20, 3, 3, 0, 1]), Some(6));
        assert_eq!(record_size([23, 3, 3, 0x41, 0]), Some(5 + 16640));
        for head in [
            [22, 3, 1, 0x40, 1],
            [22, 3, 1, 0, 0],
            [23, 3, 3, 0x41, 1],
            [19, 3, 3, 0, 9],
            [24, 3, 3, 0, 9],
            [22, 2, 0, 0, 9],
            *b"GET /",
        ] {
            assert_eq!(record_size(head), None, "{head:?}");
        }
    }
}
