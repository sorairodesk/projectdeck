//! 実行の「遅い」のしきい値と、遅かった実行の記録の保存（#1769）。

use deck_api::{
    AgentSession, ProjectId, Rev, SessionId, SlowRun, SlowRunThreshold, Timestamp, TrackId,
};

use crate::StoreError;

/// 今の版まで続いている「作業中」の並び。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkingRun {
    /// 並びの最初の版。
    pub first: Rev,
    /// 最初の版を記録した時刻。
    pub since: Timestamp,
}

/// 記録した実行のうち、まだ終わりを確かめていないもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSlowRun {
    pub track: TrackId,
    pub session: SessionId,
    pub running_since: Timestamp,
    /// 作業中の並びの最初の版。終わりはこれより後の版から探す。
    pub first: Rev,
}

pub trait SlowRunStore {
    /// 保存してある企画のしきい値。企画の ID の順。
    fn slow_run_thresholds(&self) -> Result<Vec<(ProjectId, SlowRunThreshold)>, StoreError>;
    /// 企画のしきい値を保存する。`None` は保存を消す。
    fn set_slow_run_threshold(
        &mut self,
        project: &ProjectId,
        threshold: Option<SlowRunThreshold>,
    ) -> Result<(), StoreError>;
    /// セッションの今の版が「作業中」なら、その並びの始まり。版の履歴はこの並びの分だけを読む。
    fn working_run(&self, session: &SessionId) -> Result<Option<WorkingRun>, StoreError>;
    /// `first` より後で、最初に「作業中」でなくなった版と、その記録の時刻。
    fn working_run_end(
        &self,
        session: &SessionId,
        first: Rev,
    ) -> Result<Option<(AgentSession, Timestamp)>, StoreError>;
    /// 遅かった実行を足す。同じ Track・セッション・始まりの記録があれば何もしない。
    fn record_slow_run(&mut self, run: &SlowRun, first: Rev) -> Result<(), StoreError>;
    fn open_slow_runs(&self) -> Result<Vec<OpenSlowRun>, StoreError>;
    /// 実行が終わったことを残す。終わった時刻が分からなければ `None` で、次からは確かめない。
    fn end_slow_run(
        &mut self,
        run: &OpenSlowRun,
        ended_at: Option<Timestamp>,
    ) -> Result<(), StoreError>;
    /// 記録。始まりの新しい順。`track` があれば、その Track の分だけ。
    fn slow_runs(&self, track: Option<&TrackId>) -> Result<Vec<SlowRun>, StoreError>;
}
