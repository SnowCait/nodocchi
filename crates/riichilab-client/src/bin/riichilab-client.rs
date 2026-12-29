use std::num::NonZeroUsize;

use bot_core::NormalAgent;
use riichilab_client::validation_policy::AgentKind;
use riichilab_client::{
    CliArgs, ClientConfig, ClientError, ClientExitCondition, ClientSessionOutcome, ConnectionMode,
    USAGE, install_default_crypto_provider, logging, run_riichilab_client,
};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match CliArgs::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };

    install_default_crypto_provider();

    let logging = logging::init(args.log_dir.is_some());

    info!(
        version = %env!("CARGO_PKG_VERSION"),
        git_revision = %env!("GIT_REVISION"),
        "starting riichilab-client"
    );

    let config = ClientConfig::from_env_with_endpoint(args.mode.endpoint().to_string())?;
    let agent_kind = match args.agent {
        Some(kind) => kind,
        None => AgentKind::from_env()?,
    };
    info!(mode = %args.mode, agent_kind = %agent_kind, "selected mode and agent");
    if let (true, Some(directory)) = (args.capture, args.log_dir.as_deref()) {
        info!(log_dir = %directory.display(), "capturing the session to JSONL");
    }
    run_sessions(&args, config, agent_kind, logging).await?;
    Ok(())
}

async fn run_sessions(
    args: &CliArgs,
    config: ClientConfig,
    agent_kind: AgentKind,
    logging: logging::LoggingControl,
) -> Result<(), ClientError> {
    let policy = agent_kind.response_policy();
    let exit_condition = match args.mode {
        ConnectionMode::Validate => ClientExitCondition::ValidationResult,
        ConnectionMode::Ranked => ClientExitCondition::EndGame,
    };

    let total = args.repeat.map(NonZeroUsize::get).unwrap_or(1);
    for game in 1..=total {
        if args.repeat.is_some() {
            info!(game, total, "starting ranked game");
        }
        let mut fallback_agent = NormalAgent;
        let output = args.log_dir.as_ref().map(|directory| {
            riichilab_client::session::GameOutput::new(
                directory.clone(),
                args.capture,
                logging.clone(),
                agent_kind,
            )
        });
        let outcome = run_riichilab_client(
            config.clone(),
            &mut fallback_agent,
            policy,
            exit_condition,
            output,
        )
        .await?;
        if outcome == ClientSessionOutcome::Incomplete {
            if args.repeat.is_some() {
                return Err(ClientError::IncompleteRankedSessions {
                    completed: game - 1,
                    total,
                });
            }
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use riichilab_client::CaptureRecord;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SessionEnd {
        Complete,
        Close,
        Reset,
    }

    #[tokio::test]
    async fn run_sessions_respects_completion_and_keeps_outputs_separate() {
        use SessionEnd::*;

        let base = std::env::temp_dir().join(format!("riichilab-repeat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let logging = logging::init(true);

        for (name, mode, repeat, ends, expected_incomplete) in [
            ("default", "ranked", None, vec![Complete], None),
            ("default-closed", "ranked", None, vec![Close], None),
            ("validate-closed", "validate", None, vec![Close], None),
            ("single", "ranked", Some("1"), vec![Complete], None),
            (
                "single-closed",
                "ranked",
                Some("1"),
                vec![Close],
                Some((0, 1)),
            ),
            (
                "multiple",
                "ranked",
                Some("3"),
                vec![Complete, Complete, Complete],
                None,
            ),
            (
                "closed",
                "ranked",
                Some("3"),
                vec![Complete, Close],
                Some((1, 3)),
            ),
            ("reset", "ranked", Some("3"), vec![Complete, Reset], None),
        ] {
            let directory = base.join(name);
            let mut argv = vec![
                mode.to_string(),
                "--log-dir".to_string(),
                directory.to_str().unwrap().to_string(),
                "--capture".to_string(),
            ];
            if let Some(repeat) = repeat {
                argv.extend(["--repeat".to_string(), repeat.to_string()]);
            }
            let args = CliArgs::parse(argv).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = ClientConfig::from_parts(
                "test-token".into(),
                Some(format!("ws://{}", listener.local_addr().unwrap())),
            );
            let games = ends
                .iter()
                .enumerate()
                .map(|(index, &end)| (format!("3f2a9c1e-5b7d-4e8a-9c16-{:012}", index + 1), end))
                .collect::<Vec<_>>();
            let accepted = Arc::new(AtomicUsize::new(0));
            let server_games = games.clone();
            let server_accepted = accepted.clone();
            let server = tokio::spawn(async move {
                for (id, end) in server_games {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = accept_async(socket).await.unwrap();
                    server_accepted.fetch_add(1, Ordering::Relaxed);
                    socket
                        .send(Message::Text(
                            format!(r#"{{"type":"start_game","id":0,"game_uuid":"{id}"}}"#).into(),
                        ))
                        .await
                        .unwrap();
                    match end {
                        Complete => {
                            socket
                                .send(Message::Text(
                                    r#"{"type":"end_game","scores":[30000,25000,25000,20000]}"#
                                        .into(),
                                ))
                                .await
                                .unwrap();
                            assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
                        }
                        Close => socket.send(Message::Close(None)).await.unwrap(),
                        Reset => {}
                    }
                }
            });

            let result = run_sessions(&args, config, AgentKind::Normal, logging.clone()).await;
            if let Some((expected_completed, expected_total)) = expected_incomplete {
                match result {
                    Err(ClientError::IncompleteRankedSessions { completed, total }) => {
                        assert_eq!(
                            (completed, total),
                            (expected_completed, expected_total),
                            "{name}"
                        );
                    }
                    other => panic!("{name}: expected incomplete ranked sessions, got {other:?}"),
                }
            } else if ends.last() == Some(&Reset) {
                assert!(matches!(result, Err(ClientError::WebSocket(_))), "{name}");
            } else {
                assert!(result.is_ok(), "{name}: {result:?}");
            }
            assert_eq!(accepted.load(Ordering::Relaxed), games.len(), "{name}");
            server.await.unwrap();

            let paths: Vec<_> = std::fs::read_dir(&directory)
                .unwrap()
                .flat_map(|day| std::fs::read_dir(day.unwrap().path()).unwrap())
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(paths.len(), games.len() * 2, "{name}");
            for (id, end) in &games {
                let log = paths
                    .iter()
                    .find(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .ends_with(&format!("_{id}.log"))
                    })
                    .unwrap();
                let capture = log.with_file_name(format!(
                    "{}-capture.jsonl",
                    log.file_stem().unwrap().to_string_lossy()
                ));
                let entries = std::fs::read_to_string(capture).unwrap();
                let records = entries
                    .lines()
                    .map(|line| CaptureRecord::from_json_line(line).unwrap())
                    .collect::<Vec<_>>();
                assert!(entries.contains(id));
                assert_eq!(records.first().unwrap().event_type(), Some("start_game"));
                assert_eq!(records.len(), if *end == Complete { 2 } else { 1 });
                assert_eq!(
                    records.last().unwrap().event_type(),
                    Some(if *end == Complete {
                        "end_game"
                    } else {
                        "start_game"
                    })
                );
                let text = std::fs::read_to_string(log).unwrap();
                assert!(text.contains(id));
                assert_eq!(text.contains("replay_url="), *end == Complete, "{text}");
                for (other, _) in &games {
                    if other != id {
                        assert!(!text.contains(other));
                        assert!(!entries.contains(other));
                    }
                }
            }
        }

        std::fs::remove_dir_all(base).unwrap();
    }
}
