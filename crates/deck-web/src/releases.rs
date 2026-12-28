//! 看板の「main に入れる」の帯（#252）の中身：main へ入れる前の材料を作り、判断待ちで決めたあとの様子を見る。
//! 一覧は `GET /v2/release-candidates`、決まりは docs/release-material.md。
//!
//! ここでは決めない。main への PR を作るかは判断待ちの画面で答え、main への merge は GitHub で行う。

use deck_api::{
    AttentionId, AttentionStatus, ProjectId, ReleaseCandidate, ReleaseList, ReleaseRepo,
    ReleaseRun, ReleaseState, StateSnapshot, Timestamp, percent_encode, release_paths,
};

use crate::cards::ago;

/// 集めている間と、PR を作っている間に取り直す間隔（ミリ秒）。
const POLL_MS: i32 = 3000;
/// PR を作るのをサービスが間をあけて試し直している間、一覧の取得に失敗したあと、帯を開いている間の間隔
/// （ミリ秒）。
const SLOW_MS: i32 = 20_000;

/// `GET /v2/release-candidates` のパスと問い合わせ文字列。
pub fn api_path(project: &ProjectId) -> String {
    let project = percent_encode(&project.0);
    format!("{}?project={project}", release_paths::RELEASE_CANDIDATES)
}

/// 材料の全部のパスと問い合わせ文字列。
pub fn material_path(id: &AttentionId) -> String {
    let id = percent_encode(&id.0);
    format!("{}?id={id}", release_paths::RELEASE_MATERIAL)
}

fn collecting(repo: &ReleaseRepo) -> bool {
    repo.run.as_ref().is_some_and(ReleaseRun::running)
}

/// 最後に集めようとして失敗した理由。
fn run_error(repo: &ReleaseRepo) -> Option<&String> {
    repo.run.as_ref().and_then(|run| run.error.as_ref())
}

fn creating(repo: &ReleaseRepo) -> bool {
    let state = repo.latest.as_ref().map(|latest| latest.state);
    state == Some(ReleaseState::Creating)
}

/// 次に取り直すまでの長さ。取り直さなくてよければ `None`。`list` は最後に取れた一覧、`failed` はそのあとの
/// 取得に失敗したか。`open` は帯を開いているか：bot が集め始めたことも、集められなかったことも、サービスから
/// 知らせが届かない。
pub fn wait_ms(list: Option<&ReleaseList>, failed: bool, open: bool) -> Option<i32> {
    let Some(list) = list else {
        return failed.then_some(SLOW_MS);
    };
    let retrying = |r: &ReleaseRepo| r.latest.as_ref().is_some_and(|l| l.error.is_some());
    let waits = list.repos.iter().filter_map(|r| match creating(r) {
        _ if collecting(r) => Some(POLL_MS),
        true if retrying(r) => Some(SLOW_MS),
        true => Some(POLL_MS),
        false => None,
    });
    waits.min().or((failed || open).then_some(SLOW_MS))
}

/// 開いている、main への PR を作るかの判断待ち。答えると変わるので、変わったら一覧を取り直す。
pub fn open_asks(state: &StateSnapshot) -> Vec<String> {
    let open = |status| status == AttentionStatus::Open;
    let asks = state.attention.iter().filter(|a| open(a.status));
    asks.filter(|a| a.id.0.starts_with("release:"))
        .map(|a| a.id.0.clone())
        .collect()
}

/// 帯の見出し。いちばん見てほしいもの1つを言う。
pub fn heading(list: &ReleaseList) -> String {
    let state = |wanted| {
        let mut latest = list.repos.iter().filter_map(|r| r.latest.as_ref());
        latest.find(|l| l.state == wanted)
    };
    let now = if list.repos.iter().any(collecting) {
        "材料を集めています…".to_owned()
    } else if state(ReleaseState::Waiting).is_some() {
        "判断待ちで答えを待っています".to_owned()
    } else if state(ReleaseState::Creating).is_some() {
        "Draft の PR を作っています…".to_owned()
    } else if list.repos.iter().any(|r| run_error(r).is_some()) {
        "材料を作れませんでした".to_owned()
    } else if state(ReleaseState::Failed).is_some() {
        "PR を作れませんでした".to_owned()
    } else if let Some(pr) = state(ReleaseState::Created).and_then(|l| l.pr.as_ref()) {
        format!("Draft の PR #{} を作りました", pr.number)
    } else {
        return "main に入れる前の材料".to_owned();
    };
    format!("main に入れる：{now}")
}

/// 帯の1行（リポジトリ1つ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// `owner/repo`。
    pub name: String,
    /// 今の段階と、うまくいかなかった理由。変わったら読み上げる。
    pub status: Vec<String>,
    /// いちばん新しい材料の様子。順に出す。
    pub facts: Vec<String>,
    /// 答えを待っている判断待ち。
    pub ask: Option<AttentionId>,
    /// 作った PR の番号と、GitHub のページ（リポジトリと番号から作る）。
    pub pr: Option<(u32, String)>,
    /// 材料を見られるもの。
    pub material: Option<AttentionId>,
    /// 作るボタンの名前と、押せるか。押せない間も消さない（焦点が外れないように）。
    pub start: (&'static str, bool),
}

fn checks(latest: &ReleaseCandidate) -> String {
    let all = &latest.counts.checks;
    let bad: Vec<&str> = all
        .iter()
        .filter(|check| check.result != "success")
        .map(|check| check.name.as_str())
        .collect();
    match (all.is_empty(), bad.is_empty()) {
        (true, _) => "必須の検査の結果は読めなかった".to_owned(),
        (false, true) => "必須の検査は成功".to_owned(),
        (false, false) => format!("必須の検査で成功していないもの：{}", bad.join("、")),
    }
}

pub fn row(repo: &ReleaseRepo, now: Timestamp) -> Row {
    let name = format!("{}/{}", repo.repo.owner, repo.repo.name);
    let mut status = Vec::new();
    if collecting(repo) {
        status.push(format!("{} の材料を集めています（数十秒）", repo.head));
    } else if let Some(error) = run_error(repo) {
        status.push(format!("材料を作れませんでした：{error}"));
    }
    let mut facts = Vec::new();
    if let Some(latest) = &repo.latest {
        let c = &latest.counts;
        let sha = latest.head_sha.get(..7).unwrap_or(&latest.head_sha);
        facts.push(format!(
            "{} の {sha} まで：PR {} 件（集めたのは{}）",
            repo.head,
            c.prs,
            ago(latest.made_at, now)
        ));
        facts.push(checks(latest));
        facts.push(format!(
            "main の前に確かめることを書いた PR {} 件、要るか読み取れないもの {} 件",
            c.to_check, c.unsure
        ));
        if c.unread > 0 {
            facts.push(format!(
                "読めなかったもの {} 件（材料は欠けている）",
                c.unread
            ));
        }
        let error = latest.error.as_deref().unwrap_or_default();
        let told = match latest.state {
            ReleaseState::Waiting => {
                "PR を作るかは判断待ちで決めます。作り直すと、今の判断待ちは新しいものに替わります"
                    .to_owned()
            }
            ReleaseState::Creating if error.is_empty() => "Draft の PR を作っています…".to_owned(),
            ReleaseState::Creating => {
                format!("Draft の PR をまだ作れていません。間をあけて試し直しています：{error}")
            }
            ReleaseState::Created => "Draft の PR を作りました".to_owned(),
            ReleaseState::Declined => "PR は作らないと決めた材料です".to_owned(),
            ReleaseState::Failed => format!("PR を作れませんでした：{error}"),
        };
        status.push(told);
    }
    let latest = repo.latest.as_ref();
    let start = match latest {
        _ if collecting(repo) => ("集めています…", false),
        None => ("材料を作る", true),
        Some(_) => ("新しく作り直す", !creating(repo)),
    };
    Row {
        status,
        facts,
        ask: latest
            .filter(|l| l.state == ReleaseState::Waiting)
            .map(|l| l.id.clone()),
        pr: latest.and_then(|l| l.pr.as_ref()).map(|pr| {
            (
                pr.number,
                format!("https://github.com/{name}/pull/{}", pr.number),
            )
        }),
        material: latest.map(|l| l.id.clone()),
        start,
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: &str = "2026-12-24T00:00:00Z";

    fn list(run: serde_json::Value, latest: serde_json::Value) -> ReleaseList {
        let mut repo = serde_json::json!({
            "repo": { "owner": "o", "name": "r" }, "head": "develop",
        });
        for (key, part) in [("run", run), ("latest", latest)] {
            if !part.is_null() {
                repo[key] = part;
            }
        }
        serde_json::from_value(serde_json::json!({ "project": "p", "repos": [repo] })).unwrap()
    }

    fn latest(state: &str) -> serde_json::Value {
        serde_json::json!({
            "id": "release:1", "base": "main", "base_sha": "b", "head_sha": "abcdef0123",
            "made_at": AT, "state": state,
            "counts": {
                "commits": 9, "prs": 8, "to_check": 3, "unsure": 1, "unread": 0,
                "checks": [{ "name": "test", "result": "success" }],
            },
        })
    }

    fn shown(list: &ReleaseList) -> Row {
        let now = Timestamp::parse_rfc3339("2026-12-24T00:05:00Z").unwrap();
        row(&list.repos[0], now)
    }

    #[test]
    fn before_anything_it_only_offers_to_collect() {
        let list = list(serde_json::Value::Null, serde_json::Value::Null);
        assert_eq!(heading(&list), "main に入れる前の材料");
        let row = shown(&list);
        assert_eq!(row.start, ("材料を作る", true));
        assert!(row.status.is_empty() && row.facts.is_empty() && row.material.is_none());
        assert_eq!(wait_ms(Some(&list), false, false), None);
    }

    #[test]
    fn it_waits_while_collecting_and_creating() {
        let running = list(
            serde_json::json!({ "started_at": AT }),
            serde_json::Value::Null,
        );
        // 取り直しに失敗しても、続ける。
        for failed in [false, true] {
            assert_eq!(wait_ms(Some(&running), failed, true), Some(POLL_MS));
        }
        assert_eq!(shown(&running).start, ("集めています…", false));
        assert_eq!(heading(&running), "main に入れる：材料を集めています…");
        let creating = list(serde_json::Value::Null, latest("creating"));
        assert_eq!(wait_ms(Some(&creating), false, true), Some(POLL_MS));
        assert!(!shown(&creating).start.1);
    }

    #[test]
    fn a_retry_is_not_told_as_the_end() {
        let mut retry = latest("creating");
        retry["error"] = "つながらない".into();
        let list = list(serde_json::Value::Null, retry);
        assert_eq!(wait_ms(Some(&list), false, false), Some(SLOW_MS));
        let status = shown(&list).status.join("\n");
        assert!(
            status.contains("試し直しています：つながらない"),
            "{status}"
        );
        assert!(!status.contains("作れませんでした"), "{status}");
    }

    #[test]
    fn the_first_fetch_is_tried_again() {
        assert_eq!(wait_ms(None, false, false), None);
        assert_eq!(wait_ms(None, true, false), Some(SLOW_MS));
    }

    #[test]
    fn an_open_ask_links_to_the_attention_and_the_material() {
        let list = list(
            serde_json::json!({ "started_at": AT, "finished_at": AT }),
            latest("waiting"),
        );
        assert_eq!(wait_ms(Some(&list), false, false), None);
        assert_eq!(wait_ms(Some(&list), true, false), Some(SLOW_MS));
        assert_eq!(wait_ms(Some(&list), false, true), Some(SLOW_MS));
        let row = shown(&list);
        assert_eq!(row.ask, Some(AttentionId("release:1".into())));
        assert_eq!(row.material, row.ask);
        assert_eq!(row.start, ("新しく作り直す", true));
        assert!(row.status[0].contains("判断待ちで決めます"));
        assert_eq!(
            row.facts,
            [
                "develop の abcdef0 まで：PR 8 件（集めたのは5分前）",
                "必須の検査は成功",
                "main の前に確かめることを書いた PR 3 件、要るか読み取れないもの 1 件",
            ]
        );
    }

    #[test]
    fn the_result_is_told() {
        let mut made = latest("created");
        made["pr"] = serde_json::json!({ "number": 9, "url": "https://example.com/elsewhere" });
        let list_made = list(serde_json::Value::Null, made);
        assert_eq!(
            heading(&list_made),
            "main に入れる：Draft の PR #9 を作りました"
        );
        let row = shown(&list_made);
        assert_eq!(row.pr, Some((9, "https://github.com/o/r/pull/9".into())));
        assert_eq!(row.ask, None);

        let mut failed = latest("failed");
        failed["error"] = "main が動いた".into();
        failed["counts"]["unread"] = 2.into();
        failed["counts"]["checks"][0]["result"] = "failure".into();
        let run = serde_json::json!({ "started_at": AT, "finished_at": AT, "error": "だめ" });
        let list_failed = list(run, failed);
        assert_eq!(
            heading(&list_failed),
            "main に入れる：材料を作れませんでした"
        );
        let row = shown(&list_failed);
        let facts = [row.status, row.facts].concat().join("\n");
        for part in [
            "材料を作れませんでした：だめ",
            "成功していないもの：test",
            "読めなかったもの 2 件",
            "PR を作れませんでした：main が動いた",
        ] {
            assert!(facts.contains(part), "{part}: {facts}");
        }
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(
            api_path(&ProjectId("a b".into())),
            "/v2/release-candidates?project=a%20b"
        );
        assert_eq!(
            material_path(&AttentionId("release:1".into())),
            "/v2/release-candidates/material?id=release%3A1"
        );
    }
}
