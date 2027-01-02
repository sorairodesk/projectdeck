//! 週に1回の整合性の監査（#242 の③④）。今の保存先を読むだけで調べ、見つけたものがあれば、件数と
//! 直す案を1件の判断待ちにまとめて利用者に聞く。賛成した案は、答えた時点で直前に写しを取ってから直す。
//!
//! - 調べ方：今の保存先（`<data_dir>/deck.sqlite3`）を一時フォルダに写し（[`deck_store::backup_database`]。
//!   保存先は読むだけで、サービスが動いたままでよい）、その写しに deck-store の監査
//!   （[`deck_store::audit_database`]）をかける。写しは終わったら消す。保存先のファイルがなければ（試験用の保存
//!   など）調べない。
//! - 間隔：前に調べてから [`EVERY_SECS`]（7日）たったら調べる。初めては起動のあとすぐ。ドレインの間は
//!   調べない（切り替えたあとの版が調べる）。
//! - 聞き方：見つけた項目のうち直せるもの（[`deck_store::REPAIRABLE`]）と SQLite の壊れ
//!   （[`deck_store::RESTORE_ONLY`]）ごとに「項目・件数・直す案」の選択肢を並べ、賛成する案を選んでもらう
//!   （複数選べる）。最後は「どれも今は直さない」。直せない項目（企画がない作業・スレッド、セッションが
//!   ない発言）は選択肢にせず、文に件数と理由を書く。判断待ちの ID は `integrity:<時刻>`。リスクの段階は
//!   `reversible_write`、戻し方は「直前の写しから戻す」。期限は7日で、答えがなければ取り下げる（`cancel`）。
//!   期限の前の知らせ（#268）は送らない。選択肢の順と項目の対応は覚えの `asks` に残す。
//! - 直し方（#242 の④）：答えを受けたら、`<data_dir>/integrity-backups/` に保存先の写しを取り
//!   （[`deck_store::backup_database`]）、新しい [`KEEP_BACKUPS`] 個だけ残す。写しを取れなければ何も直さない。
//!   写せたら、今の保存先の状態で直す計画を作り直し（[`deck_store::plan_repair`]。答えたあとで直っていた
//!   行は触らない）、出来事を1つのトランザクションで記録する。SQLite の壊れは直さず、サービスを止めて
//!   バックアップから戻す手順を知らせるだけ。直した項目と件数と写しの場所は、ログ（journal）と知らせるだけの
//!   判断待ち（`integrity-fixed:<時刻>`）に1つ出す。
//! - 前の版の判断待ち：選択肢の対応を覚えていない判断待ち（直す処理を入れる前の版が出したもの）の答えでは
//!   直さない。賛成した項目を覚え（選択肢の文の頭の項目の名前から引く）、次の監査で同じ結果でも聞き直して、
//!   前に賛成した案を推す（`recommended`）。
//! - 同じ結果が続く間は開かない：見つけた項目と件数の組（[`Signature`]）が、前に開いたときと同じなら
//!   開かない。何も見つからなかったら覚えを空に戻すので、直ったあとにまた同じものが出れば開く。前の
//!   判断待ちがまだ開いていれば、閉じるまで次を開かない。
//! - 推移：調べるたびに、時刻と項目ごとの件数を覚えに残す（新しい [`KEEP_RUNS`] 回分）。
//! - 覚えは dot の記憶のフォルダの `integrity_watch.json`。
//! - 監査に失敗したら（保存先を読めないなど）、ログに出して、次の見回りでもう一度試す。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{
    AUDIT_CHECKS, AuditCheck, AuditLevel, AuditReport, REPAIRABLE, RESTORE_ONLY, StoreError,
};
use serde::{Deserialize, Serialize};

use super::{Service, lock};

/// 調べる間隔（秒、7日）。
pub(crate) const EVERY_SECS: i64 = 7 * 24 * 60 * 60;
/// 答えの期限（秒、7日）。過ぎたら取り下げる。
const DEADLINE_SECS: i64 = 7 * 24 * 60 * 60;
/// 判断待ちの ID の頭。
pub(crate) const INTEGRITY_PREFIX: &str = "integrity:";
/// 直さないときの選択肢（いつも最後に置く）。
pub(crate) const KEEP_OPTION: &str = "どれも今は直さない";
/// 覚えておく監査の回数（推移）。
const KEEP_RUNS: usize = 52;
/// 選択肢に添える見本の数。
const OPTION_SAMPLES: usize = 2;
/// 見本1つの長さの上限（文字数）。
const SAMPLE_CHARS: usize = 40;
/// 直す前の写しを置くフォルダ（`<data_dir>` の下）。
pub(crate) const BACKUP_DIR: &str = "integrity-backups";
/// 直す前の写しを残す数（新しいものから）。
pub(crate) const KEEP_BACKUPS: usize = 3;
/// 選択肢の対応の形の版。これと違う（ない）判断待ちの答えでは直さない。
const ASK_VERSION: u32 = 2;
/// 直した結果を知らせる判断待ちの ID の頭。
pub(crate) const FIXED_PREFIX: &str = "integrity-fixed:";
/// SQLite の壊れの戻し方。
const RESTORE_STEPS: &str = "SQLite の壊れは自動では直しません。サービスを止め、壊れる前のバックアップを \
                             `deck-store-admin restore <バックアップ> <新しい保存先>` で新しい保存先に戻し、\
                             保存先を入れ替えてから起動してください。";

/// 整合性の監査の判断待ちか。
pub(crate) fn is_integrity_ask(id: &AttentionId) -> bool {
    id.0.starts_with(INTEGRITY_PREFIX)
}

/// 見つけた項目と件数の組（件数が 0 の項目は入れない）。同じなら同じ結果とみなす。
pub(crate) type Signature = BTreeMap<String, u64>;

fn signature(report: &AuditReport) -> Signature {
    report
        .checks
        .iter()
        .filter(|check| check.count > 0)
        .map(|check| (check.id.to_owned(), check.count))
        .collect()
}

/// 監査1回の記録（推移）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Run {
    at: Timestamp,
    /// 見つけた項目と件数（0 の項目は入れない）。
    found: Signature,
    /// 開いた判断待ち。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened: Option<AttentionId>,
}

/// 開いた判断待ち1つの、選択肢の順と項目の対応。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AskRecord {
    /// 対応の形の版（[`ASK_VERSION`]）。
    version: u32,
    /// 選択肢ごとの項目の `id`（「どれも今は直さない」は入れない）。
    options: Vec<String>,
}

/// `integrity_watch.json` の中身。前の版は知らない欄を読み飛ばすので、欄を足しても前の版で読める。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct WatchFile {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    looked_at: Option<Timestamp>,
    /// 前に判断待ちを開いたときの結果。何も見つからなかったら空に戻す。
    #[serde(default, skip_serializing_if = "Signature::is_empty")]
    asked: Signature,
    /// 新しい順ではなく、調べた順。
    #[serde(default)]
    runs: Vec<Run>,
    /// 開いた判断待ちの選択肢の対応（判断待ちの ID ごと）。答えを受けたら消す。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    asks: BTreeMap<String, AskRecord>,
    /// 前の版の判断待ちで賛成した項目。次に聞くときに推し、この版の判断待ちに答えたら空にする。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    agreed: BTreeSet<String>,
}

/// 整合性の監査の覚え。
#[derive(Debug, Default)]
pub(crate) struct IntegrityWatch {
    /// 覚えのファイル。空なら保存しない。
    path: Option<PathBuf>,
    /// 調べる保存先。
    database: PathBuf,
    /// 直す前の写しの置き場所。空なら保存先の隣の [`BACKUP_DIR`]。
    backups: PathBuf,
    file: WatchFile,
}

impl IntegrityWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `integrity_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path, database: PathBuf) -> Self {
        let mut watch = Self {
            database,
            ..Self::default()
        };
        if dir.as_os_str().is_empty() {
            return watch;
        }
        let path = dir.join("integrity_watch.json");
        watch.file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => WatchFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }
        };
        watch.path = Some(path);
        watch
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = WatchFile {
            version: ASK_VERSION,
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

    fn due(&self, now: Timestamp) -> bool {
        self.file
            .looked_at
            .is_none_or(|at| at.secs_until(now) >= EVERY_SECS)
    }

    /// 開くかどうか。見つけたものがあり、前に開いたときと結果が違い、前の判断待ちが閉じていれば開く。
    fn should_open(&self, found: &Signature, still_open: bool) -> bool {
        !found.is_empty() && !still_open && *found != self.file.asked
    }

    /// 直す前の写しの置き場所。
    fn backup_dir(&self) -> PathBuf {
        if !self.backups.as_os_str().is_empty() {
            return self.backups.clone();
        }
        self.database
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(BACKUP_DIR)
    }

    /// 開いた判断待ちの選択肢の対応を覚える（保存は続く [`IntegrityWatch::looked`] で行う）。
    fn remember_ask(&mut self, id: &AttentionId, options: Vec<String>) {
        self.file.asks.insert(
            id.0.clone(),
            AskRecord {
                version: ASK_VERSION,
                options,
            },
        );
    }

    /// 答えを受けた判断待ちの対応を取り出す（覚えから消す）。
    fn take_ask(&mut self, id: &AttentionId) -> Option<AskRecord> {
        let record = self.file.asks.remove(&id.0);
        if record.is_some() {
            self.save();
        }
        record
    }

    /// 閉じた判断待ちの対応を消す（取り下げで閉じたものが残らないように）。
    fn forget_closed(&mut self, open: &[AttentionId]) {
        let before = self.file.asks.len();
        self.file
            .asks
            .retain(|id, _| open.iter().any(|open| open.0 == *id));
        if self.file.asks.len() != before {
            self.save();
        }
    }

    /// 前の版の判断待ちで賛成した項目を覚え、次の監査で同じ結果でも聞き直す。
    fn agreed_on_old_ask(&mut self, ids: Vec<&'static str>) {
        self.file.agreed.extend(ids.into_iter().map(str::to_owned));
        self.file.asked.clear();
        self.save();
    }

    /// この版の判断待ちに答えたので、前の版の賛成は聞き直し済み。
    fn clear_agreed(&mut self) {
        if !self.file.agreed.is_empty() {
            self.file.agreed.clear();
            self.save();
        }
    }

    /// 調べた結果を覚える。
    fn looked(&mut self, now: Timestamp, found: Signature, opened: Option<AttentionId>) {
        self.file.looked_at = Some(now);
        if found.is_empty() {
            self.file.asked.clear();
        } else if opened.is_some() {
            self.file.asked = found.clone();
        }
        self.file.runs.push(Run {
            at: now,
            found,
            opened,
        });
        let extra = self.file.runs.len().saturating_sub(KEEP_RUNS);
        self.file.runs.drain(..extra);
        self.save();
    }
}

/// 項目ごとの直す案。項目の名前は deck-store の監査（`audit.rs`）の `id`。直せない項目は `None`。
fn fix_for(id: &str) -> Option<&'static str> {
    Some(match id {
        "sqlite_integrity" | "sqlite_foreign_keys" => {
            "壊れる前のバックアップから戻す手順を知らせる（自動では直さない）"
        }
        "track_without_project" => "Track をしまう（つなぎ直す先の企画は分からないので決めない）",
        "binding_without_session" | "binding_without_target" => "紐づけを外す",
        "open_attention_without_session" | "open_attention_without_work" => {
            "判断待ちを取り下げて閉じる"
        }
        "open_permission_on_ended_session" => "権限の確認を断って閉じる",
        _ => return None,
    })
}

/// 選択肢にする項目か（直せるものと、戻す手順を知らせる SQLite の壊れ）。
fn offered(id: &str) -> bool {
    REPAIRABLE.contains(&id) || RESTORE_ONLY.contains(&id)
}

/// 項目の名前（`id` から）。
fn title_of(id: &str) -> &str {
    AUDIT_CHECKS
        .iter()
        .find(|(known, _)| *known == id)
        .map_or(id, |(_, title)| title)
}

/// 前の版の選択肢の文から項目を引く（選択肢は項目の名前で始まる）。長い名前を先に見る。
fn id_of_option(text: &str) -> Option<&'static str> {
    AUDIT_CHECKS
        .iter()
        .filter(|(_, title)| text.starts_with(&format!("{title} ")))
        .max_by_key(|(_, title)| title.len())
        .map(|(id, _)| *id)
}

fn clip(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(SAMPLE_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn option_text(check: &AuditCheck) -> String {
    let samples: Vec<String> = check
        .samples
        .iter()
        .take(OPTION_SAMPLES)
        .map(|sample| clip(sample))
        .collect();
    let example = if samples.is_empty() {
        String::new()
    } else {
        format!("（例: {}）", samples.join("、"))
    };
    format!(
        "{} {} 件{example} → {}",
        check.title,
        check.count,
        fix_for(check.id).unwrap_or("中身を見て決める")
    )
}

/// 整合性の監査の判断待ちと、選択肢ごとの項目の `id`。直せる項目と SQLite の壊れ（件数が 0 より大きい
/// もの）ごとに選択肢を1つ置き、直せない項目は文に書く。`agreed`（前の版で賛成した項目）の最初のものを推す。
pub(crate) fn integrity_item(
    report: &AuditReport,
    now: Timestamp,
    backups: &Path,
    agreed: &BTreeSet<String>,
) -> (AttentionItem, Vec<String>) {
    let found: Vec<&AuditCheck> = report.checks.iter().filter(|c| c.count > 0).collect();
    let total: u64 = found.iter().map(|c| c.count).sum();
    let broken = if report.broken() {
        "SQLite の検査で壊れが見つかったので、参照の検査はしていません。"
    } else {
        ""
    };
    let (asked, kept): (Vec<&AuditCheck>, Vec<&AuditCheck>) =
        found.iter().partition(|check| offered(check.id));
    let ids: Vec<String> = asked.iter().map(|check| check.id.to_owned()).collect();
    let mut options: Vec<String> = asked.iter().map(|check| option_text(check)).collect();
    options.push(KEEP_OPTION.into());
    let kept_text = if kept.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = kept
            .iter()
            .map(|check| format!("{} {} 件", check.title, check.count))
            .collect();
        format!(
            "{}は直しません（企画が作業とスレッドの名前の一部でつなぎ直せず、発言の行は消すと出来事の記録を\
             読み直せなくなるため。どれも画面には出ません）。",
            list.join("、")
        )
    };
    let recommended = ids
        .iter()
        .position(|id| agreed.contains(id))
        .map(|at| at as u32);
    let agreed_text = if agreed.is_empty() {
        String::new()
    } else {
        let list: Vec<&str> = agreed.iter().map(|id| title_of(id)).collect();
        format!(
            "前の版の判断待ちで賛成した案（{}）は、その答えでは直していないので聞き直します。",
            list.join("、")
        )
    };
    let backups = backups.display();
    let item = AttentionItem {
        id: AttentionId(format!("{INTEGRITY_PREFIX}{:x}", now.unix_secs())),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "週に1回の保存先の整合性の監査で、{} 項目・合わせて {total} 件見つけました。{broken}{kept_text}\
             直す案に賛成のものをすべて選んでください。選んだ案は答えた時点で、直前に保存先の写しを \
             {backups} に取ってから直します（答えた時点でもう直っていたものは触りません）。{agreed_text}\
             答えなくても困りません。7日たつと取り下げます。",
            found.len()
        ),
        options,
        multi_select: true,
        recommended,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: Timestamp::from_unix_secs(now.unix_secs() + DEADLINE_SECS),
        on_timeout: TimeoutDefault::Cancel,
        premise: None,
        replaces: None,
        resolution: None,
        risk: Some(RiskTier::ReversibleWrite),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some(format!(
                "直前の写し（{backups} のいちばん新しいもの）から戻す。サービスを止め、\
                 `deck-store-admin restore` で新しい保存先に戻して入れ替える"
            )),
            until: None,
        }),
        display: None,
        suggestion: None,
    };
    (item, ids)
}

/// 整合性の監査への答えを確かめる。「どれも今は直さない」はほかと一緒に選べない。
pub(crate) fn check_integrity_answer(
    item: &AttentionItem,
    answer: &AttentionAnswer,
) -> Result<(), ApiError> {
    if !is_integrity_ask(&item.id) {
        return Ok(());
    }
    if let AttentionAnswer::Choice(choice) = answer {
        let keep = item.options.len().saturating_sub(1) as u32;
        if choice.indexes.contains(&keep) && choice.indexes.len() > 1 {
            return Err(super::invalid(format!(
                "「{KEEP_OPTION}」はほかの案と一緒に選べない"
            )));
        }
    }
    Ok(())
}

/// 今の保存先を、一時フォルダに写してから監査する（写しは Online Backup API で取るので、サービスが
/// 動いていても、壊れの検査と参照の検査が同じ時点の中身を見る）。写しは終わったら消す。
fn audit_live(database: &Path) -> Result<AuditReport, StoreError> {
    let work = tempfile::Builder::new()
        .prefix(".deck-integrity-watch-")
        .tempdir()?;
    let copy = deck_store::backup_database(database, work.path())?;
    let report = deck_store::audit_database(&copy)?;
    work.close()?;
    Ok(report)
}

impl Service {
    /// 週に1回、今の保存先の整合性を調べ、見つけたものがあれば直す案を判断待ちで聞く（定期の処理）。
    pub fn watch_integrity(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        if self.draining() {
            return Ok(());
        }
        let now = self.clock.now();
        let database = {
            let watch = lock(&self.integrity_watch);
            if !watch.due(now) {
                return Ok(());
            }
            watch.database.clone()
        };
        if !database.is_file() {
            return Ok(());
        }
        // 監査は時間がかかることがあるので、ロックを持たずに行う。
        let report = match audit_live(&database) {
            Ok(report) => report,
            Err(error) => {
                eprintln!(
                    "deck-service: 保存先の整合性の監査に失敗した（次の見回りで試し直す）: {error}"
                );
                return Ok(());
            }
        };
        self.after_audit(&report, now)
    }

    /// 監査の結果から、判断待ちを開くかを決めて覚える。
    fn after_audit(&self, report: &AuditReport, now: Timestamp) -> Result<(), StoreError> {
        let found = signature(report);
        let mut inner = lock(&self.inner);
        // 頭で確かめてからここまでの間に停止していれば、開かずに次の回へ残す（#773）。
        if !self.bot_running() {
            return Ok(());
        }
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|a| is_integrity_ask(&a.id))
            .map(|a| a.id)
            .collect();
        lock(&self.integrity_watch).forget_closed(&open);
        let still_open = !open.is_empty();
        if !lock(&self.integrity_watch).should_open(&found, still_open) {
            drop(inner);
            lock(&self.integrity_watch).looked(now, found, None);
            return Ok(());
        }
        let (item, options) = {
            let watch = lock(&self.integrity_watch);
            integrity_item(report, now, &watch.backup_dir(), &watch.file.agreed)
        };
        let id = item.id.clone();
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
        drop(inner);
        lock(&self.integrity_watch).remember_ask(&id, options);
        let total: u64 = found.values().sum();
        let levels = report
            .checks
            .iter()
            .filter(|c| c.count > 0 && c.level == AuditLevel::Broken)
            .count();
        eprintln!(
            "deck-service: 保存先の整合性の監査で {total} 件見つけ、直す案を聞いた（{id}、壊れの項目 {levels}）"
        );
        lock(&self.integrity_watch).looked(now, found, Some(id));
        Ok(())
    }
}

/// 答えで選んだ項目（「どれも今は直さない」と範囲の外は除く）。
fn chosen_indexes(item: &AttentionItem) -> Vec<usize> {
    let keep = item.options.len().saturating_sub(1);
    match &item.answer {
        Some(AttentionAnswer::Choice(choice)) => choice
            .indexes
            .iter()
            .map(|at| *at as usize)
            .filter(|at| *at < keep)
            .collect(),
        _ => Vec::new(),
    }
}

/// 直した結果を知らせる判断待ち（選択肢なし。7日で取り下げる）。
fn fixed_note(ask: String, now: Timestamp) -> AttentionItem {
    AttentionItem {
        id: AttentionId(format!("{FIXED_PREFIX}{:x}", now.unix_secs())),
        kind: AttentionKind::Blocked,
        status: AttentionStatus::Open,
        ask,
        options: Vec::new(),
        multi_select: false,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: Timestamp::from_unix_secs(now.unix_secs() + DEADLINE_SECS),
        on_timeout: TimeoutDefault::Cancel,
        premise: None,
        replaces: None,
        resolution: None,
        risk: None,
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: None,
        display: None,
        suggestion: None,
    }
}

/// 直した数の一文（「紐づけ先がない紐づけ 3 件」など）。
fn fixed_text(fixed: &BTreeMap<&'static str, u64>) -> String {
    let parts: Vec<String> = fixed
        .iter()
        .map(|(id, count)| format!("{} {count} 件", title_of(id)))
        .collect();
    parts.join("、")
}

impl Service {
    /// 整合性の監査の答えを受けて、賛成した案を直す（#242 の④）。直す前に保存先の写しを取り、取れなければ
    /// 何も直さない。前の版の判断待ちの答えでは直さず、次の監査で聞き直す。
    pub(crate) fn deliver_integrity_answer(&self, item: &AttentionItem) {
        let record = lock(&self.integrity_watch).take_ask(&item.id);
        let indexes = chosen_indexes(item);
        if indexes.is_empty() {
            if record.is_some() {
                lock(&self.integrity_watch).clear_agreed();
            }
            return;
        }
        let Some(record) = record.filter(|record| record.version == ASK_VERSION) else {
            let ids: Vec<&'static str> = indexes
                .iter()
                .filter_map(|at| item.options.get(*at))
                .filter_map(|text| id_of_option(text))
                .collect();
            eprintln!(
                "deck-service: 整合性の監査の前の版の判断待ち（{}）の答えでは直さない。次の監査で聞き直す（賛成: {}）",
                item.id.0,
                ids.join("、")
            );
            lock(&self.integrity_watch).agreed_on_old_ask(ids);
            return;
        };
        lock(&self.integrity_watch).clear_agreed();
        let ids: Vec<&str> = indexes
            .iter()
            .filter_map(|at| record.options.get(*at))
            .map(String::as_str)
            .collect();
        let restore = ids.iter().any(|id| RESTORE_ONLY.contains(id));
        let fixable: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|id| REPAIRABLE.contains(id))
            .collect();
        let now = self.clock.now();
        let restore_text = if restore { RESTORE_STEPS } else { "" };
        let ask = if fixable.is_empty() {
            restore_text.to_owned()
        } else {
            match self.repair_integrity(&fixable, now) {
                Ok((fixed, copy)) => {
                    let what = fixed_text(&fixed);
                    eprintln!(
                        "deck-service: 整合性の監査で賛成した案を直した（{}）: {what}。直す前の写し: {}",
                        item.id.0,
                        copy.display()
                    );
                    format!(
                        "整合性の監査で賛成した案を直しました：{what}（答えた時点でもう直っていたものは\
                         数えていません）。直す前の保存先の写しは {} です。戻すときは、サービスを止めて\
                         この写しを `deck-store-admin restore` で新しい保存先に戻し、入れ替えます。{restore_text}",
                        copy.display()
                    )
                }
                Err(error) => {
                    eprintln!(
                        "deck-service: 整合性の監査の直す案を直せなかった（{}、何も直していない）: {error}",
                        item.id.0
                    );
                    format!(
                        "整合性の監査で賛成した案を直せませんでした。何も変えていません（{error}）。\
                         次の監査で、まだ当てはまるものをもう一度聞きます。{restore_text}"
                    )
                }
            }
        };
        if ask.is_empty() {
            return;
        }
        let mut inner = lock(&self.inner);
        if let Err(error) = self.record(
            &mut inner,
            now,
            DeckEvent::AttentionOpened(fixed_note(ask, now)),
        ) {
            eprintln!("deck-service: 整合性の監査の結果を知らせられない: {error}");
        }
    }

    /// 直す前に写しを取り、今の状態で直す計画を作って記録する。直した数と写しの場所を返す。
    fn repair_integrity(
        &self,
        ids: &[&str],
        now: Timestamp,
    ) -> Result<(BTreeMap<&'static str, u64>, PathBuf), StoreError> {
        let (database, dir) = {
            let watch = lock(&self.integrity_watch);
            (watch.database.clone(), watch.backup_dir())
        };
        // 写しを取れなければ何も直さない（保存先のファイルがないときも）。
        let copy = deck_store::backup_database(&database, &dir)?;
        if let Err(error) = deck_store::prune_backups(&dir, KEEP_BACKUPS) {
            eprintln!(
                "deck-service: {} の古い写しを片付けられない: {error}",
                dir.display()
            );
        }
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let plan = deck_store::plan_repair(&state, ids, now);
        self.record_all_repairing(&mut inner, now, plan.events)?;
        Ok((plan.fixed, copy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_store::{DeckStore, SqliteStore, StoreLocation};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn check(id: &'static str, count: u64) -> AuditCheck {
        AuditCheck {
            id,
            level: AuditLevel::Reference,
            title: "紐づけ先（企画・作業・Track）がない紐づけ",
            count,
            samples: (0..count).map(|n| format!("binding-{n}")).take(5).collect(),
        }
    }

    fn report(checks: Vec<AuditCheck>) -> AuditReport {
        AuditReport {
            backup: PathBuf::from("deck.sqlite3"),
            audited_at: at(0),
            schema_version: 1,
            rev: Rev(1),
            skipped_references: false,
            checks,
        }
    }

    /// 監査のあいだに停止したら、判断待ちを開かずに次の回へ残す（#773）。再開すれば開く。
    #[test]
    fn a_pause_during_the_audit_leaves_the_ask_for_the_next_round() {
        let h = super::super::board_sync::tests::harness();
        let found = report(vec![check("binding_without_target", 3)]);
        let asks = || {
            let state = lock(&h.service.inner).store.state().unwrap();
            let open = state.open_attention.into_iter();
            open.filter(|a| is_integrity_ask(&a.id)).count()
        };
        h.service.bot_test_pause_now();
        h.service.after_audit(&found, at(100)).unwrap();
        assert_eq!(asks(), 0);
        assert_eq!(h.service.bot_drive().unwrap(), BotPhase::Paused);
        h.service.bot_test_command(BotOperation::Resume);
        h.service.after_audit(&found, at(200)).unwrap();
        assert_eq!(asks(), 1);
    }

    #[test]
    fn the_ask_offers_fixable_checks_and_states_the_rest() {
        let mut messages = check("messages_without_session", 2);
        messages.title = "セッションがない会話の発言";
        let found = report(vec![
            check("binding_without_target", 3),
            check("work_without_project", 0),
            messages,
        ]);
        let backups = Path::new("/data/integrity-backups");
        let (item, ids) = integrity_item(&found, at(100), backups, &BTreeSet::new());
        assert!(is_integrity_ask(&item.id));
        assert_eq!(ids, ["binding_without_target"]);
        assert_eq!(item.risk, Some(RiskTier::ReversibleWrite));
        let how = item
            .reversal
            .as_ref()
            .and_then(|r| r.how.as_deref())
            .unwrap();
        assert!(how.contains("/data/integrity-backups"), "{how}");
        assert_eq!(item.on_timeout, TimeoutDefault::Cancel);
        assert_eq!(item.deadline, Some(at(100 + DEADLINE_SECS)));
        assert!(item.multi_select && item.recommended.is_none());
        assert_eq!(
            item.options,
            [
                "紐づけ先（企画・作業・Track）がない紐づけ 3 件（例: binding-0、binding-1） → 紐づけを外す",
                KEEP_OPTION,
            ]
        );
        assert!(item.ask.contains("2 項目・合わせて 5 件"), "{}", item.ask);
        assert!(
            item.ask
                .contains("セッションがない会話の発言 2 件は直しません"),
            "{}",
            item.ask
        );
        assert!(item.ask.contains("直前に保存先の写しを"), "{}", item.ask);
        let both = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0, 1],
            edits: None,
            reason: None,
        });
        assert!(check_integrity_answer(&item, &both).is_err());
        let fix = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: None,
        });
        assert!(check_integrity_answer(&item, &fix).is_ok());
        // 前の版で賛成した項目は推す。
        let agreed: BTreeSet<String> = ["binding_without_target".to_owned()].into();
        let (item, _) = integrity_item(&found, at(100), backups, &agreed);
        assert_eq!(item.recommended, Some(0));
        assert!(item.ask.contains("聞き直します"), "{}", item.ask);
    }

    #[test]
    fn old_option_texts_map_back_to_their_checks() {
        for (id, title) in AUDIT_CHECKS {
            let text = format!("{title} 3 件（例: x） → 何か");
            assert_eq!(id_of_option(&text), Some(*id), "{text}");
        }
        assert_eq!(id_of_option(KEEP_OPTION), None);
    }

    #[test]
    fn the_same_result_is_not_asked_again_until_it_clears() {
        let mut watch = IntegrityWatch::default();
        assert!(watch.due(at(0)));
        let three = signature(&report(vec![check("binding_without_target", 3)]));
        assert!(
            !watch.should_open(&Signature::new(), false),
            "何もなければ開かない"
        );
        assert!(watch.should_open(&three, false));
        assert!(!watch.should_open(&three, true), "前の判断待ちが開いている");
        watch.looked(
            at(0),
            three.clone(),
            Some(AttentionId("integrity:0".into())),
        );
        assert!(!watch.due(at(EVERY_SECS - 1)));
        assert!(watch.due(at(EVERY_SECS)));
        assert!(!watch.should_open(&three, false), "同じ結果は聞かない");
        let four = signature(&report(vec![check("binding_without_target", 4)]));
        assert!(watch.should_open(&four, false), "件数が変われば聞く");
        // 直って何も見つからなくなったら、また同じものが出たときに聞く。
        watch.looked(at(EVERY_SECS), Signature::new(), None);
        assert!(watch.should_open(&three, false));
        assert_eq!(watch.file.runs.len(), 2);
    }

    #[test]
    fn the_history_keeps_the_newest_runs_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = IntegrityWatch::open(dir.path(), PathBuf::new());
        for n in 0..(KEEP_RUNS as i64 + 3) {
            watch.looked(at(n * EVERY_SECS), Signature::new(), None);
        }
        let reopened = IntegrityWatch::open(dir.path(), PathBuf::new());
        assert_eq!(reopened.file.runs.len(), KEEP_RUNS);
        assert_eq!(reopened.file.runs[0].at, at(3 * EVERY_SECS));
        assert!(!reopened.due(at((KEEP_RUNS as i64 + 2) * EVERY_SECS)));
    }

    #[test]
    fn a_weekly_audit_of_the_live_database_opens_one_ask_and_then_waits() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        // 調べる保存先：参照切れのない SQLite の保存先。
        let data = tempfile::tempdir().unwrap();
        let database = data.path().join("deck.sqlite3");
        let store = SqliteStore::open(StoreLocation {
            database: database.clone(),
            backup_dir: data.path().join("backups"),
        })
        .unwrap();
        assert!(store.state().is_ok());
        drop(store);
        lock(&service.integrity_watch).database = database;
        service.watch_integrity().unwrap();
        // きれいな保存先では何も開かず、見た時刻だけ進める。
        let opened = |service: &Service| {
            lock(&service.inner)
                .store
                .state()
                .unwrap()
                .open_attention
                .iter()
                .filter(|a| is_integrity_ask(&a.id))
                .count()
        };
        assert_eq!(opened(&service), 0);
        let watch = lock(&service.integrity_watch);
        assert_eq!(watch.file.runs.len(), 1);
        assert!(watch.file.runs[0].found.is_empty());
        drop(watch);
        // 見つけたものがあれば1件開き、同じ結果では開き直さない。
        let found = report(vec![check("binding_without_target", 2)]);
        let now = service.clock.now();
        service.after_audit(&found, now).unwrap();
        assert_eq!(opened(&service), 1);
        service.after_audit(&found, now).unwrap();
        assert_eq!(opened(&service), 1);
    }

    /// 写しを取る本物の保存先と、参照切れのある保存（テストの MemoryStore）を持つサービス。
    struct Rig {
        _home: tempfile::TempDir,
        data: tempfile::TempDir,
        service: Service,
    }

    const GHOST: &str = "ghost";

    fn rig(with_database: bool) -> Rig {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let data = tempfile::tempdir().unwrap();
        let database = data.path().join("deck.sqlite3");
        if with_database {
            drop(
                SqliteStore::open(StoreLocation {
                    database: database.clone(),
                    backup_dir: data.path().join("backups"),
                })
                .unwrap(),
            );
        }
        lock(&service.integrity_watch).database = database;
        // ない企画とないセッションを指す紐づけと、ないセッションの判断待ち。
        let attention = AttentionItem {
            id: AttentionId("orphan".into()),
            session: Some(SessionId(GHOST.into())),
            ..fixed_note("?".into(), at(1))
        };
        let now = service.clock.now();
        let mut inner = lock(&service.inner);
        service
            .record_all(
                &mut inner,
                now,
                vec![
                    DeckEvent::BindingAdded(ghost_binding()),
                    DeckEvent::AttentionOpened(attention),
                ],
            )
            .unwrap();
        drop(inner);
        Rig {
            _home: home,
            data,
            service,
        }
    }

    fn ghost_binding() -> WorkBinding {
        WorkBinding {
            session: SessionId(GHOST.into()),
            target: BindingTarget::Project(ProjectId("gone".into())),
        }
    }

    impl Rig {
        /// 監査の結果から判断待ちを開き、その ID を返す。
        fn ask(&self, checks: Vec<AuditCheck>) -> AttentionId {
            self.ask_later(checks, 0)
        }

        /// `later` 秒あとに監査した結果から判断待ちを開く（判断待ちの ID は秒で決まるため）。
        fn ask_later(&self, checks: Vec<AuditCheck>, later: i64) -> AttentionId {
            let now = self.service.clock.now();
            let now = Timestamp::from_unix_secs(now.unix_secs() + later).unwrap();
            self.service.after_audit(&report(checks), now).unwrap();
            self.open()
                .into_iter()
                .find(|a| is_integrity_ask(&a.id) && !a.id.0.starts_with(FIXED_PREFIX))
                .expect("判断待ちが開いている")
                .id
        }

        fn answer(&self, id: &AttentionId, indexes: Vec<u32>) {
            self.service
                .answer_attention(
                    id,
                    AnswerRequest {
                        answer: AttentionAnswer::Choice(ChoiceAnswer {
                            indexes,
                            edits: None,
                            reason: None,
                        }),
                        idempotency_key: IdempotencyKey(format!("k-{}", id.0)),
                        approval: None,
                    },
                )
                .unwrap();
        }

        fn open(&self) -> Vec<AttentionItem> {
            lock(&self.service.inner)
                .store
                .state()
                .unwrap()
                .open_attention
        }

        fn has_binding(&self) -> bool {
            lock(&self.service.inner)
                .store
                .state()
                .unwrap()
                .bindings
                .contains(&ghost_binding())
        }

        fn orphan_open(&self) -> bool {
            self.open().iter().any(|a| a.id.0 == "orphan")
        }

        fn note(&self) -> Option<String> {
            self.open()
                .into_iter()
                .find(|a| a.id.0.starts_with(FIXED_PREFIX))
                .map(|a| a.ask)
        }

        fn copies(&self) -> usize {
            fs::read_dir(self.data.path().join(BACKUP_DIR))
                .map(|dir| dir.count())
                .unwrap_or(0)
        }
    }

    fn found() -> Vec<AuditCheck> {
        vec![
            check("binding_without_session", 1),
            check("open_attention_without_session", 1),
        ]
    }

    #[test]
    fn only_the_agreed_checks_are_fixed_after_a_copy() {
        let rig = rig(true);
        let id = rig.ask(found());
        // 選択肢は 0: 紐づけ、1: 判断待ち、2: どれも今は直さない。紐づけだけ選ぶ。
        rig.answer(&id, vec![0]);
        assert!(!rig.has_binding(), "賛成した紐づけは外れる");
        assert!(rig.orphan_open(), "選ばなかった判断待ちは残る");
        assert_eq!(rig.copies(), 1, "直す前に写しを1つ取る");
        let note = rig.note().expect("直した結果を知らせる");
        assert!(note.contains("セッションがない紐づけ 1 件"), "{note}");
        assert!(note.contains(BACKUP_DIR), "{note}");
        assert!(lock(&rig.service.integrity_watch).file.asks.is_empty());
    }

    /// ON の正式対象でセッションが欠けた判断と、壊れた紐づけを一緒に修復しても、両方直り、閉鎖の原因が
    /// `repair` になる（前は、タグのない正式対象の閉鎖で修復の全体が失敗した）。
    #[cfg(feature = "decision_explanation_ordinary_enrollment")]
    #[test]
    fn repairing_a_strict_enrolled_question_and_a_broken_binding_together_records_the_repair_cause()
    {
        use deck_store::{ClosureCause, DecisionScopeUpdate};

        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let database = data.path().join("deck.sqlite3");
        let store = SqliteStore::open(StoreLocation {
            database: database.clone(),
            backup_dir: data.path().join("backups"),
        })
        .unwrap();
        let service = super::super::checkpoints::tests::service_over(home.path(), Box::new(store));
        lock(&service.integrity_watch).database = database;
        let now = service.clock.now();
        let project = ProjectId("p".into());
        let mut inner = lock(&service.inner);
        service
            .record_all(
                &mut inner,
                now,
                vec![DeckEvent::ProjectUpdated(ProjectSummary {
                    active: true,
                    icon_version: None,
                    id: project.clone(),
                    name: "企画".into(),
                    column: Column::InProgress,
                    priority: None,
                    tags: vec![],
                    kinds: vec![],
                    tone: None,
                    hue: None,
                    repos: vec![],
                    updated_at: None,
                })],
            )
            .unwrap();
        inner
            .store
            .set_decision_scopes(
                &project,
                &[DecisionScopeUpdate {
                    scope: DecisionScope::OrdinaryAnswerAttention,
                    enabled: true,
                    expected_revision: 0,
                }],
                now,
            )
            .unwrap();
        let orphan = AttentionItem {
            id: AttentionId("orphan".into()),
            kind: AttentionKind::Decision,
            options: vec!["A".into(), "B".into()],
            session: Some(SessionId(GHOST.into())),
            ..fixed_note("?".into(), at(1))
        };
        service
            .record_all_enrolling(
                &mut inner,
                now,
                vec![
                    DeckEvent::BindingAdded(ghost_binding()),
                    DeckEvent::AttentionOpened(orphan),
                ],
                Some(&super::super::decision_explanation::EnrollRequest {
                    id: AttentionId("orphan".into()),
                    project,
                }),
            )
            .unwrap();
        assert!(
            inner
                .store
                .decision_enrollment(&AttentionId("orphan".into()))
                .unwrap()
                .is_some_and(|e| e.strict),
            "orphan は正式対象として登録されている"
        );
        drop(inner);
        let rig = Rig {
            _home: home,
            data,
            service,
        };
        let id = rig.ask(found());
        rig.answer(&id, vec![0, 1]);
        assert!(!rig.has_binding(), "壊れた紐づけが直る");
        assert!(!rig.orphan_open(), "セッションが欠けた判断も直る");
        let cause = lock(&rig.service.inner)
            .store
            .decision_closure_cause_of(&AttentionId("orphan".into()))
            .unwrap();
        assert_eq!(cause, Some(ClosureCause::Repair));
    }

    #[test]
    fn keeping_everything_changes_nothing() {
        let rig = rig(true);
        let id = rig.ask(found());
        rig.answer(&id, vec![2]);
        assert!(rig.has_binding() && rig.orphan_open());
        assert_eq!(rig.copies(), 0);
        assert!(rig.note().is_none());
    }

    #[test]
    fn nothing_is_fixed_without_a_copy() {
        let rig = rig(false);
        let id = rig.ask(found());
        rig.answer(&id, vec![0, 1]);
        assert!(rig.has_binding() && rig.orphan_open());
        let note = rig.note().expect("直せなかったことを知らせる");
        assert!(note.contains("何も変えていません"), "{note}");
    }

    #[test]
    fn rows_fixed_in_the_meantime_are_left_alone() {
        let rig = rig(true);
        let id = rig.ask(found());
        // 答える前に、紐づけはほかの道で外れた。
        let now = rig.service.clock.now();
        let mut inner = lock(&rig.service.inner);
        rig.service
            .record(&mut inner, now, DeckEvent::BindingRemoved(ghost_binding()))
            .unwrap();
        let before = inner.store.state().unwrap().rev;
        drop(inner);
        rig.answer(&id, vec![0]);
        let note = rig.note().unwrap();
        assert!(note.contains("セッションがない紐づけ 0 件"), "{note}");
        // 答えで閉じた出来事と知らせの出来事だけで、直す出来事はない。
        let deck_store::EventsSince::Events(events) = lock(&rig.service.inner)
            .store
            .events_since(before, 100)
            .unwrap()
        else {
            panic!("出来事を読めない");
        };
        assert!(
            events
                .iter()
                .all(|e| !matches!(e.event, DeckEvent::BindingRemoved(_))),
            "{events:?}"
        );
        assert!(rig.orphan_open());
    }

    #[test]
    fn a_broken_database_only_gets_the_restore_steps() {
        let rig = rig(true);
        let mut broken = check("sqlite_integrity", 1);
        broken.level = AuditLevel::Broken;
        let id = rig.ask(vec![broken]);
        rig.answer(&id, vec![0]);
        assert!(rig.has_binding() && rig.orphan_open());
        assert_eq!(rig.copies(), 0, "直さないので写しも取らない");
        let note = rig.note().unwrap();
        assert!(note.contains("deck-store-admin restore"), "{note}");
    }

    #[test]
    fn an_answer_to_an_older_version_s_ask_fixes_nothing_and_is_asked_again() {
        let rig = rig(true);
        let checks = || {
            let mut binding = check("binding_without_session", 1);
            binding.title = "セッションがない紐づけ";
            vec![binding]
        };
        let id = rig.ask(checks());
        // 前の版が出した判断待ち：選択肢の対応を覚えていない。
        lock(&rig.service.integrity_watch).file.asks.clear();
        rig.answer(&id, vec![0]);
        assert!(rig.has_binding());
        assert_eq!(rig.copies(), 0);
        let watch = lock(&rig.service.integrity_watch);
        assert!(watch.file.agreed.contains("binding_without_session"));
        assert!(watch.file.asked.is_empty(), "同じ結果でも聞き直す");
        drop(watch);
        // 次の監査で同じ結果でも開き、前に賛成した案を推す。
        let again = rig.ask_later(checks(), 10);
        assert_ne!(again, id);
        let item = rig.open().into_iter().find(|a| a.id == again).unwrap();
        assert_eq!(item.recommended, Some(0));
        rig.answer(&again, vec![0]);
        assert!(!rig.has_binding());
        assert!(lock(&rig.service.integrity_watch).file.agreed.is_empty());
    }
}
