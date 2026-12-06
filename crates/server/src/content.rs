//! What each endpoint says. Pure functions of their inputs, so they are easy to test.

use std::path::Path;

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike};

#[derive(Debug, Clone)]
pub struct WeatherNow {
    /// A Home Assistant weather condition, e.g. `partlycloudy`.
    pub condition: String,
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct DayForecast {
    pub condition: Option<String>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub precip_chance: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct CalEvent {
    pub title: String,
    /// Set for timed events.
    pub start: Option<DateTime<Local>>,
    /// Set for all-day events.
    pub all_day_date: Option<NaiveDate>,
}

#[derive(Debug, Clone)]
pub struct Story {
    pub title: String,
    pub body: String,
}

/// Words for Home Assistant's weather conditions, phrased to follow "it's".
pub fn condition_phrase(condition: &str) -> &'static str {
    match condition {
        "clear-night" => "clear",
        "cloudy" => "cloudy",
        "exceptional" => "doing something unusual",
        "fog" => "foggy",
        "hail" => "hailing",
        "lightning" => "stormy, with lightning",
        "lightning-rainy" => "stormy and rainy",
        "partlycloudy" => "partly cloudy",
        "pouring" => "pouring rain",
        "rainy" => "rainy",
        "snowy" => "snowy",
        "snowy-rainy" => "sleety",
        "sunny" => "sunny",
        "windy" | "windy-variant" => "windy",
        _ => "",
    }
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// "Saturday, December 6th".
pub fn spoken_date(d: NaiveDate) -> String {
    format!(
        "{}, {} {}",
        d.format("%A"),
        d.format("%B"),
        ordinal(d.day())
    )
}

/// "9 AM", "5:30 PM", "noon".
pub fn spoken_time(t: DateTime<Local>) -> String {
    let (h, m) = (t.hour(), t.minute());
    if h == 12 && m == 0 {
        return "noon".into();
    }
    let ampm = if h < 12 { "AM" } else { "PM" };
    let h12 = match h % 12 {
        0 => 12,
        h => h,
    };
    if m == 0 {
        format!("{h12} {ampm}")
    } else {
        format!("{h12}:{m:02} {ampm}")
    }
}

fn greeting(hour: u32) -> &'static str {
    match hour {
        0..=11 => "Good morning",
        12..=16 => "Good afternoon",
        _ => "Good evening",
    }
}

fn list_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn describe_events(events: &[CalEvent]) -> Vec<String> {
    let mut sorted: Vec<&CalEvent> = events.iter().collect();
    // All-day events first, then by start time.
    sorted.sort_by_key(|e| e.start);
    sorted
        .into_iter()
        .map(|e| match e.start {
            Some(t) => format!("{} at {}", e.title.trim(), spoken_time(t)),
            None => e.title.trim().to_string(),
        })
        .collect()
}

pub fn morning_text(
    now: DateTime<Local>,
    listener: &str,
    weather: Option<&WeatherNow>,
    forecast: Option<&DayForecast>,
    events: Option<&[CalEvent]>,
) -> String {
    let mut parts = Vec::new();
    let who = if listener.trim().is_empty() {
        String::new()
    } else {
        format!(", {}", listener.trim())
    };
    parts.push(format!(
        "{}{who}! Today is {}.",
        greeting(now.hour()),
        spoken_date(now.date_naive())
    ));

    if let Some(w) = weather {
        let cond = condition_phrase(&w.condition);
        match (w.temperature, cond.is_empty()) {
            (Some(t), false) => {
                parts.push(format!("Right now it's {} degrees and {cond}.", t.round()))
            }
            (Some(t), true) => parts.push(format!("Right now it's {} degrees.", t.round())),
            (None, false) => parts.push(format!("Right now it's {cond}.")),
            (None, true) => {}
        }
    }
    if let Some(f) = forecast {
        let mut s = String::new();
        match (f.high, f.low) {
            (Some(h), Some(l)) => {
                s = format!(
                    "Today, expect a high of {} and a low of {}",
                    h.round(),
                    l.round()
                )
            }
            (Some(h), None) => s = format!("Today, expect a high of {}", h.round()),
            _ => {}
        }
        if let Some(p) = f.precip_chance.filter(|p| *p >= 20.0) {
            if s.is_empty() {
                s = format!("There's a {} percent chance of rain today", p.round());
            } else {
                s.push_str(&format!(", with a {} percent chance of rain", p.round()));
            }
        }
        if !s.is_empty() {
            parts.push(format!("{s}."));
        }
        if f.precip_chance.is_some_and(|p| p >= 50.0) {
            parts.push("Don't forget a raincoat!".into());
        } else if f.high.is_some_and(|h| h < 45.0) {
            parts.push("It's chilly, so wear a warm jacket.".into());
        }
    }
    match events {
        Some([]) => parts.push("There's nothing on the family calendar today.".into()),
        Some(ev) => parts.push(format!(
            "On the calendar today: {}.",
            list_and(&describe_events(ev))
        )),
        None => {}
    }
    parts.push("Have a wonderful day!".into());
    parts.join(" ")
}

pub fn bedtime_text(now: DateTime<Local>, listener: &str, tomorrow: Option<&[CalEvent]>) -> String {
    let who = if listener.trim().is_empty() {
        String::new()
    } else {
        format!(", {}", listener.trim())
    };
    let mut parts = vec![format!(
        "Good night{who}. It's time to get cozy and get ready for sleep."
    )];
    let tomorrow_date = now.date_naive().succ_opt().unwrap_or(now.date_naive());
    parts.push(format!("Tomorrow is {}.", spoken_date(tomorrow_date)));
    match tomorrow {
        Some(ev) if !ev.is_empty() => parts.push(format!(
            "Tomorrow you have {}.",
            list_and(&describe_events(ev))
        )),
        _ => {}
    }
    parts.push(
        "Let's take three slow breaths together. Breathe in... and out. \
         Breathe in... and out. One more. Breathe in... and out."
            .into(),
    );
    parts.push(
        "Let your arms get heavy, and your legs get heavy. \
         Think of one nice thing that happened today. \
         Sleep well, and sweet dreams."
            .into(),
    );
    parts.join(" ")
}

pub fn test_text(now: DateTime<Local>) -> String {
    format!(
        "This is a test from yoto stream. It is {} on {}. If you can hear this, streaming works.",
        spoken_time(now),
        spoken_date(now.date_naive())
    )
}

/// Built-in stories, used when no `stories_dir` is configured.
pub fn builtin_stories() -> Vec<Story> {
    vec![
        Story {
            title: "The Moon Who Lost Her Glow".into(),
            body: "Once upon a time, the Moon woke up and found that her glow had gone. \
                   She looked behind the clouds, and under the hills, and inside the sea. \
                   At last a small owl said, \"Your glow isn't lost. You gave it to the night, \
                   so everyone could find their way home.\" The Moon smiled, and as she smiled, \
                   she began to shine again. The end."
                .into(),
        },
        Story {
            title: "The Turtle Who Wanted to Race".into(),
            body: "A little turtle named Pip wanted to race the rabbits. Everyone laughed, \
                   but Pip practiced every day. On race day the rabbits ran off fast, then \
                   stopped to nap in the sun. Pip kept going, step by step, and crossed the \
                   finish line first. \"Slow and steady,\" said Pip, \"and never give up.\" The end."
                .into(),
        },
        Story {
            title: "The Dragon Who Was Afraid of the Dark".into(),
            body: "High on a mountain lived a dragon named Ember who was afraid of the dark. \
                   Every night she breathed a tiny flame to keep the shadows away. One night \
                   she saw a field of fireflies, blinking and dancing. \"The dark isn't empty,\" \
                   she whispered, \"it's full of little lights.\" From then on, Ember wasn't \
                   afraid anymore. The end."
                .into(),
        },
    ]
}

/// Reads `.txt` stories from a directory, sorted by file name. The first non-empty line is the
/// title and the rest is the body.
pub fn load_stories(dir: &Path) -> std::io::Result<Vec<Story>> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "txt"))
        .collect();
    paths.sort();
    let mut stories = Vec::new();
    for p in paths {
        let text = std::fs::read_to_string(&p)?;
        let mut lines = text.lines().skip_while(|l| l.trim().is_empty());
        let Some(title) = lines.next() else { continue };
        let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
        if !body.is_empty() {
            stories.push(Story {
                title: title.trim().to_string(),
                body,
            });
        }
    }
    Ok(stories)
}

/// The story for a given day: rotates one per day, so the same story plays all day.
pub fn story_for_day(stories: &[Story], day: NaiveDate) -> Option<&Story> {
    if stories.is_empty() {
        return None;
    }
    Some(&stories[day.num_days_from_ce().unsigned_abs() as usize % stories.len()])
}

pub fn story_text(story: &Story) -> String {
    format!(
        "Here's a story. {}. {}",
        story.title.trim_end_matches('.'),
        story.body
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn ordinals_and_dates() {
        assert_eq!(ordinal(1), "1st");
        assert_eq!(ordinal(2), "2nd");
        assert_eq!(ordinal(3), "3rd");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(12), "12th");
        assert_eq!(ordinal(22), "22nd");
        assert_eq!(
            spoken_date(NaiveDate::from_ymd_opt(2026, 12, 6).unwrap()),
            "Sunday, December 6th"
        );
    }

    #[test]
    fn times() {
        assert_eq!(spoken_time(at(2026, 12, 6, 9, 0)), "9 AM");
        assert_eq!(spoken_time(at(2026, 12, 6, 17, 30)), "5:30 PM");
        assert_eq!(spoken_time(at(2026, 12, 6, 12, 0)), "noon");
        assert_eq!(spoken_time(at(2026, 12, 6, 0, 5)), "12:05 AM");
    }

    #[test]
    fn morning_with_everything() {
        let w = WeatherNow {
            condition: "partlycloudy".into(),
            temperature: Some(43.4),
        };
        let f = DayForecast {
            condition: Some("rainy".into()),
            high: Some(55.0),
            low: Some(40.6),
            precip_chance: Some(70.0),
        };
        let ev = vec![
            CalEvent {
                title: "Soccer".into(),
                start: Some(at(2026, 12, 6, 9, 0)),
                all_day_date: None,
            },
            CalEvent {
                title: "Pizza night".into(),
                start: Some(at(2026, 12, 6, 17, 30)),
                all_day_date: None,
            },
            CalEvent {
                title: "Grandma visiting".into(),
                start: None,
                all_day_date: NaiveDate::from_ymd_opt(2026, 12, 6),
            },
        ];
        let text = morning_text(at(2026, 12, 6, 7, 0), "kids", Some(&w), Some(&f), Some(&ev));
        assert_eq!(
            text,
            "Good morning, kids! Today is Sunday, December 6th. Right now it's 43 degrees and \
             partly cloudy. Today, expect a high of 55 and a low of 41, with a 70 percent chance \
             of rain. Don't forget a raincoat! On the calendar today: Grandma visiting, Soccer at \
             9 AM, and Pizza night at 5:30 PM. Have a wonderful day!"
        );
    }

    #[test]
    fn morning_with_nothing_available() {
        let text = morning_text(at(2026, 12, 6, 7, 0), "", None, None, None);
        assert_eq!(
            text,
            "Good morning! Today is Sunday, December 6th. Have a wonderful day!"
        );
    }

    #[test]
    fn morning_empty_calendar_and_cold() {
        let f = DayForecast {
            high: Some(40.0),
            low: None,
            precip_chance: Some(5.0),
            condition: None,
        };
        let text = morning_text(at(2026, 12, 6, 7, 0), "", None, Some(&f), Some(&[]));
        assert!(text.contains("Today, expect a high of 40."));
        assert!(text.contains("warm jacket"));
        assert!(text.contains("nothing on the family calendar"));
        assert!(!text.contains("chance of rain"));
    }

    #[test]
    fn bedtime_mentions_tomorrow() {
        let ev = vec![CalEvent {
            title: "Swim lesson".into(),
            start: Some(at(2026, 12, 7, 10, 0)),
            all_day_date: None,
        }];
        let text = bedtime_text(at(2026, 12, 6, 19, 30), "kids", Some(&ev));
        assert!(text.starts_with("Good night, kids."));
        assert!(text.contains("Tomorrow is Monday, December 7th."));
        assert!(text.contains("Tomorrow you have Swim lesson at 10 AM."));
    }

    #[test]
    fn stories_rotate_daily() {
        let s = builtin_stories();
        let d = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        let a = story_for_day(&s, d).unwrap().title.clone();
        let b = story_for_day(&s, d.succ_opt().unwrap())
            .unwrap()
            .title
            .clone();
        assert_ne!(a, b);
        assert_eq!(story_for_day(&s, d).unwrap().title, a);
        assert!(story_for_day(&[], d).is_none());
    }

    #[test]
    fn loads_story_files() {
        let dir = std::env::temp_dir().join(format!("yoto-stories-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.txt"), "\nSecond\nBody two.\n").unwrap();
        std::fs::write(dir.join("a.txt"), "First\nBody one.\nMore.\n").unwrap();
        std::fs::write(dir.join("ignored.md"), "Nope\nNope").unwrap();
        std::fs::write(dir.join("c.txt"), "Title only\n").unwrap();
        let s = load_stories(&dir).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].title, "First");
        assert_eq!(s[0].body, "Body one.\nMore.");
        assert_eq!(s[1].title, "Second");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
