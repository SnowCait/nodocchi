use std::path::{Path, PathBuf};

use client_logging::{FileControl, FileGuard, local_game_path};
use nostr_sdk::prelude::{EventId, ToBech32, nip19::Nip19Event};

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
        let nevent = match Nip19Event::new(event_id).to_bech32() {
            Ok(nevent) => nevent,
            Err(error) => {
                eprintln!("WARN game output disabled: cannot encode event ID as nevent: {error}");
                return;
            }
        };
        let Some(path) = local_game_path(&self.directory, &nevent) else {
            return;
        };
        self.start_at_path(event_id, &path);
    }

    fn start_at_path(&mut self, event_id: EventId, path: &Path) {
        self.guard = self.logging.start(&path.with_extension("log"));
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
        std::fs::create_dir_all(&base).unwrap();
        let ids = [1, 2, 3].map(|n| EventId::from_hex(&format!("{n:064x}")).unwrap());
        let paths = ids.map(|id| {
            base.join(format!(
                "030405_{}",
                Nip19Event::new(id).to_bech32().unwrap()
            ))
        });
        std::fs::create_dir(paths[1].with_extension("log")).unwrap();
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
            output.start_at_path(ids[0], &paths[0]);
            tracing::info!("first game");
            output.finish();
            tracing::info!("outside between");
            output.start_at_path(ids[1], &paths[1]);
            tracing::info!("failed game continues");
            output.finish();
            output.start_at_path(ids[2], &paths[2]);
            tracing::info!("third game");
            output.finish();
            tracing::info!("outside after");
        });
        let first = std::fs::read_to_string(paths[0].with_extension("log")).unwrap();
        let third = std::fs::read_to_string(paths[2].with_extension("log")).unwrap();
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
