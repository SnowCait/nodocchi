use bot_core::NormalAgent;
use futures_util::{SinkExt, StreamExt};
use riichilab_client::capture::CaptureRecord;
use riichilab_client::logging;
use riichilab_client::session::GameOutput;
use riichilab_client::validation_policy::AgentKind;
use riichilab_client::{ClientConfig, ClientExitCondition, run_riichilab_client};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

const GAME: &str = "3f2a9c1e-5b7d-4e8a-9c16-0d2f4a6b8c1e";

#[tokio::test]
async fn captures_each_game_through_its_exit_event_and_continues_on_save_failure() {
    let base = std::env::temp_dir().join(format!("riichilab-game-output-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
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
    ] {
        let dir = base.join(mode);
        if blocked {
            std::fs::create_dir_all(&base).unwrap();
            std::fs::write(&dir, b"not a directory").unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(socket).await.unwrap();
            for text in [
                r#"{"type":"start_kyoku"}"#.to_string(),
                if mode == "missing-uuid" {
                    r#"{"type":"start_game","id":0}"#.to_string()
                } else {
                    format!(r#"{{"type":"start_game","id":0,"game_uuid":"{GAME}"}}"#)
                },
            ] {
                socket.send(Message::Text(text.into())).await.unwrap();
            }
            if disconnect {
                return;
            }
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
        let output = GameOutput::new(dir.clone(), true, logging.clone(), AgentKind::Normal);
        let config = ClientConfig::from_parts("test-token".into(), Some(endpoint));
        let before = time::OffsetDateTime::now_local().unwrap().date();
        let result = run_riichilab_client(
            config,
            &mut agent,
            AgentKind::Normal.response_policy(),
            exit,
            Some(output),
        )
        .await;
        if disconnect {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
        server.await.unwrap();
        tracing::info!("outside game after");
        if mode == "missing-uuid" {
            assert!(!dir.exists());
        } else if !blocked {
            let days: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(days.len(), 1);
            let after = time::OffsetDateTime::now_local().unwrap().date();
            let dates = [before, after].map(|date| {
                format!(
                    "{:04}{:02}{:02}",
                    date.year(),
                    u8::from(date.month()),
                    date.day()
                )
            });
            assert!(
                dates
                    .iter()
                    .any(|date| days[0].file_name().unwrap() == date.as_str())
            );
            let log = std::fs::read_to_string(days[0].join(format!("{GAME}.log"))).unwrap();
            assert!(log.contains("game logging started"), "{log}");
            assert!(
                log.contains("git_revision=")
                    && log.contains("version=")
                    && log.contains("agent_kind=normal"),
                "{log}"
            );
            assert!(log.contains("start_game"), "{log}");
            assert!(!log.contains("start_kyoku"), "{log}");
            if !disconnect {
                assert!(log.contains("end_game"), "{log}");
            }
            if matches!(exit, ClientExitCondition::ValidationResult) {
                assert!(log.contains("validation_result: passed"), "{log}");
            }
            assert!(
                !log.contains("outside game before") && !log.contains("outside game after"),
                "{log}"
            );
            let text =
                std::fs::read_to_string(days[0].join(format!("{GAME}-capture.jsonl"))).unwrap();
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
