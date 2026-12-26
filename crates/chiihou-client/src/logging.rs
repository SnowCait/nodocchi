use std::path::PathBuf;

use client_logging::{FileControl, FileGuard, date_directory};
use nostr_sdk::prelude::EventId;

use crate::cli::ChiihouAgentKind;

pub struct GameOutput {
    directory: PathBuf,
    logging: FileControl,
    agent: ChiihouAgentKind,
    guard: Option<FileGuard>,
}

impl GameOutput {
    pub fn new(directory: PathBuf, logging: FileControl, agent: ChiihouAgentKind) -> Self {
        Self {
            directory,
            logging,
            agent,
            guard: None,
        }
    }

    pub(crate) fn start(&mut self, event_id: EventId) {
        self.guard = None;
        let date = match time::OffsetDateTime::now_local() {
            Ok(now) => now.date(),
            Err(error) => {
                eprintln!("WARN game output disabled: cannot determine local date: {error}");
                return;
            }
        };
        self.start_on_date(event_id, date);
    }

    fn start_on_date(&mut self, event_id: EventId, date: time::Date) {
        let directory = match date_directory(&self.directory, date) {
            Ok(directory) => directory,
            Err(error) => {
                eprintln!("WARN game output disabled: cannot create {error}");
                return;
            }
        };
        self.guard = self
            .logging
            .start(&directory.join(format!("{event_id}.log")));
        tracing::info!(version = %env!("CARGO_PKG_VERSION"), git_revision = %env!("GIT_REVISION"), agent_kind = %self.agent, %event_id, "game logging started");
    }

    pub(crate) fn finish(&mut self) {
        self.guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn logs_are_separated_by_match_and_recover_after_open_failure() {
        let base = std::env::temp_dir().join(format!("chiihou-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let date = time::Date::from_calendar_date(2026, time::Month::December, 31).unwrap();
        let day = base.join("20261231");
        std::fs::create_dir_all(&day).unwrap();
        let ids = [1, 2, 3].map(|n| EventId::from_hex(&format!("{n:064x}")).unwrap());
        std::fs::create_dir(day.join(format!("{}.log", ids[1]))).unwrap();
        let control = FileControl::default();
        let writer = control.clone();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.writer()),
        );
        tracing::subscriber::with_default(subscriber, || {
            let mut output = GameOutput::new(base.clone(), control, ChiihouAgentKind::Normal);
            tracing::info!("outside before");
            output.start_on_date(ids[0], date);
            tracing::info!("first game");
            output.finish();
            tracing::info!("outside between");
            output.start_on_date(ids[1], date);
            tracing::info!("failed game continues");
            output.finish();
            output.start_on_date(ids[2], date);
            tracing::info!("third game");
            output.finish();
            tracing::info!("outside after");
        });
        let first = std::fs::read_to_string(day.join(format!("{}.log", ids[0]))).unwrap();
        let third = std::fs::read_to_string(day.join(format!("{}.log", ids[2]))).unwrap();
        assert!(first.contains("first game") && !first.contains("third game"));
        assert!(third.contains("third game") && !third.contains("first game"));
        for log in [&first, &third] {
            assert!(
                log.contains("version=")
                    && log.contains("git_revision=")
                    && log.contains("agent_kind=normal")
            );
            assert!(!log.contains("outside") && !log.contains("failed game continues"));
        }
        std::fs::remove_dir_all(base).unwrap();
    }
}
