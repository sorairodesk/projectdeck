use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use deck_api::{
    BlockId, ContentBlock, Detail, MessagePageQuery, MessageRole, SessionId, Timestamp,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

const ID: &str = "11111111-1111-4111-8111-111111111111";
const OTHER: &str = "22222222-2222-4222-8222-222222222222";
const SECRET: &str = "TOP-SECRET-VALUE";

fn id() -> SessionId {
    SessionId(ID.into())
}

fn line(kind: &str, content: Value) -> String {
    json!({
        "type": kind, "timestamp": "2026-12-01T09:30:00.123Z", "cwd": "/w/app",
        "uuid": "u-1", "message": {"role": kind, "content": content},
    })
    .to_string()
}

fn user(text: &str) -> String {
    line("user", json!(text))
}

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(home.dir()).unwrap();
        home
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn dir(&self) -> PathBuf {
        self.path().join(".claude/projects/-w-app")
    }

    fn write(&self, id: &str, lines: &[String]) {
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(self.dir().join(format!("{id}.jsonl")), body).unwrap();
    }

    fn reader(&self) -> TranscriptReader {
        // 除外フォルダ `company` を設定した状態で読む。
        let exclusions = Exclusions::for_home(self.path()).with_dirs([self.path().join("company")]);
        TranscriptReader::for_home(self.path()).with_exclusions(exclusions)
    }
}

fn query(before: Option<u32>, after: Option<u32>, limit: u32) -> MessagePageQuery {
    MessagePageQuery {
        before,
        after,
        limit,
        detail: Detail::Full,
    }
}

fn page(reader: &TranscriptReader, query: MessagePageQuery) -> deck_api::MessagePage {
    reader.page(&id(), &query).unwrap().unwrap()
}

fn texts(page: &deck_api::MessagePage) -> Vec<String> {
    page.messages
        .iter()
        .map(|m| match &m.blocks[0] {
            ContentBlock::Text(t) => t.text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn epoch() -> Timestamp {
    Timestamp::from_unix_secs(0).unwrap()
}

#[test]
fn maps_conversation_lines_and_skips_the_rest() {
    let home = Home::new();
    home.write(
        ID,
        &[
            user("指示"),
            json!({"type":"api-request","payload":1}).to_string(),
            "{ 壊れた行".to_string(),
            "42".to_string(),
            line("assistant", json!([{"type":"thinking","thinking":"考え"}])),
            line(
                "assistant",
                json!([{"type":"thinking","thinking":"考え"},{"type":"text","text":"返事"},
                       {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},
                       {"type":"future_block"}]),
            ),
            line(
                "user",
                json!([{"type":"tool_result","tool_use_id":"t1","is_error":true,
                        "content":[{"type":"text","text":"出力"},{"type":"image"}]}]),
            ),
            json!({"type":"user","isMeta":true,"timestamp":"2026-12-01T09:30:00Z",
                   "message":{"content":"内部の指示"}})
            .to_string(),
            json!({"type":"user","isMeta":true,"origin":{"kind":"peer"},
                   "timestamp":"2026-12-01T09:30:00Z","message":{"content":"ほかのセッション"}})
            .to_string(),
            json!({"type":"user","isSidechain":true,"timestamp":"2026-12-01T09:30:00Z",
                   "message":{"content":"サブエージェント"}})
            .to_string(),
            json!({"type":"attachment","timestamp":"2026-12-01T09:30:00Z",
                   "attachment":{"type":"queued_command","commandMode":"prompt",
                                 "prompt":[{"type":"text","text":"作業中の追加"}]}})
            .to_string(),
            json!({"type":"attachment","timestamp":"2026-12-01T09:30:00Z",
                   "attachment":{"type":"hook_success"}})
            .to_string(),
            json!({"type":"system","subtype":"compact_boundary",
                   "timestamp":"2026-12-01T09:30:00Z","content":"x"})
            .to_string(),
            // 時刻のない行と、書きかけの行。
            json!({"type":"user","message":{"content":"時刻がない"}}).to_string(),
            r#"{"type":"user","message":{"cont"#.to_string(),
        ],
    );
    let page = page(&home.reader(), query(None, None, 50));
    assert!(!page.has_more);
    let roles: Vec<_> = page.messages.iter().map(|m| m.role).collect();
    use MessageRole::*;
    assert_eq!(roles, [User, Assistant, User, System, User, System]);
    assert_eq!(page.messages[0].seq, 0);
    assert_eq!(page.messages[0].at.to_string(), "2026-12-01T09:30:00Z");
    assert!(page.messages.windows(2).all(|w| w[0].seq < w[1].seq));
    let reply = &page.messages[1];
    assert!(
        matches!(&reply.blocks[..], [ContentBlock::Text(_), ContentBlock::ToolUse(t)]
        if t.name == "Bash" && t.input_preview == r#"{"command":"ls"}"#)
    );
    assert!(
        matches!(&page.messages[2].blocks[..], [ContentBlock::ToolResult(r)]
        if r.is_error && r.preview == "出力\n（画像）")
    );
    let all = serde_json::to_string(&page).unwrap();
    assert!(
        !all.contains("考え") && !all.contains("内部の指示") && !all.contains("サブエージェント")
    );
}

#[test]
fn pages_backward_and_forward_by_position() {
    let home = Home::new();
    let lines: Vec<String> = (1..=7).map(|n| user(&format!("m{n}"))).collect();
    home.write(ID, &lines);
    let reader = home.reader();

    let latest = page(&reader, query(None, None, 3));
    assert_eq!(texts(&latest), ["m5", "m6", "m7"]);
    assert!(latest.has_more);

    let earlier = page(&reader, query(Some(latest.messages[0].seq), None, 3));
    assert_eq!(texts(&earlier), ["m2", "m3", "m4"]);
    assert!(earlier.has_more);
    let first = page(&reader, query(Some(earlier.messages[0].seq), None, 3));
    assert_eq!(texts(&first), ["m1"]);
    assert!(!first.has_more);

    let next = page(&reader, query(None, Some(earlier.messages[0].seq), 2));
    assert_eq!(texts(&next), ["m3", "m4"]);
    assert!(next.has_more);
    let between = page(
        &reader,
        query(
            Some(latest.messages[1].seq),
            Some(earlier.messages[2].seq),
            9,
        ),
    );
    assert_eq!(texts(&between), ["m5"]);
    assert!(!between.has_more);
    let end = page(&reader, query(None, Some(latest.messages[2].seq), 2));
    assert!(end.messages.is_empty() && !end.has_more);
    // 記録より後ろの位置。
    let beyond = page(&reader, query(None, Some(u32::MAX), 2));
    assert!(beyond.messages.is_empty());
}

#[test]
fn reads_one_message_by_seq_only_at_a_line_start() {
    let home = Home::new();
    home.write(ID, &[user("m1"), user("m2")]);
    let reader = home.reader();
    let second = page(&reader, query(None, None, 1)).messages[0].clone();
    assert_eq!(
        reader.message(&id(), second.seq).unwrap(),
        Some(second.clone())
    );
    assert_eq!(reader.message(&id(), second.seq + 1).unwrap(), None);
    assert_eq!(reader.message(&id(), u32::MAX).unwrap(), None);
}

fn image(data: &str) -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}})
}

#[test]
fn serves_attachments_shown_in_the_conversation_by_their_block_id() {
    let home = Home::new();
    home.write(
        ID,
        &[
            line(
                "user",
                json!([{"type":"text","text":"見て"}, image("QUJD")]),
            ),
            line(
                "user",
                json!([{"type":"tool_result","tool_use_id":"toolu_1",
                        "content":[{"type":"text","text":"撮った"}, image("REVG"),
                                   {"type":"image"}]}]),
            ),
            json!({"type":"user","isSidechain":true,"timestamp":"2026-12-01T09:30:00Z",
                   "message":{"content":[image("SElK")]}})
            .to_string(),
        ],
    );
    let reader = home.reader();
    let page = page(&reader, query(None, None, 10));
    let ids: Vec<BlockId> = page
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::Attachment(a) => Some(a.block_id.clone()),
            _ => None,
        })
        .collect();
    let second = page.messages[1].seq;
    // ツールの結果の中の画像は、結果のあとに出す。本体のない画像は出さない。
    assert_eq!(
        ids,
        [BlockId("0-1".into()), BlockId(format!("{second}-0-1"))]
    );
    assert!(matches!(
        &page.messages[1].blocks[..],
        [ContentBlock::ToolResult(_), ContentBlock::Attachment(_)]
    ));
    let got = |block: &str| reader.attachment(&id(), &BlockId(block.into())).unwrap();
    assert_eq!(
        got("0-1"),
        Some(EncodedAttachment {
            media_type: "image/png".into(),
            data: "QUJD".into()
        })
    );
    assert_eq!(got(&format!("{second}-0-1")).unwrap().data, "REVG");
    // 出していない区切り、本体のない画像、文字の区切り、行の途中、サブエージェントの中は返さない。
    let sidechain = page.messages.last().unwrap().seq + 1;
    let line_end = second - 1;
    for bad in [
        "0-0".to_string(),
        "0-2".into(),
        format!("{second}-0-2"),
        format!("{second}-0-0"),
        format!("{second}-0"),
        format!("{line_end}-1"),
        format!("{sidechain}-0"),
        "0-1-0".into(),
        "0-1-x".into(),
        "-1".into(),
        "0--1".into(),
        "../0-1".into(),
        "0-1-0-0".into(),
        String::new(),
    ] {
        assert_eq!(got(&bad), None, "{bad}");
    }
    // 記録の外のセッションや、壊れたセッションの ID も返さない。
    let bad = SessionId("../11111111-1111-4111-8111-111111111111".into());
    assert_eq!(
        reader.attachment(&bad, &BlockId("0-1".into())).unwrap(),
        None
    );
}

#[test]
fn finds_attachments_of_owned_sessions_by_tool_call_or_message() {
    let home = Home::new();
    home.write(
        ID,
        &[
            json!({"type":"user","uuid":"turn-1","timestamp":"2026-12-01T09:30:00Z",
                   "message":{"content":[{"type":"text","text":"見て"}, image("QUJD"), image("REVG")]}})
            .to_string(),
            line(
                "user",
                json!([{"type":"tool_result","tool_use_id":"toolu_1",
                        "content":[{"type":"text","text":"撮った"}, image("SElK")]}]),
            ),
        ],
    );
    let reader = home.reader();
    let got = |block: &str| {
        reader
            .keyed_attachment(&id(), &BlockId(block.into()))
            .unwrap()
            .map(|a| a.data)
    };
    assert_eq!(got("turn-1:0").as_deref(), Some("QUJD"));
    assert_eq!(got("turn-1:1").as_deref(), Some("REVG"));
    assert_eq!(got("toolu_1:1").as_deref(), Some("SElK"));
    for bad in [
        "turn-1:2",
        "toolu_1:0",
        "toolu_1:9",
        "toolu_2:1",
        "toolu_1",
        ":1",
        "toolu_1:-1",
        "\"toolu_1:1",
        "u-1:0",
    ] {
        assert_eq!(got(bad), None, "{bad}");
    }
    let other = SessionId(OTHER.into());
    assert_eq!(
        reader
            .keyed_attachment(&other, &BlockId("toolu_1:1".into()))
            .unwrap(),
        None
    );
}

#[test]
fn block_reads_the_line_once_and_branches_on_the_kind() {
    let home = Home::new();
    home.write(
        ID,
        &[
            line(
                "user",
                json!([{"type":"text","text":"見て"}, image("QUJD"), image(""), {"type":"image"}]),
            ),
            line(
                "assistant",
                json!([{"type":"tool_use","id":"toolu_1","name":"Read","input":{"p":1}}]),
            ),
        ],
    );
    let reader = home.reader();
    let page = page(&reader, query(None, None, 10));
    // 本体のない画像は、発言の中でもツールの結果の中と同じく出さない。
    assert!(matches!(
        &page.messages[0].blocks[..],
        [ContentBlock::Text(_), ContentBlock::Attachment(_)]
    ));
    let block = |block: String| reader.block(&id(), &BlockId(block)).unwrap();
    assert_eq!(
        block("0-1".into()),
        Some(TranscriptBlock::Attachment(EncodedAttachment {
            media_type: "image/png".into(),
            data: "QUJD".into(),
        }))
    );
    assert_eq!(
        block("0-2".into()),
        Some(TranscriptBlock::Message(page.messages[0].clone()))
    );
    let second = page.messages[1].clone();
    assert_eq!(
        block(format!("{}-0", second.seq)),
        Some(TranscriptBlock::Message(second))
    );
    for bad in ["+0-1", "x-1", "", "5-0"] {
        assert_eq!(block(bad.into()), None, "{bad}");
    }
}

#[test]
fn keyed_attachments_skip_sidechains_and_generic_words_and_remember_misses() {
    let home = Home::new();
    let turn = |uuid: &str, sidechain: bool, data: &str| {
        json!({"type":"user","uuid":uuid,"isSidechain":sidechain,
               "timestamp":"2026-12-01T09:30:00Z","message":{"content":[image(data)]}})
        .to_string()
    };
    let thinking = json!({"type":"assistant","uuid":"a-1","timestamp":"2026-12-01T09:30:00Z",
        "message":{"content":[{"type":"thinking","thinking":"…"}]}})
    .to_string();
    home.write(
        ID,
        &[
            turn("turn-1", false, "QUJD"),
            turn("turn-1", true, "REVG"),
            thinking,
        ],
    );
    let reader = home.reader();
    let got = |block: &str| {
        reader
            .keyed_attachment(&id(), &BlockId(block.into()))
            .unwrap()
            .map(|a| a.data)
    };
    // サブエージェントの中の行は、鍵が同じでも見ない（その前の会話の行を返す）。
    assert_eq!(got("turn-1:0").as_deref(), Some("QUJD"));
    // `"type":"thinking"` のような一般の語は、鍵の行として扱わない。
    assert_eq!(got("thinking:0"), None);
    // 見つからなかった ID は、記録が伸びるまで探し直さない。伸びたら探し直す。
    assert_eq!(got("turn-2:0"), None);
    let missed = (
        home.dir().join(format!("{ID}.jsonl")),
        "turn-2:0".to_string(),
    );
    assert!(reader.misses.lock().unwrap().contains_key(&missed));
    home.write(
        ID,
        &[turn("turn-1", false, "QUJD"), turn("turn-2", false, "SElK")],
    );
    assert_eq!(got("turn-2:0").as_deref(), Some("SElK"));
}

#[test]
fn missing_records_and_bad_ids_are_none() {
    let home = Home::new();
    let reader = home.reader();
    assert_eq!(reader.page(&id(), &query(None, None, 5)).unwrap(), None);
    for bad in ["", "..", "../../.credentials", "a/b", &ID[..35]] {
        let bad = SessionId(bad.into());
        assert_eq!(reader.page(&bad, &query(None, None, 5)).unwrap(), None);
        assert_eq!(reader.summary(&bad).unwrap(), None);
    }
    // 記録のフォルダがまだない。
    let empty = tempfile::tempdir().unwrap();
    let reader = TranscriptReader::for_home(empty.path());
    assert!(reader.recent(epoch(), 10).unwrap().is_empty());
}

#[test]
fn never_reads_secrets_or_follows_symlinks() {
    let home = Home::new();
    let claude = home.path().join(".claude");
    fs::create_dir_all(claude.join("sessions")).unwrap();
    // 秘密のファイルは、会話の行の形をしていても読まない。
    let secret = format!("{}\n", user(SECRET));
    fs::write(claude.join(".credentials.json"), &secret).unwrap();
    fs::write(claude.join("sessions/1.key"), &secret).unwrap();
    fs::write(claude.join(format!("sessions/{ID}.jsonl")), &secret).unwrap();
    fs::write(home.dir().join(".credentials.json"), &secret).unwrap();
    fs::write(home.dir().join("1.key"), &secret).unwrap();
    // 記録の名前のリンクと、外を指すフォルダのリンク。
    symlink(
        claude.join(".credentials.json"),
        home.dir().join(format!("{ID}.jsonl")),
    )
    .unwrap();
    symlink(claude.join("sessions"), claude.join("projects/linked")).unwrap();

    let reader = home.reader();
    assert!(reader.recent(epoch(), 10).unwrap().is_empty());
    assert_eq!(reader.summary(&id()).unwrap(), None);
    assert_eq!(reader.page(&id(), &query(None, None, 5)).unwrap(), None);
    assert_eq!(reader.message(&id(), 0).unwrap(), None);
    assert!(open_regular(&home.dir().join(format!("{ID}.jsonl"))).is_err());

    // 本物の記録があれば、それだけを返す。
    fs::remove_file(home.dir().join(format!("{ID}.jsonl"))).unwrap();
    home.write(OTHER, &[user("本物")]);
    let listed = reader.recent(epoch(), 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!format!("{listed:?}").contains(SECRET));
}

#[test]
fn summary_has_title_preview_and_cwd() {
    let home = Home::new();
    home.write(
        ID,
        &[
            json!({"type":"ai-title","aiTitle":"自動の件名"}).to_string(),
            user(&"あ".repeat(200)),
            json!({"type":"custom-title","customTitle":"付けた件名"}).to_string(),
        ],
    );
    // 会話の行がまだなく、作業フォルダが分からない記録は一覧に出さない。
    home.write(OTHER, &[json!({"type":"mode","mode":"x"}).to_string()]);
    let listed = home.reader().recent(epoch(), 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id());
    assert_eq!(listed[0].cwd, "/w/app");
    assert_eq!(listed[0].name, "その他（app）・付けた件名");
    assert_eq!(
        listed[0].preview.as_deref(),
        Some("あ".repeat(120).as_str())
    );
}

#[test]
fn finds_cwd_at_the_head_when_the_tail_has_none_and_rereads_changes() {
    let home = Home::new();
    let filler = json!({"type":"api-request","data":"x".repeat(1000)}).to_string();
    let mut lines = vec![user("最初")];
    lines.extend(std::iter::repeat_n(filler, 400));
    home.write(ID, &lines);
    let reader = home.reader();
    let listed = reader.recent(epoch(), 10).unwrap();
    assert_eq!(listed[0].cwd, "/w/app");
    assert_eq!(listed[0].preview, None);

    lines.push(user("追記"));
    home.write(ID, &lines);
    assert_eq!(
        reader.summary(&id()).unwrap().unwrap().preview.as_deref(),
        Some("追記")
    );
}

/// 除く範囲のセッションは、記録がないものとして扱う。
fn assert_hidden(reader: &TranscriptReader) {
    assert!(reader.recent(epoch(), 10).unwrap().is_empty());
    assert_eq!(reader.summary(&id()).unwrap(), None);
    assert_eq!(reader.page(&id(), &query(None, None, 5)).unwrap(), None);
    assert_eq!(reader.message(&id(), 0).unwrap(), None);
    assert!(reader.hides(&id(), Some("/w/app")));
    assert_eq!(
        reader.visibility(&[(&id(), Some("/w/app"))]),
        [Visibility::Hidden]
    );
}

fn user_in(cwd: &Path, text: &str) -> String {
    json!({"type":"user","timestamp":"2026-12-01T09:30:00Z","cwd":cwd,
           "message":{"content":text}})
    .to_string()
}

#[test]
fn hides_work_sessions() {
    // 作業フォルダが業務のもの。
    let home = Home::new();
    let work = home.path().join("company/repo");
    home.write(ID, &[user_in(&work, "業務")]);
    assert_hidden(&home.reader());

    // 途中で業務のフォルダへ移り、戻った。長い行の中でも見つける。
    let home = Home::new();
    let work = home.path().join("company/repo");
    let long = "x".repeat(lines::MAX_LINE + SCAN_CHUNK);
    let mut lines = vec![user("前"), user_in(&work, &long)];
    lines.extend((0..50).map(|n| user(&format!("後{n}"))));
    home.write(ID, &lines);
    assert_hidden(&home.reader());

    // 記録のフォルダ名が業務のフォルダから作られている。
    let home = Home::new();
    let encoded: String = home
        .path()
        .join("company/repo")
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = home.path().join(".claude/projects").join(encoded);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{ID}.jsonl")), user("x") + "\n").unwrap();
    assert_hidden(&home.reader());

    // 同じ ID の写しの片方が業務のもの。
    let home = Home::new();
    home.write(ID, &[user("個人")]);
    let other = home.path().join(".claude/projects/-other");
    fs::create_dir_all(&other).unwrap();
    let work = home.path().join("company");
    fs::write(
        other.join(format!("{ID}.jsonl")),
        user_in(&work, "業務") + "\n",
    )
    .unwrap();
    assert_hidden(&home.reader());
}

#[test]
fn hides_a_session_that_moves_into_work_later_and_keeps_it_hidden() {
    let home = Home::new();
    let reader = home.reader();
    let mut lines = vec![user("個人")];
    home.write(ID, &lines);
    assert_eq!(reader.recent(epoch(), 10).unwrap().len(), 1);
    assert!(!reader.hides(&id(), Some("/w/app")));

    lines.push(user_in(&home.path().join("company/repo"), "業務"));
    home.write(ID, &lines);
    assert_hidden(&reader);
    home.write(ID, &lines[..1]);
    assert_hidden(&reader);
}

#[test]
fn lines_appended_after_the_check_are_outside_the_range() {
    let line = |offset, len| Line {
        offset,
        bytes: vec![0; len],
    };
    assert!(within(&line(0, 10), 10));
    assert!(!within(&line(10, 1), 10));
    assert!(!within(&line(5, 6), 10));
}

#[test]
fn exclusions_can_be_added_and_unknown_sessions_are_hidden() {
    let home = Home::new();
    home.write(ID, &[user("x")]);
    assert!(!home.reader().hides(&id(), None));
    let exclusions = Exclusions::for_home(home.path()).with_dirs([PathBuf::from("/secret")]);
    let narrowed = home.reader().with_exclusions(exclusions);
    assert!(!narrowed.hides(&id(), None));
    assert!(narrowed.hides(&id(), Some("/secret/app")));

    // 作業フォルダも記録もないセッションは出さない。
    let missing = SessionId(OTHER.into());
    assert!(home.reader().hides(&missing, None));
    assert!(!home.reader().hides(&missing, Some("/w/app")));
}

#[test]
fn classifies_where_the_conversation_ran() {
    let home = Path::new("/home/u");
    let class = |cwd: &str, entry: Option<&str>, bridge: bool| {
        classify(Path::new(cwd), home, entry, bridge)
    };
    assert_eq!(
        class("/home/u/.orca/bots/main-bot", Some("orca"), false),
        "Orca の bot（main-bot）"
    );
    assert_eq!(
        class("/home/u/orca/workspaces/repo/task", None, false),
        "Orca の worktree（repo/task）"
    );
    assert_eq!(
        class("/home/u/Projects/worktrees/repo/task", Some("orca"), false),
        "Orca の worktree（repo/task）"
    );
    assert_eq!(
        class("/home/u/Projects/worktrees/repo/task", Some("cli"), false),
        "その他（task）"
    );
    assert_eq!(
        class(
            "/home/u/Projects/app/.claude/worktrees/bridge-1",
            None,
            false
        ),
        "Remote Control（bridge-1）"
    );
    assert_eq!(
        class("/home/u/app", Some("cli"), true),
        "Remote Control（app）"
    );
    assert_eq!(class("/home/u/app", Some("orca"), false), "Orca（app）");
    assert_eq!(class("/srv/x", None, false), "その他（x）");
    assert_eq!(class("/", None, false), "その他（/）");
}

/// この PC の本物の記録を読む。中身は出さず、件数だけを出す。
/// `cargo test -p deck-sources real_transcripts -- --ignored --nocapture`
#[test]
#[ignore = "本物の ~/.claude/projects を読む"]
fn real_transcripts() {
    let reader = TranscriptReader::for_home(std::env::var_os("HOME").unwrap());
    let now = std::time::SystemTime::now();
    let since = Timestamp::from_unix_secs(unix_secs(now) - 7 * 86400).unwrap();
    let started = std::time::Instant::now();
    let listed = reader.recent(since, 200).unwrap();
    println!("一覧: {} 件（{:?}）", listed.len(), started.elapsed());
    let mut kinds = std::collections::BTreeMap::new();
    for s in &listed {
        let kind = s.name.split(['（', '・']).next().unwrap().to_string();
        *kinds.entry(kind).or_insert(0) += 1;
    }
    println!("分類: {kinds:?}");
    println!(
        "最後の発言があるもの: {} 件",
        listed.iter().filter(|s| s.preview.is_some()).count()
    );
    let (mut read, mut empty, mut messages, mut paged) = (0, 0, 0, 0);
    let mut slowest = std::time::Duration::ZERO;
    for s in &listed {
        let started = std::time::Instant::now();
        let page = reader.page(&s.id, &query(None, None, 50)).unwrap().unwrap();
        slowest = slowest.max(started.elapsed());
        read += 1;
        messages += page.messages.len();
        if page.messages.is_empty() {
            empty += 1;
        }
        if page.has_more {
            paged += 1;
            let first = page.messages[0].seq;
            let earlier = reader
                .page(&s.id, &query(Some(first), None, 50))
                .unwrap()
                .unwrap();
            assert!(earlier.messages.iter().all(|m| m.seq < first));
            assert!(!earlier.messages.is_empty());
        }
    }
    println!(
        "読めた会話: {read} 件（発言 {messages}、発言なし {empty}、続きあり {paged}、最も遅いページ {slowest:?}）"
    );
    let bots = listed.iter().filter(|s| s.name.starts_with("Orca の bot"));
    println!("Orca の bot: {} 件", bots.count());
    let exclusions = Exclusions::for_home(Path::new(&std::env::var_os("HOME").unwrap()));
    let leaked = listed
        .iter()
        .filter(|s| exclusions.excludes(Path::new(&s.cwd)))
        .count();
    println!("一覧に残った業務の作業フォルダ: {leaked}");
    assert_eq!(leaked, 0);
    assert!(!listed.is_empty());
}

#[test]
fn visibility_judges_many_sessions_like_one_by_one() {
    let home = Home::new();
    home.write(ID, &[user("x")]);
    let reader = home.reader();
    let missing = SessionId("99999999-9999-4999-8999-999999999999".into());
    let broken = SessionId("../x".into());
    let work = home
        .path()
        .join("company/repo")
        .to_string_lossy()
        .into_owned();
    let recorded = id();
    let sessions = [
        (&recorded, Some("/w/app")),
        (&recorded, None),
        (&recorded, Some(work.as_str())),
        (&missing, Some("/w/app")),
        (&missing, None),
        (&broken, Some("/w/app")),
    ];
    use Visibility::{Hidden, Recorded, Unrecorded};
    assert_eq!(
        reader.visibility(&sessions),
        [Recorded, Recorded, Hidden, Unrecorded, Hidden, Unrecorded]
    );
    // 件数が多く、フォルダの一覧を読む場合も同じ。
    let others: Vec<SessionId> = (0..LIST_ABOVE)
        .map(|n| SessionId(format!("0000000{n}-9999-4999-8999-999999999999")))
        .collect();
    let mut many = vec![(&recorded, None), (&missing, Some("/w/app"))];
    many.extend(others.iter().map(|id| (id, Some("/w/app"))));
    let judged = reader.visibility(&many);
    assert_eq!(judged[0], Recorded);
    assert!(judged[1..].iter().all(|v| *v == Unrecorded), "{judged:?}");
    // 件数が少なく、1件ずつ確かめる場合も同じ。
    assert_eq!(reader.visibility(&sessions[..2]), [Recorded, Recorded]);
    assert_eq!(reader.visibility(&sessions[3..5]), [Unrecorded, Hidden]);
    for (id, cwd) in sessions {
        let hidden = reader.visibility(&[(id, cwd)]) == [Hidden];
        assert_eq!(reader.hides(id, cwd), hidden, "{id:?} {cwd:?}");
    }
}

/// 既定のフォルダと、2つの Claude のアカウントのフォルダ（`lab` と、まだ記録のない `empty`）がある home。
fn accounts_home() -> (Home, TranscriptReader) {
    let home = Home::new();
    let lab = home.path().join(".claude-lab");
    let lab_dir = lab.join("projects/-w-lab");
    fs::create_dir_all(&lab_dir).unwrap();
    let body = format!("{}\n", user_in(Path::new("/w/lab"), "アカウントの会話"));
    fs::write(lab_dir.join(format!("{OTHER}.jsonl")), body).unwrap();
    let reader = home.reader().with_accounts([
        ("lab".to_string(), lab),
        // フォルダがまだない、または projects/ がないアカウントは飛ばす。
        ("empty".to_string(), home.path().join(".claude-empty")),
        // 既定と同じフォルダは2度読まない。
        ("same".to_string(), home.path().join(".claude")),
    ]);
    (home, reader)
}

#[test]
fn reads_records_of_every_account_folder() {
    let (home, reader) = accounts_home();
    home.write(ID, &[user("既定の会話")]);
    let other = SessionId(OTHER.into());

    let recent: Vec<String> = reader
        .recent(epoch(), 10)
        .unwrap()
        .into_iter()
        .map(|s| s.id.0)
        .collect();
    assert_eq!(recent.len(), 2, "{recent:?}");
    assert!(recent.contains(&ID.to_string()) && recent.contains(&OTHER.to_string()));
    assert_eq!(reader.summary(&other).unwrap().unwrap().cwd, "/w/lab");
    let page = reader.page(&other, &query(None, None, 5)).unwrap().unwrap();
    assert_eq!(texts(&page), ["アカウントの会話"]);
    assert_eq!(
        reader.visibility(&[(&other, None), (&id(), None)]),
        [Visibility::Recorded, Visibility::Recorded]
    );

    // 見つけたアカウントは sources の中で引ける。既定のフォルダのものは `None`。
    assert_eq!(reader.account_of(&other).as_deref(), Some("lab"));
    assert_eq!(reader.account_of(&id()), None);

    // アカウントのフォルダを渡さなければ、今までどおり既定のフォルダだけ。
    let plain = home.reader();
    assert_eq!(plain.recent(epoch(), 10).unwrap().len(), 1);
    assert_eq!(plain.summary(&other).unwrap(), None);
}

#[test]
fn exclusions_apply_to_account_folders_too() {
    let (home, reader) = accounts_home();
    let work = home.path().join("company/repo");
    let dir = home.path().join(".claude-lab/projects/-w-lab");
    let body = format!("{}\n", user_in(&work, "業務"));
    fs::write(dir.join(format!("{ID}.jsonl")), body).unwrap();
    let recent: Vec<String> = reader
        .recent(epoch(), 10)
        .unwrap()
        .into_iter()
        .map(|s| s.id.0)
        .collect();
    assert_eq!(recent, [OTHER]);
    assert_eq!(reader.summary(&id()).unwrap(), None);
    assert_eq!(reader.page(&id(), &query(None, None, 5)).unwrap(), None);
    assert!(reader.hides(&id(), Some("/w/app")));
    assert_eq!(reader.account_of(&id()), None);

    // 同じ ID の写しが既定のフォルダにあっても、どこか1つが業務なら出さない。
    home.write(ID, &[user("既定の会話")]);
    assert!(!reader.has_record(&id()));
}

#[test]
fn an_unreadable_account_folder_does_not_hide_the_rest() {
    let (home, _) = accounts_home();
    home.write(ID, &[user("既定の会話")]);
    // `projects` がフォルダでなくファイルのアカウントは、そのアカウントだけ読めない。
    let broken = home.path().join(".claude-broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("projects"), "x").unwrap();
    let reader = home
        .reader()
        .with_accounts([("broken".to_string(), broken)]);
    assert_eq!(reader.recent(epoch(), 10).unwrap().len(), 1);
    assert!(reader.has_record(&id()));
}

/// 塊の境目のどこに鍵があっても、素直に探したときと同じ所を返す。
#[test]
fn finds_every_cwd_key() {
    let key = std::str::from_utf8(CWD_KEY).unwrap();
    for before in 0..200 {
        // `cwd` だけの文字や、途中までの鍵には当たらない。
        let text = format!("{}cwd \"cwd\": {key}/a\"", "あ\"c".repeat(before));
        let text = format!("{text}{}{key}/b\"", "x".repeat(before));
        let plain: Vec<usize> = text.match_indices(key).map(|(at, _)| at).collect();
        assert_eq!(plain.len(), 2);
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(at) = find_cwd(text.as_bytes(), from) {
            found.push(at);
            from = at + CWD_KEY.len();
        }
        assert_eq!(found, plain, "{before}");
    }
    assert_eq!(find_cwd(b"", 0), None);
    assert_eq!(find_cwd(CWD_KEY, 0), Some(0));
    assert_eq!(find_cwd(CWD_KEY, CWD_KEY.len()), None);
}

/// UTF-8 でない並びや `\u` の形が混ざっていても、除く範囲を見落とさない。
#[test]
fn hides_work_sessions_written_in_other_forms() {
    let home = Home::new();
    let work = home.path().join("company/repo");
    let work = work.to_str().unwrap();
    let escaped = work.replace("company", "\\u0063ompany");
    let own = br#"{"cwd":"/w/app"}"#.to_vec();
    let dir = home.path().join(".claude/projects/-w-app");
    fs::create_dir_all(&dir).unwrap();
    let hides = |lines: &[Vec<u8>]| {
        fs::write(dir.join(format!("{ID}.jsonl")), lines.join(&b'\n')).unwrap();
        home.reader().hides(&id(), None)
    };
    assert!(!hides(&[own.clone(), own.clone()]));
    let line = format!(r#"{{"cwd":"{escaped}"}}"#).into_bytes();
    assert!(hides(&[own.clone(), line]));
    let broken = [b"{\"cwd\":\"", work.as_bytes(), b"/\xff\"}"].concat();
    assert!(hides(&[b"\xff\xfe".to_vec(), own.clone(), broken]));
    // 前の行の作業フォルダで始まる、除くフォルダ。前と同じ並びとして読み飛ばさない。
    let parent = home.path().join("comp");
    let near = [
        own.clone(),
        format!(r#"{{"cwd":"{}"}}"#, parent.display()).into_bytes(),
        format!(r#"{{"cwd":"{}any"}}"#, parent.display()).into_bytes(),
    ];
    assert!(!hides(&near[..2]));
    assert!(hides(&near));
    // 1度に読む大きさの境目をまたぐ、除くフォルダ。
    let line = format!(r#"{{"cwd":"{work}"}}"#).into_bytes();
    for cut in (0..=line.len()).step_by(7) {
        let mut before = own.clone();
        before.resize(SCAN_CHUNK - cut - 1, b'x');
        assert!(hides(&[before, line.clone(), own.clone()]), "{cut}");
    }
}

/// 起動した直後のように、何か所もが同時に全部の記録を求めても、答えは同じで、記録を調べるのは1回だけ。
/// 手分けする大きさでも、除く記録を見落とさない。
#[test]
fn many_records_are_judged_once_for_everyone() {
    let home = Home::new();
    let work = home.path().join("company/repo");
    let long = "x".repeat(1024 * 1024);
    let ids: Vec<SessionId> = (0..24)
        .map(|n| SessionId(format!("000000{n:02}-9999-4999-8999-999999999999")))
        .collect();
    for (n, id) in ids.iter().enumerate() {
        let mut lines = vec![user(&long)];
        if n % 5 == 0 {
            lines.push(user_in(&work, "業務"));
        }
        lines.push(user("後"));
        home.write(&id.0, &lines);
    }
    let reader = home.reader();
    let sessions: Vec<_> = ids.iter().map(|id| (id, Some("/w/app"))).collect();
    let expected: Vec<Visibility> = (0..ids.len())
        .map(|n| match n % 5 {
            0 => Visibility::Hidden,
            _ => Visibility::Recorded,
        })
        .collect();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert_eq!(reader.visibility(&sessions), expected));
        }
        let shown = reader.recent(epoch(), 100).unwrap();
        assert_eq!(shown.len(), ids.len() - ids.len().div_ceil(5));
    });
    assert_eq!(reader.scans.load(Ordering::Relaxed), ids.len());

    // 追記した記録だけを調べ直す。
    home.write(
        &ids[1].0,
        &[user(&long), user("後"), user_in(&work, "業務")],
    );
    assert_eq!(reader.visibility(&sessions)[1], Visibility::Hidden);
    assert_eq!(reader.scans.load(Ordering::Relaxed), ids.len() + 1);
}
