use std::path::PathBuf;

use tracing::info;
use tracing_appender::non_blocking::WorkerGuard;

use crate::capture::{self, SessionCapture};
use crate::logging::{LoggingControl, LoggingGuard};
use crate::validation_policy::AgentKind;

pub struct GameOutput {
    directory: PathBuf,
    capture_enabled: bool,
    logging: LoggingControl,
    agent: AgentKind,
    log_guard: Option<LoggingGuard>,
    capture: Option<(SessionCapture, WorkerGuard)>,
}

impl GameOutput {
    pub fn new(
        directory: PathBuf,
        capture_enabled: bool,
        logging: LoggingControl,
        agent: AgentKind,
    ) -> Self {
        Self {
            directory,
            capture_enabled,
            logging,
            agent,
            log_guard: None,
            capture: None,
        }
    }

    pub fn start(&mut self, game_uuid: Option<&str>) {
        let Some(game_uuid) = game_uuid.filter(|id| valid_game_uuid(id)) else {
            eprintln!("WARN game output disabled: start_game has no valid game_uuid");
            return;
        };
        let now = match time::OffsetDateTime::now_local() {
            Ok(now) => now,
            Err(error) => {
                eprintln!("WARN game output disabled: cannot determine local date: {error}");
                return;
            }
        };
        self.start_on_date(game_uuid, now.date());
    }

    fn start_on_date(&mut self, game_uuid: &str, date: time::Date) {
        let directory = self.directory.join(format!(
            "{:04}{:02}{:02}",
            date.year(),
            u8::from(date.month()),
            date.day()
        ));
        if let Err(error) = std::fs::create_dir_all(&directory) {
            eprintln!(
                "WARN game output disabled: cannot create {}: {error}",
                directory.display()
            );
            return;
        }
        let log_path = directory.join(format!("{game_uuid}.log"));
        self.log_guard = Some(self.logging.start(&log_path));
        if self.capture_enabled {
            let path = directory.join(format!("{game_uuid}-capture.jsonl"));
            match capture::init(&path) {
                Ok(capture) => {
                    self.capture = Some(capture);
                    info!(capture_file = %path.display(), "capturing the session to JSONL");
                }
                Err(error) => eprintln!("WARN capture output disabled: {error}"),
            }
        }
        info!(version = %env!("CARGO_PKG_VERSION"), git_revision = %env!("GIT_REVISION"), agent_kind = %self.agent, game_uuid, "game logging started");
    }

    pub fn capture(&mut self) -> Option<&mut SessionCapture> {
        self.capture.as_mut().map(|(capture, _)| capture)
    }

    pub fn finish(&self) {
        if let Some(guard) = &self.log_guard {
            guard.warn_if_slow_requests_detected();
        }
    }
}

fn valid_game_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, byte)| {
            if [8, 13, 18, 23].contains(&i) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CaptureRecord;
    use time::{Date, Month};

    const GAME: &str = "3f2a9c1e-5b7d-4e8a-9c16-0d2f4a6b8c1e";
    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("riichilab-session-{}-{name}", std::process::id()))
    }
    fn date() -> Date {
        Date::from_calendar_date(2026, Month::December, 31).unwrap()
    }

    #[test]
    fn game_outputs_keep_start_date_and_capture_order() {
        let base = temp_dir("capture");
        let _ = std::fs::remove_dir_all(&base);
        let mut output = GameOutput::new(
            base.clone(),
            true,
            LoggingControl::default(),
            AgentKind::Normal,
        );
        output.start_on_date(GAME, date());
        let folder = base.join("20261231");
        assert!(folder.join(format!("{GAME}.log")).exists());
        assert!(!folder.join(format!("{GAME}-slow.log")).exists());
        let capture = output.capture().unwrap();
        capture.write_server_event(&format!(
            r#"{{"type":"start_game","id":0,"game_uuid":"{GAME}"}}"#
        ));
        capture.write_client_action(r#"{"type":"none","request_id":1}"#);
        capture.write_server_event(r#"{"type":"end_game","scores":[25000,25000,25000,25000]}"#);
        drop(output);
        let text = std::fs::read_to_string(folder.join(format!("{GAME}-capture.jsonl"))).unwrap();
        let records: Vec<_> = text
            .lines()
            .map(|line| CaptureRecord::from_json_line(line).unwrap())
            .collect();
        assert_eq!(
            records
                .iter()
                .map(|record| record.event_type().unwrap())
                .collect::<Vec<_>>(),
            ["start_game", "none", "end_game"]
        );
        assert_eq!(records[0].event()["game_uuid"], GAME);
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_normal_log_does_not_prevent_capture_and_capture_is_optional() {
        let base = temp_dir("log-failure");
        let _ = std::fs::remove_dir_all(&base);
        let folder = base.join("20261231");
        std::fs::create_dir_all(folder.join(format!("{GAME}.log"))).unwrap();
        let mut output = GameOutput::new(
            base.clone(),
            true,
            LoggingControl::default(),
            AgentKind::Normal,
        );
        output.start_on_date(GAME, date());
        output
            .capture()
            .unwrap()
            .write_server_event(r#"{"type":"validation_result","passed":true}"#);
        drop(output);
        let contents =
            std::fs::read_to_string(folder.join(format!("{GAME}-capture.jsonl"))).unwrap();
        assert_eq!(
            CaptureRecord::from_json_line(contents.trim())
                .unwrap()
                .event_type(),
            Some("validation_result")
        );
        std::fs::remove_dir_all(&base).unwrap();

        let mut output = GameOutput::new(
            base.clone(),
            false,
            LoggingControl::default(),
            AgentKind::Normal,
        );
        output.start_on_date(GAME, date());
        assert!(output.capture().is_none());
        drop(output);
        assert!(!folder.join(format!("{GAME}-capture.jsonl")).exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_capture_does_not_prevent_log_and_invalid_paths_are_rejected() {
        let base = temp_dir("capture-failure");
        let _ = std::fs::remove_dir_all(&base);
        let folder = base.join("20261231");
        std::fs::create_dir_all(folder.join(format!("{GAME}-capture.jsonl"))).unwrap();
        let mut output = GameOutput::new(
            base.clone(),
            true,
            LoggingControl::default(),
            AgentKind::Normal,
        );
        output.start_on_date(GAME, date());
        assert!(output.capture().is_none());
        drop(output);
        assert!(folder.join(format!("{GAME}.log")).is_file());
        assert!(!valid_game_uuid("../../path"));
        assert!(valid_game_uuid(GAME));
        std::fs::remove_dir_all(base).unwrap();
    }
}
