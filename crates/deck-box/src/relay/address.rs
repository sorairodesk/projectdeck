//! 名前を引いた結果のうち、つないでよいアドレスの見分け。

//!
//! 範囲で見分けるので、家や会社の機器が持つグローバルなアドレスは、IPv6 で、この PC と同じ /64 のものしか
//! 断れない（[`is_near`]）。同じ家の別の区切りの機器と、グローバルな IPv4 を持つ機器は通る。届くのは、一覧の
//! 名前の答えを偽れる相手がいるときだけ。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// インターネットの普通の相手か。PC 自身・LAN・Tailscale・予約の範囲は、どれも偽。
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        // v4 を写した v6 は、つなぐ先が中の v4 になる。
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| public_v6(v6), public_v4),
    }
}

/// この PC（`own`）自身か、同じ LAN の機器か。IPv6 の LAN は、ふつう /64 で区切る。
pub fn is_near(address: IpAddr, own: &[Ipv6Addr]) -> bool {
    let network = |v6: &Ipv6Addr| v6.to_bits() >> 64;
    matches!(address, IpAddr::V6(v6) if own.iter().any(|own| network(own) == network(&v6)))
}

/// この PC の IPv6 のアドレス。IPv6 を使わない PC では空。
pub fn own_v6() -> Vec<Ipv6Addr> {
    // 1行に1つで、先頭がアドレス（区切りのない16進）。
    let list = std::fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
    list.lines()
        .filter_map(|line| u128::from_str_radix(line.split(' ').next()?, 16).ok())
        .map(Ipv6Addr::from_bits)
        .collect()
}

/// 断る範囲（始まり、長さ）。
const V4: [(Ipv4Addr, u32); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    // CGNAT と Tailscale。
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    // マルチキャスト。
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    // 予約とブロードキャスト。
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

fn public_v4(address: Ipv4Addr) -> bool {
    !V4.iter()
        .any(|(start, length)| (address.to_bits() ^ start.to_bits()) >> (32 - length) == 0)
}

/// 割り当て済みの範囲（2000::/3）だけを通す。`::1`・`fc00::/7`・`fe80::/10`・`ff00::/8` のほか、v4 を中に
/// 持つ書き方（`::/96`、NAT64 の `64:ff9b::/96`）も、この外なので断る。
fn public_v6(address: Ipv6Addr) -> bool {
    let part = address.segments();
    part[0] >> 13 == 1
        // 取り決め用（Teredo を含む）と、説明用。
        && !(part[0] == 0x2001 && (part[1] < 0x0200 || part[1] == 0x0db8))
        // 6to4 は、中に v4 を持つ。
        && part[0] != 0x2002
        && !(part[0] == 0x3fff && part[1] < 0x1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(addresses: &str, public: bool) {
        for address in addresses.split_whitespace() {
            assert_eq!(is_public(address.parse().unwrap()), public, "{address}");
        }
    }

    #[test]
    fn inner_and_reserved_addresses_are_refused_to_their_edges() {
        all(
            "0.0.0.0 0.255.255.255 10.0.0.0 10.255.255.255 100.64.0.0 100.127.255.255 127.0.0.1 127.255.255.255 \
             169.254.0.0 169.254.169.254 172.16.0.0 172.31.255.255 192.168.0.0 192.168.255.255 224.0.0.1 \
             239.255.255.255 240.0.0.1 255.255.255.255 192.0.0.1 192.0.2.1 192.88.99.1 198.18.0.1 198.19.255.255 \
             198.51.100.1 203.0.113.1",
            false,
        );
        all(
            "1.1.1.1 9.255.255.255 11.0.0.0 100.63.255.255 100.128.0.0 126.255.255.255 128.0.0.0 169.253.255.255 \
             169.255.0.0 172.15.255.255 172.32.0.0 192.167.255.255 192.169.0.0 223.255.255.255",
            true,
        );
    }

    #[test]
    fn the_same_holds_for_v6_and_for_v4_inside_it() {
        all(
            ":: ::1 fc00::1 fdff::1 fd7a:115c:a1e0::1 fe80::1 febf::1 fec0::1 ff02::1 ::ffff:127.0.0.1 ::ffff:10.0.0.1 \
             ::ffff:100.100.1.1 ::127.0.0.1 64:ff9b::7f00:1 64:ff9b:1::1 100::1 2002:7f00:1:: 2001::1 2001:db8::1 \
             3fff::1 4000::1",
            false,
        );
        all(
            "2606:4700::1111 2001:4860:4860::8888 2a00::1 ::ffff:1.1.1.1",
            true,
        );
    }

    #[test]
    fn the_same_network_as_this_machine_is_near() {
        let own = ["2400:1:2:3::5".parse().unwrap()];
        let near = |a: &str| is_near(a.parse().unwrap(), &own);
        assert!(near("2400:1:2:3::5"));
        assert!(near("2400:1:2:3:ffff::1"));
        assert!(!near("2400:1:2:4::5"));
        assert!(!near("1.1.1.1"));
    }

    #[test]
    fn the_addresses_of_this_machine_are_read() {
        // IPv6 を使わない PC では試せない。
        if std::net::UdpSocket::bind("[::1]:0").is_ok() {
            assert!(own_v6().contains(&Ipv6Addr::LOCALHOST));
        }
    }
}
