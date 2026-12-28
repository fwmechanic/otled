//! Time tags, which SKPlus knows nothing of: a word in a headline's text that
//! begins with `@` and says when the headline matters. `@261209` is a day
//! (December 9, 2026: the year has its last two digits), `@261209_1500` that
//! day from 3 pm on, `@<261209` a deadline (all the time before that day),
//! `@>261209` the time from that day on, `@bh` business hours, `@spring` a
//! season, and `@!` marks the headline done, with the day if it says one
//! (`@!261209`). Nothing of it is in the file but the words themselves.
//!
//! A filter (`Filter`) asks the tags which headlines matter: now, today,
//! this week, which are overdue and which were done this week.

use crate::versions;
use std::ops::Range;
use std::time::SystemTime;

const DAY_SECONDS: i64 = 86_400;

/// A day of the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    /// The day of that year, month and day of the month, if the calendar has
    /// it.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Day> {
        let it = Day { year, month, day };
        let real = (1..=12).contains(&month) && day >= 1 && Day::from_count(it.count()) == it;
        real.then_some(it)
    }

    /// How many days it is after January 1, 1970.
    pub fn count(self) -> i64 {
        // The year begins in March here, so that a leap day is its last.
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
        let month = (i64::from(self.month) + 9) % 12;
        let of_year = (153 * month + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
    }

    /// The day that is so many days after January 1, 1970.
    pub fn from_count(count: i64) -> Day {
        let days = count + 719_468;
        let (era, of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
        let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month + 2) / 5 + 1;
        let month = if month < 10 { month + 3 } else { month - 9 };
        Day {
            year: (year + era * 400 + i64::from(month <= 2)) as i32,
            month: month as u32,
            day: day as u32,
        }
    }

    /// The day so many days later, or earlier for a number below zero.
    pub fn plus(self, days: i64) -> Day {
        Day::from_count(self.count() + days)
    }

    /// Its day of the week: 0 for Monday to 6 for Sunday.
    pub fn weekday(self) -> u32 {
        // January 1, 1970 was a Thursday.
        (self.count() + 3).rem_euclid(7) as u32
    }
}

/// A moment: the seconds since 1970 by the world's clock, and how many
/// seconds this machine's clock is ahead of that one (behind it, if the
/// number is below zero).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub utc: i64,
    pub ahead: i64,
}

impl Clock {
    /// A time as this machine's clock has it.
    pub fn of(time: SystemTime) -> Clock {
        let at = versions::local_time(time);
        Clock {
            utc: at.unix_timestamp(),
            ahead: i64::from(at.offset().whole_seconds()),
        }
    }

    fn moment(self, day: Day, minute: u32) -> i64 {
        day.count() * DAY_SECONDS - self.ahead + 60 * i64::from(minute)
    }

    /// The day, and the minute of that day, on a clock that is `ahead`
    /// seconds ahead of the world's.
    fn shows(self, ahead: i64) -> (Day, u32) {
        let seconds = self.utc + ahead;
        let day = Day::from_count(seconds.div_euclid(DAY_SECONDS));
        (day, (seconds.rem_euclid(DAY_SECONDS) / 60) as u32)
    }

    /// Today, and the minute of the day, by this machine's clock.
    pub fn here(self) -> (Day, u32) {
        self.shows(self.ahead)
    }

    /// Today, by this machine's clock.
    pub fn today(self) -> Day {
        self.here().0
    }
}

/// Whose business hours a tag means: this machine's zone, or one of the
/// United States' four.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Here,
    Pacific,
    Mountain,
    Central,
    Eastern,
}

impl Zone {
    fn business_hours(self, day: Day, clock: Clock) -> Option<Range<i64>> {
        if day.weekday() >= 5 {
            return None;
        }
        // The four US zones only change offset on Sundays. At 18:00 UTC
        // all four have reached this calendar day.
        let date = day.count() * DAY_SECONDS;
        let midnight = date
            - self.ahead(Clock {
                utc: date + 18 * 3600,
                ..clock
            });
        Some(midnight + 9 * 3600..midnight + 17 * 3600)
    }

    /// How many seconds the zone's clock is ahead of the world's at a moment.
    /// The four zones have the United States' daylight time, an hour ahead
    /// from 2:00 on the second Sunday of March to 2:00 on the first Sunday of
    /// November, each by its own clock: otled has the rule itself, and a zone
    /// that does not keep it (Arizona) is none of the four.
    pub fn ahead(self, clock: Clock) -> i64 {
        let standard = 3600
            * match self {
                Zone::Here => return clock.ahead,
                Zone::Pacific => -8,
                Zone::Mountain => -7,
                Zone::Central => -6,
                Zone::Eastern => -5,
            };
        // By the zone's standard time, daylight time begins at 2:00 and ends
        // at 1:00.
        let (day, minute) = clock.shows(standard);
        let sunday = |month, nth: i64| {
            let first = Day {
                year: day.year,
                month,
                day: 1,
            };
            first.plus(i64::from(6 - first.weekday()) + 7 * (nth - 1))
        };
        let (from, to) = (sunday(3, 2), sunday(11, 1));
        let daylight = (day, minute) >= (from, 120) && (day, minute) < (to, 60);
        standard + 3600 * i64::from(daylight)
    }

    /// The day, and the minute of that day, that the zone's clock shows.
    pub fn shows(self, clock: Clock) -> (Day, u32) {
        clock.shows(self.ahead(clock))
    }

    /// The zone's name, which this machine's own has none of.
    pub fn name(self) -> Option<&'static str> {
        match self {
            Zone::Here => None,
            Zone::Pacific => Some("Pacific"),
            Zone::Mountain => Some("Mountain"),
            Zone::Central => Some("Central"),
            Zone::Eastern => Some("Eastern"),
        }
    }
}

/// A season, by its months.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Season {
    Spring,
    Summer,
    Fall,
    Winter,
}

impl Season {
    /// The season of a month: spring is March to May, summer June to August,
    /// fall September to November, and winter December to February.
    pub fn of(month: u32) -> Season {
        match month {
            3..=5 => Season::Spring,
            6..=8 => Season::Summer,
            9..=11 => Season::Fall,
            _ => Season::Winter,
        }
    }

    /// The first of its three months.
    pub fn first_month(self) -> u32 {
        match self {
            Season::Spring => 3,
            Season::Summer => 6,
            Season::Fall => 9,
            Season::Winter => 12,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Season::Spring => "spring",
            Season::Summer => "summer",
            Season::Fall => "fall",
            Season::Winter => "winter",
        }
    }
}

/// What a tag says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `@261209`: a day. With a time of day, `@261209_1500`, it has the
    /// minute of the day that the time is.
    Date(Day, Option<u32>),
    /// `@<261209`: a deadline, all the time before that day, or before its
    /// time of day if it has one (`@<261209_1500`).
    Before(Day, Option<u32>),
    /// `@>261209`: not before that day, or its time of day: all the time
    /// from there on.
    From(Day, Option<u32>),
    /// `@bh`, `@bhw`, `@bhm`, `@bhc`, `@bhe`: business hours in a zone.
    Hours(Zone),
    /// `@spring`, `@summer`, `@fall`, `@winter`.
    Season(Season),
    /// `@!`: done, on the day that it says if it says one (`@!261209`).
    Done(Option<Day>),
}

/// A tag in a text: its columns, the `@` among them, and what it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub at: Range<usize>,
    pub kind: Kind,
}

impl Tag {
    pub(crate) fn is_done(&self) -> bool {
        matches!(self.kind, Kind::Done(_))
    }
}

/// Whether a character can be in a tag behind its `@`.
fn in_tag(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'!'
}

/// Whether a character is one of the two signs that can stand right behind
/// the `@` of a date and say how the date is meant: `<` for the time before
/// it, a deadline, and `>` for the time from it on.
pub fn qualifies(c: char) -> bool {
    matches!(c, '<' | '>')
}

/// Whether a word can begin behind a character: behind a space, or behind
/// what opens a bracket or a quote. Not inside a word, so that the `@` of an
/// email address begins none.
pub fn opens(b: u8) -> bool {
    matches!(b, b' ' | b'(' | b'[' | b'{' | b'"' | b'\'')
}

/// Whether a word has ended before a character: not before one that would
/// go on with it, a hyphen or a slash among them.
pub fn closes(b: u8) -> bool {
    !(in_tag(b) || matches!(b, b'-' | b'/' | b'@'))
}

/// The first of the years that a tag writes with two digits: `26` is 2026,
/// and `99` is 2099.
const CENTURY: i32 = 2000;

/// The day that a tag's digits are: six of them, `261209`, with the year's
/// last two digits, which is how otled writes a day; or eight, `20261209`,
/// with the whole year.
fn day_of(digits: &[u8]) -> Option<Day> {
    let number = |digits: &[u8]| std::str::from_utf8(digits).ok()?.parse::<u32>().ok();
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year = match digits.len() {
        6 => CENTURY + number(&digits[..2])? as i32,
        8 => number(&digits[..4])? as i32,
        _ => return None,
    };
    let rest = &digits[digits.len() - 4..];
    Day::new(year, number(&rest[..2])?, number(&rest[2..])?)
}

/// A day as a tag writes it: `261209`, with the year's last two digits, and
/// with the whole year only for a year that two digits cannot say
/// (`19991209`).
fn digits_of(day: Day) -> String {
    if (CENTURY..CENTURY + 100).contains(&day.year) {
        format!("{:02}{:02}{:02}", day.year - CENTURY, day.month, day.day)
    } else {
        format!("{:04}{:02}{:02}", day.year, day.month, day.day)
    }
}

/// The minute of the day that four digits are, `1500`.
fn minute_of(digits: &[u8]) -> Option<u32> {
    if digits.len() != 4 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let two = |at: usize| u32::from(digits[at] - b'0') * 10 + u32::from(digits[at + 1] - b'0');
    (two(0) < 24 && two(2) < 60).then(|| two(0) * 60 + two(2))
}

/// What the word behind an `@` says, if it is one of otled's tags. Capitals
/// count for nothing in it.
pub fn kind(word: &[u8]) -> Option<Kind> {
    let lower = word.to_ascii_lowercase();
    Some(match &lower[..] {
        b"bh" => Kind::Hours(Zone::Here),
        b"bhw" => Kind::Hours(Zone::Pacific),
        b"bhm" => Kind::Hours(Zone::Mountain),
        b"bhc" => Kind::Hours(Zone::Central),
        b"bhe" => Kind::Hours(Zone::Eastern),
        b"spring" => Kind::Season(Season::Spring),
        b"summer" => Kind::Season(Season::Summer),
        b"fall" => Kind::Season(Season::Fall),
        b"winter" => Kind::Season(Season::Winter),
        b"!" => Kind::Done(None),
        [b'!', day @ ..] => Kind::Done(Some(day_of(day)?)),
        [b'<', date @ ..] => {
            let (day, minute) = date_of(date)?;
            Kind::Before(day, minute)
        }
        [b'>', date @ ..] => {
            let (day, minute) = date_of(date)?;
            Kind::From(day, minute)
        }
        date => {
            let (day, minute) = date_of(date)?;
            Kind::Date(day, minute)
        }
    })
}

/// The day that a date's digits are, and the minute of the day if a time
/// follows them: `20261209`, `20261209_1500`.
fn date_of(date: &[u8]) -> Option<(Day, Option<u32>)> {
    match date {
        [day @ .., b'_', _, _, _, _] => {
            Some((day_of(day)?, Some(minute_of(&date[day.len() + 1..])?)))
        }
        day => Some((day_of(day)?, None)),
    }
}

/// The tags in a headline's text. A word that begins with `@` and is none of
/// otled's (`@walmart`, `@bhx`) is no tag, and neither is an `@` inside a
/// word.
pub fn tags(text: &[u8]) -> Vec<Tag> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let begins = text[at] == b'@' && (at == 0 || opens(text[at - 1]));
        if !begins {
            at += 1;
            continue;
        }
        // One of the two signs can stand right behind the `@`.
        let signed = text.get(at + 1).is_some_and(|&b| qualifies(b as char));
        let end = (at + 1 + usize::from(signed)..text.len())
            .find(|&i| !in_tag(text[i]))
            .unwrap_or(text.len());
        let whole = end == text.len() || closes(text[end]);
        if let Some(kind) = kind(&text[at + 1..end]).filter(|_| whole) {
            found.push(Tag { at: at..end, kind });
        }
        at = end.max(at + 1);
    }
    found
}

/// The dated tag of a day: `@261209`.
pub fn dated(day: Day) -> String {
    format!("@{}", digits_of(day))
}

/// The tag that marks a headline done on a day: `@!261209`.
pub fn done(day: Day) -> String {
    format!("@!{}", digits_of(day))
}

/// The tag that a word typed behind `@` becomes on `today`, if it stands
/// for a day (`typed_day`): `wed` the dated tag `@261209`, and behind one of
/// the two signs the same with that sign, `<wed` the deadline `@<261209`.
pub fn typed_tag(word: &[u8], today: Day) -> Option<String> {
    let (sign, word) = match word.split_first() {
        Some((&sign, rest)) if qualifies(sign as char) => (Some(sign as char), rest),
        _ => (None, word),
    };
    let mut tag = dated(typed_day(word, today)?);
    if let Some(sign) = sign {
        tag.insert(1, sign);
    }
    Some(tag)
}

/// How a tag is to show in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// It is one of otled's tags, and no filter is asking.
    Known,
    /// The filter ignores it. Keep ordinary contrast even on a dimmed row.
    Plain,
    /// It holds under the filter whose view this is.
    Holds,
    /// It does not, and so keeps its headline from being found.
    Fails,
}

/// A question that picks headlines by their tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// What matters this minute.
    Now,
    /// What matters today, midnight to midnight.
    Today,
    /// What matters this week, Monday to Sunday.
    Week,
    /// What has a date before today, or a deadline that has passed, and is
    /// not done.
    Overdue,
    /// What was marked done on a day of this week.
    DoneThisWeek,
}

/// What a filter makes of one tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Holds,
    Fails,
    /// The filter does not ask about a tag of this kind.
    NotAsked,
}

impl Filter {
    pub const ALL: [Filter; 5] = [
        Filter::Now,
        Filter::Today,
        Filter::Week,
        Filter::Overdue,
        Filter::DoneThisWeek,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Filter::Now => "Now",
            Filter::Today => "Today",
            Filter::Week => "This week",
            Filter::Overdue => "Overdue",
            Filter::DoneThisWeek => "Done this week",
        }
    }

    /// The letter that picks it from the list of filters.
    pub fn letter(self) -> char {
        match self {
            Filter::Now => 'n',
            Filter::Today => 't',
            Filter::Week => 'w',
            Filter::Overdue => 'o',
            Filter::DoneThisWeek => 'd',
        }
    }

    /// What there is to say when it finds no headline.
    pub fn nothing(self) -> &'static str {
        match self {
            Filter::Now => "Nothing for Now",
            Filter::Today => "Nothing for Today",
            Filter::Week => "Nothing for This week",
            Filter::Overdue => "Nothing is overdue",
            Filter::DoneThisWeek => "Nothing was done this week",
        }
    }

    /// The period of Now, Today or This week, from its first second to
    /// before its last, by the world's clock: this minute, today from
    /// midnight to midnight, this week from Monday to Sunday, as this
    /// machine's clock has them. (As far ahead of the world's clock as it is
    /// now: in a week in which that changes, the week is an hour off at one
    /// end.)
    fn period(self, clock: Clock) -> Option<(i64, i64)> {
        let local = clock.utc + clock.ahead;
        let midnight = local - local.rem_euclid(DAY_SECONDS);
        let monday = midnight - i64::from(clock.today().weekday()) * DAY_SECONDS;
        let (from, long) = match self {
            Filter::Now => (local - local.rem_euclid(60), 60),
            Filter::Today => (midnight, DAY_SECONDS),
            Filter::Week => (monday, 7 * DAY_SECONDS),
            Filter::Overdue | Filter::DoneThisWeek => return None,
        };
        Some((from - clock.ahead, from - clock.ahead + long))
    }

    /// What the filter makes of a tag. Under Now, Today and This week a tag
    /// holds if its time and the filter's period share a moment: a day
    /// while it is that day, and from its time of day on if it has one; a
    /// deadline at any time before its day, or before its time of day (a date
    /// without one names the day's first minute); a date that says "not
    /// before" from there on; business hours from 9:00 to 17:00, Monday to
    /// Friday, in their zone; a season on its days. The mark of a done
    /// headline never holds there. Overdue asks the dates and the deadlines
    /// (a deadline from the minute it has passed), and Done this week the
    /// done marks.
    pub fn judges(self, kind: Kind, clock: Clock) -> Verdict {
        let verdict = |holds: bool| match holds {
            true => Verdict::Holds,
            false => Verdict::Fails,
        };
        let today = clock.today();
        let monday = today.plus(-i64::from(today.weekday()));
        let this_week = |day: Day| monday <= day && day <= monday.plus(6);
        // The moment that a date names, by the world's clock: its day's
        // first minute here, or its time of day.
        let moment = |day: Day, minute: Option<u32>| clock.moment(day, minute.unwrap_or(0));
        let Some((from, to)) = self.period(clock) else {
            return match (self, kind) {
                (Filter::Overdue, Kind::Date(day, _)) => verdict(day < today),
                (Filter::Overdue, Kind::Before(day, minute)) => {
                    verdict(moment(day, minute) <= clock.utc)
                }
                (Filter::Overdue, Kind::Done(_)) => Verdict::Fails,
                (Filter::DoneThisWeek, Kind::Done(day)) => verdict(day.is_some_and(this_week)),
                _ => Verdict::NotAsked,
            };
        };
        let shares = |start: i64, end: i64| start < to && from < end;
        verdict(match kind {
            Kind::Done(_) => false,
            Kind::Date(day, minute) => shares(moment(day, minute), moment(day, None) + DAY_SECONDS),
            Kind::Before(day, minute) => from < moment(day, minute),
            Kind::From(day, minute) => moment(day, minute) < to,
            Kind::Season(season) => {
                // The days of the period, by this machine's calendar.
                let (first, days) = match self {
                    Filter::Week => (monday, 7),
                    _ => (today, 1),
                };
                (0..days).any(|n| Season::of(first.plus(n).month) == season)
            }
            Kind::Hours(zone) => {
                // The zone's days that the period has a part of.
                let at = |utc: i64| Clock { utc, ..clock };
                let day_at = |utc: i64| zone.shows(at(utc)).0.count();
                (day_at(from)..=day_at(to - 1)).any(|count| {
                    zone.business_hours(Day::from_count(count), clock)
                        .is_some_and(|hours| shares(hours.start, hours.end))
                })
            }
        })
    }

    /// Whether the filter finds a headline with this text. Now, Today and
    /// This week find one that has a tag, with every tag holding, which a
    /// done mark never does. Overdue finds one that has a date before today
    /// or a deadline that has passed, and no done mark, whatever else it has.
    /// Done this week finds one that has a done mark with a day of this week.
    pub fn finds(self, text: &[u8], clock: Clock) -> bool {
        let tags = tags(text);
        let holds = |tag: &Tag| self.judges(tag.kind, clock) == Verdict::Holds;
        match self {
            Filter::Now | Filter::Today | Filter::Week => {
                !tags.is_empty() && tags.iter().all(holds)
            }
            Filter::Overdue => !tags.iter().any(Tag::is_done) && tags.iter().any(holds),
            Filter::DoneThisWeek => tags.iter().any(holds),
        }
    }
}

/// A day as the status line names it: "Wed Dec 9", and with its year if that
/// is not this year, "Mon Mar 1 2027".
fn named(day: Day, today: Day) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let name = format!(
        "{} {} {}",
        DAYS[day.weekday() as usize],
        MONTHS[day.month as usize - 1],
        day.day
    );
    match day.year == today.year {
        true => name,
        false => format!("{name} {}", day.year),
    }
}

/// Two numbers with their units and a space between them, without the second
/// if it is nothing: "2w 3d", "3w".
fn two(first: i64, unit: &str, second: i64, small: &str) -> String {
    match second {
        0 => format!("{first}{unit}"),
        _ => format!("{first}{unit} {second}{small}"),
    }
}

/// How long it is from a day to a later one, in the two largest of years,
/// months, weeks and days that it has: "1y 2mo", "2mo 3w", "2w 3d", "5d". A month
/// is the calendar's: from the 7th to the 7th.
fn span(from: Day, to: Day) -> String {
    let mut months = (to.year - from.year) * 12 + to.month as i32 - from.month as i32;
    if to.day < from.day {
        months -= 1;
    }
    // The day so many months after the first, or its month's last day if the
    // month has no such day.
    let month = from.year * 12 + from.month as i32 - 1 + months;
    let (year, month) = (month.div_euclid(12), month.rem_euclid(12) as u32 + 1);
    let whole = (1..=from.day)
        .rev()
        .find_map(|day| Day::new(year, month, day));
    let days = to.count() - whole.unwrap_or(from).count();
    let (years, months) = (i64::from(months / 12), i64::from(months % 12));
    let (weeks, rest) = (days / 7, days % 7);
    if years > 0 {
        two(years, "y", months, "mo")
    } else if months > 0 {
        two(months, "mo", weeks, "w")
    } else if weeks > 0 {
        two(weeks, "w", rest, "d")
    } else {
        format!("{rest}d")
    }
}

/// How long so many minutes are, for a time of less than some days: "2d 15h",
/// "2h 50min", "45min". (A month is `mo`, and neither is a bare `m`.)
fn short(minutes: i64) -> String {
    let minutes = minutes.max(1);
    if minutes >= 1440 {
        two(minutes / 1440, "d", minutes % 1440 / 60, "h")
    } else if minutes >= 60 {
        two(minutes / 60, "h", minutes % 60, "min")
    } else {
        format!("{minutes}min")
    }
}

/// What there is to say of a tag at this moment, for the status line while
/// the cursor is on it: the day that its digits are, by name, and how far
/// off that is ("deadline Fri Dec 11: 4d away", "starts Mon Dec 28: in 3w",
/// "Mon Nov 30: 1w overdue"); whether business hours are open, and for how
/// long, or when they open; how long a season still has, or when it begins.
/// `done` says that the tag's headline is done: a day that has passed is
/// then so long ago, and not overdue.
pub fn describe(kind: Kind, done: bool, clock: Clock) -> String {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let today = clock.today();
    let name = |day: Day, minute: Option<u32>| match minute {
        Some(minute) => format!("{} {}:{:02}", named(day, today), minute / 60, minute % 60),
        None => named(day, today),
    };
    // The seconds from now to the moment that a day and a time of day name.
    let until = |day: Day, minute: u32| clock.moment(day, minute) - clock.utc;
    // How far off a moment is that is ahead, and one that has passed: by the
    // calendar, or by the clock if it is less than a day.
    let ahead = |day: Day, seconds: i64| match seconds >= DAY_SECONDS {
        true => span(today, day),
        false => short(seconds / 60),
    };
    let past = |day: Day, seconds: i64| match seconds >= DAY_SECONDS && day < today {
        true => span(day, today),
        false => short(seconds / 60),
    };
    let late = |long: String| match done {
        true => format!("{long} ago"),
        false => format!("{long} overdue"),
    };
    match kind {
        Kind::Date(day, minute) => {
            let seconds = until(day, minute.unwrap_or(0));
            let name = name(day, minute);
            match day.cmp(&today) {
                Less => format!("{name}: {}", late(span(day, today))),
                Equal if minute.is_none() => format!("{name}: today"),
                _ if seconds <= 0 => format!("{name}: now"),
                Greater if minute.is_none() => format!("{name}: in {}", span(today, day)),
                _ => format!("{name}: in {}", ahead(day, seconds)),
            }
        }
        Kind::Before(day, None) => {
            let name = name(day, None);
            match day.cmp(&today) {
                Greater => format!("deadline {name}: {} away", span(today, day)),
                Equal if done => format!("deadline {name}: today"),
                Equal => format!("deadline {name}: overdue since today"),
                Less => format!("deadline {name}: {}", late(span(day, today))),
            }
        }
        Kind::Before(day, Some(minute)) => {
            let seconds = until(day, minute);
            let name = name(day, Some(minute));
            if seconds > 0 {
                format!("deadline {name}: {} away", ahead(day, seconds))
            } else if seconds > -60 {
                match done {
                    true => format!("deadline {name}: now"),
                    false => format!("deadline {name}: overdue now"),
                }
            } else {
                format!("deadline {name}: {}", late(past(day, -seconds)))
            }
        }
        Kind::From(day, None) => {
            let name = name(day, None);
            match day.cmp(&today) {
                Greater => format!("starts {name}: in {}", span(today, day)),
                Equal => format!("starts {name}: today"),
                Less => format!("started {name}: {} ago", span(day, today)),
            }
        }
        Kind::From(day, Some(minute)) => {
            let seconds = until(day, minute);
            let name = name(day, Some(minute));
            if seconds > 0 {
                format!("starts {name}: in {}", ahead(day, seconds))
            } else if seconds > -60 {
                format!("starts {name}: now")
            } else {
                format!("started {name}: {} ago", past(day, -seconds))
            }
        }
        Kind::Done(None) => "done".to_string(),
        Kind::Done(Some(day)) => {
            let name = name(day, None);
            match day.cmp(&today) {
                Greater => format!("done {name}: in {}", span(today, day)),
                Equal => format!("done {name}: today"),
                Less => format!("done {name}: {} ago", span(day, today)),
            }
        }
        Kind::Hours(zone) => {
            let what = match zone.name() {
                Some(name) => format!("business hours, {name}"),
                None => "business hours".to_string(),
            };
            let day = zone.shows(clock).0;
            let hours = (0..=7)
                .filter_map(|n| zone.business_hours(day.plus(n), clock))
                .find(|hours| hours.end > clock.utc)
                .expect("every week has working days");
            if hours.contains(&clock.utc) {
                let left = short((hours.end - clock.utc + 59) / 60);
                return format!("{what}: open, {left} left");
            }
            let seconds = hours.start - clock.utc;
            format!("{what}: closed, opens in {}", short(seconds / 60))
        }
        Kind::Season(season) => {
            let what = season.name();
            // The first day of the season, this year's and the next's, and
            // the first day after it.
            let (first, months) = (season.first_month(), 3);
            let begins = |year: i32| Day {
                year,
                month: first,
                day: 1,
            };
            if Season::of(today.month) == season {
                let end = first + months;
                // Winter begins in December and ends in the year after.
                let year = today.year + i32::from(today.month >= first && end > 12);
                let after = Day {
                    year,
                    month: (end - 1) % 12 + 1,
                    day: 1,
                };
                format!("{what}: now, {} left", span(today, after))
            } else {
                let next = [begins(today.year), begins(today.year + 1)]
                    .into_iter()
                    .find(|day| *day > today)
                    .unwrap_or(today);
                format!("{what}: in {}", span(today, next))
            }
        }
    }
}

/// The day that a word typed behind `@` stands for on `today`, if it is one
/// of the words that become a date: `today`, `tomorrow`, a day of the week
/// (`wed`, `wednesday`), and a month and day (`12/9`), with a year or without
/// (`12/9/27`, `12/9/2027`). These lean to the future, as Agenda's do: a day
/// of the week is its next occurrence, and today if today is that day, and a
/// date without a year gets the year that puts it today or ahead. Capitals
/// count for nothing.
pub fn typed_day(word: &[u8], today: Day) -> Option<Day> {
    const DAYS: [&str; 7] = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    let word = std::str::from_utf8(word).ok()?.to_ascii_lowercase();
    match &word[..] {
        "today" => return Some(today),
        "tomorrow" => return Some(today.plus(1)),
        _ => {}
    }
    if let Some(day) = DAYS.iter().position(|day| *day == word || day[..3] == word) {
        let ahead = (day as i64 - i64::from(today.weekday())).rem_euclid(7);
        return Some(today.plus(ahead));
    }
    let numbers: Vec<&str> = word.split('/').collect();
    let digits = |text: &str, most: usize| {
        let fits = (1..=most).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
        fits.then(|| text.parse::<u32>().ok()).flatten()
    };
    match numbers[..] {
        [month, day] => {
            let (month, day) = (digits(month, 2)?, digits(day, 2)?);
            // February 29 can be some years ahead.
            (today.year..=today.year + 8)
                .filter_map(|year| Day::new(year, month, day))
                .find(|day| *day >= today)
        }
        [month, day, year] if matches!(year.len(), 2 | 4) => {
            let (month, day, number) = (digits(month, 2)?, digits(day, 2)?, digits(year, 4)?);
            let year = if year.len() == 2 {
                CENTURY as u32 + number
            } else {
                number
            };
            Day::new(year as i32, month, day)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> Day {
        Day::new(year, month, day).unwrap()
    }

    /// The clock at a day, hour and minute by the world's time, on a machine
    /// that is so many hours ahead of it.
    fn clock(at: Day, hour: i64, minute: i64, hours_ahead: i64) -> Clock {
        Clock {
            utc: at.count() * DAY_SECONDS + hour * 3600 + minute * 60,
            ahead: hours_ahead * 3600,
        }
    }

    /// The clock of a machine that is so many hours ahead of the world's
    /// time, when it shows a day, hour and minute.
    fn local(at: Day, hour: i64, minute: i64, hours_ahead: i64) -> Clock {
        clock(at, hour - hours_ahead, minute, hours_ahead)
    }

    fn judged(filter: Filter, word: &str, clock: Clock) -> Verdict {
        filter.judges(kind(&word.as_bytes()[1..]).unwrap(), clock)
    }

    /// Under Now, Today and This week a tag holds if its time and the
    /// filter's period share a moment.
    #[test]
    fn what_holds_now_today_and_this_week() {
        use Filter::{Now, Today, Week};
        use Verdict::{Fails, Holds};
        // Wednesday, December 9, 2026, on a machine seven hours behind the
        // world's time.
        let wednesday = day(2026, 12, 9);
        let at = |hour, minute| local(wednesday, hour, minute, -7);
        let verdicts =
            |word: &str, clock: Clock| [Now, Today, Week].map(|f| judged(f, word, clock));
        // A day: while it is that day, and in its week.
        assert_eq!(verdicts("@261209", at(0, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@261209", at(23, 59)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@261207", at(10, 0)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@261213", at(10, 0)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@261206", at(10, 0)), [Fails, Fails, Fails]);
        assert_eq!(verdicts("@261214", at(10, 0)), [Fails, Fails, Fails]);
        // With a time of day: now from that minute on, and today all day.
        assert_eq!(verdicts("@261209_1500", at(14, 59)), [Fails, Holds, Holds]);
        assert_eq!(verdicts("@261209_1500", at(15, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@261209_1500", at(23, 59)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@261210_0900", at(15, 0)), [Fails, Fails, Holds]);
        // Business hours: 9:00 to 17:00 now, on a working day today, and
        // in any week.
        assert_eq!(verdicts("@bh", at(8, 59)), [Fails, Holds, Holds]);
        assert_eq!(verdicts("@bh", at(9, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@bh", at(16, 59)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@bh", at(17, 0)), [Fails, Holds, Holds]);
        let saturday = |hour| local(day(2026, 12, 12), hour, 0, -7);
        assert_eq!(verdicts("@bh", saturday(10)), [Fails, Fails, Holds]);
        // In another zone they are that zone's: the East's are two hours
        // earlier by this clock.
        assert_eq!(verdicts("@bhe", at(6, 59)), [Fails, Holds, Holds]);
        assert_eq!(verdicts("@bhe", at(7, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@bhe", at(15, 0)), [Fails, Holds, Holds]);
        // And the West's an hour later.
        assert_eq!(verdicts("@bhw", at(9, 30)), [Fails, Holds, Holds]);
        assert_eq!(verdicts("@bhw", at(17, 30)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@bhm", at(16, 59)), [Holds, Holds, Holds]);
        // On a machine far from there, its Saturday morning is the East's
        // Friday afternoon.
        let far = local(day(2026, 12, 12), 3, 0, 9);
        assert_eq!(verdicts("@bhe", far), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@bh", far), [Fails, Fails, Holds]);
        // In summer the zones have daylight time: 9:00 in the East is 13:00
        // by the world's clock, not 14:00.
        let summer = |hour, minute| clock(day(2026, 7, 15), hour, minute, 0);
        assert_eq!(judged(Now, "@bhe", summer(12, 59)), Fails);
        assert_eq!(judged(Now, "@bhe", summer(13, 0)), Holds);
        // A season: on its days, and in a week that has one of them.
        assert_eq!(verdicts("@winter", at(10, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@spring", at(10, 0)), [Fails, Fails, Fails]);
        let february = local(day(2026, 2, 25), 10, 0, -7);
        assert_eq!(verdicts("@spring", february), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@winter", february), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@fall", february), [Fails, Fails, Fails]);
        // A done mark holds under none of the three.
        assert_eq!(verdicts("@!", at(10, 0)), [Fails, Fails, Fails]);
        assert_eq!(verdicts("@!261209", at(10, 0)), [Fails, Fails, Fails]);
    }

    /// Overdue asks the dates and Done this week the done marks, and neither
    /// asks the other tags.
    #[test]
    fn what_holds_under_overdue_and_done_this_week() {
        use Filter::{DoneThisWeek, Overdue};
        use Verdict::{Fails, Holds, NotAsked};
        let now = local(day(2026, 12, 9), 10, 0, -7);
        assert_eq!(judged(Overdue, "@261208", now), Holds);
        assert_eq!(judged(Overdue, "@261208_2359", now), Holds);
        assert_eq!(judged(Overdue, "@261209", now), Fails);
        assert_eq!(judged(Overdue, "@261209_0800", now), Fails);
        assert_eq!(judged(Overdue, "@270101", now), Fails);
        assert_eq!(judged(Overdue, "@!", now), Fails);
        assert_eq!(judged(Overdue, "@bh", now), NotAsked);
        assert_eq!(judged(Overdue, "@spring", now), NotAsked);
        // The week is Monday to Sunday.
        assert_eq!(judged(DoneThisWeek, "@!261207", now), Holds);
        assert_eq!(judged(DoneThisWeek, "@!261213", now), Holds);
        assert_eq!(judged(DoneThisWeek, "@!261206", now), Fails);
        assert_eq!(judged(DoneThisWeek, "@!261214", now), Fails);
        assert_eq!(judged(DoneThisWeek, "@!", now), Fails);
        assert_eq!(judged(DoneThisWeek, "@261209", now), NotAsked);
        assert_eq!(judged(DoneThisWeek, "@bh", now), NotAsked);
    }

    /// Which headlines a filter finds.
    #[test]
    fn the_headlines_that_a_filter_finds() {
        use Filter::{DoneThisWeek, Now, Overdue, Today, Week};
        let at = |hour| local(day(2026, 12, 9), hour, 0, -7);
        let found = |text: &str, clock: Clock| -> Vec<Filter> {
            let finds = |f: &Filter| f.finds(text.as_bytes(), clock);
            Filter::ALL.into_iter().filter(finds).collect()
        };
        // A headline has to have a tag, and a word that is none is none.
        assert_eq!(found("buy milk", at(10)), []);
        assert_eq!(found("buy milk @walmart", at(10)), []);
        // Every tag has to hold.
        assert_eq!(found("call @261209 @bh", at(10)), [Now, Today, Week]);
        assert_eq!(found("call @261209 @bh", at(18)), [Today, Week]);
        assert_eq!(found("call @261211 @bh", at(10)), [Week]);
        assert_eq!(found("plant @261209 @spring", at(10)), []);
        assert_eq!(found("call @bh", at(10)), [Now, Today, Week]);
        // A date before today is overdue, whatever else the headline has.
        assert_eq!(found("call @261208 @bh", at(10)), [Week, Overdue]);
        assert_eq!(found("call @261130", at(10)), [Overdue]);
        assert_eq!(found("call @261130 @261209 @spring", at(10)), [Overdue]);
        // A done headline is found by Done this week alone, and by that
        // only with a day of this week.
        assert_eq!(found("call @261209 @!261209", at(10)), [DoneThisWeek]);
        assert_eq!(found("call @261130 @!261208", at(10)), [DoneThisWeek]);
        assert_eq!(found("call @261130 @!261201", at(10)), []);
        assert_eq!(found("call @261209 @!", at(10)), []);
        assert_eq!(found("call @!261201 @!261207", at(10)), [DoneThisWeek]);
        // Each has its name, its letter in the list, and its words for
        // having found nothing.
        let names = Filter::ALL.map(Filter::name);
        assert_eq!(
            names,
            ["Now", "Today", "This week", "Overdue", "Done this week"]
        );
        assert_eq!(Filter::ALL.map(Filter::letter), ['n', 't', 'w', 'o', 'd']);
        assert_eq!(Today.nothing(), "Nothing for Today");
    }

    /// A deadline is all the time before its date, and a date that says
    /// "not before" all the time from it on: where they are in a text, and
    /// what is neither.
    #[test]
    fn a_deadline_and_a_date_that_says_not_before() {
        let wednesday = day(2026, 12, 9);
        assert_eq!(
            found("pay @<261209 (@<261209_1500) start @>261209, @>261209_0900"),
            [
                ("@<261209", Kind::Before(wednesday, None)),
                ("@<261209_1500", Kind::Before(wednesday, Some(900))),
                ("@>261209", Kind::From(wednesday, None)),
                ("@>261209_0900", Kind::From(wednesday, Some(540))),
            ]
        );
        // The sign stands right behind the `@`, once, and before a date.
        for text in [
            "@< @> @<wed @>12/9 @<bh @>spring @<! @<!20261209",
            "@<<20261209 @><20261209 @>>20261209 @<2026129 @<261309",
            "@<261209_2500 @>261209_150 pay@<261209 @<261209-11",
        ] {
            assert!(found(text).is_empty(), "{text}");
        }
        // Behind a date the sign ends the tag, as a bracket would.
        assert_eq!(
            found("@261209< @261209>"),
            [
                ("@261209", Kind::Date(wednesday, None)),
                ("@261209", Kind::Date(wednesday, None)),
            ]
        );
        assert!(qualifies('<') && qualifies('>') && !qualifies('!') && !qualifies('@'));
    }

    /// Under Now, Today and This week a deadline holds while the filter's
    /// period has a moment before it, and a date that says "not before"
    /// once the period has a moment from it on. A date without a time of day
    /// names its day's first minute.
    #[test]
    fn what_a_deadline_holds_under() {
        use Filter::{DoneThisWeek, Now, Overdue, Today, Week};
        use Verdict::{Fails, Holds, NotAsked};
        // Wednesday, December 9, 2026, on a machine seven hours behind the
        // world's time.
        let on = |date: u32, hour, minute| local(day(2026, 12, date), hour, minute, -7);
        let verdicts =
            |word: &str, clock: Clock| [Now, Today, Week].map(|f| judged(f, word, clock));
        // A deadline: its own day is late, but its week still has days
        // before it.
        assert_eq!(verdicts("@<261210", on(9, 10, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@<261209", on(8, 23, 59)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@<261209", on(9, 0, 0)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@<261208", on(9, 10, 0)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@<261207", on(9, 10, 0)), [Fails, Fails, Fails]);
        assert_eq!(verdicts("@<270601", on(9, 10, 0)), [Holds, Holds, Holds]);
        // With a time of day: until that minute, and that day has its
        // morning.
        assert_eq!(
            verdicts("@<261209_1500", on(9, 14, 59)),
            [Holds, Holds, Holds]
        );
        assert_eq!(
            verdicts("@<261209_1500", on(9, 15, 0)),
            [Fails, Holds, Holds]
        );
        assert_eq!(
            verdicts("@<261209_1500", on(10, 0, 0)),
            [Fails, Fails, Holds]
        );
        // Not before a date: from its first minute on, with no end.
        assert_eq!(verdicts("@>261209", on(8, 23, 59)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@>261209", on(9, 0, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@>200101", on(9, 10, 0)), [Holds, Holds, Holds]);
        assert_eq!(verdicts("@>261213", on(9, 10, 0)), [Fails, Fails, Holds]);
        assert_eq!(verdicts("@>261214", on(9, 10, 0)), [Fails, Fails, Fails]);
        assert_eq!(
            verdicts("@>261209_1500", on(9, 14, 59)),
            [Fails, Holds, Holds]
        );
        assert_eq!(
            verdicts("@>261209_1500", on(9, 15, 0)),
            [Holds, Holds, Holds]
        );
        // A deadline is overdue from the minute it has passed; Overdue does
        // not ask the other, and Done this week asks neither.
        let now = on(9, 10, 0);
        assert_eq!(judged(Overdue, "@<261208", now), Holds);
        assert_eq!(judged(Overdue, "@<261209", now), Holds);
        assert_eq!(judged(Overdue, "@<261209", on(8, 23, 59)), Fails);
        assert_eq!(judged(Overdue, "@<261209_1000", now), Holds);
        assert_eq!(judged(Overdue, "@<261209_1001", now), Fails);
        assert_eq!(judged(Overdue, "@<261210", now), Fails);
        assert_eq!(judged(Overdue, "@>261201", now), NotAsked);
        assert_eq!(judged(DoneThisWeek, "@<261209", now), NotAsked);
        assert_eq!(judged(DoneThisWeek, "@>261209", now), NotAsked);

        // The headlines that the filters find by them.
        let found = |text: &str, clock: Clock| -> Vec<Filter> {
            let finds = |f: &Filter| f.finds(text.as_bytes(), clock);
            Filter::ALL.into_iter().filter(finds).collect()
        };
        assert_eq!(found("pay @<261210", now), [Now, Today, Week]);
        assert_eq!(found("pay @<261209", now), [Week, Overdue]);
        assert_eq!(found("pay @<261201", now), [Overdue]);
        assert_eq!(found("pay @<261201 @!261208", now), [DoneThisWeek]);
        assert_eq!(found("call @<261211 @bh", now), [Now, Today, Week]);
        assert_eq!(found("call @<261211 @bh", on(9, 18, 0)), [Today, Week]);
        // The two make a span, since every tag has to hold. Alone, a date
        // that says "not before" is never overdue.
        assert_eq!(found("plan @>261201 @<261210", now), [Now, Today, Week]);
        assert_eq!(found("plan @>261210 @<261220", now), [Week]);
        assert_eq!(found("plan @>261201 @<261209", now), [Week, Overdue]);
        assert_eq!(found("plan @>261201", now), [Now, Today, Week]);
        assert_eq!(found("plan @>270101", now), []);
    }

    /// A tag's day is written with the last two digits of its year, which
    /// are a year from 2000 to 2099. The whole year is read too, and is
    /// written only for a year that two digits cannot say.
    #[test]
    fn a_day_s_year_has_two_digits() {
        let wednesday = day(2026, 12, 9);
        assert_eq!(
            found("@261209 @20261209 @<20261209_1500 @>20261209 @!20261209"),
            [
                ("@261209", Kind::Date(wednesday, None)),
                ("@20261209", Kind::Date(wednesday, None)),
                ("@<20261209_1500", Kind::Before(wednesday, Some(900))),
                ("@>20261209", Kind::From(wednesday, None)),
                ("@!20261209", Kind::Done(Some(wednesday))),
            ]
        );
        assert_eq!(kind(b"000101"), Some(Kind::Date(day(2000, 1, 1), None)));
        assert_eq!(kind(b"991231"), Some(Kind::Date(day(2099, 12, 31), None)));
        assert_eq!(kind(b"19991231"), Some(Kind::Date(day(1999, 12, 31), None)));
        assert_eq!(kind(b"280229"), Some(Kind::Date(day(2028, 2, 29), None)));
        assert_eq!(kind(b"270229"), None);
        // Written: two digits where they can say the year.
        assert_eq!(dated(day(2000, 1, 1)), "@000101");
        assert_eq!(dated(day(2099, 12, 31)), "@991231");
        assert_eq!(dated(day(1999, 12, 31)), "@19991231");
        assert_eq!(dated(day(2100, 1, 1)), "@21000101");
        assert_eq!(done(day(2100, 1, 1)), "@!21000101");
        let monday = day(2026, 12, 7);
        let tag = |word: &str| typed_tag(word.as_bytes(), monday);
        assert_eq!(tag("12/9/2027").as_deref(), Some("@271209"));
        assert_eq!(tag("12/9/27").as_deref(), Some("@271209"));
        assert_eq!(tag("<12/9/1999").as_deref(), Some("@<19991209"));
        // Each reads as the day that it was written for.
        for written in [
            day(1999, 12, 31),
            monday,
            day(2099, 12, 31),
            day(2100, 1, 1),
        ] {
            let tag = dated(written);
            assert_eq!(kind(&tag.as_bytes()[1..]), Some(Kind::Date(written, None)));
        }
    }

    /// What the status line says of a tag while the cursor is on it: the day
    /// by name and how far off it is, in the two largest of years, months,
    /// weeks and days, or in hours and minutes within a day.
    #[test]
    fn what_there_is_to_say_of_a_tag() {
        // Monday, December 7, 2026, ten past noon, on a machine seven hours
        // behind the world's time.
        let at = |hour, minute| local(day(2026, 12, 7), hour, minute, -7);
        let noon = at(12, 10);
        let said_at =
            |word: &str, clock: Clock| describe(kind(&word.as_bytes()[1..]).unwrap(), false, clock);
        let said = |word: &str| said_at(word, noon);
        let done = |word: &str| describe(kind(&word.as_bytes()[1..]).unwrap(), true, noon);
        // A day.
        assert_eq!(said("@261209"), "Wed Dec 9: in 2d");
        assert_eq!(said("@20261209"), "Wed Dec 9: in 2d");
        assert_eq!(said("@261207"), "Mon Dec 7: today");
        assert_eq!(said("@261221"), "Mon Dec 21: in 2w");
        assert_eq!(said("@261224"), "Thu Dec 24: in 2w 3d");
        assert_eq!(said("@270301"), "Mon Mar 1 2027: in 2mo 3w");
        assert_eq!(said("@271207"), "Tue Dec 7 2027: in 1y");
        assert_eq!(said("@280229"), "Tue Feb 29 2028: in 1y 2mo");
        assert_eq!(said("@261202"), "Wed Dec 2: 5d overdue");
        assert_eq!(said("@261130"), "Mon Nov 30: 1w overdue");
        assert_eq!(done("@261130"), "Mon Nov 30: 1w ago");
        assert_eq!(said("@251130"), "Sun Nov 30 2025: 1y overdue");
        // With a time of day: by the clock within a day.
        assert_eq!(said("@261207_1500"), "Mon Dec 7 15:00: in 2h 50min");
        assert_eq!(said("@261207_1300"), "Mon Dec 7 13:00: in 50min");
        assert_eq!(said("@261207_0905"), "Mon Dec 7 9:05: now");
        assert_eq!(said("@261208_0900"), "Tue Dec 8 9:00: in 20h 50min");
        assert_eq!(said("@261208_1500"), "Tue Dec 8 15:00: in 1d");
        assert_eq!(said("@261206_1500"), "Sun Dec 6 15:00: 1d overdue");
        // A deadline.
        assert_eq!(said("@<261211"), "deadline Fri Dec 11: 4d away");
        assert_eq!(said("@<261224"), "deadline Thu Dec 24: 2w 3d away");
        assert_eq!(said("@<261207"), "deadline Mon Dec 7: overdue since today");
        assert_eq!(done("@<261207"), "deadline Mon Dec 7: today");
        assert_eq!(said("@<261202"), "deadline Wed Dec 2: 5d overdue");
        assert_eq!(done("@<261202"), "deadline Wed Dec 2: 5d ago");
        assert_eq!(
            said("@<261207_1500"),
            "deadline Mon Dec 7 15:00: 2h 50min away"
        );
        assert_eq!(
            said_at("@<261207_1500", at(15, 0)),
            "deadline Mon Dec 7 15:00: overdue now"
        );
        assert_eq!(
            said_at("@<261207_1500", at(17, 10)),
            "deadline Mon Dec 7 15:00: 2h 10min overdue"
        );
        assert_eq!(
            said("@<261206_1500"),
            "deadline Sun Dec 6 15:00: 21h 10min overdue"
        );
        assert_eq!(
            said("@<261205_1500"),
            "deadline Sat Dec 5 15:00: 2d overdue"
        );
        assert_eq!(done("@<261205_1500"), "deadline Sat Dec 5 15:00: 2d ago");
        // Not before a day.
        assert_eq!(said("@>261228"), "starts Mon Dec 28: in 3w");
        assert_eq!(said("@>270103"), "starts Sun Jan 3 2027: in 3w 6d");
        assert_eq!(said("@>261207"), "starts Mon Dec 7: today");
        assert_eq!(said("@>261201"), "started Tue Dec 1: 6d ago");
        assert_eq!(said("@>261207_1500"), "starts Mon Dec 7 15:00: in 2h 50min");
        assert_eq!(
            said_at("@>261207_1500", at(15, 0)),
            "starts Mon Dec 7 15:00: now"
        );
        assert_eq!(
            said_at("@>261207_1500", at(17, 10)),
            "started Mon Dec 7 15:00: 2h 10min ago"
        );
        // Done.
        assert_eq!(said("@!"), "done");
        assert_eq!(said("@!261207"), "done Mon Dec 7: today");
        assert_eq!(said("@!261204"), "done Fri Dec 4: 3d ago");
        assert_eq!(said("@!261210"), "done Thu Dec 10: in 3d");
        // Business hours: this machine's are the Mountain zone's here.
        assert_eq!(said("@bh"), "business hours: open, 4h 50min left");
        assert_eq!(
            said("@bhm"),
            "business hours, Mountain: open, 4h 50min left"
        );
        assert_eq!(said("@bhe"), "business hours, Eastern: open, 2h 50min left");
        assert_eq!(said("@bhw"), "business hours, Pacific: open, 5h 50min left");
        assert_eq!(
            said_at("@bh", at(8, 0)),
            "business hours: closed, opens in 1h"
        );
        assert_eq!(
            said_at("@bh", at(18, 0)),
            "business hours: closed, opens in 15h"
        );
        assert_eq!(
            said_at("@bhe", at(18, 0)),
            "business hours, Eastern: closed, opens in 13h"
        );
        // From Friday evening to Monday morning, and on a Saturday.
        let friday = local(day(2026, 12, 11), 18, 0, -7);
        assert_eq!(
            said_at("@bh", friday),
            "business hours: closed, opens in 2d 15h"
        );
        let saturday = local(day(2026, 12, 12), 10, 0, -7);
        assert_eq!(
            said_at("@bhc", saturday),
            "business hours, Central: closed, opens in 1d 22h"
        );
        // A season: how long it still has, or when it begins.
        assert_eq!(said("@winter"), "winter: now, 2mo 3w left");
        assert_eq!(said("@spring"), "spring: in 2mo 3w");
        assert_eq!(said("@summer"), "summer: in 5mo 3w");
        assert_eq!(said("@fall"), "fall: in 8mo 3w");
        let january = local(day(2027, 1, 15), 12, 0, -7);
        assert_eq!(said_at("@winter", january), "winter: now, 1mo 2w left");
        let june = local(day(2027, 6, 1), 12, 0, -7);
        assert_eq!(said_at("@summer", june), "summer: now, 3mo left");
        assert_eq!(said_at("@spring", june), "spring: in 9mo");
        // The time between two days, in its two largest units.
        let between = |from: Day, to: Day| span(from, to);
        assert_eq!(between(day(2026, 12, 7), day(2026, 12, 13)), "6d");
        assert_eq!(between(day(2026, 12, 7), day(2026, 12, 14)), "1w");
        assert_eq!(between(day(2026, 12, 7), day(2027, 1, 7)), "1mo");
        assert_eq!(between(day(2027, 1, 31), day(2027, 3, 1)), "1mo");
        assert_eq!(between(day(2027, 1, 31), day(2027, 2, 28)), "4w");
        assert_eq!(between(day(2026, 12, 7), day(2028, 3, 20)), "1y 3mo");
        assert_eq!(between(day(2024, 2, 29), day(2026, 12, 7)), "2y 9mo");
    }

    /// Days are counted from 1970, and a day that the calendar does not have
    /// is none.
    #[test]
    fn the_calendar_s_days() {
        assert_eq!(day(1970, 1, 1).count(), 0);
        assert_eq!(day(1970, 1, 1).weekday(), 3);
        assert_eq!(day(2026, 12, 9).count(), 20_796);
        // December 7, 2026 is a Monday.
        assert_eq!([7, 9, 13].map(|d| day(2026, 12, d).weekday()), [0, 2, 6]);
        assert_eq!(day(2026, 12, 31).plus(1), day(2027, 1, 1));
        assert_eq!(day(2028, 3, 1).plus(-1), day(2028, 2, 29));
        assert_eq!(day(2027, 3, 1).plus(-1), day(2027, 2, 28));
        for count in [-800_000, -1, 0, 59, 60, 11_016, 20_796, 800_000] {
            assert_eq!(Day::from_count(count).count(), count);
        }
        for (year, month, of_month) in [
            (2026, 2, 29),
            (2026, 2, 30),
            (2026, 4, 31),
            (2026, 13, 1),
            (2026, 0, 1),
            (2026, 1, 0),
            (2026, 1, 32),
            (1900, 2, 29),
        ] {
            assert_eq!(
                Day::new(year, month, of_month),
                None,
                "{year}-{month}-{of_month}"
            );
        }
        assert!(Day::new(2028, 2, 29).is_some() && Day::new(2000, 2, 29).is_some());
    }

    /// A clock shows this machine's day, which is not the world's near
    /// midnight.
    #[test]
    fn the_day_by_this_machine_s_clock() {
        let late = clock(day(2026, 12, 10), 3, 30, -7);
        assert_eq!(late.here(), (day(2026, 12, 9), 20 * 60 + 30));
        assert_eq!(late.today(), day(2026, 12, 9));
        assert_eq!(clock(day(2026, 12, 9), 23, 0, 2).today(), day(2026, 12, 10));
    }

    /// The four zones keep the United States' daylight time, each by its own
    /// clock: in 2026 from March 8 to November 1.
    #[test]
    fn a_zone_s_clock_and_its_daylight_time() {
        let hours = |zone: Zone, at: Clock| zone.ahead(at) / 3600;
        let winter = clock(day(2026, 12, 9), 18, 0, 0);
        let summer = clock(day(2026, 7, 1), 18, 0, 0);
        let zones = [Zone::Pacific, Zone::Mountain, Zone::Central, Zone::Eastern];
        assert_eq!(zones.map(|zone| hours(zone, winter)), [-8, -7, -6, -5]);
        assert_eq!(zones.map(|zone| hours(zone, summer)), [-7, -6, -5, -4]);
        assert_eq!(Zone::Eastern.shows(winter), (day(2026, 12, 9), 13 * 60));
        // It begins at 2:00 by the zone's clock, which is then 3:00.
        let march = day(2026, 3, 8);
        assert_eq!(hours(Zone::Eastern, clock(march, 6, 59, 0)), -5);
        assert_eq!(hours(Zone::Eastern, clock(march, 7, 0, 0)), -4);
        assert_eq!(hours(Zone::Pacific, clock(march, 9, 59, 0)), -8);
        assert_eq!(hours(Zone::Pacific, clock(march, 10, 0, 0)), -7);
        // And ends at 2:00, which is then 1:00 again.
        let november = day(2026, 11, 1);
        assert_eq!(hours(Zone::Eastern, clock(november, 5, 59, 0)), -4);
        assert_eq!(hours(Zone::Eastern, clock(november, 6, 0, 0)), -5);
        assert_eq!(hours(Zone::Central, clock(day(2026, 10, 31), 23, 0, 0)), -5);
        // This machine's zone is as far ahead as the machine says.
        assert_eq!(Zone::Here.ahead(clock(march, 12, 0, 2)), 7200);
        // 2027: March 14 and November 7.
        assert_eq!(hours(Zone::Eastern, clock(day(2027, 3, 13), 12, 0, 0)), -5);
        assert_eq!(hours(Zone::Eastern, clock(day(2027, 3, 14), 12, 0, 0)), -4);
        assert_eq!(hours(Zone::Eastern, clock(day(2027, 11, 6), 12, 0, 0)), -4);
        assert_eq!(hours(Zone::Eastern, clock(day(2027, 11, 7), 12, 0, 0)), -5);
    }

    /// A month's season.
    #[test]
    fn the_seasons_go_by_the_month() {
        let seasons = [2, 3, 5, 6, 8, 9, 11, 12, 1].map(Season::of);
        let (spring, summer, fall, winter) =
            (Season::Spring, Season::Summer, Season::Fall, Season::Winter);
        assert_eq!(
            seasons,
            [winter, spring, spring, summer, summer, fall, fall, winter, winter]
        );
    }

    fn found(text: &str) -> Vec<(&str, Kind)> {
        let tags = tags(text.as_bytes());
        tags.into_iter()
            .map(|tag| (&text[tag.at], tag.kind))
            .collect()
    }

    /// The tags that otled knows, where they are and what each says.
    #[test]
    fn the_tags_in_a_text() {
        let wednesday = day(2026, 12, 9);
        assert_eq!(
            found("call back @261209 @bhe, then (@spring) @261209_1500 @!261209 @!"),
            [
                ("@261209", Kind::Date(wednesday, None)),
                ("@bhe", Kind::Hours(Zone::Eastern)),
                ("@spring", Kind::Season(Season::Spring)),
                ("@261209_1500", Kind::Date(wednesday, Some(900))),
                ("@!261209", Kind::Done(Some(wednesday))),
                ("@!", Kind::Done(None)),
            ]
        );
        assert_eq!(
            found("@bh @bhw @bhm @bhc @summer @fall @winter. @BH @Spring"),
            [
                ("@bh", Kind::Hours(Zone::Here)),
                ("@bhw", Kind::Hours(Zone::Pacific)),
                ("@bhm", Kind::Hours(Zone::Mountain)),
                ("@bhc", Kind::Hours(Zone::Central)),
                ("@summer", Kind::Season(Season::Summer)),
                ("@fall", Kind::Season(Season::Fall)),
                ("@winter", Kind::Season(Season::Winter)),
                ("@BH", Kind::Hours(Zone::Here)),
                ("@Spring", Kind::Season(Season::Spring)),
            ]
        );
        assert_eq!(tags(b"x @bh")[0].at, 2..5);
    }

    /// A word that is none of otled's, a day that the calendar does not have,
    /// and an `@` that begins no word are no tags.
    #[test]
    fn what_is_no_tag() {
        for text in [
            "@walmart @bhx @springs @wed @12/9 @tomorrow",
            "@261309 @260230 @26129 @2612090 @261209_2460 @261209_150",
            "@20261309 @20260230 @202612090 @2026129 @20261209_2460",
            "@!2026 @!! @!x @ @@bh @_bh",
            "joe@bh mail@spring.example a@!",
            "@spring-cleaning @bh/2 @bh@bhe @fall_back",
            "https://example.com/@bh ~/notes/@spring",
            "",
        ] {
            assert!(found(text).is_empty(), "{text}");
        }
        // What ends a sentence or closes a bracket ends a tag.
        assert_eq!(
            found("(@bh) [@bh] \"@bh\" @bh. @bh, @bh; @bh: @bh?").len(),
            8
        );
    }

    /// The words that become a date when they are typed, on Monday, December
    /// 7, 2026.
    #[test]
    fn the_day_that_a_typed_word_stands_for() {
        let today = day(2026, 12, 7);
        let typed = |word: &str| typed_day(word.as_bytes(), today);
        assert_eq!(typed("today"), Some(today));
        assert_eq!(typed("tomorrow"), Some(day(2026, 12, 8)));
        // A day of the week is its next occurrence, and today counts.
        assert_eq!(typed("mon"), Some(today));
        assert_eq!(typed("wed"), Some(day(2026, 12, 9)));
        assert_eq!(typed("Wednesday"), Some(day(2026, 12, 9)));
        assert_eq!(typed("sun"), Some(day(2026, 12, 13)));
        assert_eq!(typed("SAT"), Some(day(2026, 12, 12)));
        // A month and day get the year that puts them today or ahead.
        assert_eq!(typed("12/9"), Some(day(2026, 12, 9)));
        assert_eq!(typed("12/7"), Some(today));
        assert_eq!(typed("12/6"), Some(day(2027, 12, 6)));
        assert_eq!(typed("1/5"), Some(day(2027, 1, 5)));
        assert_eq!(typed_day(b"2/29", day(2096, 3, 1)), Some(day(2104, 2, 29)));
        assert_eq!(typed("02/29"), Some(day(2028, 2, 29)));
        // With a year they are that day, ahead or not.
        assert_eq!(typed("12/9/27"), Some(day(2027, 12, 9)));
        assert_eq!(typed("3/1/2025"), Some(day(2025, 3, 1)));
        for word in [
            "",
            "wedn",
            "we",
            "yesterday",
            "13/1",
            "2/30",
            "12/",
            "/9",
            "12/9/7",
            "12/9/027",
            "1/2/3/4",
            "123/1",
            "12-9",
            "spring",
            "20261209",
        ] {
            assert_eq!(typed(word), None, "{word}");
        }
        assert_eq!(dated(day(2026, 12, 9)), "@261209");
        assert_eq!(dated(day(2027, 1, 5)), "@270105");
        assert_eq!(done(day(2026, 12, 9)), "@!261209");
        assert_eq!(
            kind(&done(today).as_bytes()[1..]),
            Some(Kind::Done(Some(today)))
        );
        // The tag that a typed word becomes, with the sign that it has.
        let tag = |word: &str| typed_tag(word.as_bytes(), today);
        assert_eq!(tag("wed").as_deref(), Some("@261209"));
        assert_eq!(tag("<wed").as_deref(), Some("@<261209"));
        assert_eq!(tag(">12/9").as_deref(), Some("@>261209"));
        assert_eq!(tag("<tomorrow").as_deref(), Some("@<261208"));
        for word in [
            "<",
            ">",
            "<<wed",
            "><wed",
            "!wed",
            "<spring",
            "<20261209",
            "w<ed",
        ] {
            assert_eq!(tag(word), None, "{word}");
        }
    }

    /// The machine's own clock gives a moment that is this year or later.
    #[test]
    fn a_clock_of_the_machine_s_time() {
        let now = Clock::of(SystemTime::now());
        assert!(now.today() >= day(2026, 1, 1));
        assert!(now.ahead.abs() <= 14 * 3600);
        use std::time::{Duration, UNIX_EPOCH};
        assert_eq!(Clock::of(UNIX_EPOCH).utc, 0);
        let just_before = UNIX_EPOCH - Duration::from_nanos(1);
        assert_eq!(Clock::of(just_before).utc, -1);
        assert_eq!(
            versions::stamp(just_before),
            versions::stamp(UNIX_EPOCH - Duration::from_secs(1))
        );
    }
}
