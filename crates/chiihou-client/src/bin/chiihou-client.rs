use bot_core::{MenzenAgent, NodocchiAgent, NormalAgent, TsumogiriAgent};
use chiihou_client::{
    ChiihouAgentKind, ChiihouCliArgs, ChiihouRuntimeOptions, GameOutput, USAGE,
    build_cli_nostr_config, load_chiihou_nsec, run_chiihou_client_with_options_and_logging,
};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match ChiihouCliArgs::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };

    let logging = client_logging::init(args.log_dir.is_some());
    let output = args
        .log_dir
        .clone()
        .map(|dir| GameOutput::new(dir, logging, args.agent));

    let nsec = load_chiihou_nsec()?;
    let config = build_cli_nostr_config(&nsec, &args)?;
    let options = ChiihouRuntimeOptions {
        auto_join: args.auto_join,
        auto_next: args.auto_next,
        response_delay: args.response_delay(),
    };

    let server_source = if args.server_npub.is_some() {
        "cli"
    } else {
        "default"
    };

    info!(
        channel = %args.channel,
        agent = %args.agent,
        auto_join = args.auto_join,
        auto_next = args.auto_next,
        response_delay_ms = args.response_delay_ms,
        relay_count = config.relay_urls().len(),
        server_source,
        "starting chiihou client"
    );

    match args.agent {
        ChiihouAgentKind::Normal => {
            let mut agent = NormalAgent;
            run_chiihou_client_with_options_and_logging(&config, options, &mut agent, output)
                .await?;
        }
        ChiihouAgentKind::Tsumogiri => {
            let mut agent = TsumogiriAgent;
            run_chiihou_client_with_options_and_logging(&config, options, &mut agent, output)
                .await?;
        }
        ChiihouAgentKind::Nodocchi => {
            let mut agent = NodocchiAgent;
            run_chiihou_client_with_options_and_logging(&config, options, &mut agent, output)
                .await?;
        }
        ChiihouAgentKind::Menzen => {
            let mut agent = MenzenAgent::default();
            run_chiihou_client_with_options_and_logging(&config, options, &mut agent, output)
                .await?;
        }
    }

    Ok(())
}
