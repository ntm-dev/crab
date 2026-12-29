//! When things start: a task of a workflow ([`TaskStart`]), and a whole workflow by itself
//! ([`Schedule`]). Nothing here waits: callers pass the time it is and start what is due.

use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, Datelike as _, Days, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike as _, Weekday};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) const MINUTE_MS: u64 = 60_000;

/// The longest a task can wait before it starts, in minutes: a week.
pub const MAX_WAIT_MINUTES: u32 = 7 * 24 * 60;

/// A time of day on the user's clock, to the minute, written `HH:MM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeOfDay(NaiveTime);

impl TimeOfDay {
    /// The time it is on the user's clock.
    pub fn now() -> Self {
        let now = chrono::Local::now().time();
        Self(now.with_second(0).and_then(|now| now.with_nanosecond(0)).unwrap_or(now))
    }

    /// Reads `9:05` or `09:05`.
    pub fn parse(text: &str) -> Option<Self> {
        let (hour, minute) = text.trim().split_once(':')?;
        let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if !(1..=2).contains(&hour.len()) || minute.len() != 2 || !digits(hour) || !digits(minute) {
            return None;
        }
        NaiveTime::from_hms_opt(hour.parse().ok()?, minute.parse().ok()?, 0).map(Self)
    }
}

impl std::fmt::Display for TimeOfDay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:02}:{:02}", self.0.hour(), self.0.minute())
    }
}

impl From<TimeOfDay> for String {
    fn from(time: TimeOfDay) -> Self {
        time.to_string()
    }
}

impl TryFrom<String> for TimeOfDay {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("`{text}` is not a time like 09:30"))
    }
}

/// When a task starts, once the tasks it waits for let it. Without one it starts right away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStart {
    /// This many minutes later. In a loop, each round waits again.
    AfterMinutes(u32),
    /// At the first such time since the run was started, or right away when it has passed.
    At(TimeOfDay),
}

impl TaskStart {
    /// When a task that may start at `ready` does start, in a run started at `run_started`; all in
    /// milliseconds since the Unix epoch.
    pub(crate) fn starts_at<Zone: TimeZone>(self, ready: u64, run_started: u64, zone: &Zone) -> u64 {
        match self {
            TaskStart::AfterMinutes(minutes) => ready.saturating_add(u64::from(minutes) * MINUTE_MS),
            TaskStart::At(time) => next_on(time, run_started, zone, |_| true).unwrap_or(ready),
        }
    }
}

/// `date` and `time` on the clock of `zone`, in milliseconds since the Unix epoch. A time the
/// clock shows twice is the first of them; one it skips is an hour later.
fn local_ms<Zone: TimeZone>(at: NaiveDateTime, zone: &Zone) -> Option<u64> {
    let found = zone.from_local_datetime(&at).earliest().or_else(|| {
        let later = at.checked_add_signed(chrono::Duration::hours(1))?;
        zone.from_local_datetime(&later).earliest()
    })?;
    u64::try_from(found.timestamp_millis()).ok()
}

/// The first `time`, not before the minute `from` is in, on a day that `counts`.
fn next_on<Zone: TimeZone>(
    time: TimeOfDay,
    from: u64,
    zone: &Zone,
    counts: impl Fn(Weekday) -> bool,
) -> Option<u64> {
    let from = from - from % MINUTE_MS;
    let first_day: NaiveDate = local(from, zone)?.date_naive();
    (0..=8)
        .filter_map(|days| first_day.checked_add_days(Days::new(days)))
        .filter(|day| counts(day.weekday()))
        .filter_map(|day| local_ms(day.and_time(time.0), zone))
        .find(|at| *at >= from)
}

/// The start of the minute after the one `now` is in.
fn next_minute(now: u64) -> u64 {
    now - now % MINUTE_MS + MINUTE_MS
}

fn local<Zone: TimeZone>(at: u64, zone: &Zone) -> Option<DateTime<Zone>> {
    zone.timestamp_millis_opt(i64::try_from(at).ok()?).single()
}

/// `at` on the user's clock: the time alone when it is on the day of `now`, else with its date.
pub fn clock_label(at: u64, now: u64) -> String {
    clock_label_in(at, now, &chrono::Local)
}

fn clock_label_in<Zone: TimeZone>(at: u64, now: u64, zone: &Zone) -> String {
    let (Some(at), Some(now)) = (local(at, zone), local(now, zone)) else {
        return String::new();
    };
    let at = at.naive_local();
    if at.date() == now.naive_local().date() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// When a workflow runs by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    Once(NaiveDateTime),
    Daily(TimeOfDay),
    /// Monday to Friday.
    Weekdays(TimeOfDay),
}

impl Repeat {
    /// Reads the date and time of [`Self::Once`]: `2026-12-31` and `09:30`.
    pub fn once(date: &str, time: TimeOfDay) -> Option<Self> {
        let date = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()?;
        Some(Self::Once(date.and_time(time.0)))
    }

    /// Today's date on the user's clock, as [`Self::once`] reads it.
    pub fn today() -> String {
        chrono::Local::now().format("%Y-%m-%d").to_string()
    }

    pub fn time(&self) -> TimeOfDay {
        match self {
            Repeat::Once(at) => TimeOfDay(at.time()),
            Repeat::Daily(time) | Repeat::Weekdays(time) => *time,
        }
    }

    /// The date of [`Self::Once`].
    pub fn date(&self) -> Option<String> {
        match self {
            Repeat::Once(at) => Some(at.format("%Y-%m-%d").to_string()),
            Repeat::Daily(_) | Repeat::Weekdays(_) => None,
        }
    }

    /// Whether no time to run is left at `now`, in milliseconds since the Unix epoch.
    pub fn is_over(&self, now: u64) -> bool {
        self.first_from(next_minute(now), &chrono::Local).is_none()
    }

    /// The first time to run that is not before the minute `from` is in.
    fn first_from<Zone: TimeZone>(&self, from: u64, zone: &Zone) -> Option<u64> {
        match self {
            Repeat::Once(at) => {
                local_ms(*at, zone).filter(|at| *at >= from - from % MINUTE_MS)
            }
            Repeat::Daily(time) => next_on(*time, from, zone, |_| true),
            Repeat::Weekdays(time) => next_on(*time, from, zone, |day| {
                !matches!(day, Weekday::Sat | Weekday::Sun)
            }),
        }
    }
}

/// How the last time a workflow was due went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Started,
    /// No Crab with the workflow's folders open was there to run it.
    Missed,
    /// It could not run then, and why.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastTime {
    /// When it was due, in milliseconds since the Unix epoch.
    pub at: u64,
    pub outcome: Outcome,
}

/// A workflow that runs by itself, in the project it was scheduled from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub repeat: Repeat,
    /// The folders of the project to run in. Diagrams belong to no project, so without them a
    /// run could change whichever one happens to be open.
    pub folders: Vec<PathBuf>,
    /// When it is due, in milliseconds since the Unix epoch. `None` once [`Repeat::Once`] is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastTime>,
}

/// How late a workflow may still start, for a computer that slept for a while. Later than this it
/// waits for its next time, so nobody finds it running at an odd hour.
pub const LATE_BY_MOST_MS: u64 = 60 * MINUTE_MS;

/// The schedules of all diagrams, by diagram id, in one file. Every Crab on the computer shares
/// it, so each change is made under a lock on a file beside it.
#[derive(Clone, Debug)]
pub struct ScheduleStore {
    path: PathBuf,
}

pub type Schedules = BTreeMap<String, Schedule>;

impl ScheduleStore {
    /// The store in `directory`, the one the diagrams are in.
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join(".schedules"),
        }
    }

    pub fn load(&self) -> Result<Schedules> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is damaged", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Schedules::new()),
            Err(error) => Err(error).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    fn update<R>(&self, change: impl FnOnce(&mut Schedules) -> Result<R>) -> Result<R> {
        let directory = self.path.parent().context("the path has no folder")?;
        std::fs::create_dir_all(directory)?;
        let lock = std::fs::File::create(directory.join(".schedules-lock"))?;
        // Let go of when `lock` is dropped.
        lock.lock()?;
        let mut schedules = self.load()?;
        let before = schedules.clone();
        let result = change(&mut schedules)?;
        if schedules != before {
            let temporary = directory.join(".schedules-tmp");
            std::fs::write(&temporary, serde_json::to_vec_pretty(&schedules)?)?;
            std::fs::rename(&temporary, &self.path)?;
        }
        Ok(result)
    }

    /// Runs diagram `id` at `repeat` in the project with `folders`, from `now` on. Refused for a
    /// time that has passed.
    pub fn set(&self, id: &str, repeat: Repeat, folders: Vec<PathBuf>, now: u64) -> Result<Schedule> {
        self.set_in(id, repeat, folders, now, &chrono::Local)
    }

    fn set_in<Zone: TimeZone>(
        &self,
        id: &str,
        repeat: Repeat,
        folders: Vec<PathBuf>,
        now: u64,
        zone: &Zone,
    ) -> Result<Schedule> {
        ensure!(!folders.is_empty(), "no folder is open to run it in");
        // Not in this very minute: saving a schedule must not start a run on the spot.
        let next = repeat.first_from(next_minute(now), zone);
        ensure!(next.is_some(), "that time has passed");
        self.update(|schedules| {
            let schedule = Schedule {
                repeat,
                folders,
                next,
                last: schedules.get(id).and_then(|earlier| earlier.last.clone()),
            };
            schedules.insert(id.to_string(), schedule.clone());
            Ok(schedule)
        })
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        if !self.path.exists() {
            return Ok(());
        }
        self.update(|schedules| {
            schedules.remove(id);
            Ok(())
        })
    }

    /// Takes the turn of diagram `id` that was due at `due`, for the caller to run it. Returns
    /// whether it got it: another Crab may have been first, or the schedule changed.
    pub fn claim(&self, id: &str, due: u64, now: u64) -> Result<bool> {
        self.end_turn(id, due, now, Outcome::Started, &chrono::Local)
    }

    /// Gives up the turns that are too late to run (see [`LATE_BY_MOST_MS`]), and says so in them.
    pub fn miss_late(&self, now: u64) -> Result<()> {
        self.miss_late_in(now, &chrono::Local)
    }

    fn miss_late_in<Zone: TimeZone>(&self, now: u64, zone: &Zone) -> Result<()> {
        for (id, schedule) in self.load()? {
            if let Some(due) = schedule.next.filter(|due| due + LATE_BY_MOST_MS < now) {
                self.end_turn(&id, due, now, Outcome::Missed, zone)?;
            }
        }
        Ok(())
    }

    fn end_turn<Zone: TimeZone>(
        &self,
        id: &str,
        due: u64,
        now: u64,
        outcome: Outcome,
        zone: &Zone,
    ) -> Result<bool> {
        self.update(|schedules| {
            let Some(schedule) = schedules
                .get_mut(id)
                .filter(|schedule| schedule.next == Some(due))
            else {
                return Ok(false);
            };
            // From the minute after: this one is taken, even when it starts within it.
            schedule.next = schedule.repeat.first_from(next_minute(now.max(due)), zone);
            schedule.last = Some(LastTime { at: due, outcome });
            Ok(true)
        })
    }

    /// Records that the turn due at `due`, already claimed, did not run after all, and why.
    pub fn refused(&self, id: &str, due: u64, why: String) -> Result<()> {
        self.update(|schedules| {
            if let Some(last) = schedules
                .get_mut(id)
                .and_then(|schedule| schedule.last.as_mut())
                .filter(|last| last.at == due)
            {
                last.outcome = Outcome::Refused(why);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    /// Seven hours ahead of UTC.
    fn zone() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn at(text: &str) -> u64 {
        let local = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap();
        local_ms(local, &zone()).unwrap()
    }

    fn time(text: &str) -> TimeOfDay {
        TimeOfDay::parse(text).unwrap()
    }

    #[test]
    fn times_are_read_as_hours_and_minutes() {
        assert_eq!(time("9:05").to_string(), "09:05");
        assert_eq!(time(" 23:59 ").to_string(), "23:59");
        for wrong in ["", "9", "9:5", "24:00", "12:60", "ab:cd", "+9:05", "009:05"] {
            assert_eq!(TimeOfDay::parse(wrong), None, "{wrong}");
        }
        assert!(serde_json::from_str::<TaskStart>(r#"{"at":"25:00"}"#).is_err());
        assert_eq!(
            serde_json::to_string(&TaskStart::At(time("9:05"))).unwrap(),
            r#"{"at":"09:05"}"#
        );
    }

    #[test]
    fn a_task_starts_at_the_first_such_time_since_the_run_began() {
        let start = TaskStart::At(time("09:00"));
        let starts = |ready: &str, run: &str| start.starts_at(at(ready), at(run), &zone());
        // Before it, and in its very minute.
        assert_eq!(starts("2026-12-28 08:10:00", "2026-12-28 08:00:00"), at("2026-12-28 09:00:00"));
        assert_eq!(starts("2026-12-28 09:00:30", "2026-12-28 09:00:02"), at("2026-12-28 09:00:00"));
        // It passed while the tasks before ran: already due, not a day later.
        assert_eq!(starts("2026-12-28 09:05:00", "2026-12-28 08:00:00"), at("2026-12-28 09:00:00"));
        // Across midnight.
        assert_eq!(starts("2026-12-28 23:30:00", "2026-12-28 23:00:00"), at("2026-12-29 09:00:00"));

        let later = TaskStart::AfterMinutes(90);
        assert_eq!(
            later.starts_at(at("2026-12-28 23:00:00"), at("2026-12-28 08:00:00"), &zone()),
            at("2026-12-29 00:30:00")
        );
    }

    #[test]
    fn repeats_find_their_next_day() {
        let next = |repeat: Repeat, from: &str| repeat.first_from(at(from), &zone());
        let daily = Repeat::Daily(time("09:00"));
        assert_eq!(next(daily, "2026-12-28 08:00:00"), Some(at("2026-12-28 09:00:00")));
        assert_eq!(next(daily, "2026-12-28 09:01:00"), Some(at("2026-12-29 09:00:00")));
        // 2027-01-01 is a Friday.
        let weekdays = Repeat::Weekdays(time("09:00"));
        assert_eq!(next(weekdays, "2027-01-01 10:00:00"), Some(at("2027-01-04 09:00:00")));
        let once = Repeat::once("2026-12-31", time("9:30")).unwrap();
        assert_eq!(next(once, "2026-12-28 08:00:00"), Some(at("2026-12-31 09:30:00")));
        assert_eq!(next(once, "2026-12-31 09:31:00"), None);
        assert_eq!(Repeat::once("2026-02-30", time("9:30")), None);
    }

    #[test]
    fn a_time_is_shown_with_its_date_only_on_another_day() {
        let now = at("2026-12-28 23:00:00");
        assert_eq!(clock_label_in(at("2026-12-28 23:30:00"), now, &zone()), "23:30");
        assert_eq!(clock_label_in(at("2026-12-29 00:30:00"), now, &zone()), "2026-12-29 00:30");
    }

    fn store() -> (tempfile::TempDir, ScheduleStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = ScheduleStore::new(directory.path());
        (directory, store)
    }

    #[test]
    fn one_of_two_crabs_gets_a_turn_and_the_next_day_follows() {
        let (_directory, first) = store();
        let second = first.clone();
        let folders = vec![PathBuf::from("/project")];
        let morning = at("2026-12-28 08:00:00");
        let due = at("2026-12-28 09:00:00");
        let daily = Repeat::Daily(time("09:00"));
        let schedule = first
            .set_in("one", daily, folders, morning, &zone())
            .unwrap();
        assert_eq!(schedule.next, Some(due));

        let now = due + 2_000;
        let take = |store: &ScheduleStore| {
            store.end_turn("one", due, now, Outcome::Started, &zone()).unwrap()
        };
        assert!(take(&first));
        assert!(!take(&second), "the turn is taken");
        let schedule = second.load().unwrap()["one"].clone();
        assert_eq!(schedule.next, Some(at("2026-12-29 09:00:00")));
        assert_eq!(schedule.last, Some(LastTime { at: due, outcome: Outcome::Started }));

        second.refused("one", due, "it still runs".into()).unwrap();
        let last = first.load().unwrap()["one"].last.clone().unwrap();
        assert_eq!(last.outcome, Outcome::Refused("it still runs".into()));

        first.remove("one").unwrap();
        assert!(second.load().unwrap().is_empty());
        assert!(!take(&second), "a removed schedule has no turn");
    }

    #[test]
    fn a_turn_that_is_too_late_is_missed_once_and_not_caught_up() {
        let (_directory, store) = store();
        let folders = vec![PathBuf::from("/project")];
        let set = |id: &str, repeat: Repeat| {
            store
                .set_in(id, repeat, folders.clone(), at("2026-12-28 08:00:00"), &zone())
                .unwrap()
        };
        set("daily", Repeat::Daily(time("09:00")));
        set("once", Repeat::once("2026-12-28", time("09:00")).unwrap());

        store.miss_late_in(at("2026-12-28 09:59:00"), &zone()).unwrap();
        assert!(store.load().unwrap()["daily"].last.is_none(), "not too late yet");

        store.miss_late_in(at("2026-12-30 12:00:00"), &zone()).unwrap();
        let schedules = store.load().unwrap();
        assert_eq!(schedules["daily"].next, Some(at("2026-12-31 09:00:00")));
        assert_eq!(schedules["daily"].last.as_ref().unwrap().outcome, Outcome::Missed);
        assert_eq!(schedules["once"].next, None);
    }

    #[test]
    fn saving_a_schedule_never_starts_a_run_in_the_same_minute() {
        let (_directory, store) = store();
        let daily = Repeat::Daily(time("09:00"));
        let set = |now: &str| {
            let folders = vec![PathBuf::from("/project")];
            store.set_in("one", daily, folders, at(now), &zone()).unwrap().next
        };
        let (today, tomorrow) = (at("2026-12-28 09:00:00"), at("2026-12-29 09:00:00"));
        assert_eq!(set("2026-12-28 09:00:20"), Some(tomorrow));

        // Saved again in the minute its turn was taken: that turn does not come back.
        assert_eq!(set("2026-12-28 08:59:50"), Some(today));
        assert!(store.end_turn("one", today, today + 2_000, Outcome::Started, &zone()).unwrap());
        assert_eq!(set("2026-12-28 09:00:30"), Some(tomorrow));
    }

    #[test]
    fn a_schedule_needs_a_folder_and_a_time_to_come() {
        let (_directory, store) = store();
        let now = at("2026-12-28 10:00:00");
        let daily = Repeat::Daily(time("09:00"));
        assert!(store.set_in("one", daily, Vec::new(), now, &zone()).is_err());
        let past = Repeat::once("2026-12-28", time("09:00")).unwrap();
        assert!(store.set_in("one", past, vec!["/project".into()], now, &zone()).is_err());
        assert!(store.load().unwrap().is_empty());
    }
}
