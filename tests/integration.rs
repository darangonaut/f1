use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use f1gen::jolpica::{self, Api, ConstructorStanding, DriverStanding, Race, ResultRow};
use f1gen::render::Renderer;
use f1gen::telegram::{self, Notifier};
use f1gen::{db, site, sync, util};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

/// Serves fixtures; only round 22 of 2026 has classifications.
#[derive(Default)]
struct FakeApi {
    calls: Vec<String>,
    /// Replaces the round 22 race classification (a correction, or an empty answer).
    race_22: Option<Vec<ResultRow>>,
    /// The schedule request fails (outage after all retries).
    schedule_fails: bool,
    /// The API answers with an empty 2026 schedule.
    schedule_empty: bool,
}

impl Api for FakeApi {
    fn schedule(&mut self, year: i32) -> anyhow::Result<Vec<Race>> {
        self.calls.push(format!("schedule {year}"));
        if self.schedule_fails {
            anyhow::bail!("Jolpica request {year}/races failed");
        }
        Ok(if year == 2026 && !self.schedule_empty {
            jolpica::parse_schedule(&fixture("schedule_2026.json"))
        } else {
            vec![]
        })
    }
    fn race_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        self.calls.push(format!("results {year}/{round}"));
        if (year, round) == (2026, 22) {
            if let Some(rows) = &self.race_22 {
                return rows.clone();
            }
            jolpica::parse_results(&fixture("results_2026_22.json"), "Results")
        } else {
            vec![]
        }
    }
    fn sprint_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        self.calls.push(format!("sprint {year}/{round}"));
        jolpica::parse_results(&fixture("sprint_2026_22.json"), "SprintResults")
    }
    fn qualifying_results(&mut self, year: i32, round: i64) -> Vec<ResultRow> {
        self.calls.push(format!("qualifying {year}/{round}"));
        if (year, round) == (2026, 22) {
            jolpica::parse_results(&fixture("qualifying_2026_22.json"), "QualifyingResults")
        } else {
            vec![]
        }
    }
    fn driver_standings(&mut self, _year: i32) -> Vec<DriverStanding> {
        jolpica::parse_driver_standings(&fixture("driver_standings_2026.json"))
    }
    fn constructor_standings(&mut self, _year: i32) -> Vec<ConstructorStanding> {
        jolpica::parse_constructor_standings(&fixture("constructor_standings_2026.json"))
    }
    fn standings_round(&self) -> Option<i64> {
        jolpica::parse_standings_round(&fixture("driver_standings_2026.json"))
    }
}

#[derive(Default)]
struct FakeNotifier {
    sent: Vec<String>,
    /// Every send fails (Telegram down).
    fail: bool,
}

impl Notifier for FakeNotifier {
    fn send(&mut self, text: &str) -> bool {
        self.sent.push(text.to_string());
        !self.fail
    }
}

/// Wednesday between the Qatar (round 22) and Abu Dhabi (round 23) weekends.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0).unwrap()
}

fn synced_db() -> (rusqlite::Connection, sync::SyncOutcome) {
    let mut conn = db::open_in_memory().unwrap();
    let mut api = FakeApi::default();
    let out = sync::run(&mut conn, &mut api, None, now()).unwrap();
    (conn, out)
}

fn renderer() -> Renderer {
    let manifest = r#"{"main.js":{"file":"main-abc.js","css":["main-def.css"],"isEntry":true}}"#;
    Renderer::new(f1gen::render::asset_tags_from_manifest(manifest).unwrap()).unwrap()
}

fn tmpdir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("f1gen-test-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

// ---- Jolpica parsing ------------------------------------------------------

#[test]
fn parses_schedule() {
    let races = jolpica::parse_schedule(&fixture("schedule_2026.json"));
    assert_eq!(races.len(), 23);
    let last = races.last().unwrap();
    assert_eq!(last.round, "23");
    assert_eq!(last.race_name.as_deref(), Some("Abu Dhabi Grand Prix"));
    assert!(last.first_practice.is_some() && last.qualifying.is_some());
    let sprint_rounds: Vec<_> = races
        .iter()
        .filter(|r| r.sprint.is_some())
        .map(|r| r.round.as_str())
        .collect();
    assert_eq!(sprint_rounds, ["2", "4", "5", "9", "12", "17"]);
}

#[test]
fn parses_results_and_maps_status() {
    let rows = jolpica::parse_results(&fixture("results_2026_22.json"), "Results");
    assert_eq!(rows.len(), 22);
    let winner = sync::map_result_row(&rows[0], "antonelli");
    assert_eq!(winner.position, Some(1));
    assert_eq!(winner.points, Some(25.0));
    assert!(winner.duration.unwrap() > 3000.0);
    assert_eq!((winner.dnf, winner.dns, winner.dsq), (0, 0, 0));
    let retired = sync::map_result_row(rows.last().unwrap(), "x");
    assert_eq!((retired.dnf, retired.dns, retired.dsq), (1, 0, 0));

    let q = jolpica::parse_results(&fixture("qualifying_2026_22.json"), "QualifyingResults");
    assert!(!q.is_empty());
    let m = sync::map_result_row(&q[0], "x");
    assert_eq!(m.position, Some(1));
    assert_eq!(m.points, None);

    assert!(jolpica::parse_results(&fixture("sprint_2026_22.json"), "SprintResults").is_empty());
    assert!(jolpica::parse_schedule(&Value::Null).is_empty());
}

#[test]
fn parses_standings() {
    let d = jolpica::parse_driver_standings(&fixture("driver_standings_2026.json"));
    let c = jolpica::parse_constructor_standings(&fixture("constructor_standings_2026.json"));
    assert!(d.len() > 15 && c.len() > 8);
    assert_eq!(d[0].position.as_deref(), Some("1"));
}

#[test]
fn classification_codes() {
    let row = |pt: &str, status: &str| ResultRow {
        position: Some("5".into()),
        position_text: Some(pt.into()),
        status: Some(status.into()),
        ..Default::default()
    };
    let m = |r: ResultRow| {
        let x = sync::map_result_row(&r, "d");
        (x.dnf, x.dns, x.dsq)
    };
    assert_eq!(m(row("D", "")), (0, 0, 1));
    assert_eq!(m(row("5", "Disqualified")), (0, 0, 1));
    assert_eq!(m(row("W", "")), (0, 1, 0));
    assert_eq!(m(row("F", "")), (0, 1, 0));
    assert_eq!(m(row("N", "")), (1, 0, 0));
    assert_eq!(m(row("5", "Finished")), (0, 0, 0));
}

// ---- sync + Telegram de-duplication ---------------------------------------

#[test]
fn sync_imports_and_notifies_once() {
    let (mut conn, out) = synced_db();
    assert_eq!(out.year, 2026);
    assert_eq!(out.new_races.len(), 1, "only round 22 has results");
    assert_eq!(out.new_races[0].meeting_key, 202622);

    let mut tg = FakeNotifier::default();
    let n = telegram::notify_pending(&conn, Some(&mut tg), true).unwrap();
    assert_eq!(n, 1);
    let msg = &tg.sent[0];
    assert!(
        msg.starts_with(
            "🏁 *Qatar Grand Prix*\n\n🥇 Andrea Kimi Antonelli — Mercedes \\(25 pts\\)\n🥈 "
        ),
        "{msg}"
    );
    assert!(
        msg.ends_with("\n\n[Full results](https://f1\\.markuska\\.cz/race/202622)"),
        "{msg}"
    );
    assert_eq!(msg.matches('\n').count(), 6);

    // Second run: results already stored → nothing new, nothing sent, no refetch of round 22.
    let mut api = FakeApi::default();
    let again = sync::run(&mut conn, &mut api, None, now()).unwrap();
    assert!(again.new_races.is_empty());
    assert!(!api.calls.contains(&"results 2026/22".to_string()));
    assert!(!api.calls.contains(&"qualifying 2026/22".to_string()));
    let mut tg2 = FakeNotifier::default();
    telegram::notify_pending(&conn, Some(&mut tg2), true).unwrap();
    assert!(tg2.sent.is_empty());

    // Future sessions are never fetched (Abu Dhabi, round 23).
    assert!(!api.calls.iter().any(|c| c.ends_with("/23")));
}

#[test]
fn notification_waits_for_a_successful_run() {
    // Run 1 imports the race, then site generation fails: main() never reaches the notify step.
    let (mut conn, _) = synced_db();

    // Run 2: nothing new to import, but the queued message is sent once the site is built.
    let mut api = FakeApi::default();
    let again = sync::run(&mut conn, &mut api, None, now()).unwrap();
    assert!(again.new_races.is_empty());
    let mut tg = FakeNotifier::default();
    assert_eq!(telegram::notify_pending(&conn, Some(&mut tg), true).unwrap(), 1);
    assert!(tg.sent[0].starts_with("🏁 *Qatar Grand Prix*"));

    // Run 3: already sent → nothing.
    let mut tg = FakeNotifier::default();
    assert_eq!(telegram::notify_pending(&conn, Some(&mut tg), true).unwrap(), 0);
    assert!(tg.sent.is_empty());
}

#[test]
fn failed_send_is_retried_then_dropped() {
    let (conn, _) = synced_db();
    let mut down = FakeNotifier {
        fail: true,
        ..Default::default()
    };
    for _ in 0..3 {
        assert_eq!(telegram::notify_pending(&conn, Some(&mut down), true).unwrap(), 0);
    }
    assert_eq!(down.sent.len(), 3, "tried on three runs");
    let mut tg = FakeNotifier::default();
    assert_eq!(telegram::notify_pending(&conn, Some(&mut tg), true).unwrap(), 0, "gave up");
}

#[test]
fn no_notify_and_unconfigured_send_nothing() {
    let (conn, _) = synced_db();
    let mut tg = FakeNotifier::default();
    assert_eq!(
        telegram::notify_pending(&conn, Some(&mut tg), false).unwrap(),
        0
    );
    assert!(tg.sent.is_empty());
    // --no-notify drops the queue: a later run does not send it either.
    assert_eq!(telegram::notify_pending(&conn, Some(&mut tg), true).unwrap(), 0);
    assert!(tg.sent.is_empty());

    let (conn, _) = synced_db();
    assert_eq!(telegram::notify_pending(&conn, None, true).unwrap(), 0);
}

#[test]
fn markdown_escape() {
    assert_eq!(
        telegram::escape("São Paulo Grand Prix (Sprint) 1.5-2!"),
        "São Paulo Grand Prix \\(Sprint\\) 1\\.5\\-2\\!"
    );
}

#[test]
fn sync_stores_sessions_in_utc_atom() {
    let (conn, _) = synced_db();
    let s: String = conn
        .query_row(
            "SELECT date_start FROM sessions WHERE session_key = 2026230",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(s.ends_with("+00:00"), "{s}");
    let m: (String, String) = conn
        .query_row(
            "SELECT country_code, date_start FROM meetings WHERE meeting_key = 202623",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(m.0, "UAE");
}

// ---- rendering --------------------------------------------------------------

#[test]
fn renders_home_with_next_event_and_last_winner() {
    let (conn, _) = synced_db();
    let html = renderer().home(&conn, None, now()).unwrap();
    assert!(html.contains(r#"<h1 class="page-title"><a href="/race/202623""#), "next event is the headline");
    assert!(html.contains("Abu Dhabi Grand Prix"));
    assert!(html.contains("Andrea Kimi Antonelli"));
    // Season strip: past races coloured by the winner's team, legend counts wins per team.
    assert!(html.contains("background: #00A19C"), "Mercedes colour in the strip");
    assert!(html.contains(r#"<span class="font-semibold">Mercedes</span>"#), "legend");
    assert!(html.contains(r#"class="block border-2 border-ink""#), "next race cell is an outline");
    assert!(html.contains(r#"<script src="/assets/main-abc.js" type="module" crossorigin></script><link rel="stylesheet" href="/assets/main-def.css" crossorigin>"#));
    assert!(html.contains(r#"<!--# include virtual="/_sync.html" -->"#));
    // Session times are shown in Europe/Bratislava (CET in December): FP1 09:30 UTC → 10:30.
    assert!(html.contains("Tréning 1 4. 12. 10:30"), "FP1 local time");
    assert!(html.contains("o 4 dni"), "countdown");
    assert!(html.contains("data-countdown=\"2026-12-06T13:00:00+00:00\""));
}

#[test]
fn sync_drops_sessions_the_schedule_no_longer_lists() {
    let (mut conn, _) = synced_db();
    // Leftovers of an older calendar on round 2 (a sprint weekend in the fixture):
    // a result-less Practice 2 and a Practice 3 that somehow has results.
    conn.execute_batch(
        "INSERT INTO sessions (session_key, meeting_key, session_name, session_type, date_start, date_end, fetched_at)
         VALUES (2026025, 202602, 'Practice 2', 'Practice', '2026-10-23T21:00:00+00:00', '2026-10-23T22:00:00+00:00', 'x'),
                (2026026, 202602, 'Practice 3', 'Practice', '2026-10-24T17:30:00+00:00', '2026-10-24T18:30:00+00:00', 'x');
         INSERT INTO session_results (session_key, driver_id, position, fetched_at) VALUES (2026026, 'antonelli', 1, 'x');",
    )
    .unwrap();
    let mut api = FakeApi::default();
    sync::run(&mut conn, &mut api, None, now()).unwrap();
    let names: Vec<String> = conn
        .prepare("SELECT session_name FROM sessions WHERE meeting_key = 202602 ORDER BY session_key")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!names.contains(&"Practice 2".to_string()), "stale result-less session removed: {names:?}");
    assert!(names.contains(&"Practice 3".to_string()), "a session with results is never removed");
    assert!(names.contains(&"Sprint Qualifying".to_string()) && names.contains(&"Sprint".to_string()));
}

#[test]
fn unknown_pole_count_is_a_dash_not_zero() {
    let (conn, _) = synced_db();
    let r = renderer();
    // Fixture: round 22 has race and qualifying results → poles are known.
    let d = r.driver(&conn, "russell", Some(2026), now()).unwrap().unwrap();
    assert!(!d.contains("neuvádzame"));
    // Without the qualifying classification the count is unknown, not 0.
    conn.execute(
        "DELETE FROM session_results WHERE session_key IN (SELECT session_key FROM sessions WHERE session_name = 'Qualifying')",
        [],
    )
    .unwrap();
    let d = r.driver(&conn, "russell", Some(2026), now()).unwrap().unwrap();
    assert!(d.contains("Prvé miesta v kvalifikácii neuvádzame: archív nemá výsledky kvalifikácií pre sezónu 2026"));
    // Counted from the classification, so not called "pole" (grid penalties move the official one).
    assert!(d.contains(r#"<dt class="text-[13px] text-muted">1. v kvalifikácii</dt>"#));
    assert!(d.contains(r#"<dd class="display text-[40px] m-0">—</dd>"#));
}

#[test]
fn archive_pages_keep_their_context() {
    let (conn, _) = synced_db();
    // Older seasons so the year navigation has more than five years.
    for y in 1950..=1955 {
        conn.execute(
            "INSERT INTO meetings (meeting_key, year, meeting_name, date_start, fetched_at) VALUES (?1, ?2, 'GP', ?3, 'x')",
            (y * 100 + 1, y, format!("{y}-05-01T12:00:00+00:00")),
        )
        .unwrap();
    }
    let r = renderer();
    let st = r.standings(&conn, Some(2026), now()).unwrap();
    assert!(st.contains("všetky sezóny"));
    assert!(st.contains(r#"href="/standings/1950""#), "the year list stays on standings");
    let old = r.standings(&conn, Some(1950), now()).unwrap();
    assert!(old.contains("Pohár konštruktérov sa udeľuje od roku 1958."));
    let home = r.home(&conn, Some(1953), now()).unwrap();
    assert!(home.contains(r#"href="/season/1950""#), "on the season overview it stays on seasons");
}

#[test]
fn sprint_weekend_uses_sprint_labels() {
    let (conn, _) = synced_db();
    let r = renderer();
    let race = r.race(&conn, 202602, now()).unwrap().unwrap();
    assert!(race.contains(">Šprint kvalifikácia</h2>"));
    assert!(race.contains(">Šprint</h2>"));
    assert!(!race.contains(">Tréning 2</h2>"), "a sprint weekend has one practice");
    assert!(!race.contains("Sprint Qualifying"), "no untranslated session name");

    // Home schedule of an upcoming sprint weekend (the season's second round).
    let before = Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
    let home = r.home(&conn, None, before).unwrap();
    assert!(home.contains("Šprint kvalifikácia 13. 3."));
    assert!(home.contains("Šprint 14. 3."));
}

#[test]
fn weekend_in_progress_is_not_a_race_in_progress() {
    let (conn, _) = synced_db();
    let r = renderer();
    // Sunday 12:00 local: practice and qualifying are done, the race starts at 14:00.
    let sunday = Utc.with_ymd_and_hms(2026, 12, 6, 11, 0, 0).unwrap();
    let html = r.home(&conn, None, sunday).unwrap();
    assert!(html.contains("Dnes o 14:00"), "list shows the race time");
    assert!(html.contains("6. 12."), "list shows the race date, not the weekend start");
    assert!(!html.contains("pretek beží"));
    assert!(!html.contains("Práve prebieha"));
    assert!(html.contains("Víťazstvá tímov v sezóne"));

    // After the planned start: no claim that it is running, only that results are not in.
    let during = Utc.with_ymd_and_hms(2026, 12, 6, 14, 0, 0).unwrap();
    let html = r.home(&conn, None, during).unwrap();
    assert!(html.contains("Plánovaný štart: 14:00 SEČ"));
    assert!(html.contains("Výsledky zatiaľ nie sú dostupné"));
    assert!(!html.contains("pretek beží") && !html.contains("Práve prebieha"));
    let race = r.race(&conn, 202623, during).unwrap().unwrap();
    assert!(race.contains("Plánovaný štart: 14:00 SEČ · Výsledky zatiaľ nie sú dostupné."));

    // Saturday: tomorrow's race.
    let saturday = Utc.with_ymd_and_hms(2026, 12, 5, 16, 0, 0).unwrap();
    assert!(r.home(&conn, None, saturday).unwrap().contains("Zajtra o 14:00"));
}

#[test]
fn renders_race_standings_driver_constructor_404() {
    let (conn, _) = synced_db();
    let r = renderer();
    let race = r.race(&conn, 202622, now()).unwrap().unwrap();
    assert!(race.contains(r#"<h2 class="display text-[26px] m-0">Pretek</h2>"#));
    assert!(race.contains(r#"<a href="/driver/antonelli/2026" class="font-bold">Andrea Kimi Antonelli</a>"#));
    assert!(race.contains(r#"style="background: #00A19C""#), "team swatch");
    assert!(race.contains("DNF"));
    assert!(r.race(&conn, 999, now()).unwrap().is_none());

    let future = r.race(&conn, 202623, now()).unwrap().unwrap();
    assert!(future.contains("Plánovaný štart 6. 12. o 14:00 SEČ."), "start time with the local zone");

    let st = r.standings(&conn, None, now()).unwrap();
    assert!(st.contains("Poradie 2026"));
    assert!(st.contains("/constructor/mercedes/2026"));

    let d = r.driver(&conn, "antonelli", None, now()).unwrap().unwrap();
    assert!(d.contains("Qatar Grand Prix"));
    assert!(r.driver(&conn, "nobody", None, now()).unwrap().is_none());

    let c = r
        .constructor(&conn, "mercedes", Some(2026), now())
        .unwrap()
        .unwrap();
    assert!(c.contains("Mercedes") && c.contains("Jazdci"));

    let nf = r.not_found().unwrap();
    assert!(nf.contains("<title>Stránka neexistuje · F1 · markuska.cz</title>"));
    assert!(!nf.contains("_sync.html"));
}

#[test]
fn standings_say_which_races_they_count() {
    let (conn, _) = synced_db();
    let r = renderer();
    // Fixture standings are after round 22 of 23.
    let st = r.standings(&conn, Some(2026), now()).unwrap();
    assert!(st.contains("Po 22 z 23 pretekov"), "{st}");
    assert!(st.contains("naposledy Qatar Grand Prix, 29. 11."));
    assert!(!st.contains("ešte nie je započítaná"));

    // The finale has started, the table still holds round 22: say so instead of guessing.
    let sunday_evening = Utc.with_ymd_and_hms(2026, 12, 6, 16, 0, 0).unwrap();
    let st = r.standings(&conn, Some(2026), sunday_evening).unwrap();
    assert!(st.contains("Abu Dhabi Grand Prix</a> ešte nie je započítaná"));
    // Jolpica already labels the table with the finale's round: no results, not counted.
    db::set_state(&conn, "standings_round:2026", "23").unwrap();
    let st = r.standings(&conn, Some(2026), sunday_evening).unwrap();
    assert!(st.contains("Po 22 z 23 pretekov"));
    let race = r.race(&conn, 202623, sunday_evening).unwrap().unwrap();
    assert!(race.contains("Výsledky zatiaľ nie sú dostupné."));

    // Once the finale has results the table is final.
    conn.execute_batch(
        "INSERT INTO sessions (session_key, meeting_key, session_name, session_type, date_start, date_end, fetched_at)
             VALUES (2026230, 202623, 'Race', 'Race', '2026-12-06T13:00:00+00:00', '2026-12-06T15:00:00+00:00', 'x')
             ON CONFLICT(session_key) DO NOTHING;
         INSERT INTO session_results (session_key, driver_id, position, fetched_at) VALUES (2026230, 'russell', 1, 'x');",
    )
    .unwrap();
    let st = r.standings(&conn, Some(2026), sunday_evening).unwrap();
    assert!(st.contains("Konečné poradie po 23 pretekoch"));
    assert!(!st.contains("ešte nie je započítaná"));
}

#[test]
fn driver_and_team_pages_switch_seasons() {
    let (conn, _) = synced_db();
    conn.execute_batch(
        "INSERT INTO drivers (driver_id, year, full_name, constructor_id, team_name, fetched_at)
             VALUES ('russell', 2024, 'George Russell', 'mercedes', 'Mercedes', 'x');
         INSERT INTO constructor_standings (year, constructor_id, constructor_name, position, points, wins, fetched_at)
             VALUES (2024, 'mercedes', 'Mercedes', 4, 468, 4, 'x');",
    )
    .unwrap();
    let r = renderer();
    let d = r.driver(&conn, "russell", Some(2026), now()).unwrap().unwrap();
    assert!(d.contains(r#"href="/driver/russell/2024""#), "only seasons the driver raced");
    assert!(!d.contains(r#"href="/driver/russell/2025""#));
    let c = r.constructor(&conn, "mercedes", Some(2026), now()).unwrap().unwrap();
    assert!(c.contains(r#"href="/constructor/mercedes/2024""#));
    // A season added to a driver re-renders their older season pages too, once.
    let out = tmpdir("seasons");
    let pages = site::plan_into(&conn, Some(2026), Some(&out)).unwrap();
    assert!(pages.contains(&site::Page::Driver("russell".into(), Some(2024))));
    site::build(&r, &conn, &out, &pages, now()).unwrap();
    let pages = site::plan_into(&conn, Some(2026), Some(&out)).unwrap();
    assert!(!pages.contains(&site::Page::Driver("russell".into(), Some(2024))));
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn escapes_like_latte() {
    let conn = db::open_in_memory().unwrap();
    conn.execute_batch(
        "INSERT INTO meetings VALUES (202501, 2025, 'A <b>&\"x''s', NULL, 'X', 'X', 'L', 'L', '2025-03-01T00:00:00+00:00', '2025-03-01 10:00:00');",
    )
    .unwrap();
    let html = renderer().race(&conn, 202501, now()).unwrap().unwrap();
    assert!(html.contains("A &lt;b&gt;&amp;&quot;x&#039;s"), "{html}");
}

#[test]
fn sync_fragment_shows_local_time() {
    let (conn, _) = synced_db();
    let frag = renderer().sync_fragment(&conn).unwrap();
    assert!(
        frag.contains(r#"<time datetime="2026-12-02T13:00:00+01:00">2. 12. 2026 · 13:00</time>"#),
        "{frag}"
    );
}

// ---- incremental generation --------------------------------------------------

#[test]
fn incremental_build_writes_only_changed_pages() {
    let (conn, _) = synced_db();
    let r = renderer();
    let out = tmpdir("incr");

    let all = site::plan(&conn, None).unwrap();
    let first = site::build(&r, &conn, &out, &all, now()).unwrap();
    assert!(first.rendered > 50);
    assert_eq!(first.written, first.rendered + 1, "+ _sync.html");
    assert!(out.join("race/202622/index.html").exists());
    assert!(out.join("driver/antonelli/index.html").exists());
    assert!(out.join("driver/antonelli/2026/index.html").exists());
    assert!(out.join("404.html").exists());

    // Same data, same time → nothing rewritten.
    let year_pages = site::plan(&conn, Some(2026)).unwrap();
    let again = site::build(&r, &conn, &out, &year_pages, now()).unwrap();
    assert_eq!(again.written, 0);

    // A result changes → only pages that show it are rewritten.
    conn.execute(
        "UPDATE session_results SET points = 26 WHERE session_key = 2026220 AND position = 1",
        [],
    )
    .unwrap();
    let changed = site::build(&r, &conn, &out, &year_pages, now()).unwrap();
    assert!(
        changed.written >= 2 && changed.written < 10,
        "written {}",
        changed.written
    );

    // No temp files left behind.
    let leftovers = walk(&out)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftovers, 0);
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn full_build_swaps_release_atomically() {
    let (conn, _) = synced_db();
    let r = renderer();
    let root = tmpdir("full");
    let layout = site::Layout { root: root.clone() };
    assert!(layout.current().is_none());
    let mut releases = Vec::new();
    for i in 0..3 {
        let rel = layout
            .new_release(now() + chrono::Duration::seconds(i))
            .unwrap();
        site::build(&r, &conn, &rel, &site::plan(&conn, None).unwrap(), now()).unwrap();
        layout.activate(&rel, 2).unwrap();
        assert_eq!(
            layout.current().unwrap().canonicalize().unwrap(),
            rel.canonicalize().unwrap()
        );
        releases.push(rel);
    }
    assert!(!releases[0].exists(), "old release pruned");
    assert!(releases[1].exists() && releases[2].exists());
    assert!(root.join("site/index.html").exists());
    let _ = fs::remove_dir_all(&root);
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p))
        } else {
            out.push(p)
        }
    }
    out
}

// ---- PHP-compatible helpers ---------------------------------------------------

#[test]
fn php_helpers() {
    assert_eq!(util::points(12.5, ','), "12,5");
    assert_eq!(util::points(0.5, '.'), "0.5");
    assert_eq!(util::points(437.0, ','), "437");
    assert_eq!(util::points(0.0, ','), "0");
    assert_eq!(util::points(395.50000000001, ','), "395,5");
    assert_eq!(util::php_int("12"), 12);
    assert_eq!(util::php_int("x"), 0);
    assert_eq!(util::php_float("3.5"), 3.5);
    // summer time
    assert_eq!(
        util::local_date("2026-07-05T14:00:00+00:00", "j. n. · H:i").unwrap(),
        "5. 7. · 16:00"
    );
    let t = Utc.with_ymd_and_hms(2026, 12, 6, 13, 0, 0).unwrap();
    assert_eq!(util::countdown_text(t, now()).unwrap(), "o 4 dni 1 h");
    assert_eq!(
        util::countdown_text(t, t - chrono::Duration::minutes(90)).unwrap(),
        "o 1 h 30 min"
    );
    assert_eq!(
        util::countdown_text(t, t - chrono::Duration::days(1)).unwrap(),
        "o 1 deň"
    );
    assert_eq!(
        util::countdown_text(t, t - chrono::Duration::days(5)).unwrap(),
        "o 5 dní"
    );
    assert!(util::countdown_text(t, t).is_none());
    assert_eq!(
        sync::country_code(Some("Abu Dhabi")).as_deref(),
        Some("ABU")
    );
    assert_eq!(sync::country_code(Some("Österreich")).as_deref(), Some("ÖST"));
    assert_eq!(sync::country_code(Some("Éire")).as_deref(), Some("ÉIR"));
    assert_eq!(sync::country_code(Some("Ål")).as_deref(), Some("ÅL"));
}

#[test]
fn env_file_parsing() {
    let m = f1gen::config::parse_env_file("# c\nexport A=1\nB=\"two words\"\nC='x'\n\nD = y\n");
    assert_eq!(m["A"], "1");
    assert_eq!(m["B"], "two words");
    assert_eq!(m["C"], "x");
    assert_eq!(m["D"], "y");
}

/// Round 22 with P2 and P3 swapped, as after a stewards' decision.
fn corrected_22() -> Vec<ResultRow> {
    let mut rows = jolpica::parse_results(&fixture("results_2026_22.json"), "Results");
    let (a, b) = (rows[1].driver.clone(), rows[2].driver.clone());
    rows[1].driver = b;
    rows[2].driver = a;
    rows
}

fn stored_p2(conn: &rusqlite::Connection) -> String {
    conn.query_row(
        "SELECT driver_id FROM session_results WHERE session_key = 2026220 AND position = 2",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn race_22_rows(conn: &rusqlite::Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM session_results WHERE session_key = 2026220",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn corrected_results_replace_stored_ones_without_a_second_notification() {
    let (mut conn, _) = synced_db();
    assert_eq!(stored_p2(&conn), "russell");

    let later = now() + chrono::Duration::hours(2);
    let mut api = FakeApi {
        race_22: Some(corrected_22()),
        ..Default::default()
    };
    let out = sync::run(&mut conn, &mut api, None, later).unwrap();
    assert!(api.calls.contains(&"results 2026/22".to_string()));
    assert_eq!(stored_p2(&conn), "piastri");
    assert!(out.new_races.is_empty(), "a correction must not notify Telegram again");
    assert!(out.touched_meetings.contains(&202622), "the race page is rebuilt");

    // Within the hour the session is not asked again.
    let mut api = FakeApi::default();
    sync::run(&mut conn, &mut api, None, later + chrono::Duration::minutes(15)).unwrap();
    assert!(!api.calls.contains(&"results 2026/22".to_string()));
}

#[test]
fn empty_or_unchanged_recheck_keeps_results() {
    let (mut conn, _) = synced_db();
    let before = race_22_rows(&conn);

    let mut api = FakeApi {
        race_22: Some(vec![]),
        ..Default::default()
    };
    let out = sync::run(&mut conn, &mut api, None, now() + chrono::Duration::hours(2)).unwrap();
    assert!(api.calls.contains(&"results 2026/22".to_string()));
    assert_eq!(race_22_rows(&conn), before, "an empty answer must not delete results");
    assert!(!out.touched_meetings.contains(&202622));

    let mut api = FakeApi::default();
    let out = sync::run(&mut conn, &mut api, None, now() + chrono::Duration::hours(4)).unwrap();
    assert!(api.calls.contains(&"results 2026/22".to_string()));
    assert_eq!(race_22_rows(&conn), before);
    assert!(out.new_races.is_empty());
    assert!(!out.touched_meetings.contains(&202622), "unchanged results rebuild nothing");
}

#[test]
fn old_results_are_not_rechecked() {
    let (mut conn, _) = synced_db();
    let mut api = FakeApi {
        race_22: Some(corrected_22()),
        ..Default::default()
    };
    sync::run(&mut conn, &mut api, None, now() + chrono::Duration::days(10)).unwrap();
    assert!(!api.calls.contains(&"results 2026/22".to_string()));
    assert_eq!(stored_p2(&conn), "russell");
}

// ---- Jolpica outages ------------------------------------------------------------

#[test]
fn schedule_outage_fails_the_sync_instead_of_falling_back() {
    let mut conn = db::open_in_memory().unwrap();
    let mut api = FakeApi {
        schedule_fails: true,
        ..Default::default()
    };
    assert!(sync::run(&mut conn, &mut api, None, now()).is_err());
    assert_eq!(api.calls, vec!["schedule 2026"], "no fallback to 2025 on an outage");
}

#[test]
fn empty_new_season_falls_back_to_the_previous_year() {
    let mut conn = db::open_in_memory().unwrap();
    let mut api = FakeApi::default();
    let january = Utc.with_ymd_and_hms(2027, 1, 5, 12, 0, 0).unwrap();
    let out = sync::run(&mut conn, &mut api, None, january).unwrap();
    assert_eq!(out.year, 2026);
    assert_eq!(api.calls[..2], ["schedule 2027", "schedule 2026"]);
}

#[test]
fn empty_schedule_for_a_stored_season_is_an_error() {
    let (mut conn, _) = synced_db();
    let mut api = FakeApi {
        schedule_empty: true,
        ..Default::default()
    };
    assert!(sync::run(&mut conn, &mut api, None, now()).is_err());
    assert_eq!(api.calls, vec!["schedule 2026"]);
}

#[test]
fn rate_limit_wait_stays_within_the_budget() {
    use std::time::Duration;
    let budget = jolpica::CRON_BUDGET;
    assert_eq!(jolpica::retry_wait(Some("30"), budget), Some(Duration::from_secs(30)));
    assert_eq!(jolpica::retry_wait(Some("1"), budget), Some(Duration::from_secs(5)));
    assert_eq!(jolpica::retry_wait(None, budget), Some(Duration::from_secs(60)));
    assert_eq!(jolpica::retry_wait(Some("600"), budget), None, "would overrun the cron run");
    assert_eq!(jolpica::retry_wait(Some("30"), Duration::from_secs(10)), None);
    assert!(jolpica::CRON_BUDGET < Duration::from_secs(15 * 60 / 2));
}

#[test]
fn half_points_are_not_truncated() {
    let mut ev = synced_db().1.new_races.remove(0);
    ev.results[0].points = Some(12.5);
    let msg = telegram::race_message(&ev, &Default::default());
    assert!(msg.contains("\\(12\\.5 pts\\)"), "{msg}");

    let (conn, _) = synced_db();
    conn.execute("UPDATE driver_standings SET points = 387.5 WHERE driver_id = 'antonelli'", [])
        .unwrap();
    let d = renderer().driver(&conn, "antonelli", None, now()).unwrap().unwrap();
    assert!(d.contains(">387,5<"), "web keeps the half point");
}

// ---- sprint points ------------------------------------------------------------

/// Round 22 made a sprint weekend: Russell 1st (8), Antonelli 2nd (7).
fn with_sprint_22() -> rusqlite::Connection {
    let (conn, _) = synced_db();
    conn.execute(
        "INSERT INTO sessions (session_key, meeting_key, session_name, session_type, date_start, date_end, fetched_at)
         VALUES (2026222, 202622, 'Sprint', 'Race', '2026-11-28T14:00:00+00:00', '2026-11-28T15:00:00+00:00', '2026-12-02 12:00:00')",
        [],
    )
    .unwrap();
    for (driver, pos, pts) in [("russell", 1, 8.0), ("antonelli", 2, 7.0)] {
        conn.execute(
            "INSERT INTO session_results (session_key, driver_id, constructor_id, position, points, fetched_at)
             VALUES (2026222, ?1, 'mercedes', ?2, ?3, '2026-12-02 12:00:00')",
            rusqlite::params![driver, pos, pts],
        )
        .unwrap();
    }
    conn
}

fn race_points(conn: &rusqlite::Connection, driver: &str) -> f64 {
    conn.query_row(
        "SELECT points FROM session_results WHERE session_key = 2026220 AND driver_id = ?",
        [driver],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn driver_table_counts_sprint_points() {
    let conn = with_sprint_22();
    let race = race_points(&conn, "antonelli");
    let rows = db::driver_season(&conn, "antonelli", 2026).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(db::float(&rows[0], "points"), Some(race + 7.0));
    assert_eq!(db::int(&rows[0], "sprint_pos"), Some(2));

    let d = renderer().driver(&conn, "antonelli", None, now()).unwrap().unwrap();
    assert!(d.contains("Šprint</th>"));
    let cell = format!(
        r#"<td class="num" title="pretek {} + šprint 7">{}</td>"#,
        race,
        race + 7.0
    );
    assert!(d.contains(&cell), "{cell}");
    assert!(d.contains("vrátane šprintu"));

    // A weekend with only the sprint run so far still shows its points.
    conn.execute("DELETE FROM session_results WHERE session_key = 2026220", []).unwrap();
    let rows = db::driver_season(&conn, "antonelli", 2026).unwrap();
    assert_eq!(db::float(&rows[0], "points"), Some(7.0));
}

#[test]
fn constructor_table_counts_sprint_points() {
    let conn = with_sprint_22();
    let race = race_points(&conn, "antonelli") + race_points(&conn, "russell");
    let c = renderer()
        .constructor(&conn, "mercedes", Some(2026), now())
        .unwrap()
        .unwrap();
    let cell = format!(
        r#"<td class="num" title="pretek {} + šprint 15">{}</td>"#,
        race,
        race + 15.0
    );
    assert!(c.contains(&cell), "{cell}");
    assert!(c.contains("Šprint: "));
}

#[test]
fn driver_without_sprint_has_no_sprint_column() {
    let (conn, _) = synced_db();
    let d = renderer().driver(&conn, "antonelli", None, now()).unwrap().unwrap();
    assert!(!d.contains("Šprint</th>"));
    assert!(!d.contains("vrátane šprintu"));
}

#[test]
fn backup_copies_the_db_and_keeps_the_newest() {
    let (conn, _) = synced_db();
    let dir = tmpdir("backup");
    fs::write(dir.join("unrelated.txt"), "x").unwrap();
    let day = |d: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
    for d in 1..=4 {
        db::backup(&conn, &dir, day(d), 2).unwrap();
    }
    // Same day again replaces that day's file.
    let p = db::backup(&conn, &dir, day(4), 2).unwrap();
    assert!(p.ends_with("f1-2026-12-04.sqlite"));
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["f1-2026-12-03.sqlite", "f1-2026-12-04.sqlite", "unrelated.txt"]);

    let count = |c: &rusqlite::Connection| -> i64 {
        c.query_row("SELECT COUNT(*) FROM session_results", [], |r| r.get(0))
            .unwrap()
    };
    let copy = rusqlite::Connection::open(&p).unwrap();
    assert!(count(&conn) > 0);
    assert_eq!(count(&copy), count(&conn));
    let _ = fs::remove_dir_all(&dir);
}
