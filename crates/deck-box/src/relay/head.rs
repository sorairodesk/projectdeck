//! 中継への最初の要求（`CONNECT 名前:番号 HTTP/1.x`）の読み。

use std::net::Ipv4Addr;

/// 要求の頭の長さの上限。
pub const MAX_HEAD: usize = 8 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Bad {
    /// 読めない。
    Request,
    /// `CONNECT` ではない。
    Method,
    /// 名前の形ではない（IP など）。
    Name,
}

/// 頭の終わり（空行の次）の位置。
pub fn end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// つなぎ先の名前（小文字）と番号。2行目からの見出しは使わない。
pub fn target(head: &[u8]) -> Result<(String, u16), Bad> {
    let line = head.windows(2).position(|w| w == b"\r\n");
    let line = line.and_then(|end| str::from_utf8(&head[..end]).ok());
    let line = line.ok_or(Bad::Request)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Bad::Request);
    };
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(Bad::Request);
    }
    if method != "CONNECT" {
        return Err(Bad::Method);
    }
    let (name, port) = target.rsplit_once(':').ok_or(Bad::Request)?;
    // `+443` も数として読めるので、数字だけに限る。
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Bad::Request);
    }
    let port = port.parse().map_err(|_| Bad::Request)?;
    let name = name.to_ascii_lowercase();
    if is_name(&name) {
        Ok((name, port))
    } else {
        Err(Bad::Name)
    }
}

/// 小文字の普通の名前か。IP は、`127.1` や `0x7f.1`、`2130706433` のような書き方も含めて偽。
fn is_name(name: &str) -> bool {
    let plain = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    name.len() <= 253
        && name.split('.').all(plain)
        // IP の書き方は、どれも最後の区切りが数字で始まる。
        && name.rsplit('.').next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_lowercase()))
        && name.parse::<Ipv4Addr>().is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_connect_is_read() {
        let ok = |line: &str| target(format!("{line}\r\nHost: other\r\n\r\n").as_bytes());
        assert_eq!(
            ok("CONNECT ChatGPT.com:443 HTTP/1.1"),
            Ok(("chatgpt.com".into(), 443))
        );
        assert_eq!(
            ok("CONNECT a-1.example:8443 HTTP/1.0"),
            Ok(("a-1.example".into(), 8443))
        );
        for line in [
            "",
            "CONNECT",
            "CONNECT a.example:443",
            "CONNECT a.example HTTP/1.1",
            "CONNECT a.example: HTTP/1.1",
            "CONNECT a.example:+443 HTTP/1.1",
            "CONNECT a.example:65979 HTTP/1.1",
            "CONNECT a.example:443 HTTP/2",
            "CONNECT  a.example:443 HTTP/1.1",
            "CONNECT a.example:443 HTTP/1.1 x",
            " CONNECT a.example:443 HTTP/1.1",
            "CONNECT a.example:443\tHTTP/1.1",
            "CONNECT a.example:443 HTTP/1.1\nx",
            "CONNECT a.example:443 HTTP/1.1\rx",
        ] {
            assert_eq!(ok(line), Err(Bad::Request), "{line:?}");
        }
        assert_eq!(
            target(b"CONNECT \xff:443 HTTP/1.1\r\n\r\n"),
            Err(Bad::Request)
        );
        for line in [
            "GET http://a.example/ HTTP/1.1",
            "connect a.example:443 HTTP/1.1",
        ] {
            assert_eq!(ok(line), Err(Bad::Method), "{line:?}");
        }
    }

    #[test]
    fn addresses_are_not_names() {
        for name in [
            "127.0.0.1",
            "127.1",
            "2130706433",
            "0x7f000001",
            "0x7f.1",
            "a.0x7f",
            "[::1]",
            "::1",
            "1.1.1.1",
            "",
            ".",
            "a.example.",
            ".a.example",
            "a..example",
            "a_b.example",
            "a@b.example",
            "é.example",
            "a/b.example",
        ] {
            let head = format!("CONNECT {name}:443 HTTP/1.1\r\n\r\n");
            assert_eq!(target(head.as_bytes()), Err(Bad::Name), "{name:?}");
        }
        let long = format!("CONNECT {}:443 HTTP/1.1\r\n\r\n", "a".repeat(64));
        assert_eq!(target(long.as_bytes()), Err(Bad::Name));
    }

    #[test]
    fn the_head_ends_at_the_empty_line() {
        assert_eq!(end(b"A\r\n\r\nrest"), Some(5));
        assert_eq!(end(b"A\r\n\r"), None);
        assert_eq!(end(b"A\n\n"), None);
    }
}
