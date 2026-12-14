//! Inline answers. Parsing a query never starts a network request or controls another app.
use crate::{
    calc,
    lang::{self, t},
};
use objc2_foundation::{NSDate, NSDateFormatter, NSLocale, NSString, NSTimeZone};
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use url::Url;

pub mod player;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Clock,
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
pub enum Action {
    Copy,
    Weather(String),
    Rates { amount: f64, from: String, to: String },
    Control(Control),
    None,
}

#[derive(Clone, Debug)]
pub struct Widget {
    pub kind: Kind,
    pub title: String,
    pub detail: String,
    pub action: Action,
    pub playback: Option<player::Playback>,
}

impl Widget {
    fn new(kind: Kind, title: impl Into<String>, detail: impl Into<String>, action: Action) -> Self {
        Self { kind, title: title.into(), detail: detail.into(), action, playback: None }
    }

    pub fn units(value: String) -> Self {
        Self::new(Kind::Units, value, t("widget.units"), Action::Copy)
    }

    pub fn label(&self) -> &'static str {
        match self.action {
            Action::Copy => t("action.copy"),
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

    // Only dispatched by an explicit click or Return. This can block, so run off the UI thread.
    pub fn run(mut self) -> Self {
        let result = match &self.action {
            Action::Weather(city) => weather(city),
            Action::Rates { amount, from, to } => {
                fetch("https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml").and_then(|xml| convert(&xml, *amount, from, to))
            }
            Action::Control(command) => {
                self.playback = player::read(self.kind, Some(*command));
                self.detail = if self.playback.is_some() { String::new() } else { t("widget.failed").into() };
                self.action = Action::Control(Control::Toggle);
                return self;
            }
            _ => return self,
        };
        if let Some((title, detail)) = result {
            self.title = title;
            self.detail = detail;
            self.action = Action::Copy;
        } else {
            self.detail = t("widget.failed").into();
        }
        self
    }
}

pub fn search(query: &str) -> Option<Widget> {
    let query = query.trim();
    let (word, rest) = query.split_once(char::is_whitespace).unwrap_or((query, ""));
    let word = word.to_lowercase();
    let rest = rest.trim();
    let matches = |key| word == lang::english(key).to_lowercase() || word == t(key).to_lowercase();
    if matches("widget.time") || word == "clock" {
        return clock(rest);
    }
    if matches("widget.weather") {
        let city = rest.strip_prefix("in ").unwrap_or(rest).trim();
        if city.is_empty() {
            return Some(Widget::new(Kind::Weather, t("widget.weather"), t("widget.city"), Action::None));
        }
        if city.chars().count() > 100 || !city.chars().all(|c| c.is_alphanumeric() || " .,-’'".contains(c)) {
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

fn clock(place: &str) -> Option<Widget> {
    static ZONES: LazyLock<Vec<String>> = LazyLock::new(|| NSTimeZone::knownTimeZoneNames().to_vec().iter().map(|name| name.to_string()).collect());
    let place = place.strip_prefix("in ").unwrap_or(place).replace(' ', "_");
    let zone = if place.is_empty() {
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
    let now = NSDate::date();
    let show = |pattern| {
        format.setDateFormat(Some(&NSString::from_str(pattern)));
        format.stringFromDate(&now).to_string()
    };
    let name = zone.name().to_string().replace('_', " ");
    Some(Widget::new(Kind::Clock, show("HH:mm:ss"), format!("{name}  ·  {}", show("EEE, d MMM")), Action::Copy))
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
    Some(Widget::new(Kind::Currency, format!("{from} → {to}"), "ECB", Action::Rates { amount, from, to }))
}

fn decimal(value: String) -> String {
    if lang::code() == "en" { value } else { value.replace('.', ",") }
}

fn convert(xml: &str, amount: f64, from: &str, to: &str) -> Option<(String, String)> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let day = doc.descendants().find(|n| n.has_attribute("time"))?;
    let rate = |code: &str| {
        if code == "EUR" {
            return Some(1.0);
        }
        day.children().find(|n| n.attribute("currency") == Some(code))?.attribute("rate")?.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0)
    };
    let value = amount / rate(from)? * rate(to)?;
    if !value.is_finite() {
        return None;
    }
    let number = if value != 0.0 && value.abs() < 0.01 { format!("{value:.6}") } else { format!("{value:.2}") };
    Some((format!("{} {to}", decimal(number)), format!("ECB  ·  {}", day.attribute("time")?)))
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

fn weather(city: &str) -> Option<(String, String)> {
    let mut search = Url::parse("https://geocoding-api.open-meteo.com/v1/search").ok()?;
    search.query_pairs_mut().append_pair("name", city).append_pair("count", "1").append_pair("language", lang::code().split('-').next()?);
    let places: Value = serde_json::from_str(&fetch(search.as_str())?).ok()?;
    let place = &places["results"][0];
    let (lat, lon) = (place["latitude"].as_f64()?, place["longitude"].as_f64()?);
    let url = format!("https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,relative_humidity_2m");
    conditions(place, &serde_json::from_str(&fetch(&url)?).ok()?)
}

fn conditions(place: &Value, forecast: &Value) -> Option<(String, String)> {
    let (name, country) = (place["name"].as_str()?, place["country_code"].as_str()?);
    let current = &forecast["current"];
    let temperature = decimal(format!("{:.1}", current["temperature_2m"].as_f64()?));
    let humidity = current["relative_humidity_2m"].as_u64()?;
    Some((format!("{temperature} °C  ·  {name}, {country}"), format!("{} {humidity}%  ·  Open-Meteo", t("widget.humidity"))))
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
                assert!(w.title.contains(':'));
            }
            assert!(search("time machine").is_none());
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
    fn weather_values() {
        let place = serde_json::json!({"name":"Berlin","country_code":"DE"});
        let data = serde_json::json!({"current":{"temperature_2m":-1.5,"relative_humidity_2m":82}});
        let (title, detail) = conditions(&place, &data).unwrap();
        assert!(title.contains("-1.5 °C") && title.contains("Berlin, DE") && detail.contains("82%"));
        assert!(conditions(&place, &Value::Null).is_none());
    }

    #[test]
    #[ignore = "requests sample data from Open-Meteo and ECB"]
    fn live_lookups() {
        for query in ["weather Berlin", "25 USD to EUR"] {
            let w = search(query).unwrap().run();
            assert!(matches!(w.action, Action::Copy), "{w:?}");
        }
    }
}
