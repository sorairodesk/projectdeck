//! 週に1回の整合性の監査（#242 の③）。今の保存先を読むだけで調べ、見つけたものがあれば、件数と
//! 直す案を1件の低いリスクの判断待ちにまとめて利用者に聞く。自動では直さない。
//!
//! - 調べ方：今の保存先（`<data_dir>/deck.sqlite3`）を一時フォルダに写し（[`deck_store::backup_database`]。
//!   保存先は読むだけで、サービスが動いたままでよい）、その写しに deck-store の監査
//!   （[`deck_store::audit_database`]）をかける。写しは終わったら消す。保存先のファイルがなければ（試験用の保存
//!   など）調べない。
//! - 間隔：前に調べてから [`EVERY_SECS`]（7日）たったら調べる。初めては起動のあとすぐ。ドレインの間は
//!   調べない（切り替えたあとの版が調べる）。
//! - 聞き方：見つけた項目ごとに「項目・件数・直す案（消す・つなぎ直す・閉じる・戻す）」の選択肢を並べ、
//!   賛成する案を選んでもらう（複数選べる）。最後は「どれも今は直さない」。判断待ちの ID は
//!   `integrity:<時刻>`。リスクの段階は低い（`read`。答えても今は何も変わらない。直す処理は、採用して
//!   からの次の段で作る）。期限は7日で、答えがなければ取り下げる（`cancel`）。期限の前の知らせ（#268）は
//!   送らない。
//! - 同じ結果が続く間は開かない：見つけた項目と件数の組（[`Signature`]）が、前に開いたときと同じなら
//!   開かない。何も見つからなかったら覚えを空に戻すので、直ったあとにまた同じものが出れば開く。前の
//!   判断待ちがまだ開いていれば、閉じるまで次を開かない。
//! - 推移：調べるたびに、時刻と項目ごとの件数を覚えに残す（新しい [`KEEP_RUNS`] 回分）。
//! - 覚えは dot の記憶のフォルダの `integrity_watch.json`。
//! - 監査に失敗したら（保存先を読めないなど）、ログに出して、次の見回りでもう一度試す。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{AuditCheck, AuditLevel, AuditReport, StoreError};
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

/// `integrity_watch.json` の中身。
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
}

/// 整合性の監査の覚え。
#[derive(Debug, Default)]
pub(crate) struct IntegrityWatch {
    /// 覚えのファイル。空なら保存しない。
    path: Option<PathBuf>,
    /// 調べる保存先。
    database: PathBuf,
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
            version: 1,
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

/// 項目ごとの直す案。項目の名前は deck-store の監査（`audit.rs`）の `id`。
fn fix_for(check: &AuditCheck) -> &'static str {
    match check.id {
        "sqlite_integrity" | "sqlite_foreign_keys" => {
            "壊れる前のバックアップから戻す（サービスを止めて行う）"
        }
        "work_without_project" | "track_without_project" | "thread_without_project" => {
            "企画につなぎ直す（つなぐ先がなければしまう）"
        }
        "binding_without_session" | "binding_without_target" => "紐づけを消す",
        "open_attention_without_session" | "open_attention_without_work" => {
            "判断待ちを取り下げて閉じる"
        }
        "open_permission_on_ended_session" => "権限の確認を断って閉じる",
        "messages_without_session" | "thread_chat_without_session" => {
            "発言を消す（残しても害はないので、そのままでもよい）"
        }
        _ => "中身を見て決める",
    }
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
        fix_for(check)
    )
}

/// 整合性の監査の判断待ち。見つけた項目（件数が 0 より大きいもの）ごとに選択肢を1つ置く。
pub(crate) fn integrity_item(report: &AuditReport, now: Timestamp) -> AttentionItem {
    let found: Vec<&AuditCheck> = report.checks.iter().filter(|c| c.count > 0).collect();
    let total: u64 = found.iter().map(|c| c.count).sum();
    let broken = if report.broken() {
        "SQLite の検査で壊れが見つかったので、参照の検査はしていません。"
    } else {
        ""
    };
    let mut options: Vec<String> = found.iter().map(|check| option_text(check)).collect();
    options.push(KEEP_OPTION.into());
    AttentionItem {
        id: AttentionId(format!("{INTEGRITY_PREFIX}{:x}", now.unix_secs())),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "週に1回の保存先の整合性の監査で、{} 項目・合わせて {total} 件見つけました。{broken}\
             直す案に賛成のものをすべて選んでください。今は何も直しません（直す処理は次の段で作り、\
             そのとき賛成したものから直します）。答えなくても困りません。7日たつと取り下げます。",
            found.len()
        ),
        options,
        multi_select: true,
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
        risk: Some(RiskTier::Read),
        by_policy: None,
        reversal: None,
        display: None,
    }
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
        let still_open = inner
            .store
            .state()?
            .open_attention
            .iter()
            .any(|a| is_integrity_ask(&a.id));
        if !lock(&self.integrity_watch).should_open(&found, still_open) {
            drop(inner);
            lock(&self.integrity_watch).looked(now, found, None);
            return Ok(());
        }
        let item = integrity_item(report, now);
        let id = item.id.clone();
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
        drop(inner);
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

    #[test]
    fn the_ask_lists_counts_and_fixes_and_changes_nothing() {
        let found = report(vec![
            check("binding_without_target", 3),
            check("work_without_project", 0),
        ]);
        let item = integrity_item(&found, at(100));
        assert!(is_integrity_ask(&item.id));
        assert_eq!(item.risk, Some(RiskTier::Read));
        assert_eq!(item.on_timeout, TimeoutDefault::Cancel);
        assert_eq!(item.deadline, Some(at(100 + DEADLINE_SECS)));
        assert!(item.multi_select && item.recommended.is_none());
        assert_eq!(
            item.options,
            [
                "紐づけ先（企画・作業・Track）がない紐づけ 3 件（例: binding-0、binding-1） → 紐づけを消す",
                KEEP_OPTION,
            ]
        );
        assert!(item.ask.contains("1 項目・合わせて 3 件"), "{}", item.ask);
        let both = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0, 1],
            edits: None,
        });
        assert!(check_integrity_answer(&item, &both).is_err());
        let fix = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
        });
        assert!(check_integrity_answer(&item, &fix).is_ok());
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
}
