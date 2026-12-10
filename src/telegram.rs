//! Telegram notifications for freshly imported race classifications.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;

use crate::sync::NewRaceResult;
use crate::util::points;

pub trait Notifier {
    fn send(&mut self, text: &str) -> bool;
}

pub struct Telegram {
    token: String,
    chat_id: String,
    http: reqwest::blocking::Client,
}

impl Telegram {
    /// `None` unless both token and chat id are configured.
    pub fn from_config(token: Option<String>, chat_id: Option<String>) -> Result<Option<Self>> {
        match (
            token.filter(|t| !t.is_empty()),
            chat_id.filter(|c| !c.is_empty()),
        ) {
            (Some(token), Some(chat_id)) => Ok(Some(Self {
                token,
                chat_id,
                http: reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(8))
                    .build()?,
            })),
            _ => Ok(None),
        }
    }
}

impl Notifier for Telegram {
    fn send(&mut self, text: &str) -> bool {
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.token);
        let form = [
            ("chat_id", self.chat_id.as_str()),
            ("text", text),
            ("parse_mode", "MarkdownV2"),
            ("disable_web_page_preview", "true"),
        ];
        match self.http.post(url).form(&form).send() {
            Ok(r) => r
                .text()
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .map(|v| v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false))
                .unwrap_or(false),
            Err(_) => false,
        }
    }
}

/// Escape MarkdownV2 special chars.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if "_*[]()~`>#+=|{}.!\\-".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// driver_id → (full_name, team_name)
pub type DriverNames = HashMap<String, (Option<String>, Option<String>)>;

pub fn driver_names(conn: &Connection, year: i32) -> Result<DriverNames> {
    let mut stmt =
        conn.prepare("SELECT driver_id, full_name, team_name FROM drivers WHERE year = ?")?;
    let map = stmt
        .query_map([year], |r| {
            Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?)))
        })?
        .collect::<rusqlite::Result<DriverNames>>()?;
    Ok(map)
}

pub fn race_message(event: &NewRaceResult, drivers: &DriverNames) -> String {
    let mut rows: Vec<_> = event
        .results
        .iter()
        .filter(|r| r.position.is_some())
        .collect();
    rows.sort_by_key(|r| r.position);
    let medals = ["🥇", "🥈", "🥉"];
    let podium: Vec<String> = rows
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, r)| {
            let (name, team) = drivers.get(&r.driver_id).cloned().unwrap_or((None, None));
            let name = name.unwrap_or_else(|| r.driver_id.clone());
            let team = team.unwrap_or_default();
            let pts = r
                .points
                .map(|p| format!(" \\({} pts\\)", escape(&points(p, '.'))))
                .unwrap_or_default();
            let team_part = if team.is_empty() {
                String::new()
            } else {
                format!(" — {}", escape(&team))
            };
            format!("{} {}{}{}", medals[i], escape(&name), team_part, pts)
        })
        .collect();
    format!(
        "🏁 *{}*\n\n{}\n\n[Full results](https://f1\\.markuska\\.cz/race/{})",
        escape(&event.meeting_name),
        podium.join("\n"),
        event.meeting_key
    )
}

/// A message that keeps failing is dropped after this many runs.
const MAX_ATTEMPTS: i64 = 3;

/// Races queued by the sync whose message is not sent yet, with their stored results.
pub fn pending_races(conn: &Connection) -> Result<Vec<NewRaceResult>> {
    conn.execute(
        "DELETE FROM pending_notifications WHERE meeting_key NOT IN (SELECT meeting_key FROM meetings)",
        [],
    )?;
    let mut stmt = conn.prepare(
        "SELECT p.meeting_key, m.year, m.meeting_name FROM pending_notifications p
         JOIN meetings m ON m.meeting_key = p.meeting_key ORDER BY p.meeting_key",
    )?;
    let queued = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i32>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    queued
        .into_iter()
        .map(|(meeting_key, year, name)| {
            Ok(NewRaceResult {
                meeting_key,
                year,
                meeting_name: name.unwrap_or_else(|| "Race".into()),
                // The main Race session is offset 0 (see sync::SESSION_SPECS).
                results: crate::sync::stored_results(conn, meeting_key * 10)?,
            })
        })
        .collect()
}

/// Send one message per queued race; call only after the site was generated, so a message
/// never links to a page that is not there yet. A sent message leaves the queue; a failed
/// one stays for the next run (up to [`MAX_ATTEMPTS`]). With notifications disabled or not
/// configured the queue is dropped. Returns the number of messages sent.
pub fn notify_pending(
    conn: &Connection,
    notifier: Option<&mut dyn Notifier>,
    enabled: bool,
) -> Result<usize> {
    let events = pending_races(conn)?;
    if events.is_empty() {
        return Ok(0);
    }
    let notifier = match (enabled, notifier) {
        (true, Some(n)) => n,
        (enabled, _) => {
            let why = if enabled { "not configured" } else { "--no-notify" };
            println!("[notify] telegram: skipped ({why})");
            conn.execute("DELETE FROM pending_notifications", [])?;
            return Ok(0);
        }
    };
    let mut sent = 0;
    for ev in events {
        let text = race_message(&ev, &driver_names(conn, ev.year)?);
        let ok = notifier.send(&text);
        if ok {
            conn.execute(
                "DELETE FROM pending_notifications WHERE meeting_key = ?",
                [ev.meeting_key],
            )?;
            sent += 1;
            println!("[notify] telegram: {} — sent", ev.meeting_name);
            continue;
        }
        let attempts: i64 = conn.query_row(
            "UPDATE pending_notifications SET attempts = attempts + 1 WHERE meeting_key = ?
             RETURNING attempts",
            [ev.meeting_key],
            |r| r.get(0),
        )?;
        if attempts >= MAX_ATTEMPTS {
            conn.execute(
                "DELETE FROM pending_notifications WHERE meeting_key = ?",
                [ev.meeting_key],
            )?;
            println!("[notify] telegram: {} — FAILED, giving up", ev.meeting_name);
        } else {
            println!("[notify] telegram: {} — FAILED, retry next run", ev.meeting_name);
        }
    }
    Ok(sent)
}
