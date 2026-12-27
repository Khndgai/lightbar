//! Current weather from Open-Meteo (free, no account). Fetched on a short-lived
//! thread every half hour; only the city name and its position are sent.
use std::ffi::c_void;
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{Foundation::*, Networking::WinHttp::*, UI::WindowsAndMessaging::PostMessageW},
};

use crate::canvas::{rect, Canvas};

#[derive(Clone)]
pub struct Weather {
    pub city: String, // as asked for, so late answers for an old city are ignored
    pub place: String,
    pub temp: i32,
    pub feels: i32,
    pub code: u32,
    pub day: bool,
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hour {
    pub time: String, // "15:00"
    pub temp: i32,
    pub code: u32,
    pub day: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    pub weekday: i32, // 0 = Monday
    pub low: i32,
    pub high: i32,
    pub code: u32,
}

#[derive(PartialEq)]
enum Sky { Clear, Partly, Cloud, Fog, Rain, Snow, Storm }

/// Standard WMO weather codes.
fn sky(code: u32) -> Sky {
    match code {
        0 | 1 => Sky::Clear,
        2 => Sky::Partly,
        45 | 48 => Sky::Fog,
        51..=67 | 80..=82 => Sky::Rain,
        71..=77 | 85 | 86 => Sky::Snow,
        95.. => Sky::Storm,
        _ => Sky::Cloud,
    }
}

impl Weather {
    pub fn sky_name(&self) -> &'static str {
        match sky(self.code) {
            Sky::Clear if self.day => "Sunny",
            Sky::Clear => "Clear",
            Sky::Partly => "Partly cloudy",
            Sky::Cloud => "Cloudy",
            Sky::Fog => "Foggy",
            Sky::Rain => "Rain",
            Sky::Snow => "Snow",
            Sky::Storm => "Thunderstorm",
        }
    }

    pub fn describe(&self) -> String {
        format!("{}: {}, feels like {}\u{b0}C. Click for the forecast", self.place, self.sky_name().to_lowercase(), self.feels)
    }
}

/// A small drawn icon inside the `s` x `s` square at (x, y).
pub fn draw(c: &mut Canvas, code: u32, day: bool, x: i32, y: i32, s: i32, light: bool) {
    let at = |v: f32| (v * s as f32).round() as i32;
    let mut dot = |cx: f32, cy: f32, d: f32, rgb: u32| {
        let d = at(d).max(2);
        c.round(rect(x + at(cx) - d / 2, y + at(cy) - d / 2, d, d), d as f32 / 2.0, rgb, 1.0);
    };
    let sky = sky(code);
    let (sun, cloud) = (if day { 0xFFC53D } else { 0xC9D4F5 }, if light { 0x8E99A8 } else { 0xE4E9F0 });
    if sky == Sky::Clear {
        dot(0.5, 0.5, 0.72, sun);
        return;
    }
    if sky == Sky::Partly {
        dot(0.68, 0.32, 0.52, sun);
    }
    let up = if matches!(sky, Sky::Cloud | Sky::Partly) { 0.08 } else { -0.08 };
    dot(0.28, 0.56 + up, 0.40, cloud);
    dot(0.50, 0.42 + up, 0.54, cloud);
    dot(0.74, 0.54 + up, 0.44, cloud);
    let base = rect(x + at(0.26), y + at(0.52 + up), at(0.50), at(0.24));
    match sky {
        Sky::Rain | Sky::Snow => {
            let (d, rgb) = if sky == Sky::Rain { (0.13, 0x4DA3FF) } else { (0.15, if light { 0x5B8DB8 } else { 0xFFFFFF }) };
            dot(0.28, 0.90, d, rgb);
            dot(0.52, 0.96, d, rgb);
            dot(0.76, 0.90, d, rgb);
        }
        Sky::Storm => {
            dot(0.55, 0.82, 0.16, 0xFFC53D);
            dot(0.47, 0.95, 0.16, 0xFFC53D);
        }
        _ => {}
    }
    c.round(base, 1.0, cloud, 1.0);
    if sky == Sky::Fog {
        c.round(rect(x + at(0.10), y + at(0.86), at(0.80), at(0.09).max(1)), 0.5, cloud, 0.8);
    }
}

/// Fetch in the background, then post `msg` with a boxed `Option<Weather>`.
pub fn fetch(hwnd: HWND, msg: u32, city: String) {
    let target = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let out = Box::into_raw(Box::new(look_up(&city)));
        if PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(out as isize)).is_err() {
            drop(Box::from_raw(out));
        }
    });
}

fn look_up(city: &str) -> Option<Weather> {
    let name: String = city.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let g = get(w!("geocoding-api.open-meteo.com"), &format!("/v1/search?name={name}&count=1&language=en"))?;
    let (lat, lon) = (number(&g, "latitude")?, number(&g, "longitude")?);
    let base = format!("/v1/forecast?latitude={lat:.3}&longitude={lon:.3}&current=temperature_2m,apparent_temperature,is_day,weather_code");
    let more = "&hourly=temperature_2m,weather_code,is_day&forecast_hours=24&daily=weather_code,temperature_2m_max,temperature_2m_min&forecast_days=7&timezone=auto";
    let ask = |path: &str| parse(city, &g, &get(w!("api.open-meteo.com"), path)?);
    // If the forecast can't be had, the current weather is still worth showing.
    ask(&format!("{base}{more}")).or_else(|| ask(&base))
}

fn parse(city: &str, geo: &str, forecast: &str) -> Option<Weather> {
    // "current_units" has the same field names, so skip to the real values.
    let now = &forecast[forecast.find("\"current\":")?..];
    let place = geo.split("\"name\":\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or(city);
    Some(Weather {
        city: city.to_string(),
        place: place.to_string(),
        temp: number(now, "temperature_2m")?.round() as i32,
        feels: number(now, "apparent_temperature")?.round() as i32,
        code: number(now, "weather_code")? as u32,
        day: number(now, "is_day")? != 0.0,
        hours: hours(forecast),
        days: days(forecast),
    })
}

fn hours(json: &str) -> Vec<Hour> {
    let Some(part) = section(json, "hourly") else { return vec![] };
    let (temps, codes, light) = (numbers(part, "temperature_2m"), numbers(part, "weather_code"), numbers(part, "is_day"));
    let times = words(part, "time");
    times
        .iter()
        .zip(temps.iter().zip(codes.iter().zip(&light)))
        .filter_map(|(t, (temp, (code, day)))| {
            Some(Hour { time: t.split_once('T')?.1.to_string(), temp: temp.round() as i32, code: *code as u32, day: *day != 0.0 })
        })
        .collect()
}

fn days(json: &str) -> Vec<Day> {
    let Some(part) = section(json, "daily") else { return vec![] };
    let (high, low, codes) = (numbers(part, "temperature_2m_max"), numbers(part, "temperature_2m_min"), numbers(part, "weather_code"));
    words(part, "time")
        .iter()
        .zip(high.iter().zip(low.iter().zip(&codes)))
        .filter_map(|(date, (high, (low, code)))| {
            let mut p = date.split('-').map(|v| v.parse::<i32>().ok());
            let (y, m, d) = (p.next()??, p.next()?.filter(|m| (1..=12).contains(m))?, p.next()??);
            Some(Day { weekday: crate::dates::weekday(y, m, d), low: low.round() as i32, high: high.round() as i32, code: *code as u32 })
        })
        .collect()
}

/// The `{...}` that belongs to `name`. ("hourly_units" doesn't match.)
fn section<'a>(json: &'a str, name: &str) -> Option<&'a str> {
    let rest = &json[json.find(&format!("\"{name}\":{{"))?..];
    Some(&rest[..rest.find('}')?])
}

/// The inside of `"key": [ ... ]`.
fn list<'a>(json: &'a str, key: &str) -> &'a str {
    let find = || {
        let rest = &json[json.find(&format!("\"{key}\":["))? + key.len() + 4..];
        Some(&rest[..rest.find(']')?])
    };
    find().unwrap_or("")
}

fn numbers(json: &str, key: &str) -> Vec<f64> {
    list(json, key).split(',').filter_map(|v| v.trim().parse().ok()).collect()
}

fn words(json: &str, key: &str) -> Vec<String> {
    list(json, key).split(',').map(|v| v.trim().trim_matches('"').to_string()).filter(|v| !v.is_empty()).collect()
}

/// Reads `"key": 12.3` out of simple JSON.
fn number(json: &str, key: &str) -> Option<f64> {
    let at = json.find(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = json[at..].trim_start();
    let end = rest.find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> Option<Self> {
        (!h.is_null()).then_some(Handle(h))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn get(host: PCWSTR, path: &str) -> Option<String> {
    unsafe {
        let s = Handle::new(WinHttpOpen(w!("LightBar"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 10_000, 10_000);
        let c = Handle::new(WinHttpConnect(s.0, host, 443, 0))?;
        let r = Handle::new(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), None, None, std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).ok()?;
        let mut body = Vec::new();
        let mut buf = [0u8; 4096];
        while body.len() < 256 * 1024 {
            let mut n = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
        }
        String::from_utf8(body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_current_values_not_units() {
        let geo = r#"{"results":[{"id":1,"name":"Ulaanbaatar","latitude":47.90771,"longitude":106.88324}]}"#;
        let f = r#"{"latitude":47.875,"current_units":{"temperature_2m":"°C","is_day":""},"current":{"time":"2026-12-26T06:45","interval":900,"temperature_2m":-18.6,"apparent_temperature":-24.1,"is_day":1,"weather_code":71}}"#;
        let w = parse("ub", geo, f).unwrap();
        assert_eq!((w.place.as_str(), w.temp, w.feels, w.code, w.day), ("Ulaanbaatar", -19, -24, 71, true));
        assert!(w.hours.is_empty() && w.days.is_empty()); // still fine without a forecast
        assert!(parse("ub", geo, r#"{"error":true}"#).is_none());
    }

    #[test]
    fn reads_the_forecast() {
        let f = r#"{"current_units":{"is_day":""},"current":{"temperature_2m":-18.6,"apparent_temperature":-24.1,"is_day":1,"weather_code":3},
            "hourly_units":{"time":"iso8601","temperature_2m":"°C"},"hourly":{"time":["2026-12-27T20:00","2026-12-27T21:00"],"temperature_2m":[-19.2,-20.6],"weather_code":[0,71],"is_day":[1,0]},
            "daily_units":{"time":"iso8601"},"daily":{"time":["2026-12-27","2026-12-28"],"weather_code":[3,71],"temperature_2m_max":[-15.4,-12.0],"temperature_2m_min":[-27.9,-25.1]}}"#;
        let w = parse("ub", "{}", f).unwrap();
        assert_eq!(w.hours[1], Hour { time: "21:00".into(), temp: -21, code: 71, day: false });
        assert_eq!(w.days[0], Day { weekday: 6, low: -28, high: -15, code: 3 });
        assert_eq!((w.hours.len(), w.days.len()), (2, 2));
    }
}
