//! ほかの企画の bot が見つけた Deck 自身の不具合を、Deck のリポジトリの Issue にする（#796）。dot の MCP の
//! `report_deck_issue`。
//!
//! 企画の境目をこえて公開の場所に書く、ただ1つの道なので、次を重ねて守る。
//!
//! - 作成先は選ばせない。動いている版の `release.json` の `repo`（[`RunningRelease`]）を持つ企画だけ
//!   （[`DeckReports::from_config`]）。`create_issue` の範囲（受け持ちの企画だけ）は変えない。
//! - 決まった欄だけを受け、会話やログを自動では付けない。どの企画から来たかも本文に書かない。
//! - いつも利用者が全文を読んで許可してから作る（[`Gate::Always`]）。「Idea から Issue を作るときの設定」の
//!   「自動」は、その企画の Idea をその企画のリポジトリに作る許しで、ほかの企画の中身を公開の場所に出す
//!   許しではないので、見ない。bot は待たずに元の作業を続ける。おやすみモードでも決めない
//!   （`overnight_decide.rs`）。
//! - ほかの企画の名前や手元のフォルダなどが入っていれば、伏せずに断る（[`screen`]）。行う直前にもう一度
//!   見る（利用者が直して許可した文と、待つ間に増えた企画のため）。
//! - 似た Issue があれば作らずに見せる（[`similar`]）。
//!
//! 作るときは `create_issue` と同じく Idea を残して Issue にし、Idea の列に入れる。採用は利用者が決める。

mod screen;
pub(super) mod similar;

use std::collections::BTreeSet;

use screen::{PrivateWords, Screen};

use serde_json::{Value, json};

use super::bot_control::{ToolSet, ToolTarget};
use super::dot_writes::{DotWrite, Gate, Resolved, arguments, same_repo};
use super::*;

/// できた Issue に付けるラベル。
const LABEL: &str = "bug";
/// 文の欄1つの上限（文字数）。長いログや会話を貼らせない。
const FIELD_CHARS: usize = 2_000;
/// 画面の名前の上限（文字数）。
const SCREEN_CHARS: usize = 80;
/// 起きた時刻が、今よりこの秒数まで先でも受ける（時計のずれ）。
const CLOCK_SLACK_SECS: i64 = 300;
/// 承認を待つ報告の上限。出し続ける bot で判断待ちをあふれさせない。
const WAITING_MAX: usize = 10;
/// 似た Issue と一緒に返す、本文の初めの文字数。
const EXCERPT_CHARS: usize = 400;
/// 作るまでに出せる版の長さ（コミットの頭）。
const COMMIT_CHARS: usize = 12;
/// bot に返す文の終わりに足す。
const GO_ON: &str = "答えを待たずに、元の作業を続ける。";

/// Deck 自身の不具合の出し先と、公開の場所に書かない言葉。[`Service::enable_deck_reports`] で渡す。
pub struct DeckReports {
    project: ProjectId,
    repo: RepoRef,
    commit: String,
    /// 設定にある、公開の場所に書かない言葉（PC の名前、フォルダの道のりなど）。
    words: PrivateWords,
}

impl DeckReports {
    /// 動いている版のリポジトリを持つ企画を、設定から探す。版が分からない（開発中の実行）か、持つ企画が
    /// ちょうど1つでなければ `None`（道具を出さない）。
    pub fn from_config(
        config: &crate::FileConfig,
        running: Option<RunningRelease>,
    ) -> Option<Self> {
        let running = running?;
        let (owner, name) = running.repo.as_deref()?.split_once('/')?;
        let source = RepoRef {
            owner: owner.into(),
            name: name.into(),
        };
        let mut owners = config
            .projects
            .iter()
            .filter_map(|p| Some((p, p.repos.iter().find(|r| same_repo(r, &source))?)));
        let (project, repo) = owners.next()?;
        if owners.next().is_some() {
            eprintln!(
                "deck-service: {owner}/{name} を持つ企画が2つ以上あるので、Deck の不具合の道具（report_deck_issue）は出さない"
            );
            return None;
        }
        Some(Self {
            project: project.id.clone(),
            repo: repo.clone(),
            commit: running.commit.chars().take(COMMIT_CHARS).collect(),
            words: PrivateWords::from_config(config),
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Surface {
    Web,
    Mac,
    Ios,
    Cli,
    Bot,
    Other,
}

impl Surface {
    const ALL: [Surface; 6] = [
        Surface::Web,
        Surface::Mac,
        Surface::Ios,
        Surface::Cli,
        Surface::Bot,
        Surface::Other,
    ];

    fn label(self) -> &'static str {
        match self {
            Surface::Web => "Web 版",
            Surface::Mac => "Mac のアプリ",
            Surface::Ios => "iPhone・iPad のアプリ",
            Surface::Cli => "CLI",
            Surface::Bot => "bot（道具や知らせ）",
            Surface::Other => "そのほか",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArgs {
    title: String,
    happened: String,
    expected: String,
    surface: Surface,
    screen: String,
    #[serde(default)]
    steps: String,
    #[serde(default)]
    occurred_at: Option<String>,
    #[serde(default)]
    distinct_from: Vec<u32>,
    #[serde(default)]
    distinct_from_waiting: bool,
}

impl ReportArgs {
    /// 前後の空白を落とし、要る欄と長さを確かめる。
    fn checked(mut self) -> Result<Self, ApiError> {
        for (name, text, max, required) in [
            ("happened", &mut self.happened, FIELD_CHARS, true),
            ("expected", &mut self.expected, FIELD_CHARS, true),
            ("screen", &mut self.screen, SCREEN_CHARS, true),
            ("steps", &mut self.steps, FIELD_CHARS, false),
        ] {
            *text = text.replace("\r\n", "\n").trim().to_owned();
            if required && text.is_empty() {
                return Err(invalid(format!("{name} を書く")));
            }
            if text.chars().count() > max {
                return Err(invalid(format!(
                    "{name} は {max} 文字までにする（ログや会話は貼らず、要点を書く）"
                )));
            }
        }
        if self.screen.contains('\n') {
            return Err(invalid("screen は1行にする"));
        }
        Ok(self)
    }

    /// 検査する欄。
    fn fields(&self) -> [(&'static str, &str); 5] {
        [
            ("title", &self.title),
            ("happened", &self.happened),
            ("expected", &self.expected),
            ("screen", &self.screen),
            ("steps", &self.steps),
        ]
    }

    fn body(&self, commit: &str, at: &str) -> String {
        let steps = match self.steps.as_str() {
            "" => "（分かっていない）",
            steps => steps,
        };
        body(
            [&self.happened, &self.expected, steps, &self.screen],
            self.surface,
            commit,
            at,
        )
    }
}

/// Issue の本文。`texts` は、起きたこと・期待したこと・再現の手順・画面や機能。
fn body(texts: [&str; 4], surface: Surface, commit: &str, at: &str) -> String {
    let [happened, expected, steps, screen] = texts;
    format!(
        "## 起きたこと\n\n{happened}\n\n## 期待したこと\n\n{expected}\n\n## 再現の手順\n\n{steps}\n\n## 環境\n\n- Deck の版：{commit}\n- 使っていたもの：{}\n- 画面・機能：{screen}\n- 時刻：{at}\n- 出したもの：bot（Deck を使っている途中で見つけた）",
        surface.label(),
    )
}

/// 本文に Deck が足す決まり文句（どの `surface` のものも）。
fn boilerplate() -> String {
    let texts = ["", "", "（分かっていない）", ""];
    Surface::ALL
        .map(|surface| body(texts, surface, "", "（出した時刻）"))
        .join("\n")
}

/// 作る直前と、頼まれたときに、同じ見方で題と本文を見る。片方だけで断ると、許可のあとで初めて失敗する。
fn screened(screen: &Screen, title: &str, body: &str) -> Result<(), ApiError> {
    let mut hits: Vec<String> = [("題", title), ("本文", body)]
        .iter()
        .flat_map(|(name, text)| {
            screen
                .hits(text)
                .into_iter()
                .map(move |hit| format!("{name}に{hit}"))
        })
        .collect();
    if hits.is_empty() {
        // 題の終わりと本文の頭に分けて書いた名前。
        hits = screen.hits(&format!("{title}\n{body}"));
    }
    match hits.is_empty() {
        true => Ok(()),
        false => Err(refused(&hits)),
    }
}

/// 検査に当たったときの断り。
fn refused(hits: &[String]) -> ApiError {
    invalid(format!(
        "だれでも読める場所に出せないものが入っているので、作っていない：{}。名前や道のりを外し、Deck の画面と操作の言葉だけで書き直す（例：「ある企画の看板で」）。書き直せないなら、作らずに利用者へ伝える。",
        hits.join("、")
    ))
}

/// `report_deck_issue` の説明。
pub(crate) fn report_deck_issue_tool() -> Value {
    json!({
        "name": "report_deck_issue",
        "annotations": crate::mcp::scopes::hints(false, true),
        "description": "Deck（この道具と画面を動かしているもの）自身の不具合を、Deck のリポジトリの Issue にする。どの企画の bot からでも使える。使うのは、利用者が Deck の動きをおかしいと言ったときと、Deck の道具や画面が決まりと違う動きをしたのを自分で確かめたときだけで、不具合1つにつき1回。受け持ちの企画の不具合や頼みは create_issue を使う。Issue はだれでも読めるので、企画・人・PC・リポジトリの名前、フォルダの道のり、URL、会話やログの引き写しを書かず、Deck の画面と操作の言葉だけで書く（入っていれば断られる）。版と時刻は Deck が足す。似た Issue があると status が similar で返り、まだ作られていない：同じ不具合なら作らずに番号を利用者に伝え、違うと確かめたときだけ、返事の distinct_from をそのまま渡して出し直す。できた Issue は Idea に入り、採用は利用者が決める。いつも利用者が全文を読んで許可してから作られる（status は awaiting_approval）ので、答えを待たずに元の作業を続ける。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "題（1行）。どこで何が起きるか" },
                "happened": { "type": "string", "description": "起きたこと。エラーの文は要る1行だけ" },
                "expected": { "type": "string", "description": "期待したこと" },
                "surface": { "type": "string", "enum": ["web", "mac", "ios", "cli", "bot", "other"], "description": "使っていたもの。bot は dot の道具や知らせ" },
                "screen": { "type": "string", "description": "画面か機能の名前（例：企画の看板、判断待ち、start_track_session）" },
                "steps": { "type": "string", "description": "再現の手順（番号つき）。分からなければ省く" },
                "occurred_at": { "type": "string", "description": "起きた時刻（RFC 3339）。省くと今" },
                "distinct_from": { "type": "array", "items": { "type": "integer" }, "description": "見せられた似た Issue のうち、別の不具合だと確かめた番号" },
                "distinct_from_waiting": { "type": "boolean", "description": "承認を待っている似た報告とは別の不具合だと確かめたときだけ true" },
            },
            "required": ["title", "happened", "expected", "surface", "screen"],
        },
    })
}

impl Service {
    /// Deck の不具合の道具を使えるようにする。1回だけ呼べる。
    pub fn enable_deck_reports(&self, reports: DeckReports) -> Result<(), String> {
        self.deck_reports
            .set(reports)
            .map_err(|_| "Deck の不具合の出し先はもう設定してある".to_string())
    }

    pub(crate) fn deck_reports_enabled(&self) -> bool {
        self.deck_reports.get().is_some()
    }

    fn deck_reports(&self) -> Result<&DeckReports, ApiError> {
        self.deck_reports.get().ok_or_else(|| {
            not_found(
                "この Deck では、Deck 自身の不具合の出し先が決まっていない（report_deck_issue）",
            )
        })
    }

    /// dot の MCP の `report_deck_issue`。似た Issue には本文の初めを添える（GitHub を読むので、ロックを
    /// 持たずに足す）。
    pub(crate) fn dot_report_deck_issue(
        self: &Arc<Self>,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let mut answer = self.dot_write(coordinator, "report_deck_issue", input)?;
        if answer["status"] == "awaiting_approval"
            && let Some(message) = answer["message"].as_str()
        {
            answer["message"] = format!("{message}{GO_ON}").into();
        }
        if answer["status"] != similar::STATUS {
            return Ok(answer);
        }
        let reports = self.deck_reports()?;
        for found in answer["similar"].as_array_mut().into_iter().flatten() {
            let Some(issue) = found["number"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
                continue;
            };
            let work = WorkRef {
                project: reports.project.clone(),
                repo: reports.repo.clone(),
                issue: IssueNumber(issue),
            };
            // 読めなくても、番号と題は返す。
            if let Ok(detail) = self.work_detail(&work, Detail::Summary) {
                let text: String = detail.body_markdown.chars().take(EXCERPT_CHARS).collect();
                found["excerpt"] = text.into();
            }
        }
        Ok(answer)
    }

    /// `report_deck_issue` の入力を確かめて、行う書き込みにする。
    pub(super) fn resolve_deck_report(
        &self,
        coordinator: &CoordinatorId,
        state: &StoredState,
        input: &Value,
    ) -> Result<Resolved, ApiError> {
        let reports = self.deck_reports()?;
        let args = arguments::<ReportArgs>(input)?.checked()?;
        let screen = Screen::new(reports, state, &boilerplate());
        let hits: Vec<String> = args
            .fields()
            .iter()
            .flat_map(|(name, text)| {
                screen
                    .hits(text)
                    .into_iter()
                    .chain(screen.titles(text))
                    .map(move |hit| format!("{name} に{hit}"))
            })
            .collect();
        if !hits.is_empty() {
            return Err(refused(&hits));
        }
        let now = self.clock.now();
        let at = match &args.occurred_at {
            Some(text) => {
                let at = Timestamp::parse_rfc3339(text)
                    .map_err(|_| invalid("occurred_at は RFC 3339 の時刻にする"))?;
                if at.unix_secs() > now.unix_secs() + CLOCK_SLACK_SECS {
                    return Err(invalid("occurred_at が今より先の時刻になっている"));
                }
                format!("{at}")
            }
            None => format!("{now}（出した時刻）"),
        };
        let text = ideas::check_issue_text(IssueText {
            title: args.title.clone(),
            body: args.body(&reports.commit, &at),
        })?;
        screened(&screen, &text.title, &text.body)?;
        if let Some(waiting) = waiting_report(
            coordinator,
            state,
            reports,
            &text.title,
            args.distinct_from_waiting,
        ) {
            return Ok(Resolved::Unchanged(waiting));
        }
        let found = similar::issues(
            state,
            &reports.project,
            &reports.repo,
            &text.title,
            &args.distinct_from,
        );
        if !found.is_empty() {
            return Ok(Resolved::Unchanged(similar::reply(
                "似た Issue があるので、作っていない。同じ不具合なら作らず、番号と題を利用者に伝える。どれとも違うと確かめたときだけ、この返事の distinct_from をそのまま渡して出し直す。",
                &found,
                &args.distinct_from,
            )));
        }
        let place = format!("{}/{}", reports.repo.owner, reports.repo.name);
        let mut ask = format!(
            "bot が Deck の不具合を、Deck のリポジトリ（{place}）に Issue「{}」として出そうとしています。だれでも読める場所なので、設定が自動でも毎回お聞きします。題と本文に、ほかの企画の中身がないかを見てください",
            text.title
        );
        let doubtful: BTreeSet<String> = args
            .fields()
            .iter()
            .flat_map(|(_, text)| screen.doubtful(text))
            .collect();
        if !doubtful.is_empty() {
            let words: Vec<String> = doubtful.into_iter().collect();
            ask.push_str(&format!(
                "。ほかの企画などの名前と同じ言葉があります（ふつうの言葉として使っているなら、そのままで大丈夫です）：{}",
                words.join("、")
            ));
        }
        Ok(Resolved::Write {
            ask,
            gate: Gate::Always,
            projects: Some(vec![reports.project.clone()]),
            work: None,
            write: Box::new(DotWrite::ReportDeckIssue {
                project: reports.project.clone(),
                repo: reports.repo.clone(),
                title: text.title,
                body: text.body,
            }),
        })
    }

    /// 利用者が直した文に、ほかの企画の作業などの題が新しく入っていないか。直していないところは、頼まれた
    /// ときに見てある。そのあとで同じ題の Track などができても、許可した報告は作る。
    pub(super) fn check_edited_report(
        &self,
        shown: &str,
        title: &str,
        body: &str,
    ) -> Result<(), ApiError> {
        let reports = self.deck_reports()?;
        let state = lock(&self.inner).store.state()?;
        let screen = Screen::new(reports, &state, &boilerplate());
        let before = match serde_json::from_str(shown) {
            Ok(DotWrite::ReportDeckIssue { title, body, .. }) => format!("{title}\n{body}"),
            _ => String::new(),
        };
        let before = screen.titles(&before);
        let added: Vec<String> = screen
            .titles(&format!("{title}\n{body}"))
            .into_iter()
            .filter(|title| !before.contains(title))
            .collect();
        match added.is_empty() {
            true => Ok(()),
            false => Err(refused(&added)),
        }
    }

    /// 許可された報告を Issue にする。利用者が直した文と、承認を待つ間に増えた企画の名前を、ここでもう一度
    /// 見る。
    pub(super) fn make_deck_report(
        &self,
        project: &ProjectId,
        repo: &RepoRef,
        title: &str,
        body: &str,
    ) -> Result<Value, ApiError> {
        let permit = self.bot_generation();
        let reports = self.deck_reports()?;
        if project != &reports.project || !same_repo(repo, &reports.repo) {
            return Err(conflict(
                "頼まれたあとで Deck のリポジトリが変わったので、作らない",
            ));
        }
        let state = lock(&self.inner).store.state()?;
        let screen = Screen::new(reports, &state, &boilerplate());
        screened(&screen, title, body)?;
        let text = IssueText {
            title: title.to_owned(),
            body: body.to_owned(),
        };
        let created = self.dot_create_issue(project, Some(repo), text, None, None)?;
        let issue = created
            .issue
            .clone()
            .ok_or_else(|| internal("Issue を作ったが、Idea に Issue が記録されていない"))?;
        let unlabeled = self.label_deck_report(repo, issue.number, permit);
        let mut value = json!({
            "idea": created.id,
            "issue": issue,
            "repo": format!("{}/{}", repo.owner, repo.name),
        });
        if created.state != IdeaState::Promoted {
            // Issue はできている。ボードの Idea 列に入れられなかったことだけ伝える。
            value["warning"] = created.error.clone().unwrap_or_default().into();
        }
        if let Some(why) = unlabeled {
            let column = value["warning"].as_str().map(|text| format!("{text}\n"));
            value["warning"] = format!("{}{why}", column.unwrap_or_default()).into();
        }
        let item = GitHubItem::new(repo.clone(), issue.number);
        if let Some(track) = self.issue_track(project, &item)? {
            value["track"] = track.0.into();
        }
        Ok(value)
    }

    /// できた Issue にラベルを付ける。付けられなくても、Issue はできているので失敗にせず、理由を返す。
    fn label_deck_report(&self, repo: &RepoRef, issue: IssueNumber, permit: u64) -> Option<String> {
        let to = ToolTarget {
            repo,
            issue,
            permit,
        };
        let add = || self.issues.add_label(repo, issue, LABEL);
        let error = self.bot_tool_set(&to, ToolSet::Label(LABEL), add).err()?;
        let why = format!("ラベル「{LABEL}」を付けられない: {}", error.message);
        eprintln!("deck-service: Deck の不具合の Issue に{why}");
        Some(why)
    }
}

/// 似た報告がもう承認を待っているか、待っている報告が多すぎれば、その答え。ほかの bot のものは中身を
/// 返さない（まだ公開していない）。`distinct` なら、似た報告があっても増やす。
fn waiting_report(
    coordinator: &CoordinatorId,
    state: &StoredState,
    reports: &DeckReports,
    title: &str,
    distinct: bool,
) -> Option<Value> {
    let waiting: Vec<(&AttentionItem, bool, String)> = state
        .open_attention
        .iter()
        .filter(|item| is_dot_write(&item.id))
        .filter_map(|item| {
            let permission = item.permission.as_ref()?;
            let DotWrite::ReportDeckIssue { repo, title, .. } =
                serde_json::from_str(&permission.input_preview).ok()?
            else {
                return None;
            };
            let own = permission.request_id == coordinator.0;
            same_repo(&repo, &reports.repo).then_some((item, own, title))
        })
        .collect();
    let close = waiting
        .iter()
        .filter(|(_, _, other)| !distinct && similar::close(other, title))
        .max_by_key(|(_, own, _)| *own);
    if let Some((item, own, _)) = close {
        return Some(match own {
            true => json!({
                "status": "awaiting_approval",
                "attention": item.id,
                "message": "似た報告をもう頼んであり、利用者の承認を待っている。増やしていない。別の不具合だと確かめたときだけ、distinct_from_waiting を true にして出し直す。",
            }),
            false => json!({
                "status": "unchanged",
                "message": "ほかの bot が出した似た報告が、利用者の承認を待っている。増やしていない。そのことを利用者に伝える。別の不具合だと確かめたときだけ、distinct_from_waiting を true にして出し直す。",
            }),
        });
    }
    (waiting.len() >= WAITING_MAX).then(|| {
        json!({
            "status": "unchanged",
            "message": format!(
                "承認を待っている Deck の不具合の報告が {} 件あるので、増やしていない。先に答えてもらうよう利用者に伝え、元の作業を続ける。",
                waiting.len()
            ),
        })
    })
}
