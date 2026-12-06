//! Read-only Home Assistant REST client: weather and calendar events.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::content::{CalEvent, DayForecast, WeatherNow};

pub struct HaClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl HaClient {
    pub fn new(base: &str, token: String) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("http client"),
            base: base.trim_end_matches('/').to_string(),
            token,
        }
    }

    async fn get(&self, path: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?;
        check(resp).await
    }

    pub async fn weather_now(&self, entity: &str) -> Result<WeatherNow> {
        let v = self.get(&format!("/api/states/{entity}")).await?;
        parse_weather_now(&v)
    }

    /// Today's daily forecast, via `weather.get_forecasts` with `?return_response`.
    pub async fn forecast_today(&self, entity: &str) -> Result<Option<DayForecast>> {
        let resp = self
            .http
            .post(format!(
                "{}/api/services/weather/get_forecasts?return_response",
                self.base
            ))
            .bearer_auth(&self.token)
            .json(&json!({ "entity_id": entity, "type": "daily" }))
            .send()
            .await?;
        let v = check(resp).await?;
        Ok(parse_forecast(&v, entity))
    }

    pub async fn events(
        &self,
        calendar: &str,
        start: DateTime<Local>,
        end: DateTime<Local>,
    ) -> Result<Vec<CalEvent>> {
        let path = format!(
            "/api/calendars/{calendar}?start={}&end={}",
            urlencode(&start.to_rfc3339()),
            urlencode(&end.to_rfc3339())
        );
        parse_events(&self.get(&path).await?)
    }
}

async fn check(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status();
    if !status.is_success() {
        bail!("Home Assistant returned {status}");
    }
    resp.json().await.context("Home Assistant response")
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn parse_weather_now(v: &Value) -> Result<WeatherNow> {
    let condition = v["state"].as_str().context("weather state")?.to_string();
    if condition == "unavailable" || condition == "unknown" {
        bail!("weather entity is {condition}");
    }
    Ok(WeatherNow {
        condition,
        temperature: v["attributes"]["temperature"].as_f64(),
    })
}

pub fn parse_forecast(v: &Value, entity: &str) -> Option<DayForecast> {
    let f = v["service_response"][entity]["forecast"]
        .as_array()?
        .first()?;
    Some(DayForecast {
        condition: f["condition"].as_str().map(String::from),
        high: f["temperature"].as_f64(),
        low: f["templow"].as_f64(),
        precip_chance: f["precipitation_probability"].as_f64(),
    })
}

#[derive(Deserialize)]
struct RawEvent {
    summary: Option<String>,
    start: RawTime,
}

#[derive(Deserialize)]
struct RawTime {
    #[serde(rename = "dateTime")]
    date_time: Option<DateTime<chrono::FixedOffset>>,
    date: Option<NaiveDate>,
}

pub fn parse_events(v: &Value) -> Result<Vec<CalEvent>> {
    let raw: Vec<RawEvent> = serde_json::from_value(v.clone()).context("calendar events")?;
    Ok(raw
        .into_iter()
        .filter_map(|e| {
            let title = e.summary.filter(|s| !s.trim().is_empty())?;
            Some(CalEvent {
                title,
                start: e.start.date_time.map(|t| t.with_timezone(&Local)),
                all_day_date: e.start.date,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_weather_state() {
        let v = json!({"state": "partlycloudy", "attributes": {"temperature": 43, "temperature_unit": "°F"}});
        let w = parse_weather_now(&v).unwrap();
        assert_eq!(w.condition, "partlycloudy");
        assert_eq!(w.temperature, Some(43.0));
        assert!(parse_weather_now(&json!({"state": "unavailable", "attributes": {}})).is_err());
    }

    #[test]
    fn parses_forecast_response() {
        let v = json!({
            "changed_states": [],
            "service_response": {"weather.forecast_home": {"forecast": [
                {"condition": "rainy", "datetime": "2026-12-06T20:00:00+00:00", "temperature": 55,
                 "templow": 41, "precipitation_probability": 70},
                {"condition": "sunny", "temperature": 60}
            ]}}
        });
        let f = parse_forecast(&v, "weather.forecast_home").unwrap();
        assert_eq!(f.high, Some(55.0));
        assert_eq!(f.low, Some(41.0));
        assert_eq!(f.precip_chance, Some(70.0));
        assert!(parse_forecast(&v, "weather.other").is_none());
    }

    #[test]
    fn parses_calendar_events() {
        let v = json!([
            {"summary": "Soccer", "start": {"dateTime": "2026-12-06T09:00:00-08:00"},
             "end": {"dateTime": "2026-12-06T10:00:00-08:00"}},
            {"summary": "Grandma visiting", "start": {"date": "2026-12-06"}, "end": {"date": "2026-12-07"}},
            {"summary": "", "start": {"date": "2026-12-06"}, "end": {"date": "2026-12-07"}}
        ]);
        let ev = parse_events(&v).unwrap();
        assert_eq!(ev.len(), 2);
        assert!(ev[0].start.is_some());
        assert_eq!(ev[1].all_day_date, NaiveDate::from_ymd_opt(2026, 12, 6));
    }

    #[test]
    fn encodes_query_values() {
        assert_eq!(
            urlencode("2026-12-06T00:00:00+08:00"),
            "2026-12-06T00%3A00%3A00%2B08%3A00"
        );
    }
}
