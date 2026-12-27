//! 看板の「外部 PR」の帯（#319）の行：Deck の自動の流れ（独立レビュー・自動のキュー）に入れない、開いている
//! PR と、利用者がここでできること。一覧は `GET /v2/external-prs`、決まりは docs/security.md「外部 PR の
//! 一覧と取り込み」。
//!
//! 題・作者・ブランチは外の人が書ける文字なので、文字として出すだけにし、ほかの所（Track の題・下書き・
//! bot への発言）へは写さない。

use deck_api::{
    Column, EXTERNAL_PRS_PATH, ExternalPr, ExternalPrList, ExternalPrRepo, GitHubItem, IssueNumber,
    MergeQueueState, PrState, ProjectId, StateSnapshot, Track, TrackItem, percent_encode,
};

/// 一覧を取り直す間隔（分）。サービスは GitHub を1分に1回までしか読まない。
pub const EVERY_MINUTES: i64 = 5;

/// `GET /v2/external-prs` のパスと問い合わせ文字列。
pub fn api_path(project: &ProjectId) -> String {
    format!("{EXTERNAL_PRS_PATH}?project={}", percent_encode(&project.0))
}

/// 帯の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// `owner/repo#番号`。
    pub key: String,
    pub pr: GitHubItem,
    pub title: String,
    /// GitHub の PR のページ。応答の URL は使わず、リポジトリと番号から作る。
    pub url: String,
    pub from_fork: bool,
    /// 題のあとに並べる文：出した人と merge 先、Draft か、自動マージが有効か、自動の流れに入れない理由、
    /// もう取り込んだ形。
    pub facts: Vec<String>,
    /// 「Track にする」で起きること。できなければ `None`。
    pub track: Option<String>,
    /// 「キューに入れる」で起きること。できなければ `None`。
    pub queue: Option<String>,
}

/// 一覧から行を作る。並びはサービスのもの（fork が先）のまま。
pub fn rows(list: &ExternalPrList, state: &StateSnapshot) -> Vec<Row> {
    list.repos
        .iter()
        .flat_map(|repo| repo.prs.iter().map(|pr| row(repo, pr, state)))
        .collect()
}

fn row(found: &ExternalPrRepo, pr: &ExternalPr, state: &StateSnapshot) -> Row {
    let (owner, name, number) = (&found.repo.owner, &found.repo.name, pr.number.0);
    let item = GitHubItem::new(found.repo.clone(), pr.number);
    let queued = state
        .merge_queue
        .iter()
        .any(|e| e.state == MergeQueueState::Waiting && same(&e.pr, &item));
    let tracks = tracks_of(state, &item);
    let linked = tracks.first().map(|track| &track.title);
    let is = |column| tracks.iter().any(|track| track.column == column);
    let mut facts = vec![match pr.author.as_str() {
        "" => format!("出した人は分からない・{} 向け", pr.base),
        author => format!("出した人 @{author}・{} 向け", pr.base),
    }];
    if pr.state == PrState::Draft {
        facts.push("Draft".to_owned());
    }
    if pr.auto_merge {
        facts.push("GitHub の自動マージが有効（検査が通ると merge される）".to_owned());
    }
    // 採用していない Track の作業の PR は、上げれば読み始める。Done の Track もつながっていれば、上げても読まない。
    let next = match !pr.from_fork && is(Column::Idea) && !is(Column::Done) {
        true => "。Todo に上げると、Deck の作業の PR なら読み始めます",
        false => "",
    };
    facts.push(format!("入れない理由：{}{next}", pr.reason));
    if queued {
        facts.push("マージキューで待っている".to_owned());
    } else if let Some(title) = linked {
        facts.push(format!("Track「{title}」につながっている"));
    }
    // 「はい」で起きること。題は入れない。
    let track = linked.is_none().then(|| {
        let then = match pr.from_fork {
            true => "Deck が bot に渡すのは番号だけです。つないでもキューには入りません。merge は、中身を確かめて GitHub で行います。",
            false => "つないだだけではキューに入りません。採用すると自動の流れに入るのは、Deck の作業セッションの PR だけです。",
        };
        format!("Idea に Track「{}」を作り、#{number} をつなぎます（GitHub Projects への書き込みが有効なら、そこにも載ります）。{then}", track_title(&item))
    });
    // サービスが断るもの（fork・Draft・merge 先違い・もうあるもの）には出さない。
    let accepts =
        !pr.from_fork && pr.state == PrState::Open && pr.base == found.queue_base && !queued;
    let queue = accepts.then(|| {
        format!(
            "#{number} を、独立レビューなしでキューに入れます。検査が通ると {} に merge されます。題は bot にも見えます。`hold` や WIP の PR と、Deck の名義でない人の PR は、待ったままになることがあります。",
            pr.base
        )
    });
    Row {
        key: format!("{owner}/{name}#{number}"),
        url: format!("https://github.com/{owner}/{name}/pull/{number}"),
        pr: item,
        title: pr.title.clone(),
        from_fork: pr.from_fork,
        facts,
        track,
        queue,
    }
}

fn same(a: &GitHubItem, b: &GitHubItem) -> bool {
    a.number() == b.number()
        && a.repo().owner.eq_ignore_ascii_case(&b.repo().owner)
        && a.repo().name.eq_ignore_ascii_case(&b.repo().name)
}

/// PR がつながる Track（PR をつないだものか、PR の作業の Issue をつないだもの）。サービスの判定
/// （`merge_queue/gate.rs`）と同じ見つけ方。つながる Track があるのに別の Track を作ると、その列が採用で
/// ないあいだ Deck の作業の PR まで判定を通らなくなるので、あるときは作らせない。
fn tracks_of<'a>(state: &'a StateSnapshot, pr: &GitHubItem) -> Vec<&'a Track> {
    let issues: Vec<GitHubItem> = state
        .works
        .iter()
        .filter(|w| {
            w.pr.as_ref().is_some_and(|found| {
                let found = GitHubItem::new(w.work.repo.clone(), IssueNumber(found.number));
                same(&found, pr)
            })
        })
        .map(|w| GitHubItem::new(w.work.repo.clone(), w.work.issue))
        .collect();
    state
        .tracks
        .iter()
        .map(|card| &card.track)
        .filter(|track| {
            track.links.iter().any(|link| match &link.item {
                TrackItem::Pr(item) => same(item, pr),
                TrackItem::Issue(item) => issues.iter().any(|issue| same(issue, item)),
                TrackItem::Doc(_) => false,
            })
        })
        .collect()
}

/// 帯の見出し。
pub fn heading(rows: &[Row]) -> String {
    match (rows.len(), rows.iter().filter(|r| r.from_fork).count()) {
        (0, _) => "外部 PR を確かめられません".to_owned(),
        (n, 0) => format!("外部 PR {n} 件"),
        (n, forks) => format!("外部 PR {n} 件（うち fork {forks} 件）"),
    }
}

/// 一覧が全部ではないときの断り：読めなかったリポジトリと、数が上限に届いたリポジトリ。
pub fn warnings(list: &ExternalPrList) -> Vec<String> {
    list.repos
        .iter()
        .flat_map(|r| {
            let name = format!("{}/{}", r.repo.owner, r.repo.name);
            let failed = r.error.as_ref().map(|e| {
                let shown = match r.fetched_at {
                    Some(_) => "前に読めた分だけを出しています",
                    None => "まだ一度も読めていません",
                };
                format!("{name} の今の PR を読めません。{shown}：{e}")
            });
            let more = r.more.then(|| {
                format!(
                    "{name} は開いている PR が多く、ここに出ていない外部 PR があるかもしれません"
                )
            });
            failed.into_iter().chain(more)
        })
        .collect()
}

/// 取り込みで作る Track の題。PR の題は外の人が書いた文で、Track の題は bot が読むので写さない。
pub fn track_title(pr: &GitHubItem) -> String {
    format!("外部 PR #{}", pr.number().0)
}

#[cfg(test)]
mod tests {
    use deck_api::TrackCard;

    use super::*;

    fn external(number: u32, edit: impl FnOnce(&mut ExternalPr)) -> ExternalPr {
        let mut pr = ExternalPr {
            number: IssueNumber(number),
            title: format!("題 {number}"),
            author: "someone".into(),
            url: "https://example.com/elsewhere".into(),
            state: PrState::Open,
            base: "develop".into(),
            head_branch: "x".into(),
            head_sha: "h".into(),
            from_fork: false,
            auto_merge: false,
            reason: "Track につながっていない PR".into(),
        };
        edit(&mut pr);
        pr
    }

    fn list(prs: Vec<ExternalPr>) -> ExternalPrList {
        serde_json::from_value(serde_json::json!({
            "repos": [{
                "project": "p",
                "repo": { "owner": "o", "name": "r" },
                "queue_base": "develop",
                "prs": prs,
                "more": false,
            }],
        }))
        .unwrap()
    }

    fn state(value: serde_json::Value) -> StateSnapshot {
        let mut whole = serde_json::json!({
            "rev": 1, "generated_at": "2026-12-22T00:00:00Z", "projects": [], "works": [],
            "sessions": [], "bindings": [], "attention": [], "sources": [], "agent_settings": [],
        });
        for (key, part) in value.as_object().unwrap() {
            whole[key] = part.clone();
        }
        serde_json::from_value(whole).unwrap()
    }

    fn track(title: &str, kind: &str, number: u32) -> serde_json::Value {
        let at = "2026-12-22T00:00:00Z";
        let track = serde_json::from_value(serde_json::json!({
            "id": "t", "project": "p", "title": title, "column": "idea",
            "links": [{
                "item": { "kind": kind, "data": {
                    "repo": { "owner": "O", "name": "R" }, "number": number,
                } },
                "origin": "manual",
            }],
            "created_at": at, "updated_at": at,
        }));
        serde_json::to_value(TrackCard::unobserved(track.unwrap())).unwrap()
    }

    #[test]
    fn each_pr_offers_only_what_the_service_accepts() {
        let fork = external(7, |pr| {
            pr.from_fork = true;
            pr.auto_merge = true;
        });
        let ready = external(8, |_| ());
        let draft = external(9, |pr| pr.state = PrState::Draft);
        let release = external(10, |pr| {
            pr.base = "main".into();
            pr.author = String::new();
        });
        let rows = rows(
            &list(vec![fork, ready, draft, release]),
            &state(serde_json::json!({})),
        );
        let can: Vec<_> = rows
            .iter()
            .map(|r| (r.track.is_some(), r.queue.is_some()))
            .collect();
        assert_eq!(
            can,
            [(true, false), (true, true), (true, false), (true, false)],
            "fork・Draft・merge 先違いは、キューに入れる操作を出さない"
        );
        assert_eq!(rows[0].url, "https://github.com/o/r/pull/7");
        assert!(rows[0].facts[1].contains("自動マージが有効"));
        assert_eq!(
            rows[2].facts,
            [
                "出した人 @someone・develop 向け",
                "Draft",
                "入れない理由：Track につながっていない PR",
            ]
        );
        assert_eq!(rows[3].facts[0], "出した人は分からない・main 向け");
        assert_eq!(heading(&rows), "外部 PR 4 件（うち fork 1 件）");
        assert_eq!(heading(&rows[1..]), "外部 PR 3 件");
        // 確かめる文は、起きることを言い、起きないことは言わない。
        let queue = rows[1].queue.as_ref().unwrap();
        for part in [
            "#8",
            "独立レビューなし",
            "develop に merge",
            "題は bot にも",
        ] {
            assert!(queue.contains(part), "{part}: {queue}");
        }
        assert!(!queue.contains("本番"), "本番に入るのは main に進めたあと");
        let (fork, own) = (rows[0].track.as_ref(), rows[1].track.as_ref());
        assert!(fork.unwrap().contains("GitHub で行います"));
        assert!(own.unwrap().contains("採用すると"));
        // 外の人が書いた題は、確かめる文にも Track の題にも入れない。
        for text in [fork, own, Some(queue)] {
            assert!(!text.unwrap().contains("題 "), "{text:?}");
        }
        assert_eq!(track_title(&rows[0].pr), "外部 PR #7");
    }

    #[test]
    fn a_pr_already_taken_in_says_where_and_offers_no_second_track() {
        let prs = list(vec![external(8, |_| ())]);
        let linked = serde_json::json!({ "tracks": [track("つないだ", "pr", 8)] });
        let by_pr = &rows(&prs, &state(linked))[0];
        assert_eq!(
            by_pr.facts.last().unwrap(),
            "Track「つないだ」につながっている"
        );
        assert!(by_pr.track.is_none() && by_pr.queue.is_some());
        // Idea の Track なら、次の一手を添える。採用済みと Done では添えない。
        for (column, hint) in [("idea", true), ("todo", false), ("done", false)] {
            let mut card = track("t", "pr", 8);
            card["track"]["column"] = column.into();
            let linked = serde_json::json!({ "tracks": [card] });
            let row = &rows(&prs, &state(linked))[0];
            assert_eq!(row.facts[1].contains("Todo に上げると"), hint, "{column}");
        }

        // PR の作業の Issue をつないだ Track も、つながる Track。
        let work = serde_json::json!({
            "works": [{
                "work": { "project": "p", "repo": { "owner": "o", "name": "r" }, "issue": 3 },
                "title": "作業", "column": "idea",
                "pr": { "number": 8, "url": "u", "state": "open" },
            }],
            "tracks": [track("Issue の", "issue", 3)],
        });
        assert_eq!(rows(&prs, &state(work))[0].track, None);

        let at = "2026-12-22T00:00:00Z";
        let entry = |state: &str| {
            serde_json::json!({ "merge_queue": [{
                "id": "m", "project": "p",
                "pr": { "repo": { "owner": "o", "name": "r" }, "number": 8 },
                "title": "題", "url": "u", "base": "develop", "head_sha": "h", "state": state,
                "position": 0, "enqueued_at": at, "updated_at": at,
            }]})
        };
        let waiting = &rows(&prs, &state(entry("waiting")))[0];
        assert_eq!(waiting.queue, None);
        assert_eq!(waiting.facts.last().unwrap(), "マージキューで待っている");
        let removed = &rows(&prs, &state(entry("removed")))[0];
        assert!(removed.queue.is_some(), "外した件はもう一度入れられる");
    }

    #[test]
    fn an_unread_repo_is_not_shown_as_empty() {
        let mut found = list(vec![]);
        assert!(warnings(&found).is_empty());
        found.repos[0].error = Some("落ちている".into());
        found.repos[0].more = true;
        let texts = warnings(&found);
        assert_eq!(texts.len(), 2);
        assert!(texts[0].contains("o/r") && texts[0].contains("落ちている"));
        assert!(texts[0].contains("一度も読めていません"));
        found.repos[0].fetched_at = Some(serde_json::from_str("\"2026-12-22T00:00:00Z\"").unwrap());
        assert!(warnings(&found)[0].contains("前に読めた分"));
        assert_eq!(heading(&[]), "外部 PR を確かめられません");
        assert_eq!(
            api_path(&ProjectId("a b".into())),
            "/v2/external-prs?project=a%20b"
        );
    }
}
