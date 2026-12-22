//! bot の会話に届く「知らせ」の発言を読み解く。ブラウザなしで試験できる純粋な関数だけを置く。
//!
//! deck-service は、自動の知らせ・作業の知らせ・答えの知らせ・ほかのエージェントの窓口からの発言を、
//! 本文の先頭に付けた文字列で区別して dot に送る。画面ではそれを普通の発言と見分けがつくカードにする。
//! 本来は種類を deck-service が持つほうがよい（表示の判断はサービス側に置く方針）が、保存済みの発言にも
//! 効くように、ここでは本文から読む。サービスが種類を持つようになったら、この関数を置き換える。

/// 知らせの出どころ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeSource {
    /// 「Deck からの自動の知らせ」（マージキューの結果、承認を頼んだ操作の結果、Deck が閉じた承認待ち）。
    Auto,
    /// 「Deck からの作業の知らせ」（作業セッションのターンの終わり、失敗、判断待ち）。
    Worker,
    /// 「Deck からの答えの知らせ」（判断待ちへの利用者の答え）。
    Answer,
    /// 「ほかのエージェントの窓口から」。
    External,
}

impl NoticeSource {
    /// カードの見出しの前に出す、出どころの名前。
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Deck からの自動の知らせ",
            Self::Worker => "Deck からの作業の知らせ",
            Self::Answer => "Deck からの答えの知らせ",
            Self::External => "ほかのエージェントの窓口から",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Auto => "［Deck からの自動の知らせ］",
            Self::Worker => "［Deck からの作業の知らせ］",
            Self::Answer => "［Deck からの答えの知らせ］",
            Self::External => "【ほかのエージェントの窓口から】",
        }
    }

    const ALL: [Self; 4] = [Self::Auto, Self::Worker, Self::Answer, Self::External];
}

/// カードの色と記号。成功（緑、✓）・失敗（赤、✕）・判断待ち（黄〜橙、?）・Info（青、i）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeTone {
    Success,
    Failure,
    Waiting,
    Info,
}

impl NoticeTone {
    /// CSS のクラスの末尾。
    pub fn class(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Waiting => "waiting",
            Self::Info => "info",
        }
    }

    /// 色が見えなくても分かるように、バッジの前に付ける記号。
    pub fn mark(self) -> &'static str {
        match self {
            Self::Success => "✓",
            Self::Failure => "✕",
            Self::Waiting => "?",
            Self::Info => "i",
        }
    }
}

/// 知らせの中の PR・Issue・セッションへのリンク。`href` が `#` で始まれば Deck の中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeLink {
    pub label: String,
    pub href: String,
}

/// 読み解いた知らせ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNotice {
    pub source: NoticeSource,
    pub tone: NoticeTone,
    /// 状態のバッジの文字（「merge 済み・本番待ち」「停止」「承認待ち」など）。
    pub status: String,
    /// カードの見出し。
    pub headline: String,
    pub links: Vec<NoticeLink>,
    /// 見出しに入らない本文。長いときは画面でたたむ。空でもよい。
    pub detail: String,
}

/// 長い本文をたたむ基準。Orca の長い発言の基準（600 字超か 9 行以上）を初期値として借りた。
const FOLD_CHARS: usize = 600;
const FOLD_LINES: usize = 9;

/// 本文をたたむか。
pub fn should_fold(detail: &str) -> bool {
    detail.chars().count() > FOLD_CHARS || detail.lines().count() >= FOLD_LINES
}

/// まとめて届いた知らせの区切り（deck-service の `bundle_results`）。
const BUNDLE_SEPARATOR: &str = "\n\n――――――――\n\n";

/// 発言の本文が知らせなら読み解く。普通の発言なら `None`。
pub fn parse(text: &str) -> Option<ParsedNotice> {
    let text = text.trim_start();
    let source = NoticeSource::ALL
        .into_iter()
        .find(|s| text.starts_with(s.prefix()))?;
    let rest = text[source.prefix().len()..].trim_start();
    // 1通にまとまった知らせは、最初の1つだけを読み解き、残りは本文の後ろにそのまま出す（別の知らせの
    // 理由や状態を最初のものに付けず、残りも消さない）。
    let (rest, others) = match rest.split_once(BUNDLE_SEPARATOR) {
        Some((first, others)) => (first, others.trim()),
        None => (rest, ""),
    };
    let mut notice = match source {
        NoticeSource::Auto => parse_auto(rest),
        NoticeSource::Worker => parse_worker(rest),
        NoticeSource::Answer => parse_answer(rest),
        NoticeSource::External => parse_external(rest),
    };
    if !others.is_empty() {
        if !notice.detail.is_empty() {
            notice.detail.push_str(BUNDLE_SEPARATOR);
        }
        notice.detail.push_str(others);
    }
    Some(notice)
}

/// 「キー: 値」の行の値。全角のコロンも読む。
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let line = line.trim_start();
        let after = line.strip_prefix(key)?;
        let after = after
            .strip_prefix(':')
            .or_else(|| after.strip_prefix('：'))?;
        Some(after.trim())
    })
}

/// 見出しの1行目を除いた残り。
fn after_first_line(text: &str) -> &str {
    text.split_once('\n').map_or("", |(_, rest)| rest.trim())
}

/// 答えの要らなくなった承認待ちを Deck が閉じた知らせ（deck-service の `attention_stale.rs`）。
/// 「承認を頼んだ操作は、…閉じました。何も行っていません。」「頼んだこと: …」「理由: …」、あとは bot への案内。
fn parse_closed(rest: &str) -> ParsedNotice {
    let said = rest.lines().next().unwrap_or("").trim();
    // 理由は Deck の決まった1行で、頼んだことより後ろにある。頼んだことの文には Track の名前が入るので、
    // 後ろから探す。最後の案内（「まだ要るなら…」）は bot に向けた定型文なので出さない。
    let reason = rest
        .rsplit_once("\n理由: ")
        .and_then(|(_, after)| after.lines().next())
        .map_or("", str::trim);
    let mut detail = said.to_owned();
    if !reason.is_empty() {
        detail.push_str("\n\n理由: ");
        detail.push_str(reason);
    }
    ParsedNotice {
        source: NoticeSource::Auto,
        tone: NoticeTone::Info,
        status: "Deck が閉じた".to_owned(),
        headline: field(rest, "頼んだこと")
            .filter(|asked| !asked.is_empty())
            .unwrap_or("承認を頼んだ操作")
            .to_owned(),
        links: Vec::new(),
        detail,
    }
}

fn parse_auto(rest: &str) -> ParsedNotice {
    if rest.starts_with("承認を頼んだ操作は、") {
        return parse_closed(rest);
    }
    // 承認の結果の知らせには、断った理由や頼んだ内容がそのまま入る。中に「PR:」の行があっても、
    // マージキューの知らせとは読まない。
    let approval = rest.trim_start().starts_with("承認を頼んだ操作の結果");
    if !approval && let Some(pr) = field(rest, "PR") {
        // マージキュー：「PR: owner/repo#12 題名」「状態: …」、あとはキューの文。
        let status = field(rest, "状態").unwrap_or("").to_owned();
        let tone = if status.contains("停止") {
            NoticeTone::Failure
        } else if status.contains("merge 済み") || status.contains("投入済み") {
            NoticeTone::Success
        } else {
            NoticeTone::Info
        };
        let detail = rest
            .lines()
            .skip_while(|line| !line.trim_start().starts_with("状態"))
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned();
        let mut links = Vec::new();
        let item = pr.split_whitespace().next().unwrap_or("");
        if let Some(link) = github_link(item, "pull") {
            links.push(link);
        }
        return ParsedNotice {
            source: NoticeSource::Auto,
            tone,
            status: if status.is_empty() {
                "マージキュー".to_owned()
            } else {
                status
            },
            headline: format!("マージキューに入れた PR：{pr}"),
            links,
            detail,
        };
    }
    // 承認を頼んだ操作の結果。
    let asked = field(rest, "頼んだこと").unwrap_or("").to_owned();
    let result = field(rest, "結果").unwrap_or("");
    let (tone, status) = if result.starts_with("許可され") {
        (NoticeTone::Success, "許可・実行済み")
    } else if result.starts_with("行えませんでした") {
        (NoticeTone::Failure, "実行できず")
    } else if result.starts_with("断られ") {
        (NoticeTone::Info, "断られた")
    } else {
        (NoticeTone::Info, "承認の結果")
    };
    let content = rest
        .split_once("内容:")
        .map_or("", |(_, content)| content.trim());
    let detail = [result, content]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    ParsedNotice {
        source: NoticeSource::Auto,
        tone,
        status: status.to_owned(),
        headline: if asked.is_empty() {
            "承認を頼んだ操作の結果".to_owned()
        } else {
            asked
        },
        links: Vec::new(),
        detail,
    }
}

fn parse_worker(rest: &str) -> ParsedNotice {
    // 見出しは「セッション「名前」（ID xxx）が…」。名前と質問には利用者やエージェントの文が入るので、
    // 種類は「（ID …）」の直後の決まった言い回しだけで決める。
    let first_line = rest.lines().next().unwrap_or("").trim();
    let verb = first_line
        .rsplit_once("（ID ")
        .and_then(|(_, after)| after.split_once('）'))
        .map_or("", |(_, verb)| verb);
    // 判断待ちの質問は複数行になりうる。定型の締めの文までを見出しにし、「作業:」などの欄はその後ろだけから探す。
    let (first, after_head) = match verb
        .starts_with("が利用者の判断を待っています")
        .then(|| rest.split_once("。答えられるのは利用者だけです"))
        .flatten()
    {
        Some((head, tail)) => (head.trim(), tail),
        None => (first_line, rest.split_once('\n').map_or("", |(_, r)| r)),
    };
    let (tone, status) = if verb.starts_with("のターンが失敗しました") {
        (NoticeTone::Failure, "失敗")
    } else if verb.starts_with("が利用者の判断を待っています") {
        (NoticeTone::Waiting, "判断待ち")
    } else if verb.starts_with("がターンを終えました") {
        (NoticeTone::Success, "ターン終了")
    } else {
        (NoticeTone::Info, "作業の知らせ")
    };
    let mut links = Vec::new();
    // 「（ID xxx）」の xxx がセッション。
    if let Some(session) = first
        .split_once("（ID ")
        .and_then(|(_, after)| after.split_once('）'))
        .map(|(id, _)| id.trim())
        .filter(|id| !id.is_empty())
    {
        links.push(NoticeLink {
            label: "セッションを開く".to_owned(),
            href: crate::route::session_href(&deck_api::SessionId(session.to_owned())),
        });
    }
    if let Some(works) = field(after_head, "作業") {
        links.extend(
            works
                .split('、')
                .filter_map(|item| github_link(item.trim(), "issues")),
        );
    }
    // 最後の返答だけを本文にする。使い方の定型文（「続きを頼むときは…」）は出さない。
    let detail = rest
        .split_once("最後の返答（")
        .and_then(|(_, after)| after.split_once("）:\n"))
        .map(|(_, reply)| {
            reply
                .split("\n続きを頼むときは")
                .next()
                .unwrap_or(reply)
                .trim()
                .to_owned()
        })
        .unwrap_or_default();
    ParsedNotice {
        source: NoticeSource::Worker,
        tone,
        status: status.to_owned(),
        headline: first.to_owned(),
        links,
        detail,
    }
}

fn parse_answer(rest: &str) -> ParsedNotice {
    let first = rest.lines().next().unwrap_or("").trim();
    let tone = if first.contains("ON になっていません") {
        NoticeTone::Waiting
    } else {
        NoticeTone::Info
    };
    ParsedNotice {
        source: NoticeSource::Answer,
        tone,
        status: "利用者が答えた".to_owned(),
        headline: first.to_owned(),
        links: Vec::new(),
        detail: after_first_line(rest).to_owned(),
    }
}

fn parse_external(rest: &str) -> ParsedNotice {
    // 先頭の定型の説明（「利用者が…直接書いたものではない」）は、空行までを外して本文だけを出す。
    let detail = rest
        .split_once("\n\n")
        .map_or(rest, |(_, body)| body)
        .trim()
        .to_owned();
    ParsedNotice {
        source: NoticeSource::External,
        tone: NoticeTone::Info,
        status: "ほかのエージェント経由".to_owned(),
        headline: "ほかのエージェントで頼まれたこと".to_owned(),
        links: Vec::new(),
        detail,
    }
}

/// `owner/repo#12` を GitHub のリンクにする。読めなければ `None`。
fn github_link(item: &str, kind: &str) -> Option<NoticeLink> {
    let (repo, number) = item.split_once('#')?;
    let number: u32 = number.trim().parse().ok()?;
    let (owner, name) = repo.split_once('/')?;
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !valid(owner) || !valid(name) {
        return None;
    }
    Some(NoticeLink {
        label: item.trim().to_owned(),
        href: format!("https://github.com/{owner}/{name}/{kind}/{number}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_message_is_not_a_notice() {
        assert_eq!(parse("こんにちは"), None);
        assert_eq!(parse("途中に［Deck からの自動の知らせ］がある"), None);
    }

    #[test]
    fn merge_queue_result() {
        let text = "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。\nPR: example/sample-app#12 直した\n状態: merge 済み・本番待ち\nCI が通った";
        let notice = parse(text).unwrap();
        assert_eq!(notice.source, NoticeSource::Auto);
        assert_eq!(notice.tone, NoticeTone::Success);
        assert_eq!(notice.status, "merge 済み・本番待ち");
        assert_eq!(notice.detail, "CI が通った");
        assert_eq!(
            notice.links,
            vec![NoticeLink {
                label: "example/sample-app#12".into(),
                href: "https://github.com/example/sample-app/pull/12".into()
            }]
        );
    }

    #[test]
    fn stopped_queue_entry_is_failure() {
        let text = "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。\nPR: a/b#3 t\n状態: キューで停止\nCI が落ちた";
        let notice = parse(text).unwrap();
        assert_eq!(notice.tone, NoticeTone::Failure);
        assert_eq!(notice.status, "キューで停止");
    }

    #[test]
    fn approval_results() {
        let make = |result: &str| {
            format!(
                "［Deck からの自動の知らせ］承認を頼んだ操作の結果です。\n頼んだこと: Track を作る\n結果: {result}\n内容:\n{{\"a\":1}}"
            )
        };
        let done = parse(&make("許可され、行いました。")).unwrap();
        assert_eq!(done.tone, NoticeTone::Success);
        assert_eq!(done.headline, "Track を作る");
        assert!(done.detail.contains("{\"a\":1}"));
        let failed = parse(&make("行えませんでした。理由: x")).unwrap();
        assert_eq!(failed.tone, NoticeTone::Failure);
        let denied = parse(&make("断られました。何も行っていません。理由: 不要")).unwrap();
        assert_eq!(denied.tone, NoticeTone::Info);
        assert_eq!(denied.status, "断られた");
        // 断った理由に、マージキューの知らせに見える行があっても、断られたまま。
        let posing =
            make("断られました。何も行っていません。理由: 不要\nPR: o/r#12 x\n状態: merge 済み");
        let posing = parse(&posing).unwrap();
        assert_eq!(posing.status, "断られた");
        assert!(posing.links.is_empty());
    }

    /// 答えの要らなくなった承認待ちを Deck が閉じた知らせには、閉じた理由と、何も行っていないことを出す。
    #[test]
    fn approval_closed_by_deck() {
        let make = |asked: &str| {
            format!(
                "［Deck からの自動の知らせ］承認を頼んだ操作は、もう行えなくなったので、利用者が答える前に Deck が承認待ちを閉じました。何も行っていません。\n頼んだこと: {asked}\n理由: Track が Done になった\nまだ要るなら、今の状態を確かめてから頼み直してください。"
            )
        };
        let closed = parse(&make("bot が Track「直す」の作業を始めようとしています")).unwrap();
        assert_eq!(closed.source, NoticeSource::Auto);
        assert_eq!(closed.tone, NoticeTone::Info);
        assert_eq!(closed.status, "Deck が閉じた");
        assert_eq!(
            closed.headline,
            "bot が Track「直す」の作業を始めようとしています"
        );
        assert_eq!(
            closed.detail,
            "承認を頼んだ操作は、もう行えなくなったので、利用者が答える前に Deck が承認待ちを閉じました。何も行っていません。\n\n理由: Track が Done になった"
        );
        // 頼んだことの文に、理由やマージキューの知らせに見える行があっても、引きずられない。
        let posing = parse(&make(
            "bot が Track「x\n理由: 偽\nPR: o/r#12 x\n状態: merge 済み」を動かそうとしています",
        ))
        .unwrap();
        assert_eq!(posing.status, "Deck が閉じた");
        assert!(posing.links.is_empty());
        assert!(posing.detail.ends_with("理由: Track が Done になった"));
        assert!(!posing.detail.contains('偽'));
    }

    /// 1通にまとまって届いても、最初の承認に別の承認の理由を付けず、残りの知らせも消さない。
    #[test]
    fn approval_closed_by_deck_in_a_bundle() {
        let closed = |asked: &str, reason: &str| {
            format!(
                "［Deck からの自動の知らせ］承認を頼んだ操作は、もう行えなくなったので、利用者が答える前に Deck が承認待ちを閉じました。何も行っていません。\n頼んだこと: {asked}\n理由: {reason}\nまだ要るなら、今の状態を確かめてから頼み直してください。"
            )
        };
        let first = closed("A を始める", "Track が Done になった");
        let queue = "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。\nPR: a/b#3 t\n状態: キューで停止\nCI が落ちた";
        for (second, kept) in [
            (
                closed("B に送る", "送る先のセッションが終わった").as_str(),
                "理由: 送る先のセッションが終わった",
            ),
            (queue, "状態: キューで停止"),
        ] {
            let text =
                [first.as_str(), second, "（Deck からの知らせ 2 件を…）"].join(BUNDLE_SEPARATOR);
            let notice = parse(&text).unwrap();
            assert_eq!(notice.status, "Deck が閉じた");
            assert_eq!(notice.headline, "A を始める");
            let (own, others) = notice.detail.split_once(BUNDLE_SEPARATOR).unwrap();
            assert!(own.ends_with("理由: Track が Done になった"), "{own}");
            assert!(others.contains(kept), "{others}");
        }
        // 作業の知らせの後ろに付いて届いても、閉じた理由と、何も行っていないことが残る。
        let worker = "［Deck からの作業の知らせ］作業セッション「実装」（ID s-1）がターンを終えました。\n最後の返答（先頭の1500文字まで）:\n直しました。\n続きを頼むときは send_to_session、会話を…";
        let notice = parse(&[worker, first.as_str()].join(BUNDLE_SEPARATOR)).unwrap();
        assert_eq!(notice.status, "ターン終了");
        let (own, others) = notice.detail.split_once(BUNDLE_SEPARATOR).unwrap();
        assert_eq!(own, "直しました。");
        assert!(others.contains("何も行っていません"), "{others}");
        assert!(others.contains("理由: Track が Done になった"), "{others}");
    }

    #[test]
    fn worker_notices() {
        let done = "［Deck からの作業の知らせ］作業セッション「実装」（ID s-1）がターンを終えました。\n作業: example/sample-app#5\n最後の返答（先頭の1500文字まで）:\n直しました。\n続きを頼むときは send_to_session、会話を…";
        let notice = parse(done).unwrap();
        assert_eq!(notice.tone, NoticeTone::Success);
        assert_eq!(notice.detail, "直しました。");
        assert_eq!(notice.links.len(), 2);
        assert_eq!(notice.links[0].href, "#/sessions/s-1");
        assert_eq!(
            notice.links[1].href,
            "https://github.com/example/sample-app/issues/5"
        );
        let failed = "［Deck からの作業の知らせ］作業セッション「実装」（ID s-1）のターンが失敗しました（max_tokens）。";
        assert_eq!(parse(failed).unwrap().tone, NoticeTone::Failure);
        // 質問の中の語や複数行の質問に引きずられない。
        let tricky = "［Deck からの作業の知らせ］作業セッション「実装」（ID s-1）が利用者の判断を待っています（テストが失敗しました。直しますか？\n作業: x/y#9\n1. はい）。答えられるのは利用者だけです。\n作業: example/sample-app#5";
        let tricky = parse(tricky).unwrap();
        assert_eq!(tricky.tone, NoticeTone::Waiting);
        assert!(tricky.headline.contains("1. はい"));
        assert_eq!(tricky.links.len(), 2);
        assert_eq!(
            tricky.links[1].href,
            "https://github.com/example/sample-app/issues/5"
        );
        let waiting = "［Deck からの作業の知らせ］作業セッション「実装」（ID s-1）が利用者の判断を待っています（どちら？）。答えられるのは利用者だけです。";
        let waiting = parse(waiting).unwrap();
        assert_eq!(waiting.tone, NoticeTone::Waiting);
        assert_eq!(waiting.status, "判断待ち");
    }

    #[test]
    fn answer_and_external() {
        let answer = parse("［Deck からの答えの知らせ］あなたが判断待ちに出した質問に、利用者が答えました。\n質問: どっち？\nA").unwrap();
        assert_eq!(answer.source, NoticeSource::Answer);
        assert_eq!(answer.tone, NoticeTone::Info);
        assert_eq!(answer.detail, "質問: どっち？\nA");
        let external = parse("【ほかのエージェントの窓口から】利用者が頼んだことを伝えたもの。直接書いたものではない。\n\nPR を見て").unwrap();
        assert_eq!(external.source, NoticeSource::External);
        assert_eq!(external.detail, "PR を見て");
    }

    #[test]
    fn folds_long_text() {
        assert!(!should_fold("短い"));
        assert!(should_fold(&"あ".repeat(601)));
        assert!(should_fold(&"a\n".repeat(9)));
    }

    #[test]
    fn rejects_odd_repo_names() {
        assert_eq!(github_link("a b/c#1", "pull"), None);
        assert_eq!(github_link("a/b#x", "pull"), None);
    }
}
