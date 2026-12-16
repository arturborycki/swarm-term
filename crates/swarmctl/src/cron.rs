//! Cron schedules for `swarm.cron`: five fields (minute, hour, day of the
//! month, month, day of the week) in local time, or `@hourly`, `@daily`…

/// A parsed schedule: for each field, which values match.
#[derive(Debug, Clone)]
pub struct Schedule {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    /// Whether day of the month or of the week was given (not `*`): when both
    /// were, either one matching is enough, as in cron.
    days_set: bool,
    weekdays_set: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// Local time broken down, as the schedule needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tm {
    pub minute: u32,
    pub hour: u32,
    pub day: u32,
    pub month: u32,
    pub weekday: u32,
}

fn field(src: &str, what: &str, lo: u32, hi: u32, names: &[&str]) -> Result<(u64, bool), String> {
    let value = |s: &str| -> Result<u32, String> {
        let lower = s.to_ascii_lowercase();
        if let Some(i) = names.iter().position(|n| *n == lower) {
            return Ok(i as u32 + lo);
        }
        let n: u32 = s.parse().map_err(|_| format!("{what}: {s:?} isn't a number"))?;
        // Sunday is 0 or 7.
        let n = if what == "day of the week" && n == 7 { 0 } else { n };
        if n < lo || n > hi {
            return Err(format!("{what}: {n} is outside {lo}-{hi}"));
        }
        Ok(n)
    };
    let mut bits = 0u64;
    let restricted = src != "*";
    for part in src.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step: u32 = s.parse().map_err(|_| format!("{what}: bad step {s:?}"))?;
                if step == 0 {
                    return Err(format!("{what}: a step of 0"));
                }
                (r, step)
            }
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let a = value(range)?;
            // `5/15`: from 5 to the end, every 15.
            (a, if part.contains('/') { hi } else { a })
        };
        if a > b {
            return Err(format!("{what}: {a}-{b} runs backwards"));
        }
        let mut n = a;
        while n <= b {
            bits |= 1 << n;
            n += step;
        }
    }
    if bits == 0 {
        return Err(format!("{what}: {src:?} matches nothing"));
    }
    Ok((bits, restricted))
}

impl Schedule {
    pub fn parse(src: &str) -> Result<Schedule, String> {
        let src = src.trim();
        let expanded = match src {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            s if s.starts_with('@') => return Err(format!("unknown schedule {s:?} (@hourly, @daily, @weekly, @monthly, @yearly)")),
            s => s,
        };
        let f: Vec<&str> = expanded.split_whitespace().collect();
        if f.len() != 5 {
            return Err(format!("{src:?}: expected 5 fields (minute hour day month weekday), got {}", f.len()));
        }
        let (minutes, _) = field(f[0], "minute", 0, 59, &[])?;
        let (hours, _) = field(f[1], "hour", 0, 23, &[])?;
        let (days, days_set) = field(f[2], "day of the month", 1, 31, &[])?;
        let (months, _) = field(f[3], "month", 1, 12, &MONTHS)?;
        let (weekdays, weekdays_set) = field(f[4], "day of the week", 0, 7, &WEEKDAYS)?;
        // 7 was folded into 0 by `value`, but `*` and ranges up to 7 set bit 7.
        let weekdays = (weekdays | (weekdays >> 7)) & 0x7f;
        Ok(Schedule {
            minutes,
            hours: hours as u32,
            days: days as u32,
            months: months as u16,
            weekdays: weekdays as u8,
            days_set,
            weekdays_set,
        })
    }

    fn day_matches(&self, t: &Tm) -> bool {
        let day = self.days & (1 << t.day) != 0;
        let weekday = self.weekdays & (1 << t.weekday) != 0;
        match (self.days_set, self.weekdays_set) {
            (true, true) => day || weekday,
            (true, false) => day,
            (false, true) => weekday,
            (false, false) => true,
        }
    }

    pub fn matches(&self, t: &Tm) -> bool {
        self.minutes & (1 << t.minute) != 0 && self.hours & (1 << t.hour) != 0 && self.months & (1 << t.month) != 0 && self.day_matches(t)
    }

    /// The first whole minute after `after` (Unix seconds) that matches, in
    /// local time; None if nothing matches within about five years.
    pub fn next_after(&self, after: i64) -> Option<i64> {
        let mut t = (after.div_euclid(60) + 1) * 60;
        let end = t + 5 * 366 * 24 * 3600;
        while t < end {
            let tm = local(t)?;
            if self.months & (1 << tm.month) == 0 || !self.day_matches(&tm) {
                // On to the next day.
                t += 60 * (60 * (23 - tm.hour as i64) + (60 - tm.minute as i64));
                continue;
            }
            if self.matches(&tm) {
                return Some(t);
            }
            if self.hours & (1 << tm.hour) == 0 {
                t += 60 * (60 - tm.minute as i64);
            } else {
                t += 60;
            }
        }
        None
    }
}

/// Minutes since midnight, local time.
pub fn minute_of_day() -> u32 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    local(now).map(|t| t.hour * 60 + t.minute).unwrap_or(0)
}

/// Unix seconds as local time.
pub fn local(t: i64) -> Option<Tm> {
    let tt = t as libc::time_t;
    let mut out: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call; localtime_r is thread safe.
    let r = unsafe { libc::localtime_r(&tt, &mut out) };
    if r.is_null() {
        return None;
    }
    Some(Tm {
        minute: out.tm_min as u32,
        hour: out.tm_hour as u32,
        day: out.tm_mday as u32,
        month: out.tm_mon as u32 + 1,
        weekday: out.tm_wday as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tm(minute: u32, hour: u32, day: u32, month: u32, weekday: u32) -> Tm {
        Tm { minute, hour, day, month, weekday }
    }

    #[test]
    fn fields_ranges_steps_and_names() {
        let s = Schedule::parse("*/15 9-17 * * mon-fri").unwrap();
        assert!(s.matches(&tm(30, 9, 3, 6, 1)));
        assert!(!s.matches(&tm(31, 9, 3, 6, 1)));
        assert!(!s.matches(&tm(0, 18, 3, 6, 1)));
        assert!(!s.matches(&tm(0, 10, 3, 6, 0)));
        let s = Schedule::parse("0 0 1 jan,jul *").unwrap();
        assert!(s.matches(&tm(0, 0, 1, 7, 3)));
        assert!(!s.matches(&tm(0, 0, 1, 8, 3)));
        // Sunday as 7; day of the month or of the week.
        let s = Schedule::parse("0 12 15 * 7").unwrap();
        assert!(s.matches(&tm(0, 12, 2, 5, 0)));
        assert!(s.matches(&tm(0, 12, 15, 5, 3)));
        assert!(!s.matches(&tm(0, 12, 16, 5, 3)));
        assert!(Schedule::parse("@daily").unwrap().matches(&tm(0, 0, 9, 9, 2)));
        assert!(Schedule::parse("5/20 * * * *").unwrap().matches(&tm(45, 1, 1, 1, 1)));
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(Schedule::parse("* * * *").unwrap_err().contains("5 fields"));
        assert!(Schedule::parse("60 * * * *").unwrap_err().contains("outside 0-59"));
        assert!(Schedule::parse("*/0 * * * *").unwrap_err().contains("step of 0"));
        assert!(Schedule::parse("@often").unwrap_err().contains("unknown"));
        assert!(Schedule::parse("5-1 * * * *").unwrap_err().contains("backwards"));
    }

    #[test]
    fn next_is_a_later_matching_minute() {
        let now = 1_765_000_000;
        let s = Schedule::parse("*/5 * * * *").unwrap();
        let next = s.next_after(now).unwrap();
        assert!(next > now && next - now <= 300 && next % 60 == 0);
        assert_eq!(local(next).unwrap().minute % 5, 0);
        let s = Schedule::parse("30 4 * * *").unwrap();
        let next = s.next_after(now).unwrap();
        let t = local(next).unwrap();
        assert_eq!((t.hour, t.minute), (4, 30));
        assert!(next - now <= 25 * 3600);
        // February 30th never comes.
        assert_eq!(Schedule::parse("0 0 30 2 *").unwrap().next_after(now), None);
    }
}
