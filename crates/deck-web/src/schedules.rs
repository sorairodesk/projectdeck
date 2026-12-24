//! 企画の設定の「予定」（#843）の、欄の値と送る要求の組み立て、出す文。画面の部品は `view/schedules.rs`。
//!
//! 回の時刻（`YYYY-MM-DDTHH:MM`）はサービスの PC の時間帯のもので、ブラウザの時間帯に直さずに出す。
//! 予定に書いた時刻と同じ字で見えるようにするため。

use deck_api::{
    ProjectId, RepoRef, SCHEDULE_CHECK_SECS, SCHEDULE_CHECK_SECS_DEFAULT, Schedule, ScheduleCheck,
    ScheduleDay, ScheduleOutcome, ScheduleRun, ScheduleTest, ScheduleTestResult, ScheduleTrigger,
    SetScheduleRequest, percent_encode, schedule_paths,
};

/// 曜日と、その字。月曜から並べる。
pub const DAYS: [(ScheduleDay, &str); 7] = [
    (ScheduleDay::Mon, "月"),
    (ScheduleDay::Tue, "火"),
    (ScheduleDay::Wed, "水"),
    (ScheduleDay::Thu, "木"),
    (ScheduleDay::Fri, "金"),
    (ScheduleDay::Sat, "土"),
    (ScheduleDay::Sun, "日"),
];

/// 一覧を読むパス。
pub fn api_path(project: &ProjectId) -> String {
    format!(
        "{}?project={}",
        schedule_paths::SCHEDULES,
        percent_encode(&project.0)
    )
}

/// いつ動かすかの選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    Day,
    Week,
    Month,
    /// PR が開いたとき。
    Pr,
    /// ブランチの CI が赤くなったとき。
    Red,
}

impl Every {
    pub const ALL: [(Self, &str, &str); 5] = [
        (Self::Day, "day", "毎日"),
        (Self::Week, "week", "毎週"),
        (Self::Month, "month", "毎月"),
        (Self::Pr, "pr", "PR が開いたとき"),
        (Self::Red, "red", "ブランチの CI が赤くなったとき"),
    ];

    pub fn parse(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|(_, name, _)| *name == value)
            .map_or(Self::Week, |(every, _, _)| every)
    }

    pub fn value(self) -> &'static str {
        Self::ALL
            .into_iter()
            .find(|(every, _, _)| *every == self)
            .map_or("week", |(_, name, _)| name)
    }

    /// 時刻でなく、リポジトリの出来事で動く。
    pub fn is_event(self) -> bool {
        matches!(self, Self::Pr | Self::Red)
    }
}

/// 作る・直す欄の値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleForm {
    /// 直す予定の ID と、読んだときの番号。作るときは `None`。
    pub original: Option<(String, u64)>,
    pub name: String,
    pub enabled: bool,
    pub every: Every,
    /// 毎週の曜日。
    pub days: Vec<ScheduleDay>,
    /// 毎月の日。
    pub day: String,
    /// `HH:MM`。
    pub time: String,
    /// CI を見るブランチと、落ちても赤と数えない job の名前（読点かコンマか改行で区切る）。
    pub branch: String,
    pub ignore: String,
    pub title: String,
    pub body: String,
    pub repo: Option<RepoRef>,
    /// 空なら確かめずに、毎回 Track を作る。
    pub command: String,
    pub timeout: String,
    /// 作ったあと、bot に下調べを頼む。
    pub wake_bot: bool,
}

impl Default for ScheduleForm {
    fn default() -> Self {
        Self {
            original: None,
            name: String::new(),
            enabled: true,
            every: Every::Week,
            days: vec![ScheduleDay::Mon],
            day: "1".into(),
            time: "09:00".into(),
            branch: "main".into(),
            ignore: String::new(),
            title: String::new(),
            body: String::new(),
            repo: None,
            command: String::new(),
            timeout: SCHEDULE_CHECK_SECS_DEFAULT.to_string(),
            wake_bot: false,
        }
    }
}

impl ScheduleForm {
    /// 今ある予定を直す欄。
    pub fn edit(schedule: &Schedule) -> Self {
        let mut form = Self {
            original: Some((schedule.id.clone(), schedule.generation)),
            name: schedule.name.clone(),
            enabled: schedule.enabled,
            title: schedule.title.clone(),
            body: schedule.body.clone(),
            repo: schedule.repo.clone(),
            wake_bot: schedule.wake_bot,
            ..Self::default()
        };
        match &schedule.trigger {
            ScheduleTrigger::Daily { time } => {
                form.every = Every::Day;
                form.time.clone_from(time);
            }
            ScheduleTrigger::Weekly { days, time } => {
                form.days.clone_from(days);
                form.time.clone_from(time);
            }
            ScheduleTrigger::Monthly { day, time } => {
                form.every = Every::Month;
                form.day = day.to_string();
                form.time.clone_from(time);
            }
            ScheduleTrigger::PrOpened => form.every = Every::Pr,
            ScheduleTrigger::BranchRed { branch, ignore } => {
                form.every = Every::Red;
                form.branch.clone_from(branch);
                form.ignore = ignore.join("\n");
            }
        }
        if let Some(check) = &schedule.check {
            form.command.clone_from(&check.command);
            form.timeout = check.timeout_secs.to_string();
        }
        form
    }

    /// 曜日を選ぶ・外す。
    pub fn toggle_day(&mut self, day: ScheduleDay) {
        if self.days.contains(&day) {
            self.days.retain(|d| *d != day);
        } else {
            self.days.push(day);
        }
    }

    /// 送る要求。書き方が違えばそのわけ。長さなどの上限は、サービスが見て断る。
    pub fn request(&self, project: &ProjectId) -> Result<SetScheduleRequest, String> {
        if self.name.trim().is_empty() {
            return Err("予定の名前を書いてください".into());
        }
        if self.title.trim().is_empty() {
            return Err("作る Track の題を書いてください".into());
        }
        if self.every.is_event() && self.repo.is_none() {
            return Err("見るリポジトリを選んでください".into());
        }
        if !self.every.is_event() && self.time.is_empty() {
            return Err("時刻を選んでください".into());
        }
        let time = self.time.clone();
        let trigger = match self.every {
            Every::Day => ScheduleTrigger::Daily { time },
            Every::Week if self.days.is_empty() => return Err("曜日を選んでください".into()),
            Every::Week => ScheduleTrigger::Weekly {
                // 選んだ順ではなく、月曜からの順で送る。
                days: DAYS
                    .into_iter()
                    .filter(|(day, _)| self.days.contains(day))
                    .map(|(day, _)| day)
                    .collect(),
                time,
            },
            Every::Month => ScheduleTrigger::Monthly {
                day: (self.day.trim().parse().ok())
                    .filter(|day| (1..=31).contains(day))
                    .ok_or("日は 1〜31 で書いてください")?,
                time,
            },
            Every::Pr => ScheduleTrigger::PrOpened,
            Every::Red if self.branch.trim().is_empty() => {
                return Err("CI を見るブランチを書いてください".into());
            }
            Every::Red => ScheduleTrigger::BranchRed {
                branch: self.branch.trim().to_owned(),
                ignore: self
                    .ignore
                    .split(['\n', ',', '、'])
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(Into::into)
                    .collect(),
            },
        };
        let command = self.command.trim();
        let check = if command.is_empty() {
            None
        } else {
            let (least, most) = (SCHEDULE_CHECK_SECS.start(), SCHEDULE_CHECK_SECS.end());
            let timeout_secs = (self.timeout.trim().parse().ok())
                .filter(|secs| SCHEDULE_CHECK_SECS.contains(secs))
                .ok_or_else(|| format!("上限の時間は {least}〜{most} 秒で書いてください"))?;
            Some(ScheduleCheck {
                command: command.to_owned(),
                timeout_secs,
            })
        };
        let (id, generation) = self.original.clone().unzip();
        Ok(SetScheduleRequest {
            project: project.clone(),
            id,
            generation,
            name: self.name.clone(),
            enabled: self.enabled,
            trigger,
            title: self.title.clone(),
            body: self.body.clone(),
            repo: self.repo.clone(),
            check,
            wake_bot: self.wake_bot,
        })
    }
}

/// 何時に動くか。`毎週 月・木 09:00`。
pub fn when_text(trigger: &ScheduleTrigger) -> String {
    match trigger {
        ScheduleTrigger::Daily { time } => format!("毎日 {time}"),
        ScheduleTrigger::Weekly { days, time } => {
            let days: Vec<_> = DAYS
                .into_iter()
                .filter(|(day, _)| days.contains(day))
                .map(|(_, name)| name)
                .collect();
            format!("毎週 {} {time}", days.join("・"))
        }
        ScheduleTrigger::Monthly { day, time } => format!("毎月 {day}日 {time}"),
        ScheduleTrigger::PrOpened => "PR が開いたとき".into(),
        ScheduleTrigger::BranchRed { branch, .. } => format!("{branch} の CI が赤くなったとき"),
    }
}

/// 回の時刻（`2026-12-28T09:00`）を `12/28（月）09:00` にする。読めなければそのまま。
pub fn slot_text(slot: &str) -> String {
    let parts = || {
        let (date, time) = slot.split_once('T')?;
        let mut date = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
        let (year, month, day) = (date.next()??, date.next()??, date.next()??);
        (1..=12).contains(&month).then_some(())?;
        // 1970-01-01（木曜）からの日数で曜日を決める。年を3月始まりにして、うるう日を年の終わりに置く。
        let shifted = if month <= 2 { year - 1 } else { year };
        let leap_days = shifted.div_euclid(4) - shifted.div_euclid(100) + shifted.div_euclid(400);
        let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let days = shifted * 365 + leap_days + day_of_year - 719_468;
        let name = DAYS[(days + 3).rem_euclid(7) as usize].1;
        Some(format!("{month}/{day}（{name}）{time}"))
    };
    parts().unwrap_or_else(|| slot.to_owned())
}

/// 1回の終わり方。
fn outcome_text(outcome: ScheduleOutcome) -> &'static str {
    match outcome {
        ScheduleOutcome::Nothing => "何も出なかったので、作っていない",
        ScheduleOutcome::Made => "Track を作った",
        ScheduleOutcome::Skipped => "前の回の Track が終わっていないので、作っていない",
        ScheduleOutcome::Failed => "失敗",
        ScheduleOutcome::Cancelled => "途中で予定が変わったので、やめた",
    }
}

/// 記録の1行。`ended` は、回の時刻のない記録に出す、終わった時刻。
pub fn run_text(run: &ScheduleRun, ended: impl FnOnce() -> String) -> String {
    let slot = run.slot.as_deref().map_or_else(ended, slot_text);
    let mut text = format!("{slot}：{}", outcome_text(run.outcome));
    let mut extra = Vec::new();
    if run.merged > 1 {
        // 出来事で動いた回には、回の時刻がない。
        let unit = if run.slot.is_some() { "回分" } else { "件" };
        extra.push(format!("{} {unit}をまとめた", run.merged));
    }
    if run.asked_bot {
        extra.push("bot に下調べを頼んだ".into());
    }
    if let Some(secs) = run.check_secs {
        extra.push(format!("確かめに {secs} 秒"));
    }
    if !extra.is_empty() {
        text.push_str(&format!("（{}）", extra.join("、")));
    }
    text
}

/// 「試す」の結果の1行。
pub fn test_text(test: &ScheduleTest) -> String {
    let what = match test.result {
        ScheduleTestResult::Found => "何か出ました。予定の回なら Track を作ります",
        ScheduleTestResult::Nothing => "何も出ませんでした。予定の回なら Track を作りません",
        ScheduleTestResult::Failed => "失敗しました",
    };
    match &test.note {
        Some(note) => format!("{what}（{} 秒）：{note}", test.secs),
        None => format!("{what}（{} 秒）", test.secs),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn p() -> ProjectId {
        ProjectId("a b".into())
    }

    fn schedule(trigger: ScheduleTrigger) -> Schedule {
        Schedule {
            id: "s1".into(),
            generation: 3,
            name: "依存の更新".into(),
            enabled: false,
            trigger,
            title: "依存を上げる".into(),
            body: "上げて".into(),
            repo: Some(RepoRef {
                owner: "o".into(),
                name: "r".into(),
            }),
            check: Some(ScheduleCheck {
                command: "echo ある".into(),
                timeout_secs: 90,
            }),
            has_check: true,
            check_changed_at: None,
            wake_bot: true,
            next: None,
            waiting: None,
            running: false,
            last_track: None,
            runs: vec![],
        }
    }

    fn filled() -> ScheduleForm {
        ScheduleForm {
            name: "見回り".into(),
            title: "見回る".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_new_schedule_starts_weekly_on_monday_without_a_command() {
        let request = filled().request(&p()).unwrap();
        assert_eq!(when_text(&request.trigger), "毎週 月 09:00");
        assert_eq!((request.id, request.generation), (None, None));
        assert!(request.enabled && request.check.is_none() && !request.wake_bot);
        assert_eq!(api_path(&p()), "/v2/schedules?project=a%20b");
    }

    #[test]
    fn an_edit_sends_back_every_field_it_did_not_touch() {
        let triggers = [
            ScheduleTrigger::Daily {
                time: "07:30".into(),
            },
            ScheduleTrigger::Weekly {
                days: vec![ScheduleDay::Tue, ScheduleDay::Sun],
                time: "23:59".into(),
            },
            ScheduleTrigger::Monthly {
                day: 31,
                time: "00:00".into(),
            },
            ScheduleTrigger::PrOpened,
            ScheduleTrigger::BranchRed {
                branch: "release/1.0".into(),
                ignore: vec!["audit".into(), "unit tests".into()],
            },
        ];
        for trigger in triggers {
            let now = schedule(trigger.clone());
            let request = ScheduleForm::edit(&now).request(&p()).unwrap();
            assert_eq!(request.trigger, trigger);
            assert_eq!(request.id.as_deref(), Some("s1"));
            assert_eq!((request.generation, request.enabled), (Some(3), false));
            assert_eq!((request.repo, request.check), (now.repo, now.check));
            assert_eq!((request.title, request.body), (now.title, now.body));
            assert!(request.wake_bot);
        }
    }

    #[test]
    fn what_is_missing_is_told_before_sending() {
        let why = |change: fn(&mut ScheduleForm)| {
            let mut form = filled();
            change(&mut form);
            form.request(&p()).unwrap_err()
        };
        assert!(why(|f| f.name = " ".into()).contains("名前"));
        assert!(why(|f| f.title = String::new()).contains("題"));
        assert!(why(|f| f.time = String::new()).contains("時刻"));
        assert!(why(|f| f.toggle_day(ScheduleDay::Mon)).contains("曜日"));
        for day in ["0", "32", "x", ""] {
            let mut form = filled();
            (form.every, form.day) = (Every::Month, day.into());
            assert!(form.request(&p()).unwrap_err().contains("1〜31"));
        }
        for secs in ["4", "301", ""] {
            let mut form = filled();
            (form.command, form.timeout) = ("true".into(), secs.into());
            assert!(form.request(&p()).unwrap_err().contains("5〜300"));
        }
    }

    #[test]
    fn an_event_needs_a_repository_and_takes_job_names_however_they_are_split() {
        let mut form = filled();
        form.every = Every::Red;
        assert!(form.request(&p()).unwrap_err().contains("リポジトリ"));
        form.repo = schedule(ScheduleTrigger::PrOpened).repo;
        // 使わない欄は見ない。
        form.time = String::new();
        form.ignore = " audit、unit tests\n\ncoverage, ".into();
        let trigger = form.request(&p()).unwrap().trigger;
        let ignore = ["audit", "unit tests", "coverage"].map(Into::into).to_vec();
        let branch = "main".into();
        assert_eq!(trigger, ScheduleTrigger::BranchRed { branch, ignore });
        form.branch = " ".into();
        assert!(form.request(&p()).unwrap_err().contains("ブランチ"));
        form.every = Every::Pr;
        let trigger = form.request(&p()).unwrap().trigger;
        assert_eq!(trigger, ScheduleTrigger::PrOpened);
    }

    #[test]
    fn days_go_in_week_order_whatever_order_they_were_picked_in() {
        let mut form = filled();
        form.toggle_day(ScheduleDay::Sun);
        form.toggle_day(ScheduleDay::Wed);
        form.toggle_day(ScheduleDay::Mon);
        let request = form.request(&p()).unwrap();
        assert_eq!(when_text(&request.trigger), "毎週 水・日 09:00");
        for (every, value, _) in Every::ALL {
            assert_eq!((Every::parse(value), every.value()), (every, value));
        }
    }

    #[test]
    fn slots_show_the_day_of_the_week() {
        for (slot, text) in [
            ("2026-12-28T09:00", "12/28（月）09:00"),
            ("2027-01-01T00:05", "1/1（金）00:05"),
            ("2028-02-29T23:59", "2/29（火）23:59"),
            ("2028-03-01T09:00", "3/1（水）09:00"),
            ("1970-01-01T00:00", "1/1（木）00:00"),
            ("読めない", "読めない"),
            ("2026-13-01T09:00", "2026-13-01T09:00"),
        ] {
            assert_eq!(slot_text(slot), text);
        }
    }

    #[test]
    fn a_run_says_what_happened_and_how_many_turns_it_stands_for() {
        let mut run = ScheduleRun {
            at: Timestamp::from_unix_secs(0).unwrap(),
            slot: Some("2026-12-28T09:00".into()),
            merged: 1,
            outcome: ScheduleOutcome::Made,
            note: None,
            track: None,
            check_secs: None,
            asked_bot: false,
        };
        let text = |run: &ScheduleRun| run_text(run, || "終わり".into());
        assert_eq!(text(&run), "12/28（月）09:00：Track を作った");
        (run.merged, run.check_secs, run.slot) = (3, Some(2), None);
        run.asked_bot = true;
        assert_eq!(
            text(&run),
            "終わり：Track を作った（3 件をまとめた、bot に下調べを頼んだ、確かめに 2 秒）"
        );
    }
}
