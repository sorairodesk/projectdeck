//! 作業用のセッションを、どのホストで起こすか。
//!
//! 企画の作業の PC とデータの PC をどちらも決めていない（`auto`）とき、Deck はホストごとの空き
//! （[`deck_api::HostCapacity`]）を見て、新しい作業用のセッションを起こすホストを選ぶ。
//!
//! - 作業フォルダを置くディスクの空きが [`MIN_FREE_DISK_MIB`] を割るホストには置かない。
//! - 動いている作業用のセッションが上限（設定の `max_work_sessions`、既定 [`DEFAULT_MAX_WORK_SESSIONS`]）
//!   に届いたホストには置かない。
//! - SSH でつながらなかった端末には置かない。
//! - 設定の `placement` が `explicit` の端末は、候補に入れない（`host` で選んだときだけ置く）。
//! - 残ったホストのうち、上限に対して空いているホストを先に、同じだけ空いていれば同じ作業を前に動かした
//!   ホスト（作業フォルダがそこにある）、CPU が空いているホスト、設定の順（端末、サービスの PC）で選ぶ。
//!
//! 空きがまだ測れていないホストは、空いているものとして扱う（測れるまで起動を止めないため）。

use deck_api::{HostCapacity, HostId};

/// ホストごとの、同時に動かす作業用のセッションの数の既定の上限。
pub const DEFAULT_MAX_WORK_SESSIONS: u32 = 4;

/// 作業フォルダを置くディスクに、これより空きがないホストには新しい作業を置かない（10 GiB）。
pub const MIN_FREE_DISK_MIB: u32 = 10 * 1024;

/// 選ぶ候補のホスト1つ。
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub host: HostId,
    /// サービスの PC。つながらないことはないので、[`Refusal::Unreachable`] にしない。
    pub service: bool,
    /// 測った空き。まだなければ `None`。
    pub capacity: Option<&'a HostCapacity>,
    /// 同時に動かす作業用のセッションの上限。
    pub limit: u32,
}

/// そのホストに新しい作業を置かないわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// 直近の測定で SSH でつながらなかった。
    Unreachable,
    /// 作業フォルダのディスクの空きが下限を割っている。
    LowDisk { free_mib: u32 },
    /// 作業用のセッションが上限に届いている。
    Full { sessions: u32, limit: u32 },
    /// 端末の `placement` が `explicit` で、`host` を省いた作業は置かない。
    Explicit,
}

impl Refusal {
    /// 人と bot が読む説明。
    pub fn describe(&self) -> String {
        match self {
            Refusal::Unreachable => "SSH でつながらない".into(),
            Refusal::LowDisk { free_mib } => format!(
                "作業フォルダのディスクの空きが {:.1} GiB しかない（{} GiB を割ると置かない）",
                *free_mib as f64 / 1024.0,
                MIN_FREE_DISK_MIB / 1024
            ),
            Refusal::Explicit => "placement が explicit なので、host で選んだときだけ置く".into(),
            Refusal::Full { sessions, limit } => {
                format!(
                    "作業用のセッションが上限の {limit} 件に届いている（動いているのは {sessions} 件）"
                )
            }
        }
    }
}

/// そのホストに新しい作業を置けないなら、そのわけ。
pub fn refusal(candidate: &Candidate) -> Option<Refusal> {
    let capacity = candidate.capacity?;
    if !candidate.service && !capacity.reachable && capacity.error.is_some() {
        return Some(Refusal::Unreachable);
    }
    if let Some(disk) = &capacity.disk
        && disk.free_mib < MIN_FREE_DISK_MIB
    {
        return Some(Refusal::LowDisk {
            free_mib: disk.free_mib,
        });
    }
    if capacity.work_sessions >= candidate.limit {
        return Some(Refusal::Full {
            sessions: capacity.work_sessions,
            limit: candidate.limit,
        });
    }
    None
}

/// 選ぶ順の鍵（小さいほど先）：上限に対する混み具合、前に動かしたホストの順、CPU、候補の順。
type RankKey = (u32, usize, u32, usize);

/// 候補（優先の順）から1つ選ぶ。どれも置けなければ、ホストごとのわけを返す。
pub fn choose(
    candidates: &[Candidate],
    prefer: &[HostId],
) -> Result<HostId, Vec<(HostId, Refusal)>> {
    let mut refused = Vec::new();
    let mut best: Option<(RankKey, &HostId)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if let Some(why) = refusal(candidate) {
            refused.push((candidate.host.clone(), why));
            continue;
        }
        let sessions = candidate.capacity.map_or(0, |c| c.work_sessions);
        let key = (
            (sessions * 1000).checked_div(candidate.limit).unwrap_or(0),
            prefer
                .iter()
                .position(|host| host == &candidate.host)
                .unwrap_or(usize::MAX),
            cpu_permille(candidate.capacity),
            index,
        );
        if best.as_ref().is_none_or(|(best, _)| key < *best) {
            best = Some((key, &candidate.host));
        }
    }
    best.map(|(_, host)| host.clone()).ok_or(refused)
}

/// CPU の使い方（千分率）。使用率がなければ load average をコアの数で割る。分からなければ 0。
fn cpu_permille(capacity: Option<&HostCapacity>) -> u32 {
    let Some(cpu) = capacity.and_then(|c| c.cpu.as_ref()) else {
        return 0;
    };
    cpu.used_permille
        .or_else(|| {
            let load = cpu.load_1m_centi?;
            (load * 10).checked_div(cpu.cores)
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{HostCpuLoad, HostDiskFree};

    fn measured(host: &str, sessions: u32, free_gib: u32, cpu: u32) -> HostCapacity {
        HostCapacity {
            host: HostId(host.into()),
            name: host.into(),
            service: false,
            measured_at: None,
            reachable: true,
            cpu: Some(HostCpuLoad {
                cores: 8,
                used_permille: Some(cpu),
                load_1m_centi: None,
            }),
            disk: Some(HostDiskFree {
                mount: "/".into(),
                total_mib: 500 * 1024,
                free_mib: free_gib * 1024,
            }),
            work_sessions: sessions,
            runner: None,
            error: None,
        }
    }

    fn candidate(capacity: &HostCapacity) -> Candidate<'_> {
        Candidate {
            host: capacity.host.clone(),
            service: capacity.service,
            capacity: Some(capacity),
            limit: 4,
        }
    }

    #[test]
    fn picks_the_host_with_room_and_keeps_the_order_on_a_tie() {
        let mac = measured("mac", 1, 100, 100);
        let server = measured("server", 1, 100, 100);
        let busy = measured("server", 3, 100, 100);
        let order = |list: &[&HostCapacity]| {
            let list: Vec<_> = list.iter().map(|c| candidate(c)).collect();
            choose(&list, &[]).unwrap().0
        };
        assert_eq!(order(&[&mac, &server]), "mac");
        assert_eq!(order(&[&mac, &busy]), "mac");
        let idle = measured("server", 0, 100, 100);
        assert_eq!(order(&[&mac, &idle]), "server");
        let hot = measured("server", 1, 100, 900);
        assert_eq!(order(&[&hot, &mac]), "mac");
    }

    #[test]
    fn skips_low_disk_full_and_unreachable_hosts() {
        let low = measured("mac", 0, 5, 0);
        let full = measured("server", 4, 100, 0);
        let mut gone = measured("pc", 0, 100, 0);
        gone.reachable = false;
        gone.error = Some("SSH でつながらない".into());
        let list = [candidate(&low), candidate(&full), candidate(&gone)];
        let refused = choose(&list, &[]).unwrap_err();
        assert_eq!(
            refused,
            vec![
                (
                    HostId("mac".into()),
                    Refusal::LowDisk { free_mib: 5 * 1024 }
                ),
                (
                    HostId("server".into()),
                    Refusal::Full {
                        sessions: 4,
                        limit: 4
                    }
                ),
                (HostId("pc".into()), Refusal::Unreachable),
            ]
        );
        assert!(
            Refusal::LowDisk { free_mib: 5 * 1024 }
                .describe()
                .contains("5.0 GiB")
        );
    }

    #[test]
    fn prefers_the_host_that_already_has_the_work_and_trusts_unmeasured_hosts() {
        let mac = measured("mac", 1, 100, 0);
        let server = measured("server", 1, 100, 500);
        let list = [candidate(&mac), candidate(&server)];
        let prefer = [HostId("server".into())];
        assert_eq!(choose(&list, &prefer).unwrap().0, "server");
        // 前のホストが混んでいれば、空いているほうを選ぶ。
        let busy = measured("server", 3, 100, 0);
        let list = [candidate(&mac), candidate(&busy)];
        assert_eq!(choose(&list, &prefer).unwrap().0, "mac");

        let unknown = Candidate {
            host: HostId("new".into()),
            service: false,
            capacity: None,
            limit: 4,
        };
        assert_eq!(choose(&[unknown], &[]).unwrap().0, "new");
    }
}
