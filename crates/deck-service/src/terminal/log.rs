//! 端末の記録。いつ・だれが・どこで開いて閉じたかを1行ずつ残す。
//!
//! 打った文字、出力、動かしたコマンドは残さない。書ける欄をここで決めた型に限り、断ったわけも決まった
//! 種類だけにして、中身が文として紛れ込む道を作らない。端末の出力に伏字は掛けられない（途中で切れ、
//! カーソルを動かす記号が混じる）ので、外へ流さないことで守る。

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use deck_api::Timestamp;
use serde::Serialize;

use super::access::{Actor, Refusal};
use super::limits::Full;
use super::pty::Ended;
use super::settings::Settings;
use super::{lifecycle, pty::OpenError};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const TERMINAL_LOG_FILE: &str = "terminal-log.jsonl";
/// 大きさの上限。超える前に、前のファイルとして横に回す（それより前のものは捨てる）。
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// 要求してきた相手。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Who<'a> {
    /// 人かトークンか。どちらとも決まらずに断ったときは `None`。
    pub actor: Option<Actor>,
    /// Tailscale の login（あれば）。
    pub login: Option<&'a str>,
    /// 相手のアドレス。`tailscale serve` を通ると、この PC のものになる。
    pub from: Option<&'a str>,
}

/// どの端末か。まだ開いていない（断った）ときは `terminal` がない。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Place<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<&'a str>,
    /// 端末が動く PC。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<&'a str>,
}

/// 閉じたわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// シェルが自分で終わった。
    Shell,
    /// 「閉じる」。
    Asked,
    /// 「全部閉じる」。
    AskedAll,
    /// スイッチを切った。
    SwitchedOff,
    /// つないだまま、打たずに時間が来た。
    Idle,
    /// 切れたまま時間が来た。
    Detached,
    /// 開いてからの上限。
    Longest,
    /// 版の切り替えか、サービスの停止。
    ServiceStopped,
}

impl From<lifecycle::Reason> for CloseReason {
    fn from(reason: lifecycle::Reason) -> Self {
        match reason {
            lifecycle::Reason::Idle => Self::Idle,
            lifecycle::Reason::Detached => Self::Detached,
            lifecycle::Reason::Longest => Self::Longest,
        }
    }
}

/// 断ったわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefuseReason {
    TokenNotConfigured,
    OtherOrigin,
    NotFromScreen,
    /// スイッチが切れている。
    SwitchedOff,
    /// その操作は、この相手にはできない（トークンでスイッチを変える、人の端末に触れるなど）。
    NotAllowed,
    HostFull,
    TokensFull,
    /// 開いてよい場所ではない。
    Place,
    /// 版の切り替えの準備中など、今は開けない。
    NotNow,
    /// `setpriv` がない。
    NoSetpriv,
    /// 起こせなかった。
    Failed,
}

impl From<Refusal> for RefuseReason {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::TokenNotConfigured => Self::TokenNotConfigured,
            Refusal::OtherOrigin => Self::OtherOrigin,
            Refusal::NotFromScreen => Self::NotFromScreen,
        }
    }
}

impl From<Full> for RefuseReason {
    fn from(full: Full) -> Self {
        match full {
            Full::Host => Self::HostFull,
            Full::Tokens => Self::TokensFull,
        }
    }
}

impl From<&OpenError> for RefuseReason {
    fn from(error: &OpenError) -> Self {
        match error {
            OpenError::NoSetpriv => Self::NoSetpriv,
            OpenError::NoDir(_) => Self::Place,
            OpenError::NoShell(_) | OpenError::Failed(_) => Self::Failed,
        }
    }
}

/// 起きたこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Opened,
    Connected,
    Disconnected,
    /// 閉じた。`bytes` は出力の量。
    Closed {
        reason: CloseReason,
        ended: Ended,
        bytes: u64,
    },
    Refused(RefuseReason),
    /// スイッチを変えた（変えたあとの値）。
    Switched(Settings),
}

/// ファイルの1行。
#[derive(Serialize)]
struct Line<'a> {
    v: u32,
    /// UNIX 時刻の秒。
    at: i64,
    event: &'static str,
    /// だれが。時間やシェルの終わりで閉じたときのように、相手がいなければない。
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<&'a str>,
    #[serde(flatten)]
    place: Place<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<CloseReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<RefuseReason>,
    /// シェルの終了コード。
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agents: Option<bool>,
}

fn line<'a>(at: Timestamp, who: Option<Who<'a>>, place: Place<'a>, event: Event) -> Line<'a> {
    let mut line = Line {
        v: 1,
        at: at.unix_secs(),
        event: "",
        actor: who.and_then(|who| who.actor).map(|actor| match actor {
            Actor::Person => "person",
            Actor::Token => "token",
        }),
        login: who.and_then(|who| who.login),
        from: who.and_then(|who| who.from),
        place,
        closed: None,
        refused: None,
        code: None,
        bytes: None,
        enabled: None,
        agents: None,
    };
    line.event = match event {
        Event::Opened => "opened",
        Event::Connected => "connected",
        Event::Disconnected => "disconnected",
        Event::Closed {
            reason,
            ended,
            bytes,
        } => {
            line.closed = Some(reason);
            line.code = ended.code;
            line.bytes = Some(bytes);
            "closed"
        }
        Event::Refused(reason) => {
            line.refused = Some(reason);
            "refused"
        }
        Event::Switched(settings) => {
            line.enabled = Some(settings.enabled);
            line.agents = Some(settings.agents);
            "switched"
        }
    };
    line
}

/// 記録。サービスに1つ。
#[derive(Debug)]
pub struct TerminalLog {
    /// 書くのと回すのを、同時に2つ動かさない。
    file: Mutex<PathBuf>,
    max: u64,
}

impl TerminalLog {
    /// `file` は [`TERMINAL_LOG_FILE`] の場所。まだなくてよい。
    pub fn new(file: PathBuf) -> Self {
        Self {
            file: Mutex::new(file),
            max: MAX_BYTES,
        }
    }

    /// 1行足す。
    pub fn record(
        &self,
        at: Timestamp,
        who: Option<Who<'_>>,
        place: Place<'_>,
        event: Event,
    ) -> io::Result<()> {
        let mut text = serde_json::to_string(&line(at, who, place, event))?;
        text.push('\n');
        let file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let size = match fs::metadata(&*file) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == ErrorKind::NotFound => 0,
            Err(error) => return Err(error),
        };
        if size > 0 && size + text.len() as u64 > self.max {
            fs::rename(&*file, old(&file))?;
        }
        // login と相手のアドレスが入るので、持ち主だけが読めるようにする。
        let mut out = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&*file)?;
        // 前の行が途中までしか書けていなければ、行を改める（つながると2行とも読めなくなる）。
        if !ends_with_newline(&mut out)? {
            text.insert(0, '\n');
        }
        out.write_all(text.as_bytes())
    }
}

/// 空か、改行で終わっているか。
fn ends_with_newline(file: &mut File) -> io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last == *b"\n")
}

/// 回した先（`terminal-log.old.jsonl`）。
fn old(file: &Path) -> PathBuf {
    file.with_extension("old.jsonl")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::{Value, json};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    const PLACE: Place<'_> = Place {
        terminal: Some("t1"),
        host: Some("local"),
        project: Some("p"),
        track: Some("tr1"),
        session: Some("s1"),
    };

    fn read(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn who_where_and_why_are_written_one_line_each() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_LOG_FILE);
        let log = TerminalLog::new(path.clone());
        let person = Who {
            actor: Some(Actor::Person),
            login: Some("me@example.com"),
            from: Some("127.0.0.1"),
        };
        let token = Who {
            actor: Some(Actor::Token),
            login: None,
            from: Some("100.64.0.2"),
        };
        log.record(at(1), Some(person), PLACE, Event::Opened)
            .unwrap();
        log.record(at(2), Some(token), PLACE, Event::Connected)
            .unwrap();
        log.record(at(3), Some(token), PLACE, Event::Disconnected)
            .unwrap();
        log.record(
            at(4),
            None,
            PLACE,
            Event::Closed {
                reason: lifecycle::Reason::Detached.into(),
                ended: Ended {
                    by_shell: false,
                    code: Some(129),
                },
                bytes: 42,
            },
        )
        .unwrap();
        log.record(
            at(5),
            Some(token),
            Place::default(),
            Event::Refused(Full::Tokens.into()),
        )
        .unwrap();
        log.record(
            at(6),
            Some(person),
            Place::default(),
            Event::Switched(Settings {
                enabled: true,
                agents: false,
            }),
        )
        .unwrap();
        let place = |mut line: Value| {
            let at = line.as_object_mut().unwrap();
            for (name, value) in [
                ("terminal", "t1"),
                ("host", "local"),
                ("project", "p"),
                ("track", "tr1"),
                ("session", "s1"),
            ] {
                at.insert(name.into(), value.into());
            }
            line
        };
        assert_eq!(
            read(&path),
            [
                place(json!({"v":1,"at":1,"event":"opened","actor":"person",
                    "login":"me@example.com","from":"127.0.0.1"})),
                place(
                    json!({"v":1,"at":2,"event":"connected","actor":"token","from":"100.64.0.2"})
                ),
                place(
                    json!({"v":1,"at":3,"event":"disconnected","actor":"token","from":"100.64.0.2"})
                ),
                place(
                    json!({"v":1,"at":4,"event":"closed","closed":"detached","code":129,"bytes":42})
                ),
                json!({"v":1,"at":5,"event":"refused","actor":"token","from":"100.64.0.2",
                    "refused":"tokens_full"}),
                json!({"v":1,"at":6,"event":"switched","actor":"person","login":"me@example.com",
                    "from":"127.0.0.1","enabled":true,"agents":false}),
            ]
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// 起こせなかったわけの文（OS のエラーやパス）は、記録に写さない。
    #[test]
    fn a_failure_is_written_as_its_kind_only() {
        let kinds = [
            (OpenError::NoSetpriv, "no_setpriv"),
            (OpenError::NoShell("/bin/SECRET".into()), "failed"),
            (OpenError::NoDir("/SECRET".into()), "place"),
            (OpenError::Failed("SECRET".into()), "failed"),
        ];
        for (error, kind) in kinds {
            let event = Event::Refused((&error).into());
            let text = serde_json::to_string(&line(at(1), None, PLACE, event)).unwrap();
            assert!(!text.contains("SECRET"), "{text}");
            assert!(text.contains(&format!(r#""refused":"{kind}""#)), "{text}");
        }
    }

    /// ファイルに残る名前なので、変えると前の行と読み方が分かれる。
    #[test]
    fn the_reasons_keep_their_names() {
        use CloseReason as C;
        use RefuseReason as R;
        assert_eq!(
            serde_json::to_value([
                C::Shell,
                C::Asked,
                C::AskedAll,
                C::SwitchedOff,
                lifecycle::Reason::Idle.into(),
                lifecycle::Reason::Detached.into(),
                lifecycle::Reason::Longest.into(),
                C::ServiceStopped,
            ])
            .unwrap(),
            json!([
                "shell",
                "asked",
                "asked_all",
                "switched_off",
                "idle",
                "detached",
                "longest",
                "service_stopped"
            ])
        );
        assert_eq!(
            serde_json::to_value([
                Refusal::TokenNotConfigured.into(),
                Refusal::OtherOrigin.into(),
                Refusal::NotFromScreen.into(),
                R::SwitchedOff,
                R::NotAllowed,
                Full::Host.into(),
                Full::Tokens.into(),
                R::Place,
                R::NotNow,
                R::NoSetpriv,
                R::Failed,
            ])
            .unwrap(),
            json!([
                "token_not_configured",
                "other_origin",
                "not_from_screen",
                "switched_off",
                "not_allowed",
                "host_full",
                "tokens_full",
                "place",
                "not_now",
                "no_setpriv",
                "failed"
            ])
        );
    }

    #[test]
    fn a_half_written_line_does_not_swallow_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_LOG_FILE);
        fs::write(&path, "{\"v\":1,\"at\":").unwrap();
        let log = TerminalLog::new(path.clone());
        for n in 1..=2 {
            log.record(at(n), None, PLACE, Event::Opened).unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(serde_json::from_str::<Value>(lines[0]).is_err());
        for line in &lines[1..] {
            assert_eq!(
                serde_json::from_str::<Value>(line).unwrap()["event"],
                "opened"
            );
        }
    }

    #[test]
    fn a_full_file_moves_aside_and_the_one_before_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_LOG_FILE);
        let log = TerminalLog {
            file: Mutex::new(path.clone()),
            max: 400,
        };
        let one = serde_json::to_string(&line(at(10), None, PLACE, Event::Opened))
            .unwrap()
            .len() as u64
            + 1;
        let fits = 400 / one;
        assert!(fits >= 2, "試験の上限が小さすぎる");
        let seconds = |path: &Path| -> Vec<i64> {
            read(path)
                .iter()
                .map(|line| line["at"].as_i64().unwrap())
                .collect()
        };
        let total = i64::try_from(fits).unwrap() * 2 + 1;
        for n in 0..total {
            log.record(at(10 + n), None, PLACE, Event::Opened).unwrap();
            assert!(fs::metadata(&path).unwrap().len() <= 400);
        }
        // いちばん古い分は消え、その次の分が横に残り、最後の1行が今のファイルにある。
        let fits = i64::try_from(fits).unwrap();
        assert_eq!(
            seconds(&dir.path().join("terminal-log.old.jsonl")),
            (10 + fits..10 + 2 * fits).collect::<Vec<_>>()
        );
        assert_eq!(seconds(&path), [10 + 2 * fits]);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn the_limit_is_5_mb() {
        assert_eq!(TerminalLog::new("x".into()).max, 5_242_880);
    }
}
