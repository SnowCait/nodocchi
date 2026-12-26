use riichilab_client::logging;

#[test]
fn init_writes_events_to_log_file_without_ansi() {
    let path =
        std::env::temp_dir().join(format!("riichilab-client-init-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let slow_path = logging::slow_log_path(&path);
    let _ = std::fs::remove_file(&slow_path);

    let control = logging::init(true);
    tracing::info!("before game");
    let guard = control.start(&path);
    tracing::info!(request_id = 7, "action sent");
    tracing::trace!(target: "bot_core::defense", "investigation detail");
    drop(guard);
    tracing::info!("after game");

    let contents = std::fs::read_to_string(&path).expect("log file should exist");
    assert!(
        !slow_path.exists(),
        "slow log file should not be created without slow requests"
    );
    let _ = std::fs::remove_file(&path);

    assert!(contents.contains("action sent"), "{contents}");
    assert!(!contents.contains("before game"), "{contents}");
    assert!(!contents.contains("after game"), "{contents}");
    assert!(contents.contains("request_id=7"), "{contents}");
    assert!(contents.contains("investigation detail"), "{contents}");
    assert!(!contents.contains('\u{1b}'), "{contents:?}");
}
