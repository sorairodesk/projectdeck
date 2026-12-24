//! 版の切り替えで止めた作業の記録と、続きを頼む文（#1237）。
//!
//! 切り替えの前に、動いている作業を操作の切れ目で一時停止し（`deck-agent` の `pause.rs`）、切り替えたあとに
//! 続きを頼む。止まった時点で [`Paused`] を `interrupted.json` に書くので、途中でサービスが落ちても頼める。
//! ここは記録の足し合わせと文だけを持ち、いつ頼むかは `update_pause.rs` が決める。
//!
//! 裏の作業（コマンドとサブエージェント）は、切り替えると失われる。「止まった」と書くのは、終わったと確かめた
//! ものだけ（[`Lost::Stopped`]）。確かめずに書くと、Claude が同じものを二重に起こす。

use std::collections::BTreeSet;

use deck_agent::BackgroundTask;
use deck_api::{SessionId, Timestamp, TurnId};
use serde::{Deserialize, Serialize};

/// 記録に残す裏の作業の説明の長さと、1つの会話の件数。
const DESCRIPTION_CHARS: usize = 200;
const MAX_TASKS: usize = 20;

/// 続きの返事の前にプロセスが終わってよい回数。これだけ続いたら、頼むのをやめる。
const MAX_EXITS: u32 = 3;

/// 裏の作業がどうなったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Lost {
    /// 持っていたプロセスが生きていて、止めてもいない。
    No,
    /// 終わったと確かめた。
    Stopped,
    /// 持っていたプロセスはもうないが、裏の作業まで終わったかは確かめられない。
    Unknown,
}

/// 記録に残す裏の作業。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Task {
    pub id: String,
    pub kind: String,
    pub description: String,
    pub since: Option<Timestamp>,
    /// 持っていたプロセスを起こした、サービスの起動の番号。残っていないかを、ここから見る。
    pub boot: u64,
    pub lost: Lost,
}

impl Task {
    pub fn new(task: &BackgroundTask, boot: u64, lost: Lost) -> Self {
        Self {
            id: one_line(&task.id),
            kind: task.kind.clone(),
            // 途中で切ると秘密の形が分からなくなるので、伏せてから切る。
            description: one_line(&crate::redact::redacted(&task.description)),
            since: task.since,
            boot,
            lost,
        }
    }

    /// 一時停止の中断が止めた、裏のサブエージェント。
    pub fn stopped(task: &BackgroundTask, boot: u64) -> Self {
        Self::new(task, boot, Lost::Stopped)
    }

    fn line(&self) -> String {
        let kind = match self.kind.as_str() {
            "local_bash" => "コマンド",
            "local_agent" => "サブエージェント",
            _ => "裏の作業",
        };
        format!("- {kind} `{}`：「{}」", self.id, self.description)
    }
}

/// 改行と制御文字を落とし、囲みの記号を替えて、長さを切る。
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '「' | '」' | '`' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(DESCRIPTION_CHARS)
        .collect()
}

/// 止まり方。続きを頼む文を選ぶ。重なったときは、上のものほど優先する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PausedKind {
    /// Deck が発言を渡したターンの途中。
    Turn,
    /// 裏の作業の知らせなどで、CLI が自分で始めたターンの途中。
    OwnTurn,
    /// ターンの外で、裏の作業だけが動いていた。
    Background,
    /// 権限の確認か質問の答え待ち。
    Waiting,
}

/// 渡して、返事を待っている。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Asked {
    pub turn: Option<TurnId>,
    pub at: Timestamp,
}

/// 前に見たとき、続きを頼めなかったわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Blocked {
    /// 相手がターンの途中。
    Busy,
    /// 前のプロセスが残っている。
    Process,
    /// bot を停止している。
    BotStopped,
    /// 作業のリポジトリを保護している。
    RepoProtected,
    /// 止めた Track の再開を待っている。チェックポイントへ戻している途中。
    Held,
}

/// 版の切り替えで止めた会話1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Paused {
    pub session: SessionId,
    pub since: Timestamp,
    /// 止まった時の、サービスの起動の番号。今と違えば、更新（か再起動）が済んでいる。
    pub boot: u64,
    pub kind: PausedKind,
    /// Deck から続きを頼む。偽なら、次にこの会話へ渡る発言に知らせを添えるだけ。
    pub ask: bool,
    /// 途中で止めた操作の名前。
    #[serde(default)]
    pub open: Vec<String>,
    #[serde(default)]
    pub background: Vec<Task>,
    // ここから下はメモリだけに持つ。起動し直すと、最初から頼み直す。
    #[serde(skip)]
    pub asked: Option<Asked>,
    #[serde(skip)]
    pub blocked: Option<Blocked>,
    /// 返事の前にプロセスが終わった回数。
    #[serde(skip)]
    pub exits: u32,
    /// 前のプロセスが残っているのを最初に見た時刻。
    #[serde(skip)]
    pub process_seen: Option<Timestamp>,
    /// 枠切れで止まった会話なので、続けるかを枠切れの側に任せて `ask` を下げた（#1698）。
    #[serde(skip)]
    pub left_to_limit: bool,
}

impl Paused {
    pub fn new(session: SessionId, since: Timestamp, boot: u64, kind: PausedKind) -> Self {
        Self {
            session,
            since,
            boot,
            kind,
            ask: true,
            open: Vec::new(),
            background: Vec::new(),
            asked: None,
            blocked: None,
            exits: 0,
            process_seen: None,
            left_to_limit: false,
        }
    }

    /// 同じ会話の新しい記録を足す。`ask` は下げない（下げるのは [`Self::stopped_by_other`] だけ）。
    pub fn absorb(&mut self, new: Self) {
        self.boot = self.boot.min(new.boot);
        self.kind = self.kind.min(new.kind);
        self.ask |= new.ask;
        self.left_to_limit |= new.left_to_limit;
        self.open.extend(new.open);
        for task in new.background {
            self.add_task(task);
        }
        // 頼んだあとにまた止まったので、頼み直す。
        self.asked = None;
        self.blocked = None;
    }

    /// 裏の作業を足す。もう失ったと分かっているものは、書き直さない。
    fn add_task(&mut self, task: Task) {
        let full = self.background.len() >= MAX_TASKS;
        let same = |old: &&mut Task| old.id == task.id && old.since == task.since;
        match self.background.iter_mut().find(same) {
            Some(old) if old.lost == Lost::No => *old = task,
            Some(old) => {
                if task.lost == Lost::Stopped {
                    old.lost = Lost::Stopped;
                }
            }
            None if full => {}
            None => self.background.push(task),
        }
    }

    /// 動いている裏の作業の一覧を `now` に合わせる。先に終わったものを「止めた」と言わないため。
    pub fn refresh(&mut self, now: &[BackgroundTask], boot: u64) {
        self.background.retain(|task| task.lost != Lost::No);
        for task in now.iter().filter(|task| !task.ambient) {
            self.add_task(Task::new(task, boot, Lost::No));
        }
    }

    /// 持っていたプロセスがなくなった。`gone` は、その子孫が残っていないと確かめたか（前に終わったプロセスのことは
    /// 言えないので、もう失っていたものは変えない）。
    pub fn process_gone(&mut self, gone: bool) {
        let lost = if gone { Lost::Stopped } else { Lost::Unknown };
        for task in &mut self.background {
            if task.lost == Lost::No {
                task.lost = lost;
            }
        }
    }

    /// 起動 `boot` から後に残りがないと確かめた。その起動が持っていた裏の作業は止まっている。
    pub fn confirm_stopped(&mut self, boot: u64) {
        for task in &mut self.background {
            if task.lost == Lost::Unknown && task.boot == boot {
                task.lost = Lost::Stopped;
            }
        }
    }

    /// 止まったと確かめた裏の作業。
    pub fn stopped_tasks(&self) -> impl Iterator<Item = &Task> {
        self.lost(Lost::Stopped)
    }

    /// 止まったか確かめられていない裏の作業を持っていた起動。
    pub fn unconfirmed(&self) -> BTreeSet<u64> {
        self.lost(Lost::Unknown).map(|task| task.boot).collect()
    }

    /// 利用者か bot が止めた。続きは頼まない。
    pub fn stopped_by_other(&mut self) {
        self.ask = false;
        self.asked = None;
        self.left_to_limit = false;
    }

    /// 会話に伝えることか、まだ動いていて、あとで失うかもしれない裏の作業がある。
    pub fn worth_keeping(&self) -> bool {
        !self.open.is_empty() || !self.background.is_empty()
    }

    /// 続きを頼む相手がまだ決まっていない（渡しておらず、待たせているものもない）。
    pub fn waits(&self) -> bool {
        self.ask && self.asked.is_none() && self.blocked.is_none()
    }

    /// 返事の前にプロセスが終わったのを数える。もう頼まないなら `true`。
    pub fn exited(&mut self) -> bool {
        self.asked = None;
        self.exits += 1;
        self.exits >= MAX_EXITS
    }

    fn lost(&self, lost: Lost) -> impl Iterator<Item = &Task> {
        self.background.iter().filter(move |task| task.lost == lost)
    }

    /// 続きを頼む文。`updated` は、更新が済んでいるか（偽なら見送った）。頼むことがなければ `None`。
    pub fn text(&self, updated: bool) -> Option<String> {
        const WAIT: &str = "利用者の返事などを待っていたなら、何もせずにそのまま待ってください。";
        let mut lines = vec!["［Deck からの自動の知らせ］".to_string()];
        match self.kind {
            PausedKind::Turn => {
                lines.push(if updated {
                    "Deck の更新のため、作業を一時停止していました（利用者が止めたのではありません）。更新は終わったので、続きを進めてください。".into()
                } else {
                    "Deck の更新を見送ったので、一時停止を解きました（利用者が止めたのではありません）。続きを進めてください。".into()
                });
                lines.push("最後に終わった操作までの結果は残っています。".into());
            }
            PausedKind::OwnTurn => lines.push(format!(
                "裏の作業の結果を受けて動き始めたところを、Deck の更新のため一時停止しました。続きがあれば進めてください。{WAIT}"
            )),
            PausedKind::Background | PausedKind::Waiting => {
                if self.lost(Lost::Stopped).next().is_some() {
                    lines.push(format!(
                        "Deck の更新のため、裏で動いていた作業が止まりました。その結果を待っていたなら、状態を確かめて起こし直してください。{WAIT}"
                    ));
                } else if self.lost(Lost::Unknown).next().is_some() {
                    lines.push(
                        "Deck の更新のため、この会話を閉じました。裏で動いていた作業が止まったかは、確かめられていません。結果を待っていたなら、動いているかを先に確かめてください。返事などを待っていたなら、そのまま待ってください。".into(),
                    );
                } else {
                    return None;
                }
            }
        }
        self.push_losses(&mut lines);
        Some(lines.join("\n"))
    }

    /// `text` に、止めた操作と失った裏の作業の知らせを添える。発言を先に置く（画面は、頭の「Deck からの自動の
    /// 知らせ」で見分けるため）。伝えることがなければ、そのまま返す。
    pub fn attach(&self, text: &str) -> String {
        let mut lines = Vec::new();
        self.push_losses(&mut lines);
        if lines.is_empty() {
            return text.to_string();
        }
        let lead = match self.kind {
            PausedKind::Turn | PausedKind::OwnTurn => {
                "（ここから Deck の知らせ）更新のため作業を一時停止していました。"
            }
            PausedKind::Background | PausedKind::Waiting => {
                "（ここから Deck の知らせ）Deck の更新がありました。"
            }
        };
        format!("{text}\n\n{lead}\n{}", lines.join("\n"))
    }

    fn push_losses(&self, lines: &mut Vec<String>) {
        if !self.open.is_empty() {
            lines.push(format!(
                "途中で止めた操作：{}。どこまで済んだか確かめてから、必要ならやり直してください。",
                counted(&self.open)
            ));
        }
        let stopped: Vec<&Task> = self.lost(Lost::Stopped).collect();
        if !stopped.is_empty() {
            lines.push("止まった裏の作業（自動では再開しません）：".into());
            lines.extend(stopped.iter().map(|task| task.line()));
            let mut after = "出力と状態を確かめ、要るものだけ起こし直してください。".to_string();
            if stopped.iter().any(|task| task.kind == "local_agent") {
                after.push_str("サブエージェントは、同じ ID に続きを頼めることがあります。断られたら、新しく起こしてください。");
            }
            lines.push(after);
        }
        let unknown: Vec<&Task> = self.lost(Lost::Unknown).collect();
        if !unknown.is_empty() {
            lines.push("止まったか確かめられない裏の作業（まだ動いているかもしれません）：".into());
            lines.extend(unknown.iter().map(|task| task.line()));
            lines.push("CLI の知らせに停止とあっても、動いているかを先に確かめ、二重に起こさないでください。".into());
        }
    }
}

/// 「Bash 2件、Edit 1件」。
fn counted(names: &[String]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for name in names {
        let name = one_line(name);
        match counts.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(name, count)| format!("{name} {count}件"))
        .collect();
    parts.join("、")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    fn paused(kind: PausedKind) -> Paused {
        Paused::new(SessionId("s".into()), at(0), 3, kind)
    }

    fn task(id: &str, kind: &str, lost: Lost) -> Task {
        Task {
            id: id.into(),
            kind: kind.into(),
            description: format!("{id} をする"),
            since: Some(at(0)),
            boot: 3,
            lost,
        }
    }

    fn running(id: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            run_id: None,
            kind: "local_bash".into(),
            description: format!("{id} をする"),
            since: Some(at(0)),
            ambient: false,
        }
    }

    #[test]
    fn the_text_says_only_what_was_lost() {
        let mut entry = paused(PausedKind::Turn);
        let text = entry.text(true).unwrap();
        assert!(text.starts_with("［Deck からの自動の知らせ］\nDeck の更新のため、作業を一時停止"));
        assert!(text.ends_with("最後に終わった操作までの結果は残っています。"));
        assert!(entry.text(false).unwrap().contains("更新を見送った"));

        entry.open = vec!["Bash".into(), "Edit".into(), "Bash".into()];
        entry.background = vec![
            task("b1", "local_bash", Lost::No),
            task("b2", "local_bash", Lost::Unknown),
            task("g1", "local_agent", Lost::Stopped),
        ];
        let text = entry.text(true).unwrap();
        assert!(text.contains("途中で止めた操作：Bash 2件、Edit 1件。"));
        assert!(text.contains(
            "止まった裏の作業（自動では再開しません）：\n- サブエージェント `g1`：「g1 をする」\n"
        ));
        assert!(
            text.contains("（まだ動いているかもしれません）：\n- コマンド `b2`：「b2 をする」\n")
        );
        assert!(!text.contains("b1"), "動き続けているものは書かない");
    }

    #[test]
    fn work_that_only_had_background_tasks_is_told_what_is_known() {
        let mut entry = paused(PausedKind::Background);
        entry.background = vec![task("b1", "local_bash", Lost::No)];
        assert_eq!(entry.text(true), None, "失ったものがなければ、起こさない");
        entry.process_gone(false);
        let text = entry.text(true).unwrap();
        assert!(
            text.contains("止まったかは、確かめられていません") && !text.contains("止まりました")
        );
        // 後で終わったプロセスや、別の起動のことは、この作業が止まったあかしにならない。
        entry.process_gone(true);
        entry.confirm_stopped(2);
        assert_eq!(entry.unconfirmed(), [3].into());
        entry.confirm_stopped(3);
        let text = entry.text(true).unwrap();
        assert!(text.contains("裏で動いていた作業が止まりました"));
        assert!(!text.contains("まだ動いているかも"));
    }

    #[test]
    fn a_message_comes_first_and_is_left_alone_when_nothing_was_lost() {
        let mut entry = paused(PausedKind::Turn);
        assert_eq!(entry.attach("向きを変えて"), "向きを変えて");
        entry.open = vec!["Bash".into()];
        let text = entry.attach("向きを変えて");
        assert!(text.starts_with("向きを変えて\n\n（ここから Deck の知らせ）更新のため"));
        assert!(text.contains("Bash 1件") && !text.contains("続きを進めて"));
    }

    #[test]
    fn records_of_one_session_add_up() {
        let mut entry = paused(PausedKind::Background);
        entry.background = vec![task("g1", "local_agent", Lost::Stopped)];
        entry.asked = Some(Asked {
            turn: None,
            at: at(0),
        });
        let mut again = paused(PausedKind::Turn);
        again.boot = 5;
        again.ask = false;
        again.background = vec![
            task("g1", "local_agent", Lost::No),
            task("g2", "local_agent", Lost::Stopped),
        ];
        entry.absorb(again);
        assert_eq!(
            (entry.kind, entry.ask, entry.boot),
            (PausedKind::Turn, true, 3)
        );
        assert_eq!(entry.asked, None);
        let lost: Vec<_> = entry.background.iter().map(|t| (&*t.id, t.lost)).collect();
        assert_eq!(lost, [("g1", Lost::Stopped), ("g2", Lost::Stopped)]);

        // 一覧を取り直すと、先に終わったものは消え、失ったものは残る。
        entry.refresh(&[running("b1")], 3);
        entry.refresh(&[running("b2")], 3);
        let ids: Vec<_> = entry.background.iter().map(|t| &*t.id).collect();
        assert_eq!(ids, ["g1", "g2", "b2"]);
    }

    #[test]
    fn what_claude_wrote_stays_data() {
        let task = Task::new(
            &BackgroundTask {
                description: format!("a\n」`rm`\u{7}{}", "x".repeat(300)),
                ..running("b1")
            },
            3,
            Lost::Stopped,
        );
        assert_eq!(task.description.chars().count(), DESCRIPTION_CHARS);
        assert!(task.description.starts_with("a ''rm' x"));
    }
}
