//! SQLite storage: schema bootstrap and the read queries the pages need
//! (a 1:1 port of the old `F1Repository`).

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, Params, types::ValueRef};
use serde_json::{Map, Value};

/// One result row as a loosely typed map — the templates consume rows the same way
/// the Latte templates consumed PHP arrays.
pub type Row = Map<String, Value>;

const SCHEMA: &str = include_str!("../db/schema.sql");

const EXTRA_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS gen_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
-- Main races whose first classification was imported but whose Telegram message is not
-- sent yet: queued by the sync, sent (and removed) only after the site was generated.
CREATE TABLE IF NOT EXISTS pending_notifications (
    meeting_key INTEGER PRIMARY KEY,
    attempts INTEGER NOT NULL DEFAULT 0
);
";

pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(30))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    migrate(&conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    migrate(&conn)?;
    Ok(conn)
}

fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA).context("schema.sql")?;
    conn.execute_batch(EXTRA_SCHEMA)?;
    Ok(())
}

/// Consistent copy of the database (`VACUUM INTO`, safe next to a running sync thanks to WAL)
/// as `<dir>/f1-<date>.sqlite`; a second backup on the same day replaces the first. Afterwards
/// only the newest `keep` backups are kept. Returns the path written.
pub fn backup(
    conn: &Connection,
    dir: &Path,
    date: chrono::NaiveDate,
    keep: usize,
) -> Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let target = dir.join(format!("f1-{}.sqlite", date.format("%Y-%m-%d")));
    let tmp = dir.join(".f1-backup.tmp");
    let _ = std::fs::remove_file(&tmp);
    conn.execute("VACUUM INTO ?", [tmp.to_string_lossy()])
        .context("VACUUM INTO")?;
    std::fs::rename(&tmp, &target)?;

    let is_backup = |n: &str| {
        n.len() == "f1-YYYY-MM-DD.sqlite".len() && n.starts_with("f1-") && n.ends_with(".sqlite")
    };
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| is_backup(n))
        .collect();
    names.sort();
    let excess = names.len().saturating_sub(keep);
    for old in &names[..excess] {
        std::fs::remove_file(dir.join(old))?;
    }
    Ok(target)
}

pub fn get_state(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT value FROM gen_state WHERE key = ?")?;
    let mut rows = stmt.query([key])?;
    Ok(match rows.next()? {
        Some(r) => Some(r.get(0)?),
        None => None,
    })
}

pub fn set_state(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO gen_state (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value),
    )?;
    Ok(())
}

/// Run a query and return every row as a column-name → value map.
pub fn query<P: Params>(conn: &Connection, sql: &str, params: P) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let mut m = Map::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let v = match r.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::from(n),
                ValueRef::Real(f) => Value::from(f),
                ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(_) => Value::Null,
            };
            m.insert(name.clone(), v);
        }
        out.push(m);
    }
    Ok(out)
}

pub fn query_one<P: Params>(conn: &Connection, sql: &str, params: P) -> Result<Option<Row>> {
    Ok(query(conn, sql, params)?.into_iter().next())
}

pub fn int(row: &Row, key: &str) -> Option<i64> {
    match row.get(key)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

pub fn float(row: &Row, key: &str) -> Option<f64> {
    row.get(key)?.as_f64()
}

pub fn text<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    row.get(key)?.as_str()
}

// ---------------------------------------------------------------------------
// Repository (mirrors app/Repositories/F1Repository.php). Ties are broken by
// primary key so ordering matches MariaDB's (InnoDB clustered index) output.
// ---------------------------------------------------------------------------

pub fn meetings(conn: &Connection, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT * FROM meetings WHERE year = ? ORDER BY date_start ASC, meeting_key ASC",
        [year],
    )
}

pub fn latest_year(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT MAX(year) FROM meetings", [], |r| {
        r.get::<_, Option<i64>>(0)
    })?)
}

pub fn available_years(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached("SELECT DISTINCT year FROM meetings ORDER BY year DESC")?;
    let years = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(years)
}

pub fn sessions(conn: &Connection, meeting_key: i64) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT * FROM sessions WHERE meeting_key = ? ORDER BY date_start DESC, session_key ASC",
        [meeting_key],
    )
}

/// The main Race session of a meeting (its start and estimated end).
pub fn race_session(conn: &Connection, meeting_key: i64) -> Result<Option<Row>> {
    query_one(
        conn,
        "SELECT date_start, date_end FROM sessions
         WHERE meeting_key = ? AND session_name = 'Race'
         ORDER BY date_start ASC LIMIT 1",
        [meeting_key],
    )
}

pub fn meeting(conn: &Connection, meeting_key: i64) -> Result<Option<Row>> {
    query_one(
        conn,
        "SELECT * FROM meetings WHERE meeting_key = ?",
        [meeting_key],
    )
}

pub fn session_results(conn: &Connection, session_key: i64, year: i64) -> Result<Vec<Row>> {
    let rows = query(
        conn,
        "SELECT sr.*, d.full_name, d.team_name, d.constructor_id
         FROM session_results sr
         LEFT JOIN drivers d ON d.driver_id = sr.driver_id AND d.year = ?1
         WHERE sr.session_key = ?2
         ORDER BY CASE WHEN sr.position IS NULL THEN 999 ELSE sr.position END, sr.driver_id",
        (year, session_key),
    )?;
    Ok(rows
        .into_iter()
        .map(|mut r| {
            let has_driver = r
                .get("full_name")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let driver = if has_driver {
                let mut d = Map::new();
                for k in ["full_name", "team_name", "constructor_id"] {
                    d.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
                }
                Value::Object(d)
            } else {
                Value::Null
            };
            r.insert("driver".into(), driver);
            r
        })
        .collect())
}

/// Winner (P1 of the main Race) of a meeting: (full_name, team_name) when the driver is known.
pub fn meeting_winner(conn: &Connection, meeting_key: i64, year: i64) -> Result<Option<Row>> {
    query_one(
        conn,
        "SELECT sr.*, d.full_name, d.team_name, d.constructor_id
         FROM session_results sr
         JOIN sessions s ON s.session_key = sr.session_key
         LEFT JOIN drivers d ON d.driver_id = sr.driver_id AND d.year = ?1
         WHERE s.meeting_key = ?2 AND s.session_type = 'Race' AND s.session_name = 'Race' AND sr.position = 1
         ORDER BY sr.session_key, sr.driver_id
         LIMIT 1",
        (year, meeting_key),
    )
}

const PODIUMS_DRIVER: &str = "(SELECT COUNT(*) FROM session_results sr
       JOIN sessions s ON s.session_key = sr.session_key
       JOIN meetings m ON m.meeting_key = s.meeting_key
      WHERE m.year = ?1 AND s.session_name = 'Race'
        AND sr.driver_id = ds.driver_id AND sr.position IS NOT NULL AND sr.position <= 3)";

pub fn driver_standings(conn: &Connection, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        &format!(
            "SELECT ds.driver_id, ds.position, ds.points AS total_points, ds.wins,
                    d.full_name, d.team_name, d.driver_number, d.constructor_id,
                    {PODIUMS_DRIVER} AS podiums
             FROM driver_standings ds
             LEFT JOIN drivers d ON d.driver_id = ds.driver_id AND d.year = ds.year
             WHERE ds.year = ?1
             ORDER BY CASE WHEN ds.position IS NULL THEN 999999 ELSE ds.position END ASC, ds.driver_id"
        ),
        [year],
    )
}

const PODIUMS_CONSTRUCTOR: &str = "(SELECT COUNT(*) FROM session_results sr
       JOIN sessions s ON s.session_key = sr.session_key
       JOIN meetings m ON m.meeting_key = s.meeting_key
      WHERE m.year = ?1 AND s.session_name = 'Race'
        AND sr.constructor_id = cs.constructor_id AND sr.position IS NOT NULL AND sr.position <= 3)";

pub fn constructor_standings(conn: &Connection, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        &format!(
            "SELECT cs.constructor_id, cs.constructor_name AS team_name, cs.position, cs.points AS total_points, cs.wins,
                    {PODIUMS_CONSTRUCTOR} AS podiums
             FROM constructor_standings cs
             WHERE cs.year = ?1
             ORDER BY CASE WHEN cs.position IS NULL THEN 999999 ELSE cs.position END ASC, cs.constructor_id"
        ),
        [year],
    )
}

pub fn constructor(conn: &Connection, constructor_id: &str, year: i64) -> Result<Option<Row>> {
    query_one(
        conn,
        &format!(
            "SELECT cs.constructor_id, cs.constructor_name AS team_name,
                    cs.position AS rank, cs.points AS total_points, cs.wins,
                    {PODIUMS_CONSTRUCTOR} AS podiums
             FROM constructor_standings cs
             WHERE cs.year = ?1 AND cs.constructor_id = ?2"
        ),
        (year, constructor_id),
    )
}

pub fn constructor_drivers(conn: &Connection, constructor_id: &str, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT sr.driver_id, d.full_name, d.name_acronym, d.driver_number,
                ds.points AS total_points, ds.wins,
                (SELECT COUNT(*) FROM session_results sr2
                   JOIN sessions s2 ON s2.session_key = sr2.session_key
                   JOIN meetings m2 ON m2.meeting_key = s2.meeting_key
                  WHERE m2.year = ?1 AND s2.session_name = 'Race'
                    AND sr2.driver_id = sr.driver_id AND sr2.position IS NOT NULL AND sr2.position <= 3) AS podiums
         FROM session_results sr
         JOIN sessions s ON s.session_key = sr.session_key
         JOIN meetings m ON m.meeting_key = s.meeting_key
         LEFT JOIN drivers d ON d.driver_id = sr.driver_id AND d.year = m.year
         LEFT JOIN driver_standings ds ON ds.driver_id = sr.driver_id AND ds.year = m.year
         WHERE m.year = ?1 AND sr.constructor_id = ?2
         GROUP BY sr.driver_id, d.full_name, d.name_acronym, d.driver_number, ds.points, ds.wins
         ORDER BY ds.points DESC, sr.driver_id",
        (year, constructor_id),
    )
}

/// Per-meeting results of a constructor's drivers in the points-scoring sessions: the main
/// Race and the Sprint (`session` tells them apart), so the per-round points add up to the
/// championship total.
pub fn constructor_season(conn: &Connection, constructor_id: &str, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT m.meeting_key, m.meeting_name, m.date_start, s.session_name AS session,
                sr.driver_id, d.full_name, d.name_acronym, d.driver_number,
                sr.position, sr.points, sr.dnf, sr.dns, sr.dsq
         FROM meetings m
         JOIN sessions s ON s.meeting_key = m.meeting_key AND s.session_type = 'Race'
                        AND s.session_name IN ('Race', 'Sprint')
         JOIN session_results sr ON sr.session_key = s.session_key AND sr.constructor_id = ?1
         LEFT JOIN drivers d ON d.driver_id = sr.driver_id AND d.year = m.year
         WHERE m.year = ?2
         ORDER BY m.date_start ASC, m.meeting_key ASC, s.session_key ASC,
                  CASE WHEN sr.position IS NULL THEN 999 ELSE sr.position END ASC, sr.driver_id",
        (constructor_id, year),
    )
}

pub fn driver(conn: &Connection, driver_id: &str, year: i64) -> Result<Option<Row>> {
    query_one(
        conn,
        "SELECT * FROM drivers WHERE driver_id = ? AND year = ?",
        (driver_id, year),
    )
}

/// A driver's weekends: qualifying, sprint and race result. `points` is the weekend's total
/// (race + sprint), so the column adds up to the championship total.
pub fn driver_season(conn: &Connection, driver_id: &str, year: i64) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT m.meeting_key, m.meeting_name, m.country_code, m.date_start,
                q.position AS quali_pos,
                race.position AS race_pos, race.points AS race_points,
                race.dnf, race.dns, race.dsq,
                sprint.position AS sprint_pos, sprint.points AS sprint_points,
                sprint.dnf AS sprint_dnf, sprint.dns AS sprint_dns, sprint.dsq AS sprint_dsq,
                CASE WHEN race.points IS NULL AND sprint.points IS NULL THEN NULL
                     ELSE COALESCE(race.points, 0) + COALESCE(sprint.points, 0) END AS points
         FROM meetings m
         LEFT JOIN sessions rs ON rs.meeting_key = m.meeting_key AND rs.session_type = 'Race' AND rs.session_name = 'Race'
         LEFT JOIN session_results race ON race.session_key = rs.session_key AND race.driver_id = ?1
         LEFT JOIN sessions ss ON ss.meeting_key = m.meeting_key AND ss.session_type = 'Race' AND ss.session_name = 'Sprint'
         LEFT JOIN session_results sprint ON sprint.session_key = ss.session_key AND sprint.driver_id = ?1
         LEFT JOIN sessions qs ON qs.meeting_key = m.meeting_key AND qs.session_name = 'Qualifying'
         LEFT JOIN session_results q ON q.session_key = qs.session_key AND q.driver_id = ?1
         WHERE m.year = ?2 AND (race.driver_id IS NOT NULL OR sprint.driver_id IS NOT NULL)
         ORDER BY m.date_start ASC, m.meeting_key ASC",
        (driver_id, year),
    )
}

pub struct DriverStats {
    pub position: Option<i64>,
    pub total_points: f64,
    pub wins: i64,
    pub podiums: i64,
    /// `None` when qualifying results are missing for some of the season's raced
    /// rounds (the archive has no qualifying before 2006): an unknown count is not 0.
    pub poles: Option<i64>,
    pub best_finish: Option<i64>,
    /// Rounds with a race classification, and how many of them have qualifying results.
    pub raced_rounds: i64,
    pub quali_rounds: i64,
}

pub fn driver_season_stats(conn: &Connection, driver_id: &str, year: i64) -> Result<DriverStats> {
    let st = query_one(
        conn,
        "SELECT position, points, wins FROM driver_standings WHERE year = ? AND driver_id = ?",
        (year, driver_id),
    )?;
    let count = |sql: &str| -> Result<Option<i64>> {
        Ok(conn.query_row(sql, (year, driver_id), |r| r.get::<_, Option<i64>>(0))?)
    };
    let podiums = count(
        "SELECT COUNT(*) FROM session_results sr
         JOIN sessions s ON s.session_key = sr.session_key
         JOIN meetings m ON m.meeting_key = s.meeting_key
         WHERE m.year = ?1 AND s.session_type = 'Race' AND s.session_name = 'Race' AND sr.driver_id = ?2
           AND sr.position <= 3 AND sr.position IS NOT NULL",
    )?;
    let poles = count(
        "SELECT COUNT(*) FROM session_results sr
         JOIN sessions s ON s.session_key = sr.session_key
         JOIN meetings m ON m.meeting_key = s.meeting_key
         WHERE m.year = ?1 AND s.session_name = 'Qualifying' AND sr.driver_id = ?2 AND sr.position = 1",
    )?;
    let best = count(
        "SELECT MIN(sr.position) FROM session_results sr
         JOIN sessions s ON s.session_key = sr.session_key
         JOIN meetings m ON m.meeting_key = s.meeting_key
         WHERE m.year = ?1 AND s.session_type = 'Race' AND s.session_name = 'Race' AND sr.driver_id = ?2
           AND sr.position IS NOT NULL",
    )?;
    let rounds_with = |session: &str| -> Result<i64> {
        Ok(conn.query_row(
            "SELECT COUNT(DISTINCT m.meeting_key) FROM meetings m
             JOIN sessions s ON s.meeting_key = m.meeting_key AND s.session_name = ?2
             WHERE m.year = ?1 AND EXISTS (SELECT 1 FROM session_results r WHERE r.session_key = s.session_key)",
            (year, session),
            |r| r.get::<_, i64>(0),
        )?)
    };
    let raced_rounds = rounds_with("Race")?;
    let quali_rounds = rounds_with("Qualifying")?;
    let poles = if raced_rounds > 0 && quali_rounds >= raced_rounds {
        Some(poles.unwrap_or(0))
    } else {
        None
    };
    Ok(DriverStats {
        position: st.as_ref().and_then(|r| int(r, "position")),
        total_points: st.as_ref().and_then(|r| float(r, "points")).unwrap_or(0.0),
        wins: st.as_ref().and_then(|r| int(r, "wins")).unwrap_or(0),
        podiums: podiums.unwrap_or(0),
        poles,
        best_finish: best,
        raced_rounds,
        quali_rounds,
    })
}

/// Most recent `fetched_at` across the data tables (local-time `Y-m-d H:i:s`).
pub fn last_sync_at(conn: &Connection) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT MAX(fetched_at) FROM (
            SELECT MAX(fetched_at) AS fetched_at FROM meetings
            UNION SELECT MAX(fetched_at) FROM sessions
            UNION SELECT MAX(fetched_at) FROM session_results
            UNION SELECT MAX(fetched_at) FROM drivers
        ) AS t",
        [],
        |r| r.get::<_, Option<String>>(0),
    )?)
}

// --- page inventory -------------------------------------------------------

pub fn meeting_keys(conn: &Connection, year: Option<i64>) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT meeting_key FROM meetings WHERE ?1 IS NULL OR year = ?1 ORDER BY meeting_key",
    )?;
    let v = stmt
        .query_map([year], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(v)
}

pub fn driver_years(conn: &Connection, year: Option<i64>) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT driver_id, year FROM drivers WHERE ?1 IS NULL OR year = ?1 ORDER BY year, driver_id",
    )?;
    let v = stmt
        .query_map([year], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(v)
}

/// Seasons a driver has a page for, newest first.
pub fn driver_seasons(conn: &Connection, driver_id: &str) -> Result<Vec<i64>> {
    let mut stmt =
        conn.prepare_cached("SELECT year FROM drivers WHERE driver_id = ? ORDER BY year DESC")?;
    let v = stmt
        .query_map([driver_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(v)
}

/// Seasons a constructor has a page for (it is in that year's standings), newest first.
pub fn constructor_seasons(conn: &Connection, constructor_id: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT year FROM constructor_standings WHERE constructor_id = ? ORDER BY year DESC",
    )?;
    let v = stmt
        .query_map([constructor_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(v)
}

pub fn constructor_years(conn: &Connection, year: Option<i64>) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT constructor_id, year FROM constructor_standings WHERE ?1 IS NULL OR year = ?1 ORDER BY year, constructor_id",
    )?;
    let v = stmt
        .query_map([year], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(v)
}

/// World champions of every finished season (no meeting starting within the last 3 days or later),
/// newest first: the P1 driver with team and the P1 constructor (that cup exists from 1958).
pub fn champions(conn: &Connection, now_iso: &str) -> Result<Vec<Row>> {
    query(
        conn,
        "SELECT ds.year, ds.driver_id, ds.points AS total_points, ds.wins,
                d.full_name, d.team_name,
                cs.constructor_id, cs.constructor_name
         FROM driver_standings ds
         LEFT JOIN drivers d ON d.driver_id = ds.driver_id AND d.year = ds.year
         LEFT JOIN constructor_standings cs ON cs.year = ds.year AND cs.position = 1
         WHERE ds.position = 1
           AND NOT EXISTS (SELECT 1 FROM meetings m
                           WHERE m.year = ds.year AND datetime(m.date_start, '+3 days') > datetime(?1))
         ORDER BY ds.year DESC",
        [now_iso],
    )
}
