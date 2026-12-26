use bot_core::NormalAgent;
use riichilab_client::validation_policy::AgentKind;
use riichilab_client::{
    CliArgs, ClientConfig, ClientExitCondition, ConnectionMode, USAGE,
    install_default_crypto_provider, logging, run_riichilab_client,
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
    let policy = agent_kind.response_policy();
    let mut fallback_agent = NormalAgent;

    let exit_condition = match args.mode {
        ConnectionMode::Validate => ClientExitCondition::ValidationResult,
        ConnectionMode::Ranked => ClientExitCondition::EndGame,
    };

    info!(mode = %args.mode, agent_kind = %agent_kind, "selected mode and agent");
    if let (true, Some(directory)) = (args.capture, args.log_dir.as_deref()) {
        info!(log_dir = %directory.display(), "capturing the session to JSONL");
    }
    let output = args.log_dir.map(|directory| {
        riichilab_client::session::GameOutput::new(directory, args.capture, logging, agent_kind)
    });
    run_riichilab_client(config, &mut fallback_agent, policy, exit_condition, output).await?;
    Ok(())
}
