//! 足すとよいテストの案を、利用者に足すかを聞く（#251 の2段目）。
//!
//! 独立レビュー（[`super::review`]）を通した PR で、変えた本体のファイルに対応するテストが見つからず
//! （[`super::test_map`]）、レビュー担当がテストの案を出したら、判断待ち（決めてほしいこと）を1つ開く。
//! 選択肢は「Track にする」と「足さない」。期限はなく、Deck は答えない（夜のあいだの自動の答え（#412）
//! も、この判断待ちには答えない）。PR は先にキューへ進む（案は merge を止めない）。
//!
//! 「Track にする」と答えたら、定期の処理（[`Service::settle_test_ideas`]）が、案を書いた Issue を
//! PR のリポジトリに立て、それをつないだ Track を Todo に置く。聞くのは PR ごとに1回だけ（判断待ちの ID が
//! PR で決まる）。
//!
//! # 案の行（#773）
//!
//! 案と進み具合は、表 `bot_test_ideas`（[`IdeaRow`]）に残す。bot の停止中はレビューの結果と案の保存だけを行い、
//! 判断待ちは再開後に開くので、案をレビューの文から読み戻さずに済むようにするため。
//!
//! - レビューを通して案があれば、レビューの記録より先に `waiting` で書く。聞くのは、PR をキューに入れるかを
//!   決める直前（[`Service::ask_test_ideas`]）。停止・保護・失敗で聞けなければ、PR はキューの前で待つ。
//! - 判断待ちを開いてから `asked` にする。間で落ちたときは、定期の処理（[`Service::reconcile_test_ideas`]、
//!   停止中も動く）が、判断待ちがあるのを見て直す。Issue に書くのは、利用者が見た判断待ちの文の案だけ。
//! - 終わった行（`done`）はすぐには消さない。消すと、起動時の拾い直しが同じ答えをもう1度採用し得るため。
//!
//! Issue の作成は、答えた判断待ちの ID を要求の番号にして台帳に残すので、結果が分からなくても自動では作り
//! 直さない（その要求だけの目印で探す）。[`RECREATE_AFTER_SECS`] たっても見つからなければ、「もう1度作る／
//! やめる」を聞く。番号の決まりと行の書き込みは [`bot_control::ideas`] にある。

use deck_sources::QueuePr;
use deck_store::{BotTable, DeckStore};

use super::super::attention_stale::unneeded;
use super::super::bot_control::ideas::{IdeaEnd, IdeaRow, IdeaState};
use super::super::bot_control::ledger::{AttemptState, IssuanceRow, IssuanceState};
use super::super::bot_control::{NewIssue, Opening, Tracked};
use super::*;

/// レビューの記録で、テストの案を置く節の見出し（表の後ろに置くので、知らせには出ない）。
pub(crate) const SECTION: &str = "［テストの案］";

/// 判断待ちの ID の頭。
const PREFIX: &str = "test-ideas:";

/// 「もう1度作る／やめる」の判断待ちの ID の頭。後ろに、結果の分からない作成の操作の番号と、所有者が閉じて
/// 作り直していればその回数が付く（[`again_id`]）。
const AGAIN_PREFIX: &str = "test-ideas-again:";

/// 選択肢。0 番を選んだら Track にする。
const OPTIONS: [&str; 2] = ["Track にする", "足さない"];

/// 作った Issue が見つからないときの選択肢。0 番を選んだらもう1度作る。
const AGAIN_OPTIONS: [&str; 2] = ["もう1度作る", "やめる"];

/// 作成を送ってから、見つからない Issue を作り直すかを聞くまでの時間。
const RECREATE_AFTER_SECS: i64 = 3600;

/// 終わった案の行を残す長さ（答えから30日）。[`SEED_MAX_AGE_SECS`] より長くして、拾い直しが同じ答えを
/// もう1度採用しないようにする。
const DONE_KEEP_SECS: i64 = 30 * 24 * 3600;

/// 起動したときに、案の行のない（前の版が開いた）判断待ちのうち、答えのある閉じたものを探す数と、拾う古さの
/// 上限。
const SEED_CLOSED: u32 = 200;
const SEED_MAX_AGE_SECS: i64 = 7 * 24 * 3600;

/// Issue を本文の印で探すときの、判断待ちを開いた時刻からの余裕。
const SEARCH_MARGIN_SECS: i64 = 3600;

/// 起動してから、案の行のない判断待ちを拾ったか。
#[derive(Default)]
pub(crate) struct Pending {
    pub(super) seeded: bool,
}

/// テストの案の判断待ちか。
fn is_test_ideas(id: &AttentionId) -> bool {
    id.0.starts_with(PREFIX)
}

fn attention_id(repo: &RepoRef, number: u32) -> AttentionId {
    let clean = |text: &str| text.to_lowercase().replace([':', '/', '#'], "_");
    AttentionId(format!(
        "{PREFIX}{}:{}:{number}",
        clean(&repo.owner),
        clean(&repo.name)
    ))
}

/// ID から（リポジトリ, PR の番号）。リポジトリの名前は小文字になっている。
fn parse_id(id: &str) -> Option<(RepoRef, u32)> {
    let rest = id.strip_prefix(PREFIX)?;
    let (rest, number) = rest.rsplit_once(':')?;
    let (owner, name) = rest.rsplit_once(':')?;
    Some((
        RepoRef {
            owner: owner.into(),
            name: name.into(),
        },
        number.parse().ok()?,
    ))
}

fn ask(number: u32, title: &str, ideas: &str) -> String {
    let title: String = title
        .chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!(
        "PR #{}「{title}」で、変えた本体のファイルに対応するテストが見つからなかった。\
         レビュー担当が出したテストの案:\n\n{ideas}\n\n\
         「{}」を選ぶと、この案を書いた Issue を立て、それをつないだ Track を Todo に置く。\
         PR はこのままキューへ進む。",
        number, OPTIONS[0]
    )
}

/// 判断待ちの文から、案の行（`- ` で始まる行）。
fn ideas_of(ask: &str) -> String {
    ask.lines()
        .filter(|line| line.starts_with("- "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn marker(repo: &RepoRef, number: u32) -> String {
    format!(
        "<!-- deck-test-ideas:{}/{}#{number} -->",
        repo.owner.to_lowercase(),
        repo.name.to_lowercase()
    )
}

/// 0 番の選択肢（「Track にする」「もう1度作る」）を選んだ答えか。
pub(super) fn chose_first(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Answered
        && matches!(&item.answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

/// 利用者だけが決める、期限のない判断待ち。
pub(super) fn question(
    id: AttentionId,
    ask: String,
    options: [&str; 2],
    work: Option<deck_api::WorkRef>,
    now: Timestamp,
) -> AttentionItem {
    AttentionItem {
        id,
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask,
        options: options.iter().map(|o| (*o).to_owned()).collect(),
        multi_select: false,
        recommended: None,
        work,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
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

/// 判断待ちから作る `asked` の行（前の版が開いたものと、行の案が見せた文と違うもの）。
fn row_of(item: &AttentionItem, now: Timestamp) -> Option<IdeaRow> {
    let (repo, pr) = parse_id(&item.id.0)?;
    Some(IdeaRow {
        id: item.id.0.clone(),
        repo: repo_name(&repo),
        pr,
        head: String::new(),
        print: None,
        title: String::new(),
        ideas: ideas_of(&item.ask),
        shown: IdeaRow::hash(&item.ask),
        state: IdeaState::Asked,
        issue: None,
        requests: vec![],
        end: None,
        answered_at: None,
        created_at: item.created_at,
        updated_at: now,
    })
}

fn repo_name(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name)
}

/// 案の行を今の判断待ちに合わせた結果。
enum Step {
    Keep,
    Put(Box<IdeaRow>),
    Remove,
}

/// 案の行を、その判断待ち（`item`）の様子に合わせる。
fn step(row: &IdeaRow, item: Option<&AttentionItem>, now: Timestamp) -> Step {
    let mut next = match (row.state, item) {
        (IdeaState::Waiting, None) | (IdeaState::Adopting, _) => return Step::Keep,
        (IdeaState::Done, _) => {
            let since = row.answered_at.unwrap_or(row.updated_at);
            return match since.secs_until(now) >= DONE_KEEP_SECS {
                true => Step::Remove,
                false => Step::Keep,
            };
        }
        (IdeaState::Asked, None) => return Step::Remove,
        // 判断待ちを開いた直後に落ちた。
        (IdeaState::Waiting, Some(item)) if row.shown == IdeaRow::hash(&item.ask) => IdeaRow {
            state: IdeaState::Asked,
            ..row.clone()
        },
        // 利用者が見たのは別の案。この行の案は捨て、見せた文から作り直す（答えは見せた文のほうに付く）。
        (IdeaState::Waiting, Some(item)) => match row_of(item, now) {
            Some(row) => row,
            None => return Step::Remove,
        },
        (IdeaState::Asked, Some(_)) => row.clone(),
    };
    if let Some(item) = item.filter(|item| item.status != AttentionStatus::Open) {
        next.answered_at = item.resolved_at.or(Some(now));
        if chose_first(item) {
            next.state = IdeaState::Adopting;
        } else {
            next.finish(IdeaEnd::Declined, now);
        }
    }
    if next == *row {
        return Step::Keep;
    }
    next.updated_at = now;
    Step::Put(Box::new(next))
}

/// 作成を最後に送った時刻。
fn last_sent(row: &IssuanceRow) -> Option<Timestamp> {
    row.attempts
        .iter()
        .rfind(|a| a.state != AttemptState::NotSent)
        .map(|a| a.at)
}

pub(super) fn attention_of(
    store: &dyn DeckStore,
    id: &str,
) -> Result<Option<AttentionItem>, StoreError> {
    match store.attention(&AttentionId(id.to_owned())) {
        Ok(item) => Ok(Some(item)),
        Err(StoreError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

impl Service {
    /// 通した PR の案を `waiting` で書く（`None` なら、前の合格の案を消す）。もう聞いた PR では変えない。
    pub(super) fn keep_test_ideas(
        &self,
        config: &QueueRepo,
        pr: &QueuePr,
        print: Option<u64>,
        ideas: Option<&str>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let id = attention_id(&config.repo, pr.number).0;
        let mut inner = lock(&self.inner);
        let row = IdeaRow::load(inner.store.as_ref(), &id)?;
        let asked = attention_of(inner.store.as_ref(), &id)?.is_some();
        if asked || row.as_ref().is_some_and(|r| r.state != IdeaState::Waiting) {
            if ideas.is_some() {
                eprintln!(
                    "deck-service: {}#{} のテストの案はもう聞いたので、新しい案は使わない",
                    repo_name(&config.repo),
                    pr.number
                );
            }
            return Ok(());
        }
        let Some(ideas) = ideas else {
            let old: Vec<String> = row.map(|r| r.id).into_iter().collect();
            return IdeaRow::save(inner.store.as_mut(), now, &[], &old);
        };
        let row = IdeaRow {
            shown: IdeaRow::hash(&ask(pr.number, &pr.title, ideas)),
            id,
            repo: repo_name(&config.repo),
            pr: pr.number,
            head: pr.head_sha.clone(),
            print,
            title: pr.title.clone(),
            ideas: ideas.to_owned(),
            state: IdeaState::Waiting,
            issue: None,
            requests: vec![],
            end: None,
            answered_at: None,
            created_at: now,
            updated_at: now,
        };
        IdeaRow::save(inner.store.as_mut(), now, &[row], &[])
    }

    /// 変更の指紋が同じ head が合格を引き継いだ。まだ聞いていない案も、その head に引き継ぐ。
    pub(super) fn carry_test_ideas(
        &self,
        config: &QueueRepo,
        pr: &QueuePr,
        print: u64,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let id = attention_id(&config.repo, pr.number).0;
        let mut inner = lock(&self.inner);
        match IdeaRow::load(inner.store.as_ref(), &id)? {
            Some(mut row) if row.state == IdeaState::Waiting && row.print == Some(print) => {
                row.head = pr.head_sha.clone();
                row.updated_at = now;
                IdeaRow::save(inner.store.as_mut(), now, &[row], &[])
            }
            _ => Ok(()),
        }
    }

    /// キューに入れるかを決める前に、今の head のまだ聞いていない案を判断待ちで聞く。同じ PR で前に聞いて
    /// いれば聞かない。停止・保護・保存の失敗で聞けなければ `false`（次の回にやり直す）。
    pub(super) fn ask_test_ideas(&self, config: &QueueRepo, pr: &QueuePr, now: Timestamp) -> bool {
        let id = attention_id(&config.repo, pr.number);
        let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
        let result = (|| -> Result<bool, StoreError> {
            let (row, work) = {
                let inner = lock(&self.inner);
                let Some(row) = IdeaRow::load(inner.store.as_ref(), &id.0)?
                    .filter(|r| r.state == IdeaState::Waiting && r.head == pr.head_sha)
                else {
                    return Ok(true);
                };
                let state = inner.store.state()?;
                let work = super::notices::works_of_pr(&state, &item).next().cloned();
                (row, work)
            };
            let text = ask(row.pr, &row.title, &row.ideas);
            let opening = self.bot_open_attention(
                &config.repo,
                question(id.clone(), text, OPTIONS, work, now),
                |store| Ok(IdeaRow::load(store, &id.0)?.as_ref() == Some(&row)),
            )?;
            if opening == Opening::Held {
                return Ok(false);
            }
            // `asked` にする。書けなくても、判断待ちはあるので、次の回の照合が直す。
            self.bot_boundary("ideas_asked");
            self.reconcile_idea(&id.0, now)?;
            Ok(true)
        })();
        result.unwrap_or_else(|error| {
            eprintln!(
                "deck-service: {item} のテストの案を聞く判断待ちを開けない（次の回にやり直す）: {error}"
            );
            false
        })
    }

    fn reconcile_idea(&self, id: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        let Some(row) = IdeaRow::load(inner.store.as_ref(), id)? else {
            return Ok(());
        };
        let item = attention_of(inner.store.as_ref(), id)?;
        match step(&row, item.as_ref(), now) {
            Step::Keep => Ok(()),
            Step::Put(row) => IdeaRow::save(inner.store.as_mut(), now, &[*row], &[]),
            Step::Remove => IdeaRow::save(inner.store.as_mut(), now, &[], &[row.id]),
        }
    }

    /// 案の行を今の判断待ちに合わせ、もう要らない「もう1度作る／やめる」を閉じる。Deck の中の保存だけなので、
    /// 停止中も行う。起動して最初の回には、案の行のない判断待ちも拾う。
    pub(super) fn reconcile_test_ideas(&self, queue: &MergeQueue) {
        let now = self.clock.now();
        let result = (|| -> Result<(), StoreError> {
            {
                let mut pending = lock(&queue.test_ideas);
                if !pending.seeded {
                    self.seed_test_ideas(now)?;
                    pending.seeded = true;
                }
            }
            let ids: Vec<String> = {
                let inner = lock(&self.inner);
                let rows = IdeaRow::all(inner.store.as_ref())?;
                rows.into_iter().map(|row| row.id).collect()
            };
            for id in ids {
                self.reconcile_idea(&id, now)?;
            }
            self.close_settled_questions(now)
        })();
        if let Err(error) = result {
            eprintln!("deck-service: テストの案の行を判断待ちに合わせられない: {error}");
        }
    }

    /// 起動して最初の回に、案の行のない判断待ち（前の版が開いたもの）のうち、開いている件と、少し前に
    /// 「Track にする」と答えた件を拾う。
    fn seed_test_ideas(&self, now: Timestamp) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        let store = inner.store.as_ref();
        let mut found: Vec<AttentionItem> = store.state()?.open_attention;
        found.extend(
            store
                .closed_attention(SEED_CLOSED)?
                .into_iter()
                .filter(|a| {
                    chose_first(a)
                        && a.resolved_at
                            .is_some_and(|at| at.secs_until(now) <= SEED_MAX_AGE_SECS)
                }),
        );
        let mut rows = Vec::new();
        for item in found.iter().filter(|a| is_test_ideas(&a.id)) {
            if IdeaRow::load(store, &item.id.0)?.is_none() {
                rows.extend(row_of(item, now));
            }
        }
        IdeaRow::save(inner.store.as_mut(), now, &rows, &[])
    }

    /// 元の Issue が見つかった・採用が終わったのに開いたままの「もう1度作る／やめる」を閉じる。
    fn close_settled_questions(&self, now: Timestamp) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .iter()
            .filter(|a| a.id.0.starts_with(AGAIN_PREFIX))
            .map(|a| a.id.clone())
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let rows = IdeaRow::all(inner.store.as_ref())?;
        for id in open {
            let asked = asked_about(&id.0);
            if still_unknown(inner.store.as_ref(), &rows, asked)? {
                continue;
            }
            // 所有者が「届いていない」と確かめて閉じたら、聞かずに作り直す（次の回）。
            let again = answered_by_owner(inner.store.as_ref(), &rows, asked)?;
            let why = match again {
                true => "所有者が、前の作成は届いていないと確かめたので、聞かずに作り直す",
                false => "作った Issue が見つかったか、採用が終わったので、作り直さない",
            };
            self.record(&mut inner, now, unneeded(&id, why, now))?;
        }
        Ok(())
    }

    /// 定期の処理（`Running` のときだけ）。「Track にする」と答えた案の Issue と Track を作る。作れなければ
    /// 次の回にやり直す。
    pub(super) fn settle_test_ideas(&self, queue: &MergeQueue) {
        self.reconcile_test_ideas(queue);
        let rows = match IdeaRow::all(lock(&self.inner).store.as_ref()) {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!("deck-service: テストの案の行を読めない: {error}");
                return;
            }
        };
        for row in rows.iter().filter(|r| r.state == IdeaState::Adopting) {
            if let Err(error) = self.adopt_test_ideas(queue, row) {
                eprintln!(
                    "deck-service: テストの案を Track にできない（次の回にやり直す）: {error}"
                );
            }
        }
    }

    /// 案を書いた Issue を立て（あれば使い）、それをつないだ Track がなければ Todo に作る。停止・保護で送れないか、
    /// 作成の結果がまだ分からなければ、次の回に続きを行う。
    fn adopt_test_ideas(&self, queue: &MergeQueue, row: &IdeaRow) -> Result<(), String> {
        let text = |e: StoreError| e.to_string();
        let (repo, number) =
            parse_id(&row.id).ok_or_else(|| format!("ID {} を読めない", row.id))?;
        let config = queue
            .repos
            .iter()
            .find(|c| same_repo(&c.repo, &repo))
            .ok_or_else(|| format!("{}/{} はマージキューの設定にない", repo.owner, repo.name))?;
        let target = self.issues.target(&config.project, Some(&config.repo))?;
        let issue = match row.issue {
            Some(issue) => issue,
            None => {
                let Some(issue) = self.issue_of_ideas(queue, config, &target.repo, row, number)?
                else {
                    return Ok(());
                };
                // 作成の応答と一緒に案の行にも書いてある。前の版の Issue を見つけたときは、ここで決める。
                self.bot_idea_adopt(&row.id, issue).map_err(text)?;
                let now = IdeaRow::load(lock(&self.inner).store.as_ref(), &row.id).map_err(text)?;
                match now.and_then(|row| row.issue) {
                    Some(issue) => issue,
                    None => return Ok(()),
                }
            }
        };
        self.bot_boundary("ideas_issue_saved");
        let link = GitHubItem::new(target.repo.clone(), IssueNumber(issue));
        let state = lock(&self.inner).store.state().map_err(text)?;
        let tracked = state.tracks.iter().any(|t| {
            t.links
                .iter()
                .any(|l| l.item.github().is_some_and(|g| *g == link))
        });
        drop(state);
        if !tracked {
            self.create_track(CreateTrackRequest {
                project: config.project.clone(),
                title: format!("テストを足す: PR #{number}"),
                column: Column::Todo,
                priority: None,
                tags: vec![],
                links: vec![TrackItem::Issue(link)],
                model: None,
                idempotency_key: IdempotencyKey(format!("{}:track", row.id)),
            })
            .map_err(|e| e.message)?;
        }
        self.bot_boundary("ideas_track_saved");
        self.bot_idea_tracked(&row.id).map_err(text)?;
        Ok(())
    }

    /// 採用した案の Issue の番号。まだ決まらなければ `None`。
    fn issue_of_ideas(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        target: &RepoRef,
        row: &IdeaRow,
        number: u32,
    ) -> Result<Option<u32>, String> {
        let text = |e: StoreError| e.to_string();
        let item = attention_of(lock(&self.inner).store.as_ref(), &row.id)
            .map_err(text)?
            .ok_or_else(|| format!("判断待ち {} がない", row.id))?;
        // 最後に始めた要求の続きを行う。
        let mut request = row.requests.last().unwrap_or(&row.id).clone();
        let sent = self
            .bot_issue_request(target, &request)
            .map_err(|e| e.message)?;
        match &sent {
            Some(sent) if sent.issue.is_some() => return Ok(sent.issue),
            // 送った結果が分からない。台帳の照合が、この要求の目印で探す。
            Some(sent) if !sent.never_sent() => {
                match self.ask_to_create_again(target, row, sent, number)? {
                    Some(again) => request = again,
                    None => return Ok(None),
                }
            }
            // 所有者が「届いていない」と閉じた。その前に「やめる」と答えていたら、作り直さない。
            Some(sent) if self.declined_to_create_again(sent).map_err(text)? => {
                self.bot_idea_abandon(&row.id).map_err(text)?;
                return Ok(None);
            }
            // この要求ではまだ届いていない。前の版が作った Issue が PR ごとの目印で見つかれば、それを使う。
            _ if request == row.id => {
                let since =
                    Timestamp::from_unix_secs(item.created_at.unix_secs() - SEARCH_MARGIN_SECS)
                        .ok_or("Issue を探す起点の時刻が範囲外")?;
                let found = self
                    .issues
                    .find_issue(target, &marker(&config.repo, number), since)
                    .map_err(|e| e.to_string())?;
                if let Some(issue) = found {
                    return Ok(Some(issue.number.0));
                }
            }
            _ => {}
        }
        let title = format!("PR #{number} で足すとよいテスト");
        let body = format!(
            "PR #{number} の独立レビューで、変えた本体のファイルに対応するテストが見つからなかった。\
             レビュー担当が出したテストの案（#251）:\n\n{}\n\n{}\n",
            ideas_of(&item.ask),
            marker(&config.repo, number)
        );
        let new = NewIssue {
            repo: target,
            request: &request,
            idea: Some(&row.id),
            permit: queue.permit.load(Ordering::SeqCst),
            paced: true,
        };
        let created = self.bot_create_issue(&new, |mark| {
            self.issues
                .create_issue(target, &title, &format!("{body}{mark}\n"))
        });
        match created {
            Ok(number) => Ok(Some(number)),
            Err(Tracked::NotSent(why) | Tracked::Unreached(why) | Tracked::Indeterminate(why)) => {
                Err(why)
            }
            Err(_) => Ok(None),
        }
    }

    /// 所有者が閉じた送信について、前に「やめる」と答えているか。停止中の答えは、再開するまで処理していない。
    fn declined_to_create_again(&self, sent: &IssuanceRow) -> Result<bool, StoreError> {
        let inner = lock(&self.inner);
        for closed in 0..sent.closed_by_owner() {
            let id = again_id(&sent.operation_id, closed);
            let asked = attention_of(inner.store.as_ref(), &id.0)?;
            if asked.is_some_and(|a| a.status == AttentionStatus::Answered && !chose_first(&a)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 結果の分からない作成（`sent`）を、もう1度作るかを聞く。「もう1度作る」と答えていれば、新しい要求の
    /// 番号（その判断待ちの ID）を返す。
    fn ask_to_create_again(
        &self,
        target: &RepoRef,
        row: &IdeaRow,
        sent: &IssuanceRow,
        number: u32,
    ) -> Result<Option<String>, String> {
        let text = |e: StoreError| e.to_string();
        let id = again_id(&sent.operation_id, sent.closed_by_owner());
        let now = self.clock.now();
        let answered = attention_of(lock(&self.inner).store.as_ref(), &id.0).map_err(text)?;
        if let Some(item) = answered {
            return match item.status {
                AttentionStatus::Answered if chose_first(&item) => Ok(Some(id.0)),
                AttentionStatus::Answered => {
                    self.bot_idea_abandon(&row.id).map_err(text)?;
                    Ok(None)
                }
                // 答えずに閉じた。勝手には作り直さず、元の Issue が見つかるのを待つ。
                AttentionStatus::Open | AttentionStatus::Dismissed => Ok(None),
            };
        }
        let late = last_sent(sent).is_some_and(|at| at.secs_until(now) >= RECREATE_AFTER_SECS);
        if sent.state != IssuanceState::Unresolved || !late {
            return Ok(None);
        }
        let ask = format!(
            "PR #{number} で足すとよいテストの Issue を {} に作ったが、応答が分からず、1時間たっても\
             見つからない。\n\n「{}」を選ぶと、新しい Issue を作って Track につなぐ。前の Issue が遅れて現れると、\
             同じ内容の Issue が二重になり得る。「{}」を選ぶと、Track を作らずに終える。",
            repo_name(target),
            AGAIN_OPTIONS[0],
            AGAIN_OPTIONS[1]
        );
        let work = attention_of(lock(&self.inner).store.as_ref(), &row.id)
            .map_err(text)?
            .and_then(|item| item.work);
        self.bot_open_attention(
            target,
            question(id, ask, AGAIN_OPTIONS, work, now),
            |store| {
                let asked = (sent.operation_id.as_str(), sent.closed_by_owner());
                still_unknown(store, &IdeaRow::all(store)?, asked)
            },
        )
        .map_err(text)?;
        Ok(None)
    }
}

/// 「もう1度作る／やめる」の判断待ちの ID。所有者が閉じて作り直した分（`closed` 回目のあと）は、別の判断待ちに
/// する。前の回の答えや、聞かずに閉じたことを、次の送信に当てはめない。
fn again_id(operation: &str, closed: usize) -> AttentionId {
    AttentionId(match closed {
        0 => format!("{AGAIN_PREFIX}{operation}"),
        n => format!("{AGAIN_PREFIX}{operation}:{n}"),
    })
}

/// [`again_id`] の逆。
fn asked_about(id: &str) -> (&str, usize) {
    let asked = id.strip_prefix(AGAIN_PREFIX).unwrap_or(id);
    let numbered = asked
        .rsplit_once(':')
        .and_then(|(operation, n)| Some((operation, n.parse().ok()?)));
    numbered.unwrap_or((asked, 0))
}

/// 聞いた送信（操作と、所有者が閉じた回数）の結果がまだ分からず、その採用の番号も決まっていないか。
fn still_unknown(
    store: &dyn DeckStore,
    rows: &[IdeaRow],
    (operation, closed): (&str, usize),
) -> Result<bool, StoreError> {
    Ok(wanted(store, rows, operation)?.is_some_and(|sent| {
        sent.state == IssuanceState::Unresolved && sent.closed_by_owner() == closed
    }))
}

/// 聞いた送信を所有者が「届いていない」と閉じ、採用がまだ続いているか。
fn answered_by_owner(
    store: &dyn DeckStore,
    rows: &[IdeaRow],
    (operation, closed): (&str, usize),
) -> Result<bool, StoreError> {
    Ok(wanted(store, rows, operation)?.is_some_and(|sent| sent.closed_by_owner() > closed))
}

/// 作成の操作 `operation` の行。その採用がまだ続いていて、番号も決まっていないときだけ。
fn wanted(
    store: &dyn DeckStore,
    rows: &[IdeaRow],
    operation: &str,
) -> Result<Option<IssuanceRow>, StoreError> {
    let Some(body) = store.bot_doc(BotTable::Issuance, operation)? else {
        return Ok(None);
    };
    let sent: IssuanceRow = serde_json::from_str(&body)
        .map_err(|e| StoreError::Io(format!("台帳の行を読めない: {e}")))?;
    let adopting = rows.iter().any(|row| {
        row.state == IdeaState::Adopting
            && row.issue.is_none()
            && sent.request.as_deref().is_some_and(|r| row.owns(r))
    });
    Ok(adopting.then_some(sent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_names_the_pr_and_reads_back() {
        let repo = RepoRef {
            owner: "SoraIro".into(),
            name: "Project.Deck".into(),
        };
        let id = attention_id(&repo, 42);
        assert_eq!(id.0, "test-ideas:sorairo:project.deck:42");
        let (back, number) = parse_id(&id.0).unwrap();
        assert!(same_repo(&back, &repo));
        assert_eq!(number, 42);
        assert!(is_test_ideas(&id));
    }

    #[test]
    fn only_the_idea_lines_go_to_the_issue() {
        let text = ask(
            7,
            "- 題も\n- で始まる",
            "- `a.rs`: 空のとき\n- `b.rs`: 長いとき",
        );
        assert_eq!(ideas_of(&text), "- `a.rs`: 空のとき\n- `b.rs`: 長いとき");
    }
}
