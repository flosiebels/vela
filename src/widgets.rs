//! Inline answers. Parsing a query never starts a network request or controls another app.
use crate::{
    calc, color::Color,
    lang::{self, t},
};
use objc2_foundation::{NSDate, NSDateFormatter, NSLocale, NSString, NSTimeZone};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

pub mod player;
pub mod weather;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Clock,
    Color,
    Weather,
    Currency,
    Units,
    Music,
    Spotify,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    Previous,
    Toggle,
    Next,
    Seek(u32),
}

#[derive(Clone, Debug)]
pub enum Reading {
    Clocks(Vec<Clock>),
    Color(Color),
    Conversion { result: String, reverse: String, inverse: Option<String> },
    Weather(Box<weather::Observation>),
}

#[derive(Clone, Debug)]
pub enum Action {
    Copy(Reading),
    Weather(String),
    Rates { amount: f64, from: String, to: String, reverse: String },
    Control(Control),
    None,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Ready,
    Pending,
    Failed,
}

#[derive(Clone, Debug)]
pub struct Widget {
    pub kind: Kind,
    pub title: String,
    pub detail: String,
    pub action: Action,
    pub status: Status,
    pub playback: Option<player::Playback>,
}

impl Widget {
    fn new(kind: Kind, title: impl Into<String>, detail: impl Into<String>, action: Action) -> Self {
        Self { kind, title: title.into(), detail: detail.into(), action, status: Status::Ready, playback: None }
    }

    pub fn units(source: String, result: String, reverse: String) -> Self {
        Self::new(Kind::Units, decimal(source), t("widget.units"), Action::Copy(Reading::Conversion { result: decimal(result), reverse, inverse: None }))
    }

    pub fn reverse(&self) -> Option<String> {
        match &self.action {
            Action::Copy(Reading::Conversion { reverse, .. }) | Action::Rates { reverse, .. } => Some(reverse.clone()),
            _ => None,
        }
    }

    // Only the explicit Swap action can reuse the result. Editing the
    // search (even back to the same pair) starts a fresh, offline query.
    pub fn reuse_rates(&mut self, previous: &Self) {
        if let Action::Rates { reverse, .. } = &self.action
            && let Action::Copy(Reading::Conversion { result, inverse: Some(inverse), .. }) = &previous.action
        {
            self.action = Action::Copy(Reading::Conversion { result: inverse.clone(), reverse: reverse.clone(), inverse: Some(result.clone()) });
            self.detail.clone_from(&previous.detail);
        }
    }

    pub fn copy_text(&self) -> Option<String> {
        match &self.action {
            Action::Copy(Reading::Clocks(clocks)) if clocks.len() == 1 => Some(clocks[0].time.clone()),
            Action::Copy(Reading::Clocks(clocks)) => Some(clocks.iter().map(|c| format!("{}  {}  ·  {}", c.name, c.time, c.date)).collect::<Vec<_>>().join("\n")),
            Action::Copy(Reading::Color(color)) => Some(color.formats[color.preferred].clone()),
            Action::Copy(Reading::Conversion { result, .. }) => Some(result.clone()),
            Action::Copy(Reading::Weather(w)) => {
                let mut text = format!("{}  ·  {}", w.temperature(), self.title);
                if let Some(date) = w.selected_date() {
                    text.push_str("  ·  ");
                    text.push_str(date);
                }
                Some(text)
            }
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        if self.status == Status::Pending {
            return "";
        }
        match self.action {
            Action::Copy(Reading::Color(ref color)) => match color.preferred {
                0 => t("widget.copy_hex"),
                1 => t("widget.copy_rgb"),
                _ => t("widget.copy_hsl"),
            },
            Action::Copy(_) => t("action.copy"),
            Action::Weather(_) | Action::Rates { .. } => t("widget.lookup"),
            Action::Control(Control::Previous) => t("widget.previous"),
            Action::Control(Control::Next) => t("widget.next"),
            Action::Control(_) => match &self.playback {
                Some(track) if track.playing => t("widget.pause"),
                Some(_) => t("widget.play"),
                None => t("widget.toggle"),
            },
            Action::None => "",
        }
    }

    // Run explicit actions off the UI thread. A transport button or shortcut
    // overrides only this invocation, preserving the query's Return action.
    pub fn run(mut self, control: Option<Control>) -> Self {
        let result = match &self.action {
            Action::Weather(city) => weather::lookup(city),
            Action::Rates { .. } => fetch("https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml").and_then(|xml| self.exchange(&xml)),
            Action::Control(command) => {
                self.playback = player::read(self.kind, Some(control.unwrap_or(*command)));
                self.status = if self.playback.is_some() { Status::Ready } else { Status::Failed };
                return self;
            }
            _ => return self,
        };
        self.complete(result);
        self
    }

    fn exchange(&self, xml: &str) -> Option<(String, String, Reading)> {
        let Action::Rates { amount, from, to, reverse } = &self.action else { return None };
        let (result, date, inverse) = convert(xml, *amount, from, to)?;
        Some((self.title.clone(), date, Reading::Conversion { result, reverse: reverse.clone(), inverse }))
    }

    fn complete(&mut self, result: Option<(String, String, Reading)>) {
        if let Some((title, detail, reading)) = result {
            self.title = title;
            self.detail = detail;
            self.action = Action::Copy(reading);
            self.status = Status::Ready;
        } else {
            // Retain the original request and provider so Return can retry it.
            self.status = Status::Failed;
        }
    }

    // Only used in --shot. No player, user location or network access.
    pub fn pose(&mut self, state: &str) {
        let mut fields = state.split(':');
        match fields.next().unwrap_or_default() {
            "pending" => self.status = Status::Pending,
            "failed" => self.status = Status::Failed,
            "sample" => match &self.action {
                Action::Rates { .. } => self.complete(self.exchange(r#"<Cube time="2026-06-11"><Cube currency="USD" rate="1.15"/></Cube>"#)),
                Action::Control(_) => self.playback = player::Playback::parse(
                    r#"{"playing":true,"title":"Northern Lights","artist":"Silva Grey","position":82,"duration":212}"#),
                Action::Weather(city) => {
                    let code = fields.next().and_then(|code| code.parse::<u32>().ok()).unwrap_or(2);
                    let day = fields.next() != Some("night");
                    self.complete(weather::sample(city, code, day));
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn place_name(text: &str) -> &str {
    match text.split_once(char::is_whitespace) {
        Some((word, place)) if word.eq_ignore_ascii_case("in") => place.trim(),
        _ if text.eq_ignore_ascii_case("in") => "",
        _ => text,
    }
}

pub fn search(query: &str) -> Option<Widget> {
    let query = query.trim();
    if let Some(color) = Color::parse(query) {
        return Some(Widget::new(Kind::Color, "", "", Action::Copy(Reading::Color(color))));
    }
    let (word, rest) = query.split_once(char::is_whitespace).unwrap_or((query, ""));
    let word = word.to_lowercase();
    let rest = rest.trim();
    let matches = |key| word == lang::english(key).to_lowercase() || word == t(key).to_lowercase();
    if matches("widget.time") || word == "clock" {
        return clock(rest);
    }
    if matches("widget.weather") {
        let city = place_name(rest);
        if city.is_empty() {
            return Some(Widget::new(Kind::Weather, t("widget.weather"), t("widget.city"), Action::None));
        }
        if city.chars().count() > 100 || !city.chars().any(char::is_alphabetic)
            || !city.chars().all(|c| c.is_alphanumeric() || " .,-’'".contains(c) || ('\u{300}'..='\u{36f}').contains(&c)) {
            return None;
        }
        return Some(Widget::new(Kind::Weather, city, "Open-Meteo", Action::Weather(city.into())));
    }
    let kind = if matches("widget.music") || word == "music" {
        Kind::Music
    } else if word == "spotify" && !rest.is_empty() {
        Kind::Spotify
    } else {
        return currency(query);
    };
    let control = match rest.to_ascii_lowercase().as_str() {
        "" | "controls" | "playpause" => Control::Toggle,
        "next" => Control::Next,
        "previous" | "prev" => Control::Previous,
        _ => return None,
    };
    let app = if kind == Kind::Spotify { "Spotify" } else { "Apple Music" };
    Some(Widget::new(kind, app, "", Action::Control(control)))
}

#[derive(Clone, Debug)]
pub struct Clock {
    pub name: String,
    pub date: String,
    pub time: String,
    pub seconds: u32,
}

fn clock(places: &str) -> Option<Widget> {
    let places = place_name(places);
    if places.matches(',').count() > 2 {
        return None;
    }
    let now = NSDate::date();
    let mut clocks = Vec::new();
    for place in places.split(',').map(str::trim) {
        if !places.is_empty() && place.is_empty() {
            return None;
        }
        clocks.push(clock_at(place, &now, places.contains(','))?);
    }
    Some(Widget::new(Kind::Clock, "", "", Action::Copy(Reading::Clocks(clocks))))
}

fn clock_at(place: &str, now: &NSDate, short: bool) -> Option<Clock> {
    static ZONES: LazyLock<Vec<String>> = LazyLock::new(|| NSTimeZone::knownTimeZoneNames().to_vec().iter().map(|name| name.to_string()).collect());
    let place = place.split_whitespace().collect::<Vec<_>>().join("_");
    let zone = if place.is_empty() || place.eq_ignore_ascii_case("local") {
        NSTimeZone::localTimeZone()
    } else if place.eq_ignore_ascii_case("utc") || place.eq_ignore_ascii_case("gmt") {
        NSTimeZone::timeZoneForSecondsFromGMT(0)
    } else {
        let name = ZONES.iter().find(|zone| zone.eq_ignore_ascii_case(&place) || zone.rsplit('/').next().is_some_and(|s| s.eq_ignore_ascii_case(&place)))?;
        NSTimeZone::timeZoneWithName(&NSString::from_str(name))?
    };
    let format = NSDateFormatter::new();
    format.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(&NSString::from_str(lang::code()))));
    format.setTimeZone(Some(&zone));
    let show = |pattern| {
        format.setDateFormat(Some(&NSString::from_str(pattern)));
        format.stringFromDate(now).to_string()
    };
    let name = if place.eq_ignore_ascii_case("utc") || place.eq_ignore_ascii_case("gmt") {
        place.to_ascii_uppercase()
    } else {
        zone.name().to_string().rsplit('/').next()?.replace('_', " ")
    };
    let offset = zone.secondsFromGMTForDate(now);
    let date = show(if short { "EEE d" } else { "EEEE, d MMM" });
    let detail = if matches!(name.as_str(), "UTC" | "GMT") { date } else { format!("{date}  ·  {}", utc_offset(offset)) };
    let seconds = (now.timeIntervalSince1970() as isize + offset).rem_euclid(86400) as u32;
    Some(Clock { name, date: detail, time: show("HH:mm:ss"), seconds })
}

fn utc_offset(seconds: isize) -> String {
    if seconds == 0 {
        return "UTC".into();
    }
    let sign = if seconds < 0 { '−' } else { '+' };
    let minutes = seconds.unsigned_abs() / 60;
    let hours = minutes / 60;
    if minutes.is_multiple_of(60) { format!("UTC{sign}{hours}") } else { format!("UTC{sign}{hours}:{:02}", minutes % 60) }
}

fn currency(query: &str) -> Option<Widget> {
    let lower = query.to_ascii_lowercase();
    let (left, to) = [" to ", " in ", " -> ", " → ", " nach ", " zu ", " en ", " a "].iter().find_map(|sep| lower.rsplit_once(sep))?;
    let left = left.trim_end();
    let (text, from) = left.split_at_checked(left.len().checked_sub(3)?)?;
    let (from, to) = (from.to_ascii_uppercase(), to.trim().to_ascii_uppercase());
    let supported = |code: &str| {
        "EUR USD JPY CZK DKK GBP HUF PLN RON SEK CHF ISK NOK TRY AUD BRL CAD CNY HKD IDR ILS INR KRW MXN MYR NZD PHP SGD THB ZAR"
            .split_whitespace()
            .any(|c| c == code)
    };
    if !supported(&from) || !supported(&to) || from == to {
        return None;
    }
    let amount = if text.is_empty() { 1.0 } else { calc::amount(text.trim(), lang::code() == "en")? };
    let reverse = format!("{} {to} to {from}", text.trim()).trim_start().to_string();
    Some(Widget::new(Kind::Currency, format!("{} {from}", decimal(calc::shown(amount, 10))), "ECB", Action::Rates { amount, from, to, reverse }))
}

fn decimal(value: String) -> String {
    if lang::code() == "en" { value } else { value.replace('.', ",") }
}

fn convert(xml: &str, amount: f64, from: &str, to: &str) -> Option<(String, String, Option<String>)> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let day = doc.descendants().find(|n| n.has_attribute("time"))?;
    let rate = |code: &str| {
        if code == "EUR" {
            return Some(1.0);
        }
        day.children().find(|n| n.attribute("currency") == Some(code))?.attribute("rate")?.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0)
    };
    let (a, b) = (rate(from)?, rate(to)?);
    let money = |value: f64, currency: &str| {
        if !value.is_finite() {
            return None;
        }
        let number = if value.abs() >= 1e15 || value != 0.0 && value.abs() < 0.000001 {
            calc::shown(value, 6)
        } else if value != 0.0 && value.abs() < 0.01 {
            format!("{value:.6}")
        } else {
            format!("{value:.2}")
        };
        Some(format!("{} {currency}", decimal(number)))
    };
    Some((money(amount / a * b, to)?, format!("ECB  ·  {}", day.attribute("time")?), money(amount / b * a, from)))
}

// The app ignores SIGCHLD. Read bounded stdout before waiting, as in the
// updater, and let the JSON/XML parsers validate the response.
fn capture(command: &mut Command) -> Option<String> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut text = String::new();
    let read = child.stdout.take()?.take(131073).read_to_string(&mut text);
    let status = child.wait();
    read.ok()?;
    if text.len() > 131072 || text.is_empty() || status.is_ok_and(|status| !status.success()) {
        return None;
    }
    Some(text)
}

fn fetch(url: &str) -> Option<String> {
    capture(Command::new("/usr/bin/curl").args(["-q", "--fail", "--silent", "--max-time", "5", "--max-filesize", "131072", "--proto", "=https", "--", url]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_explicit() {
        assert!(matches!(search(" Weather ").unwrap().action, Action::None));
        assert!(matches!(search("Weather in São Paulo").unwrap().action, Action::Weather(city) if city == "São Paulo"));
        assert!(matches!(search("Spotify previous").unwrap().action, Action::Control(Control::Previous)));
        assert!(matches!(search("music next").unwrap().action, Action::Control(Control::Next)));
        assert!(matches!(search("1,000.50 USD to eur").unwrap().action, Action::Rates { amount, .. } if amount == 1000.5));
        for query in ["music lyrics", "music;quit", "weather https://example.com", "12 foo to usd", "USD in USD", "1/0 USD to EUR", "🌙 to eur"] {
            assert!(search(query).is_none(), "{query}");
        }
    }

    #[test]
    fn world_clock() {
        objc2::rc::autoreleasepool(|_| {
            for query in ["time", "time in berlin", "clock America/New_York", "time new york", "time UTC"] {
                let w = search(query).unwrap();
                assert_eq!(w.kind, Kind::Clock);
                assert!(w.copy_text().unwrap().contains(':'));
            }
            assert!(search("time machine").is_none());
            for query in ["time London,", "time ,Berlin", "time Tokyo,,London", "time Tokyo,Unknown", "time UTC,London,Tokyo,Berlin"] {
                assert!(search(query).is_none(), "{query}");
            }
        });
    }

    #[test]
    fn world_clocks_share_an_instant_and_copy_local_dates() {
        objc2::rc::autoreleasepool(|_| {
            let widget = search("time in UTC, New York, Asia/Tokyo").unwrap();
            let Action::Copy(Reading::Clocks(clocks)) = &widget.action else { panic!() };
            assert_eq!(clocks.len(), 3);
            assert_eq!(clocks[2].seconds, (clocks[0].seconds + 9 * 3600) % 86400);
            let text = widget.copy_text().unwrap();
            assert_eq!(text.lines().count(), 3);
            for (clock, line) in clocks.iter().zip(text.lines()) {
                assert!(line.starts_with(&clock.name) && line.contains(&clock.time) && line.ends_with(&clock.date));
            }
            assert_eq!(utc_offset(19800), "UTC+5:30");
            assert_eq!(utc_offset(-12600), "UTC−3:30");
        });
    }

    #[test]
    fn swapping_a_currency_reuses_only_an_explicit_lookup() {
        let mut original = search("10+13 EUR to USD").unwrap();
        let reverse = original.reverse().unwrap();
        assert_eq!(reverse, "10+13 USD to EUR");
        let mut swapped = search(&reverse).unwrap();
        swapped.reuse_rates(&original);
        assert!(swapped.copy_text().is_none());
        original.pose("sample");
        assert_eq!(original.copy_text().as_deref(), Some("26.45 USD"));
        swapped.reuse_rates(&original);
        assert_eq!(swapped.copy_text().as_deref(), Some("20.00 EUR"));
        assert_eq!(swapped.detail, original.detail);
        let mut again = search(&swapped.reverse().unwrap()).unwrap();
        assert!(again.copy_text().is_none());
        again.reuse_rates(&swapped);
        assert_eq!(again.copy_text(), original.copy_text());
    }

    #[test]
    fn failed_lookups_stay_retryable() {
        for query in ["weather Lisbon", "30 GBP to EUR"] {
            let mut widget = search(query).unwrap();
            widget.complete(None);
            assert_eq!(widget.status, Status::Failed);
            assert!(widget.copy_text().is_none());
            assert_eq!(widget.label(), t("widget.lookup"));
        }
    }

    #[test]
    fn forecast_copy_matches_the_selected_slot_and_unit() {
        objc2::rc::autoreleasepool(|_| {
            let mut widget = search("weather Berlin").unwrap();
            widget.pose("sample:0:night");
            let Action::Copy(Reading::Weather(w)) = &mut widget.action else { panic!() };
            w.toggle_forecast(weather::Forecast::Hourly);
            assert!(w.select(4));
            w.fahrenheit = true;
            assert_eq!(widget.copy_text().as_deref(), Some("46.8 °F  ·  Berlin, DE  ·  Fri 00:00"));
            let Action::Copy(Reading::Weather(w)) = &mut widget.action else { panic!() };
            w.toggle_forecast(weather::Forecast::Daily);
            assert!(w.select(1));
            assert_eq!(widget.copy_text().as_deref(), Some("45–66 °F  ·  Berlin, DE  ·  Fri 12 Jun"));
        });
    }

    #[test]
    fn euro_cross_rates_and_missing_data() {
        let xml = r#"<Cube time="2026-01-02"><Cube currency="USD" rate="1.25"/><Cube currency="JPY" rate="150"/><Cube currency="X" rate="0"/></Cube>"#;
        assert_eq!(convert(xml, 10.0, "USD", "EUR").unwrap().0, "8.00 EUR");
        assert_eq!(convert(xml, 10.0, "EUR", "USD").unwrap().0, "12.50 USD");
        assert_eq!(convert(xml, 10.0, "USD", "JPY").unwrap().0, "1200.00 JPY");
        assert!(convert(xml, 1.0, "USD", "CHF").is_none());
        assert!(convert(xml, 1.0, "X", "EUR").is_none());
        assert!(convert("", 1.0, "USD", "EUR").is_none());
    }

    #[test]
    #[ignore = "requests sample data from Open-Meteo and ECB"]
    fn live_lookups() {
        for query in ["weather Berlin", "25 USD to EUR"] {
            let w = search(query).unwrap().run(None);
            assert!(matches!(w.action, Action::Copy(_)), "{w:?}");
            if let Action::Copy(Reading::Weather(weather)) = &w.action {
                assert!(weather.has_sky());
                assert_eq!(weather.hours.len(), 8);
                assert_eq!(weather.days.len(), 6);
                assert!(weather.high_low().is_some());
            }
        }
    }
}
