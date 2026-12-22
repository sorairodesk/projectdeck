//! 足すとよいテストの案を、利用者に足すかを聞く（#251 の2段目）。
//!
//! 独立レビュー（[`super::review`]）を通した PR で、変えた本体のファイルに対応するテストが見つからず
//! （[`super::test_map`]）、レビュー担当がテストの案を出したら、判断待ち（決めてほしいこと）を1つ開く。
//! 選択肢は「Track にする」と「足さない」。期限はなく、Deck は答えない（夜のあいだの自動の答え（#412）
//! も、この判断待ちには答えない）。PR は先にキューへ進む（案は merge を止めない）。
//!
//! 「Track にする」と答えたら、定期の処理（[`Service::settle_test_ideas`]）が、案を書いた Issue を
//! PR のリポジトリに立て、それをつないだ Track を Todo に置く。Issue の作成は、判断待ちの ID を要求の番号に
//! して台帳（#773）に残すので、結果が分からなくても作り直さない（その要求だけの目印で探す）。Track はその Issue
//! をつないだ Track があるかで確かめる。聞くのは PR ごとに1回だけ（判断待ちの ID が PR で決まる）。

use std::collections::BTreeSet;

use deck_sources::QueuePr;

use super::super::bot_control::ledger::RequestEnd;
use super::super::bot_control::{NewIssue, Tracked};
use super::*;

/// レビューの記録で、テストの案を置く節の見出し（表の後ろに置くので、知らせには出ない）。
pub(crate) const SECTION: &str = "［テストの案］";

/// 判断待ちの ID の頭。
const PREFIX: &str = "test-ideas:";

/// 選択肢。0 番を選んだら Track にする。
const OPTIONS: [&str; 2] = ["Track にする", "足さない"];

/// 起動したときに、答えのある閉じた判断待ちを探す数と、拾う古さの上限。
const SEED_CLOSED: u32 = 200;
const SEED_MAX_AGE_SECS: i64 = 7 * 24 * 3600;

/// Issue を本文の印で探すときの、判断待ちを開いた時刻からの余裕。
const SEARCH_MARGIN_SECS: i64 = 3600;

/// 答えを待っている（または答えたが、まだ Track にしていない）判断待ち。サービスを入れ替えたら、
/// 最初の回に開いている件と、少し前に答えた件から作り直す。
#[derive(Default)]
pub(crate) struct Pending {
    pub(super) seeded: bool,
    ids: BTreeSet<String>,
}

/// テストの案の判断待ちか。
pub(crate) fn is_test_ideas(id: &AttentionId) -> bool {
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

/// 「Track にする」を選んだ答えか。
fn adopted(item: &AttentionItem) -> bool {
    item.status == AttentionStatus::Answered
        && matches!(&item.answer, Some(AttentionAnswer::Choice(choice)) if choice.indexes == [0])
}

impl MergeQueue {
    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.test_ideas.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Service {
    /// レビューを通した PR のテストの案を、判断待ちで聞く。同じ PR で前に聞いていれば聞かない。開けな
    /// くてもキューは止めない（ログに残すだけ）。
    pub(super) fn ask_test_ideas(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        ideas: &str,
        now: Timestamp,
    ) {
        let id = attention_id(&config.repo, pr.number);
        let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
        let result = (|| -> Result<bool, StoreError> {
            let mut inner = lock(&self.inner);
            // bot 一時停止（#773）：停止が先なら、起票は0件。起票がフェンスを先に越えてコミット済みなら、既存の
            // カードとして残る。停止のフェンスは `inner` のロックの内側で閉じるので、この確認とコミットの間に
            // 割り込まれない。
            if !self.bot_repo_writable_unlocked(&config.repo) {
                return Ok(false);
            }
            if inner.store.attention(&id).is_ok() {
                return Ok(false);
            }
            let state = inner.store.state()?;
            let work = super::notices::works_of_pr(&state, &item).next().cloned();
            let attention = AttentionItem {
                id: id.clone(),
                kind: AttentionKind::Decision,
                status: AttentionStatus::Open,
                ask: ask(pr.number, &pr.title, ideas),
                options: OPTIONS.iter().map(|o| (*o).to_owned()).collect(),
                multi_select: false,
                // 足すかは利用者だけが決めるので、勧めず、期限もなしで待つ。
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
                by_policy: None,
                reversal: None,
                display: None,
            };
            self.record(&mut inner, now, DeckEvent::AttentionOpened(attention))?;
            Ok(true)
        })();
        match result {
            Ok(true) => {
                queue.pending().ids.insert(id.0);
            }
            Ok(false) => {}
            Err(error) => {
                eprintln!("deck-service: {item} のテストの案を聞く判断待ちを開けない: {error}")
            }
        }
    }

    /// 定期の処理。テストの案の判断待ちの答えを見て、「Track にする」なら Issue と Track を作る。
    /// 作れなければ次の回にやり直す。
    pub(super) fn settle_test_ideas(&self, queue: &MergeQueue) {
        self.seed_test_ideas(queue);
        let ids: Vec<String> = queue.pending().ids.iter().cloned().collect();
        for id in ids {
            let item = match lock(&self.inner).store.attention(&AttentionId(id.clone())) {
                Ok(item) => item,
                Err(_) => {
                    queue.pending().ids.remove(&id);
                    continue;
                }
            };
            if item.status == AttentionStatus::Open {
                continue;
            }
            if adopted(&item) {
                match self.adopt_test_ideas(queue, &item) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        eprintln!(
                            "deck-service: テストの案を Track にできない（次の回にやり直す）: {error}"
                        );
                        continue;
                    }
                }
            }
            queue.pending().ids.remove(&id);
        }
    }

    /// 起動して最初の回に、開いている件と、少し前に「Track にする」と答えた件を拾う。
    fn seed_test_ideas(&self, queue: &MergeQueue) {
        if queue.pending().seeded {
            return;
        }
        let now = self.clock.now();
        let found = (|| -> Result<Vec<String>, StoreError> {
            let inner = lock(&self.inner);
            let mut ids: Vec<String> = inner
                .store
                .state()?
                .open_attention
                .iter()
                .filter(|a| is_test_ideas(&a.id))
                .map(|a| a.id.0.clone())
                .collect();
            ids.extend(
                inner
                    .store
                    .closed_attention(SEED_CLOSED)?
                    .iter()
                    .filter(|a| is_test_ideas(&a.id) && adopted(a))
                    .filter(|a| {
                        a.resolved_at
                            .is_some_and(|at| at.secs_until(now) <= SEED_MAX_AGE_SECS)
                    })
                    .map(|a| a.id.0.clone()),
            );
            Ok(ids)
        })();
        match found {
            Ok(ids) => {
                let mut pending = queue.pending();
                pending.ids.extend(ids);
                pending.seeded = true;
            }
            Err(error) => eprintln!("deck-service: テストの案の判断待ちを読めない: {error}"),
        }
    }

    /// 案を書いた Issue を立て（あれば使い）、それをつないだ Track がなければ Todo に作る。停止・保護で送れないか、
    /// 作成の結果がまだ分からなければ `false`（次の回に続きを行う）。
    fn adopt_test_ideas(&self, queue: &MergeQueue, item: &AttentionItem) -> Result<bool, String> {
        let (repo, number) =
            parse_id(&item.id.0).ok_or_else(|| format!("ID {} を読めない", item.id.0))?;
        let config = queue
            .repos
            .iter()
            .find(|c| same_repo(&c.repo, &repo))
            .ok_or_else(|| format!("{}/{} はマージキューの設定にない", repo.owner, repo.name))?;
        let target = self.issues.target(&config.project, Some(&config.repo))?;
        let request = item.id.0.as_str();
        let row = self
            .bot_issue_request(&target.repo, request)
            .map_err(|e| e.message)?;
        let known = match &row {
            Some(row) if row.issue.is_some() => row.issue,
            // 送った結果が分からない。台帳の照合が、この要求の目印で探す。
            Some(row) if !row.never_sent() => return Ok(false),
            // この要求ではまだ届いていない。前の版が作った Issue が PR ごとの目印で見つかれば、それを使う。
            _ => {
                let since =
                    Timestamp::from_unix_secs(item.created_at.unix_secs() - SEARCH_MARGIN_SECS)
                        .ok_or("Issue を探す起点の時刻が範囲外")?;
                self.issues
                    .find_issue(&target.repo, &marker(&repo, number), since)
                    .map_err(|e| e.to_string())?
                    .map(|issue| issue.number.0)
            }
        };
        let issue = match known {
            Some(issue) => issue,
            None => {
                let title = format!("PR #{number} で足すとよいテスト");
                let body = format!(
                    "PR #{number} の独立レビューで、変えた本体のファイルに対応するテストが見つからなかった。\
                     レビュー担当が出したテストの案（#251）:\n\n{}\n\n{}\n",
                    ideas_of(&item.ask),
                    marker(&repo, number)
                );
                let new = NewIssue {
                    repo: &target.repo,
                    request,
                    permit: queue.permit.load(Ordering::SeqCst),
                };
                let created = self.bot_create_issue(&new, |mark| {
                    self.issues
                        .create_issue(&target.repo, &title, &format!("{body}{mark}\n"))
                });
                match created {
                    Ok(number) => number,
                    Err(Tracked::NotSent(why) | Tracked::Indeterminate(why)) => return Err(why),
                    Err(_) => return Ok(false),
                }
            }
        };
        let link = GitHubItem::new(target.repo.clone(), IssueNumber(issue));
        let state = lock(&self.inner).store.state().map_err(|e| e.to_string())?;
        let tracked = state.tracks.iter().any(|t| {
            t.links
                .iter()
                .any(|l| l.item.github().is_some_and(|g| *g == link))
        });
        drop(state);
        // 前の版の Issue を使ったなら、送られていない要求はもう要らない。
        let end = || {
            for end in [RequestEnd::Tracked, RequestEnd::Unneeded] {
                self.bot_issue_request_end(&target.repo, request, end)
                    .map_err(|e| e.message)?;
            }
            Ok(true)
        };
        if tracked {
            return end();
        }
        self.create_track(CreateTrackRequest {
            project: config.project.clone(),
            title: format!("テストを足す: PR #{number}"),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links: vec![TrackItem::Issue(link)],
            model: None,
            idempotency_key: IdempotencyKey(format!("{}:track", item.id.0)),
        })
        .map_err(|e| e.message)?;
        end()
    }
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
