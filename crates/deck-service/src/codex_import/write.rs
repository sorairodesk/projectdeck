//! 取り込みの計画を残して、作業フォルダへ書く。
//!
//! 途中で落ちたら、計画は「書いている」のまま残る。[`resume`] は、今の姿が前のままなら書き、後の姿なら済みとし、
//! どちらでもないものが1つでもあれば、何も足さずに止める。
//!
//! 残るもの：今の姿を確かめてから名前を変えるまでの短い間に、ほかのプログラムがそのファイルを書くと、上書きする。

use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read};

use super::*;
use crate::service::doc_files::{DocDir, open_dir_beneath};

const PLAN_FILE: &str = "plan.json";

/// 取り込みの様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// 書く先の作業フォルダ。
    pub worktree: PathBuf,
    /// 書いている差分の版。
    pub version: String,
    pub files: Vec<String>,
    pub state: State,
}

/// 会話ごとの、取り込みの様子か、分からなかったわけ。
pub type Imports = Vec<(SessionId, Result<Import, ImportError>)>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// 書いている途中か、書いている途中で落ちた。
    Writing,
    Done,
    /// 途中まで書いて止まった。わけをなくしてから [`resume`] すれば、続きから書く。
    Stopped(Halt),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Halt {
    /// 書く前の姿でも、書いた後の姿でもない。
    Changed(Vec<String>),
    Failed(String),
}

impl fmt::Display for Halt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed(paths) => write!(
                f,
                "取り込んでいる途中で、作業フォルダのファイルが変わった: {}",
                listed(paths)
            ),
            Self::Failed(why) => write!(f, "取り込みを途中まで書いて止まった: {why}"),
        }
    }
}

impl From<ImportError> for Halt {
    fn from(error: ImportError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// 道のりを、フォルダ（一番上なら空）と名前に分ける。
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// `plan.json` の中身。
#[derive(Clone, Serialize, Deserialize)]
struct Plan {
    /// 計画を立てた Deck。
    mark: String,
    worktree: PathBuf,
    version: String,
    steps: Vec<Step>,
    state: State,
}

/// ファイル1つの、書く前と書いた後の姿。
#[derive(Clone, Serialize, Deserialize)]
struct Step {
    path: String,
    before: Option<Kind>,
    after: Option<Kind>,
}

impl Plan {
    /// `n` 番目の中身を、名前を変える前に置く名前。落ちた後に消せるように、計画から決まるものにする。
    fn temp(&self, n: usize) -> String {
        format!(
            ".deck-import-{}-{n}.tmp",
            self.version.get(..12).unwrap_or(&self.version)
        )
    }

    fn import(self) -> Import {
        Import {
            worktree: self.worktree,
            version: self.version,
            files: self.steps.into_iter().map(|step| step.path).collect(),
            state: self.state,
        }
    }

    fn reader(&self) -> Result<Reader, ImportError> {
        let root = Root::at(&self.worktree).map_err(failed(&self.worktree))?;
        Ok(Reader::new(root, &Limits::default()))
    }

    /// 作業フォルダの中のフォルダ（空なら一番上）を開く。`create` なら、ないものを作る。
    fn folder(&self, folder: &str, create: bool) -> Result<DocDir, ImportError> {
        // 作業フォルダそのものは作らない。
        Root::at(&self.worktree).map_err(failed(&self.worktree))?;
        let parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
        open_dir_beneath(&self.worktree, &parts, &visible(folder, &[]), create)
            .map_err(|error| ImportError::Failed(error.message))
    }
}

fn plan_file(copies: &CodexCopies, session: &SessionId) -> Result<PathBuf, ImportError> {
    Ok(copies.record(session)?.join(PLAN_FILE))
}

/// 書き始めた取り込みの様子。書き始めていなければ `None`。
pub fn progress(copies: &CodexCopies, session: &SessionId) -> Result<Option<Import>, ImportError> {
    let plan: Option<Plan> = load(&plan_file(copies, session)?)?;
    Ok(plan.map(Plan::import))
}

/// 「書いている」のまま残った取り込み。計画を読めない会話は、わけを返す。
pub fn unfinished(copies: &CodexCopies) -> Result<Imports, ImportError> {
    let mut left = Vec::new();
    for session in copies.leftovers()?.records {
        match own_plan(copies, &session) {
            Ok(Some(plan)) if plan.state == State::Writing => {
                left.push((session, Ok(plan.import())));
            }
            Ok(_) => {}
            Err(error) => left.push((session, Err(error))),
        }
    }
    Ok(left)
}

fn own_plan(copies: &CodexCopies, session: &SessionId) -> Result<Option<Plan>, ImportError> {
    let plan: Option<Plan> = load(&plan_file(copies, session)?)?;
    match plan {
        // `data_dir` を写して作った別の Deck が、元の作業フォルダに書かないように。
        Some(plan) if plan.mark != copies.mark() => Err(ImportError::OtherDeck),
        plan => Ok(plan),
    }
}

/// [`look`] で見せた変更を、作業フォルダ `worktree` に書く。`version` は見せたものの版、`picked` は [`Sort::Marked`] の
/// うち利用者が選んだもの。[`Sort::Plain`] は全部書く。
///
/// `Err` なら、作業フォルダは元のまま。書き始めた後に止まったら `Ok` で返し、[`Import::state`] にわけを入れる。
pub fn write(
    copies: &CodexCopies,
    session: &SessionId,
    worktree: &Path,
    version: &str,
    picked: &BTreeSet<String>,
) -> Result<Import, ImportError> {
    if progress(copies, session)?.is_some() {
        return Err(ImportError::Started);
    }
    let look = looked(copies, session)?.ok_or(ImportError::NotLooked)?;
    if look.version != version {
        return Err(ImportError::Stale);
    }
    if !look.seen.unread.is_empty() {
        return Err(ImportError::Unread(look.seen.unread));
    }
    let mut picks = picked.clone();
    let mut steps = Vec::new();
    for change in look.seen.changes {
        let wanted = match change.sort {
            Sort::Plain => true,
            Sort::Marked(_) => picks.remove(&change.path),
            Sort::Refused(_) => false,
        };
        if wanted {
            steps.push(Step {
                path: change.path,
                before: change.before,
                after: change.after,
            });
        }
    }
    if let Some(path) = picks.pop_first() {
        return Err(ImportError::NotOffered(path));
    }
    if steps.is_empty() {
        return Err(ImportError::Nothing);
    }
    let mut plan = Plan {
        mark: copies.mark().into(),
        worktree: worktree.into(),
        version: look.version,
        steps,
        state: State::Writing,
    };
    let mut reader = plan.reader()?;
    let mut changed = Vec::new();
    for step in &plan.steps {
        if reader.present(&step.path)? != step.before {
            changed.push(step.path.clone());
        }
    }
    if !changed.is_empty() {
        return Err(ImportError::Conflict(changed));
    }

    let (stash, file) = (
        Stash(copies.record(session)?.join(AFTER_DIR)),
        plan_file(copies, session)?,
    );
    let all: Vec<usize> = (0..plan.steps.len()).collect();
    // 計画の書き込みは、名前を変えた後の同期で失敗することもある。
    if let Err(error) = save(&file, &plan).and_then(|()| place_all(&plan, &all, &stash)) {
        return withdraw(plan, &file, error);
    }
    let done = rename_all(&plan, &all);
    Ok(finish(&mut plan, done, &file))
}

/// まだ何も変えていない計画をやめる。計画を消せなければ、`Err` にすると、次の起動が黙って続けてしまうので、止まった
/// ことにする。
fn withdraw(mut plan: Plan, file: &Path, error: ImportError) -> Result<Import, ImportError> {
    clear_temps(&plan);
    let removed = match fs::remove_file(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    };
    let folder = file.parent().unwrap_or(file);
    match removed.and_then(|()| fs::File::open(folder)?.sync_all()) {
        Ok(()) => Err(error),
        Err(_) => Ok(finish(&mut plan, Err(error.into()), file)),
    }
}

/// 捨てた取り込みの、書き終えていない計画を消す。書いた分は作業フォルダに残す。
pub fn abandon(copies: &CodexCopies, session: &SessionId) -> Result<(), ImportError> {
    let Some(plan) = own_plan(copies, session)? else {
        return Ok(());
    };
    if plan.state == State::Done {
        return Ok(());
    }
    clear_temps(&plan);
    let file = plan_file(copies, session)?;
    fs::remove_file(&file).map_err(failed(&file))
}

/// 途中で落ちたか止まった取り込みを、続ける。もう済んでいれば、そのまま返す。
pub fn resume(copies: &CodexCopies, session: &SessionId) -> Result<Import, ImportError> {
    let mut plan = own_plan(copies, session)?.ok_or(ImportError::NotLooked)?;
    if plan.state == State::Done {
        return Ok(plan.import());
    }
    let (stash, file) = (
        Stash(copies.record(session)?.join(AFTER_DIR)),
        plan_file(copies, session)?,
    );
    clear_temps(&plan);
    let done = match left_to_write(&plan) {
        Ok(left) => {
            if plan.state != State::Writing {
                plan.state = State::Writing;
                save(&file, &plan)?;
            }
            place_all(&plan, &left, &stash)
                .map_err(Halt::from)
                .and_then(|()| rename_all(&plan, &left))
        }
        Err(halt) => Err(halt),
    };
    Ok(finish(&mut plan, done, &file))
}

fn finish(plan: &mut Plan, done: Result<(), Halt>, file: &Path) -> Import {
    plan.state = match done {
        Ok(()) => State::Done,
        Err(halt) => {
            clear_temps(plan);
            State::Stopped(halt)
        }
    };
    // 記録できなければ「書いている」のまま残り、次の起動が続ける。ファイルはもう変わっているので、`Err` にはしない。
    if let Err(error) = save(file, plan) {
        plan.state = State::Stopped(error.into());
    }
    plan.clone().import()
}

/// まだ書いていないものの番号。
fn left_to_write(plan: &Plan) -> Result<Vec<usize>, Halt> {
    let mut reader = plan.reader()?;
    let (mut left, mut odd) = (Vec::new(), Vec::new());
    for (n, step) in plan.steps.iter().enumerate() {
        let now = reader.present(&step.path).map_err(ImportError::from)?;
        if now == step.before {
            left.push(n);
        } else if now != step.after {
            odd.push(step.path.clone());
        }
    }
    match odd.is_empty() {
        true => Ok(left),
        false => Err(Halt::Changed(odd)),
    }
}

/// 中身を全部、書く先と同じフォルダに仮の名前で置く。ディスクが足りない、中身が壊れている、などは、ここで分かる。
fn place_all(plan: &Plan, steps: &[usize], stash: &Stash) -> Result<(), ImportError> {
    let held = Root::at(&stash.0).map_err(failed(&stash.0))?;
    for n in steps {
        let Step { path, after, .. } = &plan.steps[*n];
        let Some(Kind::File { exec, sha256, .. }) = after else {
            continue;
        };
        let broken = || ImportError::Broken(path.clone());
        let (from, _) = held.open_file(sha256).ok_or_else(broken)?;
        let mut from = Hashed {
            from,
            hasher: Sha256::new(),
        };
        plan.folder(split(path).0, true)?
            .create_from(&plan.temp(*n), &mut from, *exec)
            .map_err(failed(Path::new(path)))?;
        if hex(&from.hasher.finalize()) != *sha256 {
            return Err(broken());
        }
    }
    Ok(())
}

/// 読みながらハッシュを取る。
struct Hashed {
    from: fs::File,
    hasher: Sha256,
}

impl Read for Hashed {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.from.read(out)?;
        self.hasher.update(&out[..read]);
        Ok(read)
    }
}

/// 置いた中身の名前を変え、消すものを消す。
fn rename_all(plan: &Plan, steps: &[usize]) -> Result<(), Halt> {
    let mut touched: BTreeSet<&str> = BTreeSet::from([""]);
    for n in steps {
        let step = &plan.steps[*n];
        let now = plan.reader()?.present(&step.path);
        if now.map_err(ImportError::from)? != step.before {
            return Err(Halt::Changed(vec![step.path.clone()]));
        }
        apply(plan, *n)?;
        touched.extend(folders_of(&step.path));
    }
    for folder in touched {
        // 空になって消したフォルダは、開けない。
        if let Ok(dir) = plan.folder(folder, false) {
            dir.sync().map_err(failed(Path::new(folder)))?;
        }
    }
    Ok(())
}

fn apply(plan: &Plan, n: usize) -> Result<(), ImportError> {
    let Step {
        path,
        before,
        after,
    } = &plan.steps[n];
    let (folder, name) = split(path);
    let dir = plan.folder(folder, false)?;
    let temp = plan.temp(n);
    let done = match (before, after) {
        (_, None) => dir.remove(name),
        // なかったものは、その間にできたものを上書きしない。
        (None, Some(_)) => dir.link_new(&temp, name).and_then(|()| dir.remove(&temp)),
        (Some(_), Some(_)) => dir.replace(&temp, name),
    };
    done.map_err(failed(Path::new(path)))?;
    if after.is_none() {
        remove_empty(plan, path);
    }
    Ok(())
}

/// `path` の途中の、空のフォルダを消す（`git` と同じ）。
fn remove_empty(plan: &Plan, path: &str) {
    let mut folder = split(path).0;
    while !folder.is_empty() {
        let (parent, name) = split(folder);
        let removed = plan
            .folder(parent, false)
            .map(|dir| dir.remove_folder(name));
        if !matches!(removed, Ok(Ok(()))) {
            return;
        }
        folder = parent;
    }
}

/// 仮の名前で置いたものを消す。消せなくても、取り込みの結果は変わらない。
fn clear_temps(plan: &Plan) {
    for (n, step) in plan.steps.iter().enumerate() {
        if step.after.is_none() {
            continue;
        }
        let Ok(dir) = plan.folder(split(&step.path).0, false) else {
            continue;
        };
        match dir.remove(&plan.temp(n)) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                eprintln!(
                    "deck-service: {} に置いた仮のファイルを消せない: {error}",
                    visible(&step.path, &[])
                );
            }
            _ => remove_empty(plan, &step.path),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn kind(text: &str) -> Kind {
        Kind::File {
            exec: false,
            bytes: text.len() as u64,
            sha256: hex(&Sha256::digest(text)),
        }
    }

    /// やめた計画は残さない。消せなければ、`Err` とは言わない（次の起動が続けるので）。
    #[test]
    fn a_plan_that_cannot_be_removed_is_not_called_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let plan = || Plan {
            mark: String::new(),
            worktree: dir.path().into(),
            version: "0".repeat(64),
            steps: Vec::new(),
            state: State::Writing,
        };
        let why = || ImportError::Failed("x".into());
        let file = dir.path().join(PLAN_FILE);
        save(&file, &plan()).unwrap();
        assert!(matches!(
            withdraw(plan(), &file, why()),
            Err(ImportError::Failed(_))
        ));
        assert!(!file.exists());
        assert!(withdraw(plan(), &file, why()).is_err());

        fs::create_dir(&file).unwrap();
        let stopped = withdraw(plan(), &file, why()).unwrap();
        assert!(matches!(stopped.state, State::Stopped(_)));

        let error = plan().folder("in\u{202e}", false).err().unwrap();
        assert!(!error.to_string().contains('\u{202e}'), "{error}");
    }

    /// 比べ終わった後に作業フォルダを替えられても、外へ書かず、別の中身を上書きしない。
    #[test]
    fn a_change_after_the_comparison_is_caught() {
        let dir = tempfile::tempdir().unwrap();
        let (worktree, outside) = (dir.path().join("w"), dir.path().join("o"));
        let stash = Stash(dir.path().join("after"));
        for dir in [&worktree, &outside, &stash.0] {
            fs::create_dir(dir).unwrap();
        }
        fs::write(stash.place(&hex(&Sha256::digest("new"))), "new").unwrap();
        fs::write(worktree.join("a"), "old").unwrap();
        let step = |path: &str, before: Option<Kind>| Step {
            path: path.into(),
            before,
            after: Some(kind("new")),
        };
        let plan = Plan {
            mark: String::new(),
            worktree: worktree.clone(),
            version: "0".repeat(64),
            steps: vec![step("a", Some(kind("old"))), step("in/b", None)],
            state: State::Writing,
        };
        place_all(&plan, &[0, 1], &stash).unwrap();
        fs::write(worktree.join("a"), "mine").unwrap();
        let halted = rename_all(&plan, &[0, 1]).unwrap_err();
        assert_eq!(halted, Halt::Changed(vec!["a".into()]));
        assert_eq!(fs::read(worktree.join("a")).unwrap(), b"mine");

        // 新しいファイルは、確かめた後にできたものを上書きしない。
        fs::write(worktree.join("in/b"), "mine").unwrap();
        assert!(apply(&plan, 1).is_err());
        assert_eq!(fs::read(worktree.join("in/b")).unwrap(), b"mine");

        fs::remove_dir_all(worktree.join("in")).unwrap();
        symlink(&outside, worktree.join("in")).unwrap();
        assert!(place_all(&plan, &[1], &stash).is_err());
        assert!(apply(&plan, 1).is_err());
        clear_temps(&plan);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&worktree).unwrap().count(), 2);
    }
}
