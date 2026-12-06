//! Client for the Jolpica-F1 API (https://api.jolpi.ca/ergast/), the community
//! successor to Ergast. Throttled to one request per 300 ms with up to six attempts,
//! waiting out Retry-After on 429; failures degrade to "no data" so a flaky API never
//! aborts the whole run.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

const BASE_URL: &str = "https://api.jolpi.ca/ergast/f1";
const MIN_INTERVAL: Duration = Duration::from_millis(300);

// ---- response shapes (Ergast sends numbers as strings) --------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DateTimeNode {
    pub date: Option<String>,
    pub time: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Location {
    pub locality: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Circuit {
    #[serde(rename = "Location", default)]
    pub location: Location,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Race {
    pub round: String,
    #[serde(rename = "raceName")]
    pub race_name: Option<String>,
    #[serde(rename = "Circuit", default)]
    pub circuit: Circuit,
    pub date: Option<String>,
    pub time: Option<String>,
    #[serde(rename = "Qualifying")]
    pub qualifying: Option<DateTimeNode>,
    #[serde(rename = "Sprint")]
    pub sprint: Option<DateTimeNode>,
    #[serde(rename = "SprintQualifying")]
    pub sprint_qualifying: Option<DateTimeNode>,
    #[serde(rename = "SprintShootout")]
    pub sprint_shootout: Option<DateTimeNode>,
    #[serde(rename = "FirstPractice")]
    pub first_practice: Option<DateTimeNode>,
    #[serde(rename = "SecondPractice")]
    pub second_practice: Option<DateTimeNode>,
    #[serde(rename = "ThirdPractice")]
    pub third_practice: Option<DateTimeNode>,
}

impl Race {
    /// The session sub-object for an Ergast session key ("Race" uses the top-level date/time).
    pub fn session_node(&self, ergast_key: &str) -> Option<DateTimeNode> {
        match ergast_key {
            "Race" => Some(DateTimeNode {
                date: self.date.clone(),
                time: self.time.clone(),
            }),
            "Qualifying" => self.qualifying.clone(),
            "Sprint" => self.sprint.clone(),
            "SprintQualifying" => self.sprint_qualifying.clone(),
            "SprintShootout" => self.sprint_shootout.clone(),
            "FirstPractice" => self.first_practice.clone(),
            "SecondPractice" => self.second_practice.clone(),
            "ThirdPractice" => self.third_practice.clone(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Driver {
    #[serde(rename = "driverId")]
    pub driver_id: Option<String>,
    pub code: Option<String>,
    #[serde(rename = "givenName")]
    pub given_name: Option<String>,
    #[serde(rename = "familyName")]
    pub family_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Constructor {
    #[serde(rename = "constructorId")]
    pub constructor_id: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Millis {
    pub millis: Option<String>,
}

/// One classification row (race, sprint or qualifying).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResultRow {
    pub number: Option<String>,
    pub position: Option<String>,
    #[serde(rename = "positionText")]
    pub position_text: Option<String>,
    pub points: Option<String>,
    #[serde(rename = "Driver", default)]
    pub driver: Option<Driver>,
    #[serde(rename = "Constructor", default)]
    pub constructor: Option<Constructor>,
    pub laps: Option<String>,
    pub status: Option<String>,
    #[serde(rename = "Time")]
    pub time: Option<Millis>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DriverStanding {
    pub position: Option<String>,
    pub points: Option<String>,
    pub wins: Option<String>,
    #[serde(rename = "Driver")]
    pub driver: Option<Driver>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConstructorStanding {
    pub position: Option<String>,
    pub points: Option<String>,
    pub wins: Option<String>,
    #[serde(rename = "Constructor")]
    pub constructor: Option<Constructor>,
}

// ---- parsing (pure, unit-tested against fixtures) -------------------------

fn races_table(data: &Value) -> &Value {
    &data["MRData"]["RaceTable"]["Races"]
}

fn parse_list<T: for<'de> Deserialize<'de>>(v: &Value) -> Vec<T> {
    match v.as_array() {
        Some(items) => items
            .iter()
            .filter_map(|it| match serde_json::from_value::<T>(it.clone()) {
                Ok(x) => Some(x),
                Err(e) => {
                    eprintln!("[jolpica] skipping malformed item: {e}");
                    None
                }
            })
            .collect(),
        None => Vec::new(),
    }
}

pub fn parse_schedule(data: &Value) -> Vec<Race> {
    parse_list(races_table(data))
}

/// `key` is `Results`, `SprintResults` or `QualifyingResults`.
pub fn parse_results(data: &Value, key: &str) -> Vec<ResultRow> {
    parse_list(&races_table(data)[0][key])
}

pub fn parse_driver_standings(data: &Value) -> Vec<DriverStanding> {
    parse_list(&data["MRData"]["StandingsTable"]["StandingsLists"][0]["DriverStandings"])
}

/// The round the standings list counts up to (`StandingsLists[0].round`).
pub fn parse_standings_round(data: &Value) -> Option<i64> {
    data["MRData"]["StandingsTable"]["StandingsLists"][0]["round"]
        .as_str()
        .and_then(|r| r.parse().ok())
}

pub fn parse_constructor_standings(data: &Value) -> Vec<ConstructorStanding> {
    parse_list(&data["MRData"]["StandingsTable"]["StandingsLists"][0]["ConstructorStandings"])
}

// ---- API abstraction (so the sync can run against fixtures in tests) ------

pub trait Api {
    fn schedule(&mut self, year: i32) -> Vec<Race>;
    fn race_results(&mut self, year: i32, round: i64) -> Vec<ResultRow>;
    fn sprint_results(&mut self, year: i32, round: i64) -> Vec<ResultRow>;
    fn qualifying_results(&mut self, year: i32, round: i64) -> Vec<ResultRow>;
    fn driver_standings(&mut self, year: i32) -> Vec<DriverStanding>;
    fn constructor_standings(&mut self, year: i32) -> Vec<ConstructorStanding>;
    /// Round of the last `driver_standings` answer: after which race the table holds.
    fn standings_round(&self) -> Option<i64> {
        None
    }
}

pub struct Jolpica {
    http: reqwest::blocking::Client,
    last_request: Option<Instant>,
    pub requests: u32,
    standings_round: Option<i64>,
}

impl Jolpica {
    pub fn new() -> anyhow::Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("f1.markuska.cz")
            .build()?;
        Ok(Self {
            http,
            last_request: None,
            requests: 0,
            standings_round: None,
        })
    }

    fn throttle(&mut self) {
        if let Some(t) = self.last_request {
            let elapsed = t.elapsed();
            if elapsed < MIN_INTERVAL {
                std::thread::sleep(MIN_INTERVAL - elapsed);
            }
        }
        self.last_request = Some(Instant::now());
    }

    /// GET `{BASE}/{path}/?format=json&limit=100`; `Value::Null` after the attempts run out.
    /// A 429 waits out Jolpica's `Retry-After` (sustained limit is ~500 requests/hour) instead of
    /// giving up, so a rate-limited round is never mistaken for "no results yet".
    fn get(&mut self, path: &str) -> Value {
        let url = format!("{BASE_URL}/{path}/?format=json&limit=100");
        let mut attempt = 0;
        while attempt < 6 {
            attempt += 1;
            self.throttle();
            self.requests += 1;
            let resp = match self.http.get(&url).header("Accept", "application/json").send() {
                Ok(resp) => resp,
                Err(e) => {
                    eprintln!("[jolpica] {path}: {e}");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let wait = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(60)
                    .clamp(5, 600);
                eprintln!("[jolpica] {path}: 429, waiting {wait}s");
                std::thread::sleep(Duration::from_secs(wait));
                continue;
            }
            match resp
                .error_for_status()
                .and_then(|r| r.text())
                .map(|t| serde_json::from_str::<Value>(&t).unwrap_or(Value::Null))
            {
                Ok(v) if v.get("MRData").is_some() => return v,
                Ok(_) => eprintln!("[jolpica] {path}: unexpected payload"),
                Err(e) => eprintln!("[jolpica] {path}: {e}"),
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        Value::Null
    }
}

impl Api for Jolpica {
    fn schedule(&mut self, year: i32) -> Vec<Race> {
        parse_schedule(&self.get(&format!("{year}/races")))
    }
    fn race_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        parse_results(&self.get(&format!("{year}/{round}/results")), "Results")
    }
    fn sprint_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        parse_results(
            &self.get(&format!("{year}/{round}/sprint")),
            "SprintResults",
        )
    }
    fn qualifying_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        parse_results(
            &self.get(&format!("{year}/{round}/qualifying")),
            "QualifyingResults",
        )
    }
    fn driver_standings(&mut self, year: i32) -> Vec<DriverStanding> {
        let data = self.get(&format!("{year}/driverStandings"));
        self.standings_round = parse_standings_round(&data);
        parse_driver_standings(&data)
    }
    fn constructor_standings(&mut self, year: i32) -> Vec<ConstructorStanding> {
        parse_constructor_standings(&self.get(&format!("{year}/constructorStandings")))
    }
    fn standings_round(&self) -> Option<i64> {
        self.standings_round
    }
}
