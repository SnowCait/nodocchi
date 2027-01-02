use bot_core::NormalAgent;
use futures_util::{SinkExt, StreamExt};
use riichilab_client::capture::CaptureRecord;
use riichilab_client::logging;
use riichilab_client::session::GameOutput;
use riichilab_client::validation_policy::AgentKind;
use riichilab_client::{
    ClientConfig, ClientExitCondition, ClientSessionOutcome, run_riichilab_client,
};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};
use tracing::instrument::WithSubscriber;

const GAME: &str = "3f2a9c1e-5b7d-4e8a-9c16-0d2f4a6b8c1e";

fn assert_replay_url(log: &str, expected: bool) {
    let replay_lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("replay_url="))
        .collect();
    if expected {
        assert_eq!(replay_lines.len(), 1, "{log}");
        assert!(
            replay_lines[0].contains("end_game")
                && replay_lines[0].contains(&format!("replay_url=https://riichi.dev/games/{GAME}")),
            "{log}"
        );
    } else {
        assert!(replay_lines.is_empty(), "{log}");
    }
}

#[tokio::test]
async fn captures_each_game_through_its_exit_event_and_continues_on_save_failure() {
    let base = std::env::temp_dir().join(format!("riichilab-game-output-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let logging = logging::init(true);
    tracing::info!("outside game before");
    for (mode, exit, blocked, disconnect) in [
        ("ranked", ClientExitCondition::EndGame, false, false),
        (
            "validation",
            ClientExitCondition::ValidationResult,
            false,
            false,
        ),
        ("failed-save", ClientExitCondition::EndGame, true, false),
        ("disconnect", ClientExitCondition::EndGame, false, true),
        ("missing-uuid", ClientExitCondition::EndGame, false, false),
        ("invalid-uuid", ClientExitCondition::EndGame, false, false),
        ("no-log-dir", ClientExitCondition::EndGame, false, false),
    ] {
        let dir = base.join(mode);
        if blocked {
            std::fs::write(&dir, b"not a directory").unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(socket).await.unwrap();
            for text in [
                r#"{"type":"start_kyoku"}"#.to_string(),
                match mode {
                    "missing-uuid" => r#"{"type":"start_game","id":0}"#.to_string(),
                    "invalid-uuid" => {
                        r#"{"type":"start_game","id":0,"game_uuid":"invalid"}"#.to_string()
                    }
                    _ => format!(r#"{{"type":"start_game","id":0,"game_uuid":"{GAME}"}}"#),
                },
            ] {
                socket.send(Message::Text(text.into())).await.unwrap();
            }
            if disconnect {
                return;
            }
            socket
                .send(Message::Text(
                    r#"{"type":"start_kyoku","scores":[30800,19200,25000,25000]}"#.into(),
                ))
                .await
                .unwrap();
            if mode == "ranked" {
                socket
                    .send(Message::Text(
                        r#"{"type":"request_action","request_id":7,"time":{"grace_ms":60000,"bank_ms":15000,"deadline_ms":75000},"possible_actions":[{"type":"none"}],"observation":""}"#.into(),
                    ))
                    .await
                    .unwrap();
                let response = socket.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&response).unwrap(),
                    serde_json::json!({"type": "none", "request_id": 7})
                );
            }
            socket
                .send(Message::Text(r#"{"type":"end_kyoku"}"#.into()))
                .await
                .unwrap();
            socket
                .send(Message::Text(
                    r#"{"type":"end_game","scores":[25000,25000,25000,25000]}"#.into(),
                ))
                .await
                .unwrap();
            if matches!(exit, ClientExitCondition::ValidationResult) {
                socket
                    .send(Message::Text(
                        r#"{"type":"validation_result","passed":true}"#.into(),
                    ))
                    .await
                    .unwrap();
            }
            let _ = socket.next().await;
        });
        let mut agent = NormalAgent;
        let output = (mode != "no-log-dir")
            .then(|| GameOutput::new(dir.clone(), true, logging.clone(), AgentKind::Normal));
        let config = ClientConfig::from_parts("test-token".into(), Some(endpoint));
        let run = run_riichilab_client(
            config,
            &mut agent,
            AgentKind::Normal.response_policy(),
            exit,
            output,
        );
        let result = if matches!(mode, "missing-uuid" | "invalid-uuid" | "no-log-dir") {
            let console_path = base.join(format!("{mode}-console.log"));
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(std::fs::File::create(&console_path).unwrap())
                .finish();
            let result = run.with_subscriber(subscriber).await;
            let console = std::fs::read_to_string(console_path).unwrap();
            let starts: Vec<_> = console
                .lines()
                .filter(|line| line.contains("start_kyoku"))
                .collect();
            assert_eq!(starts.len(), 2, "{console}");
            assert!(!starts[0].contains("scores="), "{console}");
            assert!(
                starts[1].contains("scores=[30800, 19200, 25000, 25000]"),
                "{console}"
            );
            assert!(console.contains("start_game"), "{console}");
            assert!(console.contains("end_game"), "{console}");
            assert_replay_url(&console, mode == "no-log-dir");
            result
        } else {
            run.await
        };
        if disconnect {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), ClientSessionOutcome::Completed);
        }
        server.await.unwrap();
        tracing::info!("outside game after");
        if matches!(mode, "missing-uuid" | "invalid-uuid" | "no-log-dir") {
            assert!(!dir.exists());
        } else if !blocked {
            let days: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(days.len(), 1);
            let paths: Vec<_> = std::fs::read_dir(&days[0])
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            let log_path = paths
                .iter()
                .find(|path| path.extension().is_some_and(|ext| ext == "log"))
                .unwrap();
            let prefix = log_path.file_stem().unwrap().to_str().unwrap();
            let (time, id) = prefix.split_once('_').unwrap();
            assert_eq!(time.len(), 6);
            assert!(time.bytes().all(|b| b.is_ascii_digit()));
            assert_eq!(id, GAME);
            let log = std::fs::read_to_string(log_path).unwrap();
            assert!(log.contains("game logging started"), "{log}");
            assert!(
                log.contains("git_revision=")
                    && log.contains("version=")
                    && log.contains("agent_kind=normal"),
                "{log}"
            );
            assert!(log.contains("start_game"), "{log}");
            let starts: Vec<_> = log
                .lines()
                .filter(|line| line.contains("start_kyoku"))
                .collect();
            if disconnect {
                assert!(starts.is_empty(), "{log}");
            } else {
                assert_eq!(starts.len(), 1, "{log}");
                assert!(
                    starts[0].contains("scores=[30800, 19200, 25000, 25000]"),
                    "{log}"
                );
                assert!(log.contains("end_kyoku"), "{log}");
                assert!(log.contains("end_game"), "{log}");
            }
            assert_replay_url(&log, mode == "ranked");
            if mode == "ranked" {
                let received = log
                    .lines()
                    .find(|line| line.contains("request_action received"))
                    .unwrap();
                let timing = log
                    .lines()
                    .find(|line| line.contains("request_action response timing"))
                    .unwrap();
                for field in [
                    "request_id=7",
                    "possible_actions=1",
                    "grace_ms=Some(60000)",
                    "bank_ms=Some(15000)",
                    "deadline_ms=Some(75000)",
                ] {
                    assert!(received.contains(field), "{received}");
                }
                for field in [
                    "request_id=7",
                    r#"response_type="none""#,
                    "context_ms=",
                    "policy_ms=",
                    "serialize_ms=",
                    "send_ms=",
                    "total_ms=",
                ] {
                    assert!(timing.contains(field), "{timing}");
                }
            }
            if matches!(exit, ClientExitCondition::ValidationResult) {
                assert!(log.contains("validation_result: passed"), "{log}");
            }
            assert!(
                !log.contains("outside game before") && !log.contains("outside game after"),
                "{log}"
            );
            let text =
                std::fs::read_to_string(days[0].join(format!("{prefix}-capture.jsonl"))).unwrap();
            let records: Vec<_> = text
                .lines()
                .map(|line| CaptureRecord::from_json_line(line).unwrap())
                .collect();
            assert_eq!(records.first().unwrap().event_type(), Some("start_game"));
            assert_eq!(
                records.last().unwrap().event_type(),
                Some(if disconnect {
                    "start_game"
                } else if matches!(exit, ClientExitCondition::EndGame) {
                    "end_game"
                } else {
                    "validation_result"
                })
            );
        }
    }
    std::fs::remove_dir_all(base).unwrap();
}
