//! 開発の止まりの見張り（#386）。
//!
//! 開発が止まっても、だれも気づかないことがある（12/12 は 17:45 から翌 3:00 まで PR が1件も入らな
//! かった）。ここでは [`EVERY_SECS`] 秒おきに、止まった作業を見つけ、立て直せるものは立て直し、立て直せ
//! ないものは利用者の判断待ち（携帯にも通知が届く）で知らせる。Kubernetes のコントローラーの
//! reconcile のループのように、毎回いまの状態から決め直し、覚えるのは「いつ見つけたか・知らせたか」だけ
//! にする。覚えは dot の記憶のフォルダの `stall_watch.json` に残し、版の切り替えのあとも「1回まで」を
//! 守る（Deck の保存の形は変えない）。
//!
//! # 見つけるもの
//!
//! 1. **Todo の Track が始まらない**（作業の始まっていない Todo の Track、`todo_notice.rs`）。
//!    - dot が始められる企画：Todo の知らせから [`TODO_NUDGE_SECS`] 秒たっても始まらなければ、知らせを
//!      1回だけ送り直す。送り直してから [`TODO_STALL_SECS`] 秒たっても始まらなければ、利用者に知らせる。
//!      知らせのあとに dot が利用者に質問を開いていれば待ち、閉じたら知らせ直しから数え直す（#1705）。
//!      dot の作業が多い（`todo_notice::BUSY_LIMIT` 件以上動いている）間は、待っているだけなので数えない。
//!    - dot が始められない企画（dot がいない、作業の開始に承認が要り「使っていいよ」も OFF）：Track が
//!      最後に変わってから [`UNSTARTABLE_SECS`] 秒たったら、利用者に知らせる。
//! 2. **作業セッションが失敗で終わったまま**：Todo か作業中の列の Track で、終わっていない作業セッションも、
//!    Deck が始めるのを待つ作業（`start_queue.rs`）もなく、紐づいた作業セッションが失敗（`Failed`）で終わっているもの。失敗で終わったセッションは
//!    続きから再開できない（`revive.rs`）ので、dot に新しく始め直すよう知らせる。失敗から
//!    [`FAILED_NOTICE_SECS`] 秒たっても始め直されていなければ dot に1回知らせ、知らせてから
//!    [`FAILED_STALL_SECS`] 秒たっても始め直されなければ、利用者に知らせる。知らせたあとに dot が利用者に質問を
//!    開いていれば待ち、閉じたら、そこから数える（#1747）。dot のいない企画は、すぐ利用者
//!    に知らせる。失敗から [`FAILED_LOOKBACK_SECS`] 秒より前のものは見ない（昔の失敗をまとめて掘り
//!    起こさないため）。
//! 3. **PR が CI 緑のまま止まっている**：しまっていない、Done でない Track の PR（つないだ PR と、つないだ
//!    Issue の作業の PR）で、CI が通ったまま同じ head で Open なら [`PR_STALL_SECS`] 秒、Draft なら
//!    [`DRAFT_STALL_SECS`] 秒たったもの。作業の続きが順番待ち（`start_queue.rs`）にある Track の Draft は、始まって
//!    から数える（#1594）。merge は利用者か自動マージかキューの判断なので、Deck は書き込ま
//!    ずに利用者に知らせる。
//! 4. **作業中の Track の取り残し**（#49）：しまっていない作業中の列の Track で、次のどれにも当たらない
//!    もの。紐づいたセッションが動いている（ターンの途中、起こす順番待ち、権限や入力の待ち）か、Deck の外で
//!    使われていて終わっていない。開いた PR があり、CI・レビュー・キューのどれかを待っている（CI が落ちた
//!    PR は待っていない。ただし CI の直しを止めた PR（`fix_loop.rs`）は、利用者の決めを待っている。状態の
//!    読めない PR は待っているものとする）。前の Track か区画の順番を待っている
//!    （`auto_start` を始める前、前の Track が終わっていない）。ホストの空きか Claude の利用枠の戻りを待って
//!    いて、Deck が始める（`start_queue.rs`）。Track の作業かセッションについて、利用者の
//!    答えを待つ判断待ちが開いている。クラウドで作業している。失敗で終わったセッションの止まり（上の 2）で
//!    見ている。本番の入れ替えなどで作業セッションが止まっても、Track は作業中のまま残り、だれも知らせない
//!    ため。
//!    - [`LEFT_NOTICE_SECS`] 秒続いた Track は、看板のカードの Agent の札を赤い「作業中だが、作業が
//!      動いていない」にする（[`StallWatch::left_behind`] を見張りのたびに `Service::left_tracks` に置き、
//!      カードを作る側が読む。見張りの覚えを直接読むと、ロックの順が逆になるため）。
//!    - [`LEFT_NOTICE_SECS`] 秒続いたら dot に1回知らせる。再開できるセッションがあれば
//!      `send_to_session`、なければ `start_track_session`、PR が merge 済み（close だけの PR は作り直す
//!      ことがあるので数えない）なら Done の候補として確かめるよう書く。知らせてから [`LEFT_STALL_SECS`]
//!      秒たっても動かなければ、利用者に知らせる。dot が再開して動いたあと、また止まったときも、知らせ直さ
//!      ずに利用者に知らせる（知らせた印は、Track が待つものを持つか、作業中の列を出るか、知らせてから
//!      [`LEFT_FORGET_SECS`] 秒より長く動くまで残す）。知らせたあとに dot が利用者に質問を開いていれば
//!      待ち、閉じたら、そこから [`LEFT_STALL_SECS`] 秒を数える（#1747）。
//!    - dot がいないか、作業の開始に承認が要り「使っていいよ」も OFF の企画は、[`LEFT_NOTICE_SECS`] 秒で
//!      利用者に知らせる。ただし Deck のセッションが1つも紐づいていない Track は、人が Deck の外で作業して
//!      いるものとして見ない。PR が merge 済みでも同じ。PR のない次の段を外で進めている Track と、終わった
//!      まま残った Track を、Deck の記録からは見分けられない。外の作業の途中で Done に動かすと、看板で終わりに
//!      なり、この Track を前の Track にして同じ区画で待つ作業が自動で始まる。知らせない害は、作業中の列に
//!      残り、それを待つ作業が始まらないことだけなので、知らせないほうを選ぶ（#1485）。
//!    - dot の作業が多い間は知らせない（時計は戻さない）。サービスを起動した最初の回に、知らせてから
//!      [`LEFT_STALL_SECS`] 秒より前の知らせは、dot に知らせ直す（止まっていた間に、dot が知らないまま
//!      利用者へ知らせないため）。前に利用者へ知らせてあれば、その間も解けたことにしない。
//!
//! 5. **サブエージェントの詰まり**（#98）：作業中の作業セッションと dot の中で、終わっていないサブエージェントが
//!    動かない、長すぎる、トークンを使いすぎている（`subagent_watch.rs`）。dot には知らせず、すぐ利用者に
//!    知らせる（止めると作業が失われるので、止めるかは利用者が決める）。サブエージェントが終われば解ける。
//! 6. **独立レビューの止まり**（#901）：今の head がレビューを通るまで、Deck は PR を merge させない。レビューが
//!    1時間たっても終わらない（読めない、順番待ち）PR と、止めたあとで Deck が読まない PR に変わったもの
//!    など（`merge_queue/stuck.rs`）を、利用者に知らせる。同じ PR を 3 では数えない。知らせが開いたままでも、
//!    並べていない PR が増えたら、閉じて出し直す（気づかないまま止まるのを避けるため。前の知らせから1時間は
//!    あける）。起動か再開のすぐあとで、定期の処理がまだ見ていない間は、解けたことにしない。
//! 7. **始めるのを待ち続けている作業**（#1594）：始める番の来た作業が、動かす端末につながらないか、企画の Claude
//!    アカウントを使えないまま、[`START_STALL_SECS`] 秒たっても始まらないもの。わけと時刻は、始めるのを待つ作業の
//!    控え（`start_waits.rs`）から読む。どちらも利用者しか直せないので、dot には知らせず利用者に知らせる。端末や
//!    アカウントを試す前に待たせるわけ（版の切り替えの準備、bot の停止、判断待ちが多い、企画の上限など）に変わって
//!    いる間は、直ったかが分からないので、時計を続け、解けたことにもしない。つながったと分かるわけ（ホストの混雑、
//!    利用枠など）か、まだ始める番でないわけに変わったら数え直す。アカウントを使えない判断待ち（#646）が開いて
//!    いる間は重ねて知らせず、閉じてから数える。
//! 8. **Track を上げるのを待つ PR**（#2209）：Track が Idea にあるので Deck が読まず、Todo に上げれば読み始める PR
//!    （`merge_queue/adoption.rs`）で、作業の手が止まって [`PR_STALL_SECS`] 秒たったもの。CI の結果によらず、わけと
//!    次の一手を利用者に知らせる。3 で知らせてあれば重ねず、数えるあいだは 3 では数えない。知らせが開いたままでも、
//!    増えた PR だけを別に知らせる（前の知らせは、動いている間も閉じない）。定期の処理がまだ見ていない間は、解けた
//!    ことにしない。
//! 9. **渡らずに残った発言の後ろで止まった Codex の会話**（#2175）：発言を Codex が断ったか、届いたか分からないまま、
//!    [`MESSAGE_STALL_SECS`] 秒たっても残っているもの。だれの発言が残っても、利用者が画面で片付けるまで後ろは
//!    渡らないので、dot には知らせず利用者に知らせる。直すか取り消すか、会話が終われば解ける。
//!
//! dot が止まっている（プロセスがない）ことは、別に見つけない。dot への知らせ（`queue_dot_result`）が
//! 止まった dot を起こすため。
//!
//! # 知らせ方と上限
//!
//! - 利用者への知らせは、企画と種類（上の 1〜9）ごとに1つの判断待ち（`Blocked`、期限なし、`hold`）に
//!   まとめる。同じ種類の判断待ちが開いている間は、新しく開かない（6 と 8 を除く）。
//! - 1つの止まりを利用者に知らせるのは1回まで。止まりが解けて（始まった、merge された、など）また
//!   止まれば、また知らせる。
//! - 開いている判断待ちに並べた止まりがすべて解けて、同じ種類の別の止まりだけが残っていれば、閉じて、残った
//!   止まりで開き直す（解けた Track のカードに印が残らないように。#798）。どの止まりを知らせたかは鍵
//!   （`reported`）で、どの判断待ちに並べたかは `listed` で見る。行の文は、題を変えただけでも変わるため。
//! - 企画から外したリポジトリ（企画ごと設定から外したものも）の PR は、もう取得しないので状態が古いまま
//!   変わらない。止まりに数えない。
//! - 解けたのではなく、止まりに数えなくなっただけ（外したリポジトリの PR、昔になった失敗）で閉じるときは、
//!   理由にそう書く。
//! - 覚えのファイルを失って起動したら、最初の回に、開いている判断待ちに並べた行から覚えを戻す
//!   （[`StallWatch::recall`]。同じ中身で閉じて鳴らし直さないため）。サブエージェント、独立レビュー、始めるのを待つ
//!   作業、渡らずに残った発言の分は戻さないので、続いていれば出し直す。
//! - 止まりがすべて解けたら、開いている判断待ちは失効させる（`superseded`）。dot の作業が多い間、
//!   失敗の時刻が読めない間、同じ head の CI が走り直している間、知らせた PR を Draft に戻した間、Draft の PR の
//!   作業が順番待ちにある間、失敗か取り残しを知らせたあとに dot が利用者へ質問を開いている間は、数えないが解けたことにもしない
//!   （行ったり来たりで判断待ちを開き直さないため）。
//! - Todo の知らせ直しは、実際に送られて（知らせた時刻が進んで）から数える。Todo の止まりで見ている
//!   Track は、作業セッションの止まりでは見ない（2重に知らせない）。
//! - dot に送り直す・知らせるのも、1つの Track・セッションに1回まで。
//! - dot が利用枠の戻りを待っている間（`limit_resume.rs`）も、dot の作業が多い間と同じく数えない。知らせは届いて
//!   いないかもしれないので、枠が戻ったら dot に知らせ直して、そこから数える（#1705）。
//! - bot の一時停止とドレインの間、サービスを止める途中は何もしない。その間とサービスが止まっていた間は、
//!   だれも進められないので、止まりの長さから除く（[`Idle`]。再開してすぐ、止めていた時間を「止まり」と
//!   知らせないため。#1703）。前に数えた分は残る。
//! - ハーネス（claude の起動・再開）には触らない。始め直しは dot が `start_track_session` で行う。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    AgentSession, AttentionId, AttentionItem, AttentionKind, AttentionResolution,
    AttentionResolved, AttentionStatus, BindingTarget, CiNoteKind, CiState, Column, DeckEvent,
    Freshness, GitHubItem, IssueNumber, Ownership, PrRef, PrReviewState, PrState, ProjectId,
    ProjectSummary, Provider, SessionId, SessionRole, SessionState, StartWait, TimeoutDefault,
    Timestamp, Track, TrackId, TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};

use deck_api::WorkSummary;
use serde::{Deserialize, Serialize};

use super::attention_stale::{is_open, unneeded};
use super::claude_account::ask_head;
use super::codex_wait::CODEX_IMPORT_NOTE;
use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::{same_repo, starts_without_approval};
use super::executor_guard::{cannot_resume, is_leaving};
use super::merge_queue::adoption::UnadoptedPrs;
use super::merge_queue::notices::repo_key;
use super::merge_queue::stuck::StuckPrs;
use super::moved::MovedMemo;
use super::quoted::quoted;
use super::restart_record::ended_by_restart;
use super::start_round::waits_auto;
use super::todo_notice::BUSY_LIMIT;
use super::{
    Service, dot_questions, is_ended, lock, measurement, subagent_watch, track_order, tracks,
};
use crate::coordinator::coordinator_id;

/// 見張りの間隔（5分）。定期の処理（10秒おき）から呼び、この間隔より詰めない。
pub(crate) const EVERY_SECS: i64 = 5 * 60;
/// Todo の知らせから、知らせ直すまで（30分）。
pub(crate) const TODO_NUDGE_SECS: i64 = 30 * 60;
/// 知らせ直してから、利用者に知らせるまで（30分）。
pub(crate) const TODO_STALL_SECS: i64 = 30 * 60;
/// dot が始められない Todo の Track を、利用者に知らせるまで（1時間）。
pub(crate) const UNSTARTABLE_SECS: i64 = 60 * 60;
/// 作業セッションが失敗で終わってから、dot に知らせるまで（10分）。
pub(crate) const FAILED_NOTICE_SECS: i64 = 10 * 60;
/// dot に知らせてから、利用者に知らせるまで（30分）。
pub(crate) const FAILED_STALL_SECS: i64 = 30 * 60;
/// これより前に失敗で終わったセッションは見ない（3日）。
pub(crate) const FAILED_LOOKBACK_SECS: i64 = 3 * 24 * 60 * 60;
/// Open の PR が CI 緑のまま止まっていると見なすまで（1時間）。
pub(crate) const PR_STALL_SECS: i64 = 60 * 60;
/// 独立レビューが終わらない PR を知らせるまで（1時間）。失敗したら10分おきに読み直すので、5回ほど続けて
/// 読めなかったころ。
pub(crate) const REVIEW_STALL_SECS: i64 = 60 * 60;
/// Draft の PR が CI 緑のまま止まっていると見なすまで（3時間）。
pub(crate) const DRAFT_STALL_SECS: i64 = 3 * 60 * 60;
/// 作業中の Track の取り残しを、dot に知らせるまで（30分）。
pub(crate) const LEFT_NOTICE_SECS: i64 = 30 * 60;
/// 取り残しを dot に知らせてから、利用者に知らせるまで（30分）。
pub(crate) const LEFT_STALL_SECS: i64 = 30 * 60;
/// 取り残しを dot に知らせたあと動き出した Track の、知らせた印を消すまで（3時間）。
pub(crate) const LEFT_FORGET_SECS: i64 = 3 * 60 * 60;
/// 端末につながらないか、アカウントを使えないまま始まらない作業を、利用者に知らせるまで（24時間）。
pub(crate) const START_STALL_SECS: i64 = 24 * 60 * 60;
/// 渡らずに残った発言の後ろで止まった Codex の会話を、利用者に知らせるまで（1時間）。
pub(crate) const MESSAGE_STALL_SECS: i64 = 60 * 60;
/// 見張れなかった間を覚えておく、そのあと見張った長さ（3日）。どの止まりも、これより短い時間で決まる。
const IDLE_KEEP_SECS: i64 = 3 * 24 * 60 * 60;
/// 覚えのファイルの版。2 で、PR の鍵に企画を入れ、`listed` には行の止まりが全部分かったものだけを残す
/// ようにした（[`StallWatch::upgrade`]）。
const FILE_VERSION: u32 = 2;
/// 1つの判断待ちに並べる止まりの数の上限。
const MAX_LINES: usize = 10;
/// 上限を超えて並べなかった止まりの行の頭（このあとに「N 件」が続く）。
const MORE: &str = "ほか ";

/// 止まりの見張りの判断待ちの ID の頭。
pub(crate) const STALL_PREFIX: &str = "stall:";

/// 止まりの種類。判断待ちは企画と種類ごとに1つ（[`StallKind::Idea`] は、増えるたびに1つ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StallKind {
    Todo,
    Session,
    Pr,
    Left,
    Subagent,
    Review,
    Start,
    Idea,
    Message,
}

impl StallKind {
    const ALL: [StallKind; 9] = [
        StallKind::Todo,
        StallKind::Session,
        StallKind::Pr,
        StallKind::Left,
        StallKind::Subagent,
        StallKind::Review,
        StallKind::Start,
        StallKind::Idea,
        StallKind::Message,
    ];

    fn name(self) -> &'static str {
        match self {
            StallKind::Todo => "todo",
            StallKind::Session => "session",
            StallKind::Pr => "pr",
            StallKind::Left => "left",
            StallKind::Subagent => "subagent",
            StallKind::Review => "review",
            StallKind::Start => "start",
            StallKind::Idea => "idea",
            StallKind::Message => "message",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            StallKind::Todo => "Todo の Track が始まっていません。",
            StallKind::Session => {
                "作業セッションが失敗で終わったまま、Track の作業が止まっています。"
            }
            StallKind::Pr => "CI が通ったまま merge されずに止まっている PR があります。",
            StallKind::Left => "作業中の列にあるのに、作業が動いていない Track があります。",
            StallKind::Subagent => {
                "セッションの中のサブエージェントが、止まっているか、長く動きすぎているか、トークンを使いすぎています。"
            }
            StallKind::Review => {
                "独立レビューかキューで止まったまま、merge へ進んでいない PR があります。レビューを待っている PR は、レビュー担当（claude）のログインと利用の上限を確かめるか、カードからキューに入れてください。"
            }
            StallKind::Start => {
                "始めるのを待ったまま、24時間たっても始まらない作業があります。直れば Deck が自動で始めます。"
            }
            StallKind::Idea => "Track が Idea にあるので、Deck が読まない PR があります。",
            StallKind::Message => {
                "Codex に渡らなかった発言が残っていて、後ろの発言も止まっている会話があります。"
            }
        }
    }

    /// 企画と種類の判断待ちの ID の頭（このあとに時刻が付く）。
    fn id_head(self, project: &ProjectId) -> String {
        format!("{STALL_PREFIX}{}:{}:", self.name(), project.0)
    }
}

/// 見つけた止まり1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stall {
    /// 同じ止まりを2回知らせないための鍵。
    key: String,
    project: ProjectId,
    kind: StallKind,
    /// 判断待ちに並べる1行。
    line: String,
    work: Option<WorkRef>,
    session: Option<SessionId>,
}

/// 見張りが見る、保存の外の条件。
pub(crate) struct Inputs<'a> {
    /// 企画ごとの、作業の始まっていない Todo の Track（`todo_notice.rs`）。
    pub(crate) todo: &'a BTreeMap<&'a ProjectId, Vec<&'a Track>>,
    /// Todo の知らせを送った Track と、その時刻。
    pub(crate) noticed: &'a BTreeMap<TrackId, Timestamp>,
    /// 企画に dot がいるか。
    pub(crate) has_dot: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の dot が、承認なしで Track を始められるか。
    pub(crate) startable: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の dot の作業が多く、新しく始めるのを待っているか。
    pub(crate) busy: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の dot が、利用枠の戻りを待っているか（`limit_resume.rs`）。知らせても、戻るまで進められない。
    pub(crate) limited: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の開いている判断待ちが多く、新しい作業の始まりを止めているか（`todo_notice.rs`、#272②）。
    pub(crate) held: &'a dyn Fn(&ProjectId) -> bool,
    /// 判断待ちの段階で、始めずに待たせている Track か（#783）。
    pub(crate) pressed: &'a dyn Fn(&Track) -> bool,
    /// セッションが最後に動いた（失敗で終わった）時刻。
    pub(crate) moved_at: &'a dyn Fn(&SessionId) -> Option<Timestamp>,
    /// クラウドで作業する印のある Track か（Deck のセッションでは動かない）。
    pub(crate) cloud: &'a dyn Fn(&TrackId) -> bool,
    /// 作業が順番待ちにあり、始められるようになれば Deck が始める Track か（`start_queue.rs`）。
    pub(crate) queued: &'a dyn Fn(&TrackId) -> bool,
    /// 始めるのを待っている Track の、今のわけと、そのわけになった時刻（`start_waits.rs`）。
    pub(crate) waits: &'a BTreeMap<TrackId, Unstarted>,
    /// 作業の失敗が続いて、利用者の判断を待っている Track（#1052）。
    pub(crate) stopped: &'a dyn Fn(&TrackId) -> bool,
    /// Codex の取り込み待ちがある Track。知らせで、始め直しや送信を勧めない。
    pub(crate) importing: &'a dyn Fn(&TrackId) -> bool,
    /// CI の直しを止めて、続けるかを利用者に聞いたか、止めたままと決めた PR か（`fix_loop.rs`）。
    pub(crate) fix_stopped: &'a dyn Fn(&GitHubItem) -> bool,
    /// Track を Todo に上げれば Deck が読み始める PR（`merge_queue/adoption.rs`）。
    pub(crate) unadopted: &'a UnadoptedPrs,
    /// 外した企画か（#419）。その Track は見ない。
    pub(crate) removed: &'a dyn Fn(&ProjectId) -> bool,
    /// 今の設定にある企画とリポジトリ。分からなければ `None`（保存の企画には、設定から外したものも残り、
    /// 設定を変えて起動した直後は、取得が終わるまで新しいものがない）。
    pub(crate) configured: Option<&'a [ProjectSummary]>,
    /// 独立レビューが終わらずに止まっている PR（`merge_queue/stuck.rs`）。
    pub(crate) stuck: &'a StuckPrs,
}

/// 1回の見張りで決めたこと。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Todo の知らせを送り直す Track。
    pub(crate) renotice: Vec<TrackId>,
    /// dot に送る知らせ（企画、本文）。
    pub(crate) dot_notices: Vec<(ProjectId, String)>,
    /// 今の止まりすべて（企画と種類で判断待ちにまとめる）。
    pub(crate) stalls: Vec<Stall>,
    /// 今は数えないが、解けてもいない止まり（dot の作業が多い、時刻が読めない、CI の走り直し、知らせてある
    /// ものを待ち直している間など）。
    /// 判断待ちの失効と、知らせた印の掃除から外す（行ったり来たりで知らせ直さないため）。
    pub(crate) held: Vec<(ProjectId, StallKind, String)>,
    /// 利用者に知らせた止まりのうち、解けたのではなく、数えなくなっただけのもの（鍵ごとの理由）。
    uncounted: BTreeMap<(ProjectId, StallKind, String), &'static str>,
}

impl Plan {
    /// 失敗で終わったまま始め直されない作業の会話。知らせを閉じても、知らせに並ばなくても、直るまで入る。
    fn failed_sessions(&self) -> BTreeSet<SessionId> {
        let failed = self.stalls.iter().filter(|s| s.kind == StallKind::Session);
        failed.filter_map(|s| s.session.clone()).collect()
    }
}

/// 独立レビューが終わらずに止まっている PR の覚え。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unread {
    project: ProjectId,
    /// `owner/name`（小文字）。
    repo: String,
    /// 最初に見た時刻。
    since: Timestamp,
}

/// 始めるのを待っている Track の、わけと、そのわけで待ち始めた時刻。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Unstarted {
    pub(crate) reason: StartWait,
    pub(crate) since: Timestamp,
}

/// Todo の知らせのあとに、dot が利用者に聞いた質問。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    question: AttentionId,
    /// 開いているのを最後に見た時刻。閉じたら、ここから数え直す。
    seen: Timestamp,
}

/// 覚えのファイルの中身。サービスの再起動をまたいで「1回まで」を守るため、dot の記憶のフォルダの
/// `stall_watch.json` に残す（Deck の保存の形は変えない）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WatchFile {
    version: u32,
    /// Todo の知らせを送り直した Track と、その時刻。
    #[serde(default)]
    nudged: BTreeMap<TrackId, Timestamp>,
    /// Todo の Track を始める前に、dot が利用者に聞いた質問。
    #[serde(default)]
    asked: BTreeMap<TrackId, Asked>,
    /// 失敗で終わったことを dot に知らせたセッションと、その時刻。
    #[serde(default)]
    failed: BTreeMap<SessionId, Timestamp>,
    /// CI が通った PR を最初に見た時刻（`owner/repo#番号@head` ごと）。
    #[serde(default)]
    green: BTreeMap<String, Timestamp>,
    /// 独立レビューが終わらずに止まっている PR（[`review_key`] ごと）。
    #[serde(default)]
    unread: BTreeMap<String, Unread>,
    /// 利用者に知らせた止まりの鍵。
    #[serde(default)]
    reported: BTreeSet<String>,
    /// 作業中の列の Track が取り残されているのを最初に見た時刻。
    #[serde(default)]
    left: BTreeMap<TrackId, Timestamp>,
    /// 取り残しを dot に知らせた Track と、その時刻。
    #[serde(default)]
    left_told: BTreeMap<TrackId, Timestamp>,
    /// 失敗か取り残しを dot に知らせたあと、dot の利用者への質問が開いているのを最後に見た時刻（止まりの鍵ごと）。
    /// 閉じたら、ここから数える。
    #[serde(default)]
    asked_until: BTreeMap<String, Timestamp>,
    /// 端末かアカウントのせいで、始めるのを待ち続けている Track。
    #[serde(default)]
    unstarted: BTreeMap<TrackId, Unstarted>,
    /// 開いている止まりの判断待ちごとの、並べた止まりの鍵（同じ種類の別の止まりと取り違えないため）。
    #[serde(default)]
    listed: BTreeMap<AttentionId, BTreeSet<String>>,
    /// 失った覚えを戻したとき、どれを並べたのか行の文では分からなかった止まりの鍵（判断待ちごと）。その知らせが
    /// 閉じたら、知らせた印を外す（並べていなかったものを黙らせないため）。
    #[serde(default)]
    unsure: BTreeMap<AttentionId, BTreeSet<String>>,
    /// 最後に見張った時刻。サービスが止まっていた間を、次の起動で除くため。
    #[serde(default)]
    seen_at: Option<Timestamp>,
    /// 見張れなくなった時刻（bot の一時停止かドレインの間だけ）。
    #[serde(default)]
    idle_from: Option<Timestamp>,
    /// 見張れなかった間。
    #[serde(default)]
    idle: Idle,
}

/// 見張れなかった間（bot の一時停止、ドレイン、サービスの停止）。止まりの長さから除く。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Idle(Vec<(Timestamp, Timestamp)>);

impl Idle {
    /// `at` から `now` までの秒数。見張れなかった間は除く。
    fn waited(&self, at: Timestamp, now: Timestamp) -> i64 {
        let idle = self.0.iter().map(|(from, to)| {
            let from = from.unix_secs().max(at.unix_secs());
            (to.unix_secs().min(now.unix_secs()) - from).max(0)
        });
        at.secs_until(now) - idle.sum::<i64>()
    }

    /// 見張れなかった間を足す（[`EVERY_SECS`] 秒より短ければ足さない）。時計が戻っても、前の間と重ねない。古い間は、
    /// そのあと見張った長さで捨てる（止めていた長さで捨てると、そのあとの長い停止で、前の停止がまた数えられる）。
    fn add(&mut self, from: Timestamp, to: Timestamp) {
        let from = self.0.last().map_or(from, |(_, last)| from.max(*last));
        if from.secs_until(to) >= EVERY_SECS {
            self.0.push((from, to));
        }
        let all = self.clone();
        self.0
            .retain(|(_, end)| all.waited(*end, to) < IDLE_KEEP_SECS);
    }
}

impl WatchFile {
    /// 判断待ちに並べた止まりの鍵。覚えがない（前の版が開いて、行から戻しきれない）か、鍵の変わる
    /// サブエージェントなら `None`。1つの止まりが2行に並ぶことがあるので、行の数とは比べない。
    fn listed_in(&self, open: &AttentionItem, kind: StallKind) -> Option<&BTreeSet<String>> {
        self.listed
            .get(&open.id)
            .filter(|_| kind != StallKind::Subagent)
    }

    fn restore(&mut self, clock: Clock) {
        match clock {
            Clock::Nudged(id, at) => drop(self.nudged.insert(id, at)),
            Clock::Failed(id, at) => drop(self.failed.insert(id, at)),
            Clock::Green(key, at) => drop(self.green.insert(key, at)),
            Clock::Left(id, at) => drop(self.left.insert(id, at)),
        }
    }
}

/// 失った覚えから戻す時計（[`StallWatch::recall`]）。
enum Clock {
    Nudged(TrackId, Timestamp),
    Failed(SessionId, Timestamp),
    Green(String, Timestamp),
    Left(TrackId, Timestamp),
}

/// 開いている知らせの行の文に合った止まり（[`StallWatch::recall`]）。
struct Hit {
    /// 行の、何が止まったかの部分。
    what: String,
    key: String,
    /// 知らせを開いたときに、並べえたものか。そのあとで終わったか、しまったものも含む（除くと、並べていない
    /// 同じ文の止まりを、並べたものと取り違える）。
    live: bool,
    /// 知らせに付いているセッションのものか。
    own: bool,
    clock: Clock,
}

/// 見張りの覚え。見張りだけが取る。
#[derive(Debug, Default)]
pub(crate) struct StallWatch {
    path: Option<PathBuf>,
    file: WatchFile,
    last_run: Option<Timestamp>,
    /// セッションの動いた時刻の覚え（メモリだけ）。
    moved: MovedMemo,
    /// 起動してから見張った回数（メモリだけ）。
    rounds: u32,
    /// 前の見張りで、dot が利用者に聞いているので待った Track（メモリだけ。看板のカードで赤くしない）。
    asking: HashSet<TrackId>,
    /// セッションを最後に権限・入力の待ちか起こす順番待ちで見た時刻（UNIX 時刻のミリ秒、メモリだけ）。
    /// サブエージェントの無活動を、待っていた間を除いて数えるため。
    paused: HashMap<SessionId, i64>,
    /// 覚えのファイルがないか読めないまま起動し、まだ覚えを戻していない（メモリだけ）。
    lost: bool,
}

impl StallWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `stall_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("stall_watch.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .inspect_err(|error| {
                    eprintln!("deck-service: {} を読めない: {error}", path.display());
                })
                .ok(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                None
            }
        };
        Self {
            path: Some(path),
            lost: file.is_none(),
            file: file.unwrap_or_default(),
            ..Self::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = WatchFile {
            version: FILE_VERSION,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 作業中の列にあるのに、作業が [`LEFT_NOTICE_SECS`] 秒より長く動いていない Track（看板のカードで
    /// 赤く出す）。続ける人を待っている間（dot が手いっぱい）も含む。dot が利用者に聞いて待っている
    /// Track は除く（判断待ちで止まっているので、作業が止まったとは言わない）。
    pub(crate) fn left_behind(&self, now: Timestamp) -> BTreeSet<TrackId> {
        self.file
            .left
            .iter()
            .filter(|(id, first)| {
                self.file.idle.waited(**first, now) >= LEFT_NOTICE_SECS
                    && !self.asking.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self
            .last_run
            .is_some_and(|at| at.secs_until(now) < EVERY_SECS)
        {
            return false;
        }
        self.last_run = Some(now);
        self.file.seen_at = Some(now);
        self.save_clock();
        true
    }

    /// 見張れない（bot の一時停止かドレイン）。初めの時刻だけを覚える。
    fn stand_by(&mut self, now: Timestamp) {
        if self.file.idle_from.is_none() {
            self.file.idle_from = Some(self.unseen_from().unwrap_or(now));
            self.save_clock();
        }
    }

    /// 見張れる。見張れなかった間があれば、止まりの長さから除くために残す。
    fn wake(&mut self, now: Timestamp) {
        let from = self.file.idle_from.take();
        let Some(from) = from.or_else(|| self.unseen_from()) else {
            return;
        };
        self.file.idle.add(from, now);
        self.file.seen_at = Some(now);
        self.save_clock();
    }

    /// 見張れたかの時刻を残す。覚えを失ったか、前の版のファイルなら、最初の見張りで戻すか直すまで書かない（今の版の
    /// 中身のないファイルを残すと、次の起動で戻せない）。
    fn save_clock(&self) {
        if !self.lost && self.file.version >= FILE_VERSION {
            self.save();
        }
    }

    /// 起動してからまだ見張っていなければ、前のサービスが最後に見張った時刻。
    fn unseen_from(&self) -> Option<Timestamp> {
        self.file.seen_at.filter(|_| self.last_run.is_none())
    }

    /// 今の状態から、止まりと、することを決める。覚えが変われば保存する。
    pub(crate) fn plan(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
    ) -> Plan {
        let before = self.file.clone();
        let lost = std::mem::take(&mut self.lost);
        let old = self.file.version < FILE_VERSION;
        if old {
            self.upgrade(state);
        }
        self.recall(state, inputs, lost, old);
        if old {
            self.rename_reported(state);
        }
        let mut plan = Plan::default();
        self.uncount_removed(state, inputs, &mut plan);
        self.todo_stalls(state, now, inputs, &mut plan);
        let taken = self.session_stalls(state, now, inputs, &mut plan);
        self.review_stalls(now, inputs, &mut plan);
        self.pr_stalls(state, now, inputs, &mut plan);
        self.left_stalls(state, now, inputs, &taken, &mut plan);
        self.forget_answers();
        self.start_stalls(state, now, inputs, &mut plan);
        self.rounds = self.rounds.saturating_add(1);
        if self.file != before {
            self.save();
        }
        plan
    }

    /// 開いている判断待ちに並べた止まりの鍵が分からなければ（覚えを失ったか、前の版が開いた）、行の文から
    /// 戻す。`lost`（覚えのファイルを失った）なら、知らせた印と時計も戻す。並べた止まりは、開いたときにもう
    /// 利用者に知らせる長さだけ続いていたので、時計もそこから続ける。題などが変わっていて行と合わないものは
    /// 戻さない（閉じて出し直す）。同じ文の止まりが行より多ければ、どれを並べたのか分からないので、知らせた印は
    /// その知らせが開いている間だけにする（[`WatchFile::unsure`]）。1件だけの知らせは、付いているセッションからも
    /// 見分ける。サブエージェント、独立レビュー、始めるのを待つ作業、渡らずに残った発言の分と、「ほか N 件」に入って行のないものは戻せない（利用者がその
    /// 知らせを閉じたあとも止まっていれば、もう1回だけ知らせる）。
    ///
    /// `old`（前の版のファイル）なら、前の版が覚えを失って、並べたか分からないものにまで知らせた印を付けて
    /// いることがあるので、`listed` が残っていても `unsure` だけは付ける。
    fn recall(&mut self, state: &StoredState, inputs: &Inputs<'_>, lost: bool, old: bool) {
        let open = |id: &AttentionId| state.open_attention.iter().any(|a| &a.id == id);
        let WatchFile {
            unsure, reported, ..
        } = &mut self.file;
        for (_, keys) in unsure.extract_if(.., |id, _| !open(id)) {
            reported.retain(|key| !keys.contains(key));
        }
        let before = |at: Timestamp, secs: i64| {
            Timestamp::from_unix_secs(at.unix_secs() - secs).unwrap_or(at)
        };
        for open in &state.open_attention {
            let Some((kind, project)) = parse_id(&open.id) else {
                continue;
            };
            if self.file.listed.contains_key(&open.id) && !old {
                continue;
            }
            let lines = |what: &str| {
                let head = format!("- {what}: ");
                open.ask.lines().filter(|l| l.starts_with(&head)).count()
            };
            // 行の文に合った止まり。
            let mut hits: Vec<Hit> = Vec::new();
            let mut listed = |hit: Hit| {
                if lines(&hit.what) > 0 {
                    hits.push(hit);
                }
            };
            let session = open.session.as_ref();
            let tracks = state.tracks.iter().filter(|t| t.project == project);
            match kind {
                StallKind::Todo => {
                    for track in inputs.todo.get(&project).into_iter().flatten() {
                        // Todo の知らせの時刻も一緒に失っていれば、送り直されてから数える。
                        let opened = before(open.created_at, TODO_STALL_SECS);
                        let told = inputs.noticed.get(&track.id).copied();
                        let nudged = told.map_or(opened, |at| at.min(opened));
                        let clock = Clock::Nudged(track.id.clone(), nudged);
                        listed(Hit {
                            what: track_what(track),
                            key: todo_key(track),
                            live: true,
                            own: false,
                            clock,
                        });
                    }
                }
                StallKind::Session => {
                    for track in tracks {
                        let ids = tracks::track_session_ids(track, &state.bindings);
                        // 知らせのあとで失敗したものは、並べていない。数えるのは、いちばん新しい失敗だけ。
                        let at = |s: &AgentSession| (inputs.moved_at)(&s.id);
                        let failed: Vec<&AgentSession> = state
                            .sessions
                            .iter()
                            .filter(|s| s.state == SessionState::Failed && ids.contains(&s.id))
                            .filter(|s| at(s).is_none_or(|at| at <= open.created_at))
                            .collect();
                        let newest = failed.iter().max_by_key(|s| (at(s), &s.id));
                        let watched = watched_at(track, &STALL_COLUMNS, open.created_at);
                        for s in &failed {
                            let told = before(open.created_at, FAILED_STALL_SECS);
                            let recent = at(s).is_none_or(|at| {
                                at.secs_until(open.created_at) < FAILED_LOOKBACK_SECS
                            });
                            let newest = newest.is_some_and(|new| new.id == s.id);
                            listed(Hit {
                                what: session_what(track, s),
                                key: session_key(&s.id),
                                live: watched && recent && newest,
                                own: session == Some(&s.id),
                                clock: Clock::Failed(s.id.clone(), told),
                            });
                        }
                    }
                }
                StallKind::Pr | StallKind::Idea => {
                    let prs = pr_refs(state);
                    for track in tracks {
                        for item in track_prs(track, state) {
                            let head = prs.get(&item).and_then(|(pr, _)| pr.head_sha.as_ref());
                            if let Some(head) = head {
                                let (key, green_key) = match kind {
                                    StallKind::Idea => idea_keys(&project, &item),
                                    _ => (pr_key(&project, &item, head), green_key(&item, head)),
                                };
                                let green = before(open.created_at, DRAFT_STALL_SECS);
                                let clock = Clock::Green(green_key, green);
                                listed(Hit {
                                    what: pr_what(&item, head, track),
                                    key,
                                    live: true,
                                    own: false,
                                    clock,
                                });
                            }
                        }
                    }
                }
                StallKind::Left => {
                    for track in tracks {
                        let first = before(open.created_at, LEFT_NOTICE_SECS);
                        let clock = Clock::Left(track.id.clone(), first);
                        let ids = tracks::track_session_ids(track, &state.bindings);
                        listed(Hit {
                            what: track_what(track),
                            key: left_key(&track.id),
                            live: watched_at(track, &[Column::InProgress], open.created_at),
                            own: session.is_some_and(|id| ids.contains(id)),
                            clock,
                        });
                    }
                }
                StallKind::Subagent | StallKind::Review | StallKind::Start | StallKind::Message => {
                }
            }
            // セッションが付くのは、1件だけの知らせ。その止まりが1つに決まれば、並べたのはそれで、同じ文の
            // ほかの止まりではない（同じ Issue をつないだ Track は、セッションも共有する）。
            let own: BTreeSet<String> = hits
                .iter()
                .filter(|hit| hit.own)
                .map(|hit| hit.key.clone())
                .collect();
            let single = own.len() == 1;
            // 文ごとの、合った数と、合った止まりのうち、並べえて、知らせた印のあるものの鍵。
            let listed = self.file.listed.get(&open.id);
            let mut found: BTreeMap<&str, (usize, BTreeSet<&String>)> = BTreeMap::new();
            for hit in &hits {
                let (count, keys) = found.entry(&hit.what).or_default();
                *count += 1;
                let told = match listed {
                    Some(listed) => listed.contains(&hit.key),
                    None if lost => hit.own || !single,
                    None => self.file.reported.contains(&hit.key),
                };
                if hit.live && told {
                    keys.insert(&hit.key);
                }
            }
            let known: usize = found
                .iter()
                .map(|(what, (count, _))| lines(what).min(*count))
                .sum();
            let unsure: BTreeSet<String> = found
                .iter()
                .filter(|(what, (_, keys))| single || keys.len() > lines(what))
                .flat_map(|(_, (_, keys))| keys.iter().map(|key| (*key).clone()))
                .filter(|key| !(single && own.contains(key)))
                .collect();
            let first = listed.is_none();
            hits.retain(|hit| hit.own || !single);
            let keys: BTreeSet<String> = hits.iter().map(|hit| hit.key.clone()).collect();
            if lost {
                self.file.reported.extend(keys.iter().cloned());
                // 並べたか分からないものは、止まったばかりかもしれないので、時計は今から数え直す。
                for hit in hits.into_iter().filter(|hit| !unsure.contains(&hit.key)) {
                    self.file.restore(hit.clock);
                }
            }
            if (lost || old) && !unsure.is_empty() {
                self.file.unsure.insert(open.id.clone(), unsure);
            }
            // どの行の止まりも分かったときだけ、並べた鍵として覚える。
            if first && known >= listed_count(&open.ask) {
                self.file.listed.insert(open.id.clone(), keys);
            }
        }
    }

    /// 前の版が書いた覚えを、今の形に直す。前の版は、行の一部しか分からない知らせも、並べたか分からない止まりも
    /// `listed` に残したので、行と数の合わないものは捨てて [`StallWatch::recall`] で戻し直す。PR の鍵には、知らせの企画を足す。
    fn upgrade(&mut self, state: &StoredState) {
        for open in &state.open_attention {
            let Some(keys) = self.file.listed.get_mut(&open.id) else {
                continue;
            };
            if keys.len() != listed_count(&open.ask) {
                self.file.listed.remove(&open.id);
            } else if let Some((StallKind::Pr, project)) = parse_id(&open.id) {
                let old = std::mem::take(keys);
                keys.extend(old.iter().map(|key| with_project(key, &project)));
            }
        }
        self.file.version = FILE_VERSION;
    }

    /// 開いている知らせに並べた PR の、前の版の鍵で残した知らせた印に、その知らせの企画を足す。
    fn rename_reported(&mut self, state: &StoredState) {
        let mut renamed = BTreeSet::new();
        for open in &state.open_attention {
            if let Some((StallKind::Pr, project)) = parse_id(&open.id) {
                let keys = self.file.listed.get(&open.id).into_iter().flatten();
                for key in keys {
                    let old = self.file.reported.iter();
                    let mut old = old.filter(|old| &with_project(old, &project) == key);
                    if let Some(old) = old.next().cloned() {
                        renamed.insert((old, key.clone()));
                    }
                }
            }
        }
        for (old, key) in renamed {
            self.file.reported.remove(&old);
            self.file.reported.insert(key);
        }
    }

    /// 利用者に知らせてあれば、解けたのではなく数えなくなったこととその理由を残す。
    fn uncount(
        &self,
        plan: &mut Plan,
        project: &ProjectId,
        kind: StallKind,
        key: String,
        why: &'static str,
    ) {
        if self.file.reported.contains(&key) {
            plan.uncounted.insert((project.clone(), kind, key), why);
        }
    }

    /// 使っていない企画（外したものなど）の、知らせてあった止まりを数えなくする。解けたとは言わない。
    fn uncount_removed(&self, state: &StoredState, inputs: &Inputs<'_>, plan: &mut Plan) {
        let prs = pr_refs(state);
        for track in &state.tracks {
            if !(inputs.removed)(&track.project) {
                continue;
            }
            let mut uncount = |kind, key| {
                self.uncount(
                    plan,
                    &track.project,
                    kind,
                    key,
                    "外したか使っていない企画の作業",
                );
            };
            uncount(StallKind::Todo, todo_key(track));
            uncount(StallKind::Left, left_key(&track.id));
            uncount(StallKind::Start, start_key(track));
            for id in tracks::track_session_ids(track, &state.bindings) {
                uncount(StallKind::Session, session_key(id));
            }
            for item in track_prs(track, state) {
                let head = prs.get(&item).and_then(|(pr, _)| pr.head_sha.as_ref());
                if let Some(head) = head {
                    uncount(StallKind::Pr, pr_key(&track.project, &item, head));
                    uncount(StallKind::Idea, idea_keys(&track.project, &item).0);
                }
            }
        }
    }

    fn todo_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) {
        let mut waiting: HashSet<&TrackId> = HashSet::new();
        for (project, list) in inputs.todo {
            waiting.extend(list.iter().map(|t| &t.id));
            let startable = (inputs.has_dot)(project) && (inputs.startable)(project);
            // 待つ間に Todo の知らせが送り直されても質問を見落とさないよう、待つ企画でも先に見る。
            let mut asking: HashSet<&TrackId> = HashSet::new();
            if startable {
                let asks = |t: &&Track| self.asks_before_start(t, state, now, inputs);
                asking.extend(list.iter().copied().filter(asks).map(|t| &t.id));
            }
            let limited = (inputs.limited)(project);
            if limited {
                // 知らせ直しは届いていないかもしれないので、枠が戻ったら送り直して、そこから数える。
                for track in list {
                    self.file.nudged.remove(&track.id);
                }
            }
            if limited || (inputs.busy)(project) || (inputs.held)(project) {
                // 待っているだけなので数えないが、前の止まりは解けたことにしない。
                plan.held.extend(
                    list.iter()
                        .map(|t| ((*project).clone(), StallKind::Todo, todo_key(t))),
                );
                continue;
            }
            for track in list {
                if (inputs.pressed)(track) {
                    // 企画を止めているときと同じく、数えないが、前の止まりは解けたことにしない。
                    plan.held
                        .push(((*project).clone(), StallKind::Todo, todo_key(track)));
                    continue;
                }
                if asking.contains(&track.id) {
                    self.keep_reported(track, StallKind::Todo, todo_key(track), plan);
                    continue;
                }
                let Some(reason) = self.todo_reason(track, startable, now, inputs, plan) else {
                    // 利用者に知らせた Track は、始まるまで解けたことにしない（Todo の知らせが6時間ごとに
                    // 送り直されて時刻が進むたびに、閉じて鳴らし直さないため）。
                    self.keep_reported(track, StallKind::Todo, todo_key(track), plan);
                    continue;
                };
                plan.stalls.push(Stall {
                    key: todo_key(track),
                    project: track.project.clone(),
                    kind: StallKind::Todo,
                    line: format!("{}: {reason}", track_what(track)),
                    work: None,
                    session: None,
                });
            }
        }
        // 始まったか Todo から出た Track は、また止まれば知らせ直す。
        self.file.nudged.retain(|id, _| waiting.contains(id));
        self.file.asked.retain(|id, _| waiting.contains(id));
    }

    /// Todo の知らせのあとに、dot が利用者に聞いて、答えを待っているか（続きがあるか、始めてよいかなど。
    /// 利用者には、もう聞いているので知らせない。#1705）。同じ質問が開いている間は、Todo の知らせが送り直されても
    /// 待つ。閉じたら、dot への知らせ直しから数え直す。
    fn asks_before_start(
        &mut self,
        track: &Track,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
    ) -> bool {
        let known = self.file.asked.get(&track.id).map(|a| &a.question);
        let still = |id: &&AttentionId| state.open_attention.iter().any(|a| &a.id == *id);
        // 知らせ直しを決めたあとは、決めた時刻から見る（送られるまでに開いた質問を見落とさない）。
        let nudged = self.file.nudged.get(&track.id);
        let since = nudged.or(inputs.noticed.get(&track.id));
        let question = known.filter(still).cloned().or_else(|| {
            dot_question_since(&track.project, *since?, state).map(|asked| asked.id.clone())
        });
        let Some(question) = question else {
            return false;
        };
        self.file.nudged.remove(&track.id);
        let seen = now;
        let asked = Asked { question, seen };
        self.file.asked.insert(track.id.clone(), asked);
        true
    }

    /// 始まらない Todo の Track の、利用者に知らせる理由。まだ知らせる長さでなければ `None`（dot への知らせ
    /// 直しは、ここで決める）。
    fn todo_reason(
        &mut self,
        track: &Track,
        startable: bool,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) -> Option<&'static str> {
        let idle = &self.file.idle;
        if !startable {
            return (idle.waited(track.updated_at, now) >= UNSTARTABLE_SECS).then(|| {
                if (inputs.has_dot)(&track.project) {
                    "作業の開始に承認が要り、「使っていいよ」も OFF なので、dot が始められない"
                } else {
                    "企画に dot がいないので、始める人がいない"
                }
            });
        }
        let asked = self.file.asked.get(&track.id).map(|asked| asked.seen);
        let noticed = inputs.noticed.get(&track.id);
        if let Some(nudged) = self.file.nudged.get(&track.id) {
            // 知らせ直しが実際に送られて（知らせた時刻が進んで）から数える。
            return noticed
                .is_some_and(|at| at >= nudged && idle.waited(*at, now) >= TODO_STALL_SECS)
                .then_some("dot に知らせ直しても始まらない");
        }
        // 利用者の答えを待っていたら、答えのあとから数える。
        let from = noticed.map(|at| asked.map_or(*at, |seen| seen.max(*at)));
        if from.is_some_and(|at| idle.waited(at, now) >= TODO_NUDGE_SECS) {
            self.file.nudged.insert(track.id.clone(), now);
            plan.renotice.push(track.id.clone());
        }
        None
    }

    /// 失敗で終わったセッションの止まり。見た Track（取り残しでは見ない）を返す。
    fn session_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) -> HashSet<TrackId> {
        // Todo の止まりで見ている Track は、ここでは見ない（2重に知らせない）。
        let todo: HashSet<&TrackId> = inputs.todo.values().flatten().map(|t| &t.id).collect();
        let idle = self.file.idle.clone();
        let mut seen: HashSet<SessionId> = HashSet::new();
        let mut taken: HashSet<TrackId> = HashSet::new();
        let watched = |t: &&Track| {
            !todo.contains(&t.id)
                && !(inputs.queued)(&t.id)
                && !(inputs.stopped)(&t.id)
                && !(inputs.removed)(&t.project)
        };
        for track in stall_candidates(state).filter(watched) {
            let ids = tracks::track_session_ids(track, &state.bindings);
            let work: Vec<_> = state
                .sessions
                .iter()
                .filter(|s| ids.contains(&s.id) && s.role == Some(SessionRole::Work))
                .collect();
            if work.iter().any(|s| !is_ended(s.state)) {
                continue;
            }
            let failed: Vec<_> = work
                .iter()
                .filter(|s| s.state == SessionState::Failed)
                .collect();
            // 時刻の読めない失敗があれば、今回は決めない（前の止まりは解けたことにしない）。
            if failed.iter().any(|s| (inputs.moved_at)(&s.id).is_none()) {
                taken.insert(track.id.clone());
                for s in failed {
                    seen.insert(s.id.clone());
                    plan.held.push((
                        track.project.clone(),
                        StallKind::Session,
                        session_key(&s.id),
                    ));
                }
                continue;
            }
            // 失敗で終わったうち、いちばん新しいもの。
            let Some((session, failed_at)) = failed
                .iter()
                .filter_map(|s| (inputs.moved_at)(&s.id).map(|at| (**s, at)))
                // 昔の失敗かは、見張れなかった間も入れて数える（長く止めたあとに、古い失敗を掘り起こさない）。dot が
                // 利用者に聞いていたものは、答えのあとから数える。
                .filter(|(s, at)| {
                    let from = self.count_from(&session_key(&s.id), Some(*at));
                    from.is_some_and(|at| at.secs_until(now) < FAILED_LOOKBACK_SECS)
                })
                .max_by_key(|(s, at)| (*at, s.id.clone()))
            else {
                for s in failed {
                    let key = session_key(&s.id);
                    let why = "失敗から3日たった作業セッション";
                    self.uncount(plan, &track.project, StallKind::Session, key, why);
                }
                continue;
            };
            // 失敗のあとに正常に終わったセッションがあれば、作業は続いて終わっている。
            let finished_later = work.iter().any(|s| {
                s.state == SessionState::Done
                    && (inputs.moved_at)(&s.id).is_some_and(|at| at > failed_at)
            });
            if finished_later {
                continue;
            }
            seen.insert(session.id.clone());
            taken.insert(track.id.clone());
            let name = session.name.as_deref().unwrap_or("作業");
            let stall = |reason: &str| Stall {
                key: session_key(&session.id),
                project: track.project.clone(),
                kind: StallKind::Session,
                line: format!("{}: {reason}", session_what(track, session)),
                work: first_work(track, state),
                session: Some(session.id.clone()),
            };
            if !(inputs.has_dot)(&track.project) {
                if idle.waited(failed_at, now) >= FAILED_NOTICE_SECS {
                    plan.stalls
                        .push(stall("企画に dot がいないので、始め直す人がいない"));
                }
                continue;
            }
            let key = session_key(&session.id);
            let told_at = self.file.failed.get(&session.id).copied();
            let asks = self.dot_asks(&key, &track.project, told_at, state, now);
            if (inputs.limited)(&track.project) {
                // 枠が戻ったら知らせ直して、そこから数える（利用者に聞いてあれば、その答えを待つ）。前の止まりは
                // 解けたことにしない。
                if !asks {
                    self.file.failed.remove(&session.id);
                }
                plan.held
                    .push((track.project.clone(), StallKind::Session, key));
                continue;
            }
            if asks {
                self.keep_reported(track, StallKind::Session, key, plan);
                continue;
            }
            match self.count_from(&key, told_at) {
                Some(at) if idle.waited(at, now) >= FAILED_STALL_SECS => {
                    plan.stalls.push(stall("dot に知らせても始め直されない"));
                }
                Some(_) => self.keep_reported(track, StallKind::Session, key, plan),
                None if idle.waited(failed_at, now) >= FAILED_NOTICE_SECS => {
                    self.keep_reported(track, StallKind::Session, key, plan);
                    self.file.failed.insert(session.id.clone(), now);
                    let (ended, kind) = match ended_by_restart(session) {
                        true => ("Deck の再起動で終わったまま", "Codex の"),
                        false => ("失敗で終わったまま", "失敗で終わった"),
                    };
                    let next = match (inputs.importing)(&track.id) {
                        true => format!(
                            "{CODEX_IMPORT_NOTE}進められない理由があれば、ask_user で利用者に伝えてください。"
                        ),
                        false => format!(
                            "{kind}セッションは続きから再開できないので、続けるなら start_track_session で\
                             この Track の作業を始め直してください。始め直せない理由があれば、ask_user で\
                             利用者に伝えてください。"
                        ),
                    };
                    plan.dot_notices.push((
                        track.project.clone(),
                        format!(
                            "{WORKER_NOTICE}作業セッション「{}」（ID {}）が{ended}、\
                             Track「{}」（Track {}）の作業が止まっています。{next}",
                            quoted(name),
                            session.id,
                            quoted(&track.title),
                            track.id
                        ),
                    ));
                }
                None => {}
            }
        }
        self.file.failed.retain(|id, _| seen.contains(id));
        taken
    }

    /// 独立レビューが終わらずに止まっている PR。head が変わっても、解けるまでは同じ止まりとして数える。
    fn review_stalls(&mut self, now: Timestamp, inputs: &Inputs<'_>, plan: &mut Plan) {
        let mut before = std::mem::take(&mut self.file.unread);
        // 起動か再開のすぐあとでまだ見ていないリポジトリの分は、時計を止めず、解けたことにもしない。
        for (key, seen) in before.extract_if(.., |_, seen| inputs.stuck.unseen.contains(&seen.repo))
        {
            let held = (seen.project.clone(), StallKind::Review, key.clone());
            plan.held.push(held);
            self.file.unread.insert(key, seen);
        }
        for pr in &inputs.stuck.prs {
            let key = review_key(&pr.pr, pr.in_queue);
            let since = before.remove(&key).map_or(now, |seen| seen.since);
            let project = pr.project.clone();
            let repo = pr.pr.repo();
            let repo = format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase();
            let seen = Unread {
                project,
                repo,
                since,
            };
            self.file.unread.insert(key.clone(), seen);
            if self.file.idle.waited(since, now) < REVIEW_STALL_SECS {
                continue;
            }
            let (name, minutes) = (pr_name(&pr.pr), since.secs_until(now) / 60);
            plan.stalls.push(Stall {
                key,
                project: pr.project.clone(),
                kind: StallKind::Review,
                line: one_line(&format!(
                    "PR {name}（「{}」）: {minutes}分。{}",
                    pr.title, pr.why
                )),
                work: None,
                session: None,
            });
        }
    }

    /// 独立レビューの止まりとして知らせる PR か（CI が通った PR の方では数えない）。キューで止まっている PR は、
    /// 数え始めたところから当てはまる（レビューを待つ間に CI が通っていると、キューに入ってすぐ知らせてしまう）。
    fn told_unread(&self, item: &GitHubItem, now: Timestamp) -> bool {
        let seen = self.file.unread.get(&review_key(item, false));
        seen.is_some_and(|seen| self.file.idle.waited(seen.since, now) >= REVIEW_STALL_SECS)
            || self.file.unread.contains_key(&review_key(item, true))
    }

    fn pr_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) {
        let prs = pr_refs(state);
        let mut seen: HashSet<String> = HashSet::new();
        let mut listed: HashSet<GitHubItem> = HashSet::new();
        for track in state
            .tracks
            .iter()
            .filter(|t| t.archived_at.is_none() && t.column != Column::Done)
            .filter(|t| !(inputs.removed)(&t.project))
        {
            for item in track_prs(track, state) {
                let Some((pr, work)) = prs.get(&item) else {
                    continue;
                };
                let Some(head) = &pr.head_sha else {
                    continue;
                };
                let key = pr_key(&track.project, &item, head);
                // 閉じた知らせの、前の版の鍵（企画が分からない）は、見たときに直す。
                if self.file.reported.remove(&old_pr_key(&item, head)) {
                    self.file.reported.insert(key.clone());
                }
                // 企画から外したリポジトリの PR は、もう取得しないので開いたままに見える。
                if repo_left(state, inputs.configured, &track.project, item.repo()) {
                    if is_open(pr) {
                        let why = "企画の設定から外したリポジトリの PR ";
                        self.uncount(plan, &track.project, StallKind::Pr, key, why);
                        let key = idea_keys(&track.project, &item).0;
                        self.uncount(plan, &track.project, StallKind::Idea, key, why);
                    }
                    continue;
                }
                let limit = match pr.state {
                    PrState::Open => PR_STALL_SECS,
                    PrState::Draft => DRAFT_STALL_SECS,
                    PrState::Merged | PrState::Closed => continue,
                };
                // 起動や再開のあとでキューをまだ見ていなければ、Track を上げるのを待つ PR か分からない。知らせてあれば残す。
                let repo = format!("{}/{}", item.repo().owner, item.repo().name).to_lowercase();
                if inputs.unadopted.unseen.contains(&repo) && track.column == Column::Idea {
                    let (key, green_key) = idea_keys(&track.project, &item);
                    if self.file.green.contains_key(&green_key) {
                        seen.insert(green_key);
                    }
                    self.keep_reported(track, StallKind::Idea, key, plan);
                }
                // Track が Idea にあるので Deck が読まず、上げれば読み始める PR（#2209）。CI の結果によらず、作業の手が
                // 止まってから数える。head が変わっても、同じわけで止まっているので、同じ止まりにする。
                let waits = inputs.unadopted.prs.get(&repo_key(&item));
                let linked: Vec<&Track> = waits.map_or(Vec::new(), |waits| {
                    let tracks = state.tracks.iter();
                    tracks.filter(|t| waits.tracks.contains(&t.id)).collect()
                });
                // 企画をまたぐ Track は、自分の企画の Track の行では上げられないので数えない。
                let ideas = linked
                    .iter()
                    .filter(|t| t.column == Column::Idea && t.project == track.project)
                    .count();
                let waits = waits.filter(|_| ideas > 0);
                let (key, green_key) = match waits {
                    // 前に CI が通った PR として知らせたものは、同じ PR をもう1度鳴らさず、その知らせを残す。
                    Some(_) if self.file.reported.contains(&key) => {
                        plan.held.push((track.project.clone(), StallKind::Pr, key));
                        continue;
                    }
                    // 行には、上げる Track の題を出す。
                    Some(_) if track.column != Column::Idea => continue,
                    Some(_) => idea_keys(&track.project, &item),
                    None => (key, green_key(&item, head)),
                };
                let busy =
                    |track: &&Track| (inputs.queued)(&track.id) || is_worked_on(track, state);
                // `merge:held` の付いた PR は、独立レビューの止まりの方で知らせる。
                let told = self.file.unread.contains_key(&review_key(&item, false));
                if waits.is_some() && (told || linked.iter().any(busy)) {
                    self.keep_reported(track, StallKind::Idea, key, plan);
                    continue;
                }
                let (kind, limit) = match waits {
                    Some(_) => (StallKind::Idea, PR_STALL_SECS),
                    None => (StallKind::Pr, limit),
                };
                match pr.ci {
                    _ if waits.is_some() => {}
                    Some(CiState::Passed) => {}
                    // 同じ head の CI の走り直しか、読めなかっただけ。時計は止めず、解けたことにもしない。
                    ci if (ci == Some(CiState::Pending) || ci_unreadable(pr))
                        && self.file.green.contains_key(&green_key) =>
                    {
                        seen.insert(green_key);
                        plan.held.push((track.project.clone(), StallKind::Pr, key));
                        continue;
                    }
                    _ => continue,
                }
                // 作業の続きが順番待ちにある Draft は、始まるまで進まない。始まってから数える。
                if pr.state == PrState::Draft && (inputs.queued)(&track.id) {
                    self.file.green.insert(green_key.clone(), now);
                    seen.insert(green_key);
                    plan.held.push((track.project.clone(), StallKind::Pr, key));
                    continue;
                }
                let first = *self.file.green.entry(green_key.clone()).or_insert(now);
                seen.insert(green_key);
                if self.file.idle.waited(first, now) < limit {
                    // Open で知らせた PR を Draft に戻しても、同じ head のまま止まっているので、解けたことにしない。
                    self.keep_reported(track, kind, key, plan);
                    continue;
                }
                // 同じ PR を2つの Track がつないでいても、1回だけ並べる。
                if self.told_unread(&item, now) || !listed.insert(item.clone()) {
                    continue;
                }
                let minutes = first.secs_until(now) / 60;
                let what = match (waits, pr.state) {
                    (Some(waits), _) => {
                        let which = match ideas {
                            1 => "この Track が Idea にあるので".to_owned(),
                            n => format!("この Track を含む{n}つが Idea にあるので"),
                        };
                        let all = if ideas > 1 { "すべて " } else { "" };
                        format!(
                            "作業の手が止まってから{minutes}分。{which}、独立レビューやキューが始まらない。{all}{}",
                            waits.next_step()
                        )
                    }
                    (_, PrState::Draft) => format!("CI が通ってから{minutes}分、Draft のまま"),
                    _ => format!("CI が通ってから{minutes}分、merge されないまま"),
                };
                plan.stalls.push(Stall {
                    key,
                    project: track.project.clone(),
                    kind,
                    line: format!(
                        "{}: {what}{}",
                        pr_what(&item, head, track),
                        review_what(state, &item, head),
                    ),
                    work: Some(work.clone()),
                    session: None,
                });
            }
        }
        self.file.green.retain(|key, _| seen.contains(key));
    }

    fn left_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        taken: &HashSet<TrackId>,
        plan: &mut Plan,
    ) {
        let prs = pr_refs(state);
        let first_round = self.rounds == 0;
        let idle = self.file.idle.clone();
        // 時計を続ける Track と、dot に知らせた印を残す Track。動いている間は時計だけ止め、知らせた印は
        // 残す（dot が再開してもまた止まるのを繰り返すとき、知らせ直さずに利用者へ知らせるため）。
        let mut counting: HashSet<TrackId> = HashSet::new();
        let mut told: HashSet<TrackId> = HashSet::new();
        let mut asking: HashSet<TrackId> = HashSet::new();
        for track in state
            .tracks
            .iter()
            .filter(|t| t.archived_at.is_none() && t.column == Column::InProgress)
        {
            if taken.contains(&track.id)
                || (inputs.removed)(&track.project)
                || (inputs.cloud)(&track.id)
                || (inputs.queued)(&track.id)
                || (inputs.stopped)(&track.id)
                || waits_in_order(track, state)
                || asks_user(track, state)
            {
                continue;
            }
            let Some(pr) = pr_look(track, state, &prs, inputs.fix_stopped) else {
                continue;
            };
            let ids = tracks::track_session_ids(track, &state.bindings);
            let bound: Vec<&AgentSession> = state
                .sessions
                .iter()
                .filter(|s| ids.contains(&s.id) && s.role != Some(SessionRole::Coordinator))
                .collect();
            let told_at = self.file.left_told.get(&track.id).copied();
            // 動いているセッションか、外で（人が）使っている終わっていないセッションがあれば、待つ。
            if bound.iter().any(|s| {
                is_moving(s.state)
                    || (!matches!(s.ownership, Ownership::Owned(_)) && !is_ended(s.state))
            }) {
                // 知らせてから長く動いていれば、知らせた印を消す（次に止まったら、また dot に知らせる）。
                if told_at.is_some_and(|at| idle.waited(at, now) < LEFT_FORGET_SECS) {
                    told.insert(track.id.clone());
                }
                continue;
            }
            told.insert(track.id.clone());
            // CI を読めないだけの回は、時計と知らせた印を始めも消しもせず、次の回へ送る。
            if pr == LeftPr::Unreadable {
                counting.insert(track.id.clone());
                if self.asking.contains(&track.id) {
                    asking.insert(track.id.clone());
                }
                self.keep_reported(track, StallKind::Left, left_key(&track.id), plan);
                continue;
            }
            let work: Vec<&AgentSession> = bound
                .iter()
                .filter(|s| s.role == Some(SessionRole::Work))
                .copied()
                .collect();
            let owned = work
                .iter()
                .any(|s| matches!(s.ownership, Ownership::Owned(_)));
            let starter = (inputs.has_dot)(&track.project) && (inputs.startable)(&track.project);
            // 続ける人のいない企画で、Deck のセッションが1つもない Track は、人が Deck の外で作業して
            // いるものとして見ない。PR が merge 済みでも、次の段を外で進めていることがある。
            if !starter && !owned {
                continue;
            }
            counting.insert(track.id.clone());
            // dot が利用者に聞いている間（知らせたあとに開いた、この企画の dot の質問）は判断待ちなので、
            // 手いっぱいで待つときも、カードで赤くしない。
            let dot_asks = self.dot_asks(&left_key(&track.id), &track.project, told_at, state, now);
            if dot_asks {
                asking.insert(track.id.clone());
            }
            let limited = (inputs.limited)(&track.project);
            if limited && !dot_asks {
                // 枠が戻ったら知らせ直して、そこから数える（利用者に聞いてあれば、その答えを待つ）。
                told.remove(&track.id);
            }
            if limited || (inputs.busy)(&track.project) {
                // 待っているだけなので数えない（時計は戻さない）が、前の止まりは解けたことにしない。
                plan.held
                    .push((track.project.clone(), StallKind::Left, left_key(&track.id)));
                continue;
            }
            // dot が利用者に聞いている間は待つ。前の止まりは解けたことにしない。
            if dot_asks {
                self.keep_reported(track, StallKind::Left, left_key(&track.id), plan);
                continue;
            }
            let first = *self.file.left.entry(track.id.clone()).or_insert(now);
            if idle.waited(first, now) < LEFT_NOTICE_SECS {
                self.keep_reported(track, StallKind::Left, left_key(&track.id), plan);
                continue;
            }
            // 再開できる（終わっていない、Deck の持つ）セッション。なければ最後のセッション。
            let resumable = work
                .iter()
                .rev()
                .find(|s| {
                    !is_ended(s.state)
                        && !cannot_resume(s)
                        && matches!(s.ownership, Ownership::Owned(_))
                })
                .copied();
            let last = resumable.or_else(|| work.last().copied());
            let detail = left_detail(last, resumable.is_some(), &pr, str::to_owned);
            let stall = |reason: &str| Stall {
                key: left_key(&track.id),
                project: track.project.clone(),
                kind: StallKind::Left,
                line: format!("{}: {detail}。{reason}", track_what(track)),
                work: first_work(track, state),
                session: last.map(|s| s.id.clone()),
            };
            // 起動の直後は、止まっていたことを dot がまだ知らないので、古い知らせは知らせ直す。
            let told_at = told_at.filter(|at| !first_round || at.secs_until(now) < LEFT_STALL_SECS);
            let report = if !starter {
                Some(if (inputs.has_dot)(&track.project) {
                    "作業の開始に承認が要り、「使っていいよ」も OFF なので、dot が続けられない"
                } else {
                    "企画に dot がいないので、続ける人がいない"
                })
            } else {
                match self.count_from(&left_key(&track.id), told_at) {
                    Some(at) if idle.waited(at, now) >= LEFT_STALL_SECS => {
                        Some("dot に知らせても動かない")
                    }
                    Some(_) => {
                        self.keep_reported(track, StallKind::Left, left_key(&track.id), plan);
                        None
                    }
                    None => {
                        self.keep_reported(track, StallKind::Left, left_key(&track.id), plan);
                        self.file.left_told.insert(track.id.clone(), now);
                        let detail = left_detail(last, resumable.is_some(), &pr, quoted);
                        plan.dot_notices.push((
                            track.project.clone(),
                            format!(
                                "{WORKER_NOTICE}Track「{}」（Track {}）は作業中の列にありますが、作業が\
                                 動いていません（{detail}）。{}進められない理由があれば、ask_user で\
                                 利用者に伝えてください。",
                                quoted(&track.title),
                                track.id,
                                match (inputs.importing)(&track.id) {
                                    true => CODEX_IMPORT_NOTE.to_owned(),
                                    false => left_hint(resumable, &pr),
                                }
                            ),
                        ));
                        None
                    }
                }
            };
            if let Some(reason) = report {
                plan.stalls.push(stall(reason));
            }
        }
        self.file.left.retain(|id, _| counting.contains(id));
        self.asking = asking;
        self.file.left_told.retain(|id, _| told.contains(id));
    }
}

impl StallWatch {
    /// 端末かアカウントのせいで、始めるのを待ち続けている作業。
    fn start_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) {
        let mut before = std::mem::take(&mut self.file.unstarted);
        for track in &state.tracks {
            let Some(wait) = inputs.waits.get(&track.id) else {
                continue;
            };
            if (inputs.removed)(&track.project) {
                continue;
            }
            let blocked = matches!(wait.reason, StartWait::Unreachable | StartWait::Account);
            // 端末やアカウントを試す前に待たせるわけでは、直ったかが分からないので、時計を続ける。
            let passing = !blocked
                && !wait.reason.preparing()
                && !matches!(
                    wait.reason,
                    StartWait::Host | StartWait::Usage | StartWait::Budget
                );
            // ホストの混雑は、アカウントより先に見る。
            let unknown = |old: &Unstarted| {
                old.reason == StartWait::Account && wait.reason == StartWait::Host
            };
            let goes_on = |old: &Unstarted| passing || old.reason == wait.reason || unknown(old);
            let mut seen = match before.remove(&track.id).filter(goes_on) {
                Some(old) => old,
                None if blocked => wait.clone(),
                None => continue,
            };
            let why = match seen.reason {
                StartWait::Account => {
                    "企画の Claude アカウントを使えない。アカウントのログインと設定を確かめてください"
                }
                _ => "動かす端末につながらない。端末の電源と接続を確かめてください",
            };
            // アカウントを使えないわけは、使えないと分かったときに、もう聞いている（`claude_account.rs`）。その判断待ちが
            // 閉じてから数える。
            let head = ask_head(&track.project);
            let mut open = state.open_attention.iter();
            if seen.reason == StartWait::Account && open.any(|a| a.id.0.starts_with(&head)) {
                seen.since = now;
            }
            let long = self.file.idle.waited(seen.since, now) >= START_STALL_SECS;
            self.file.unstarted.insert(track.id.clone(), seen);
            if !blocked || !long {
                self.keep_reported(track, StallKind::Start, start_key(track), plan);
                continue;
            }
            plan.stalls.push(Stall {
                key: start_key(track),
                project: track.project.clone(),
                kind: StallKind::Start,
                line: format!("{}: {why}", track_what(track)),
                work: first_work(track, state),
                session: None,
            });
        }
    }

    /// 利用者に知らせた止まりを、dot に知らせ直して待つ間は、解けたことにしない（再起動や知らせ直しだけで
    /// 知らせを閉じて、また出すのを防ぐ）。
    fn keep_reported(&self, track: &Track, kind: StallKind, key: String, plan: &mut Plan) {
        if self.file.reported.contains(&key) {
            plan.held.push((track.project.clone(), kind, key));
        }
    }

    /// 止まり `key` を `told_at` に知らせたあとに、dot が利用者に質問を開いて、答えを待っているか。
    fn dot_asks(
        &mut self,
        key: &str,
        project: &ProjectId,
        told_at: Option<Timestamp>,
        state: &StoredState,
        now: Timestamp,
    ) -> bool {
        let asks = told_at.is_some_and(|at| dot_question_since(project, at, state).is_some());
        if asks {
            self.file.asked_until.insert(key.to_owned(), now);
        }
        asks
    }

    /// dot に知らせた印が消えた止まりの、質問の時刻を捨てる。
    fn forget_answers(&mut self) {
        let failed = self.file.failed.keys().map(session_key);
        let left = self.file.left_told.keys().map(left_key);
        let told: HashSet<String> = failed.chain(left).collect();
        self.file.asked_until.retain(|key, _| told.contains(key));
    }

    /// `told_at` に dot に知らせた止まり `key` を、いつから数えるか。利用者の答えを待っていたら、答えのあとから。
    fn count_from(&self, key: &str, told_at: Option<Timestamp>) -> Option<Timestamp> {
        let asked_until = self.file.asked_until.get(key).copied();
        told_at.map(|at| asked_until.map_or(at, |until| until.max(at)))
    }
}

fn left_key(track: &TrackId) -> String {
    format!("left:{track}")
}

fn start_key(track: &Track) -> String {
    format!("start:{}", track.id)
}

fn todo_key(track: &Track) -> String {
    format!("todo:{}", track.id)
}

fn session_key(id: &SessionId) -> String {
    format!("session:{id}")
}

fn pr_name(item: &GitHubItem) -> String {
    let repo = item.repo();
    format!("{}/{}#{}", repo.owner, repo.name, item.number().0)
}

fn short_head(head: &str) -> String {
    head.chars().take(7).collect()
}

/// 知らせは企画ごとなので、同じ PR を2つの企画の Track がつないでいれば、別の止まりとして覚える。
fn pr_key(project: &ProjectId, item: &GitHubItem, head: &str) -> String {
    with_project(&old_pr_key(item, head), project)
}

fn with_project(key: &str, project: &ProjectId) -> String {
    let tail = format!("@{project}");
    match key.ends_with(&tail) {
        true => key.to_owned(),
        false => format!("{key}{tail}"),
    }
}

/// 前の版の、企画の入らない [`pr_key`]。
fn old_pr_key(item: &GitHubItem, head: &str) -> String {
    format!("pr:{}:{}", pr_name(item), short_head(head))
}

/// CI が通った PR を最初に見た時刻の鍵（[`WatchFile::green`]）。
fn green_key(item: &GitHubItem, head: &str) -> String {
    format!("{}@{head}", pr_name(item))
}

/// 判断待ちに並べる行の、何が止まったかの部分（このあとに「: 」と様子が続く）。覚えを戻すとき
/// （[`StallWatch::recall`]）にも、同じ文で見分ける。
fn track_what(track: &Track) -> String {
    format!("「{}」{}", track.title, issues_text(track))
}

/// [`track_what`] の、作業セッションの止まりのもの。
fn session_what(track: &Track, session: &AgentSession) -> String {
    let name = session.name.as_deref().unwrap_or("作業");
    format!("{}（作業セッション「{name}」）", track_what(track))
}

/// [`track_what`] の、PR の止まりのもの。
fn pr_what(item: &GitHubItem, head: &str, track: &Track) -> String {
    let (name, short) = (pr_name(item), short_head(head));
    format!("PR {name}（「{}」、head {short}）", track.title)
}

/// 判断待ちの文は行で数えるので、1行にする。
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 独立レビューの止まりの鍵。レビューを待つ止まりと、キューで自動マージを待つ止まりは、わけが違うので分ける
/// （レビューが通ったら前の知らせを閉じ、1時間を数え直す）。
fn review_key(item: &GitHubItem, in_queue: bool) -> String {
    let side = if in_queue { ":queue" } else { "" };
    format!("review:{}{side}", pr_name(item))
}

/// Track を上げるのを待つ PR の、止まりの鍵と時計の鍵。head が変わっても、同じわけで止まっているので head を入れない。
fn idea_keys(project: &ProjectId, item: &GitHubItem) -> (String, String) {
    let key = format!("idea:{}@{}", pr_name(item), project.0);
    (key, green_key(item, "idea"))
}

/// Track につながるセッションのどれかが動いているか。
fn is_worked_on(track: &Track, state: &StoredState) -> bool {
    let ids = tracks::track_session_ids(track, &state.bindings);
    let mut sessions = state.sessions.iter().filter(|s| ids.contains(&s.id));
    sessions.any(|s| {
        let owned = matches!(s.ownership, Ownership::Owned(_));
        // 端末のセッションの様子は分からないことが多い。動きが見えなくなれば、手が止まったとみなす。
        let seen = !owned && s.freshness == Freshness::Fresh && !is_ended(s.state);
        is_moving(s.state) || seen
    })
}

/// CI が通った PR の止まりの行に添える、独立レビューの様子（差し戻しか、見送りの理由）。
fn review_what(state: &StoredState, item: &GitHubItem, head: &str) -> String {
    let review = state.pr_reviews.iter().rev().find(|r| &r.pr == item);
    let Some(review) = review.filter(|r| r.head_sha == head) else {
        return String::new();
    };
    match (review.state, review.judgment.as_deref()) {
        (PrReviewState::Declined, _) => format!("（{}）", review.state_label()),
        (PrReviewState::Held, Some(why)) => {
            format!("（{}：{}）", review.state_label(), one_line(why))
        }
        _ => String::new(),
    }
}

/// セッションの止まりを見る列。
const STALL_COLUMNS: [Column; 2] = [Column::Todo, Column::InProgress];

/// セッションの止まりを見る Track（しまっていない、Todo か作業中の列）。
fn stall_candidates(state: &StoredState) -> impl Iterator<Item = &Track> {
    state
        .tracks
        .iter()
        .filter(|t| t.archived_at.is_none() && STALL_COLUMNS.contains(&t.column))
}

/// `at` に、しまっておらず、`columns` のどれかの列にあったかもしれない Track か。前の列は残っていないので、
/// あとで変わったものは、あったかもしれないとする。
fn watched_at(track: &Track, columns: &[Column], at: Timestamp) -> bool {
    track.archived_at.is_none_or(|archived| archived >= at)
        && (columns.contains(&track.column) || track.updated_at >= at)
}

/// 保存の作業の PR を、PR から引けるようにする。
fn pr_refs(state: &StoredState) -> HashMap<GitHubItem, (&PrRef, WorkRef)> {
    let mut prs = HashMap::new();
    for work in &state.works {
        if let Some(pr) = &work.pr {
            prs.insert(
                GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number)),
                (pr, work.work.clone()),
            );
        }
    }
    prs
}

/// Track のつないだ Issue の作業（保存の作業。リポジトリの名前は大文字と小文字を区別しない）。
fn linked_works<'s>(track: &Track, state: &'s StoredState) -> Vec<&'s WorkSummary> {
    let mut works = Vec::new();
    for link in &track.links {
        if let TrackItem::Issue(issue) = &link.item {
            works.extend(state.works.iter().filter(|w| {
                w.work.project == track.project
                    && w.work.issue == issue.number()
                    && same_repo(&w.work.repo, issue.repo())
            }));
        }
    }
    works
}

/// リポジトリが企画から外れているか。外れたリポジトリの Issue と PR はもう取得しないので、保存に残る状態は
/// 古いまま変わらない。別の企画へ移したリポジトリは、そちらの取得で新しくなるので外れたことにしない。
///
/// `configured`（今の設定）が分かれば、それだけで決める（企画の一覧やリポジトリの一覧が空なら、どれも外れて
/// いる）。保存の企画には、企画ごと設定から外したものの古い一覧が残り、設定を変えて起動した直後は、取得が
/// 終わるまで新しいものがないため。分からなければ保存の企画で決め、企画かリポジトリの一覧がなければ `false`。
fn repo_left(
    state: &StoredState,
    configured: Option<&[ProjectSummary]>,
    project: &ProjectId,
    repo: &deck_api::RepoRef,
) -> bool {
    let known = configured.is_some()
        || state
            .projects
            .iter()
            .any(|p| &p.id == project && !p.repos.is_empty());
    known
        && !configured
            .unwrap_or(&state.projects)
            .iter()
            .flat_map(|p| &p.repos)
            .any(|own| same_repo(own, repo))
}

/// Track の PR。つないだ PR と、つないだ Issue の作業の PR。
pub(super) fn track_prs(track: &Track, state: &StoredState) -> Vec<GitHubItem> {
    let mut items: Vec<GitHubItem> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Pr(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    for work in linked_works(track, state) {
        if let Some(pr) = &work.pr {
            items.push(GitHubItem::new(
                work.work.repo.clone(),
                IssueNumber(pr.number),
            ));
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.clone()));
    items
}

/// Track のつないだ Issue（「（#12・#13）」）。なければ空。
fn issues_text(track: &Track) -> String {
    let issues: Vec<String> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(format!("#{}", item.number().0)),
            _ => None,
        })
        .collect();
    if issues.is_empty() {
        String::new()
    } else {
        format!("（{}）", issues.join("・"))
    }
}

/// Track の最初の Issue の、保存の作業。
fn first_work(track: &Track, state: &StoredState) -> Option<WorkRef> {
    linked_works(track, state).first().map(|w| w.work.clone())
}

/// 作業セッションが動いている（ターンの途中、起こす順番待ち、権限や入力の待ち）か。
fn is_moving(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Working
            | SessionState::Queued
            | SessionState::WaitingPermission
            | SessionState::WaitingInput
    )
}

/// 前の Track か区画の順番を待っているか（自動で始める前か、前の Track が終わっていない）。
fn waits_in_order(track: &Track, state: &StoredState) -> bool {
    if track
        .auto_start
        .as_ref()
        .is_some_and(|auto| auto.started.is_none())
    {
        return true;
    }
    track_order::open_after(track, state)
        .into_iter()
        .any(|t| !track_order::is_done(t, &state.works))
}

/// Track の作業かセッションについて、利用者の答えを待つ判断待ちが開いているか（止まりの知らせは除く）。
/// 計測の結果を採るかの問い（#205）は、答えなくても作業が進むので除く。
fn asks_user(track: &Track, state: &StoredState) -> bool {
    let sessions = tracks::track_session_ids(track, &state.bindings);
    let works: Vec<&WorkRef> = linked_works(track, state).iter().map(|w| &w.work).collect();
    state.open_attention.iter().any(|a| {
        !a.id.0.starts_with(STALL_PREFIX)
            && !measurement::is_measurement_ask(&a.id)
            && (a.work.as_ref().is_some_and(|w| works.contains(&w))
                || a.session.as_ref().is_some_and(|s| sessions.contains(s)))
    })
}

/// 企画の dot が `since` 以後に開いた、開いている利用者への質問。
fn dot_question_since<'a>(
    project: &ProjectId,
    since: Timestamp,
    state: &'a StoredState,
) -> Option<&'a AttentionItem> {
    let head = dot_questions::ask_id_head(&coordinator_id(project));
    let mut open = state.open_attention.iter();
    open.find(|a| a.id.0.starts_with(&head) && a.created_at >= since)
}

/// 取り残された Track の PR の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
enum LeftPr {
    /// PR がない（close されただけの PR は作り直すことがあるので、ないのと同じに扱う）。
    Nothing,
    /// 開いた PR の CI が落ちている（`owner/repo#番号`）。
    Failed(String),
    /// 開いた PR の CI を読めないので、落ちているかが分からない。
    Unreadable,
    /// 開いた PR がなく、merge された PR がある（Done の候補）。
    Finished,
}

/// CI を読めなかっただけの PR か（落ちたとも通ったとも言えない）。
pub(super) fn ci_unreadable(pr: &PrRef) -> bool {
    pr.ci_note
        .as_ref()
        .is_some_and(|note| note.kind == CiNoteKind::Unreadable)
}

/// Track の PR が何かを待っていれば `None`（取り残しではない）。
fn pr_look(
    track: &Track,
    state: &StoredState,
    prs: &HashMap<GitHubItem, (&PrRef, WorkRef)>,
    fix_stopped: &dyn Fn(&GitHubItem) -> bool,
) -> Option<LeftPr> {
    let items = track_prs(track, state);
    if items.is_empty() {
        return Some(LeftPr::Nothing);
    }
    let mut failed = None;
    let mut merged = false;
    let mut kept = false;
    let mut unreadable = false;
    for item in &items {
        // 状態の読めない PR は、待っているものとする。
        let (pr, _) = prs.get(item)?;
        match pr.state {
            PrState::Open | PrState::Draft => {
                if ci_unreadable(pr) {
                    unreadable = true;
                    continue;
                }
                if pr.ci != Some(CiState::Failed) {
                    return None;
                }
                if fix_stopped(item) {
                    kept = true;
                    continue;
                }
                failed.get_or_insert_with(|| {
                    format!(
                        "{}/{}#{}",
                        item.repo().owner,
                        item.repo().name,
                        item.number().0
                    )
                });
            }
            PrState::Merged => merged = true,
            PrState::Closed => {}
        }
    }
    if unreadable {
        return Some(LeftPr::Unreadable);
    }
    // 直しを止めた PR しか開いていなければ、CI が通るか閉じるまで、利用者の決めを待っている（#1704）。
    if failed.is_none() && kept {
        return None;
    }
    Some(match failed {
        Some(name) => LeftPr::Failed(name),
        None if merged => LeftPr::Finished,
        None => LeftPr::Nothing,
    })
}

fn state_text(session: &AgentSession) -> &'static str {
    match session.state {
        // Codex では、終わる途中だけ（[`is_leaving`]）。
        SessionState::Interrupted if session.provider == Provider::Codex => {
            "終わらせている途中で止まったまま"
        }
        SessionState::Idle => "次の指示を待ったまま（idle）",
        SessionState::Interrupted => "中断したまま",
        SessionState::Unknown => "状態が分からないまま（サービスの入れ替えなどで止まった）",
        SessionState::Done => "正常に終わり",
        SessionState::Failed => "失敗で終わり",
        _ => "止まったまま",
    }
}

/// 取り残しの様子（「作業セッション「x」は…、PR は…」）。`shown` は会話の名前の出し方（bot へは [`quoted`]）。
fn left_detail(
    last: Option<&AgentSession>,
    resumable: bool,
    pr: &LeftPr,
    shown: fn(&str) -> String,
) -> String {
    let session = match last {
        Some(s) => {
            let name = shown(s.name.as_deref().unwrap_or("作業"));
            if resumable {
                format!("作業セッション「{name}」は{}", state_text(s))
            } else {
                format!("最後の作業セッション「{name}」は{}", state_text(s))
            }
        }
        None => "作業セッションがなく".to_owned(),
    };
    let pr = match pr {
        LeftPr::Nothing => "PR もない".to_owned(),
        LeftPr::Failed(name) => format!("PR {name} は CI が落ちたまま"),
        LeftPr::Unreadable => "PR の CI を読めない".to_owned(),
        LeftPr::Finished => "PR は merge 済み（Done の候補）".to_owned(),
    };
    format!("{session}、{pr}")
}

/// dot への知らせの、続け方。
fn left_hint(resumable: Option<&AgentSession>, pr: &LeftPr) -> String {
    if *pr == LeftPr::Finished {
        return "PR が merge 済みです。作業が終わったか確かめ、終わっていれば move_track で Done に移してください\
                （Issue を閉じるかは利用者が決めます）。続きがあれば start_track_session で始めてください。"
            .to_owned();
    }
    match resumable {
        Some(s) if s.provider == Provider::Codex => format!(
            "セッション「{}」（ID {}）は Codex の会話です。続きは send_to_session で頼んでください。\
             同じ作業を重ねて始めず、送れなければ、終わらせるかを ask_user で利用者に聞いてください。",
            quoted(s.name.as_deref().unwrap_or("作業")),
            s.id
        ),
        Some(s) => format!(
            "セッション「{}」（ID {}）は send_to_session で送れば同じ会話を再開できます。\
             再開できなければ start_track_session でこの Track の作業を始め直してください。",
            quoted(s.name.as_deref().unwrap_or("作業")),
            s.id
        ),
        None => "start_track_session でこの Track の作業を始めてください。".to_owned(),
    }
}

/// 止まりの判断待ちの ID から、種類と企画を読む（`stall:<種類>:<企画>:<時刻>`）。
pub(super) fn parse_id(id: &AttentionId) -> Option<(StallKind, ProjectId)> {
    let rest = id.0.strip_prefix(STALL_PREFIX)?;
    let (kind, rest) = rest.split_once(':')?;
    let (project, _) = rest.rsplit_once(':')?;
    let kind = StallKind::ALL.into_iter().find(|k| k.name() == kind)?;
    Some((kind, ProjectId(project.to_owned())))
}

/// 端末かアカウントのせいで始まらない作業の知らせか。
pub(super) fn is_start_stall(id: &AttentionId) -> bool {
    parse_id(id).is_some_and(|(kind, _)| kind == StallKind::Start)
}

/// 始まらない Todo の Track の知らせか。
pub(super) fn is_todo_stall(id: &AttentionId) -> bool {
    parse_id(id).is_some_and(|(kind, _)| kind == StallKind::Todo)
}

/// セッションが紐づいている企画（最初に見つかった紐づけ）。
fn session_projects(state: &StoredState) -> HashMap<SessionId, ProjectId> {
    let track_projects: HashMap<&TrackId, &ProjectId> =
        state.tracks.iter().map(|t| (&t.id, &t.project)).collect();
    let mut map = HashMap::new();
    for binding in &state.bindings {
        let project = match &binding.target {
            BindingTarget::Project(project) => Some(project.clone()),
            BindingTarget::Work(work) => Some(work.project.clone()),
            BindingTarget::Track(track) => track_projects.get(track).map(|p| (*p).clone()),
        };
        if let Some(project) = project {
            map.entry(binding.session.clone()).or_insert(project);
        }
    }
    map
}

/// セッションが紐づいている Track の題（最初に見つかった紐づけ）。
fn session_titles(state: &StoredState) -> HashMap<SessionId, String> {
    let titles: HashMap<&TrackId, &str> = state
        .tracks
        .iter()
        .map(|t| (&t.id, t.title.as_str()))
        .collect();
    let mut map = HashMap::new();
    for binding in &state.bindings {
        if let BindingTarget::Track(track) = &binding.target
            && let Some(title) = titles.get(track)
        {
            map.entry(binding.session.clone())
                .or_insert_with(|| format!("「{title}」"));
        }
    }
    map
}

/// 止まりの判断待ちを閉じる理由。`uncounted` は、並べた止まりのうち、解けたのではなく数えなくなったものの
/// 理由（1件に1つ）。並べた行の数だけあれば、解けたものはない。
fn closed_reason(ask: &str, solved: &str, uncounted: &[&str]) -> String {
    let Some(first) = uncounted.first() else {
        return solved.to_owned();
    };
    let mut whys = vec![*first];
    for why in uncounted {
        if !whys.contains(why) {
            whys.push(why);
        }
    }
    let whys = whys.join("と");
    if uncounted.len() < listed_count(ask) {
        format!("{solved}か、{whys}なので止まりに数えなくなった")
    } else {
        format!("{whys}なので、止まりに数えなくなった")
    }
}

/// 判断待ちに並べた止まりの数（並べきれなかった「ほか N 件」も足す）。
fn listed_count(ask: &str) -> usize {
    ask.lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(|line| {
            let more = line.strip_prefix(MORE).and_then(|l| l.strip_suffix(" 件"));
            more.and_then(|n| n.parse().ok()).unwrap_or(1)
        })
        .sum()
}

/// 判断待ちの問い。
fn ask_text(kind: StallKind, stalls: &[&Stall]) -> String {
    let mut lines = vec![kind.heading().to_owned()];
    for stall in stalls.iter().take(MAX_LINES) {
        lines.push(format!("- {}", stall.line));
    }
    if stalls.len() > MAX_LINES {
        lines.push(format!("- {MORE}{} 件", stalls.len() - MAX_LINES));
    }
    lines.join("\n")
}

impl Service {
    /// 開発の止まりを見張る。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    pub fn watch_stalls(&self) -> Result<(), StoreError> {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() || self.draining() {
            lock(&self.stall_watch).stand_by(now);
            return Ok(());
        }
        {
            let mut watch = lock(&self.stall_watch);
            watch.wake(now);
            if !watch.due(now) {
                return Ok(());
            }
        }
        // 状態より先に読む。あとで読むと、間に始まった作業が、待ちにもなく動いてもいないように見える。
        let queued = lock(&self.start_queue).tracks();
        let waits = self.unstarted_tracks();
        let mut state = lock(&self.inner).store.state()?;
        self.show_paused_as_moving(&mut state);
        let busy = self.busy_workers(&state);
        let todo = self.waiting_todo(&state);
        let go_ahead = self.devices.go_ahead();
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let noticed = lock(&self.todo_notices).noticed().clone();
        // 止まりを見る Track の、失敗で終わった作業セッションの動いた時刻だけを読む（読むのは重い）。
        let failed: HashSet<&SessionId> = stall_candidates(&state)
            .flat_map(|t| tracks::track_session_ids(t, &state.bindings))
            .collect();
        let failed: Vec<&SessionId> = state
            .sessions
            .iter()
            .filter(|s| {
                s.role == Some(SessionRole::Work) && is_ended(s.state) && failed.contains(&s.id)
            })
            .map(|s| &s.id)
            .collect();
        let moved: HashMap<SessionId, Timestamp> = {
            let mut watch = lock(&self.stall_watch);
            let inner = lock(&self.inner);
            let mut round = watch.moved.round();
            let moved = failed
                .into_iter()
                .filter_map(|id| {
                    round
                        .get(inner.store.as_ref(), id)
                        .map(|at| (id.clone(), at))
                })
                .collect();
            round.finish(&mut watch.moved);
            moved
        };
        let has_dot = |project: &ProjectId| dots.contains(&coordinator_id(project));
        let startable = |project: &ProjectId| go_ahead || starts_without_approval(&state, project);
        let busy = |project: &ProjectId| {
            busy.get(&coordinator_id(project)).copied().unwrap_or(0) >= BUSY_LIMIT
        };
        let sessions: Vec<_> = lock(&self.dots)
            .iter()
            .filter_map(|(id, dot)| Some((id.clone(), dot.session()?)))
            .collect();
        let limited: HashSet<_> = sessions
            .into_iter()
            .filter_map(|(id, session)| self.limit_waits(&session).then_some(id))
            .collect();
        let limited = |project: &ProjectId| limited.contains(&coordinator_id(project));
        let held = super::todo_notice::attention_held(&state);
        let held = |project: &ProjectId| held.contains_key(project);
        let pressure = self.pressure_holds(&state)?;
        let pressed = |track: &Track| pressure.held(track).is_some();
        let moved_at = |id: &SessionId| moved.get(id).copied();
        // クラウドで作業する Track（作業中の列だけを先に読む。見張りの覚えを持ったまま取らないため）。
        let cloud: HashSet<TrackId> = state
            .tracks
            .iter()
            .filter(|t| t.column == Column::InProgress && self.cloud_thread(&t.id).is_some())
            .map(|t| t.id.clone())
            .collect();
        let cloud = |id: &TrackId| cloud.contains(id);
        // 待つのをやめたものが控えに残っていることがある。
        let waits: BTreeMap<TrackId, Unstarted> = {
            let mut waits = waits;
            let tracks = state.tracks.iter();
            let waiting: HashSet<&TrackId> = tracks
                .filter(|t| queued.contains(&t.id) || waits_auto(t))
                .map(|t| &t.id)
                .collect();
            waits.retain(|id, _| waiting.contains(id));
            waits
        };
        let queued = |id: &TrackId| queued.contains(id);
        let quiet_for_import = self.tracks_quiet_for_import(&state);
        let importing = self.tracks_with_import(&state);
        let configured = self.configured_projects();
        let removed = self.unused_projects(&state);
        let stuck = self.stuck_prs();
        let unadopted = self.unadopted_prs();
        let fix_stopped = self.fix_stopped_prs();
        let inputs = Inputs {
            todo: &todo,
            noticed: &noticed,
            has_dot: &has_dot,
            startable: &startable,
            busy: &busy,
            limited: &limited,
            held: &held,
            pressed: &pressed,
            moved_at: &moved_at,
            cloud: &cloud,
            queued: &queued,
            waits: &waits,
            // Codex の取り込み待ちの作業は、止まっていると数えない（始め直させない）。
            stopped: &|id| self.track_stopped(id) || quiet_for_import.contains(id),
            importing: &|id| importing.contains(id),
            unadopted: &unadopted,
            removed: &|id| removed.contains(id),
            fix_stopped: &|pr| fix_stopped.contains(&repo_key(pr)),
            configured: configured.as_deref(),
            stuck: &stuck,
        };
        let (mut plan, left) = {
            let mut watch = lock(&self.stall_watch);
            let plan = watch.plan(&state, now, &inputs);
            (plan, watch.left_behind(now))
        };
        self.add_subagent_stalls(&state, now, &mut plan);
        self.add_message_stalls(&state, now, &mut plan);
        // 看板のカードが読む、取り残しの Track の一覧（見張りの覚えを直接読むとロックの順が逆になる）。
        *lock(&self.left_tracks) = left;
        *lock(&self.failed_left) = plan.failed_sessions();
        if !plan.renotice.is_empty() {
            eprintln!(
                "deck-service: 止まりの見張り: Todo の Track を知らせ直す: {:?}",
                plan.renotice
            );
            lock(&self.todo_notices).forget(&plan.renotice);
        }
        if !plan.dot_notices.is_empty() {
            let mut runtime = lock(&self.runtime);
            for (project, text) in &plan.dot_notices {
                eprintln!("deck-service: 止まりの見張り: {project} の dot に止まりを知らせる");
                let repos = self.repos_of_project(project);
                self.queue_dot_result(
                    runtime.as_mut(),
                    &coordinator_id(project),
                    repos,
                    text.clone(),
                );
            }
        }
        self.report_stalls(&state, &plan, now);
        Ok(())
    }

    /// 始めるのを待っている Track の、わけと時刻。
    fn unstarted_tracks(&self) -> BTreeMap<TrackId, Unstarted> {
        let waits = lock(&self.start_waits);
        let unstarted = waits.waits().map(|(id, wait)| {
            let (reason, since) = (wait.reason, wait.reason_since);
            (id.clone(), Unstarted { reason, since })
        });
        unstarted.collect()
    }

    /// 今の設定にある企画（取得元が設定から作る。GitHub は読まない）。読めなければ、分からないとする。
    fn configured_projects(&self) -> Option<Vec<ProjectSummary>> {
        let fetched = self.work_source.fetch_projects().ok()?;
        fetched.problem.is_none().then_some(fetched.items)
    }

    /// サブエージェントの詰まり・無活動・使いすぎ（`subagent_watch.rs`）を、止まりに足す（#98）。
    /// 実行の記録を読めなければ、知らせた印をそのまま残す（読めないだけで解けたことにしない）。
    fn add_subagent_stalls(&self, state: &StoredState, now: Timestamp, plan: &mut Plan) {
        let now_ms = now.unix_secs() * 1000;
        let resumed = {
            let mut watch = lock(&self.stall_watch);
            let paused = &mut watch.paused;
            paused.retain(|id, _| {
                state
                    .sessions
                    .iter()
                    .any(|s| &s.id == id && !is_ended(s.state))
            });
            for session in &state.sessions {
                if matches!(
                    session.state,
                    SessionState::WaitingPermission
                        | SessionState::WaitingInput
                        | SessionState::Queued
                ) {
                    paused.insert(session.id.clone(), now_ms);
                }
            }
            paused.clone()
        };
        match self.subagent_stalls(state, now_ms, &resumed) {
            Ok(stalls) => plan.stalls.extend(stalls),
            Err(error) => {
                eprintln!(
                    "deck-service: 止まりの見張り: サブエージェントの記録を読めない: {error}"
                );
                let watch = lock(&self.stall_watch);
                for key in watch
                    .file
                    .reported
                    .iter()
                    .filter(|key| key.starts_with(subagent_watch::KEY_PREFIX))
                {
                    if let Some(project) = subagent_watch::key_project(key) {
                        plan.held.push((project, StallKind::Subagent, key.clone()));
                    }
                }
            }
        }
    }

    /// 渡らずに残った発言の後ろで、長く止まっている Codex の会話。
    fn add_message_stalls(&self, state: &StoredState, now: Timestamp, plan: &mut Plan) {
        let on_codex = |s: &&AgentSession| {
            s.provider == Provider::Codex && !is_ended(s.state) && !is_leaving(s)
        };
        let mut open = state.sessions.iter().filter(on_codex).peekable();
        if open.peek().is_none() {
            return;
        }
        let projects = session_projects(state);
        let titles = session_titles(state);
        for session in open {
            let id = &session.id;
            let Some(project) = projects.get(id).filter(|p| self.is_project_in_use(p)) else {
                continue;
            };
            let head = format!("message:{id}:");
            let stuck = match self.codex_stuck(id) {
                Ok(Some(stuck)) => stuck,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("deck-service: 止まりの見張り: {id} の発言を読めない: {error}");
                    let watch = lock(&self.stall_watch);
                    let told = watch.file.reported.iter().filter(|k| k.starts_with(&head));
                    let kept = told.map(|k| (project.clone(), StallKind::Message, k.clone()));
                    plan.held.extend(kept);
                    continue;
                }
            };
            let waited = lock(&self.stall_watch).file.idle.waited(stuck.since, now);
            if waited < MESSAGE_STALL_SECS {
                continue;
            }
            let who = titles.get(id).cloned().or_else(|| session.name.clone());
            let bound = state.bindings.iter().filter(|b| b.session == *id);
            let work = bound.into_iter().find_map(|b| match &b.target {
                BindingTarget::Work(work) => Some(work.clone()),
                _ => None,
            });
            plan.stalls.push(Stall {
                key: format!("{head}{}", stuck.message),
                project: project.clone(),
                kind: StallKind::Message,
                line: format!(
                    "{}: {}",
                    who.unwrap_or_else(|| format!("会話 {id}")),
                    stuck.why
                ),
                work,
                session: Some(id.clone()),
            });
        }
    }

    /// 作業中（ターンの途中）の作業セッションと dot の、終わっていないサブエージェントの止まり。
    /// サブエージェントが動いているセッションだけを、1つずつ読む（読むたびにロックを取り直す）。
    fn subagent_stalls(
        &self,
        state: &StoredState,
        now_ms: i64,
        resumed: &HashMap<SessionId, i64>,
    ) -> Result<Vec<Stall>, StoreError> {
        let working: Vec<SessionId> = state
            .sessions
            .iter()
            .filter(|s| {
                s.state == SessionState::Working
                    && matches!(s.role, Some(SessionRole::Work | SessionRole::Coordinator))
            })
            .map(|s| s.id.clone())
            .collect();
        if working.is_empty() {
            return Ok(Vec::new());
        }
        let running = |kind: deck_api::SpanKind| -> Result<Vec<deck_api::TraceSpan>, StoreError> {
            lock(&self.inner).store.find_spans(&deck_store::SpanFilter {
                sessions: Some(working.clone()),
                kind: Some(kind),
                status: Some(deck_api::SpanStatus::Running),
                min_ms: 0,
                since_ms: now_ms - subagent_watch::LOOKBACK_SECS * 1000,
                now_ms,
                limit: subagent_watch::MAX_RUNNING,
            })
        };
        let open_turns: HashSet<String> = running(deck_api::SpanKind::Turn)?
            .into_iter()
            .map(|span| span.span_id)
            .collect();
        // サブエージェントが動いているセッションと、いちばん早く始まったサブエージェントの時刻。終わった
        // ターンに残ったものは数えない（読む範囲を古くに広げないため）。
        let mut since: BTreeMap<SessionId, i64> = BTreeMap::new();
        for span in running(deck_api::SpanKind::Tool)? {
            if !subagent_watch::is_subagent(&span)
                || span
                    .turn_id
                    .as_ref()
                    .is_some_and(|turn| !open_turns.contains(&turn.0))
            {
                continue;
            }
            let start = since.entry(span.session.clone()).or_insert(span.started_ms);
            *start = (*start).min(span.started_ms);
        }
        let mut findings = Vec::new();
        for (session, since_ms) in since {
            let spans = lock(&self.inner)
                .store
                .find_spans(&deck_store::SpanFilter {
                    sessions: Some(vec![session.clone()]),
                    kind: None,
                    status: None,
                    min_ms: 0,
                    since_ms,
                    now_ms,
                    limit: subagent_watch::MAX_SPANS,
                })?;
            findings.extend(subagent_watch::find(
                subagent_watch::Read {
                    spans: &spans,
                    complete: spans.len() < subagent_watch::MAX_SPANS as usize,
                    resumed_ms: resumed.get(&session).copied(),
                    open_turns: &open_turns,
                },
                now_ms,
            ));
        }
        let projects = session_projects(state);
        let titles = session_titles(state);
        let mut seen = HashSet::new();
        Ok(findings
            .into_iter()
            .filter_map(|finding| {
                let project = projects.get(&finding.session)?.clone();
                if !self.is_project_in_use(&project) {
                    return None;
                }
                let key = finding.key(&project);
                if !seen.insert(key.clone()) {
                    return None;
                }
                let session = state.sessions.iter().find(|s| s.id == finding.session)?;
                let who = titles
                    .get(&finding.session)
                    .cloned()
                    .or_else(|| session.name.clone())
                    .unwrap_or_else(|| {
                        format!(
                            "セッション {}",
                            finding.session.0.chars().take(8).collect::<String>()
                        )
                    });
                let work = state
                    .bindings
                    .iter()
                    .filter(|b| b.session == finding.session)
                    .find_map(|b| match &b.target {
                        BindingTarget::Work(work) => Some(work.clone()),
                        _ => None,
                    });
                Some(Stall {
                    key,
                    project,
                    kind: StallKind::Subagent,
                    line: finding.line(&who),
                    work,
                    session: Some(finding.session.clone()),
                })
            })
            .collect())
    }

    /// 止まりを企画と種類ごとの判断待ちで知らせ、解けた種類の判断待ちを失効させる。
    fn report_stalls(&self, state: &StoredState, plan: &Plan, now: Timestamp) {
        let mut groups: BTreeMap<(&ProjectId, StallKind), Vec<&Stall>> = BTreeMap::new();
        for stall in &plan.stalls {
            groups
                .entry((&stall.project, stall.kind))
                .or_default()
                .push(stall);
        }
        let current: HashSet<&str> = plan
            .stalls
            .iter()
            .map(|s| s.key.as_str())
            .chain(plan.held.iter().map(|(_, _, key)| key.as_str()))
            .collect();
        let opens: Vec<(&AttentionItem, StallKind, ProjectId)> = state
            .open_attention
            .iter()
            .filter_map(|a| parse_id(&a.id).map(|(kind, project)| (a, kind, project)))
            .collect();
        let mut watch = lock(&self.stall_watch);
        let before = watch.file.clone();
        let file = &mut watch.file;
        file.listed
            .retain(|id, _| opens.iter().any(|(open, _, _)| &open.id == id));
        // 数えなくなっただけのものは、並べた知らせが開いている間は残す（並べたほかの止まりがあとの回に解けて
        // 閉じるとき、理由に書くため）。
        let mut reported = std::mem::take(&mut file.reported);
        reported.retain(|key| {
            current.contains(key.as_str())
                || plan.uncounted.keys().any(|(project, kind, gone)| {
                    gone == key
                        && opens.iter().any(|(open, k, p)| {
                            (k, p) == (kind, project)
                                && file.listed_in(open, *k).is_none_or(|l| l.contains(key))
                        })
                })
        });
        file.reported = reported;
        // 止まりがなくなった種類の、開いている判断待ちは失効させる。
        let mut replaced: HashSet<&AttentionId> = HashSet::new();
        for (open, kind, project) in &opens {
            // その知らせに並べた止まりだけで決める。同じ種類の別の止まり（利用者が前に閉じた知らせのものなど）が
            // 続いていても、並べた止まりがすべて解ければ閉じる。`reported` からは、解けた鍵がすぐ上で外れている。
            // 並べた鍵が分からない知らせは、同じ企画と種類の止まりをどれも並べたものとして見る。
            let listed = file.listed_in(open, *kind);
            let own = |key: &String| {
                listed.is_none_or(|keys| keys.contains(key) && file.reported.contains(key))
            };
            // 止めた PR は知らせないと気づけないので、並べていない PR が増えたら、残っていても出し直す。利用の
            // 上限などで次々に増えるときに鳴り続けないよう、前の知らせから1時間はあける。
            let more = *kind == StallKind::Review
                && open.created_at.secs_until(now) >= REVIEW_STALL_SECS
                && groups
                    .get(&(project, *kind))
                    .is_some_and(|list| list.iter().any(|s| !file.reported.contains(&s.key)));
            // まだ解けたか分からないものが並んでいれば、残す。
            let unsure = plan
                .held
                .iter()
                .any(|(p, k, key)| (k, p) == (kind, project) && own(key));
            if !more && unsure {
                continue;
            }
            let uncounted: Vec<&str> = plan
                .uncounted
                .iter()
                .filter(|((p, k, key), _)| (k, p) == (kind, project) && own(key))
                .map(|(_, why)| *why)
                .collect();
            let Some(list) = groups.get(&(project, *kind)) else {
                let reason = closed_reason(&open.ask, "止まりが解けた", &uncounted);
                self.close_unneeded_stall(&open.id, &reason, now);
                continue;
            };
            // 並べた止まりがすべて解けて別の止まりだけが残れば、閉じて出し直す（前の Track のカードに印が残らない
            // ように）。行の文は題や時間で変わるので比べない。サブエージェントの鍵は、同じものでも当たる決まりが
            // 変われば変わるので、ここでは決めない。
            let gone = !list
                .iter()
                .any(|s| own(&s.key) && file.reported.contains(&s.key));
            if (gone || more) && *kind != StallKind::Subagent {
                let solved = match gone && !unsure {
                    true => "並べた止まりが解けた",
                    false => "止まりが増えたので、出し直した",
                };
                let reason = closed_reason(&open.ask, solved, &uncounted);
                self.close_unneeded_stall(&open.id, &reason, now);
                replaced.insert(&open.id);
                // まだ見ていなくて出し直す知らせに並ばないものは、見えたら並べ直す。
                let hidden = plan.held.iter().filter(|(p, k, key)| {
                    more && (k, p) == (kind, project) && !list.iter().any(|s| &s.key == key)
                });
                for (_, _, key) in hidden {
                    file.reported.remove(key);
                }
            }
        }
        for ((project, kind), mut list) in groups {
            let head = kind.id_head(project);
            // Track を上げるのを待つ PR は、知らせないと気づけない。前の知らせが開いていても、増えた分だけを別に知らせる。
            if kind == StallKind::Idea {
                list.retain(|s| !watch.file.reported.contains(&s.key));
            } else if state
                .open_attention
                .iter()
                .any(|a| a.id.0.starts_with(&head) && !replaced.contains(&a.id))
            {
                continue;
            }
            if list.iter().all(|s| watch.file.reported.contains(&s.key)) {
                continue;
            }
            let single = (list.len() == 1).then(|| list[0]);
            let id = AttentionId(format!("{head}{:x}", now.unix_secs()));
            let item = AttentionItem {
                id: id.clone(),
                kind: AttentionKind::Blocked,
                status: AttentionStatus::Open,
                ask: ask_text(kind, &list),
                options: Vec::new(),
                multi_select: false,
                recommended: None,
                work: single.and_then(|s| s.work.clone()),
                session: single.and_then(|s| s.session.clone()),
                permission: None,
                answer: None,
                created_at: now,
                resolved_at: None,
                // 知らせるだけなので期限なしで待ち、止まりが解ければ Deck が失効させる。
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces: None,
                resolution: None,
                risk: None,
                high_impact: None,
                by_policy: None,
                reversal: None,
                display: None,
            };
            let mut inner = lock(&self.inner);
            // 頭で確かめてからここまでの間に停止していれば、開かずに次の回へ残す（#773）。
            if !self.bot_running() {
                break;
            }
            match self.record(&mut inner, now, DeckEvent::AttentionOpened(item)) {
                Ok(()) => {
                    eprintln!(
                        "deck-service: 止まりの見張り: {project} の止まり（{}）を {} 件知らせた",
                        kind.name(),
                        list.len()
                    );
                    let keys: BTreeSet<String> = list.iter().map(|s| s.key.clone()).collect();
                    watch.file.reported.extend(keys.iter().cloned());
                    // 並べたので、もう分からないものではない。
                    for unsure in watch.file.unsure.values_mut() {
                        unsure.retain(|key| !keys.contains(key));
                    }
                    watch.file.listed.insert(id, keys);
                }
                Err(error) => eprintln!(
                    "deck-service: 止まりの判断待ちを開けない（次の回に開き直す）: {error}"
                ),
            }
        }
        if watch.file != before {
            watch.save();
        }
    }

    /// 止まりが解けた判断待ちを、理由を残して失効させる。
    fn close_unneeded_stall(&self, id: &AttentionId, reason: &str, now: Timestamp) {
        self.close_open_stall(id, unneeded(id, reason, now), now);
    }

    /// ぶつかりが解けた判断待ちを失効させる。
    pub(super) fn close_stall(&self, id: &AttentionId, now: Timestamp) {
        let resolved = AttentionResolved {
            id: id.clone(),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: now,
            resolution: Some(AttentionResolution::Superseded),
        };
        self.close_open_stall(id, DeckEvent::AttentionResolved(resolved), now);
    }

    fn close_open_stall(&self, id: &AttentionId, closed: DeckEvent, now: Timestamp) {
        let mut inner = lock(&self.inner);
        let open = inner
            .store
            .attention(id)
            .is_ok_and(|item| item.status == AttentionStatus::Open);
        if !open {
            return;
        }
        if let Err(error) = self.record(&mut inner, now, closed) {
            eprintln!("deck-service: 解けた止まりの判断待ちを閉じられない: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::PrReview;

    use super::super::merge_queue::adoption::Unadopted;
    use super::*;
    use crate::service::quoted::TRICKY;
    use deck_api::{
        AgentSession, BindingTarget, Freshness, HostId, LinkOrigin, OwnedProcess, Ownership,
        Provider, RepoRef, TrackLink, WorkBinding, WorkSummary,
    };

    const T: i64 = 1_796_117_400;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn project() -> ProjectId {
        ProjectId("p".into())
    }

    fn track(id: &str, column: Column, issue: u32) -> Track {
        Track {
            id: TrackId(id.into()),
            project: project(),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn work(issue: u32, pr: Option<(u32, PrState, Option<CiState>, &str)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: project(),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state, ci, head)| PrRef {
                number,
                url: format!("https://github.com/o/r/pull/{number}"),
                state,
                head_sha: Some(head.into()),
                ci,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: Some(id.into()),
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }

    fn bind(session: &str, track: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        }
    }

    /// Codex の `interrupted` は終わる途中だけなので、続けられる「中断」と言わない。
    #[test]
    fn a_leaving_codex_is_not_called_interrupted() {
        let mut work = session("w", SessionState::Interrupted);
        let detail =
            |work: &AgentSession| left_detail(Some(work), true, &LeftPr::Nothing, str::to_owned);
        assert!(detail(&work).contains("中断したまま"));
        work.provider = Provider::Codex;
        assert!(detail(&work).contains("終わらせている途中"));
    }

    /// 見張りの外の条件。
    struct World {
        noticed: BTreeMap<TrackId, Timestamp>,
        has_dot: bool,
        startable: bool,
        busy: bool,
        limited: bool,
        fix_stopped: HashSet<GitHubItem>,
        held: bool,
        moved: HashMap<SessionId, Timestamp>,
        cloud: HashSet<TrackId>,
        queued: HashSet<TrackId>,
        waits: BTreeMap<TrackId, Unstarted>,
        unadopted: UnadoptedPrs,
        removed: bool,
        stuck: StuckPrs,
        importing: bool,
        /// 開いている知らせを、行の文でしか見分けられないものにする（2件以上を並べた知らせと同じ）。
        by_text: bool,
    }

    impl World {
        fn new() -> Self {
            Self {
                noticed: BTreeMap::new(),
                has_dot: true,
                startable: true,
                busy: false,
                limited: false,
                fix_stopped: HashSet::new(),
                held: false,
                moved: HashMap::new(),
                cloud: HashSet::new(),
                queued: HashSet::new(),
                waits: BTreeMap::new(),
                unadopted: UnadoptedPrs::default(),
                removed: false,
                stuck: StuckPrs::default(),
                importing: false,
                by_text: false,
            }
        }

        fn plan(&self, watch: &mut StallWatch, state: &StoredState, now: Timestamp) -> Plan {
            let mut todo: BTreeMap<&ProjectId, Vec<&Track>> = BTreeMap::new();
            for track in state.tracks.iter().filter(|t| t.column == Column::Todo) {
                todo.entry(&track.project).or_default().push(track);
            }
            let has_dot = |_: &ProjectId| self.has_dot;
            let startable = |_: &ProjectId| self.startable;
            let busy = |_: &ProjectId| self.busy;
            let limited = |_: &ProjectId| self.limited;
            let held = |_: &ProjectId| self.held;
            let moved_at = |id: &SessionId| self.moved.get(id).copied();
            let cloud = |id: &TrackId| self.cloud.contains(id);
            let queued = |id: &TrackId| self.queued.contains(id);
            watch.plan(
                state,
                now,
                &Inputs {
                    todo: &todo,
                    noticed: &self.noticed,
                    has_dot: &has_dot,
                    startable: &startable,
                    busy: &busy,
                    limited: &limited,
                    held: &held,
                    pressed: &|_| false,
                    moved_at: &moved_at,
                    cloud: &cloud,
                    queued: &queued,
                    waits: &self.waits,
                    unadopted: &self.unadopted,
                    removed: &|_| self.removed,
                    stopped: &|_| false,
                    importing: &|_| self.importing,
                    fix_stopped: &|pr| self.fix_stopped.contains(pr),
                    configured: None,
                    stuck: &self.stuck,
                },
            )
        }
    }

    fn attention(id: &str, created_at: Timestamp) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask: "どちらにしますか".into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at,
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    /// 並べた止まりが解けて前の判断待ちを閉じたところで停止しても、残りは再開後の回で知らせる（#773）。
    #[test]
    fn a_pause_while_looking_leaves_the_stall_for_the_next_round() {
        let h = super::super::board_sync::tests::harness();
        let stall = |key: &str| Stall {
            key: key.into(),
            project: ProjectId("deck".into()),
            kind: StallKind::Pr,
            line: key.into(),
            work: None,
            session: None,
        };
        let plan = |key: &str| Plan {
            stalls: vec![stall(key)],
            ..Plan::default()
        };
        let state = || lock(&h.service.inner).store.state().unwrap();
        h.service.report_stalls(&state(), &plan("a"), at(0));
        assert_eq!(state().open_attention.len(), 1);
        h.service.bot_test_pause_now();
        h.service.report_stalls(&state(), &plan("b"), at(60));
        assert!(state().open_attention.is_empty());
        assert_eq!(h.service.bot_drive().unwrap(), deck_api::BotPhase::Paused);
        h.service.bot_test_command(deck_api::BotOperation::Resume);
        h.service.report_stalls(&state(), &plan("b"), at(120));
        assert_eq!(state().open_attention.len(), 1);
    }

    /// CI の通った PR が、いっとき検査を読めなくなっても、止まりの時計は進め直さない（#1346）。
    #[test]
    fn unreadable_checks_do_not_restart_the_green_clock() {
        let green = work(
            3,
            Some((9, PrState::Open, Some(CiState::Passed), "0123456789")),
        );
        let mut state = StoredState {
            tracks: vec![track("c", Column::Preview, 3)],
            works: vec![green.clone()],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let started = watch.file.green.clone();
        assert!(!started.is_empty());
        let pr = state.works[0].pr.as_mut().unwrap();
        pr.ci = None;
        pr.ci_note = Some(deck_api::CiNote {
            kind: CiNoteKind::Unreadable,
            reason: None,
        });
        world.plan(&mut watch, &state, at(5 * 60));
        assert_eq!(watch.file.green, started);
        state.works = vec![green];
        world.plan(&mut watch, &state, at(10 * 60));
        assert_eq!(watch.file.green, started);
    }

    /// CI の落ちた PR を一時読めなくなっても、取り残しの時計と知らせは変わらない（#1346）。
    #[test]
    fn unreadable_checks_keep_the_left_clock_and_notices() {
        let failed = work(
            1,
            Some((11, PrState::Open, Some(CiState::Failed), "aaaaaaaa1")),
        );
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            works: vec![failed.clone()],
            sessions: vec![session("s1", SessionState::Idle)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        assert_eq!(
            world
                .plan(&mut watch, &state, at(30 * 60))
                .dot_notices
                .len(),
            1
        );
        assert_eq!(
            keys(&world.plan(&mut watch, &state, at(60 * 60))),
            ["left:a"]
        );
        watch.file.reported.insert("left:a".into());
        let clocks = (watch.file.left.clone(), watch.file.left_told.clone());

        let pr = state.works[0].pr.as_mut().unwrap();
        pr.ci = None;
        pr.ci_note = Some(deck_api::CiNote {
            kind: CiNoteKind::Unreadable,
            reason: None,
        });
        let plan = world.plan(&mut watch, &state, at(65 * 60));
        assert!(
            plan.stalls.is_empty() && plan.dot_notices.is_empty(),
            "{plan:?}"
        );
        let held = (project(), StallKind::Left, "left:a".to_owned());
        assert_eq!(plan.held, [held]);
        assert_eq!(
            (watch.file.left.clone(), watch.file.left_told.clone()),
            clocks
        );

        state.works = vec![failed];
        let plan = world.plan(&mut watch, &state, at(70 * 60));
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
        assert_eq!(keys(&plan), ["left:a"]);
        assert_eq!((watch.file.left, watch.file.left_told), clocks);
    }

    /// 覚えのファイルを失って起動しても、並べた止まりが続いていれば、閉じて鳴らし直さない（#894）。
    #[test]
    fn a_lost_memory_is_rebuilt_from_the_open_notices() {
        let mut failed = session("f", SessionState::Failed);
        failed.name = Some("直す: 一覧".into());
        let state = StoredState {
            tracks: vec![
                track("fix: a", Column::Todo, 1),
                track("b", Column::InProgress, 2),
                track("c", Column::Preview, 3),
                track("d", Column::InProgress, 4),
            ],
            works: vec![work(
                3,
                Some((9, PrState::Open, Some(CiState::Passed), "0123456789")),
            )],
            sessions: vec![failed, session("idle", SessionState::Idle)],
            bindings: vec![bind("f", "b"), bind("idle", "d")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.insert(TrackId("fix: a".into()), at(0));
        world.moved.insert(SessionId("f".into()), at(0));
        let h = super::super::board_sync::tests::harness();
        let mut watch = StallWatch::default();
        let mut plan = Plan::default();
        for minutes in (0..=120).step_by(5) {
            // Todo の知らせ直しは、送られたことにする。
            if minutes == 35 {
                world.noticed.insert(TrackId("fix: a".into()), at(35 * 60));
            }
            plan = world.plan(&mut watch, &state, at(minutes * 60));
        }
        let mut all = keys(&plan);
        all.sort_unstable();
        assert_eq!(
            all,
            ["left:d", "pr:o/r#9:0123456@p", "session:f", "todo:fix: a"]
        );
        let open = || lock(&h.service.inner).store.state().unwrap().open_attention;
        h.service.report_stalls(&state, &plan, at(120 * 60));
        let before = open();
        assert_eq!(before.len(), 4);

        // ファイルのない所で起動し直す。
        let state = StoredState {
            open_attention: before.clone(),
            ..state
        };
        let home = tempfile::tempdir().unwrap();
        for minutes in (125..=180).step_by(5) {
            if minutes == 125 {
                *lock(&h.service.stall_watch) = StallWatch::open(home.path());
            }
            let plan = {
                let mut watch = lock(&h.service.stall_watch);
                world.plan(&mut watch, &state, at(minutes * 60))
            };
            assert!(plan.renotice.is_empty(), "{plan:?}");
            h.service.report_stalls(&state, &plan, at(minutes * 60));
            assert_eq!(open(), before, "{minutes}分");
        }
        // 戻した覚えはファイルに残り、次の起動では戻し直さない。
        assert!(!StallWatch::open(home.path()).lost);
        // 解ければ閉じる。
        let state = StoredState {
            tracks: vec![],
            ..state
        };
        let plan = {
            let mut watch = lock(&h.service.stall_watch);
            world.plan(&mut watch, &state, at(185 * 60))
        };
        h.service.report_stalls(&state, &plan, at(185 * 60));
        assert!(open().is_empty());
    }

    /// 利用者に知らせた Todo の Track は、始まるまで知らせを閉じない（#894）。Todo の知らせの時刻は、6時間
    /// ごとの送り直しで進み、覚えのフォルダごと失えばなくなる。
    #[test]
    fn a_reported_todo_track_stays_open_until_it_starts() {
        let id = || TrackId("a".into());
        let todo = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        for lost in [false, true] {
            for noticed in [None, Some(125 * 60)] {
                let h = super::super::board_sync::tests::harness();
                let open = || lock(&h.service.inner).store.state().unwrap().open_attention;
                let home = tempfile::tempdir().unwrap();
                let mut world = World::new();
                let round = |world: &World, state: &StoredState, minutes: i64| {
                    let state = StoredState {
                        open_attention: open(),
                        ..state.clone()
                    };
                    let now = at(minutes * 60);
                    let plan = world.plan(&mut lock(&h.service.stall_watch), &state, now);
                    h.service.report_stalls(&state, &plan, now);
                    plan
                };
                *lock(&h.service.stall_watch) = StallWatch::open(home.path());
                world.noticed.insert(id(), at(0));
                round(&world, &todo, 30);
                world.noticed.insert(id(), at(35 * 60));
                round(&world, &todo, 65);
                let before = open();
                assert_eq!(before.len(), 1);
                if lost {
                    fs::remove_file(home.path().join("stall_watch.json")).unwrap();
                    *lock(&h.service.stall_watch) = StallWatch::open(home.path());
                }
                world.noticed.clear();
                if let Some(secs) = noticed {
                    world.noticed.insert(id(), at(secs));
                }
                for minutes in (125..=200).step_by(5) {
                    if minutes == 135 {
                        world.noticed.entry(id()).or_insert(at(135 * 60));
                    }
                    let plan = round(&world, &todo, minutes);
                    assert!(plan.renotice.is_empty(), "{plan:?}");
                    assert_eq!(open(), before, "{lost} {noticed:?} {minutes}分");
                }
                // 始まれば閉じる。
                round(&world, &StoredState::default(), 205);
                assert!(open().is_empty());
            }
        }
    }

    /// 見張りを1回通し、開いている判断待ちを返す。
    fn round(service: &Service, world: &World, state: &StoredState, secs: i64) -> Vec<String> {
        let open = || lock(&service.inner).store.state().unwrap().open_attention;
        let mut state = StoredState {
            open_attention: open(),
            ..state.clone()
        };
        if world.by_text {
            state
                .open_attention
                .iter_mut()
                .for_each(|a| a.session = None);
        }
        let plan = world.plan(&mut lock(&service.stall_watch), &state, at(secs));
        service.report_stalls(&state, &plan, at(secs));
        let asks = open().into_iter().map(|a| a.ask);
        asks.map(|ask| ask.lines().skip(1).collect::<Vec<_>>().join("/"))
            .collect()
    }

    fn close_reason(service: &Service, id: &AttentionId) -> String {
        format!(
            "{:?}",
            lock(&service.inner).store.attention(id).unwrap().answer
        )
    }

    fn open_id(service: &Service) -> AttentionId {
        let open = lock(&service.inner).store.state().unwrap().open_attention;
        assert_eq!(open.len(), 1);
        open[0].id.clone()
    }

    /// 知らせは、並べた止まりだけで閉じる。利用者が閉じた知らせの Track がまだ始まっていなくても、別の Track の
    /// 解けた知らせを残さず、次の止まりも黙らせない（#894）。前の版が開いた知らせ（`listed` がない）でも同じ。
    #[test]
    fn a_notice_follows_only_the_stalls_it_lists() {
        for old_version in [false, true] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let state = |ids: &[&str]| StoredState {
                tracks: ids.iter().map(|id| track(id, Column::Todo, 1)).collect(),
                ..StoredState::default()
            };
            let mut world = World::new();
            // 前に知らせ直してあり、`secs` に送られたことにする。
            let noticed = |world: &mut World, id: &str, secs: i64| {
                let mut watch = lock(&service.stall_watch);
                watch.file.nudged.insert(TrackId(id.into()), at(-60));
                world.noticed.insert(TrackId(id.into()), at(secs));
            };
            noticed(&mut world, "a", 0);
            assert!(round(service, &world, &state(&["a"]), 1800)[0].contains("「a」"));
            service.close_stall(&open_id(service), at(1801));
            // `a` の知らせ直しを待つ間に、`b` だけの知らせが開く。
            noticed(&mut world, "a", 1900);
            noticed(&mut world, "b", 0);
            let asks = round(service, &world, &state(&["a", "b"]), 2100);
            assert!(
                asks[0].contains("「b」") && !asks[0].contains("「a」"),
                "{asks:?}"
            );
            if old_version {
                lock(&service.stall_watch).file.listed.clear();
            }
            assert_eq!(round(service, &world, &state(&["a", "b"]), 2400), asks);
            let shown = open_id(service);
            // `b` が始まれば閉じ、`c` が止まれば知らせる。閉じられた `a` は知らせ直さない。
            assert!(round(service, &world, &state(&["a"]), 2700).is_empty());
            assert!(close_reason(service, &shown).contains("止まりが解けた"));
            assert!(round(service, &world, &state(&["a"]), 4200).is_empty());
            noticed(&mut world, "a", 4300);
            noticed(&mut world, "c", 0);
            let asks = round(service, &world, &state(&["a", "c"]), 4500);
            assert!(asks[0].contains("「c」"), "{asks:?}");
        }
    }

    /// まだ見ていないリポジトリの PR が並んだ知らせでも、増えた PR を並べて出し直す。見えたら、また並べる。
    #[test]
    fn a_hidden_repository_does_not_hold_back_a_new_stuck_review() {
        let h = super::super::board_sync::tests::harness();
        let (service, state) = (&h.service, StoredState::default());
        let mut world = World::new();
        world.stuck.prs = vec![stuck("a", 1), stuck("b", 1)];
        assert!(round(service, &world, &state, 0).is_empty());
        let asks = round(service, &world, &state, 3600);
        assert!(asks[0].contains("o/a#1") && asks[0].contains("o/b#1"));
        world.stuck.prs = vec![stuck("a", 1), stuck("a", 2)];
        world.stuck.unseen = HashSet::from(["o/b".to_owned()]);
        assert_eq!(round(service, &world, &state, 3900), asks);
        let asks = round(service, &world, &state, 7500);
        assert!(asks[0].contains("o/a#1") && asks[0].contains("o/a#2"));
        world.stuck.prs.push(stuck("b", 1));
        world.stuck.unseen.clear();
        let asks = round(service, &world, &state, 7500 + 3600);
        for name in ["o/a#1", "o/a#2", "o/b#1"] {
            assert!(asks[0].contains(name), "{asks:?}");
        }
    }

    /// 並べた PR がまだ見えないだけのときは、解けたとは書かない。
    #[test]
    fn a_notice_replaced_while_its_repository_is_hidden_does_not_say_solved() {
        let h = super::super::board_sync::tests::harness();
        let (service, state) = (&h.service, StoredState::default());
        let mut world = World::new();
        world.stuck.prs = vec![stuck("b", 1)];
        round(service, &world, &state, 0);
        assert!(round(service, &world, &state, 3600)[0].contains("o/b#1"));
        let first = open_id(service);
        world.stuck.prs = vec![stuck("a", 1)];
        world.stuck.unseen = HashSet::from(["o/b".to_owned()]);
        round(service, &world, &state, 3900);
        let asks = round(service, &world, &state, 7500);
        assert!(asks[0].contains("o/a#1"), "{asks:?}");
        let why = close_reason(service, &first);
        assert!(why.contains("増えた") && !why.contains("解けた"), "{why}");
    }

    /// Open で知らせた PR を Draft に戻しても、同じ head のまま続いていれば、知らせを閉じて出し直さない（#1456）。
    #[test]
    fn a_reported_pr_turned_back_to_draft_keeps_its_notice() {
        let h = super::super::board_sync::tests::harness();
        let mut state = StoredState {
            tracks: vec![track("a", Column::Preview, 1)],
            works: vec![work(
                1,
                Some((9, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            ..StoredState::default()
        };
        let world = World::new();
        assert!(round(&h.service, &world, &state, 0).is_empty());
        assert_eq!(round(&h.service, &world, &state, 3600).len(), 1);
        let first = open_id(&h.service);
        state.works[0].pr.as_mut().unwrap().state = PrState::Draft;
        for minutes in (65..=200).step_by(5) {
            round(&h.service, &world, &state, minutes * 60);
            assert_eq!(open_id(&h.service), first, "{minutes}分");
        }
        state.works[0].pr.as_mut().unwrap().state = PrState::Merged;
        assert!(round(&h.service, &world, &state, 205 * 60).is_empty());
    }

    /// 取り残しを知らせたあとに dot が利用者へ質問を開いても、動き出すまでは解けたことにしない（#1456）。
    #[test]
    fn a_question_after_the_notice_does_not_close_a_left_notice() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Idle)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        for minutes in [0, 30] {
            assert!(round(service, &world, &state, minutes * 60).is_empty());
        }
        assert_eq!(round(service, &world, &state, 3600).len(), 1);
        let ask = DeckEvent::AttentionOpened(attention("dot-ask:project-p:1", at(3700)));
        lock(&service.inner)
            .store
            .commit(at(3700), vec![ask])
            .unwrap();
        for minutes in (65..=120).step_by(5) {
            assert_eq!(round(service, &world, &state, minutes * 60).len(), 2);
        }
        state.sessions[0].state = SessionState::Working;
        assert_eq!(round(service, &world, &state, 125 * 60).len(), 1);
    }

    /// 覚えを失い、同じ文の Track がどれを知らせたのか分からなければ、知らせが閉じたあとも止まっているものを
    /// もう1回知らせる（#1456）。知らせが開いている間は、閉じて鳴らし直さない。
    #[test]
    fn a_lost_memory_does_not_silence_a_track_with_the_same_text() {
        for same in [true, false] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let mut state = StoredState {
                tracks: vec![track("a", Column::InProgress, 1)],
                sessions: vec![
                    session("s1", SessionState::Idle),
                    session("s2", SessionState::Idle),
                ],
                bindings: vec![bind("s1", "a"), bind("s2", "b")],
                ..StoredState::default()
            };
            let mut world = World::new();
            world.has_dot = false;
            assert!(round(service, &world, &state, 0).is_empty());
            assert_eq!(round(service, &world, &state, 1800).len(), 1);
            let first = open_id(service);
            if same {
                let mut twin = track("b", Column::InProgress, 1);
                twin.title = "a".into();
                state.tracks.push(twin);
            }
            let home = tempfile::tempdir().unwrap();
            *lock(&service.stall_watch) = StallWatch::open(home.path());
            for minutes in [35, 40, 75] {
                round(service, &world, &state, minutes * 60);
                assert_eq!(open_id(service), first);
            }
            // もう1度起動し直しても、分からないままにする。
            *lock(&service.stall_watch) = StallWatch::open(home.path());
            service.close_stall(&first, at(76 * 60));
            let asks = round(service, &world, &state, 80 * 60);
            assert_eq!(asks.len(), usize::from(same), "{asks:?}");
            assert_eq!(round(service, &world, &state, 85 * 60), asks);
            // 出し直したものは分かっているので、閉じればもう知らせない。
            if same {
                service.close_stall(&open_id(service), at(86 * 60));
            }
            assert!(round(service, &world, &state, 90 * 60).is_empty());
        }
    }

    /// 並べたか分からなかった Track でも、あとの知らせに並べたら、知らせた印を外さない（#1456）。
    #[test]
    fn a_track_of_unsure_memory_listed_again_is_told_only_once() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut twin = track("b", Column::InProgress, 1);
        twin.title = "a".into();
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1), twin],
            sessions: vec![
                session("s1", SessionState::Idle),
                session("s2", SessionState::Working),
            ],
            bindings: vec![bind("s1", "a"), bind("s2", "b")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.by_text = true;
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        let first = open_id(service);
        // どちらも並べたかもしれない。`a` は動いてからまた止まり、`b` はそのあと動く。
        state.sessions[1].state = SessionState::Idle;
        round(service, &world, &state, 35 * 60);
        for (minutes, moving) in [(40, true), (45, false), (75, false)] {
            state.sessions[0].state = match moving {
                true => SessionState::Working,
                false => SessionState::Idle,
            };
            round(service, &world, &state, minutes * 60);
            assert_eq!(open_id(service), first, "{minutes}分");
        }
        state.sessions[1].state = SessionState::Working;
        round(service, &world, &state, 80 * 60);
        let second = open_id(service);
        assert_ne!(first, second);
        for minutes in [85, 90] {
            round(service, &world, &state, minutes * 60);
            assert_eq!(open_id(service), second);
        }
    }

    /// dot のいない企画の、止まったままの Track。Track と同じ番号のセッションがつながる。
    fn left_world(titles: &[&str]) -> (World, StoredState) {
        let mut state = StoredState::default();
        for (n, title) in titles.iter().enumerate() {
            let mut left = track(&format!("t{n}"), Column::InProgress, 1);
            left.title = (*title).into();
            state.tracks.push(left);
            state
                .sessions
                .push(session(&format!("s{n}"), SessionState::Idle));
            state
                .bindings
                .push(bind(&format!("s{n}"), &format!("t{n}")));
        }
        let mut world = World::new();
        world.has_dot = false;
        (world, state)
    }

    /// 並べた止まりの一部しか分からない覚えは信じず、続いている止まりの知らせを閉じない（#1456）。前の版は、
    /// 一部しか分からなくても `listed` に残した。
    #[test]
    fn a_partly_known_notice_is_not_closed_while_a_stall_goes_on() {
        let many: Vec<String> = (0..12).map(|n| format!("題{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        for (titles, renamed, by_old_version) in [
            (vec!["a", "b"], Some(1), true),
            (vec!["a", "a"], Some(1), false),
            (many, None, true),
        ] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let (world, mut state) = left_world(&titles);
            round(service, &world, &state, 0);
            assert_eq!(round(service, &world, &state, 1800).len(), 1);
            let first = open_id(service);
            // 分かる分：題を変えたものと、「ほか N 件」に入ったものを除く。
            let known = if renamed.is_some() { 1 } else { MAX_LINES };
            if let Some(n) = renamed {
                state.tracks[n].title = "変えた題".into();
            }
            {
                let file = &mut lock(&service.stall_watch).file;
                file.version = 1;
                file.listed.clear();
                if by_old_version {
                    let keys = (0..known).map(|n| format!("left:t{n}")).collect();
                    file.listed.insert(first.clone(), keys);
                }
            }
            round(service, &world, &state, 2100);
            for session in &mut state.sessions[..known] {
                session.state = SessionState::Working;
            }
            for secs in [2400, 2700] {
                round(service, &world, &state, secs);
                assert_eq!(open_id(service), first, "{titles:?}");
            }
            for session in &mut state.sessions {
                session.state = SessionState::Working;
            }
            assert!(round(service, &world, &state, 3000).is_empty());
        }
    }

    /// 並べたか分からなかった Track も、あとの知らせに並べたら、すぐ閉じられても鳴らし直さない（#1456）。
    #[test]
    fn a_track_listed_after_an_unsure_recall_is_known() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (mut world, mut state) = left_world(&["a", "a"]);
        world.by_text = true;
        state.sessions[1].state = SessionState::Working;
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        state.sessions[1].state = SessionState::Idle;
        round(service, &world, &state, 2100);
        let first = open_id(service);
        // `t0` が動いてまた止まり、そのあと `t1` が動くと、`t0` だけの知らせに替わる。
        state.sessions[0].state = SessionState::Working;
        round(service, &world, &state, 2400);
        state.sessions[0].state = SessionState::Idle;
        round(service, &world, &state, 2700);
        round(service, &world, &state, 4500);
        assert_eq!(open_id(service), first);
        state.sessions[1].state = SessionState::Working;
        round(service, &world, &state, 4800);
        let second = open_id(service);
        assert_ne!(first, second);
        service.close_stall(&second, at(4900));
        for secs in [5100, 5400] {
            assert!(round(service, &world, &state, secs).is_empty());
        }
    }

    /// 1件だけの知らせは、覚えを失っても、付いているセッションから並べた止まりが分かる（#1575）。
    #[test]
    fn a_single_notice_is_recalled_by_its_session() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (world, mut state) = left_world(&["a", "a"]);
        state.sessions[1].state = SessionState::Working;
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        state.sessions[1].state = SessionState::Idle;
        round(service, &world, &state, 2100);
        let first = open_id(service);
        assert!(lock(&service.stall_watch).file.unsure.is_empty());
        // `t0` は知らせてあるので鳴らし直さず、`t1` は自分の時計で知らせる。
        service.close_stall(&first, at(2200));
        assert!(round(service, &world, &state, 2400).is_empty());
        state.sessions[0].state = SessionState::Working;
        assert_eq!(round(service, &world, &state, 3900).len(), 1);
        let second = open_id(service);
        let second = lock(&service.inner).store.attention(&second);
        assert_eq!(second.unwrap().session, Some(SessionId("s1".into())));
    }

    /// 失敗の知らせも、付いているセッションから分かる（#1575）。
    #[test]
    fn a_single_failure_notice_is_recalled_by_its_session() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (mut world, mut state) = left_world(&["a", "a"]);
        for s in &mut state.sessions {
            s.name = None;
        }
        state.sessions[0].state = SessionState::Failed;
        state.sessions[1].state = SessionState::Working;
        world.moved.insert(SessionId("s0".into()), at(0));
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        // 知らせのすぐ前に失敗していて、まだ知らせていなかった。
        state.sessions[1].state = SessionState::Failed;
        world.moved.insert(SessionId("s1".into()), at(1700));
        round(service, &world, &state, 2100);
        let file = &lock(&service.stall_watch).file;
        assert!(file.unsure.is_empty());
        assert_eq!(file.reported, ["session:s0".to_owned()].into());
    }

    /// 並べた止まりの Track が、知らせのあとで終わったか、しまったか、失敗から3日を過ぎても、並べていない同じ文の
    /// 止まりを、並べたものと取り違えない（#1575）。
    #[test]
    fn a_listed_track_that_ended_does_not_silence_its_twin() {
        // 並べた失敗の時刻（なければ取り残し）。知らせのあとで終わったか。しまったか。
        for (failed_at, done, archived) in [
            (Some(0), true, false),
            (Some(0), false, true),
            (Some(2500 - FAILED_LOOKBACK_SECS), false, false),
            (None, true, false),
            (None, false, true),
        ] {
            let case = format!("{failed_at:?} {done} {archived}");
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let (mut world, mut state) = left_world(&["a", "a"]);
            world.by_text = true;
            state.sessions[1].state = SessionState::Working;
            if let Some(secs) = failed_at {
                state.sessions.iter_mut().for_each(|s| s.name = None);
                state.sessions[0].state = SessionState::Failed;
                world.moved.insert(SessionId("s0".into()), at(secs));
            }
            round(service, &world, &state, 600);
            // 失敗は 600 秒に、取り残しは 2400 秒に知らせる。
            assert_eq!(round(service, &world, &state, 2400).len(), 1, "{case}");
            let first = open_id(service);
            *lock(&service.stall_watch) = StallWatch {
                lost: true,
                ..StallWatch::default()
            };
            state.sessions[1].state = SessionState::Idle;
            if failed_at.is_some() {
                state.sessions[1].state = SessionState::Failed;
                world.moved.insert(SessionId("s1".into()), at(500));
            }
            if done {
                state.tracks[0].column = Column::Done;
                state.tracks[0].updated_at = at(2500);
            }
            state.tracks[0].archived_at = archived.then(|| at(2500));
            // 並べた止まりが解けたので Deck が閉じることも、開いたままで利用者が閉じることもある。
            if !round(service, &world, &state, 2700).is_empty() {
                service.close_stall(&first, at(2800));
            }
            let kind = parse_id(&first).unwrap().0;
            let told = (1..=12).any(|n| {
                round(service, &world, &state, 2700 + n * 300);
                let open = lock(&service.inner).store.state().unwrap().open_attention;
                open.iter().any(|a| parse_id(&a.id).unwrap().0 == kind)
            });
            assert!(told, "{case}");
        }
    }

    /// 前の版が覚えを失って、同じ文の止まりにも知らせた印を付けていても、1件だけの知らせが閉じれば、並べて
    /// いなかった方だけを知らせる（#1575）。知らせを利用者が閉じても、並べた方が解けて Deck が閉じても同じ。
    #[test]
    fn an_old_single_notice_does_not_silence_its_twin() {
        // 前の版の間に並べた方が解けたか。入れ替えの間に終わったか。利用者が閉じたあとに動くのはどちらか。
        for (gone, done, moves) in [
            (false, false, 0),
            (false, false, 1),
            (true, false, 0),
            (false, true, 0),
        ] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let (world, mut state) = left_world(&["a", "a"]);
            state.sessions[1].state = SessionState::Working;
            round(service, &world, &state, 0);
            assert_eq!(round(service, &world, &state, 1800).len(), 1);
            let first = open_id(service);
            state.sessions[1].state = SessionState::Idle;
            round(service, &world, &state, 2100);
            {
                let file = &mut lock(&service.stall_watch).file;
                file.version = 1;
                let both = BTreeSet::from(["left:t0".to_owned(), "left:t1".into()]);
                file.reported.extend(both.iter().cloned());
                file.listed.insert(first.clone(), both);
                if gone {
                    file.reported.remove("left:t0");
                }
            }
            if gone {
                state.sessions[0].state = SessionState::Working;
            }
            if done {
                state.tracks[0].column = Column::Done;
            }
            round(service, &world, &state, 3900);
            if !gone && !done {
                assert_eq!(open_id(service), first);
                service.close_stall(&first, at(4000));
                state.sessions[moves].state = SessionState::Working;
            }
            // 並べた `t0` が止まったままでも、鳴らし直さない。並べていない `t1` は知らせる。
            let asks: Vec<_> = (4200..=6000)
                .step_by(300)
                .map(|secs| round(service, &world, &state, secs))
                .collect();
            let told = usize::from(moves == 0);
            assert!(asks.iter().all(|a| a.len() == told), "{asks:?}");
            if told == 1 {
                let id = open_id(service);
                assert_ne!(id, first);
                let open = lock(&service.inner).store.attention(&id).unwrap();
                assert_eq!(open.session, Some(SessionId("s1".into())));
            }
        }
    }

    /// 同じ Issue をつないだ同じ題の Track はセッションも共有するので、セッションでは見分けない（#1575）。
    #[test]
    fn a_shared_session_does_not_tell_twins_apart() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (world, mut state) = left_world(&["a", "a"]);
        state.sessions.pop();
        state.bindings[1] = bind("s0", "t1");
        state.tracks[1].column = Column::Todo;
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        state.tracks[1].column = Column::InProgress;
        round(service, &world, &state, 2100);
        assert_eq!(lock(&service.stall_watch).file.unsure.len(), 1);
        service.close_stall(&open_id(service), at(2200));
        assert_eq!(round(service, &world, &state, 3900).len(), 1);
    }

    /// 前の版が覚えを失って残した `listed` は、数が行と合っていても、並べたか分からない止まりを含みうる
    /// （#1575）。題を変えた止まりの分と、同じ題の Track の分が入れ替わる。
    #[test]
    fn an_old_list_of_the_right_size_can_still_be_unsure() {
        for told in [&["left:t0", "left:t1"][..], &["left:t0", "left:t2"][..]] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let (world, mut state) = left_world(&["a", "a", "x"]);
            state.sessions[1].state = SessionState::Working;
            round(service, &world, &state, 0);
            assert_eq!(round(service, &world, &state, 1800).len(), 1);
            let first = open_id(service);
            state.sessions[1].state = SessionState::Idle;
            state.tracks[2].title = "変えた題".into();
            round(service, &world, &state, 2100);
            {
                let file = &mut lock(&service.stall_watch).file;
                file.version = 1;
                let told: BTreeSet<String> = told.iter().map(|key| (*key).to_owned()).collect();
                // 前に別の知らせで知らせた `t1` の印は、並べた分とは別に残る。
                file.reported.extend(told.iter().cloned());
                file.reported.insert("left:t1".into());
                file.listed.insert(first.clone(), told);
            }
            round(service, &world, &state, 4200);
            assert_eq!(open_id(service), first);
            service.close_stall(&first, at(4300));
            // 分からないときだけ、もう1回知らせる。
            let asks = round(service, &world, &state, 4500);
            assert_eq!(
                asks.len(),
                usize::from(told.contains(&"left:t1")),
                "{asks:?}"
            );
        }
    }

    /// 並べたか分からない印は、前の版に戻して消えても、版を上げたら付け直す（#1456）。前の版が自分で覚えを
    /// 失ったときも同じ。
    #[test]
    fn unsure_stalls_stay_unsure_across_a_rollback() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (mut world, mut state) = left_world(&["a", "a"]);
        world.by_text = true;
        state.sessions[1].state = SessionState::Working;
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 1800).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        state.sessions[1].state = SessionState::Idle;
        round(service, &world, &state, 2100);
        round(service, &world, &state, 3900);
        {
            let file = &mut lock(&service.stall_watch).file;
            assert_eq!(file.unsure.len(), 1);
            file.unsure.clear();
            file.version = 1;
        }
        round(service, &world, &state, 4200);
        service.close_stall(&open_id(service), at(4300));
        assert_eq!(round(service, &world, &state, 4500).len(), 1);
        service.close_stall(&open_id(service), at(4600));
        assert!(round(service, &world, &state, 4800).is_empty());
    }

    /// 止まりに数えないもの（しまった Track、同じ Track の前の失敗）と文が同じでも、並べた止まりは分かる
    /// （#1456）。
    #[test]
    fn stalls_that_no_longer_count_do_not_make_a_notice_unsure() {
        let (mut lefts, mut left) = left_world(&["a", "a"]);
        left.tracks[1].archived_at = Some(at(-10));
        let failed = StoredState {
            tracks: vec![track("x", Column::InProgress, 1)],
            sessions: ["s1", "s2"]
                .map(|id| AgentSession {
                    name: None,
                    ..session(id, SessionState::Failed)
                })
                .to_vec(),
            bindings: vec![bind("s1", "x"), bind("s2", "x")],
            ..StoredState::default()
        };
        let mut fails = World::new();
        fails.moved.insert(SessionId("s1".into()), at(-600));
        fails.moved.insert(SessionId("s2".into()), at(0));
        lefts.has_dot = false;
        // 同じ題の、もう数えない Track（終わった、しまった、失敗が古い）に、同じ名前の失敗が残っている。
        let mut others = vec![];
        for (column, archived, failed_at) in [
            (Column::Done, None, 0),
            (Column::InProgress, Some(at(-10)), 0),
            (Column::Todo, None, -FAILED_LOOKBACK_SECS),
        ] {
            let mut twin = track("y", column, 1);
            twin.title = "x".into();
            twin.archived_at = archived;
            let mut state = failed.clone();
            state.tracks.push(twin);
            state.bindings[1] = bind("s2", "y");
            let mut world = World::new();
            world.moved.insert(SessionId("s1".into()), at(0));
            world.moved.insert(SessionId("s2".into()), at(failed_at));
            others.push((world, state));
        }
        for (mut world, state) in [(lefts, left), (fails, failed)].into_iter().chain(others) {
            world.by_text = true;
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            round(service, &world, &state, 600);
            assert_eq!(round(service, &world, &state, 2400).len(), 1);
            *lock(&service.stall_watch) = StallWatch {
                lost: true,
                ..StallWatch::default()
            };
            round(service, &world, &state, 2700);
            service.close_stall(&open_id(service), at(2800));
            for secs in (3000..=9000).step_by(300) {
                assert!(round(service, &world, &state, secs).is_empty());
            }
        }
    }

    /// 覚えを失ったとき、同じ文でも止まったばかりのものは、前から止まっていたことにしない（#1456）。
    #[test]
    fn a_fresh_failure_with_the_same_text_gets_its_own_clock() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut state = StoredState {
            tracks: vec![track("x", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Failed)],
            bindings: vec![bind("s1", "x"), bind("s2", "x")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        round(service, &world, &state, 600);
        assert_eq!(round(service, &world, &state, 2400).len(), 1);
        let first = open_id(service);
        let mut fresh = session("s2", SessionState::Failed);
        fresh.name = Some("s1".into());
        state.sessions.push(fresh);
        world.moved.insert(SessionId("s2".into()), at(2500));
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        round(service, &world, &state, 2700);
        service.close_stall(&first, at(2750));
        assert!(round(service, &world, &state, 3000).is_empty());
        // dot に知らせてから30分たてば、利用者に知らせる。
        round(service, &world, &state, 3300);
        assert!(round(service, &world, &state, 4800).is_empty());
        assert_eq!(round(service, &world, &state, 5100).len(), 1);
    }

    /// 1つのセッションが2つの Track に並んでも、並べた止まりだけで閉じる（#1456）。
    #[test]
    fn a_session_listed_twice_still_closes_by_its_own_key() {
        for lost in [false, true] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let mut state = StoredState {
                tracks: vec![
                    track("x", Column::InProgress, 1),
                    track("y", Column::InProgress, 2),
                ],
                sessions: vec![session("s1", SessionState::Failed)],
                bindings: vec![bind("s1", "x"), bind("s1", "y"), bind("z1", "z")],
                ..StoredState::default()
            };
            let mut world = World::new();
            world.has_dot = false;
            world.moved.insert(SessionId("s1".into()), at(0));
            let asks = round(service, &world, &state, 3600);
            assert_eq!(asks[0].split('/').count(), 2, "{asks:?}");
            let first = open_id(service);
            if lost {
                *lock(&service.stall_watch) = StallWatch {
                    lost: true,
                    ..StallWatch::default()
                };
                round(service, &world, &state, 3900);
            }
            assert_eq!(open_id(service), first);
            assert_eq!(lock(&service.stall_watch).file.listed[&first].len(), 1);
            // 知らせてあった別のセッションが残っていても、並べたセッションが解ければ閉じる。
            state.tracks.push(track("z", Column::InProgress, 3));
            state.sessions.push(session("z1", SessionState::Failed));
            world.moved.insert(SessionId("z1".into()), at(0));
            let known = "session:z1".to_owned();
            lock(&service.stall_watch).file.reported.insert(known);
            assert_eq!(round(service, &world, &state, 4200), asks);
            state.sessions[0].state = SessionState::Working;
            assert!(round(service, &world, &state, 4500).is_empty());
        }
    }

    /// 同じ題の2つの Track が同じ PR をつないでいても、並べた止まりは1つと分かる（#1456）。
    #[test]
    fn one_pr_linked_twice_is_not_unsure() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut twin = track("b", Column::Preview, 1);
        twin.title = "a".into();
        let state = StoredState {
            tracks: vec![track("a", Column::Preview, 1), twin],
            works: vec![work(
                1,
                Some((9, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            ..StoredState::default()
        };
        let world = World::new();
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 3600).len(), 1);
        *lock(&service.stall_watch) = StallWatch {
            lost: true,
            ..StallWatch::default()
        };
        round(service, &world, &state, 3900);
        service.close_stall(&open_id(service), at(4000));
        // 時計を数え直しても足りるだけ待っても、知らせ直さない。
        for secs in (4200..=12_000).step_by(300) {
            assert!(round(service, &world, &state, secs).is_empty());
        }
    }

    /// 前の版で知らせて、利用者が閉じた PR は、版を上げても知らせ直さない（#1456）。
    #[test]
    fn a_pr_told_and_closed_before_the_upgrade_is_not_told_again() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let state = StoredState {
            tracks: vec![track("a", Column::Preview, 1)],
            works: vec![work(
                1,
                Some((9, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            ..StoredState::default()
        };
        let world = World::new();
        round(service, &world, &state, 0);
        assert_eq!(round(service, &world, &state, 3600).len(), 1);
        service.close_stall(&open_id(service), at(3700));
        {
            let file = &mut lock(&service.stall_watch).file;
            file.version = 1;
            file.listed.clear();
            file.reported = BTreeSet::from(["pr:o/r#9:aaaaaaa".to_owned()]);
        }
        for secs in [3900, 4200] {
            assert!(round(service, &world, &state, secs).is_empty());
        }
    }

    /// 同じ PR を2つの企画の Track がつないでいて、先の Track が終わったら、もう片方の企画で知らせる（#1456）。
    #[test]
    fn a_pr_linked_from_two_projects_is_reported_for_the_one_left() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let link = TrackLink {
            item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(9))),
            origin: LinkOrigin::Auto,
        };
        let mut other = track("b", Column::Preview, 2);
        other.project = ProjectId("q".into());
        other.links = vec![link];
        let mut state = StoredState {
            tracks: vec![track("a", Column::Preview, 1), other],
            works: vec![work(
                1,
                Some((9, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            ..StoredState::default()
        };
        let world = World::new();
        round(service, &world, &state, 0);
        assert_eq!(
            round(service, &world, &state, 3600).len(),
            1,
            "1回だけ並べる"
        );
        assert!(open_id(service).0.starts_with("stall:pr:p:"));
        // 前の版の鍵（企画がない）で残した覚えは、直して使う。
        let forget_project = || {
            let mut watch = lock(&service.stall_watch);
            let old = BTreeSet::from(["pr:o/r#9:aaaaaaa".to_owned()]);
            for keys in watch.file.listed.values_mut() {
                *keys = old.clone();
            }
            watch.file.reported = old;
            watch.file.version = 1;
        };
        forget_project();
        let first = open_id(service);
        round(service, &world, &state, 3900);
        assert_eq!(open_id(service), first);
        // 版を上げる間に先の Track が終わっていても、知らせた企画の鍵に直す。
        forget_project();
        state.tracks[0].column = Column::Done;
        assert_eq!(round(service, &world, &state, 4200).len(), 1);
        assert!(open_id(service).0.starts_with("stall:pr:q:"));
    }

    /// 前の知らせで数えなくなった止まりは、開き直した知らせの閉じる理由に出さない（#894）。
    #[test]
    fn an_uncounted_stall_of_the_last_notice_is_not_the_reason_of_the_next() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let day = 24 * 60 * 60;
        let mut state = StoredState {
            tracks: vec![
                track("x", Column::InProgress, 1),
                track("z", Column::InProgress, 2),
            ],
            sessions: vec![session("x1", SessionState::Failed)],
            bindings: vec![bind("x1", "x"), bind("z1", "z")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.moved.insert(SessionId("x1".into()), at(0));
        assert!(round(service, &world, &state, 3600)[0].contains("「x」"));
        let first = open_id(service);
        state.sessions.push(session("z1", SessionState::Failed));
        world.moved.insert(SessionId("z1".into()), at(day));
        assert_eq!(round(service, &world, &state, day + 3600).len(), 1);
        assert_eq!(open_id(service), first);
        let asks = round(service, &world, &state, 3 * day);
        assert!(
            asks[0].contains("「z」") && !asks[0].contains("「x」"),
            "{asks:?}"
        );
        let why = close_reason(service, &first);
        assert!(
            why.contains("3日たった") && !why.contains("解けた"),
            "{why}"
        );
        let second = open_id(service);
        state.sessions.push(session("z2", SessionState::Working));
        state.bindings.push(bind("z2", "z"));
        assert!(round(service, &world, &state, 3 * day + 300).is_empty());
        let why = close_reason(service, &second);
        assert!(
            why.contains("止まりが解けた") && !why.contains("3日"),
            "{why}"
        );
        assert!(lock(&service.stall_watch).file.listed.len() <= 1);
    }

    /// 知らせた失敗を、あとから来た dot に知らせて待つ間も、解けたことにしない。
    #[test]
    fn a_reported_failure_stays_open_while_a_new_dot_is_told() {
        let h = super::super::board_sync::tests::harness();
        let state = StoredState {
            tracks: vec![track("x", Column::InProgress, 1)],
            sessions: vec![session("x1", SessionState::Failed)],
            bindings: vec![bind("x1", "x")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.moved.insert(SessionId("x1".into()), at(0));
        assert_eq!(round(&h.service, &world, &state, 3600).len(), 1);
        let first = open_id(&h.service);
        world.has_dot = true;
        for minutes in (65..=120).step_by(5) {
            round(&h.service, &world, &state, minutes * 60);
            assert_eq!(open_id(&h.service), first, "{minutes}分");
        }
    }

    /// 並べた止まりが別々の回に数えられなくなっても、閉じる理由に書く（#894）。
    #[test]
    fn uncounted_stalls_are_remembered_until_the_notice_closes() {
        let h = super::super::board_sync::tests::harness();
        let state = || lock(&h.service.inner).store.state().unwrap();
        let stall = |key: &str| Stall {
            key: key.into(),
            project: project(),
            kind: StallKind::Session,
            line: format!("{key}: x"),
            work: None,
            session: None,
        };
        let why = "失敗から3日たった作業セッション";
        // 見張りと同じく、知らせた印の残るものだけを、数えなくなったものにする。
        let round = |stalls: &[&str], uncounted: &[&str], secs: i64| {
            let mut plan = Plan {
                stalls: stalls.iter().map(|key| stall(key)).collect(),
                ..Plan::default()
            };
            for key in uncounted {
                let watch = lock(&h.service.stall_watch);
                watch.uncount(
                    &mut plan,
                    &project(),
                    StallKind::Session,
                    (*key).into(),
                    why,
                );
            }
            h.service.report_stalls(&state(), &plan, at(secs));
        };
        let reason = |id: &AttentionId| {
            let item = lock(&h.service.inner).store.attention(id).unwrap();
            format!("{:?}", item.answer)
        };
        let id = |state: StoredState| state.open_attention[0].id.clone();
        round(&["a", "b"], &[], 0);
        let first = id(state());
        round(&["b"], &["a"], 300);
        assert_eq!(id(state()), first);
        round(&[], &["a", "b"], 600);
        assert!(state().open_attention.is_empty());
        let text = reason(&first);
        assert!(
            text.contains(&format!("{why}なので、止まりに数えなくなった")),
            "{text}"
        );
        assert!(!text.contains("解けた"), "{text}");
        // 片方があとから解けたときは、どちらもあったと書く。
        round(&["c", "d"], &[], 900);
        let second = id(state());
        round(&["d"], &["c"], 1200);
        round(&[], &["c"], 1500);
        let text = reason(&second);
        assert!(text.contains(&format!("止まりが解けたか、{why}")), "{text}");
        // 閉じたあとは残さない。
        round(&[], &["c"], 1800);
        assert!(lock(&h.service.stall_watch).file.reported.is_empty());
    }

    /// 昔になった失敗は、解けたのではなく数えなくなっただけと分かるようにする（#894）。
    #[test]
    fn an_old_failure_is_uncounted_not_solved() {
        let state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("f", SessionState::Failed)],
            bindings: vec![bind("f", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("f".into()), at(0));
        let mut watch = StallWatch::default();
        let old = at(FAILED_LOOKBACK_SECS);
        // 知らせていないものは残さない。
        assert!(world.plan(&mut watch, &state, old).uncounted.is_empty());
        watch.file.reported.insert("session:f".into());
        let plan = world.plan(&mut watch, &state, old);
        let whys: Vec<&str> = plan.uncounted.values().copied().collect();
        assert_eq!(whys, ["失敗から3日たった作業セッション"]);
        let ask = "見出し\n- 一つ目: x\n- 二つ目: y";
        assert_eq!(closed_reason(ask, "止まりが解けた", &[]), "止まりが解けた");
        assert_eq!(
            closed_reason(ask, "止まりが解けた", &whys),
            "止まりが解けたか、失敗から3日たった作業セッションなので止まりに数えなくなった"
        );
        assert_eq!(
            closed_reason(ask, "止まりが解けた", &[whys[0], whys[0]]),
            "失敗から3日たった作業セッションなので、止まりに数えなくなった"
        );
        // 並べきれなかった分も数える。
        let ask = "見出し\n- 一つ目: x\n- ほか 2 件";
        assert!(closed_reason(ask, "止まりが解けた", &[whys[0], whys[0]]).contains("解けたか"));
        assert!(!closed_reason(ask, "止まりが解けた", &[whys[0]; 3]).contains("解けたか"));
    }

    fn keys(plan: &Plan) -> Vec<&str> {
        plan.stalls.iter().map(|s| s.key.as_str()).collect()
    }

    #[test]
    fn a_repository_counts_as_dropped_only_when_no_project_has_it() {
        let summary = |id: &str, repos: &[&str]| deck_api::ProjectSummary {
            id: ProjectId(id.into()),
            name: id.into(),
            column: Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: repos
                .iter()
                .map(|name| RepoRef {
                    owner: "o".into(),
                    name: (*name).into(),
                })
                .collect(),
            updated_at: None,
        };
        let old = RepoRef {
            owner: "o".into(),
            name: "old".into(),
        };
        let left = |projects: Vec<deck_api::ProjectSummary>| {
            let state = StoredState {
                projects,
                ..StoredState::default()
            };
            repo_left(&state, None, &project(), &old)
        };
        assert!(left(vec![summary("p", &["new"])]));
        assert!(!left(vec![summary("p", &["new", "OLD"])]));
        // 別の企画へ移したリポジトリは、そちらの取得で新しくなり続ける。
        assert!(!left(vec![summary("p", &["new"]), summary("q", &["old"])]));
        // 企画かリポジトリの一覧が分からなければ決めない。
        assert!(!left(vec![summary("p", &[])]));
        assert!(!left(vec![]));
        // 今の設定が分かれば、それで決める（#894）。保存の企画には、企画ごと設定から外したものの古い一覧が
        // 残り、設定を変えて起動した直後は、新しい企画がまだない。
        let state = StoredState {
            projects: vec![summary("p", &["old"])],
            ..StoredState::default()
        };
        let left =
            |known: &[deck_api::ProjectSummary]| repo_left(&state, Some(known), &project(), &old);
        assert!(left(&[summary("other", &["new"])]));
        assert!(left(&[summary("p", &["new"])]));
        assert!(!left(&[summary("p", &["OLD"])]));
        // 一覧を空にしたときも、もう取得しない（#1456）。
        assert!(left(&[summary("p", &[])]) && left(&[]));
        assert!(!left(&[summary("q", &["OLD"])]), "企画の ID を変えた");
    }

    #[test]
    fn a_todo_track_is_noticed_again_once_then_reported() {
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        let mut watch = StallWatch::default();
        // 知らせる前は、Todo の知らせに任せる。
        assert_eq!(world.plan(&mut watch, &state, at(7200)), Plan::default());
        world.noticed.insert(TrackId("a".into()), at(0));
        assert_eq!(world.plan(&mut watch, &state, at(29 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!(plan.renotice, [TrackId("a".into())]);
        assert!(plan.stalls.is_empty());
        // 知らせ直しが実際に送られるまでは数えない。
        assert_eq!(world.plan(&mut watch, &state, at(90 * 60)), Plan::default());
        // 送られてからは、もう知らせ直さず、30分で利用者に知らせる。
        world.noticed.insert(TrackId("a".into()), at(91 * 60));
        let plan = world.plan(&mut watch, &state, at(120 * 60));
        assert_eq!(plan, Plan::default());
        let plan = world.plan(&mut watch, &state, at(121 * 60));
        assert!(plan.renotice.is_empty());
        assert_eq!(keys(&plan), ["todo:a"]);
        assert!(
            plan.stalls[0].line.contains("「a」（#1）"),
            "{:?}",
            plan.stalls
        );
        // dot の作業が多い間は数えないが、解けたことにもしない。
        world.busy = true;
        let plan = world.plan(&mut watch, &state, at(130 * 60));
        assert!(plan.stalls.is_empty());
        assert_eq!(
            plan.held,
            [(project(), StallKind::Todo, "todo:a".to_owned())]
        );
        assert_eq!(watch.file.nudged.len(), 1);
    }

    #[test]
    fn a_todo_track_held_by_many_open_asks_is_not_a_stall() {
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.insert(TrackId("a".into()), at(0));
        world.held = true;
        let mut watch = StallWatch::default();
        // 判断待ちが多くて止めている間は、知らせ直しも利用者への知らせもしないが、解けたことにもしない。
        let plan = world.plan(&mut watch, &state, at(5 * 3600));
        assert!(
            plan.stalls.is_empty() && plan.renotice.is_empty(),
            "{plan:?}"
        );
        assert_eq!(
            plan.held,
            [(project(), StallKind::Todo, "todo:a".to_owned())]
        );
        // 止めるのを戻したら、いつもどおり見る。
        world.held = false;
        let plan = world.plan(&mut watch, &state, at(5 * 3600 + 60));
        assert_eq!(plan.renotice, [TrackId("a".into())]);
    }

    #[test]
    fn a_busy_dot_is_not_a_stall_and_an_unstartable_project_is_reported_after_an_hour() {
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.insert(TrackId("a".into()), at(0));
        world.busy = true;
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(5 * 3600));
        assert!(
            plan.stalls.is_empty() && plan.renotice.is_empty(),
            "{plan:?}"
        );
        world.busy = false;
        world.startable = false;
        let plan = world.plan(&mut watch, &state, at(59 * 60));
        assert!(plan.stalls.is_empty());
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(keys(&plan), ["todo:a"]);
        assert!(
            plan.stalls[0].line.contains("承認が要り"),
            "{:?}",
            plan.stalls
        );
        world.has_dot = false;
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert!(
            plan.stalls[0].line.contains("dot がいない"),
            "{:?}",
            plan.stalls
        );
    }

    /// 再起動で終わった Codex は、失敗と呼ばずに、始め直すよう知らせる（#90）。
    #[test]
    fn codex_ended_by_a_restart_is_not_called_a_failure() {
        let mut ended = session("s1", SessionState::Failed);
        super::super::restart_record::handled(
            &mut ended,
            at(0),
            deck_api::RestartAction::Left,
            super::super::restart_record::reason::EXECUTOR_GONE,
        );
        let state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![ended],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        let plan = world.plan(&mut StallWatch::default(), &state, at(3600));
        let text = &plan.dot_notices[0].1;
        assert!(
            text.contains("Deck の再起動で終わったまま") && text.contains("start_track_session"),
            "{text}"
        );
        assert!(!text.contains("失敗"), "{text}");
    }

    #[test]
    fn a_failed_session_is_told_to_the_dot_once_then_reported() {
        let mut state = StoredState {
            tracks: vec![
                track("a", Column::InProgress, 1),
                track("done", Column::Done, 2),
                track("alive", Column::InProgress, 3),
            ],
            sessions: vec![
                session("s1", SessionState::Failed),
                session("s2", SessionState::Failed),
                session("s3", SessionState::Failed),
                session("s4", SessionState::Working),
            ],
            bindings: vec![
                bind("s1", "a"),
                bind("s2", "done"),
                bind("s3", "alive"),
                bind("s4", "alive"),
            ],
            ..StoredState::default()
        };
        let mut world = World::new();
        for id in ["s1", "s2", "s3"] {
            world.moved.insert(SessionId(id.into()), at(0));
        }
        let mut watch = StallWatch::default();
        assert_eq!(world.plan(&mut watch, &state, at(9 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(10 * 60));
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let (to, text) = &plan.dot_notices[0];
        assert_eq!(to, &project());
        assert!(text.starts_with(WORKER_NOTICE), "{text}");
        assert!(
            text.contains("Track a") && text.contains("start_track_session"),
            "{text}"
        );
        assert!(plan.stalls.is_empty());
        assert!(
            world
                .plan(&mut watch, &state, at(39 * 60))
                .dot_notices
                .is_empty()
        );
        let plan = world.plan(&mut watch, &state, at(40 * 60));
        assert_eq!(keys(&plan), ["session:s1"]);
        assert_eq!(plan.stalls[0].session, Some(SessionId("s1".into())));
        // 始め直されたら止まりではなく、覚えも消える。
        state.sessions.push(session("s5", SessionState::Working));
        state.bindings.push(bind("s5", "a"));
        assert_eq!(world.plan(&mut watch, &state, at(50 * 60)), Plan::default());
        assert!(watch.file.failed.is_empty());
    }

    /// Codex の取り込み待ちがある Track は、dot への知らせで、送信も始め直しも勧めない（#90）。
    #[test]
    fn a_notice_of_a_track_waiting_for_import_offers_no_restart() {
        // 失敗で終わった会話（`session_stalls`）と、手の空いたまま残った会話（`left_stalls`）。
        let cases = [
            (
                SessionState::Failed,
                FAILED_NOTICE_SECS,
                "start_track_session",
            ),
            (SessionState::Idle, LEFT_NOTICE_SECS, "send_to_session"),
        ];
        for (session_state, wait, usual) in cases {
            for importing in [false, true] {
                let state = StoredState {
                    tracks: vec![track("a", Column::InProgress, 1)],
                    sessions: vec![session("s1", session_state)],
                    bindings: vec![bind("s1", "a")],
                    ..StoredState::default()
                };
                let mut world = World::new();
                world.importing = importing;
                world.moved.insert(SessionId("s1".into()), at(0));
                let mut watch = StallWatch::default();
                world.plan(&mut watch, &state, at(0));
                let plan = world.plan(&mut watch, &state, at(wait));
                assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
                let text = &plan.dot_notices[0].1;
                assert_eq!(text.contains(CODEX_IMPORT_NOTE), importing, "{text}");
                assert_eq!(text.contains(usual), !importing, "{text}");
                if importing {
                    assert!(!text.contains("send_to_session"), "{text}");
                    assert!(!text.contains("start_track_session"), "{text}");
                }
            }
        }
    }

    #[test]
    fn an_old_failure_or_one_followed_by_a_finished_session_is_left_alone() {
        let state = StoredState {
            tracks: vec![
                track("a", Column::InProgress, 1),
                track("b", Column::Todo, 2),
            ],
            sessions: vec![
                session("old", SessionState::Failed),
                session("failed", SessionState::Failed),
                session("finished", SessionState::Done),
            ],
            bindings: vec![bind("old", "a"), bind("failed", "b"), bind("finished", "b")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.clear();
        world.moved.insert(SessionId("old".into()), at(0));
        world
            .moved
            .insert(SessionId("failed".into()), at(FAILED_LOOKBACK_SECS));
        world
            .moved
            .insert(SessionId("finished".into()), at(FAILED_LOOKBACK_SECS + 60));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(FAILED_LOOKBACK_SECS + 3600));
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
    }

    #[test]
    fn a_project_without_a_dot_reports_a_failed_session_without_telling_anyone_first() {
        let state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Failed)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.moved.insert(SessionId("s1".into()), at(0));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(10 * 60));
        assert!(plan.dot_notices.is_empty());
        assert_eq!(keys(&plan), ["session:s1"]);
    }

    #[test]
    fn a_green_pr_that_stays_open_or_draft_is_reported_per_head() {
        let mut state = StoredState {
            tracks: vec![
                track("open", Column::InProgress, 1),
                track("draft", Column::InProgress, 2),
                track("red", Column::InProgress, 3),
                track("finished", Column::Done, 4),
            ],
            works: vec![
                work(
                    1,
                    Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
                ),
                work(
                    2,
                    Some((12, PrState::Draft, Some(CiState::Passed), "bbbbbbbb1")),
                ),
                work(
                    3,
                    Some((13, PrState::Open, Some(CiState::Failed), "cccccccc1")),
                ),
                work(
                    4,
                    Some((14, PrState::Open, Some(CiState::Passed), "dddddddd1")),
                ),
            ],
            // CI の落ちた PR を直している作業セッション（取り残しではない）。
            sessions: vec![session("fix", SessionState::Working)],
            bindings: vec![bind("fix", "red")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        assert_eq!(world.plan(&mut watch, &state, at(0)), Plan::default());
        assert_eq!(world.plan(&mut watch, &state, at(59 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(keys(&plan), ["pr:o/r#11:aaaaaaa@p"]);
        assert!(
            plan.stalls[0].line.contains("merge されないまま"),
            "{plan:?}"
        );
        let plan = world.plan(&mut watch, &state, at(3 * 3600));
        assert_eq!(keys(&plan), ["pr:o/r#11:aaaaaaa@p", "pr:o/r#12:bbbbbbb@p"]);
        assert!(plan.stalls[1].line.contains("Draft のまま"), "{plan:?}");
        // head が変われば数え直す。
        state.works[0] = work(
            1,
            Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa2")),
        );
        let plan = world.plan(&mut watch, &state, at(3 * 3600 + 60));
        assert_eq!(keys(&plan), ["pr:o/r#12:bbbbbbb@p"]);
        assert_eq!(watch.file.green.len(), 2);
    }

    /// 外した企画の Track は、PR・会話・作業中のどれでも止まりに数えない（#419）。
    #[test]
    fn a_removed_project_has_no_stalls() {
        let now = at(0);
        let open = work(
            1,
            Some((7, PrState::Open, Some(CiState::Passed), "abc1234")),
        );
        let state = StoredState {
            tracks: vec![
                track("review", Column::Preview, 1),
                track("failed", Column::InProgress, 2),
                track("left", Column::InProgress, 3),
            ],
            works: vec![open],
            sessions: vec![session("s", SessionState::Failed)],
            bindings: vec![bind("s", "failed")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.moved.insert(SessionId("s".into()), now);
        for removed in [false, true] {
            world.removed = removed;
            let mut watch = StallWatch::default();
            let mut told = BTreeSet::new();
            for minutes in 0..200 {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                told.extend(plan.stalls.into_iter().map(|stall| stall.kind));
            }
            let all = [StallKind::Session, StallKind::Pr].into();
            assert_eq!(told, if removed { BTreeSet::new() } else { all });
        }
    }

    fn stuck(repo: &str, number: u32) -> super::super::merge_queue::stuck::Stuck {
        let repo = RepoRef {
            owner: "o".into(),
            name: repo.into(),
        };
        super::super::merge_queue::stuck::Stuck {
            project: project(),
            pr: GitHubItem::new(repo, IssueNumber(number)),
            title: "題\n2行目".into(),
            in_queue: false,
            why: "読めない".into(),
        }
    }

    /// 読めないリポジトリがあっても、ほかのリポジトリの独立レビューの止まりは知らせる。見ていない分は解けたことに
    /// しない。長さはファイルに残す。
    #[test]
    fn a_stuck_review_is_reported_per_repository_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state = StoredState::default();
        let mut world = World::new();
        let mut watch = StallWatch::open(dir.path());
        world.stuck.prs = vec![stuck("a", 1), stuck("b", 2)];
        assert_eq!(world.plan(&mut watch, &state, at(0)), Plan::default());
        // b をまだ見ていない間に、サービスを起動し直す。
        world.stuck.prs = vec![stuck("a", 1), stuck("a", 3)];
        world.stuck.unseen = HashSet::from(["o/b".to_owned()]);
        let mut watch = StallWatch::open(dir.path());
        let plan = world.plan(&mut watch, &state, at(3600));
        assert_eq!(keys(&plan), ["review:o/a#1"]);
        assert_eq!(
            plan.stalls[0].line,
            "PR o/a#1（「題 2行目」）: 60分。読めない"
        );
        assert_eq!(
            plan.held,
            [(project(), StallKind::Review, "review:o/b#2".to_owned())]
        );
        // 見えたら、続きから数える。設定から外したリポジトリの分は消える。
        world.stuck.prs = vec![stuck("b", 2)];
        world.stuck.unseen.clear();
        let plan = world.plan(&mut watch, &state, at(3700));
        assert_eq!(keys(&plan), ["review:o/b#2"]);
        assert!(plan.held.is_empty() && watch.file.unread.len() == 1);
    }

    /// 独立レビューの止まりとして知らせる PR は、CI が通ったままの PR として重ねて知らせない。
    #[test]
    fn a_stuck_review_is_not_reported_twice() {
        let state = StoredState {
            tracks: vec![track("open", Column::InProgress, 1)],
            works: vec![work(
                1,
                Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.stuck.prs = vec![stuck("r", 11)];
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        assert_eq!(
            keys(&world.plan(&mut watch, &state, at(3600))),
            ["review:o/r#11"]
        );
    }

    /// レビューを通るまで merge されないので、差し戻しか見送りなら、それを添えて知らせる。
    #[test]
    fn a_green_pr_stopped_by_its_review_is_reported_with_the_reason() {
        let mut state = StoredState {
            tracks: vec![track("open", Column::InProgress, 1)],
            works: vec![work(
                1,
                Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
            )],
            pr_reviews: vec![PrReview {
                id: deck_api::PrReviewId("rv1".into()),
                project: project(),
                pr: GitHubItem::new(repo(), IssueNumber(11)),
                title: "t".into(),
                url: "u".into(),
                base: "develop".into(),
                head_sha: "aaaaaaaa1".into(),
                state: PrReviewState::Held,
                review: None,
                judgment: Some("前の\nTrack を待つ".into()),
                entry: None,
                message: None,
                text_print: None,
                basis: None,
                started_at: at(0),
                updated_at: at(0),
            }],
            ..StoredState::default()
        };
        let line = |state: &StoredState| {
            let mut watch = StallWatch::default();
            let world = World::new();
            world.plan(&mut watch, state, at(0));
            let plan = world.plan(&mut watch, state, at(60 * 60));
            plan.stalls[0].line.clone()
        };
        let held = "merge されないまま（キュー入りを見送り中：前の Track を待つ）";
        assert!(line(&state).ends_with(held), "{}", line(&state));
        state.pr_reviews[0].state = PrReviewState::Declined;
        assert!(line(&state).ends_with("merge されないまま（レビューで差し戻し）"));
        // 前の head の記録は添えない。
        state.pr_reviews[0].head_sha = "old".into();
        assert!(line(&state).ends_with("merge されないまま"));
    }

    #[test]
    fn a_wip_track_left_without_a_moving_session_is_told_to_the_dot_once_then_reported() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![
                session("old", SessionState::Done),
                session("s1", SessionState::Unknown),
            ],
            bindings: vec![bind("old", "a"), bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        assert_eq!(world.plan(&mut watch, &state, at(0)), Plan::default());
        assert_eq!(world.plan(&mut watch, &state, at(29 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert!(plan.stalls.is_empty(), "{plan:?}");
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let (to, text) = &plan.dot_notices[0];
        assert_eq!(to, &project());
        assert!(text.starts_with(WORKER_NOTICE), "{text}");
        assert!(
            text.contains("Track a")
                && text.contains("作業セッション「s1」は状態が分からない")
                && text.contains("PR もない")
                && text.contains("send_to_session")
                && text.contains("ID s1"),
            "{text}"
        );
        assert!(
            world
                .plan(&mut watch, &state, at(59 * 60))
                .dot_notices
                .is_empty()
        );
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(keys(&plan), ["left:a"]);
        assert_eq!(plan.stalls[0].session, Some(SessionId("s1".into())));
        assert!(plan.stalls[0].line.contains("dot に知らせても動かない"));
        // 動き出したら止まりではない。時計は止まるが、知らせた印は残す。
        state.sessions[1].state = SessionState::Working;
        assert_eq!(world.plan(&mut watch, &state, at(65 * 60)), Plan::default());
        assert!(watch.file.left.is_empty());
        assert_eq!(watch.file.left_told.len(), 1);
        // また止まれば、dot に知らせ直さず、30分で利用者に知らせる。
        state.sessions[1].state = SessionState::Idle;
        assert_eq!(world.plan(&mut watch, &state, at(70 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(100 * 60));
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
        assert_eq!(keys(&plan), ["left:a"]);
        // 待つ PR ができれば、覚えも消える。
        state.works.push(work(
            1,
            Some((11, PrState::Open, Some(CiState::Pending), "aaaaaaaa1")),
        ));
        assert_eq!(
            world.plan(&mut watch, &state, at(105 * 60)),
            Plan::default()
        );
        assert!(watch.file.left.is_empty() && watch.file.left_told.is_empty());
    }

    /// 題と会話の名前の中のかっこと改行では、bot への知らせの囲みを閉じられない。利用者への止まりの行は、名前のまま
    /// （#1659）。
    #[test]
    fn names_cannot_break_out_of_the_bot_notices() {
        let (tricky, shown) = TRICKY;
        let quotes = |text: &str| text.matches(&format!("「{shown}」")).count();
        for (provider, session_state, count) in [
            (Provider::ClaudeCode, SessionState::Idle, 3),
            (Provider::Codex, SessionState::Idle, 3),
            (Provider::ClaudeCode, SessionState::Failed, 2),
        ] {
            let mut state = StoredState {
                tracks: vec![track("a", Column::InProgress, 1)],
                sessions: vec![session("s1", session_state)],
                bindings: vec![bind("s1", "a")],
                ..StoredState::default()
            };
            state.tracks[0].title = tricky.into();
            state.sessions[0].name = Some(tricky.into());
            state.sessions[0].provider = provider;
            let mut world = World::new();
            world.moved.insert(SessionId("s1".into()), at(0));
            let mut watch = StallWatch::default();
            let mut told = Vec::new();
            let mut lines = Vec::new();
            for minutes in (0..=90).step_by(10) {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                told.extend(plan.dot_notices.into_iter().map(|(_, text)| text));
                lines.extend(plan.stalls.into_iter().map(|stall| stall.line));
            }
            assert_eq!(told.len(), 1, "{told:?}");
            assert_eq!(quotes(&told[0]), count, "{}", told[0]);
            assert!(!told[0].contains("A」") && !told[0].contains("「B"));
            assert!(
                !lines.is_empty() && lines.iter().all(|line| !line.contains('』')),
                "{lines:?}"
            );
        }
    }

    /// 起こし直せない Codex の会話には、送るように案内しない（#90）。
    #[test]
    fn a_left_track_is_not_sent_to_a_conversation_that_cannot_resume() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![
                session("claude", SessionState::Unknown),
                session("codex", SessionState::Unknown),
            ],
            bindings: vec![bind("claude", "a"), bind("codex", "a")],
            ..StoredState::default()
        };
        state.sessions[1].provider = Provider::Codex;
        let told = |state: &StoredState| {
            let world = World::new();
            let mut watch = StallWatch::default();
            world.plan(&mut watch, state, at(0));
            let mut plan = world.plan(&mut watch, state, at(30 * 60));
            plan.dot_notices.remove(0).1
        };
        assert!(told(&state).contains("ID claude"), "{}", told(&state));
        state.sessions.remove(0);
        assert!(!told(&state).contains("ID codex"), "{}", told(&state));
        // まだ続いている Codex なら、続きを頼ませ、重ねて始めさせない。
        state.sessions[0].state = SessionState::Idle;
        let text = told(&state);
        assert!(text.contains("重ねて始めず"), "{text}");
        assert!(
            text.contains("ID codex") && text.contains("send_to_session"),
            "{text}"
        );
        assert!(!text.contains("start_track_session"), "{text}");
    }

    #[test]
    fn a_wip_track_with_a_failed_or_merged_pr_gets_its_own_hint() {
        let state = StoredState {
            tracks: vec![
                track("red", Column::InProgress, 1),
                track("merged", Column::InProgress, 2),
            ],
            works: vec![
                work(
                    1,
                    Some((11, PrState::Open, Some(CiState::Failed), "aaaaaaaa1")),
                ),
                work(2, Some((12, PrState::Merged, None, "bbbbbbbb1"))),
            ],
            sessions: vec![session("s1", SessionState::Done)],
            bindings: vec![bind("s1", "merged")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        let texts: Vec<&str> = plan.dot_notices.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        let red = texts.iter().find(|t| t.contains("Track red")).unwrap();
        assert!(
            red.contains("作業セッションがなく、PR o/r#11 は CI が落ちたまま")
                && red.contains("start_track_session")
                && !red.contains("send_to_session"),
            "{red}"
        );
        let merged = texts.iter().find(|t| t.contains("Track merged")).unwrap();
        assert!(
            merged.contains("最後の作業セッション「s1」は正常に終わり")
                && merged.contains("Done の候補")
                && merged.contains("move_track"),
            "{merged}"
        );
    }

    /// 待たなくてよいリファクタの予約を前の Track に持つ作業は、順番を待っていないので、止まりを見る（#845）。
    #[test]
    fn a_reservation_that_need_not_be_waited_for_does_not_hide_a_stall() {
        let mut refactor = track("r", Column::Idea, 1);
        refactor.tags = vec![deck_api::Tag("refactor".into())];
        refactor.lanes = vec!["api".into()];
        let mut waiting = track("b", Column::InProgress, 2);
        waiting.lanes = vec!["api".into()];
        waiting.after = vec![refactor.id.clone()];
        let mut state = StoredState {
            tracks: vec![refactor, waiting.clone()],
            ..StoredState::default()
        };
        // まだ始めていなければ、利用者が置いた順番なので待つ。
        assert!(waits_in_order(&waiting, &state));
        state.bindings = vec![deck_api::WorkBinding {
            target: deck_api::BindingTarget::Track(waiting.id.clone()),
            session: SessionId("s".into()),
        }];
        assert!(!waits_in_order(&waiting, &state));
        state.tracks[0].column = Column::InProgress;
        assert!(waits_in_order(&waiting, &state));
    }

    #[test]
    fn a_wip_track_that_waits_for_something_is_not_left_behind() {
        let mut queued = track("queued", Column::InProgress, 3);
        queued.auto_start = Some(deck_api::AutoStart {
            prompt: None,
            started: None,
        });
        let mut after = track("after", Column::InProgress, 4);
        after.after = vec![TrackId("before".into())];
        let state = StoredState {
            tracks: vec![
                track("pr", Column::InProgress, 1),
                track("asking", Column::InProgress, 2),
                queued,
                after,
                track("before", Column::Todo, 5),
                track("cloud", Column::InProgress, 6),
                track("failed", Column::InProgress, 7),
                track("preview", Column::Preview, 8),
            ],
            works: vec![work(
                1,
                Some((11, PrState::Draft, Some(CiState::Pending), "aaaaaaaa1")),
            )],
            sessions: vec![
                session("ask", SessionState::WaitingInput),
                session("broken", SessionState::Failed),
            ],
            bindings: vec![bind("ask", "asking"), bind("broken", "failed")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.cloud.insert(TrackId("cloud".into()));
        world.moved.insert(SessionId("broken".into()), at(0));
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(3600));
        // 失敗で終わったセッションの Track は、失敗の止まりとしてだけ知らせる。
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        assert!(plan.dot_notices[0].1.contains("失敗で終わったまま"));
        assert!(watch.file.left.is_empty(), "{:?}", watch.file.left);
    }

    /// 順番待ちにある作業は Deck が始めるので、dot にも利用者にも知らせず、開いた知らせも閉じる。待ちが消えて
    /// まだ動いていなければ、はじめから数え直す。
    #[test]
    fn a_track_queued_to_start_is_not_a_stall() {
        let state = StoredState {
            tracks: vec![
                track("left", Column::InProgress, 1),
                track("failed", Column::InProgress, 2),
            ],
            sessions: vec![
                session("s1", SessionState::Idle),
                session("broken", SessionState::Failed),
            ],
            bindings: vec![bind("s1", "left"), bind("broken", "failed")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("broken".into()), at(0));
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        assert_eq!(
            world
                .plan(&mut watch, &state, at(30 * 60))
                .dot_notices
                .len(),
            2
        );
        assert_eq!(keys(&world.plan(&mut watch, &state, at(90 * 60))).len(), 2);

        world.queued = ["left", "failed"].map(|id| TrackId(id.into())).into();
        for minutes in [95, 300] {
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert_eq!(plan, Plan::default());
        }
        assert!(watch.left_behind(at(300 * 60)).is_empty());

        world.queued.clear();
        let plan = world.plan(&mut watch, &state, at(301 * 60));
        assert!(plan.stalls.is_empty(), "{plan:?}");
        assert_eq!(plan.dot_notices.len(), 1, "失敗の知らせだけ");
        let plan = world.plan(&mut watch, &state, at(331 * 60));
        assert_eq!(keys(&plan), ["session:broken"]);
        assert!(plan.dot_notices[0].1.contains("Track left"), "{plan:?}");
    }

    /// bot の一時停止かドレインの間と、サービスが止まっていた間は、止まりの長さに数えない。止める前に数えた分は
    /// 残る（#1703）。
    #[test]
    fn time_nobody_watched_is_left_out() {
        let state = StoredState {
            tracks: vec![
                track("left", Column::InProgress, 1),
                track("todo", Column::Todo, 2),
                track("told", Column::InProgress, 3),
            ],
            sessions: vec![session("s3", SessionState::Failed)],
            bindings: vec![bind("s3", "told")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.insert(TrackId("todo".into()), at(0));
        world.moved.insert(SessionId("s3".into()), at(-5 * 60));
        let watched = |watch: &mut StallWatch, now: Timestamp| {
            watch.wake(now);
            assert!(watch.due(now));
            world.plan(watch, &state, now)
        };
        const GAP: i64 = 3 * 3600;
        for restarted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut watch = StallWatch::open(dir.path());
            for minutes in [0, 5, 10, 15, 20, 25] {
                let plan = watched(&mut watch, at(minutes * 60));
                assert!(plan.stalls.is_empty() && plan.renotice.is_empty());
                // 失敗したセッションは、5分で dot に知らせる。
                let told = usize::from(minutes == 5);
                assert_eq!(plan.dot_notices.len(), told, "{minutes}: {plan:?}");
            }
            if restarted {
                watch = StallWatch::open(dir.path());
            } else {
                for step in 0..3 {
                    watch.stand_by(at(25 * 60 + step * 3600));
                }
            }
            let back = 25 * 60 + GAP;
            let plan = watched(&mut watch, at(back));
            assert!(plan.stalls.is_empty() && plan.dot_notices.is_empty());
            assert!(plan.renotice.is_empty(), "{plan:?}");
            assert!(watch.left_behind(at(back)).is_empty());
            let plan = watched(&mut watch, at(back + 5 * 60));
            assert_eq!(plan.renotice, [TrackId("todo".into())]);
            assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
            assert!(plan.dot_notices[0].1.contains("Track left"), "{plan:?}");
            assert_eq!(watch.left_behind(at(back + 5 * 60)).len(), 1);
            assert!(plan.stalls.is_empty());
            let plan = watched(&mut watch, at(back + 10 * 60));
            assert_eq!(keys(&plan), ["session:s3"], "{plan:?}");
        }
    }

    /// 見張れなかった間は、そのあと見張った長さで捨てる。時計が戻っても重ねて引かない（#1703）。
    #[test]
    fn idle_time_is_kept_until_it_is_watched_past() {
        const DAY: i64 = 24 * 3600;
        let mut idle = Idle::default();
        idle.add(at(0), at(DAY));
        // 5分だけ見張って、また4日止めても、前の1日は数えない。
        idle.add(at(DAY + 300), at(5 * DAY));
        assert_eq!(idle.waited(at(-300), at(5 * DAY + 60)), 660);
        // 時計が戻って始まりが前の間に重なっても、二重に引かない。
        idle.add(at(4 * DAY), at(5 * DAY + 600));
        assert_eq!(idle.waited(at(-300), at(5 * DAY + 600)), 600);
        // 短い間は除かず、3日見張ったら捨てる。
        idle.add(at(6 * DAY), at(6 * DAY + 60));
        assert_eq!(idle.0.len(), 3);
        idle.add(at(9 * DAY), at(9 * DAY));
        assert!(idle.0.is_empty(), "{idle:?}");
    }

    /// 独立レビューの止まりからも、見張れなかった間を除く（#1703）。
    #[test]
    fn a_review_is_not_stuck_while_nobody_reads_it() {
        let state = StoredState::default();
        let mut world = World::new();
        world.stuck.prs = vec![stuck("a", 1)];
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        watch.stand_by(at(300));
        watch.wake(at(3 * 3600));
        assert_eq!(
            world.plan(&mut watch, &state, at(3 * 3600)),
            Plan::default()
        );
        let plan = world.plan(&mut watch, &state, at(3 * 3600 + 55 * 60));
        assert_eq!(plan.stalls.len(), 1, "{plan:?}");
    }

    /// 覚えのファイルを失って、bot を止めたまま起動しても、最初の見張りで戻すまで、中身のないファイルを残さない
    /// （残すと、次の起動で戻せず、知らせた止まりを閉じてまた鳴らす。#1703）。
    #[test]
    fn a_lost_memory_is_not_written_before_it_is_recalled() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            let mut watch = StallWatch::open(dir.path());
            assert!(watch.lost);
            watch.stand_by(at(0));
            watch.wake(at(600));
            assert!(watch.due(at(600)));
        }
        let mut watch = StallWatch::open(dir.path());
        World::new().plan(&mut watch, &StoredState::default(), at(900));
        assert!(!StallWatch::open(dir.path()).lost);
    }

    /// Todo の知らせのあとに dot が利用者に聞いていれば、知らせ直しも、利用者への知らせも出さない。同じ質問が
    /// 開いている間は、Todo の知らせが送り直されても待つ。閉じたら、dot への知らせ直しから数え直す（#1705）。
    #[test]
    fn a_todo_track_whose_dot_asks_the_user_is_not_a_stall() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        let noticed = |world: &mut World, minutes: i64| {
            world.noticed.insert(TrackId("a".into()), at(minutes * 60));
        };
        // 知らせ直す前と後に開いた質問のどちらでも待つ。知らせより前の質問では待たない。
        for nudged in [false, true] {
            let mut watch = StallWatch::default();
            noticed(&mut world, 0);
            state.open_attention = vec![attention("dot-ask:project-p:0", at(-60))];
            if nudged {
                let plan = world.plan(&mut watch, &state, at(30 * 60));
                assert_eq!(plan.renotice.len(), 1);
                noticed(&mut world, 31);
            }
            let ask = attention("dot-ask:project-p:1", at(32 * 60));
            state.open_attention.push(ask);
            for minutes in [35, 65, 100, 360] {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                assert_eq!(plan, Plan::default(), "{minutes}");
            }
            // 6時間ごとの知らせで時刻が進んでも、同じ質問が開いている。
            noticed(&mut world, 361);
            assert_eq!(
                world.plan(&mut watch, &state, at(420 * 60)),
                Plan::default()
            );
            state.open_attention.clear();
            assert_eq!(
                world.plan(&mut watch, &state, at(425 * 60)),
                Plan::default()
            );
            let plan = world.plan(&mut watch, &state, at(450 * 60));
            assert_eq!(plan.renotice.len(), 1, "{plan:?}");
            noticed(&mut world, 451);
            let plan = world.plan(&mut watch, &state, at(481 * 60));
            assert_eq!(keys(&plan), ["todo:a"]);
        }
    }

    /// dot が利用枠の戻りを待つ間は、知らせも利用者への問いも出さない。知らせてあった止まりは解けたことにせず、
    /// 枠が戻ったら dot に知らせ直して、そこから数える（#1705）。
    #[test]
    fn nothing_is_a_stall_while_the_dot_waits_for_its_limit() {
        let state = StoredState {
            tracks: vec![
                track("todo", Column::Todo, 1),
                track("left", Column::InProgress, 2),
                track("failed", Column::InProgress, 3),
            ],
            sessions: vec![session("s3", SessionState::Failed)],
            bindings: vec![bind("s3", "failed")],
            ..StoredState::default()
        };
        let mut world = World::new();
        let mut watch = StallWatch::default();
        world.noticed.insert(TrackId("todo".into()), at(0));
        world.moved.insert(SessionId("s3".into()), at(0));
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!((plan.renotice.len(), plan.dot_notices.len()), (1, 2));
        world.noticed.insert(TrackId("todo".into()), at(31 * 60));
        world.limited = true;
        for hours in [1, 2, 5] {
            let plan = world.plan(&mut watch, &state, at(hours * 3600));
            assert!(plan.stalls.is_empty() && plan.renotice.is_empty());
            assert!(plan.dot_notices.is_empty(), "{plan:?}");
            assert_eq!(plan.held.len(), 3, "{plan:?}");
        }
        world.limited = false;
        let plan = world.plan(&mut watch, &state, at(5 * 3600 + 300));
        assert!(plan.stalls.is_empty(), "{plan:?}");
        assert_eq!((plan.renotice.len(), plan.dot_notices.len()), (1, 2));
        world
            .noticed
            .insert(TrackId("todo".into()), at(5 * 3600 + 360));
        let plan = world.plan(&mut watch, &state, at(6 * 3600));
        assert_eq!(plan.stalls.len(), 3, "{plan:?}");
    }

    /// 取り残しについて dot が利用者に聞いている間に枠が切れても、戻ったあと、その答えを待つ（#1705）。
    #[test]
    fn a_limit_does_not_forget_what_the_dot_asked() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!(plan.dot_notices.len(), 1);
        state.open_attention = vec![attention("dot-ask:project-p:1", at(40 * 60))];
        for (minutes, limited) in [(45, true), (300, true), (305, false), (400, false)] {
            world.limited = limited;
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert!(plan.dot_notices.is_empty(), "{minutes}: {plan:?}");
            assert!(plan.stalls.is_empty(), "{minutes}: {plan:?}");
        }
    }

    /// dot の作業が多くて待つ間に Todo の知らせが送り直されても、知らせ直しが送られる前に聞かれても、質問を
    /// 見落とさない（#1705）。
    #[test]
    fn a_question_asked_between_todo_notices_is_seen() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let todo = TrackId("a".into());
        for busy in [true, false] {
            let mut world = World::new();
            let mut watch = StallWatch::default();
            state.open_attention.clear();
            world.noticed.insert(todo.clone(), at(0));
            let ask = attention("dot-ask:project-p:1", at(32 * 60));
            if busy {
                world.busy = true;
                state.open_attention = vec![ask];
                world.plan(&mut watch, &state, at(35 * 60));
            } else {
                let plan = world.plan(&mut watch, &state, at(30 * 60));
                assert_eq!(plan.renotice.len(), 1);
                // 知らせ直すと決めると、送るまで知らせた時刻がない。
                world.noticed.clear();
                state.open_attention = vec![ask];
                world.plan(&mut watch, &state, at(35 * 60));
            }
            world.busy = false;
            world.noticed.insert(todo.clone(), at(361 * 60));
            for minutes in [365, 400, 500] {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                assert_eq!(plan, Plan::default(), "{busy} {minutes}");
            }
        }
    }

    /// 知らせ直しを決めたあとに聞かれたら、次に見張る前に知らせが送られても、見落とさない（#1747）。
    #[test]
    fn a_question_asked_just_before_the_second_todo_notice_is_seen() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let todo = TrackId("a".into());
        let mut world = World::new();
        let mut watch = StallWatch::default();
        world.noticed.insert(todo.clone(), at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!(plan.renotice.len(), 1);
        state.open_attention = vec![attention("dot-ask:project-p:1", at(32 * 60))];
        world.noticed.insert(todo, at(33 * 60));
        for minutes in [35, 65, 200] {
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert_eq!(plan, Plan::default(), "{minutes}");
        }
    }

    /// 失敗の知らせのあとに dot が利用者に聞いていれば、枠が切れてもその答えを待ち、閉じたら、そこから30分で
    /// 利用者に知らせる。再起動しても、知らせた失敗は閉じずに続く（#1747）。
    #[test]
    fn a_failed_session_whose_dot_asks_the_user_waits_for_the_answer() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Failed)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        let dir = tempfile::tempdir().unwrap();
        let mut watch = StallWatch::open(dir.path());
        let plan = world.plan(&mut watch, &state, at(10 * 60));
        assert_eq!(plan.dot_notices.len(), 1);
        state.open_attention = vec![attention("dot-ask:project-p:1", at(12 * 60))];
        for (minutes, limited) in [(15, false), (45, true), (60, false), (100, false)] {
            world.limited = limited;
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert!(plan.dot_notices.is_empty(), "{minutes}: {plan:?}");
            assert!(plan.stalls.is_empty(), "{minutes}: {plan:?}");
        }
        state.open_attention.clear();
        let mut watch = StallWatch::open(dir.path());
        assert_eq!(
            world.plan(&mut watch, &state, at(129 * 60)),
            Plan::default()
        );
        let plan = world.plan(&mut watch, &state, at(130 * 60));
        assert_eq!(keys(&plan), ["session:s1"]);
        // 始め直されたら、質問の時刻も捨てる。
        state.sessions.push(session("s2", SessionState::Working));
        state.bindings.push(bind("s2", "a"));
        world.plan(&mut watch, &state, at(135 * 60));
        assert!(watch.file.asked_until.is_empty());
    }

    /// 失敗の知らせのあとの質問が3日より長く開いていても、閉じたあとまで見る。昔の失敗として数えなくなるのは、答えから
    /// 3日たったとき（#1747）。
    #[test]
    fn a_failure_the_dot_asked_about_is_followed_past_three_days() {
        const DAY: i64 = 24 * 3600;
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Failed)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(600));
        state.open_attention = vec![attention("dot-ask:project-p:1", at(700))];
        for days in [1, 3, 4] {
            let plan = world.plan(&mut watch, &state, at(days * DAY));
            assert_eq!(plan, Plan::default(), "{days}");
        }
        state.open_attention.clear();
        let plan = world.plan(&mut watch, &state, at(4 * DAY + 1800));
        assert_eq!(keys(&plan), ["session:s1"]);
        watch.file.reported.insert("session:s1".into());
        let plan = world.plan(&mut watch, &state, at(7 * DAY - 1));
        assert_eq!(keys(&plan), ["session:s1"]);
        let plan = world.plan(&mut watch, &state, at(7 * DAY));
        assert_eq!(plan.uncounted.len(), 1, "{plan:?}");
        assert!(plan.stalls.is_empty(), "{plan:?}");
    }

    /// 端末につながらないか、アカウントを使えないまま24時間始まらない作業を、1回だけ利用者に知らせる。版の切り替えでは
    /// 数え直さず、つながったら数え直す（#1594）。
    #[test]
    fn work_that_cannot_start_for_a_day_is_reported() {
        const HOUR: i64 = 3600;
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1), track("b", Column::Todo, 2)],
            ..StoredState::default()
        };
        let mut world = World::new();
        let mut watch = StallWatch::default();
        let wait = |world: &mut World, id: &str, reason, hours: i64| {
            let since = at(hours * HOUR);
            let wait = Unstarted { reason, since };
            world.waits.insert(TrackId(id.into()), wait);
        };
        wait(&mut world, "a", StartWait::Unreachable, 0);
        wait(&mut world, "b", StartWait::Host, 0);
        assert_eq!(
            world.plan(&mut watch, &state, at(10 * HOUR)),
            Plan::default()
        );
        // 版の切り替えでわけが変わって戻っても、続きから数える。
        wait(&mut world, "a", StartWait::Update, 11);
        assert_eq!(
            world.plan(&mut watch, &state, at(11 * HOUR)),
            Plan::default()
        );
        wait(&mut world, "a", StartWait::Unreachable, 12);
        wait(&mut world, "b", StartWait::Account, 12);
        let early = world.plan(&mut watch, &state, at(24 * HOUR - 1));
        assert_eq!(early, Plan::default());
        let plan = world.plan(&mut watch, &state, at(24 * HOUR));
        assert_eq!(keys(&plan), ["start:a"]);
        assert!(plan.stalls[0].line.contains("端末につながらない"));
        watch.file.reported.insert("start:a".into());
        // 端末を試す前に待たせるわけに変わっただけでは、解けたことにしない。
        for reason in [
            StartWait::Update,
            StartWait::Protected,
            StartWait::Attention,
            StartWait::SessionBusy,
            StartWait::ProjectCap,
            StartWait::Folder,
        ] {
            wait(&mut world, "a", reason, 25);
            let plan = world.plan(&mut watch, &state, at(25 * HOUR));
            let held = [(project(), StallKind::Start, "start:a".to_owned())];
            assert_eq!(plan.held, held, "{reason:?}");
            assert!(plan.stalls.is_empty());
        }
        // つながって、混んでいるだけになれば解ける。また切れたら、はじめから数える。
        wait(&mut world, "a", StartWait::Host, 26);
        let plan = world.plan(&mut watch, &state, at(26 * HOUR));
        assert_eq!(plan, Plan::default());
        wait(&mut world, "a", StartWait::Unreachable, 27);
        // アカウントを使えない判断待ちが開いている間は重ねて知らせず、閉じてから数える。混んでいるだけに変わっても、
        // アカウントが直ったかは分からないので続ける。
        let mut asked = state.clone();
        asked.open_attention = vec![attention("claude-account:p:main:h:0:1", at(12 * HOUR))];
        let plan = world.plan(&mut watch, &asked, at(36 * HOUR));
        assert!(plan.stalls.is_empty(), "{plan:?}");
        world.waits.remove(&TrackId("a".into()));
        wait(&mut world, "b", StartWait::Host, 50);
        world.plan(&mut watch, &state, at(50 * HOUR));
        wait(&mut world, "b", StartWait::Account, 51);
        let plan = world.plan(&mut watch, &state, at(60 * HOUR - 1));
        assert_eq!(plan, Plan::default());
        let plan = world.plan(&mut watch, &state, at(60 * HOUR));
        assert_eq!(keys(&plan), ["start:b"]);
        assert!(plan.stalls[0].line.contains("アカウントを使えない"));
        world.waits.clear();
        world.plan(&mut watch, &state, at(37 * HOUR));
        assert!(watch.file.unstarted.is_empty());
    }

    /// 採用していない（Idea の）Track で始めた作業の PR は、Deck が読まない。CI の結果によらず、作業の手が止まってから
    /// 1時間で1回だけ、わけと次の一手を添えて知らせる。Todo に上げれば解ける（#2209）。
    #[test]
    fn a_pr_of_an_idea_track_is_reported_once_with_why_it_is_not_read() {
        let pr = |ci, head: &'static str| work(1, Some((11, PrState::Draft, ci, head)));
        for ci in [
            Some(CiState::Passed),
            Some(CiState::Failed),
            Some(CiState::Pending),
            None,
        ] {
            let mut state = StoredState {
                tracks: vec![track("a", Column::Idea, 1)],
                works: vec![pr(ci, "aaaaaaaa1")],
                sessions: vec![session("s", SessionState::Working)],
                bindings: vec![bind("s", "a")],
                ..StoredState::default()
            };
            let world = waiting(&["a"]);
            let mut watch = StallWatch::default();
            // 作業中は数えない。
            for minutes in [0, 300] {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                assert_eq!(plan, Plan::default(), "{ci:?}");
            }
            state.sessions[0].state = SessionState::Idle;
            for minutes in [305, 364] {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                assert_eq!(plan, Plan::default(), "{ci:?}");
            }
            let plan = world.plan(&mut watch, &state, at(365 * 60));
            assert_eq!(keys(&plan), ["idea:o/r#11@p"], "{ci:?}");
            let line = &plan.stalls[0].line;
            assert!(
                line.contains("作業の手が止まってから60分")
                    && line.contains("この Track が Idea にある")
                    && line.contains("Todo に上げると始まる"),
                "{line}"
            );
            watch.file.reported.insert("idea:o/r#11@p".into());
            // 続きで push があっても、同じわけなので同じ止まり。作業中も解けたことにしない。
            state.works = vec![pr(ci, "bbbbbbbb1")];
            state.sessions[0].state = SessionState::Working;
            let plan = world.plan(&mut watch, &state, at(370 * 60));
            assert_eq!(plan.held.len(), 1, "{plan:?}");
            state.sessions[0].state = SessionState::Done;
            world.plan(&mut watch, &state, at(375 * 60));
            let plan = world.plan(&mut watch, &state, at(435 * 60));
            assert_eq!(keys(&plan), ["idea:o/r#11@p"], "{ci:?}");
            // Todo に上げれば解ける。
            state.tracks[0].column = Column::Todo;
            state.sessions[0].state = SessionState::Working;
            let plan = world.plan(&mut watch, &state, at(440 * 60));
            assert_eq!(plan, Plan::default(), "{ci:?}");
        }
    }

    /// 上げても Deck が読み始めない PR は、今までどおり CI が通ったものだけを、わけを添えずに数える（#2209）。
    #[test]
    fn an_idea_pr_that_raising_does_not_start_is_counted_as_before() {
        for (ci, count) in [(CiState::Failed, 0), (CiState::Passed, 1)] {
            let state = StoredState {
                tracks: vec![track("a", Column::Idea, 1)],
                works: vec![work(1, Some((11, PrState::Draft, Some(ci), "aaaaaaaa1")))],
                sessions: vec![session("s", SessionState::Done)],
                bindings: vec![bind("s", "a")],
                ..StoredState::default()
            };
            let world = World::new();
            let mut watch = StallWatch::default();
            world.plan(&mut watch, &state, at(0));
            let plan = world.plan(&mut watch, &state, at(DRAFT_STALL_SECS - 1));
            assert!(plan.stalls.is_empty(), "{plan:?}");
            let plan = world.plan(&mut watch, &state, at(DRAFT_STALL_SECS));
            assert_eq!(plan.stalls.len(), count);
            for stall in &plan.stalls {
                assert_eq!(stall.key, "pr:o/r#11:aaaaaaa@p");
                assert!(!stall.line.contains("Todo に上げる"), "{}", stall.line);
            }
        }
    }

    /// PR #11 が、`tracks` を Todo に上げるのを待っている。
    fn waiting(tracks: &[&str]) -> World {
        let mut world = World::new();
        let waits = Unadopted {
            tracks: tracks.iter().map(|id| TrackId((*id).into())).collect(),
            needs_ready: false,
        };
        world.unadopted.prs.insert("o/r#11".into(), waits);
        world
    }

    /// Track `a`（Idea）と `b`（列は `other`）につながる、CI が通った PR。作業は終わっている。
    fn idea_pr(other: Column) -> StoredState {
        let green = Some(CiState::Passed);
        StoredState {
            tracks: vec![track("b", other, 1), track("a", Column::Idea, 1)],
            works: vec![work(1, Some((11, PrState::Open, green, "aaaaaaaa1")))],
            sessions: vec![session("s", SessionState::Done)],
            bindings: vec![bind("s", "a")],
            ..StoredState::default()
        }
    }

    /// 行には上げる Track を出す。つながる Track のどれかの作業が順番待ちにある間は数えない（#2209）。
    #[test]
    fn an_idea_pr_names_the_track_to_raise_and_waits_for_the_queue() {
        for (other, which) in [
            (
                Column::Todo,
                "（「a」、head aaaaaaa）: 作業の手が止まってから60分。この Track が",
            ),
            (Column::Idea, "この Track を含む2つが"),
        ] {
            let state = idea_pr(other);
            let mut world = waiting(&["b", "a"]);
            world.queued = HashSet::from([TrackId("b".into())]);
            let mut watch = StallWatch::default();
            for minutes in [0, 100] {
                let plan = world.plan(&mut watch, &state, at(minutes * 60));
                assert_eq!(plan, Plan::default());
            }
            world.queued.clear();
            world.plan(&mut watch, &state, at(105 * 60));
            let plan = world.plan(&mut watch, &state, at(165 * 60));
            assert_eq!(keys(&plan), ["idea:o/r#11@p"]);
            assert!(plan.stalls[0].line.contains(which), "{plan:?}");
        }
    }

    /// 端末のセッションは、動きが見える間だけ作業中とみなす。ほかの企画の Track が同じ PR につながって Idea にあっても、
    /// 自分の企画では今までどおりに数える（#2209）。
    #[test]
    fn a_silent_terminal_or_another_project_does_not_hide_an_idea_pr() {
        let mut state = idea_pr(Column::Todo);
        let mut terminal = session("x", SessionState::Unknown);
        terminal.ownership = Ownership::External(deck_api::ExternalSession {
            source: deck_api::ExternalSource::Hook,
        });
        terminal.freshness = Freshness::Fresh;
        state.sessions.push(terminal);
        state.bindings.push(bind("x", "a"));
        let world = waiting(&["b", "a"]);
        let mut watch = StallWatch::default();
        for minutes in [0, 60] {
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert_eq!(plan, Plan::default());
        }
        state.sessions[1].freshness = Freshness::Stale;
        world.plan(&mut watch, &state, at(65 * 60));
        let plan = world.plan(&mut watch, &state, at(125 * 60));
        assert_eq!(keys(&plan), ["idea:o/r#11@p"]);

        state.tracks[1].project = ProjectId("q".into());
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(3600));
        assert_eq!(keys(&plan), ["pr:o/r#11:aaaaaaa@p"]);
    }

    /// 覚えを失っても、開いている知らせの行から戻し、鳴らし直さない（#2209）。
    #[test]
    fn a_lost_memory_recalls_the_idea_prs() {
        let mut state = idea_pr(Column::Todo);
        let world = waiting(&["b", "a"]);
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(3600));
        let mut open = attention("stall:idea:p:1", at(3600));
        open.ask = ask_text(StallKind::Idea, &plan.stalls.iter().collect::<Vec<_>>());
        state.open_attention = vec![open];
        let dir = tempfile::tempdir().unwrap();
        let mut watch = StallWatch::open(dir.path());
        let plan = world.plan(&mut watch, &state, at(3900));
        assert_eq!(keys(&plan), ["idea:o/r#11@p"]);
        assert!(watch.file.reported.contains("idea:o/r#11@p"));
    }

    /// もう知らせた PR を、わけが変わっただけでは鳴らし直さない。`merge:held` の付いた PR は、独立レビューの止まりだけで
    /// 知らせる。起動したあとキューを見るまでは、知らせたものを解けたことにしない（#2209）。
    #[test]
    fn an_idea_pr_is_not_told_twice() {
        let mut state = idea_pr(Column::Todo);
        state.tracks.remove(0);
        let mut world = waiting(&["a"]);
        let mut watch = StallWatch::default();
        watch.file.reported.insert("pr:o/r#11:aaaaaaa@p".into());
        for minutes in [0, 60, 65] {
            let plan = world.plan(&mut watch, &state, at(minutes * 60));
            assert!(plan.stalls.is_empty() && plan.held.len() == 1, "{plan:?}");
        }

        // キューの定期の処理が見張りより遅れて、時計がずれても1回だけ。
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        world.stuck.prs = vec![stuck("r", 11)];
        world.plan(&mut watch, &state, at(300));
        assert_eq!(world.plan(&mut watch, &state, at(3600)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(3900));
        assert_eq!(keys(&plan), ["review:o/r#11"]);

        world.stuck.prs.clear();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        watch.file.reported.insert("idea:o/r#11@p".into());
        let waits = std::mem::take(&mut world.unadopted.prs);
        world.unadopted.unseen.insert("o/r".into());
        let plan = world.plan(&mut watch, &state, at(3600));
        assert!(plan.stalls.is_empty() && plan.held.len() == 1, "{plan:?}");
        world.unadopted.unseen.clear();
        world.unadopted.prs = waits;
        let plan = world.plan(&mut watch, &state, at(3900));
        assert_eq!(keys(&plan), ["idea:o/r#11@p"]);
    }

    /// 作業の続きが順番待ちにある Track の Draft は、始まってから3時間を数える。知らせてあれば、待つ間も閉じない。
    /// Open の PR は、待つ間も数える（#1594）。
    #[test]
    fn a_draft_of_a_queued_track_is_not_stuck() {
        let green = |issue, number, state| {
            let pr = (number, state, Some(CiState::Passed), "aaaaaaaa1");
            work(issue, Some(pr))
        };
        let state = StoredState {
            tracks: vec![
                track("draft", Column::InProgress, 1),
                track("open", Column::InProgress, 2),
            ],
            works: vec![green(1, 11, PrState::Draft), green(2, 12, PrState::Open)],
            ..StoredState::default()
        };
        let (draft, open) = ("pr:o/r#11:aaaaaaa@p", "pr:o/r#12:aaaaaaa@p");
        for told in [false, true] {
            let mut world = World::new();
            let mut watch = StallWatch::default();
            world.plan(&mut watch, &state, at(0));
            if told {
                let plan = world.plan(&mut watch, &state, at(3 * 3600));
                assert_eq!(keys(&plan), [draft, open]);
                watch.file.reported.insert(draft.into());
            }
            world.queued = ["draft", "open"].map(|id| TrackId(id.into())).into();
            for hours in [4, 9] {
                let plan = world.plan(&mut watch, &state, at(hours * 3600));
                assert_eq!(keys(&plan), [open], "{hours}");
                assert_eq!(plan.held, [(project(), StallKind::Pr, draft.to_owned())]);
            }
            world.queued.clear();
            let plan = world.plan(&mut watch, &state, at(11 * 3600));
            assert_eq!(keys(&plan), [open]);
            assert_eq!(plan.held.len(), usize::from(told));
            let plan = world.plan(&mut watch, &state, at(12 * 3600));
            assert_eq!(keys(&plan), [draft, open]);
        }
    }

    /// 版の切り替えのあと、続きを待つ作業も、dot の動いている作業に数える（数えないと、切り替えのたびに、手いっぱいで
    /// 待たせている Track を知らせ直す）。
    #[test]
    fn work_waiting_to_continue_after_an_update_counts_as_busy() {
        use super::super::pause_record::{Paused, PausedKind};
        let h = super::super::board_sync::tests::harness();
        let dot = coordinator_id(&project());
        let mut state = StoredState {
            sessions: vec![session("s1", SessionState::Idle)],
            ..StoredState::default()
        };
        {
            let mut workers = lock(&h.service.dot_workers);
            workers.assign(&SessionId("s1".into()), &dot);
            let paused = Paused::new(SessionId("s1".into()), at(0), 0, PausedKind::Turn);
            workers.add_paused(paused);
        }
        h.service.show_paused_as_moving(&mut state);
        assert_eq!(h.service.busy_workers(&state).get(&dot), Some(&1));
    }

    /// CI の直しを止めた PR だけなら待つが、直しを止めていない、CI の落ちた PR がほかにあれば知らせる（#1704）。
    #[test]
    fn a_failed_pr_beside_a_stopped_one_is_still_a_stall() {
        let failed = |issue, number| {
            let pr = (number, PrState::Open, Some(CiState::Failed), "aaaaaaaa1");
            work(issue, Some(pr))
        };
        let mut both = track("both", Column::InProgress, 1);
        both.links
            .extend(track("other", Column::InProgress, 2).links);
        let state = StoredState {
            tracks: vec![both, track("only", Column::InProgress, 3)],
            works: vec![failed(1, 11), failed(2, 12), failed(3, 13)],
            ..StoredState::default()
        };
        let mut world = World::new();
        for number in [11, 13] {
            let pr = GitHubItem::new(repo(), IssueNumber(number));
            world.fix_stopped.insert(pr);
        }
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let text = &plan.dot_notices[0].1;
        assert!(
            text.contains("Track both") && text.contains("o/r#12"),
            "{text}"
        );
    }

    #[test]
    fn a_left_track_without_a_dot_is_reported_and_a_busy_dot_holds_it() {
        let state = StoredState {
            tracks: vec![
                track("a", Column::InProgress, 1),
                // Deck のセッションが1つもない Track は、人が外で作業しているものとして見ない。
                track("by-hand", Column::InProgress, 2),
            ],
            sessions: vec![session("s1", SessionState::Done)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert!(plan.dot_notices.is_empty());
        assert_eq!(keys(&plan), ["left:a"]);
        assert!(plan.stalls[0].line.contains("dot がいない"), "{plan:?}");
        world.has_dot = true;
        world.startable = false;
        let plan = world.plan(&mut watch, &state, at(35 * 60));
        assert!(plan.dot_notices.is_empty());
        assert!(plan.stalls[0].line.contains("承認が要り"), "{plan:?}");
        world.startable = true;
        world.busy = true;
        let plan = world.plan(&mut watch, &state, at(40 * 60));
        assert!(plan.stalls.is_empty() && plan.dot_notices.is_empty());
        // dot が始められる企画では、セッションのない Track も見る。
        assert_eq!(
            plan.held,
            [
                (project(), StallKind::Left, "left:a".to_owned()),
                (project(), StallKind::Left, "left:by-hand".to_owned())
            ]
        );
        // 作業が多い間は知らせないが、時計は戻さない。
        assert_eq!(
            watch.file.left.keys().collect::<Vec<_>>(),
            [&TrackId("a".into())]
        );
    }

    #[test]
    fn the_first_round_after_a_start_tells_the_dot_again_before_reporting() {
        let state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Unknown)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let dir = tempfile::tempdir().unwrap();
        let mut watch = StallWatch::open(dir.path());
        watch.file.left.insert(TrackId("a".into()), at(0));
        watch.file.left_told.insert(TrackId("a".into()), at(0));
        watch.save();
        // 前に利用者へ知らせてあれば、dot に知らせ直して待つ間も、解けたことにしない。
        let mut told = StallWatch {
            file: watch.file.clone(),
            ..StallWatch::default()
        };
        told.file.reported.insert("left:a".into());
        for now in [at(3600), at(3600 + 29 * 60)] {
            let plan = world.plan(&mut told, &state, now);
            assert!(plan.stalls.is_empty(), "{plan:?}");
            let left = (project(), StallKind::Left, "left:a".to_owned());
            assert_eq!(plan.held, [left], "{plan:?}");
        }
        let mut watch = StallWatch::open(dir.path());
        let plan = world.plan(&mut watch, &state, at(3600));
        assert!(plan.stalls.is_empty() && plan.held.is_empty(), "{plan:?}");
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        assert!(
            world
                .plan(&mut watch, &state, at(3600 + 29 * 60))
                .stalls
                .is_empty()
        );
        let plan = world.plan(&mut watch, &state, at(3600 + 30 * 60));
        assert_eq!(keys(&plan), ["left:a"]);
    }

    #[test]
    fn a_question_the_dot_opened_after_the_notice_holds_the_report() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Idle)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        assert_eq!(
            world
                .plan(&mut watch, &state, at(30 * 60))
                .dot_notices
                .len(),
            1
        );
        let mut ask = attention("dot-ask:project-p:1", at(40 * 60));
        state.open_attention.push(ask.clone());
        assert_eq!(world.plan(&mut watch, &state, at(60 * 60)), Plan::default());
        // 知らせる前に開いた質問では待たない。閉じた質問のあとは、そこから30分を数える（#1747）。
        ask.created_at = at(10 * 60);
        state.open_attention = vec![ask];
        assert_eq!(world.plan(&mut watch, &state, at(89 * 60)), Plan::default());
        assert_eq!(
            keys(&world.plan(&mut watch, &state, at(90 * 60))),
            ["left:a"]
        );
    }

    #[test]
    fn a_track_that_moved_for_long_after_the_notice_is_told_to_the_dot_again() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Idle)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        assert_eq!(
            world
                .plan(&mut watch, &state, at(30 * 60))
                .dot_notices
                .len(),
            1
        );
        state.sessions[0].state = SessionState::Working;
        world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(watch.file.left_told.len(), 1);
        world.plan(&mut watch, &state, at(30 * 60 + LEFT_FORGET_SECS));
        assert!(watch.file.left_told.is_empty());
        state.sessions[0].state = SessionState::Idle;
        world.plan(&mut watch, &state, at(4 * 3600));
        let plan = world.plan(&mut watch, &state, at(4 * 3600 + 30 * 60));
        assert!(plan.stalls.is_empty(), "{plan:?}");
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
    }

    #[test]
    fn a_wip_track_worked_outside_or_waiting_on_the_user_is_not_left_behind() {
        let mut outside = session("outside", SessionState::Idle);
        outside.ownership = Ownership::External(deck_api::ExternalSession {
            source: deck_api::ExternalSource::Hook,
        });
        outside.role = None;
        let state = StoredState {
            tracks: vec![
                track("outside", Column::InProgress, 1),
                track("asking", Column::InProgress, 2),
                track("closed", Column::InProgress, 3),
            ],
            works: vec![work(3, Some((13, PrState::Closed, None, "cccccccc1")))],
            sessions: vec![outside, session("s2", SessionState::Idle)],
            bindings: vec![bind("outside", "outside"), bind("s2", "asking")],
            open_attention: vec![AttentionItem {
                session: Some(SessionId("s2".into())),
                ..attention("ask:1", at(0))
            }],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(3600));
        // close されただけの PR は、ないのと同じ（始めるよう知らせる）。
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let text = &plan.dot_notices[0].1;
        assert!(
            text.contains("Track closed")
                && text.contains("PR もない")
                && !text.contains("Done の候補"),
            "{text}"
        );
    }

    #[test]
    fn a_left_track_whose_dot_asks_the_user_is_not_shown_red() {
        let mut state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Idle)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        world.plan(&mut watch, &state, at(0));
        let plan = world.plan(&mut watch, &state, at(3600));
        // 30 分たって dot に知らせたので、カードは赤い。
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let left = BTreeSet::from([TrackId("a".into())]);
        assert_eq!(watch.left_behind(at(3600)), left);
        // 知らせた後に dot が利用者に聞いている間は、判断待ちなので赤くしない。
        let head = dot_questions::ask_id_head(&coordinator_id(&project()));
        state
            .open_attention
            .push(attention(&format!("{head}1"), at(3700)));
        world.plan(&mut watch, &state, at(4000));
        assert!(watch.left_behind(at(4000)).is_empty());
        // 答えが出て質問が閉じたら、また赤くする。
        state.open_attention.clear();
        world.plan(&mut watch, &state, at(4400));
        assert_eq!(watch.left_behind(at(4400)), left);
    }

    /// 計測の結果を採るかの問い（#205）は、作業を待たせないので、取り残しを隠さない。
    #[test]
    fn a_measurement_ask_does_not_hide_a_left_track() {
        let left_with = |id: &str| {
            let mut ask = attention(id, at(0));
            ask.session = Some(SessionId("s1".into()));
            let state = StoredState {
                tracks: vec![track("a", Column::InProgress, 1)],
                sessions: vec![session("s1", SessionState::Idle)],
                bindings: vec![bind("s1", "a")],
                open_attention: vec![ask],
                ..StoredState::default()
            };
            let world = World::new();
            let mut watch = StallWatch::default();
            world.plan(&mut watch, &state, at(0));
            world.plan(&mut watch, &state, at(3600));
            watch.left_behind(at(3600)).len()
        };
        assert_eq!(left_with("measurement:track:0a:a"), 1);
        assert_eq!(left_with("fix-loop:o:r:1:abc"), 0);
    }

    #[test]
    fn what_was_told_is_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = StallWatch::open(dir.path());
        watch.file.nudged.insert(TrackId("a".into()), at(1));
        watch.file.failed.insert(SessionId("s".into()), at(2));
        watch.file.green.insert("o/r#1@abc".into(), at(3));
        watch.file.reported.insert("todo:a".into());
        watch.file.left.insert(TrackId("b".into()), at(4));
        watch.file.left_told.insert(TrackId("b".into()), at(5));
        watch.save();
        let read = StallWatch::open(dir.path());
        assert_eq!(read.file.nudged, watch.file.nudged);
        assert_eq!(read.file.failed, watch.file.failed);
        assert_eq!(read.file.green, watch.file.green);
        assert_eq!(read.file.reported, watch.file.reported);
        assert_eq!(read.file.left, watch.file.left);
        assert_eq!(read.file.left_told, watch.file.left_told);
        assert_eq!(read.file.version, FILE_VERSION);
    }

    #[test]
    fn a_waiting_todo_track_or_an_unreadable_failure_is_not_a_session_stall() {
        let state = StoredState {
            tracks: vec![
                track("todo", Column::Todo, 1),
                track("a", Column::InProgress, 2),
            ],
            sessions: vec![
                session("s1", SessionState::Failed),
                session("s2", SessionState::Failed),
            ],
            bindings: vec![bind("s1", "todo"), bind("s2", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(3600));
        // todo は Todo の止まりで見る。a は失敗の時刻が読めないので、決めずに保留にする。
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
        assert_eq!(
            plan.held,
            [(project(), StallKind::Session, "session:s2".to_owned())]
        );
    }

    #[test]
    fn the_ask_lists_the_stalls_up_to_the_limit() {
        let stalls: Vec<Stall> = (0..12)
            .map(|i| Stall {
                key: format!("todo:{i}"),
                project: project(),
                kind: StallKind::Todo,
                line: format!("行{i}"),
                work: None,
                session: None,
            })
            .collect();
        let refs: Vec<&Stall> = stalls.iter().collect();
        let ask = ask_text(StallKind::Todo, &refs);
        assert!(
            ask.starts_with("Todo の Track が始まっていません。"),
            "{ask}"
        );
        assert!(ask.contains("- 行9") && !ask.contains("- 行10"), "{ask}");
        assert!(ask.ends_with("- ほか 2 件"), "{ask}");
    }

    #[test]
    fn an_attention_id_names_its_kind_and_project() {
        let id = AttentionId(format!("{}{:x}", StallKind::Pr.id_head(&project()), 5));
        assert_eq!(parse_id(&id), Some((StallKind::Pr, project())));
        let id = AttentionId(format!("{}{:x}", StallKind::Left.id_head(&project()), 5));
        assert_eq!(parse_id(&id), Some((StallKind::Left, project())));
        let colon = ProjectId("a:b".into());
        let id = AttentionId(format!("{}{:x}", StallKind::Todo.id_head(&colon), 5));
        assert_eq!(parse_id(&id), Some((StallKind::Todo, colon)));
        assert_eq!(parse_id(&AttentionId("stall:other:p:1".into())), None);
    }
}
