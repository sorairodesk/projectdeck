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
pub const POLL_MS: i32 = 3000;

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

fn creating(repo: &ReleaseRepo) -> bool {
    let state = repo.latest.as_ref().map(|latest| latest.state);
    state == Some(ReleaseState::Creating)
}

/// 少し待って取り直すか。
pub fn moving(list: &ReleaseList) -> bool {
    list.repos.iter().any(|r| collecting(r) || creating(r))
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
    /// 前の材料の様子。順に出す。
    pub facts: Vec<String>,
    /// 答えを待っている判断待ち。
    pub ask: Option<AttentionId>,
    /// 作った PR の番号と、GitHub のページ（リポジトリと番号から作る）。
    pub pr: Option<(u32, String)>,
    /// 材料を見られるもの。
    pub material: Option<AttentionId>,
    /// 作るボタンの名前。押せないときは `None`。
    pub start: Option<&'static str>,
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
    let busy = collecting(repo);
    let mut facts = Vec::new();
    if busy {
        facts.push(format!("{} の材料を集めています（数十秒）", repo.head));
    } else if let Some(error) = repo.run.as_ref().and_then(|run| run.error.as_ref()) {
        facts.push(format!("材料を作れませんでした：{error}"));
    }
    if let Some(latest) = &repo.latest {
        let c = &latest.counts;
        let sha = latest.head_sha.get(..7).unwrap_or(&latest.head_sha);
        facts.push(format!(
            "{} の {sha} まで：PR {} 件（{}に集めた）",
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
        match latest.state {
            ReleaseState::Waiting | ReleaseState::Created => {}
            ReleaseState::Creating => facts.push("Draft の PR を作っています…".to_owned()),
            ReleaseState::Declined => facts.push("PR は作らないと決めた材料です".to_owned()),
            ReleaseState::Failed => {}
        }
        if let Some(error) = &latest.error {
            facts.push(format!("PR を作れませんでした：{error}"));
        }
    }
    let latest = repo.latest.as_ref();
    let start = match latest {
        None => "材料を作る",
        Some(_) => "新しく作り直す",
    };
    Row {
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
        start: (!busy && !creating(repo)).then_some(start),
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
        assert_eq!(row.start, Some("材料を作る"));
        assert!(row.facts.is_empty() && row.material.is_none());
        assert!(!moving(&list));
    }

    #[test]
    fn it_waits_while_collecting_and_creating() {
        let running = list(
            serde_json::json!({ "started_at": AT }),
            serde_json::Value::Null,
        );
        assert!(moving(&running));
        assert_eq!(shown(&running).start, None);
        assert_eq!(heading(&running), "main に入れる：材料を集めています…");
        let creating = list(serde_json::Value::Null, latest("creating"));
        assert!(moving(&creating));
        assert_eq!(shown(&creating).start, None);
    }

    #[test]
    fn an_open_ask_links_to_the_attention_and_the_material() {
        let list = list(
            serde_json::json!({ "started_at": AT, "finished_at": AT }),
            latest("waiting"),
        );
        assert!(!moving(&list));
        let row = shown(&list);
        assert_eq!(row.ask, Some(AttentionId("release:1".into())));
        assert_eq!(row.material, row.ask);
        assert_eq!(row.start, Some("新しく作り直す"));
        assert_eq!(
            row.facts,
            [
                "develop の abcdef0 まで：PR 8 件（5分前に集めた）",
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
        let facts = shown(&list(run, failed)).facts.join("\n");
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
