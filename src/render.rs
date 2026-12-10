//! Page rendering: MiniJinja environment + the presenter logic of the old Nette app.

use anyhow::{Context, Result};
use chrono::{DateTime, Offset, Utc};
use minijinja::value::{Serde, Value};
use minijinja::{AutoEscape, Environment, Error, Output, State};
use rusqlite::Connection;
use serde_json::{Map, Value as Json, json};

use crate::db::{self, Row};
use crate::util::{LOCAL_TZ, atom, countdown_text, local_date, parse_ts, points, php_date};

pub const TEMPLATES: &[(&str, &str)] = &[
    ("base.html", include_str!("../templates/base.html")),
    ("macros.html", include_str!("../templates/macros.html")),
    ("home.html", include_str!("../templates/home.html")),
    ("race.html", include_str!("../templates/race.html")),
    (
        "standings.html",
        include_str!("../templates/standings.html"),
    ),
    ("seasons.html", include_str!("../templates/seasons.html")),
    ("champions.html", include_str!("../templates/champions.html")),
    ("driver.html", include_str!("../templates/driver.html")),
    (
        "constructor.html",
        include_str!("../templates/constructor.html"),
    ),
    ("404.html", include_str!("../templates/404.html")),
    ("_sync.html", include_str!("../templates/_sync.html")),
];

/// HTML escaping like PHP's htmlspecialchars(ENT_QUOTES) — what Latte does.
fn write_html_escaped(out: &mut Output, s: &str) -> std::fmt::Result {
    let mut last = 0;
    for (i, b) in s.bytes().enumerate() {
        let rep = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#039;",
            _ => continue,
        };
        out.write_str(&s[last..i])?;
        out.write_str(rep)?;
        last = i + 1;
    }
    out.write_str(&s[last..])
}

/// Formatter: none/undefined print as empty (like PHP null), floats print like PHP.
fn formatter(out: &mut Output, state: &mut State, value: &Value) -> Result<(), Error> {
    if value.is_none() || value.is_undefined() {
        return Ok(());
    }
    let s = match f64::try_from(value.clone()).ok() {
        Some(f)
            if value.kind() == minijinja::value::ValueKind::Number && value.as_i64().is_none() =>
        {
            if f.fract() == 0.0 {
                format!("{}", f as i64)
            } else {
                f.to_string()
            }
        }
        _ => value.to_string(),
    };
    if value.is_safe() || matches!(state.auto_escape(), AutoEscape::None) {
        out.write_str(&s)?;
    } else {
        write_html_escaped(out, &s)?;
    }
    Ok(())
}

fn as_f64(v: &Value) -> f64 {
    f64::try_from(v.clone()).unwrap_or(0.0)
}

pub struct Renderer {
    env: Environment<'static>,
    asset_tags: String,
}

impl Renderer {
    /// `asset_tags` = the `<script>`/`<link>` tags of the Vite entry (see [`asset_tags_from_manifest`]).
    pub fn new(asset_tags: String) -> Result<Self> {
        let mut env = Environment::new();
        env.set_syntax(
            minijinja::syntax::SyntaxConfig::builder()
                .trim_blocks(true)
                .lstrip_blocks(true)
                .build()?,
        );
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Lenient);
        env.set_auto_escape_callback(|name| {
            if name.ends_with(".html") {
                AutoEscape::Html
            } else {
                AutoEscape::None
            }
        });
        env.set_formatter(formatter);
        // Points in Slovak notation: 12,5.
        env.add_filter("pts", |v: Value| points(as_f64(&v), ','));
        env.add_filter("nn", |v: Value, fallback: Value| {
            if v.is_none() || v.is_undefined() {
                fallback
            } else {
                v
            }
        });
        env.add_filter("team_colour", |v: Value| -> Value {
            Value::from(crate::teams::colour(v.as_str().unwrap_or("")))
        });
        // Archive sessions (before 2022) only know the day: stored at midnight UTC.
        env.add_filter("has_time", |v: Value| -> bool {
            v.as_str().is_some_and(|s| !s.ends_with("T00:00:00+00:00"))
        });
        // "SEČ" / "SELČ": the local zone named right next to a start time.
        env.add_filter("tz", |v: Value| -> Value {
            match v.as_str().and_then(parse_ts) {
                Some(dt) => Value::from(tz_abbr(dt)),
                None => Value::from(""),
            }
        });
        env.add_filter("date", |v: Value, fmt: String| -> Value {
            match v.as_str().and_then(|s| local_date(s, &fmt)) {
                Some(s) => Value::from(s),
                None => Value::from(()),
            }
        });
        for (name, src) in TEMPLATES {
            env.add_template(name, src)
                .with_context(|| format!("template {name}"))?;
        }
        Ok(Self { env, asset_tags })
    }

    fn render(
        &self,
        name: &str,
        title: Option<&str>,
        show_sync: bool,
        ctx: Json,
    ) -> Result<String> {
        let mut ctx = match ctx {
            Json::Object(m) => m,
            _ => Map::new(),
        };
        ctx.insert("title".into(), title.map(Json::from).unwrap_or(Json::Null));
        ctx.insert("show_sync".into(), Json::Bool(show_sync));
        let mut v: Value = Value::from(Serde(Json::Object(ctx)));
        // asset tags must stay unescaped
        v = minijinja::context! { asset_tags => Value::from_safe_string(self.asset_tags.clone()), ..v };
        let tmpl = self.env.get_template(name)?;
        tmpl.render(v).with_context(|| format!("render {name}"))
    }

    pub fn not_found(&self) -> Result<String> {
        self.render("404.html", Some("Stránka neexistuje"), false, json!({}))
    }

    /// Footer fragment pulled into every page by nginx SSI.
    pub fn sync_fragment(&self, conn: &Connection) -> Result<String> {
        let last = db::last_sync_at(conn)?.and_then(|s| parse_ts(&s));
        let (iso, text) = match last {
            Some(dt) => {
                let l = dt.with_timezone(&LOCAL_TZ);
                (
                    Json::from(php_date(&l, "c")),
                    Json::from(php_date(&l, "j. n. Y · H:i")),
                )
            }
            None => (Json::Null, Json::Null),
        };
        let tmpl = self.env.get_template("_sync.html")?;
        Ok(tmpl.render(Value::from(Serde(
            json!({"last_sync_iso": iso, "last_sync_text": text}),
        )))?)
    }

    pub fn seasons(&self, conn: &Connection) -> Result<String> {
        let years = db::available_years(conn)?;
        let latest = db::latest_year(conn)?;
        self.render(
            "seasons.html",
            None,
            true,
            json!({"years": years, "latest": latest}),
        )
    }

    pub fn champions(&self, conn: &Connection, now: DateTime<Utc>) -> Result<String> {
        let rows = db::champions(conn, &now.format("%Y-%m-%d %H:%M:%S").to_string())?;

        // Title count per driver and constructor, most titles first (ties: earliest first title).
        let tally = |key: &str, name: &str| -> Vec<Json> {
            let mut order: Vec<String> = Vec::new();
            let mut acc: std::collections::HashMap<String, (String, Vec<i64>)> = Default::default();
            for r in rows.iter().rev() {
                let (Some(id), Some(year)) = (db::text(r, key), db::int(r, "year")) else { continue };
                let label = db::text(r, name).unwrap_or(id).to_owned();
                acc.entry(id.to_owned())
                    .or_insert_with(|| {
                        order.push(id.to_owned());
                        (label, Vec::new())
                    })
                    .1
                    .push(year);
            }
            let mut list: Vec<(usize, String, String, Vec<i64>)> = order
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    let (label, years) = acc.remove(&id).unwrap_or_default();
                    (i, id, label, years)
                })
                .collect();
            list.sort_by(|a, b| b.3.len().cmp(&a.3.len()).then(a.0.cmp(&b.0)));
            list.into_iter()
                .filter(|e| e.3.len() >= 2)
                .map(|(_, id, label, years)| json!({"id": id, "name": label, "titles": years.len(), "years": years}))
                .collect()
        };
        let drivers = tally("driver_id", "full_name");
        let constructors = tally("constructor_id", "constructor_name");

        self.render(
            "champions.html",
            Some("Majstri sveta"),
            true,
            json!({"champions": rows, "top_drivers": drivers, "top_constructors": constructors}),
        )
    }

    pub fn standings(
        &self,
        conn: &Connection,
        year: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let year = resolve_year(conn, year, now)?;
        let mut ctx = year_nav_ctx(conn, year)?;
        ctx.insert("drivers".into(), rows(db::driver_standings(conn, year)?));
        ctx.insert("status".into(), standings_status(conn, year, now)?);
        ctx.insert(
            "constructors".into(),
            rows(db::constructor_standings(conn, year)?),
        );
        self.render("standings.html", None, true, Json::Object(ctx))
    }

    pub fn race(
        &self,
        conn: &Connection,
        meeting_key: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let Some(meeting) = db::meeting(conn, meeting_key)? else {
            return Ok(None);
        };
        let year = db::int(&meeting, "year").unwrap_or(0);
        let mut sessions = Vec::new();
        for s in db::sessions(conn, meeting_key)? {
            let start = db::text(&s, "date_start").and_then(parse_ts);
            let end = db::text(&s, "date_end").and_then(parse_ts);
            let is_future = start.is_none_or(|t| t > now);
            let positions = if is_future {
                Vec::new()
            } else {
                db::session_results(conn, db::int(&s, "session_key").unwrap_or(0), year)?
            };
            // Started but nothing published yet: within a few days results are on their way,
            // later the source simply has none. No "in progress" claim from the clock alone.
            // Jolpica publishes only these; practice classifications never arrive.
            let published = matches!(
                db::text(&s, "session_name"),
                Some("Race" | "Sprint" | "Qualifying")
            );
            let awaiting = published
                && !is_future
                && positions.is_empty()
                && end.or(start).is_some_and(|e| now - e < chrono::Duration::days(3));
            let when = start.map(|t| when_text(t, now)).unwrap_or_default();
            sessions.push(json!({"session": s, "positions": positions, "is_future": is_future,
                "awaiting": awaiting, "when": when}));
        }
        self.render(
            "race.html",
            None,
            true,
            json!({"meeting": meeting, "sessions": sessions}),
        )
        .map(Some)
    }

    pub fn driver(
        &self,
        conn: &Connection,
        id: &str,
        year: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let year = resolve_year(conn, year, now)?;
        let Some(driver) = db::driver(conn, id, year)? else {
            return Ok(None);
        };
        let st = db::driver_season_stats(conn, id, year)?;
        let nav = year_nav_of(db::driver_seasons(conn, id)?, year);
        let season = db::driver_season(conn, id, year)?;
        let ctx = json!({
            "nav": nav,
            "year": year,
            "driver": driver,
            "stats": {
                "position": st.position, "total_points": st.total_points, "wins": st.wins,
                "podiums": st.podiums, "poles": st.poles, "best_finish": st.best_finish,
                "raced_rounds": st.raced_rounds, "quali_rounds": st.quali_rounds,
            },
            // A sprint result row exists (Ergast gives every classified driver a points value).
            "has_sprint": season.iter().any(|r| db::float(r, "sprint_points").is_some()),
            "season": season,
            "rank": st.position,
        });
        self.render("driver.html", None, true, ctx).map(Some)
    }

    pub fn constructor(
        &self,
        conn: &Connection,
        id: &str,
        year: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let year = resolve_year(conn, year, now)?;
        let Some(constructor) = db::constructor(conn, id, year)? else {
            return Ok(None);
        };
        // Group per meeting, keeping first-seen order (date ASC).
        let mut season: Vec<Map<String, Json>> = Vec::new();
        for r in db::constructor_season(conn, id, year)? {
            let mk = db::int(&r, "meeting_key").unwrap_or(0);
            let pts = db::float(&r, "points").unwrap_or(0.0);
            let idx = match season
                .iter()
                .position(|g| g["meeting_key"].as_i64() == Some(mk))
            {
                Some(i) => i,
                None => {
                    let mut g = Map::new();
                    g.insert("meeting_key".into(), json!(mk));
                    g.insert(
                        "meeting_name".into(),
                        r.get("meeting_name").cloned().unwrap_or(Json::Null),
                    );
                    g.insert("points".into(), json!(0.0));
                    g.insert("sprint_points".into(), json!(0.0));
                    g.insert("drivers".into(), json!([]));
                    g.insert("sprint".into(), json!([]));
                    season.push(g);
                    season.len() - 1
                }
            };
            let g = &mut season[idx];
            // Points of both sessions add up (the championship total counts sprints too);
            // the positions are listed per session.
            let total = g["points"].as_f64().unwrap_or(0.0) + pts;
            g.insert("points".into(), json!(total));
            let list = if db::text(&r, "session") == Some("Sprint") {
                let sp = g["sprint_points"].as_f64().unwrap_or(0.0) + pts;
                g.insert("sprint_points".into(), json!(sp));
                "sprint"
            } else {
                "drivers"
            };
            if let Some(Json::Array(ds)) = g.get_mut(list) {
                ds.push(Json::Object(r));
            }
        }
        let nav = year_nav_of(db::constructor_seasons(conn, id)?, year);
        let ctx = json!({
            "nav": nav,
            "year": year,
            "constructor": constructor,
            "drivers": db::constructor_drivers(conn, id, year)?,
            "season": season,
        });
        self.render("constructor.html", None, true, ctx).map(Some)
    }

    pub fn home(&self, conn: &Connection, year: Option<i64>, now: DateTime<Utc>) -> Result<String> {
        let year = resolve_year(conn, year, now)?;
        let mut meetings = db::meetings(conn, year)?;
        // State follows the Race session itself, not the weekend: a weekend with only the
        // practice sessions done is not a race in progress.
        let start_of = |m: &Row| db::text(m, "date_start").and_then(parse_ts).unwrap_or(now);
        let mut states: Vec<(DateTime<Utc>, &'static str)> = Vec::with_capacity(meetings.len());
        for m in &meetings {
            let race = db::race_session(conn, db::int(m, "meeting_key").unwrap_or(0))?;
            let start = race
                .as_ref()
                .and_then(|r| db::text(r, "date_start"))
                .and_then(parse_ts)
                .unwrap_or_else(|| start_of(m));
            let end = race
                .as_ref()
                .and_then(|r| db::text(r, "date_end"))
                .and_then(parse_ts)
                .unwrap_or(start + chrono::Duration::hours(3));
            let state = if end < now {
                "done"
            } else if start <= now {
                "running"
            } else {
                "upcoming"
            };
            states.push((start, state));
        }
        let any_running = states.iter().any(|s| s.1 == "running");
        let next_idx = states.iter().position(|s| s.1 != "done");
        let header_next = next_idx.map(|i| meetings[i].clone());
        let today = now.with_timezone(&LOCAL_TZ).date_naive();

        for (i, m) in meetings.iter_mut().enumerate() {
            let (race_start, state) = states[i];
            let key = db::int(m, "meeting_key");
            let is_past = state == "done";
            let is_live = state == "running";
            let is_next = !any_running && next_idx == Some(i);
            let local = race_start.with_timezone(&LOCAL_TZ);
            let race_when = if is_next {
                let time = php_date(&local, "H:i");
                match (local.date_naive() - today).num_days() {
                    0 => format!("dnes o {time}"),
                    1 => format!("zajtra o {time}"),
                    _ => "najbližšie".to_string(),
                }
            } else {
                String::new()
            };
            let mut winner = Json::Null;
            let mut winner_team = Json::Null;
            let mut winner_cid = Json::Null;
            if is_past
                && let Some(w) = db::meeting_winner(conn, key.unwrap_or(0), year)?
                && let Some(name) = db::text(&w, "full_name").filter(|s| !s.is_empty())
            {
                winner = Json::from(name);
                winner_team = w.get("team_name").cloned().unwrap_or(Json::Null);
                winner_cid = w.get("constructor_id").cloned().unwrap_or(Json::Null);
            }
            m.insert("race_start".into(), Json::from(atom(race_start)));
            m.insert("race_when".into(), Json::from(race_when));
            m.insert("is_past".into(), Json::Bool(is_past));
            m.insert("is_live".into(), Json::Bool(is_live));
            m.insert("is_next".into(), Json::Bool(is_next));
            m.insert("winner".into(), winner);
            m.insert("winner_team".into(), winner_team);
            m.insert("winner_cid".into(), winner_cid);
        }

        // Wins per team for the season strip legend, most wins first.
        let mut team_wins: Vec<(String, String, i64)> = Vec::new();
        for m in &meetings {
            let (Some(team), Some(cid)) = (db::text(m, "winner_team"), db::text(m, "winner_cid")) else {
                continue;
            };
            match team_wins.iter_mut().find(|t| t.0 == team) {
                Some(t) => t.2 += 1,
                None => team_wins.push((team.to_string(), cid.to_string(), 1)),
            }
        }
        team_wins.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        let team_wins: Vec<Json> = team_wins
            .into_iter()
            .map(|(name, cid, wins)| json!({"name": name, "constructor_id": cid, "wins": wins}))
            .collect();

        // Season over → World Champion; in progress → most recent race winner.
        let mut champion = Json::Null;
        let mut constructor_champion = Json::Null;
        let mut last_results = Json::Null;
        if header_next.is_none() {
            if let Some(c) = db::driver_standings(conn, year)?.into_iter().next() {
                champion = Json::Object(c);
            }
            if let Some(c) = db::constructor_standings(conn, year)?.into_iter().next() {
                constructor_champion = Json::Object(c);
            }
        } else {
            for m in meetings.iter().rev() {
                if m.get("is_past") != Some(&Json::Bool(true)) {
                    continue;
                }
                if let Some(w) =
                    db::meeting_winner(conn, db::int(m, "meeting_key").unwrap_or(0), year)?
                    && db::text(&w, "full_name").is_some_and(|s| !s.is_empty())
                {
                    last_results = json!({
                        "meeting": m,
                        "winner": {"full_name": w.get("full_name"), "team_name": w.get("team_name")},
                    });
                    break;
                }
            }
        }

        let mut next_schedule = Json::Null;
        if let Some(next) = &header_next {
            let mut sessions = db::sessions(conn, db::int(next, "meeting_key").unwrap_or(0))?;
            sessions.reverse(); // ASC by date_start
            let mut race_start = None;
            for s in sessions.iter_mut() {
                let done = db::text(s, "date_end")
                    .and_then(parse_ts)
                    .is_some_and(|e| e < now);
                if race_start.is_none() && db::text(s, "session_name") == Some("Race") {
                    race_start = db::text(s, "date_start").and_then(parse_ts);
                }
                s.insert("is_done".into(), Json::Bool(done));
            }
            let countdown = race_start.map(|t| match countdown_text(t, now) {
                None => json!({"live": true, "text": null, "target": atom(t)}),
                Some(text) => json!({"live": false, "text": text, "target": atom(t)}),
            });
            next_schedule = json!({"sessions": sessions, "countdown": countdown});
        }

        let mut ctx = year_nav_ctx(conn, year)?;
        ctx.insert(
            "next".into(),
            header_next.map(Json::Object).unwrap_or(Json::Null),
        );
        ctx.insert("next_schedule".into(), next_schedule);
        ctx.insert("last_results".into(), last_results);
        ctx.insert("champion".into(), champion);
        ctx.insert("constructor_champion".into(), constructor_champion);
        ctx.insert("team_wins".into(), Json::Array(team_wins));
        ctx.insert("meetings".into(), rows(meetings));
        self.render("home.html", None, true, Json::Object(ctx))
    }
}

fn tz_abbr(dt: DateTime<Utc>) -> &'static str {
    if dt.with_timezone(&LOCAL_TZ).offset().fix().local_minus_utc() >= 7200 {
        "SELČ"
    } else {
        "SEČ"
    }
}

/// "dnes o 14:00 SEČ", "zajtra o 14:00 SEČ", "7. 12. o 14:00 SEČ".
fn when_text(start: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let local = start.with_timezone(&LOCAL_TZ);
    let time = format!("{} {}", php_date(&local, "H:i"), tz_abbr(start));
    match (local.date_naive() - now.with_timezone(&LOCAL_TZ).date_naive()).num_days() {
        0 => format!("dnes o {time}"),
        1 => format!("zajtra o {time}"),
        _ => format!("{} o {time}", php_date(&local, "j. n.")),
    }
}

/// After which race the official standings hold: the latest race with results, capped by the round
/// Jolpica's table reports (stored by the sync) in case the table lags behind the results.
/// `pending` lists races that have started but are not in the table yet.
fn standings_status(conn: &Connection, year: i64, now: DateTime<Utc>) -> Result<Json> {
    let meetings = db::meetings(conn, year)?;
    let mut with_results = 0usize;
    let mut starts = Vec::with_capacity(meetings.len());
    for m in &meetings {
        let key = db::int(m, "meeting_key").unwrap_or(0);
        let race = db::race_session(conn, key)?;
        starts.push(race.as_ref().and_then(|r| db::text(r, "date_start")).and_then(parse_ts));
        if db::meeting_winner(conn, key, year)?.is_some() {
            with_results = starts.len(); // through the latest race with results
        }
    }
    // Jolpica labels the table with the latest scheduled round even before that race is run,
    // so the round only caps the count; the races with results set it.
    let counted = match db::get_state(conn, &format!("standings_round:{year}"))? {
        Some(r) => r.parse::<usize>().unwrap_or(with_results).min(with_results),
        None => with_results,
    }
    .min(meetings.len());
    let last = counted.checked_sub(1).map(|i| {
        json!({"meeting_name": meetings[i].get("meeting_name"), "race_start": starts[i].map(atom)})
    });
    let pending: Vec<Json> = meetings
        .iter()
        .zip(&starts)
        .skip(counted)
        .filter(|(_, s)| s.is_some_and(|s| s <= now))
        .map(|(m, _)| json!({"meeting_name": m.get("meeting_name"), "meeting_key": m.get("meeting_key")}))
        .collect();
    Ok(json!({"counted": counted, "total": meetings.len(), "last": last, "pending": pending}))
}

fn rows(r: Vec<Row>) -> Json {
    Json::Array(r.into_iter().map(Json::Object).collect())
}

/// `$year ?? latest ?? date('Y')`
fn resolve_year(conn: &Connection, year: Option<i64>, now: DateTime<Utc>) -> Result<i64> {
    Ok(match year {
        Some(y) => y,
        None => match db::latest_year(conn)? {
            Some(y) => y,
            None => php_date(&now.with_timezone(&LOCAL_TZ), "Y").parse()?,
        },
    })
}

fn year_nav_ctx(conn: &Connection, year: i64) -> Result<Map<String, Json>> {
    Ok(year_nav_of(db::available_years(conn)?, year))
}

/// `years`/`prev_year`/`next_year` for the year switcher over a given list (newest first).
fn year_nav_of(years: Vec<i64>, year: i64) -> Map<String, Json> {
    let idx = years.iter().position(|&y| y == year);
    let next_year = idx.filter(|&i| i > 0).map(|i| years[i - 1]);
    let prev_year = idx.and_then(|i| years.get(i + 1).copied());
    let mut m = Map::new();
    m.insert("year".into(), json!(year));
    m.insert("years".into(), json!(years));
    m.insert("next_year".into(), json!(next_year));
    m.insert("prev_year".into(), json!(prev_year));
    m
}

/// Build the `<script>`/`<link>` tags for the `main.js` Vite entry exactly like Nette's `{asset}`.
pub fn asset_tags_from_manifest(manifest: &str) -> Result<String> {
    let m: Json = serde_json::from_str(manifest).context("vite manifest")?;
    let entry = &m["main.js"];
    let file = entry["file"].as_str().context("manifest: main.js.file")?;
    let mut tags = format!(r#"<script src="/assets/{file}" type="module" crossorigin></script>"#);
    if let Some(css) = entry["css"].as_array() {
        for c in css.iter().filter_map(|c| c.as_str()) {
            tags.push_str(&format!(
                r#"<link rel="stylesheet" href="/assets/{c}" crossorigin>"#
            ));
        }
    }
    Ok(tags)
}

/// Raw template sources (for change detection).
pub const TEMPLATE_SOURCES: [&str; 10] = [
    TEMPLATES[0].1,
    TEMPLATES[1].1,
    TEMPLATES[2].1,
    TEMPLATES[3].1,
    TEMPLATES[4].1,
    TEMPLATES[5].1,
    TEMPLATES[6].1,
    TEMPLATES[7].1,
    TEMPLATES[8].1,
    TEMPLATES[9].1,
];
