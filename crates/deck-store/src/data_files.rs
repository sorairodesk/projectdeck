//! SQLite の外にあるデータ（`<data_dir>` の下のファイル）の写し。
//!
//! 保存先（`deck.sqlite3`）は [`crate::backup_database`] で写す。ここでは、サービスを戻すのに要る
//! そのほかのファイルとフォルダを、時刻つきの新しいフォルダ `deck-files-<時刻>/` に写す。既存のものは
//! 上書きしない。
//!
//! サービスが動いていても写せる。ファイルは1つずつ写すので、全体で同じ時点の写しにはならない
//! （Idea などは置き換えで書くので、1つのファイルが書きかけになることはない）。

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::StoreError;
use crate::backup::{create_backup_dir, ensure_absent, now, stamp};

/// 写すもの。サービスを戻すのに要り、ほかから作り直せない。名前は deck-service が使う名前に合わせる
/// （`crates/deck-service/src/bin/deck-service.rs`・`service.rs`・`config.rs`・`service/cloud.rs`、
/// `crates/deck-api/src/vault.rs`）。
pub const DATA_FILES: &[&str] = &[
    // Idea（思いつき）の Markdown。
    "ideas",
    // 企画のアイコンの画像。
    "icons",
    // 節目の報告の本体（前の版の置き場所。今も読む）。
    "reports",
    // 報告のスレッドの投稿の本体。
    "thread-posts",
    // 会話に添えた画像。
    "attachments",
    // UI ピックの指示メモに添えた画像。
    "ui-picks",
    // 統括 bot の記憶と引き継ぎ。
    "coordinators",
    // Vault（企画ごとの書類）。正本は `<data_dir>/docs/<企画 ID>/` で、SMB はそれを見せているだけ。
    // 上書きした前の中身の `docs/.history/` も含めて写す。
    "docs",
    // 端末の設定。
    "devices.json",
    // クラウドの MCP の状態。
    "cloud.json",
    // Slack の読んだ位置。なくすと、読んだ投稿をもう一度知らせる。
    "slack-seen.json",
    // 実績の台帳（#247）。Track の決着ごとの実行役と結果。ターンの記録から作り直せない（決着した
    // 時点の結果とつないだ PR の状態を残す）。
    "run-outcomes.jsonl",
    // 作業の終わりの報告と、bot への知らせの文字数（#1224）。ほかから作り直せない。
    "worker-reports.jsonl",
    // 作業の失敗が続いた Track の、回数とわけと止めた印（#1052）。ほかから作り直せない。
    "track-attempts.json",
    // 利用枠が切れて止まった会話を、枠が戻ったら自動で続けるかの設定（#1223）。画面で変えたもの。
    "limit-resume.json",
    // 画面で保存した、役割ごとの既定のモデルと推論の強さ（#407）。なくすと設定ファイルの値に戻る。
    "role-models.json",
    // 企画ごとの、同時に動かす作業の上限（#484）。利用者が書くもので、ほかから作り直せない。
    "start-policy.json",
    // 始めるのを待っている作業の、わけと待ち始めた時刻と、利用者が決めた印（#484）。なくしても待ちは続くが、印は
    // 作り直せない。
    "start-waits.json",
    // 作業を始めた・待った・やめた記録（#484）。ほかから作り直せない。
    "start-log.jsonl",
    // 利用者に聞かずに行った、bot の書き込みの記録（#236）。ほかから作り直せない。
    "delegated-acts.jsonl",
    // Idea・Track に付けた計測の契約（#205）。ほかから作り直せない。
    "measurement-contracts.json",
    // 候補ごとの計測の結果と判定（#205）。計ったときの契約の写しつきで、ほかから作り直せない。
    "measurement-results.jsonl",
    // 答えたあとの「材料が足りなかった」の印と、`ask_user` を差し戻した記録（#226）。
    "attention-feedback.json",
    // Idea の一括の判定（#163）と、その費用。費用の台帳が読み、ほかから作り直せない。
    "idea-judgments.json",
    // Idea の確度のしきい値と、提案への利用者の答え（#203）。ほかから作り直せない。
    "idea-confidence.json",
    // main へ入れる前の材料（#252）。集めた時点の写しで、「作る」と答えたあとの PR を作るまでの続きも持つ。
    "release-candidates.json",
    // 検索の質の記録（#218）。探した語と開いたかの記録で、ほかから作り直せない。
    "search-log.jsonl",
    // 窓口（Duet・Muse など）のトークンの指紋と便り（`service/cloud/gateway.rs`、cloud.json の横）。
    // なくすと窓口のトークンが通らなくなり、作り直して渡し直すことになる。
    "gateway.json",
    // 窓口の出来事の控え（#646、`service/cloud/sessions.rs`、cloud.json の横）。状態の変化と送り手ごとの
    // 読んだ位置。なくすと窓口の read_events が取りこぼしを知らせて今から始め直す。
    "gateway-events.json",
    // 窓口から読んでよい企画と、だれがいつ変えたかの記録（#646、`service/cloud/reads.rs`、cloud.json の
    // 横）。利用者が決めたもので、ほかから作り直せない（なくすと、どの企画も窓口に中身を出さない側に戻る）。
    "gateway-reads.json",
    "gateway-answers.json",
    // MCP サーバーの一覧（#88）。画面で足したもので、ほかから作り直せない。
    "mcp-servers.json",
    // 決めた時刻に Track を作る予定と、その記録（#843）。画面で書いたもので、ほかから作り直せない。別の場所へ
    // 写した Deck では、画面で認めるまで動かない。
    "schedules.json",
    // 判断待ちの通知（ntfy）の、画面で変えた設定（#355）。
    "notifications.json",
    // おやすみモードの状態（#412）。なくすと今のモードと、夜の間に Deck が答えた判断待ちの記録
    // （朝のまとめに使う）が消える。
    "overnight.json",
    // PR の節目の知らせ済みの印と CI の直しの繰り返しの記録。なくすと同じ知らせをもう一度送る。
    "pr-notices.json",
    // 失敗の記録（#150）。ほかから作り直せない（今の失敗は書き直せるが、過去の分は消える）。
    "incidents.jsonl",
    // 週の振り返りの写し（#230）。前の週と照らすのに使い、その週の時点の記録なのでほかから作り直せない。
    "weekly-reviews.json",
    // レビューの当たり外れの記録（#249）。
    "review-findings.jsonl",
    // 独立レビューの費用の記録（#2832、`review-findings.jsonl` の横）。費用の台帳が読み、ほかから作り直せない。
    "review-costs.jsonl",
    // MCP の窓口で呼ばれた道具の履歴（#244）。後から辿るための記録。
    "mcp-calls.jsonl",
    // MCP の窓口の道具ごとの範囲（#244）。画面と判断待ちで書いたもので、ほかから作り直せない。
    "mcp-scopes.json",
    // 画面の表示時間の記録（#243）。版の切り替えで消えないようファイルに残している。
    "perf.jsonl",
    // 企画ごとの Claude のアカウントの、画面で選んだもの（#646）。ほかから作り直せない（なくすと
    // claude-accounts.json の対応に戻る）。
    "claude-account-choices.json",
    // 画面から足した企画（#419）。ほかから作り直せない（なくすと、その企画の Issue の取得が止まる）。
    "projects.json",
    // 判断の控え（#246）。判断が決まった時点の材料で、あとから作り直せない（材料は後で変わる）。
    "decision-packs.jsonl",
    // 端末を開いた・閉じた記録（#170）と、大きくなって横に回した前の分。あとから確かめるためのもので、
    // ほかから作り直せない。打った文字と出力は入っていない。
    "terminal-log.jsonl",
    "terminal-log.old.jsonl",
];

/// 写さないもの。どれも理由があって外す。ここにも [`DATA_FILES`] にもない名前は、知らないものとして
/// 知らせる（新しいデータの置き場所を足したときに、写し忘れに気づけるように）。
pub const NOT_COPIED: &[&str] = &[
    // 保存先。backup_database で Online Backup API を使って写す（ファイルのコピーでは WAL を取りこぼす）。
    "deck.sqlite3",
    // 写しの置き場所そのもの。
    "backups",
    // 整合性の監査で直す前に取る写し（#242 の④）。新しいものから数件だけ残す。
    "integrity-backups",
    // 会話・下書き・PR の見直し・前の版の判断の、使い捨ての claude の作業フォルダ。中身は会話の記録
    // （~/.claude/projects/）と保存先に残るので、なくしても作り直せる。
    "chat",
    "drafts",
    "reviews",
    "judges",
    // Claude Duet の窓口の作業フォルダと設定。起動のたびに設定から書き直す。
    "duet-gateway",
    "duet-gateway-settings.json",
    // Vault の検索の索引。docs のファイルだけから作り直す（壊れていても捨てて作り直す）。
    "vault-index.sqlite3",
    // 端末に入る SSH の鍵（devices の identity_file・known_hosts の置き場所）。鍵は写しに入れない。
    // なくしたら鍵を作り直して端末に登録し直す。
    "ssh",
    // Codex のフォルダ（#90）。認証が入るので写しに入れない。設定は起動のたびに書き直す。
    "codex-home",
    // Codex の写しの控えと、取り込む前の中身（#90）。写しから作った Deck（試しの Deck など）が、途中の取り込みを
    // 続けて本番の作業フォルダに書かないよう、写さない。
    "codex-results",
    // `deck-service --agent-check` の使い捨ての作業フォルダ。
    "agent-check",
    // Claude のアカウントの枠切れの記録（#683）。なくしても、全部使えるものとして始め、次の枠切れで
    // 書き直す。
    "claude-account-limits.json",
    // 利用枠が切れて止まり、枠が戻ったら続ける会話（#1223）。写しから作った Deck（試しの Deck など）が、元の Deck と
    // 同じ会話に続きを頼まないよう、写さない。なくしても、続けないだけになる。
    "limit-stops.json",
    // 判断待ちの最初の知らせを送り終えたかの覚え（#1850）。写しから作った Deck（試しの Deck など）が、元の Deck の
    // 送り残しを同じ携帯へ送らないよう、写さない。なくしても、そのとき開いている分を送り直さないだけになる。
    "attention-pushes.json",
    // 保存先に書く Service を1つにする排他（#773）。中身はなく、起動のたびに取り直す。
    "service.lock",
    // 会話の中の `gh` の名義の関門（#306）。起動のたびに置き直す。止めた記録は1分ほどで判断待ちになる。
    "gh-gate",
    // 作っているアプリの画面を開く道具（#1225）の設定。写しから作った Deck で、知らないうちにブラウザが
    // 動かないよう、写さない。
    "screen.json",
    // その起動ごとの MCP の設定（合言葉が入る）と、ブラウザの使い捨てのフォルダ。起動のときに片付ける。
    "mcp-launch",
    "screen-browsers",
    // bot が残した画面の写真。見るための控えで、撮り直せる。秘密が写っていることがあるので、写しに広げない。
    "screen-photos",
    // 端末のスイッチ（#170）。写しから作った Deck（試しの Deck など）で、知らないうちに端末が使える
    // ようにならないよう、写さない。戻したあとは画面で入れ直す。
    "terminal.json",
];

/// 名前が SQLite の横のファイルか、書きかけの一時フォルダか。
fn is_transient(name: &str) -> bool {
    name.starts_with("deck.sqlite3-")
        || name.starts_with("vault-index.sqlite3-")
        || name.starts_with(".deck-partial-")
}

/// DB の外のファイルの写し（[`backup_data_files`]）の結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataFilesReport {
    /// 作った写しのフォルダ。
    pub dir: PathBuf,
    /// 写したもの（[`DATA_FILES`] のうち、あったもの）。
    pub copied: Vec<String>,
    /// 写したファイルの数と大きさ。
    pub files: u64,
    pub bytes: u64,
    /// `data_dir` にあったが、写すものにも写さないものにも入っていない名前。写していない。
    pub unknown: Vec<String>,
    /// 写すもののうち、`data_dir` の直下で symlink だったもの（別のディスクを指す、など）。写していない。
    /// 指す先は別に守る。
    pub links: Vec<String>,
}

/// `data_dir` の下の、SQLite の外にあるデータ（[`DATA_FILES`]）を、`backup_dir` の新しいフォルダ
/// `deck-files-<時刻>/` に写す。
///
/// 一時フォルダに写し終えてから名前を付けるので、途中で失敗しても中途半端な写しは残らない
/// （途中で止まって残った一時フォルダ `.deck-partial-*` は [`crate::prune_backups`] が片付ける）。
/// 写しのフォルダと、新しく作る `backup_dir` は持ち主だけが読める（0700）。トークンなどを含むことがあるため。
/// 写したフォルダには持ち主の読み書きを足す（読むだけのフォルダでも、あとで片付けられるように）。
/// `data_dir` の直下の symlink は写さずに [`DataFilesReport::links`] で知らせる。その下の symlink は指す先を
/// たどらず symlink のまま写す。ソケットなどの特別なファイルは写さない。
pub fn backup_data_files(
    data_dir: &Path,
    backup_dir: &Path,
) -> Result<DataFilesReport, StoreError> {
    if !data_dir.join("deck.sqlite3").is_file() {
        return Err(StoreError::Conflict(format!(
            "Deck の data_dir ではない（deck.sqlite3 がない）: {}",
            data_dir.display()
        )));
    }
    create_backup_dir(backup_dir)?;
    let mut present = Vec::new();
    let mut links = Vec::new();
    for name in DATA_FILES {
        match fs::symlink_metadata(data_dir.join(name)) {
            Ok(meta) if meta.file_type().is_symlink() => links.push((*name).to_owned()),
            Ok(_) => present.push(*name),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    // 写しの置き場所が写すフォルダの中にあると、写しを写し続けることになる。
    let backup_real = backup_dir.canonicalize()?;
    for name in &present {
        if let Ok(source) = data_dir.join(name).canonicalize()
            && backup_real.starts_with(&source)
        {
            return Err(StoreError::Conflict(format!(
                "写しの置き場所が、写すフォルダの中にある: {}",
                backup_dir.display()
            )));
        }
    }

    let destination = backup_dir.join(format!("deck-files-{}", stamp(now()?)));
    ensure_absent(&destination)?;
    let work = tempfile::Builder::new()
        .prefix(".deck-partial-")
        .tempdir_in(backup_dir)?;
    let staged = work.path().join("files");
    fs::create_dir(&staged)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
    let mut report = DataFilesReport::default();
    for name in &present {
        if copy_entry(&data_dir.join(name), &staged.join(name), &mut report)? {
            report.copied.push((*name).to_owned());
        }
    }
    File::open(&staged)?.sync_all()?;
    // 写しのフォルダの名前は時刻つきで、直前に無いことを確かめている。rename は空のフォルダなら
    // 置き換えるが、中身のあるフォルダには失敗するので、写しを上書きすることはない。
    fs::rename(&staged, &destination)?;
    File::open(backup_dir)?.sync_all()?;
    report.dir = destination;

    let mut unknown = Vec::new();
    for entry in fs::read_dir(data_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !DATA_FILES.contains(&name.as_str())
            && !NOT_COPIED.contains(&name.as_str())
            && !is_transient(&name)
        {
            unknown.push(name);
        }
    }
    unknown.sort();
    report.unknown = unknown;
    report.links = links;
    Ok(report)
}

/// `source` を `target` に写す。写したら `true`。写している間にサービスが消したものは飛ばす。
fn copy_entry(
    source: &Path,
    target: &Path,
    report: &mut DataFilesReport,
) -> Result<bool, StoreError> {
    let meta = match fs::symlink_metadata(source) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let file_type = meta.file_type();
    let result = if file_type.is_symlink() {
        fs::read_link(source).and_then(|link| std::os::unix::fs::symlink(link, target))
    } else if file_type.is_dir() {
        fs::create_dir(target)?;
        let entries = match fs::read_dir(source) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::remove_dir(target)?;
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            copy_entry(&entry.path(), &target.join(entry.file_name()), report)?;
        }
        File::open(target)?.sync_all()?;
        // 読むだけのフォルダ（0555 など）をそのまま写すと、あとで片付けるときに中を消せない。
        fs::set_permissions(
            target,
            fs::Permissions::from_mode(meta.permissions().mode() | 0o700),
        )
    } else if file_type.is_file() {
        fs::copy(source, target).and_then(|bytes| {
            File::open(target)?.sync_all()?;
            report.files += 1;
            report.bytes += bytes;
            Ok(())
        })
    } else {
        // ソケット・FIFO・デバイスは写さない。
        return Ok(false);
    };
    match result {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::prune_backups;

    fn data_dir(root: &Path) -> PathBuf {
        let data = root.join("data");
        fs::create_dir_all(data.join("ideas/p")).unwrap();
        fs::create_dir_all(data.join("icons")).unwrap();
        fs::create_dir_all(data.join("chat/session")).unwrap();
        fs::create_dir_all(data.join("backups")).unwrap();
        fs::create_dir_all(data.join("docs/p")).unwrap();
        fs::create_dir_all(data.join("docs/.history/p")).unwrap();
        fs::create_dir_all(data.join("ssh")).unwrap();
        fs::write(data.join("deck.sqlite3"), "db").unwrap();
        fs::write(data.join("deck.sqlite3-wal"), "wal").unwrap();
        fs::write(data.join("ideas/p/1.md"), "思いつき").unwrap();
        fs::write(data.join("icons/a.png"), [1, 2, 3]).unwrap();
        fs::write(data.join("devices.json"), "{}").unwrap();
        fs::write(data.join("chat/session/log"), "x").unwrap();
        fs::write(data.join("docs/p/note.md"), "書類").unwrap();
        fs::write(data.join("docs/.history/p/note.md"), "前の書類").unwrap();
        fs::write(data.join("ssh/id_ed25519"), "鍵").unwrap();
        fs::write(data.join("backups/deck-20261201T000000Z.sqlite3"), "old").unwrap();
        fs::write(data.join("catalog.sqlite3"), "legacy").unwrap();
        fs::write(data.join("terminal.json"), "{}").unwrap();
        fs::write(data.join("terminal-log.jsonl"), "{}\n").unwrap();
        std::os::unix::fs::symlink("1.md", data.join("ideas/p/link.md")).unwrap();
        data
    }

    #[test]
    fn copies_only_the_data_the_service_needs_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let data = data_dir(root.path());
        let backups = root.path().join("backups");
        let report = backup_data_files(&data, &backups).unwrap();

        assert_eq!(
            report.copied,
            [
                "ideas",
                "icons",
                "docs",
                "devices.json",
                "terminal-log.jsonl"
            ]
        );
        assert_eq!(report.files, 6);
        assert_eq!(report.unknown, ["catalog.sqlite3"]);
        assert!(report.links.is_empty());
        let dir = &report.dir;
        assert!(
            dir.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("deck-files-")
        );
        assert_eq!(
            fs::read_to_string(dir.join("ideas/p/1.md")).unwrap(),
            "思いつき"
        );
        assert_eq!(fs::read(dir.join("icons/a.png")).unwrap(), [1, 2, 3]);
        // Vault は上書きした前の中身（.history）も写す。
        assert_eq!(
            fs::read_to_string(dir.join("docs/p/note.md")).unwrap(),
            "書類"
        );
        assert_eq!(
            fs::read_to_string(dir.join("docs/.history/p/note.md")).unwrap(),
            "前の書類"
        );
        assert_eq!(
            fs::read_link(dir.join("ideas/p/link.md")).unwrap(),
            Path::new("1.md")
        );
        // 端末のスイッチを写すと、写しから作った Deck で知らないうちに端末が使える。
        for skipped in [
            "deck.sqlite3",
            "deck.sqlite3-wal",
            "chat",
            "backups",
            "ssh",
            "terminal.json",
        ] {
            assert!(!dir.join(skipped).exists(), "{skipped}");
        }
        assert_eq!(
            fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // 新しく作った写しの置き場所も持ち主だけが読める。
        assert_eq!(
            fs::metadata(&backups).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // 元のファイルはそのまま。一時フォルダは残らない。
        assert_eq!(
            fs::read_to_string(data.join("ideas/p/1.md")).unwrap(),
            "思いつき"
        );
        let names: Vec<_> = fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");

        // 同じ名前の写しがあれば上書きしない。
        fs::remove_dir_all(dir).unwrap();
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("keep"), "前の写し").unwrap();
        let again = backup_data_files(&data, &backups);
        // 同じ秒なら断り、次の秒なら別の名前になる。どちらでも前の写しは残る。
        if let Ok(report) = &again {
            assert_ne!(&report.dir, dir);
        } else {
            assert!(matches!(again, Err(StoreError::Conflict(_))));
        }
        assert_eq!(fs::read_to_string(dir.join("keep")).unwrap(), "前の写し");
    }

    #[test]
    fn refuses_a_folder_that_is_not_a_data_dir_or_a_backup_inside_the_copy() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(
            backup_data_files(root.path(), &root.path().join("b")),
            Err(StoreError::Conflict(_))
        ));
        let data = data_dir(root.path());
        assert!(matches!(
            backup_data_files(&data, &data.join("ideas/backups")),
            Err(StoreError::Conflict(_))
        ));
    }

    #[test]
    fn a_symlink_directly_under_the_data_dir_is_reported_and_not_copied() {
        let root = tempfile::tempdir().unwrap();
        let data = data_dir(root.path());
        let elsewhere = root.path().join("other-disk/attachments");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("a.png"), [9]).unwrap();
        std::os::unix::fs::symlink(&elsewhere, data.join("attachments")).unwrap();
        // 写しの置き場所が symlink の指す先の中にあっても、写さないので断らない。
        let backups = elsewhere.join("backups");
        let report = backup_data_files(&data, &backups).unwrap();
        assert_eq!(report.links, ["attachments"]);
        assert!(!report.copied.contains(&"attachments".to_owned()));
        assert!(!report.unknown.contains(&"attachments".to_owned()));
        assert!(fs::symlink_metadata(report.dir.join("attachments")).is_err());
    }

    #[test]
    fn a_read_only_folder_is_copied_so_that_prune_can_remove_it() {
        let root = tempfile::tempdir().unwrap();
        let data = data_dir(root.path());
        let read_only = data.join("ideas/ro");
        fs::create_dir(&read_only).unwrap();
        fs::write(read_only.join("a.md"), "読むだけ").unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
        let backups = root.path().join("backups");
        let report = backup_data_files(&data, &backups).unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o755)).unwrap();
        let copied = report.dir.join("ideas/ro");
        assert_eq!(
            fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read_to_string(copied.join("a.md")).unwrap(), "読むだけ");

        // 新しい写しが2つあれば、古い方はフォルダごと消せる。
        let newer = backups.join("deck-files-29991231T000000Z");
        fs::create_dir(&newer).unwrap();
        let pruned = prune_backups(&backups, 1).unwrap();
        assert_eq!(pruned.removed, std::slice::from_ref(&report.dir));
        assert!(!report.dir.exists());
    }

    #[test]
    fn prune_removes_old_partial_copies_left_by_interrupted_runs() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
        let old_dir = dir.join(".deck-partial-abc");
        fs::create_dir_all(old_dir.join("files/ideas")).unwrap();
        fs::write(old_dir.join("files/ideas/1.md"), "x").unwrap();
        let old_file = dir.join(".deck-partial-drill-x");
        fs::write(&old_file, "x").unwrap();
        let fresh = dir.join(".deck-partial-new");
        fs::create_dir(&fresh).unwrap();
        // 形の違う隠しファイルは、古くても触らない。
        let other = dir.join(".staging");
        fs::create_dir(&other).unwrap();
        for path in [&old_dir, &old_file, &other] {
            File::open(path)
                .unwrap()
                .set_modified(two_hours_ago)
                .unwrap();
        }
        fs::write(dir.join("deck-20261201T000000Z.sqlite3"), "db").unwrap();

        let report = prune_backups(dir, 1).unwrap();
        assert_eq!(report.stale, [old_dir.clone(), old_file.clone()]);
        assert!(report.removed.is_empty());
        assert!(!old_dir.exists());
        assert!(!old_file.exists());
        assert!(fresh.exists());
        assert!(other.exists());
        assert!(dir.join("deck-20261201T000000Z.sqlite3").exists());
    }

    #[test]
    fn prune_keeps_the_newest_of_each_kind_and_leaves_other_files_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        for stamp in [
            "20261201T000000Z",
            "20261203T000000Z",
            "20261202T000000Z",
            "20261204T000000Z",
        ] {
            fs::write(dir.join(format!("deck-{stamp}.sqlite3")), stamp).unwrap();
            fs::create_dir(dir.join(format!("deck-files-{stamp}"))).unwrap();
            fs::write(dir.join(format!("deck-files-{stamp}/x")), stamp).unwrap();
        }
        // 移行の前の写しも、時刻で同じ並びに入る。
        fs::write(dir.join("deck-v3-20261202T120000Z.sqlite3"), "v3").unwrap();
        // 形の違う名前、symlink、サブフォルダ、SQLite の横のファイルには触らない。
        let others = [
            "deck-latest.sqlite3",
            "notes.txt",
            "deck-20261101T000000Z.sqlite3-wal",
            "daily/deck-20261101T000000Z.sqlite3",
        ];
        fs::create_dir(dir.join("daily")).unwrap();
        for other in others {
            fs::write(dir.join(other), "other").unwrap();
        }
        std::os::unix::fs::symlink(
            dir.join("deck-20261201T000000Z.sqlite3"),
            dir.join("deck-20261100T000000Z.sqlite3"),
        )
        .unwrap();

        assert!(matches!(
            prune_backups(dir, 0),
            Err(StoreError::Conflict(_))
        ));

        let report = prune_backups(dir, 2).unwrap();
        let names = |paths: &[PathBuf]| -> Vec<String> {
            paths
                .iter()
                .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names(&report.kept),
            [
                "deck-20261204T000000Z.sqlite3",
                "deck-20261203T000000Z.sqlite3",
                "deck-files-20261204T000000Z",
                "deck-files-20261203T000000Z",
            ]
        );
        assert_eq!(
            names(&report.removed),
            [
                "deck-v3-20261202T120000Z.sqlite3",
                "deck-20261202T000000Z.sqlite3",
                "deck-20261201T000000Z.sqlite3",
                "deck-files-20261202T000000Z",
                "deck-files-20261201T000000Z",
            ]
        );
        for removed in &report.removed {
            assert!(!removed.exists());
        }
        for kept in &report.kept {
            assert!(kept.exists());
        }
        for other in others {
            assert_eq!(fs::read_to_string(dir.join(other)).unwrap(), "other");
        }
        // symlink は数えず、消さない（指す先が消えて壊れた symlink として残る）。
        assert!(
            fs::symlink_metadata(dir.join("deck-20261100T000000Z.sqlite3"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // もう一度片付けても、残した分は消えない。
        assert!(prune_backups(dir, 2).unwrap().removed.is_empty());
    }
}
