//! Telegram notifications for freshly imported race classifications.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;

use crate::sync::NewRaceResult;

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
                .map(|p| format!(" \\({} pts\\)", p as i64))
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

/// Send one message per newly imported race. Returns the number of messages sent.
pub fn notify_new_races(
    conn: &Connection,
    events: &[NewRaceResult],
    notifier: Option<&mut dyn Notifier>,
    enabled: bool,
) -> Result<usize> {
    if events.is_empty() {
        return Ok(0);
    }
    if !enabled {
        println!("[sync] telegram: skipped (--no-notify)");
        return Ok(0);
    }
    let Some(notifier) = notifier else {
        println!("[sync] telegram: skipped (not configured)");
        return Ok(0);
    };
    let mut sent = 0;
    for ev in events {
        let text = race_message(ev, &driver_names(conn, ev.year)?);
        let ok = notifier.send(&text);
        println!(
            "[sync] telegram: {} — {}",
            ev.meeting_name,
            if ok { "sent" } else { "FAILED" }
        );
        sent += ok as usize;
    }
    Ok(sent)
}
