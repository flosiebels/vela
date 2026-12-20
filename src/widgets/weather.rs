use super::{Reading, decimal, fetch};
use crate::lang::{self, t};
use objc2::rc::Retained;
use objc2_foundation::{NSDateFormatter, NSLocale, NSString, NSTimeZone};
use serde_json::Value;
use url::Url;

#[derive(Clone, Debug)]
pub struct Observation {
    pub city: String,
    pub region: String,
    pub fahrenheit: bool,
    pub now: Hour,
    pub hours: Vec<Hour>,
    today: Option<Day>,
    pub days: Vec<Day>,
    pub forecast: Option<Forecast>,
    selected: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Forecast {
    Hourly,
    Daily,
}

#[derive(Clone, Debug)]
pub struct Hour {
    pub label: String,
    date: String,
    stamp: String,
    celsius: f64,
    humidity: Option<u64>,
    night: bool,
    condition: Condition,
}

impl Hour {
    pub fn symbol(&self) -> &'static str {
        self.condition.symbol(self.night)
    }
}

#[derive(Clone, Debug)]
pub struct Day {
    pub weekday: String,
    pub date: String,
    stamp: String,
    condition: Condition,
    low: f64,
    high: f64,
}

impl Day {
    pub fn symbol(&self) -> &'static str {
        self.condition.symbol(false)
    }
}

impl Observation {
    pub fn has_sky(&self) -> bool {
        self.now.condition != Condition::Unknown
    }

    pub fn day(&self) -> Option<&Day> {
        if self.hourly() { return None; }
        self.days.get(self.selected?)
    }

    fn hour(&self) -> &Hour {
        if self.hourly() && let Some(i) = self.selected { return &self.hours[i]; }
        &self.now
    }

    pub fn selected_date(&self) -> Option<&str> {
        self.selected?;
        Some(self.day().map_or_else(|| self.hour().date.as_str(), |d| d.date.as_str()))
    }

    pub fn selected(&self, index: usize) -> bool {
        self.selected == Some(index)
    }

    pub fn hourly(&self) -> bool {
        self.forecast == Some(Forecast::Hourly)
    }

    pub fn toggle_forecast(&mut self, mode: Forecast) -> bool {
        let empty = match mode {
            Forecast::Hourly => self.hours.is_empty(),
            Forecast::Daily => self.days.is_empty(),
        };
        if empty { return false; }
        self.forecast = (self.forecast != Some(mode)).then_some(mode);
        self.selected = None;
        true
    }

    // Column zero is always the current reading. Selecting a time twice
    // returns to it without changing units or repeating the lookup.
    pub fn select(&mut self, number: usize) -> bool {
        let count = if self.hourly() { self.hours.len() } else { self.days.len() };
        if number > count || (number == 0 && self.selected.is_none()) {
            return false;
        }
        let next = number.checked_sub(1);
        self.selected = if self.selected == next { None } else { next };
        true
    }

    pub fn scene(&self) -> (Condition, bool) {
        if let Some(day) = self.day() { return (day.condition, false); }
        let hour = self.hour();
        (hour.condition, hour.night)
    }

    pub fn symbol(&self) -> &'static str {
        let (condition, night) = self.scene();
        condition.symbol(night)
    }

    pub fn description(&self) -> &'static str {
        let (condition, night) = self.scene();
        match condition {
            Condition::Clear if !night => t("weather.sunny"),
            Condition::Clear => t("weather.clear"),
            Condition::Fair => t("weather.fair"),
            Condition::Overcast => t("weather.overcast"),
            Condition::Fog => t("weather.fog"),
            Condition::Drizzle => t("weather.drizzle"),
            Condition::Rain => t("weather.rain"),
            Condition::Snow => t("weather.snow"),
            Condition::Storm => t("weather.storm"),
            Condition::Unknown => t("widget.weather"),
        }
    }

    fn degrees(&self, celsius: f64) -> f64 {
        if self.fahrenheit { celsius * 1.8 + 32.0 } else { celsius }
    }

    pub fn temperature(&self) -> String {
        let unit = if self.fahrenheit { 'F' } else { 'C' };
        if let Some(day) = self.day() {
            let (low, high) = self.rounded(day);
            format!("{low}–{high} °{unit}")
        } else {
            decimal(format!("{:.1} °{unit}", self.degrees(self.hour().celsius)))
        }
    }

    pub fn reading(&self, hour: &Hour) -> String {
        format!("{}°", self.degrees(hour.celsius).round() as i32)
    }

    pub fn headline(&self) -> String {
        match self.day() {
            Some(day) => {
                let (low, high) = self.rounded(day);
                format!("{low}–{high}°")
            }
            None => self.reading(self.hour()),
        }
    }

    pub fn humidity_text(&self) -> Option<String> {
        if self.day().is_some() { return None; }
        self.hour().humidity.map(|percent| format!("{} {percent}%", t("widget.humidity")))
    }

    pub fn high_low(&self) -> Option<String> {
        if self.day().is_some() { return None; }
        let hour = self.hour();
        let day = self.today.iter().chain(&self.days).find(|day| day.stamp == hour.stamp)?;
        let (low, high) = self.rounded(day);
        Some(t("weather.high_low").replacen("{}", &high.to_string(), 1).replacen("{}", &low.to_string(), 1))
    }

    fn rounded(&self, day: &Day) -> (i32, i32) {
        (self.degrees(day.low).round() as i32, self.degrees(day.high).round() as i32)
    }

    pub fn range(&self, day: &Day) -> String {
        let (low, high) = self.rounded(day);
        format!("{low}°  {high}°")
    }
}

pub(super) fn lookup(city: &str) -> Option<(String, String, Reading)> {
    let mut search = Url::parse("https://geocoding-api.open-meteo.com/v1/search").ok()?;
    search.query_pairs_mut().append_pair("name", city).append_pair("count", "1").append_pair("language", lang::code().split('-').next()?);
    let places: Value = serde_json::from_str(&fetch(search.as_str())?).ok()?;
    let place = &places["results"][0];
    let (lat, lon) = (place["latitude"].as_f64()?, place["longitude"].as_f64()?);
    let url = format!("https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,relative_humidity_2m,weather_code,is_day&hourly=temperature_2m,relative_humidity_2m,weather_code,is_day&daily=weather_code,temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=7");
    conditions(place, &serde_json::from_str(&fetch(&url)?).ok()?)
}

pub(super) fn conditions(place: &Value, forecast: &Value) -> Option<(String, String, Reading)> {
    let (name, country) = (place["name"].as_str()?, place["country_code"].as_str()?);
    let region = ["admin4", "admin3", "admin2", "admin1", "country"].into_iter()
        .filter_map(|field| place[field].as_str())
        .find(|region| !region.is_empty() && *region != name)
        .unwrap_or(country);
    let current = &forecast["current"];
    let timestamp = current["time"].as_str().unwrap_or_default();
    let humidity = current["relative_humidity_2m"].as_u64().filter(|h| *h <= 100)?;
    let (today, days) = days(&forecast["daily"]);
    let observation = Observation {
        city: name.into(),
        region: region.into(),
        fahrenheit: false,
        now: Hour {
            label: t("widget.now").into(),
            stamp: timestamp.split_once('T').map_or("", |(date, _)| date).into(),
            date: String::new(),
            celsius: current["temperature_2m"].as_f64()?,
            humidity: Some(humidity),
            night: current["is_day"].as_u64() == Some(0),
            condition: match current["is_day"].as_u64() {
                Some(0 | 1) => Condition::from_code(current["weather_code"].as_u64()),
                _ => Condition::Unknown,
            },
        },
        hours: hours(&forecast["hourly"], timestamp),
        today,
        days,
        forecast: None,
        selected: None,
    };
    Some((format!("{name}, {country}"), "Open-Meteo".into(), Reading::Weather(Box::new(observation))))
}

// The API returns wall-clock times in the requested place. Use the same
// fixed zone for parsing and formatting so the Mac cannot shift the dates.
fn formatter(locale: &str, pattern: &str) -> Retained<NSDateFormatter> {
    let f = NSDateFormatter::new();
    f.setLocale(Some(&NSLocale::localeWithLocaleIdentifier(&NSString::from_str(locale))));
    f.setTimeZone(Some(&NSTimeZone::timeZoneForSecondsFromGMT(0)));
    f.setDateFormat(Some(&NSString::from_str(pattern)));
    f
}

fn hours(hourly: &Value, current: &str) -> Vec<Hour> {
    let Some(times) = hourly["time"].as_array() else { return Vec::new() };
    let parse = formatter("en_US_POSIX", "yyyy-MM-dd'T'HH:mm");
    if parse.dateFromString(&NSString::from_str(current)).is_none() { return Vec::new(); }
    let label = formatter(lang::code(), "HH");
    label.setLocalizedDateFormatFromTemplate(&NSString::from_str("j"));
    let calendar = formatter(lang::code(), "EEE HH:mm");
    times.iter().enumerate().filter_map(|(i, value)| {
        let time = value.as_str()?;
        if time <= current { return None; }
        let date = parse.dateFromString(&NSString::from_str(time))?;
        let condition = Condition::from_code(hourly["weather_code"][i].as_u64());
        if condition == Condition::Unknown { return None; }
        Some(Hour {
            stamp: time.split_once('T')?.0.into(),
            label: label.stringFromDate(&date).to_string(),
            date: calendar.stringFromDate(&date).to_string(),
            celsius: hourly["temperature_2m"][i].as_f64()?,
            humidity: hourly["relative_humidity_2m"][i].as_u64().filter(|h| *h <= 100),
            night: hourly["is_day"][i].as_u64().filter(|v| *v <= 1)? == 0,
            condition,
        })
    }).take(8).collect()
}

fn days(daily: &Value) -> (Option<Day>, Vec<Day>) {
    let Some(dates) = daily["time"].as_array() else { return (None, Vec::new()) };
    let parse = formatter("en_US_POSIX", "yyyy-MM-dd");
    let display = formatter(lang::code(), "EEE");
    let calendar = formatter(lang::code(), "EEE d MMM");
    let day = |(i, date): (usize, &Value)| {
        let stamp = date.as_str()?;
        let date = parse.dateFromString(&NSString::from_str(stamp))?;
        let (low, high) = (daily["temperature_2m_min"][i].as_f64()?, daily["temperature_2m_max"][i].as_f64()?);
        if low > high { return None; }
        Some(Day {
            weekday: display.stringFromDate(&date).to_string(),
            date: calendar.stringFromDate(&date).to_string(),
            stamp: stamp.into(),
            condition: Condition::from_code(daily["weather_code"][i].as_u64()),
            low,
            high,
        })
    };
    let mut forecast = dates.iter().enumerate().take(7).map(day);
    (forecast.next().flatten(), forecast.flatten().collect())
}

pub(super) fn sample(city: &str, code: u32, day: bool) -> Option<(String, String, Reading)> {
    let snow = matches!(code, 71..=77 | 85 | 86);
    let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(lang::code()));
    let country = locale.localizedStringForCountryCode(&NSString::from_str("DE")).map_or_else(|| "DE".into(), |name| name.to_string());
    let place = serde_json::json!({"name":city, "country_code":"DE", "country":country});
    let temperature = if snow { -2.5 } else if day { 18.5 } else { 9.2 };
    let start = if day { 10 } else { 20 };
    let times: Vec<_> = (start..=start+8).map(|h| format!("2026-06-{}T{:02}:00", 11+h/24, h%24)).collect();
    let temps: Vec<_> = (0..=8).map(|i| temperature + if day { f64::from(i.min(4)) * 0.6 } else { -f64::from((i+2)/4) }).collect();
    let (lows, highs) = if snow {
        ([-5,-6,-2,-1,-2,-4,-1], [0,1,3,4,0,1,3])
    } else if day {
        ([11,12,10,14,11,9,10], [21,19,23,26,21,18,21])
    } else {
        ([8,7,10,14,11,9,10], [17,19,23,26,21,18,21])
    };
    let codes = if snow { [71, 73, 71, 71, 3, 3, 2, 2, 3] } else { [code, code, 2, 2, 3, 3, 3, 3, 2] };
    let data = serde_json::json!({
        "current":{"time":times[0],"temperature_2m":temperature,"relative_humidity_2m":62,"weather_code":code,"is_day":u8::from(day)},
        "hourly":{"time":times,"temperature_2m":temps,"relative_humidity_2m":[62,63,66,68,72,78,82,83,84],
            "weather_code":codes,"is_day":vec![u8::from(day);9]},
        "daily":{"time":["2026-06-11","2026-06-12","2026-06-13","2026-06-14","2026-06-15","2026-06-16","2026-06-17"],
            "temperature_2m_min":lows,"temperature_2m_max":highs,"weather_code":[code,61,1,0,45,95,2]}
    });
    conditions(&place, &data)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Condition {
    Clear, Fair, Overcast, Fog, Drizzle, Rain, Snow, Storm, Unknown,
}

impl Condition {
    // Open-Meteo WMO codes. Keep the observation useful even without a code.
    fn from_code(code: Option<u64>) -> Self {
        match code {
            Some(0) => Self::Clear,
            Some(1 | 2) => Self::Fair,
            Some(3) => Self::Overcast,
            Some(45 | 48) => Self::Fog,
            Some(51 | 53 | 55..=57) => Self::Drizzle,
            Some(61 | 63 | 65..=67 | 80..=82) => Self::Rain,
            Some(71 | 73 | 75 | 77 | 85 | 86) => Self::Snow,
            Some(95 | 96 | 99) => Self::Storm,
            _ => Self::Unknown,
        }
    }

    fn symbol(self, night: bool) -> &'static str {
        match self {
            Self::Clear => if night { "moon.stars.fill" } else { "sun.max.fill" },
            Self::Fair => if night { "cloud.moon.fill" } else { "cloud.sun.fill" },
            Self::Overcast => "cloud.fill",
            Self::Fog => "cloud.fog.fill",
            Self::Drizzle => "cloud.drizzle.fill",
            Self::Rain => "cloud.rain.fill",
            Self::Snow => "cloud.snow.fill",
            Self::Storm => "cloud.bolt.rain.fill",
            Self::Unknown => "thermometer",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_values() {
        let place = serde_json::json!({"name":"Berlin","country_code":"DE"});
        let data = serde_json::json!({"current":{"temperature_2m":-1.5,"relative_humidity_2m":82}});
        let (title, detail, reading) = conditions(&place, &data).unwrap();
        assert_eq!(title, "Berlin, DE");
        assert_eq!(detail, "Open-Meteo");
        let Reading::Weather(w) = reading else { panic!() };
        assert_eq!(w.now.humidity, Some(82));
        assert_eq!(w.temperature(), "-1.5 °C");
        assert_eq!(w.scene(), (Condition::Unknown, false));
        assert!(w.days.is_empty());
        assert!(conditions(&place, &Value::Null).is_none());
        assert!(conditions(&place, &serde_json::json!({"current":{"temperature_2m":8,"relative_humidity_2m":101}})).is_none());
    }

    #[test]
    fn forecast_selection_preserves_units_and_restores_the_night_scene() {
        objc2::rc::autoreleasepool(|_| {
            let mut widget = crate::widgets::search("weather Berlin").unwrap();
            widget.pose("sample:0:night");
            let crate::widgets::Action::Copy(Reading::Weather(w)) = &mut widget.action else { panic!() };
            assert_eq!(w.scene(), (Condition::Clear, true));
            assert_eq!(w.days.len(), 6);
            assert_eq!(w.days[0].weekday, "Fri");
            assert!(!w.select(0));
            assert!(w.select(1));
            assert!(w.selected(0));
            assert_eq!(w.scene(), (Condition::Rain, false));
            assert_eq!(w.temperature(), "7–19 °C");
            w.fahrenheit = true;
            assert_eq!(w.temperature(), "45–66 °F");
            assert_eq!(w.range(&w.days[2]), "57°  79°");
            assert!(!w.select(7));
            assert_eq!(w.day().unwrap().date, "Fri 12 Jun");
            assert!(w.select(2));
            assert_eq!(w.scene(), (Condition::Fair, false));
            assert!(w.select(2));
            assert_eq!(w.scene(), (Condition::Clear, true));
            assert_eq!(w.temperature(), "48.6 °F");
            assert!(w.select(3));
            assert!(w.select(0));
            assert!(w.day().is_none());
        });
    }

    #[test]
    fn forecasts_open_on_demand_and_fold_back_to_now() {
        objc2::rc::autoreleasepool(|_| {
            let (_, _, Reading::Weather(mut w)) = sample("Berlin", 0, false).unwrap() else { panic!() };
            assert_eq!(w.forecast, None);
            w.fahrenheit = true;
            let now = w.temperature();
            for mode in [Forecast::Hourly, Forecast::Daily] {
                assert!(w.toggle_forecast(mode));
                assert_eq!(w.forecast, Some(mode));
                assert!(w.select(3));
                assert!(w.selected_date().is_some());
                assert!(w.toggle_forecast(mode));
                assert_eq!(w.forecast, None);
                assert_eq!(w.selected_date(), None);
                assert_eq!(w.temperature(), now);
                assert_eq!(w.scene(), (Condition::Clear, true));
            }
            w.hours.clear();
            assert!(w.toggle_forecast(Forecast::Daily));
            assert!(w.select(2));
            assert!(!w.toggle_forecast(Forecast::Hourly));
            assert_eq!(w.forecast, Some(Forecast::Daily));
            assert!(w.selected(1));
        });
    }

    #[test]
    fn partial_forecasts_keep_dates_and_temperatures_aligned() {
        objc2::rc::autoreleasepool(|_| {
            let data = serde_json::json!({
                "time":["2026-03-07", "2026-03-08", "2026-03-09", "2026-03-10", "2026-03-11"],
                "temperature_2m_min":[5, 23, -4.1, null, 2],
                "temperature_2m_max":[15, 11, 6.9, 25, 3],
                "weather_code":[2, 45, 85]
            });
            let (_, forecast) = days(&data);
            assert_eq!(forecast.len(), 2);
            assert_eq!(forecast[0].weekday, "Mon");
            assert_eq!(forecast[0].condition, Condition::Snow);
            assert_eq!(forecast[0].low, -4.1);
            assert_eq!(forecast[0].high, 6.9);
            assert_eq!(forecast[1].weekday, "Wed");
            assert_eq!(forecast[1].condition, Condition::Unknown);
            assert_eq!(forecast[1].symbol(), "thermometer");
        });
    }

    #[test]
    fn hourly_forecast_crosses_midnight_in_the_requested_place() {
        objc2::rc::autoreleasepool(|_| {
            let place = serde_json::json!({"name":"Porto", "country_code":"PT", "admin1":"Porto", "country":"Portugal"});
            let data = serde_json::json!({
                "current":{"time":"2026-03-08T22:15", "temperature_2m":7, "relative_humidity_2m":80, "weather_code":0, "is_day":0},
                "hourly":{"time":["2026-03-08T22:00","2026-03-08T23:00","2026-03-09T00:00","2026-03-09T01:00","2026-03-09T02:00"],
                    "temperature_2m":[7, 6, 5, null, 4], "relative_humidity_2m":[80,81,91,92,102],
                    "weather_code":[0,1,63,3,45], "is_day":[0,0,0,0,0]},
                "daily":{"time":["2026-03-08","2026-03-09"], "temperature_2m_min":[6,3],
                    "temperature_2m_max":[17,15], "weather_code":[0,63]}
            });
            let (_, _, Reading::Weather(mut w)) = conditions(&place, &data).unwrap() else { panic!() };
            assert_eq!(w.region, "Portugal");
            assert_eq!(w.hours.len(), 3);
            assert_eq!(w.high_low().as_deref(), Some("H 17°   L 6°"));
            w.toggle_forecast(Forecast::Hourly);
            assert!(w.select(1));
            assert_eq!(w.headline(), "6°");
            assert_eq!(w.scene(), (Condition::Fair, true));
            assert!(w.select(2));
            assert_eq!(w.selected_date(), Some("Mon 00:00"));
            assert_eq!(w.scene(), (Condition::Rain, true));
            assert_eq!(w.high_low().as_deref(), Some("H 15°   L 3°"));
            assert_eq!(w.humidity_text().as_deref(), Some("Humidity 91%"));
            w.fahrenheit = true;
            assert_eq!(w.headline(), "41°");
            assert_eq!(w.high_low().as_deref(), Some("H 59°   L 37°"));
            assert!(w.select(3));
            assert_eq!(w.humidity_text(), None);
            w.toggle_forecast(Forecast::Daily);
            assert_eq!(w.selected_date(), None);
            assert!(w.select(1));
            assert_eq!(w.headline(), "37–59°");
            assert_eq!(w.high_low(), None);
            assert_eq!(w.scene(), (Condition::Rain, false));
        });
    }

    #[test]
    fn weather_groups_share_the_matching_symbols() {
        use Condition::*;
        for (code, condition) in [(0, Clear), (2, Fair), (3, Overcast), (48, Fog), (56, Drizzle), (67, Rain), (81, Rain), (77, Snow), (86, Snow), (96, Storm), (99, Storm), (100, Unknown)] {
            assert_eq!(Condition::from_code(Some(code)), condition);
            assert_eq!(condition.symbol(true) != condition.symbol(false), matches!(condition, Clear | Fair));
        }
    }
}
