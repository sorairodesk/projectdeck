//! 作業用のセッションを、どのホストで起こすか。
//!
//! 企画の作業の PC とデータの PC をどちらも決めていない（`auto`）とき、Deck はホストごとの空き
//! （[`deck_api::HostCapacity`]）を見て、新しい作業用のセッションを起こすホストを選ぶ。
//!
//! - 作業フォルダを置くディスクの空きが [`MIN_FREE_DISK_MIB`] を割るホストには置かない。
//! - 枠を使っている作業用のセッションが、設定の `max_work_sessions` に届いたホストには置かない。書いて
//!   いないホストは、メモリを読めるなら件数では止めない。枠を使うのは動いているものだけ（`service/work_slots.rs`）。
//! - 機械が重いホストには、軽くなるまで置かない（[`Refusal::LowMemory`]・[`Refusal::Load`]・
//!   [`Refusal::Starting`]）。測れたのにメモリだけ読めないホスト（SSH で測る macOS）は、件数の既定
//!   （[`UNKNOWN_MEMORY_SESSIONS`]）で代わりに見る（[`Refusal::UnknownMemory`]）。GNU make の `-l` と同じく、止めるのは新しい開始だけで、枠を使っている
//!   作業が1つもなければ、重さでは断らない（いつまでも始まらないのを避ける）。
//! - SSH でつながらなかった端末には置かない。
//! - 設定の `placement` が `explicit` の端末は、候補に入れない（`host` で選んだときだけ置く）。
//! - 残ったホストのうち、枠が空いているホストを先に、同じだけ空いていれば同じ作業を前に動かした
//!   ホスト（作業フォルダがそこにある）、CPU が空いているホスト、設定の順（端末、サービスの PC）で選ぶ。
//!
//! 企画で PC を決めていれば場所は選ばないが、件数と重さの決まりは同じように見る（[`busy`]）。
//!
//! 空きがまだ測れていないホストは、空いているものとして扱う（測れるまで起動を止めないため）。ただし、
//! 続けて始める数（[`Refusal::Starting`]）だけは測れていなくても見る。再起動の直後に、待っていた作業が
//! 一度に全部始まらないようにするため。

use deck_api::{HostCapacity, HostId, WorkHostChoice};

/// 作業フォルダを置くディスクに、これより空きがないホストには新しい作業を置かない（10 GiB）。
pub const MIN_FREE_DISK_MIB: u32 = 10 * 1024;

/// 新しい作業を始めたあとも残しておくメモリ（2 GiB）。
pub const MIN_FREE_MEMORY_MIB: u32 = 2 * 1024;

/// 作業1件が使うと見込むメモリ（1 GiB）。`claude` 1つは数百 MiB で、ビルドや試験の分を足して見る。
pub const WORK_MEMORY_MIB: u32 = 1024;

/// load average（1分）が、コア1つあたりこれに届いたら新しい作業を待たせる（百分の一単位。2.00）。
pub const MAX_LOAD_CENTI_PER_CORE: u32 = 200;

/// コアの数が少ないか分からないホストで、直前の2分に続けて始めてよい件数。
const MIN_STARTING: u32 = 2;

/// メモリを読めないホストで、`max_work_sessions` を書いていないときに同時に動かす件数。
pub const UNKNOWN_MEMORY_SESSIONS: u32 = 4;

/// 混み具合を比べるときの、上限もコアの数も分からないホストの件数。
const UNKNOWN_ROOM: u32 = 4;

/// 新しい作業を始めるのがだれか。
#[derive(Debug, Clone, Copy)]
pub enum AskedBy<'a> {
    /// 利用者が画面から始める。重さでは断らない（1件ずつ押すので増えすぎず、急ぐかは利用者が決める）。
    /// 件数の上限（`max_work_sessions`）とディスクは見る。
    User,
    /// bot か Deck が始める。`host` を選んでいれば、そのホスト。
    Bot(Option<&'a WorkHostChoice>),
}

/// 選ぶ候補のホスト1つ。
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub host: HostId,
    /// サービスの PC。つながらないことはないので、[`Refusal::Unreachable`] にしない。
    pub service: bool,
    /// 測った空き。まだなければ `None`。
    pub capacity: Option<&'a HostCapacity>,
    /// 同時に動かす作業用のセッションの上限（設定の `max_work_sessions`）。`None` なら、メモリを読めないときだけ
    /// [`UNKNOWN_MEMORY_SESSIONS`] で待たせる。
    pub limit: Option<u32>,
    /// すぐ使えるメモリ（MiB）。測れていなければ `None`。
    pub free_memory_mib: Option<u32>,
    /// 始めたばかりで、測った値にまだ重さが出ていない作業の数。
    pub starting: u32,
    /// 重くても待たせない（[`AskedBy::User`]）。
    pub ignore_weight: bool,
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
    /// すぐ使えるメモリが足りない。
    LowMemory { free_mib: u32, need_mib: u32 },
    /// メモリを読めないホストで、作業用のセッションが件数の既定に届いている。
    UnknownMemory { sessions: u32 },
    /// load average が高い。
    Load { load_centi: u32, cores: u32 },
    /// 作業を続けて始めたところで、重さがまだ測った値に出ていない。
    Starting { starting: u32 },
    /// 端末の `placement` が `explicit` で、`host` を省いた作業は置かない。
    Explicit,
}

impl Refusal {
    /// 動いている作業が終わるか軽くなれば、そのまま始められるわけ。待ち行列に入れてよい。
    pub fn passes(&self) -> bool {
        matches!(
            self,
            Refusal::Full { .. }
                | Refusal::LowMemory { .. }
                | Refusal::UnknownMemory { .. }
                | Refusal::Load { .. }
                | Refusal::Starting { .. }
        )
    }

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
            Refusal::LowMemory { free_mib, need_mib } => format!(
                "空きメモリが {:.1} GiB で、始めるのに要る {:.1} GiB に足りない",
                f64::from(*free_mib) / 1024.0,
                f64::from(*need_mib) / 1024.0
            ),
            Refusal::UnknownMemory { sessions } => format!(
                "空きメモリを読めないホストなので、作業用のセッションは {UNKNOWN_MEMORY_SESSIONS} 件までにする\
                 （動いているのは {sessions} 件。変えるときは max_work_sessions を書く）"
            ),
            Refusal::Load { load_centi, cores } => format!(
                "load average が {:.1} で高い（{cores} コア）",
                f64::from(*load_centi) / 100.0
            ),
            Refusal::Starting { starting } => {
                format!("この2分に {starting} 件始めたところなので、重さが測れるまで待つ")
            }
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
    if unreachable(candidate) {
        return Some(Refusal::Unreachable);
    }
    if let Some(disk) = candidate.capacity.and_then(|c| c.disk.as_ref())
        && disk.free_mib < MIN_FREE_DISK_MIB
    {
        return Some(Refusal::LowDisk {
            free_mib: disk.free_mib,
        });
    }
    busy(candidate)
}

/// 直近の測定で、SSH でつながらなかった端末か。
pub fn unreachable(candidate: &Candidate) -> bool {
    !candidate.service
        && candidate
            .capacity
            .is_some_and(|c| !c.reachable && c.error.is_some())
}

/// 混んでいて新しい作業を待たせるわけ。どれも待てば解ける（[`Refusal::passes`]）。
pub fn busy(candidate: &Candidate) -> Option<Refusal> {
    let sessions = candidate.capacity.map_or(0, |c| c.work_sessions);
    if let Some(limit) = candidate.limit
        && sessions >= limit
    {
        return Some(Refusal::Full { sessions, limit });
    }
    if candidate.ignore_weight {
        return None;
    }
    // 何も動いていなければ、重さは作業のせいではないので、待っても軽くならない。
    if sessions == 0 && candidate.starting == 0 {
        return None;
    }
    too_heavy(candidate)
}

/// 件数の上限を書いていないホストで、メモリの代わりに見る件数。まだ一度も測れていないホストは、メモリを
/// 読めないとは限らないので見ない。
fn memory_substitute(candidate: &Candidate) -> Option<u32> {
    let measured = candidate.capacity.is_some_and(|c| c.measured_at.is_some());
    (measured && candidate.free_memory_mib.is_none() && candidate.limit.is_none())
        .then_some(UNKNOWN_MEMORY_SESSIONS)
}

/// 機械が重くて、新しい作業を待たせるわけ。
fn too_heavy(candidate: &Candidate) -> Option<Refusal> {
    let sessions = candidate.capacity.map_or(0, |c| c.work_sessions);
    if memory_substitute(candidate).is_some_and(|limit| sessions >= limit) {
        return Some(Refusal::UnknownMemory { sessions });
    }
    let starting = candidate.starting;
    // 始めたばかりの作業の分は、まだ空きメモリから減っていないと見る。
    let need_mib = WORK_MEMORY_MIB
        .saturating_mul(starting.saturating_add(1))
        .saturating_add(MIN_FREE_MEMORY_MIB);
    if let Some(free_mib) = candidate.free_memory_mib
        && free_mib < need_mib
    {
        return Some(Refusal::LowMemory { free_mib, need_mib });
    }
    let cpu = candidate.capacity.and_then(|c| c.cpu.as_ref());
    if let Some(cpu) = cpu
        && let Some(load_centi) = cpu.load_1m_centi
        && load_centi >= cpu.cores.saturating_mul(MAX_LOAD_CENTI_PER_CORE)
    {
        return Some(Refusal::Load {
            load_centi,
            cores: cpu.cores,
        });
    }
    // まだ測れていなくても見る。
    let at_once = cpu.map_or(MIN_STARTING, |cpu| (cpu.cores / 2).max(MIN_STARTING));
    (starting >= at_once).then_some(Refusal::Starting { starting })
}

/// 選ぶ順の鍵（小さいほど先）：上限（なければコアの数）に対する混み具合、前に動かしたホストの順、CPU、候補の順。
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
        let cores = candidate.capacity.and_then(|c| c.cpu.as_ref());
        let room = candidate
            .limit
            .or_else(|| memory_substitute(candidate))
            .or(cores.map(|cpu| cpu.cores))
            .unwrap_or(UNKNOWN_ROOM);
        let key = (
            (sessions * 1000).checked_div(room).unwrap_or(0),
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
            limit: Some(4),
            free_memory_mib: None,
            starting: 0,
            ignore_weight: false,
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
            limit: Some(4),
            free_memory_mib: None,
            starting: 0,
            ignore_weight: false,
        };
        assert_eq!(choose(&[unknown], &[]).unwrap().0, "new");
    }

    /// メモリを読めないホスト（SSH で測る macOS）は、上限を書いていなければ4件まで。
    #[test]
    fn a_host_whose_memory_cannot_be_read_holds_new_work_by_count() {
        let mac = |sessions| HostCapacity {
            measured_at: deck_api::Timestamp::from_unix_secs(1_796_117_400),
            ..measured("mac", sessions, 100, 0)
        };
        let open = |capacity: &HostCapacity, limit, ignore_weight| {
            refusal(&Candidate {
                limit,
                ignore_weight,
                ..candidate(capacity)
            })
        };
        assert_eq!(open(&mac(3), None, false), None);
        let why = open(&mac(4), None, false).unwrap();
        assert_eq!(why, Refusal::UnknownMemory { sessions: 4 });
        assert!(why.passes() && why.describe().contains("4 件まで"));
        // 上限を書いていれば、それだけを見る。利用者が始めるときは断らない。
        assert_eq!(open(&mac(4), Some(6), false), None);
        assert_eq!(open(&mac(4), None, true), None);
        // まだ測れていないホストには当てない。
        let unmeasured = measured("mac", 4, 100, 0);
        assert_eq!(open(&unmeasured, None, false), None);
        // 混み具合も4件に対して比べる：8コアの Mac の2件より、8コアの PC の3件が空いている。
        let pc = measured("pc", 3, 100, 0);
        let (mac, list) = (mac(2), |mac, pc| {
            [
                Candidate { limit: None, ..mac },
                Candidate {
                    limit: None,
                    free_memory_mib: Some(64 * 1024),
                    ..pc
                },
            ]
        });
        let chosen = choose(&list(candidate(&mac), candidate(&pc)), &[]);
        assert_eq!(chosen.unwrap().0, "pc");
    }

    #[test]
    fn without_a_limit_only_the_weight_of_the_host_holds_new_work() {
        let mut host = measured("server", 30, 100, 500);
        let open = |capacity: &HostCapacity, free_mib: u32, starting: u32| {
            refusal(&Candidate {
                limit: None,
                free_memory_mib: Some(free_mib),
                starting,
                ..candidate(capacity)
            })
        };
        assert_eq!(open(&host, 3 * 1024, 0), None, "件数では止めない");
        assert_eq!(
            open(&host, 3 * 1024 - 1, 0),
            Some(Refusal::LowMemory {
                free_mib: 3 * 1024 - 1,
                need_mib: 3 * 1024
            })
        );
        // 始めたばかりの2件の分も見込む。
        assert_eq!(open(&host, 5 * 1024, 2), None);
        assert!(matches!(
            open(&host, 5 * 1024 - 1, 2),
            Some(Refusal::LowMemory { need_mib, .. }) if need_mib == 5 * 1024
        ));
        // 8コアなら、2分に4件まで。
        assert_eq!(
            open(&host, 64 * 1024, 4),
            Some(Refusal::Starting { starting: 4 })
        );
        host.cpu.as_mut().unwrap().load_1m_centi = Some(1_599);
        assert_eq!(open(&host, 64 * 1024, 0), None);
        host.cpu.as_mut().unwrap().load_1m_centi = Some(1_600);
        // 利用者が始めるときは、重さでは断らない。
        let by_user = Candidate {
            limit: None,
            ignore_weight: true,
            ..candidate(&host)
        };
        assert_eq!(refusal(&by_user), None);
        let load = open(&host, 64 * 1024, 0).unwrap();
        assert!(load.passes() && load.describe().contains("16.0"));
        // コアの数もメモリも測れていないホストは、2分に2件まで。
        let unknown = |starting| {
            refusal(&Candidate {
                host: HostId("new".into()),
                service: true,
                capacity: None,
                limit: None,
                free_memory_mib: None,
                starting,
                ignore_weight: false,
            })
        };
        assert_eq!(unknown(1), None);
        assert_eq!(unknown(2), Some(Refusal::Starting { starting: 2 }));
        // 何も動いていなければ、重さでは断らない。ディスクの不足は断る。
        host.work_sessions = 0;
        assert_eq!(open(&host, 100, 0), None);
        host.disk.as_mut().unwrap().free_mib = 1;
        let disk = open(&host, 64 * 1024, 0).unwrap();
        assert!(!disk.passes(), "待っても空かないので、待ち行列に入れない");
    }
}
