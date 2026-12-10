//! Jolpica → SQLite sync (port of bin/sync-f1.php).
//!
//! Deduplication of Telegram notifications: only the *first* import of a main Race
//! classification queues a notification (`pending_notifications`, sent after the site is
//! generated). For a few days after a session its stored
//! results are re-checked (stewards' penalties, FIA corrections); a correction rewrites
//! them silently, and an empty answer never removes what is stored.

use anyhow::{Result, bail};
use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Utc};
use rusqlite::{Connection, params};

use crate::db;
use crate::jolpica::{Api, ResultRow};
use crate::util::{LOCAL_TZ, atom, php_float, php_int};

/// (Ergast key, session_key offset, session_type, session_name, duration in minutes).
/// Sprint is stored as session_type 'Race' so its points feed the standings.
/// How long after a session its stored results are re-checked for corrections.
const RECHECK_DAYS: i64 = 7;
/// Minimum gap between two re-checks of the same session.
const RECHECK_EVERY_MIN: i64 = 60;

const SESSION_SPECS: [(&str, i64, &str, &str, i64); 8] = [
    ("Race", 0, "Race", "Race", 180),
    ("Qualifying", 1, "Qualifying", "Qualifying", 60),
    ("Sprint", 2, "Race", "Sprint", 60),
    ("SprintQualifying", 3, "Qualifying", "Sprint Qualifying", 45),
    ("SprintShootout", 3, "Qualifying", "Sprint Shootout", 45),
    ("FirstPractice", 4, "Practice", "Practice 1", 60),
    ("SecondPractice", 5, "Practice", "Practice 2", 60),
    ("ThirdPractice", 6, "Practice", "Practice 3", 60),
];

#[derive(Debug, Clone, PartialEq)]
pub struct MappedResult {
    pub driver_id: String,
    pub position: Option<i64>,
    pub points: Option<f64>,
    pub number_of_laps: Option<i64>,
    pub duration: Option<f64>,
    pub dnf: i64,
    pub dns: i64,
    pub dsq: i64,
}

/// A main-race classification imported for the first time (→ one Telegram message).
#[derive(Debug, Clone)]
pub struct NewRaceResult {
    pub meeting_key: i64,
    pub year: i32,
    pub meeting_name: String,
    pub results: Vec<MappedResult>,
}

#[derive(Debug, Default)]
pub struct SyncOutcome {
    pub year: i32,
    pub new_races: Vec<NewRaceResult>,
    /// Meetings whose session results changed in this run.
    pub touched_meetings: Vec<i64>,
}

/// Map one Ergast result row to our session_results columns; positionText carries the classification code.
pub fn map_result_row(r: &ResultRow, driver_id: &str) -> MappedResult {
    let pos_text = r
        .position_text
        .clone()
        .unwrap_or_else(|| r.position.clone().unwrap_or_default());
    let status = r.status.as_deref().unwrap_or("");
    let dsq = matches!(pos_text.as_str(), "D" | "E") || status == "Disqualified";
    let dns = matches!(pos_text.as_str(), "W" | "F") || status == "Did not start";
    let dnf = !dsq && !dns && matches!(pos_text.as_str(), "R" | "N");
    MappedResult {
        driver_id: driver_id.to_string(),
        position: r.position.as_deref().map(php_int),
        points: r.points.as_deref().map(php_float),
        number_of_laps: r.laps.as_deref().map(php_int),
        duration: r
            .time
            .as_ref()
            .and_then(|t| t.millis.as_deref())
            .map(|m| php_float(m) / 1000.0),
        dnf: dnf as i64,
        dns: dns as i64,
        dsq: dsq as i64,
    }
}

pub fn stored_results(conn: &Connection, session_key: i64) -> Result<Vec<MappedResult>> {
    let mut stmt = conn.prepare(
        "SELECT driver_id, position, points, number_of_laps, duration, dnf, dns, dsq
         FROM session_results WHERE session_key = ?",
    )?;
    let rows = stmt
        .query_map([session_key], |r| {
            Ok(MappedResult {
                driver_id: r.get(0)?,
                position: r.get(1)?,
                points: r.get(2)?,
                number_of_laps: r.get(3)?,
                duration: r.get(4)?,
                dnf: r.get(5)?,
                dns: r.get(6)?,
                dsq: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Same classification regardless of row order.
pub fn same_results(a: &[MappedResult], b: &[MappedResult]) -> bool {
    let key = |v: &[MappedResult]| {
        let mut v = v.to_vec();
        v.sort_by(|x, y| x.driver_id.cmp(&y.driver_id));
        v
    };
    a.len() == b.len() && key(a) == key(b)
}

/// 3-letter code for the country badge. Ergast gives only the country name.
pub fn country_code(country: Option<&str>) -> Option<String> {
    let c = country?;
    let code = match c {
        "Australia" => "AUS",
        "China" => "CHN",
        "Japan" => "JPN",
        "Bahrain" => "BHR",
        "Saudi Arabia" => "SAU",
        "USA" | "United States" => "USA",
        "UAE" | "United Arab Emirates" => "UAE",
        "Italy" => "ITA",
        "Monaco" => "MON",
        "Canada" => "CAN",
        "Spain" => "ESP",
        "Austria" => "AUT",
        "UK" | "United Kingdom" => "GBR",
        "Hungary" => "HUN",
        "Belgium" => "BEL",
        "Netherlands" => "NED",
        "Azerbaijan" => "AZE",
        "Singapore" => "SGP",
        "Mexico" => "MEX",
        "Brazil" => "BRA",
        "Qatar" => "QAT",
        "France" => "FRA",
        "Portugal" => "POR",
        "Turkey" => "TUR",
        "Germany" => "GER",
        "Russia" => "RUS",
        "Vietnam" => "VIE",
        // strtoupper(substr($country, 0, 3)) — byte based, like PHP
        other => {
            return Some(
                String::from_utf8_lossy(&other.as_bytes()[..other.len().min(3)]).to_uppercase(),
            );
        }
    };
    Some(code.to_string())
}

/// `date` + `T` + (`time` or `00:00:00Z`), parsed like PHP's DateTimeImmutable
/// (a time without offset is local Europe/Bratislava time).
pub fn parse_session_start(date: &str, time: Option<&str>) -> Option<DateTime<Utc>> {
    let s = format!("{date}T{}", time.unwrap_or("00:00:00Z"));
    if let Ok(dt) = DateTime::parse_from_rfc3339(&s) {
        return Some(dt.with_timezone(&Utc));
    }
    let naive = NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S").ok()?;
    LOCAL_TZ
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

struct SessionInfo {
    ergast_key: &'static str,
    session_key: i64,
    stype: &'static str,
    name: &'static str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

pub fn run(
    conn: &mut Connection,
    api: &mut dyn Api,
    explicit_year: Option<i32>,
    now: DateTime<Utc>,
) -> Result<SyncOutcome> {
    let local_now = now.with_timezone(&LOCAL_TZ);
    let fetched_at = local_now.format("%Y-%m-%d %H:%M:%S").to_string();
    let mut year = explicit_year.unwrap_or(local_now.year());
    println!("[sync] year={year}");

    // At season start the current year has no schedule yet → fall back, but only for the
    // implicit (cron) case; an explicit year must never silently retarget. A failed request is
    // an error, not an empty season, and a season already in the DB never "disappears".
    let mut races = api.schedule(year)?;
    if races.is_empty() && explicit_year.is_none() {
        let stored: i64 =
            conn.query_row("SELECT COUNT(*) FROM meetings WHERE year = ?", [year], |r| {
                r.get(0)
            })?;
        if stored > 0 {
            bail!("Jolpica returned no races for {year}, but {stored} meetings are stored");
        }
        println!("[sync] no races for {year}, trying previous year");
        year -= 1;
        races = api.schedule(year)?;
    }
    println!("[sync] fetched {} races", races.len());

    let mut out = SyncOutcome {
        year,
        ..Default::default()
    };
    let tx = conn.transaction()?;

    for race in &races {
        let round = php_int(&race.round);
        let meeting_key = year as i64 * 100 + round;

        let mut sessions: Vec<SessionInfo> = Vec::new();
        for (ergast_key, offset, stype, name, dur) in SESSION_SPECS {
            let Some(node) = race.session_node(ergast_key) else {
                continue;
            };
            let Some(date) = node.date.as_deref().filter(|d| !d.is_empty()) else {
                continue;
            };
            let Some(start) = parse_session_start(date, node.time.as_deref()) else {
                eprintln!("[sync] round {round} {ergast_key}: unparsable date {date}");
                continue;
            };
            sessions.push(SessionInfo {
                ergast_key,
                session_key: meeting_key * 10 + offset,
                stype,
                name,
                start,
                end: start + chrono::Duration::minutes(dur),
            });
        }
        if sessions.is_empty() {
            continue;
        }
        let weekend_start = sessions.iter().map(|s| s.start).min().expect("non-empty");

        let loc = &race.circuit.location;
        tx.execute(
            "INSERT INTO meetings (meeting_key, year, meeting_name, meeting_official_name, country_code, country_name,
                                   location, circuit_short_name, date_start, fetched_at)
             VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?6, ?7, ?8)
             ON CONFLICT(meeting_key) DO UPDATE SET year = excluded.year, meeting_name = excluded.meeting_name,
                meeting_official_name = excluded.meeting_official_name, country_code = excluded.country_code,
                country_name = excluded.country_name, location = excluded.location,
                circuit_short_name = excluded.circuit_short_name, date_start = excluded.date_start,
                fetched_at = excluded.fetched_at",
            params![
                meeting_key,
                year,
                race.race_name,
                country_code(loc.country.as_deref()),
                loc.country,
                loc.locality,
                atom(weekend_start),
                fetched_at
            ],
        )?;

        for s in &sessions {
            tx.execute(
                "INSERT INTO sessions (session_key, meeting_key, session_name, session_type, date_start, date_end, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(session_key) DO UPDATE SET meeting_key = excluded.meeting_key,
                    session_name = excluded.session_name, session_type = excluded.session_type,
                    date_start = excluded.date_start, date_end = excluded.date_end, fetched_at = excluded.fetched_at",
                params![s.session_key, meeting_key, s.name, s.stype, atom(s.start), atom(s.end), fetched_at],
            )?;
        }

        // Sessions the schedule no longer lists (a calendar change moved the round or
        // switched its format, e.g. sprint ↔ classic) would otherwise linger forever.
        // Only result-less ones are removed: results are imported once and a main-race
        // re-import would notify Telegram again, so a session with results stays.
        let keep: Vec<String> = sessions.iter().map(|s| s.session_key.to_string()).collect();
        let stale_sql = format!(
            "SELECT s.session_key, s.session_name,
                    (SELECT COUNT(*) FROM session_results r WHERE r.session_key = s.session_key)
             FROM sessions s WHERE s.meeting_key = ?1 AND s.session_key NOT IN ({})",
            keep.join(",")
        );
        let stale: Vec<(i64, String, i64)> = tx
            .prepare(&stale_sql)?
            .query_map([meeting_key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (key, name, results) in stale {
            if results > 0 {
                eprintln!(
                    "[sync] round {round} {name}: not in the schedule any more, kept ({results} results)"
                );
            } else {
                tx.execute("DELETE FROM sessions WHERE session_key = ?", [key])?;
                eprintln!("[sync] round {round} {name}: not in the schedule any more, removed");
            }
        }

        // Results for ended classified sessions: imported once, then re-checked for corrections.
        for ergast_key in ["Race", "Sprint", "Qualifying"] {
            let Some(s) = sessions.iter().find(|s| s.ergast_key == ergast_key) else {
                continue;
            };
            if s.end > now {
                continue;
            }
            let existing: i64 = tx.query_row(
                "SELECT COUNT(*) FROM session_results WHERE session_key = ?",
                [s.session_key],
                |r| r.get(0),
            )?;
            let recheck = existing > 0;
            if recheck {
                if s.end < now - chrono::Duration::days(RECHECK_DAYS) {
                    continue;
                }
                let last: Option<String> = tx.query_row(
                    "SELECT MAX(fetched_at) FROM session_results WHERE session_key = ?",
                    [s.session_key],
                    |r| r.get(0),
                )?;
                let checked_recently = last
                    .and_then(|l| NaiveDateTime::parse_from_str(&l, "%Y-%m-%d %H:%M:%S").ok())
                    .is_some_and(|l| {
                        local_now.naive_local() - l < chrono::Duration::minutes(RECHECK_EVERY_MIN)
                    });
                if checked_recently {
                    continue;
                }
            }
            let rows = match ergast_key {
                "Race" => api.race_results(year, round),
                "Sprint" => api.sprint_results(year, round),
                _ => api.qualifying_results(year, round),
            };
            if rows.is_empty() {
                // A re-check that comes back empty (API hiccup) keeps what is stored.
                if !recheck {
                    println!("  round {round} {}: no results yet", s.name);
                }
                continue;
            }
            if recheck {
                let fresh: Vec<MappedResult> = rows
                    .iter()
                    .filter_map(|r| {
                        let id = r.driver.as_ref()?.driver_id.as_deref()?;
                        Some(map_result_row(r, id))
                    })
                    .collect();
                if fresh.is_empty() {
                    continue;
                }
                if same_results(&stored_results(&tx, s.session_key)?, &fresh) {
                    tx.execute(
                        "UPDATE session_results SET fetched_at = ? WHERE session_key = ?",
                        params![fetched_at, s.session_key],
                    )?;
                    continue;
                }
                // Drivers dropped from the corrected classification must not linger.
                tx.execute(
                    "DELETE FROM session_results WHERE session_key = ?",
                    [s.session_key],
                )?;
                println!("  round {round} {}: results corrected", s.name);
            }

            let mut mapped = Vec::new();
            for r in &rows {
                let Some(driver) = r.driver.as_ref() else {
                    continue;
                };
                let Some(driver_id) = driver.driver_id.as_deref() else {
                    continue;
                };
                let driver_number = r.number.as_deref().map(php_int);
                let constructor_id = r
                    .constructor
                    .as_ref()
                    .and_then(|c| c.constructor_id.clone());
                let m = map_result_row(r, driver_id);
                tx.execute(
                    "INSERT INTO session_results (session_key, driver_id, driver_number, constructor_id, position, points,
                        number_of_laps, duration, gap_to_leader, dnf, dns, dsq, fetched_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11, ?12)
                     ON CONFLICT(session_key, driver_id) DO UPDATE SET driver_number = excluded.driver_number,
                        constructor_id = excluded.constructor_id, position = excluded.position, points = excluded.points,
                        number_of_laps = excluded.number_of_laps, duration = excluded.duration, gap_to_leader = NULL,
                        dnf = excluded.dnf, dns = excluded.dns, dsq = excluded.dsq, fetched_at = excluded.fetched_at",
                    params![
                        s.session_key,
                        driver_id,
                        driver_number,
                        constructor_id,
                        m.position,
                        m.points,
                        m.number_of_laps,
                        m.duration,
                        m.dnf,
                        m.dns,
                        m.dsq,
                        fetched_at
                    ],
                )?;
                let full_name = format!(
                    "{} {}",
                    driver.given_name.as_deref().unwrap_or(""),
                    driver.family_name.as_deref().unwrap_or("")
                )
                .trim()
                .to_string();
                tx.execute(
                    "INSERT INTO drivers (driver_id, year, driver_number, full_name, name_acronym, country_code,
                        constructor_id, team_name, team_colour, fetched_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, NULL, ?8)
                     ON CONFLICT(driver_id, year) DO UPDATE SET driver_number = excluded.driver_number,
                        full_name = excluded.full_name, name_acronym = excluded.name_acronym, country_code = NULL,
                        constructor_id = excluded.constructor_id, team_name = excluded.team_name, team_colour = NULL,
                        fetched_at = excluded.fetched_at",
                    params![
                        driver_id,
                        year,
                        driver_number,
                        full_name,
                        driver.code,
                        constructor_id,
                        r.constructor.as_ref().and_then(|c| c.name.clone()),
                        fetched_at
                    ],
                )?;
                mapped.push(m);
            }
            println!("  round {round} {}: {} results", s.name, mapped.len());
            if !out.touched_meetings.contains(&meeting_key) {
                out.touched_meetings.push(meeting_key);
            }
            if ergast_key == "Race" && !recheck {
                // Queued in the same transaction as the results: sent after the site is
                // generated, and kept for the next run if that fails.
                tx.execute(
                    "INSERT OR IGNORE INTO pending_notifications (meeting_key) VALUES (?)",
                    [meeting_key],
                )?;
                out.new_races.push(NewRaceResult {
                    meeting_key,
                    year,
                    meeting_name: race.race_name.clone().unwrap_or_else(|| "Race".into()),
                    results: mapped,
                });
            }
        }
    }

    // Official championship standings (authoritative for dropped-scores eras). Refreshed each run.
    for ds in api.driver_standings(year) {
        let Some(did) = ds.driver.as_ref().and_then(|d| d.driver_id.clone()) else {
            continue;
        };
        tx.execute(
            "INSERT INTO driver_standings (year, driver_id, position, points, wins, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(year, driver_id) DO UPDATE SET position = excluded.position, points = excluded.points,
                wins = excluded.wins, fetched_at = excluded.fetched_at",
            params![
                year,
                did,
                ds.position.as_deref().map(php_int),
                ds.points.as_deref().map(php_float),
                ds.wins.as_deref().map(php_int),
                fetched_at
            ],
        )?;
    }
    // Which race the official table counts up to; the standings page names it.
    if let Some(round) = api.standings_round() {
        db::set_state(&tx, &format!("standings_round:{year}"), &round.to_string())?;
    }
    for cs in api.constructor_standings(year) {
        let Some(c) = cs.constructor.as_ref() else {
            continue;
        };
        let Some(cid) = c.constructor_id.clone() else {
            continue;
        };
        tx.execute(
            "INSERT INTO constructor_standings (year, constructor_id, constructor_name, position, points, wins, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(year, constructor_id) DO UPDATE SET constructor_name = excluded.constructor_name,
                position = excluded.position, points = excluded.points, wins = excluded.wins,
                fetched_at = excluded.fetched_at",
            params![
                year,
                cid,
                c.name,
                cs.position.as_deref().map(php_int),
                cs.points.as_deref().map(php_float),
                cs.wins.as_deref().map(php_int),
                fetched_at
            ],
        )?;
    }
    tx.commit()?;

    let count = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [year], |r| r.get(0))?) };
    println!(
        "[sync] done — {{\"meetings\":{},\"sessions\":{},\"session_results\":{},\"drivers\":{},\"standings\":{}}}",
        count("SELECT COUNT(*) FROM meetings WHERE year = ?")?,
        count("SELECT COUNT(*) FROM sessions s JOIN meetings m ON s.meeting_key = m.meeting_key WHERE m.year = ?")?,
        count(
            "SELECT COUNT(*) FROM session_results sr JOIN sessions s ON sr.session_key = s.session_key
             JOIN meetings m ON s.meeting_key = m.meeting_key WHERE m.year = ?"
        )?,
        count("SELECT COUNT(*) FROM drivers WHERE year = ?")?,
        count("SELECT COUNT(*) FROM driver_standings WHERE year = ?")?,
    );
    Ok(out)
}
