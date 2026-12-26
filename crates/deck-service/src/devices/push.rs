//! 判断待ちと権限の確認を、スマホに ntfy で知らせる。
//!
//! iPhone のアプリは無料の署名で入れているので APNs を使えない。そこで、判断待ちが開いたら
//! [ntfy](https://ntfy.sh) の topic に送り、iPhone の ntfy アプリで受ける。送るのはサービスの PC の
//! `curl` で、HTTP のクライアントを依存に足さない。
//!
//! - 開いてすぐ答えられたもの（自動で通る権限の確認など）は知らせない。開いてから `delay` 待ち、
//!   まだ開いていれば送る。
//! - 既定では、判断待ちの中身（`ask`）を送らず、種類だけを送る（ntfy.sh は外のサーバーなので）。
//!   設定の `detail` で中身も送る。
//! - 本文（JSON）は `curl` の引数に置かず、標準入力から渡す（`--data-binary @-`）。引数は `ps` で
//!   ほかの利用者からも見えるので、`detail` の判断待ちの中身を出さないため。
//! - 送れなくても Deck の動きは止めない。標準エラーに書くだけにする。
//! - おやすみモード（#412）の夜は、MCP 窓口の接続の許可だけを知らせ、ほかは朝のまとめに回す。
//! - 企画の1日の目安に届いたら、急ぎでない判断待ちは1件ずつ送らず、次の朝の1通にまとめる
//!   （#272、`service/attention_digest.rs`）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, AttentionStatus, DeckEvent, OvernightSummary,
    Reversibility, TimeoutDefault, percent_encode,
};
use deck_sources::{CommandRunner, SystemRunner};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::{JoinHandle, spawn_blocking};

use super::notifications::Notifications;
use crate::Service;
use crate::attention;
use crate::service::PushPlan;

/// 知らせる中身に入れる `ask` の長さの上限（文字）。
const MAX_DETAIL_CHARS: usize = 200;

/// ntfy で知らせる設定（設定ファイルの `ntfy`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NtfySettings {
    /// ntfy のサーバー（`https://ntfy.sh` など）。末尾の `/` は付けない。
    pub server: String,
    pub topic: String,
    /// `Authorization: Bearer <token>` の1行を書いたファイル（`curl -H @<file>`）。鍵をかけた topic に使う。
    pub token_file: Option<PathBuf>,
    /// 判断待ちの中身（`ask` と作業）も送る。
    pub detail: bool,
    /// Deck の Web 版の URL（`http://…/web/`）。通知を押すと、その判断待ち1件
    /// （`<click>#/attention/<id>`）が開く。
    pub click: Option<String>,
    /// 開いてから送るまで待つ時間。
    pub delay: Duration,
}

/// ntfy へ送るもの。
pub struct Ntfy {
    settings: NtfySettings,
    runner: Arc<dyn CommandRunner>,
}

impl Ntfy {
    pub fn new(settings: NtfySettings) -> Self {
        Self::with_runner(
            settings,
            Arc::new(SystemRunner {
                timeout: Duration::from_secs(20),
                ..Default::default()
            }),
        )
    }

    pub fn with_runner(settings: NtfySettings, runner: Arc<dyn CommandRunner>) -> Self {
        Self { settings, runner }
    }

    pub fn delay(&self) -> Duration {
        self.settings.delay
    }

    /// 判断待ち1件の知らせ（ntfy の JSON で送る形）。
    pub fn message(&self, item: &AttentionItem) -> Value {
        let mut item = item.clone();
        attention::decorate(&mut item);
        let display = item.display.as_ref();
        let label = display.map_or("判断待ち", |display| display.kind_label.as_str());
        let message = if self.settings.detail {
            detail_text(&item)
        } else {
            "Deck を開いて確かめてください".to_owned()
        };
        let mut body = json!({
            "topic": self.settings.topic,
            "title": format!("Deck: {label}"),
            "message": message,
            "tags": ["bell"],
            "priority": if item.kind == AttentionKind::Permission { 4 } else { 3 },
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(attention_url(click, &item.id));
        }
        body
    }

    /// 期限の近い判断待ち1件の知らせ（[`Service::remind_deadlines`]）。`left_secs` は期限までの秒数。
    /// 中身（`ask` と作業）は、[`Ntfy::message`] と同じく `detail` のときだけ送る。
    pub fn deadline_message(&self, item: &AttentionItem, left_secs: i64) -> Value {
        let mut item = item.clone();
        attention::decorate(&mut item);
        let label = item
            .display
            .as_ref()
            .map_or("判断待ち", |display| display.kind_label.as_str());
        let after = match item.timeout_action() {
            TimeoutDefault::Hold => "答えるまで待ち続けます",
            TimeoutDefault::Proceed => "推す案で進めます",
            TimeoutDefault::Cancel => "取り下げます",
        };
        let mut message = format!(
            "期限まであと{}。期限を過ぎると{after}",
            left_text(left_secs)
        );
        if self.settings.detail {
            message.push('\n');
            message.push_str(&detail_text(&item));
        }
        let mut body = json!({
            "topic": self.settings.topic,
            "title": format!("Deck: 期限の近い{label}"),
            "message": message,
            "tags": ["hourglass"],
            "priority": 4,
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(attention_url(click, &item.id));
        }
        body
    }

    /// 期限つきで戻せる判断を通したあと、戻せる期限の前の知らせ（[`Service::remind_deadlines`]、#268④）。
    /// `left_secs` は戻せる期限までの秒数。中身（`ask`・作業・戻し方）は `detail` のときだけ送る。
    pub fn rollback_message(&self, item: &AttentionItem, left_secs: i64) -> Value {
        let mut item = item.clone();
        attention::decorate(&mut item);
        let mut message = format!(
            "通した判断を戻せるのはあと{}です。過ぎると戻せません",
            left_text(left_secs)
        );
        if self.settings.detail {
            message.push('\n');
            message.push_str(&detail_text(&item));
            let how = item
                .reversal
                .as_ref()
                .and_then(|plan| plan.how.as_deref())
                .map(str::trim)
                .filter(|how| !how.is_empty());
            if let Some(how) = how {
                let mut text: String = how.chars().take(MAX_DETAIL_CHARS).collect();
                if how.chars().count() > MAX_DETAIL_CHARS {
                    text.push('…');
                }
                message.push_str(&format!("\n戻し方: {text}"));
            }
        }
        let mut body = json!({
            "topic": self.settings.topic,
            "title": "Deck: 戻せる期限が近い判断",
            "message": message,
            "tags": ["rewind"],
            "priority": 4,
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(attention_url(click, &item.id));
        }
        body
    }

    /// 答えのないリスクの高い判断待ち1件の知らせ直し（[`Service::remind_deadlines`]、#237①）。
    /// `waited_secs` は開いてからの秒数、`round` は何回目の知らせ直しか（1回目は優先度4、2回目からは5）。
    /// 中身（`ask` と作業）は、[`Ntfy::message`] と同じく `detail` のときだけ送る。
    /// 答えのない判断の知らせ直し（#237①）。`seen_secs_ago` は最後に画面で見てからの秒数で、まだ見て
    /// いなければ `None`。見ていないものと、見たがまだ答えていないもので文を分ける（#237・#254）。
    pub fn escalation_message(
        &self,
        item: &AttentionItem,
        waited_secs: i64,
        seen_secs_ago: Option<i64>,
        round: u32,
    ) -> Value {
        let mut item = item.clone();
        attention::decorate(&mut item);
        let label = item
            .display
            .as_ref()
            .map_or("判断待ち", |display| display.kind_label.as_str());
        let kind = match &item.reversal {
            Some(plan) if plan.reversibility != Reversibility::Irreversible => {
                "リスクの高い判断です"
            }
            _ => "やり直せない判断です",
        };
        let (state, mut message) = match seen_secs_ago {
            None => (
                "まだ見ていない",
                format!(
                    "開いてから{}、まだ画面で開かれていません。{kind}",
                    left_text(waited_secs)
                ),
            ),
            Some(ago) => (
                "見たまま答えを待っている",
                format!(
                    "開いてから{}、答えがありません。最後に画面で開いたのは{}前です。{kind}",
                    left_text(waited_secs),
                    left_text(ago)
                ),
            ),
        };
        if self.settings.detail {
            message.push('\n');
            message.push_str(&detail_text(&item));
        }
        let mut body = json!({
            "topic": self.settings.topic,
            "title": format!("Deck: {state}{label}（{round}回目の知らせ直し）"),
            "message": message,
            "tags": ["warning"],
            "priority": if round >= 2 { 5 } else { 4 },
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(attention_url(click, &item.id));
        }
        body
    }

    /// おやすみモードの夜が終わったときの、朝のまとめの1通。件数だけを送り、判断待ちの中身は送らない
    /// （`detail` でも送らない。中身は Deck の画面で読む）。
    pub fn overnight_message(&self, summary: &OvernightSummary) -> Value {
        let counts = [
            ("答えを待つ判断", summary.waiting.len()),
            ("Deck が決めた判断", summary.decided.len()),
            ("断った権限の確認", summary.declined.len()),
            ("期限で閉じた判断", summary.timed_out.len()),
            ("止まりとぶつかりの知らせ", summary.notices.len()),
        ];
        let message = if counts.iter().all(|(_, count)| *count == 0) {
            "夜のあいだに、待たせた判断はありません".to_owned()
        } else {
            counts
                .iter()
                .filter(|(_, count)| *count > 0)
                .map(|(label, count)| format!("{label} {count} 件"))
                .collect::<Vec<_>>()
                .join("、")
        };
        let mut body = json!({
            "topic": self.settings.topic,
            "title": "Deck: おやすみモードのまとめ",
            "message": message,
            "tags": ["sunrise"],
            "priority": 3,
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(click);
        }
        body
    }

    /// 届くかを確かめるテストの1通。
    pub fn test_message(&self) -> Value {
        let mut body = json!({
            "topic": self.settings.topic,
            "title": "Deck: 通知のテスト",
            "message": "Deck からの通知が届くかを確かめる1通です",
            "tags": ["bell"],
            "priority": 3,
        });
        if let Some(click) = &self.settings.click {
            body["click"] = json!(click);
        }
        body
    }

    /// `curl` に渡す引数。本文は標準入力から読ませる（[`Ntfy::send`]）。
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "-fsS",
            "--max-time",
            "15",
            "-H",
            "Content-Type: application/json",
        ]
        .map(String::from)
        .into();
        if let Some(file) = &self.settings.token_file {
            args.push("-H".into());
            args.push(format!("@{}", file.display()));
        }
        args.push("--data-binary".into());
        args.push("@-".into());
        args.push(self.settings.server.clone());
        args
    }

    /// 送る。失敗したらそのわけ。
    pub fn send(&self, body: &Value) -> Result<(), String> {
        let args = self.args();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self
            .runner
            .run_input("curl", &args, body.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        match output.code {
            Some(0) => Ok(()),
            Some(code) => Err(format!(
                "curl が {code} で終わった: {}",
                output.stderr.trim()
            )),
            None => Err("curl がシグナルで終わった".into()),
        }
    }
}

/// `detail` のときに送る中身：判断待ちの見出し（長ければ切る）と、作業の Issue。
fn detail_text(item: &AttentionItem) -> String {
    let title = item
        .display
        .as_ref()
        .map_or(item.ask.as_str(), |display| display.title.as_str());
    let mut text: String = title.chars().take(MAX_DETAIL_CHARS).collect();
    if title.chars().count() > MAX_DETAIL_CHARS {
        text.push('…');
    }
    if let Some(work) = &item.work {
        text.push_str(&format!(
            "\n{}/{}#{}",
            work.repo.owner, work.repo.name, work.issue.0
        ));
    }
    text
}

/// 期限までの残り（分で切り上げる）。「2時間」「1時間40分」「25分」。
fn left_text(secs: i64) -> String {
    let minutes = (secs.max(0) + 59) / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}分"),
        (h, 0) => format!("{h}時間"),
        (h, m) => format!("{h}時間{m}分"),
    }
}

/// Web 版で判断待ち1件を開く URL。Web 版の `#/attention/<id>`（deck-web の `route::attention_href`）。
pub fn attention_url(web: &str, id: &AttentionId) -> String {
    let base = web.split('#').next().unwrap_or(web);
    format!("{base}#/attention/{}", percent_encode(&id.0))
}

/// 判断待ちが開くのを見張り、待つ時間がたってもまだ開いていれば ntfy で知らせる。送るかどうかと送り先は
/// 送る直前の設定（[`Notifications`]）で決めるので、画面で変えたらすぐ効く。
pub fn spawn_push(service: Arc<Service>, notifications: Arc<Notifications>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let subscribed = {
            let service = service.clone();
            spawn_blocking(move || service.subscribe(None)).await
        };
        let mut live = match subscribed {
            Ok(Ok(subscription)) => subscription.live,
            Ok(Err(error)) => {
                eprintln!(
                    "deck-service: ntfy の知らせを始められない: {}",
                    error.message
                );
                return;
            }
            Err(error) => {
                eprintln!("deck-service: ntfy の知らせを始められない: {error}");
                return;
            }
        };
        loop {
            let envelope = match live.recv().await {
                Ok(envelope) => envelope,
                // 遅れて取りこぼした分は知らせない（多くはすでに答えたもの）。
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            let DeckEvent::AttentionOpened(item) = &envelope.event else {
                continue;
            };
            // リスクの段階の設定で Deck がその場で答えたものは知らせない。
            if item.status != AttentionStatus::Open || item.is_by_policy() {
                continue;
            }
            // 保留の確認（#841）は、10分前に元の確認で知らせている。
            if deck_api::is_held_permission(&item.id) {
                continue;
            }
            if notifications.sender().is_none() {
                continue;
            }
            let item = item.clone();
            let service = service.clone();
            let notifications = notifications.clone();
            tokio::spawn(async move {
                tokio::time::sleep(notifications.delay()).await;
                let sent = spawn_blocking(move || {
                    if !service.attention_is_open(&item.id) {
                        return;
                    }
                    // おやすみモードの夜は、MCP 窓口の接続の許可だけを知らせ、ほかは朝のまとめに回す。
                    if !service.pushes_now(&item.id) {
                        return;
                    }
                    // 待つ間に通知を切ったら送らない。
                    let Some(ntfy) = notifications.sender() else {
                        return;
                    };
                    // 1日の目安に届いた企画の急ぎでない判断待ちは、朝のまとめに回す（#272）。
                    let result = match service.attention_push_plan(&item) {
                        PushPlan::Send => ntfy.send(&ntfy.message(&item)),
                        PushPlan::Held => return,
                        PushPlan::Reached(reached) => {
                            let result = ntfy.send(&reached.body(&ntfy));
                            if result.is_ok() {
                                service.mark_attention_target_reached(&reached);
                            }
                            result
                        }
                    };
                    if let Err(error) = &result {
                        eprintln!("deck-service: ntfy に送れなかった: {error}");
                    }
                    notifications.record(service.clock.now(), false, result);
                })
                .await;
                if let Err(error) = sent {
                    eprintln!("deck-service: ntfy の送信が異常終了した: {error}");
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use deck_api::{IssueNumber, ProjectId, RepoRef, Timestamp, WorkRef};
    use deck_sources::{CommandOutput, SourceError};

    use super::*;

    /// 送った `curl` の引数と標準入力を覚える。
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(Vec<String>, String)>>);

    impl CommandRunner for Recorder {
        fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
            panic!("本文は標準入力で渡す");
        }

        fn run_input(
            &self,
            program: &str,
            args: &[&str],
            input: &[u8],
        ) -> Result<CommandOutput, SourceError> {
            let mut call = vec![program.to_owned()];
            call.extend(args.iter().map(|arg| arg.to_string()));
            let input = String::from_utf8(input.to_vec()).unwrap();
            self.0.lock().unwrap().push((call, input));
            Ok(CommandOutput {
                code: Some(0),
                ..CommandOutput::default()
            })
        }
    }

    fn settings(detail: bool) -> NtfySettings {
        NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-abc".into(),
            token_file: Some(PathBuf::from("/etc/deck/ntfy-token")),
            detail,
            click: Some("http://100.64.1.3:18765/web/".into()),
            delay: Duration::from_secs(10),
        }
    }

    fn item() -> AttentionItem {
        AttentionItem {
            id: AttentionId("a1".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どちらの案で進めますか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: None,
            work: Some(WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(7),
            }),
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(1).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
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

    #[test]
    fn sends_only_the_kind_unless_detail_is_on() {
        let recorder = Arc::new(Recorder::default());
        let ntfy = Ntfy::with_runner(settings(false), recorder.clone());
        let body = ntfy.message(&item());
        assert_eq!(body["topic"], "deck-abc");
        assert_eq!(body["title"], "Deck: 決めてほしいこと");
        assert_eq!(body["message"], "Deck を開いて確かめてください");
        assert_eq!(body["click"], "http://100.64.1.3:18765/web/#/attention/a1");
        assert_eq!(body["priority"], 3);
        ntfy.send(&body).unwrap();
        {
            let calls = recorder.0.lock().unwrap();
            let (call, _) = &calls[0];
            assert_eq!(call[0], "curl");
            assert!(call.contains(&"@/etc/deck/ntfy-token".to_owned()));
            assert_eq!(call.last().unwrap(), "https://ntfy.sh");
            // 鍵は引数に出さず、ファイルから読ませる。
            assert!(!call.iter().any(|arg| arg.contains("Bearer")));
        }

        let detailed_ntfy = Ntfy::with_runner(settings(true), recorder.clone());
        let detailed = detailed_ntfy.message(&item());
        assert_eq!(detailed["message"], "どちらの案で進めますか\no/r#7");
        // 中身を送るときも、本文は引数（`ps` で見える）に出さず、標準入力で渡す。
        detailed_ntfy.send(&detailed).unwrap();
        let calls = recorder.0.lock().unwrap();
        let (call, input) = &calls[1];
        assert!(
            call.windows(2).any(|pair| pair == ["--data-binary", "@-"]),
            "{call:?}"
        );
        assert!(
            !call.iter().any(|arg| arg.contains("どちらの案")),
            "{call:?}"
        );
        let sent: Value = serde_json::from_str(input).unwrap();
        assert_eq!(sent, detailed);
    }

    #[test]
    fn the_link_opens_the_one_attention_item() {
        let id = AttentionId("perm:s 1/2".into());
        let url = attention_url("http://h/web/#/attention", &id);
        assert!(url.starts_with("http://h/web/#/attention/"), "{url}");
        assert!(!url.contains(' '), "{url}");
        assert_eq!(url.matches('#').count(), 1, "{url}");
    }

    #[test]
    fn the_deadline_reminder_says_what_happens_and_keeps_the_ask_back() {
        let ntfy = Ntfy::with_runner(settings(false), Arc::new(Recorder::default()));
        let body = ntfy.deadline_message(&item(), 2 * 3600);
        assert_eq!(body["title"], "Deck: 期限の近い決めてほしいこと");
        assert_eq!(
            body["message"],
            "期限まであと2時間。期限を過ぎると答えるまで待ち続けます"
        );
        assert_eq!(body["click"], "http://100.64.1.3:18765/web/#/attention/a1");
        assert_eq!(body["priority"], 4);
        let mut proceed = item();
        proceed.on_timeout = deck_api::TimeoutDefault::Proceed;
        proceed.recommended = Some(0);
        proceed.high_impact = Some(false);
        let detailed = Ntfy::with_runner(settings(true), Arc::new(Recorder::default()))
            .deadline_message(&proceed, 100 * 60 + 1);
        assert_eq!(
            detailed["message"],
            "期限まであと1時間41分。期限を過ぎると推す案で進めます\nどちらの案で進めますか\no/r#7"
        );
    }

    #[test]
    fn the_rollback_reminder_says_how_long_it_can_still_be_undone() {
        let mut passed = item();
        passed.reversal = Some(deck_api::ReversalPlan {
            reversibility: deck_api::Reversibility::Windowed,
            how: Some("古い版に戻す".into()),
            until: None,
        });
        let body = Ntfy::with_runner(settings(false), Arc::new(Recorder::default()))
            .rollback_message(&passed, 3600);
        assert_eq!(body["title"], "Deck: 戻せる期限が近い判断");
        assert_eq!(
            body["message"],
            "通した判断を戻せるのはあと1時間です。過ぎると戻せません"
        );
        assert_eq!(body["click"], "http://100.64.1.3:18765/web/#/attention/a1");
        let detailed = Ntfy::with_runner(settings(true), Arc::new(Recorder::default()))
            .rollback_message(&passed, 59 * 60);
        assert_eq!(
            detailed["message"],
            "通した判断を戻せるのはあと59分です。過ぎると戻せません\nどちらの案で進めますか\no/r#7\n戻し方: 古い版に戻す"
        );
    }

    #[test]
    fn the_resend_says_how_long_it_waited_and_raises_the_priority() {
        let ntfy = Ntfy::with_runner(settings(false), Arc::new(Recorder::default()));
        let mut risky = item();
        risky.risk = Some(deck_api::RiskTier::Irreversible);
        // まだ画面で見ていない判断待ち。
        let first = ntfy.escalation_message(&risky, 4 * 3600, None, 1);
        assert_eq!(
            first["title"],
            "Deck: まだ見ていない決めてほしいこと（1回目の知らせ直し）"
        );
        assert_eq!(
            first["message"],
            "開いてから4時間、まだ画面で開かれていません。やり直せない判断です"
        );
        assert_eq!(first["priority"], 4);
        assert_eq!(first["click"], "http://100.64.1.3:18765/web/#/attention/a1");
        risky.reversal = Some(deck_api::ReversalPlan {
            reversibility: Reversibility::Windowed,
            how: None,
            until: None,
        });
        let second = Ntfy::with_runner(settings(true), Arc::new(Recorder::default()))
            .escalation_message(&risky, 8 * 3600, Some(90 * 60), 2);
        assert_eq!(second["priority"], 5);
        // 見たがまだ答えていない判断待ち。
        assert_eq!(
            second["title"],
            "Deck: 見たまま答えを待っている決めてほしいこと（2回目の知らせ直し）"
        );
        assert_eq!(
            second["message"],
            "開いてから8時間、答えがありません。最後に画面で開いたのは1時間30分前です。リスクの高い判断です\nどちらの案で進めますか\no/r#7"
        );
    }

    #[test]
    fn left_time_is_rounded_up_to_the_minute() {
        assert_eq!(left_text(7200), "2時間");
        assert_eq!(left_text(6000), "1時間40分");
        assert_eq!(left_text(1499), "25分");
        assert_eq!(left_text(1), "1分");
        assert_eq!(left_text(-5), "0分");
    }

    #[test]
    fn long_asks_are_cut() {
        let ntfy = Ntfy::with_runner(settings(true), Arc::new(Recorder::default()));
        let mut long = item();
        long.ask = "あ".repeat(300);
        long.work = None;
        let message = ntfy.message(&long)["message"].as_str().unwrap().to_owned();
        assert_eq!(message.chars().count(), MAX_DETAIL_CHARS + 1);
        assert!(message.ends_with('…'));
    }
}
