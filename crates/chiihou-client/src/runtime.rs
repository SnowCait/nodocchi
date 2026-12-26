use std::collections::HashMap;
use std::time::Duration;

use bot_core::Agent;
use nostr_sdk::prelude::{
    Client, ClientNotification, Event, EventId, Filter, Kind, RelayUrl, StreamExt, SubscriptionId,
    Timestamp,
};

use crate::command::{
    ChiihouCommandError, sign_chiihou_next_command, sign_chiihou_startup_command,
};
use crate::config::ChiihouNostrConfig;
use crate::controller::{ChiihouLifecycleController, ChiihouLifecycleEffect};
use crate::event::{
    CHIIHOU_BITCHAT_MESSAGE_KIND, CHIIHOU_CHANNEL_MESSAGE_KIND, ChiihouEventError,
    ChiihouIncomingAction, SeenEventIds, classify_incoming_event_with_state,
    process_incoming_event,
};
use crate::lifecycle::ChiihouLifecycleNotification;
use crate::logging::GameOutput;
use crate::nostr_adapter::{
    ChiihouNostrAdapterError, incoming_event_from_nostr, sign_outgoing_reply,
};
use crate::status::{
    CHIIHOU_STATUS_FETCH_TIMEOUT, ChiihouStatusError, ChiihouTableStatus,
    fetch_chiihou_table_status, startup_command_for_status,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChiihouRuntimeOptions {
    pub auto_join: bool,
    pub auto_next: bool,
    pub response_delay: Duration,
}

impl Default for ChiihouRuntimeOptions {
    fn default() -> Self {
        Self {
            auto_join: false,
            auto_next: false,
            response_delay: Duration::ZERO,
        }
    }
}

fn response_delay_deadline(
    now: tokio::time::Instant,
    delay: Duration,
) -> Result<tokio::time::Instant, ChiihouRuntimeError> {
    now.checked_add(delay)
        .ok_or(ChiihouRuntimeError::ResponseDelayTooLarge(delay))
}

async fn sleep_response_delay(delay: Duration) -> Result<(), ChiihouRuntimeError> {
    if delay.is_zero() {
        return Ok(());
    }

    let deadline = response_delay_deadline(tokio::time::Instant::now(), delay)?;
    tokio::time::sleep_until(deadline).await;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ChiihouRuntimeError {
    #[error("invalid chiihou channel ID: {0}")]
    InvalidChannelId(String),

    #[error("failed to add relay {relay_url}: {message}")]
    AddRelay { relay_url: String, message: String },

    #[error("failed to subscribe to chiihou requests: {0}")]
    Subscribe(String),

    #[error("failed to process chiihou event: {0}")]
    Event(#[from] ChiihouEventError),

    #[error("failed to convert or sign chiihou reply: {0}")]
    Adapter(#[from] ChiihouNostrAdapterError),

    #[error("failed to publish chiihou reply: {0}")]
    Publish(String),

    #[error("chiihou response delay is too large: {0:?}")]
    ResponseDelayTooLarge(Duration),

    #[error(transparent)]
    Status(#[from] ChiihouStatusError),

    #[error(transparent)]
    Command(#[from] ChiihouCommandError),
}

pub fn build_chiihou_request_filter(
    config: &ChiihouNostrConfig,
    since: Timestamp,
) -> Result<Filter, ChiihouRuntimeError> {
    let channel_ids = config
        .event_config()
        .channel_ids
        .iter()
        .map(|channel_id| {
            EventId::from_hex(channel_id)
                .map_err(|_| ChiihouRuntimeError::InvalidChannelId(channel_id.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Filter::new()
        .kinds([
            Kind::from_u16(CHIIHOU_CHANNEL_MESSAGE_KIND),
            Kind::from_u16(CHIIHOU_BITCHAT_MESSAGE_KIND),
        ])
        .pubkey(config.keys().public_key())
        .events(channel_ids)
        .since(since))
}

pub fn process_and_sign_nostr_event<A: Agent>(
    event: &Event,
    config: &ChiihouNostrConfig,
    seen: &mut SeenEventIds,
    agent: &mut A,
) -> Result<Option<Event>, ChiihouRuntimeError> {
    let incoming = incoming_event_from_nostr(event);
    let Some(reply) = process_incoming_event(&incoming, config.event_config(), seen, agent)? else {
        return Ok(None);
    };
    let signed = sign_outgoing_reply(&reply, config.keys())?;
    Ok(Some(signed))
}

pub async fn connect_chiihou_client(
    config: &ChiihouNostrConfig,
) -> Result<Client, ChiihouRuntimeError> {
    let client = Client::default();

    for relay_url in config.relay_urls() {
        client
            .add_relay(relay_url.as_str())
            .await
            .map_err(|error| ChiihouRuntimeError::AddRelay {
                relay_url: relay_url.clone(),
                message: error.to_string(),
            })?;
    }

    client.connect().await;

    Ok(client)
}

fn ensure_any_relay_succeeded<S>(
    operation: &str,
    success: &HashMap<RelayUrl, S>,
    failed: &HashMap<RelayUrl, String>,
) -> Result<(), String> {
    if success.is_empty() {
        return Err(format!("{operation} failed on all relays: {failed:?}"));
    }
    Ok(())
}

pub async fn subscribe_chiihou_requests(
    client: &Client,
    config: &ChiihouNostrConfig,
    since: Timestamp,
) -> Result<SubscriptionId, ChiihouRuntimeError> {
    let filter = build_chiihou_request_filter(config, since)?;

    let output = client
        .subscribe(filter)
        .await
        .map_err(|error| ChiihouRuntimeError::Subscribe(error.to_string()))?;

    ensure_any_relay_succeeded("subscription", &output.success, &output.failed)
        .map_err(ChiihouRuntimeError::Subscribe)?;

    if !output.failed.is_empty() {
        tracing::warn!(
            failed_relays = ?output.failed,
            "chiihou subscription failed on some relays"
        );
    }

    Ok(output.value)
}

pub async fn publish_chiihou_event(
    client: &Client,
    event: &Event,
) -> Result<(), ChiihouRuntimeError> {
    let output = client
        .send_event(event)
        .await
        .map_err(|error| ChiihouRuntimeError::Publish(error.to_string()))?;

    ensure_any_relay_succeeded("event publish", &output.success, &output.failed)
        .map_err(ChiihouRuntimeError::Publish)?;

    if !output.failed.is_empty() {
        tracing::warn!(
            event_id = %event.id,
            failed_relays = ?output.failed,
            "chiihou event publish failed on some relays"
        );
    }

    Ok(())
}

pub async fn publish_chiihou_reply(
    client: &Client,
    event: &Event,
) -> Result<(), ChiihouRuntimeError> {
    publish_chiihou_event(client, event).await
}

pub async fn run_chiihou_client<A: Agent>(
    config: &ChiihouNostrConfig,
    agent: &mut A,
) -> Result<(), ChiihouRuntimeError> {
    run_chiihou_client_with_options(config, ChiihouRuntimeOptions::default(), agent).await
}

pub async fn run_chiihou_client_with_options<A: Agent>(
    config: &ChiihouNostrConfig,
    options: ChiihouRuntimeOptions,
    agent: &mut A,
) -> Result<(), ChiihouRuntimeError> {
    run_chiihou_client_with_options_and_logging(config, options, agent, None).await
}

pub async fn run_chiihou_client_with_options_and_logging<A: Agent>(
    config: &ChiihouNostrConfig,
    options: ChiihouRuntimeOptions,
    agent: &mut A,
    mut output: Option<GameOutput>,
) -> Result<(), ChiihouRuntimeError> {
    let since = Timestamp::now();
    let client = connect_chiihou_client(config).await?;
    let mut notifications = client.notifications();
    let subscription_id = subscribe_chiihou_requests(&client, config, since).await?;

    if options.auto_join {
        let status =
            fetch_chiihou_table_status(&client, config, CHIIHOU_STATUS_FETCH_TIMEOUT).await?;

        match startup_command_for_status(&status) {
            Some(command) => {
                let event = sign_chiihou_startup_command(command, config)?;
                publish_chiihou_event(&client, &event).await?;
                tracing::info!(
                    command = %command,
                    status = %status,
                    event_id = %event.id,
                    "published chiihou startup command"
                );
            }
            None => {
                if let ChiihouTableStatus::Unknown(content) = &status {
                    tracing::warn!(
                        status = %status,
                        content = %content,
                        "unknown chiihou table status; skipping startup command"
                    );
                } else {
                    tracing::info!(
                        status = %status,
                        "no chiihou startup command is required"
                    );
                }
            }
        }
    }

    run_chiihou_request_loop(
        async || notifications.next().await,
        async |event: Event| publish_chiihou_event(&client, &event).await,
        subscription_id,
        config,
        options,
        agent,
        output.as_mut(),
    )
    .await
}

pub async fn run_chiihou_client_auto_enter<A: Agent>(
    config: &ChiihouNostrConfig,
    agent: &mut A,
) -> Result<(), ChiihouRuntimeError> {
    run_chiihou_client_auto_enter_with_options(config, ChiihouRuntimeOptions::default(), agent)
        .await
}

pub async fn run_chiihou_client_auto_enter_with_options<A: Agent>(
    config: &ChiihouNostrConfig,
    mut options: ChiihouRuntimeOptions,
    agent: &mut A,
) -> Result<(), ChiihouRuntimeError> {
    options.auto_join = true;
    run_chiihou_client_with_options(config, options, agent).await
}

#[derive(Debug)]
enum ChiihouNotificationStep {
    Handle(Box<Event>),
    Ignore,
    Stop,
}

fn classify_client_notification(
    notification: ClientNotification,
    subscription_id: &SubscriptionId,
) -> ChiihouNotificationStep {
    match notification {
        ClientNotification::Event {
            subscription_id: received_subscription_id,
            event,
            ..
        } if received_subscription_id == *subscription_id => ChiihouNotificationStep::Handle(event),
        ClientNotification::Shutdown => ChiihouNotificationStep::Stop,
        _ => ChiihouNotificationStep::Ignore,
    }
}

async fn run_chiihou_request_loop<A, N, P>(
    mut receive: N,
    mut publish: P,
    subscription_id: SubscriptionId,
    config: &ChiihouNostrConfig,
    options: ChiihouRuntimeOptions,
    agent: &mut A,
    mut output: Option<&mut GameOutput>,
) -> Result<(), ChiihouRuntimeError>
where
    A: Agent,
    N: AsyncFnMut() -> Option<ClientNotification>,
    P: AsyncFnMut(Event) -> Result<(), ChiihouRuntimeError>,
{
    let mut seen = SeenEventIds::new();
    let mut controller =
        ChiihouLifecycleController::new(config.keys().public_key(), options.auto_next);

    while let Some(notification) = receive().await {
        let event = match classify_client_notification(notification, &subscription_id) {
            ChiihouNotificationStep::Handle(event) => event,
            ChiihouNotificationStep::Ignore => continue,
            ChiihouNotificationStep::Stop => break,
        };

        let incoming = incoming_event_from_nostr(&event);
        let snapshot = controller.table_snapshot();
        match classify_incoming_event_with_state(
            &incoming,
            config.event_config(),
            &mut seen,
            &snapshot,
            agent,
        ) {
            Ok(ChiihouIncomingAction::Ignore) => {}
            Ok(ChiihouIncomingAction::Join(command)) => {
                if controller.accepts_join_calls() {
                    let command = sign_chiihou_startup_command(command, config)?;
                    publish(command).await?;
                }
            }
            Ok(ChiihouIncomingAction::Reply(reply)) => {
                sleep_response_delay(options.response_delay).await?;

                match sign_outgoing_reply(&reply, config.keys()) {
                    Ok(signed) => {
                        publish(signed).await?;
                    }
                    Err(error) => {
                        tracing::warn!(
                            event_id = %event.id,
                            error = %error,
                            "failed to process chiihou event"
                        );
                    }
                }
            }
            Ok(ChiihouIncomingAction::Lifecycle(notification)) => {
                if matches!(notification, ChiihouLifecycleNotification::GameStart { .. })
                    && let Some(output) = output.as_mut()
                {
                    output.start(event.id);
                }
                match controller.apply(&notification) {
                    ChiihouLifecycleEffect::None => {}
                    ChiihouLifecycleEffect::PublishNext => {
                        sleep_response_delay(options.response_delay).await?;

                        let next = sign_chiihou_next_command(config)?;
                        let event_id = next.id;
                        publish(next).await?;
                        tracing::info!(
                            event_id = %event_id,
                            trigger_event_id = %event.id,
                            "published chiihou next command"
                        );
                    }
                    ChiihouLifecycleEffect::EndGame => {
                        controller = ChiihouLifecycleController::new(
                            config.keys().public_key(),
                            options.auto_next,
                        );
                        tracing::info!("chiihou game ended");
                        if let Some(output) = output.as_mut() {
                            output.finish();
                        }
                        tracing::info!("waiting for calls");
                    }
                }
            }
            Ok(ChiihouIncomingAction::TableNotification(notification)) => {
                if let Err(error) = controller.apply_table_notification(&notification) {
                    tracing::warn!(
                        event_id = %event.id,
                        error = %error,
                        "rejected chiihou table notification"
                    );
                }
            }
            Err(ChiihouEventError::Lifecycle(error)) => {
                tracing::warn!(
                    event_id = %event.id,
                    error = %error,
                    "failed to parse chiihou lifecycle notification"
                );
            }
            Err(ChiihouEventError::TableNotification(error)) => {
                tracing::warn!(
                    event_id = %event.id,
                    error = %error,
                    "failed to parse chiihou table notification"
                );
            }
            Err(error) => {
                tracing::warn!(
                    event_id = %event.id,
                    error = %error,
                    "failed to process chiihou event"
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ChiihouChannel, HANCHAN_CHANNEL_ID, TONPUU_CHANNEL_ID};
    use crate::nostr_adapter::nostr_tags_from_strings;
    use bot_core::{GameContext, LegalAction};
    use nostr_sdk::prelude::{
        EventBuilder, FinalizeEvent, Keys, RelayMessage, SingleLetterTag, ToBech32,
    };

    // テスト専用の秘密鍵。実際の運用で使用してはならない。
    const TEST_AI_SECRET_KEY_HEX: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    // テスト専用の秘密鍵。server 側 event の生成のみに使用する。
    const TEST_SERVER_SECRET_KEY_HEX: &str =
        "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    struct PickSecondAgent;

    impl Agent for PickSecondAgent {
        fn act(&mut self, _ctx: &GameContext, legal_actions: &[LegalAction]) -> LegalAction {
            legal_actions.get(1).cloned().unwrap_or(LegalAction::None)
        }
    }

    struct HoraAgent;

    impl Agent for HoraAgent {
        fn act(&mut self, _ctx: &GameContext, _legal_actions: &[LegalAction]) -> LegalAction {
            LegalAction::Hora
        }
    }

    struct DeclineAgent;

    impl Agent for DeclineAgent {
        fn act(&mut self, _ctx: &GameContext, _legal_actions: &[LegalAction]) -> LegalAction {
            LegalAction::None
        }
    }

    fn ai_keys() -> Keys {
        Keys::parse(TEST_AI_SECRET_KEY_HEX).unwrap()
    }

    fn server_keys() -> Keys {
        Keys::parse(TEST_SERVER_SECRET_KEY_HEX).unwrap()
    }

    fn config(channel: ChiihouChannel) -> ChiihouNostrConfig {
        ChiihouNostrConfig::new(
            TEST_AI_SECRET_KEY_HEX,
            &server_keys().public_key().to_hex(),
            channel,
        )
        .unwrap()
    }

    fn string_tag(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn request_tags() -> Vec<Vec<String>> {
        vec![
            string_tag(&["e", HANCHAN_CHANNEL_ID, "", "root"]),
            string_tag(&["p", &ai_keys().public_key().to_hex()]),
        ]
    }

    fn build_request_event(kind: u16, content: &str, tags: &[Vec<String>], keys: &Keys) -> Event {
        EventBuilder::new(Kind::from_u16(kind), content)
            .tags(nostr_tags_from_strings(tags).unwrap())
            .finalize(keys)
            .unwrap()
    }

    fn sutehai_content() -> String {
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        format!(
            "\
:mahjong_m1::mahjong_m2::mahjong_m3::mahjong_m4::mahjong_m5::mahjong_m6::mahjong_m7::mahjong_m8::mahjong_m9::mahjong_p1::mahjong_p2::mahjong_p3::mahjong_s1: :mahjong_east:
nostr:{ai_npub} GET sutehai?"
        )
    }

    fn complete_sutehai_content() -> String {
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        format!(
            "\
:mahjong_m1::mahjong_m2::mahjong_m3::mahjong_m4::mahjong_m5::mahjong_m6::mahjong_m7::mahjong_m8::mahjong_m9::mahjong_p1::mahjong_p2::mahjong_p3::mahjong_p5: :mahjong_p5:
nostr:{ai_npub} GET sutehai?"
        )
    }

    fn naku_content() -> String {
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        format!(
            "\
:mahjong_m1::mahjong_m2::mahjong_m3: :mahjong_m4:
nostr:{ai_npub} GET naku? ron pon chi"
        )
    }

    fn tag_values(tags: &[Vec<String>], tag_name: &str) -> Vec<Vec<String>> {
        tags.iter()
            .filter(|tag| tag.first().is_some_and(|name| name == tag_name))
            .cloned()
            .collect()
    }

    #[test]
    fn filter_has_kinds_42_and_20000() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Hanchan), since).unwrap();
        let kinds = filter.kinds.unwrap();
        assert_eq!(kinds.len(), 2);
        assert!(kinds.contains(&Kind::from_u16(42)));
        assert!(kinds.contains(&Kind::from_u16(20000)));
    }

    #[test]
    fn filter_has_ai_pubkey_in_p_tag() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Hanchan), since).unwrap();
        let p_values = filter
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_P)
            .unwrap();
        assert_eq!(p_values.len(), 1);
        assert!(p_values.contains(&ai_keys().public_key().to_hex()));
    }

    #[test]
    fn filter_has_hanchan_channel_in_e_tag() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Hanchan), since).unwrap();
        let e_values = filter
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_E)
            .unwrap();
        assert_eq!(e_values.len(), 1);
        assert!(e_values.contains(HANCHAN_CHANNEL_ID));
    }

    #[test]
    fn filter_has_tonpuu_channel_in_e_tag() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Tonpuu), since).unwrap();
        let e_values = filter
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_E)
            .unwrap();
        assert_eq!(e_values.len(), 1);
        assert!(e_values.contains(TONPUU_CHANNEL_ID));
    }

    #[test]
    fn filter_keeps_given_since() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Hanchan), since).unwrap();
        assert_eq!(filter.since, Some(since));
    }

    #[test]
    fn filter_has_no_authors() {
        let since = Timestamp::from(1_760_000_000u64);
        let filter = build_chiihou_request_filter(&config(ChiihouChannel::Hanchan), since).unwrap();
        assert!(filter.authors.is_none());
    }

    #[test]
    fn filter_rejects_invalid_channel_id() {
        let mut config = config(ChiihouChannel::Hanchan);
        config.replace_channel_ids_for_tests(vec!["not-a-channel-id".to_string()]);
        let since = Timestamp::from(1_760_000_000u64);
        let result = build_chiihou_request_filter(&config, since);
        assert!(matches!(
            result,
            Err(ChiihouRuntimeError::InvalidChannelId(channel_id))
                if channel_id == "not-a-channel-id"
        ));
    }

    #[test]
    fn processes_and_signs_kind_42_sutehai_request() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(42, &sutehai_content(), &request_tags(), &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        assert_eq!(reply.kind, Kind::from_u16(42));
        assert_eq!(reply.pubkey, ai_keys().public_key());
        assert!(reply.verify().is_ok());
        let server_npub = server_keys().public_key().to_bech32().unwrap();
        assert_eq!(
            reply.content,
            format!("nostr:{server_npub} sutehai? sutehai 2m")
        );
    }

    #[test]
    fn processes_and_signs_kind_20000_sutehai_request() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let mut tags = request_tags();
        tags.push(string_tag(&["g", "xn76"]));
        tags.push(string_tag(&["n", "Server Bot"]));
        let event = build_request_event(20000, &sutehai_content(), &tags, &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        assert_eq!(reply.kind, Kind::from_u16(20000));
        assert_eq!(reply.pubkey, ai_keys().public_key());
        assert!(reply.verify().is_ok());
    }

    #[test]
    fn signed_kind_20000_reply_keeps_bitchat_tags() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let mut tags = request_tags();
        tags.push(string_tag(&["g", "xn76"]));
        tags.push(string_tag(&["g", "xn77"]));
        tags.push(string_tag(&["n", "Server Bot"]));
        tags.push(string_tag(&["t", "mahjong"]));
        let event = build_request_event(20000, &sutehai_content(), &tags, &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert_eq!(
            tag_values(&reply_tags, "g"),
            vec![string_tag(&["g", "xn76"]), string_tag(&["g", "xn77"])]
        );
        assert!(tag_values(&reply_tags, "n").is_empty());
        assert_eq!(
            tag_values(&reply_tags, "t"),
            vec![string_tag(&["t", "teleport"])]
        );
    }

    #[test]
    fn signed_kind_20000_reply_has_no_nickname_tag() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let mut tags = request_tags();
        tags.push(string_tag(&["g", "xn76"]));
        tags.push(string_tag(&["n", "Server Bot"]));
        let event = build_request_event(20000, &sutehai_content(), &tags, &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        assert!(reply.verify().is_ok());
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert!(tag_values(&reply_tags, "n").is_empty());
        assert_eq!(
            tag_values(&reply_tags, "g"),
            vec![string_tag(&["g", "xn76"])]
        );
        assert_eq!(
            tag_values(&reply_tags, "t"),
            vec![string_tag(&["t", "teleport"])]
        );
    }

    #[test]
    fn signed_kind_42_reply_has_no_bitchat_tags() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(42, &sutehai_content(), &request_tags(), &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert!(tag_values(&reply_tags, "g").is_empty());
        assert!(tag_values(&reply_tags, "n").is_empty());
        assert!(tag_values(&reply_tags, "t").is_empty());
    }

    #[test]
    fn processes_and_signs_kind_42_tsumo_reply() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(
            42,
            &complete_sutehai_content(),
            &request_tags(),
            &server_keys(),
        );
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut HoraAgent)
            .unwrap()
            .unwrap();
        assert_eq!(reply.kind, Kind::from_u16(42));
        assert_eq!(reply.pubkey, ai_keys().public_key());
        assert!(reply.verify().is_ok());
        let server_npub = server_keys().public_key().to_bech32().unwrap();
        assert_eq!(reply.content, format!("nostr:{server_npub} sutehai? tsumo"));
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert_eq!(
            tag_values(&reply_tags, "e"),
            vec![
                string_tag(&["e", HANCHAN_CHANNEL_ID, "", "root"]),
                string_tag(&[
                    "e",
                    &event.id.to_hex(),
                    "",
                    "reply",
                    &server_keys().public_key().to_hex()
                ]),
            ]
        );
        assert_eq!(
            tag_values(&reply_tags, "p"),
            vec![
                string_tag(&["p", &ai_keys().public_key().to_hex()]),
                string_tag(&["p", &server_keys().public_key().to_hex()]),
            ]
        );
    }

    #[test]
    fn processes_and_signs_kind_20000_tsumo_reply() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let mut tags = request_tags();
        tags.push(string_tag(&["g", "xn76"]));
        tags.push(string_tag(&["n", "Server Bot"]));
        let event = build_request_event(20000, &complete_sutehai_content(), &tags, &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut HoraAgent)
            .unwrap()
            .unwrap();
        assert_eq!(reply.kind, Kind::from_u16(20000));
        assert!(reply.verify().is_ok());
        let server_npub = server_keys().public_key().to_bech32().unwrap();
        assert_eq!(reply.content, format!("nostr:{server_npub} sutehai? tsumo"));
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert_eq!(
            tag_values(&reply_tags, "g"),
            vec![string_tag(&["g", "xn76"])]
        );
        assert!(tag_values(&reply_tags, "n").is_empty());
        assert_eq!(
            tag_values(&reply_tags, "t"),
            vec![string_tag(&["t", "teleport"])]
        );
    }

    #[test]
    fn processes_and_signs_tsumo_reply_with_normal_agent() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(
            42,
            &complete_sutehai_content(),
            &request_tags(),
            &server_keys(),
        );
        let mut agent = bot_core::NormalAgent;
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut agent)
            .unwrap()
            .unwrap();
        let server_npub = server_keys().public_key().to_bech32().unwrap();
        assert_eq!(reply.content, format!("nostr:{server_npub} sutehai? tsumo"));
    }

    #[test]
    fn naku_request_gets_naku_no_reply() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(42, &naku_content(), &request_tags(), &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut DeclineAgent)
            .unwrap()
            .unwrap();
        let server_npub = server_keys().public_key().to_bech32().unwrap();
        assert_eq!(reply.content, format!("nostr:{server_npub} naku? no"));
    }

    #[test]
    fn ignores_request_from_invalid_sender() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let other_keys = Keys::generate();
        let event = build_request_event(42, &sutehai_content(), &request_tags(), &other_keys);
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn ignores_request_without_ai_p_tag() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let tags = vec![string_tag(&["e", HANCHAN_CHANNEL_ID, "", "root"])];
        let event = build_request_event(42, &sutehai_content(), &tags, &server_keys());
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn ignores_request_for_unknown_channel() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let tags = vec![
            string_tag(&["e", TONPUU_CHANNEL_ID, "", "root"]),
            string_tag(&["p", &ai_keys().public_key().to_hex()]),
        ];
        let event = build_request_event(42, &sutehai_content(), &tags, &server_keys());
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn processes_duplicate_event_only_once() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(42, &sutehai_content(), &request_tags(), &server_keys());
        let first = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(first, Ok(Some(_))));
        let second = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(second, Ok(None)));
    }

    #[test]
    fn ignores_unrelated_content() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        let content = format!("nostr:{ai_npub} join");
        let event = build_request_event(42, &content, &request_tags(), &server_keys());
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(result, Ok(None)));
    }

    fn lifecycle_gamestart_content() -> String {
        // テスト専用の秘密鍵から鍵を導出する。実際の運用で使用してはならない。
        let players = (1..=4u64)
            .map(|index| {
                let npub = Keys::parse(&format!("{index:064x}"))
                    .unwrap()
                    .public_key()
                    .to_bech32()
                    .unwrap();
                format!("nostr:{npub}")
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!("NOTIFY gamestart 東 {players}")
    }

    #[test]
    fn lifecycle_notify_does_not_get_reply() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        for content in [lifecycle_gamestart_content(), "NOTIFY kyokuend".to_string()] {
            let event = build_request_event(42, &content, &request_tags(), &server_keys());
            let result =
                process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
            assert!(matches!(result, Ok(None)), "content: {content:?}");
        }
    }

    #[test]
    fn malformed_lifecycle_notify_is_lifecycle_error() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(42, "NOTIFY gamestart", &request_tags(), &server_keys());
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(
            result,
            Err(ChiihouRuntimeError::Event(ChiihouEventError::Lifecycle(_)))
        ));
    }

    #[test]
    fn unsupported_notify_is_ignored() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        for content in [
            "NOTIFY point payload",
            "NOTIFY agari payload",
            "NOTIFY ryukyoku payload",
        ] {
            let event = build_request_event(42, content, &request_tags(), &server_keys());
            let result =
                process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
            assert!(matches!(result, Ok(None)), "content: {content:?}");
        }
    }

    #[test]
    fn table_notify_does_not_get_reply() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        for content in [
            format!("nostr:{ai_npub} NOTIFY dora 5p"),
            format!("nostr:{ai_npub} NOTIFY sutehai nostr:{ai_npub} 7z"),
            format!("nostr:{ai_npub} NOTIFY say nostr:{ai_npub} richi"),
        ] {
            let event = build_request_event(42, &content, &request_tags(), &server_keys());
            let result =
                process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
            assert!(matches!(result, Ok(None)), "content: {content:?}");
        }
    }

    #[test]
    fn malformed_table_notify_is_table_notification_error() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let event = build_request_event(
            42,
            "NOTIFY tsumo :mahjong_m1:",
            &request_tags(),
            &server_keys(),
        );
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(
            result,
            Err(ChiihouRuntimeError::Event(
                ChiihouEventError::TableNotification(_)
            ))
        ));
    }

    mod table_state_integration {
        use super::*;
        use crate::convert::{temporary_tile_id_from_chiihou_pai, tile_type_from_chiihou_wind};
        use crate::lifecycle::ChiihouWind;
        use crate::protocol::ChiihouPai;
        use bot_logic::TileId;

        struct RecordingAgent {
            context: Option<GameContext>,
        }

        impl Agent for RecordingAgent {
            fn act(&mut self, ctx: &GameContext, legal_actions: &[LegalAction]) -> LegalAction {
                self.context = Some(ctx.clone());
                legal_actions.first().cloned().unwrap_or(LegalAction::None)
            }
        }

        fn pai(s: &str) -> ChiihouPai {
            s.parse().unwrap()
        }

        fn tile_of(s: &str) -> TileId {
            temporary_tile_id_from_chiihou_pai(pai(s))
        }

        // テスト専用の秘密鍵から鍵を導出する。実際の運用で使用してはならない。
        fn other_player_npub(index: u64) -> String {
            Keys::parse(&format!("{index:064x}"))
                .unwrap()
                .public_key()
                .to_bech32()
                .unwrap()
        }

        fn npub_tokens() -> Vec<String> {
            let ai_npub = ai_keys().public_key().to_bech32().unwrap();
            let mut tokens = vec![format!("nostr:{ai_npub}")];
            tokens.extend((2..=4).map(|index| format!("nostr:{}", other_player_npub(index))));
            tokens
        }

        fn notification_contents() -> Vec<String> {
            let tokens = npub_tokens();
            let prefix = tokens.join(" ");
            let ai = &tokens[0];
            let dealer = &tokens[1];
            let opponent = &tokens[1];
            vec![
                format!("{prefix} NOTIFY gamestart 南 {prefix}"),
                format!("{prefix} NOTIFY kyokustart 東 {dealer} 0 0"),
                format!("{ai} NOTIFY haipai {ai} 1m2m3m4m5m6m7p8p9p1s1s2z2z\n\n:mahjong_m1:"),
                format!("{prefix} NOTIFY dora 5p"),
                format!("{ai} NOTIFY tsumo {ai} 69 7z"),
                format!("{prefix} NOTIFY sutehai {ai} 7z"),
                format!("{prefix} NOTIFY sutehai {opponent} 1z"),
                format!("{prefix} NOTIFY say {opponent} richi"),
            ]
        }

        fn apply_notifications(
            controller: &mut ChiihouLifecycleController,
            seen: &mut SeenEventIds,
            config: &ChiihouNostrConfig,
        ) {
            for (index, content) in notification_contents().iter().enumerate() {
                let event = build_request_event(42, content, &request_tags(), &server_keys());
                let incoming = incoming_event_from_nostr(&event);
                let snapshot = controller.table_snapshot();
                let action = classify_incoming_event_with_state(
                    &incoming,
                    config.event_config(),
                    seen,
                    &snapshot,
                    &mut PickSecondAgent,
                )
                .unwrap();
                match action {
                    ChiihouIncomingAction::Lifecycle(notification) => {
                        controller.apply(&notification);
                    }
                    ChiihouIncomingAction::TableNotification(notification) => {
                        controller.apply_table_notification(&notification).unwrap();
                    }
                    other => panic!("unexpected action for content {index}: {other:?}"),
                }
            }
        }

        fn recorded_context_for(content: &str) -> GameContext {
            let config = config(ChiihouChannel::Hanchan);
            let mut controller = ChiihouLifecycleController::new(ai_keys().public_key(), false);
            let mut seen = SeenEventIds::new();
            apply_notifications(&mut controller, &mut seen, &config);

            let event = build_request_event(42, content, &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let snapshot = controller.table_snapshot();
            let mut agent = RecordingAgent { context: None };
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                &mut seen,
                &snapshot,
                &mut agent,
            )
            .unwrap();
            assert!(matches!(action, ChiihouIncomingAction::Reply(_)));
            agent.context.unwrap()
        }

        #[test]
        fn sutehai_request_context_reflects_notified_table_state() {
            let context = recorded_context_for(&sutehai_content());
            assert_eq!(
                context.round_wind(),
                Some(tile_type_from_chiihou_wind(ChiihouWind::East))
            );
            assert_eq!(
                context.seat_wind(),
                Some(tile_type_from_chiihou_wind(ChiihouWind::North))
            );
            assert_eq!(context.dora_indicators(), &[tile_of("5p")]);
            assert_eq!(context.player_id(), Some(0));
            assert_eq!(context.oya(), Some(1));
            assert_eq!(context.discards()[0], vec![tile_of("7z")]);
            assert_eq!(context.discards()[1], vec![tile_of("1z")]);
            assert_eq!(context.reached(), &[false, true, false, false]);
        }

        fn recorded_seat_wind_after_kyokustart(
            controller: &mut ChiihouLifecycleController,
            seen: &mut SeenEventIds,
            config: &ChiihouNostrConfig,
            dealer: &str,
            request_id_hint: &str,
        ) -> Option<bot_logic::TileType> {
            let prefix = npub_tokens().join(" ");
            let kyokustart = format!("{prefix} NOTIFY kyokustart 東 {dealer} 0 0");
            let event = build_request_event(42, &kyokustart, &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let snapshot = controller.table_snapshot();
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                seen,
                &snapshot,
                &mut PickSecondAgent,
            )
            .unwrap();
            let ChiihouIncomingAction::Lifecycle(notification) = action else {
                panic!("expected lifecycle action, got: {action:?}");
            };
            controller.apply(&notification);

            let request = format!("{}\n{request_id_hint}", sutehai_content());
            let event = build_request_event(42, &request, &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let snapshot = controller.table_snapshot();
            let mut agent = RecordingAgent { context: None };
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                seen,
                &snapshot,
                &mut agent,
            )
            .unwrap();
            assert!(matches!(action, ChiihouIncomingAction::Reply(_)));
            agent.context.unwrap().seat_wind()
        }

        #[test]
        fn seat_wind_in_context_follows_current_dealer_across_kyoku() {
            let config = config(ChiihouChannel::Hanchan);
            let mut controller = ChiihouLifecycleController::new(ai_keys().public_key(), false);
            let mut seen = SeenEventIds::new();
            let tokens = npub_tokens();
            let prefix = tokens.join(" ");

            let gamestart = format!("{prefix} NOTIFY gamestart 南 {prefix}");
            let event = build_request_event(42, &gamestart, &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let snapshot = controller.table_snapshot();
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                &mut seen,
                &snapshot,
                &mut PickSecondAgent,
            )
            .unwrap();
            let ChiihouIncomingAction::Lifecycle(notification) = action else {
                panic!("expected lifecycle action, got: {action:?}");
            };
            controller.apply(&notification);

            assert_eq!(
                recorded_seat_wind_after_kyokustart(
                    &mut controller,
                    &mut seen,
                    &config,
                    &tokens[0],
                    "request1",
                ),
                Some(tile_type_from_chiihou_wind(ChiihouWind::East))
            );
            assert_eq!(
                recorded_seat_wind_after_kyokustart(
                    &mut controller,
                    &mut seen,
                    &config,
                    &tokens[1],
                    "request2",
                ),
                Some(tile_type_from_chiihou_wind(ChiihouWind::North))
            );
        }

        fn request_hand_tiles() -> Vec<TileId> {
            [
                "1m", "2m", "3m", "4m", "5m", "6m", "7m", "8m", "9m", "1p", "2p", "3p", "1s",
            ]
            .iter()
            .map(|s| tile_of(s))
            .collect()
        }

        #[test]
        fn sutehai_request_context_uses_request_hand_not_notified_hand() {
            let context = recorded_context_for(&sutehai_content());
            assert_eq!(context.hand_tiles(), &request_hand_tiles()[..]);
            assert_eq!(context.drawn_tile(), Some(tile_of("1z")));
        }

        #[test]
        fn sutehai_request_context_visible_tiles_hold_request_hand_dora_and_rivers() {
            let context = recorded_context_for(&sutehai_content());
            let mut expected = request_hand_tiles();
            expected.extend([tile_of("1z"), tile_of("5p"), tile_of("7z"), tile_of("1z")]);
            assert_eq!(context.visible_tiles(), &expected[..]);
        }

        #[test]
        fn pon_notification_adds_only_the_tiles_not_already_in_the_river() {
            let config = config(ChiihouChannel::Hanchan);
            let mut controller = ChiihouLifecycleController::new(ai_keys().public_key(), false);
            let mut seen = SeenEventIds::new();
            let tokens = npub_tokens();
            let prefix = tokens.join(" ");
            let ai = &tokens[0];
            let dealer = &tokens[1];
            let discarder = &tokens[1];
            let caller = &tokens[2];
            for content in [
                format!("{prefix} NOTIFY gamestart 南 {prefix}"),
                format!("{prefix} NOTIFY kyokustart 東 {dealer} 0 0"),
                format!("{ai} NOTIFY haipai {ai} 1m2m3m4m5m6m7p8p9p1s1s2z2z\n\n:mahjong_m1:"),
                format!("{prefix} NOTIFY sutehai {discarder} 1z"),
                format!("{prefix} NOTIFY say {caller} pon"),
                format!("{prefix} NOTIFY open {caller} 1z1z1z"),
            ] {
                apply_notification_content(&mut controller, &mut seen, &config, &content);
            }
            let snapshot = controller.table_snapshot();
            assert_eq!(snapshot.discards[1], vec![pai("1z")]);
            assert_eq!(
                snapshot.newly_visible_meld_tiles[2],
                vec![pai("1z"), pai("1z")]
            );

            let context = {
                let event =
                    build_request_event(42, &naku_content(), &request_tags(), &server_keys());
                let incoming = incoming_event_from_nostr(&event);
                let mut agent = RecordingAgent { context: None };
                let action = classify_incoming_event_with_state(
                    &incoming,
                    config.event_config(),
                    &mut seen,
                    &snapshot,
                    &mut agent,
                )
                .unwrap();
                assert!(matches!(action, ChiihouIncomingAction::Reply(_)));
                agent.context.unwrap()
            };
            assert_eq!(
                context.visible_tiles(),
                &[
                    tile_of("1m"),
                    tile_of("2m"),
                    tile_of("3m"),
                    tile_of("1z"),
                    tile_of("1z"),
                    tile_of("1z"),
                ]
            );
            assert_eq!(
                context
                    .visible_tiles()
                    .iter()
                    .filter(|&&tile| tile == tile_of("1z"))
                    .count(),
                3
            );
        }

        struct ReachAgent;

        impl Agent for ReachAgent {
            fn act(&mut self, _ctx: &GameContext, _legal_actions: &[LegalAction]) -> LegalAction {
                LegalAction::Reach
            }
        }

        fn richi_sutehai_content() -> &'static str {
            "\
:mahjong_m1::mahjong_m2::mahjong_m3::mahjong_m4::mahjong_m5::mahjong_m6::mahjong_m7::mahjong_m8::mahjong_m9::mahjong_p2::mahjong_p3::mahjong_s5::mahjong_s5: :mahjong_east:
nostr:npub1ai000 GET sutehai?"
        }

        fn apply_notification_content(
            controller: &mut ChiihouLifecycleController,
            seen: &mut SeenEventIds,
            config: &ChiihouNostrConfig,
            content: &str,
        ) {
            let event = build_request_event(42, content, &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let snapshot = controller.table_snapshot();
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                seen,
                &snapshot,
                &mut PickSecondAgent,
            )
            .unwrap();
            match action {
                ChiihouIncomingAction::Lifecycle(notification) => {
                    controller.apply(&notification);
                }
                ChiihouIncomingAction::TableNotification(notification) => {
                    controller.apply_table_notification(&notification).unwrap();
                }
                other => panic!("unexpected action for content {content:?}: {other:?}"),
            }
        }

        #[test]
        fn richi_reply_flow_updates_reached_only_after_say_notification() {
            let config = config(ChiihouChannel::Hanchan);
            let mut controller = ChiihouLifecycleController::new(ai_keys().public_key(), false);
            let mut seen = SeenEventIds::new();
            let tokens = npub_tokens();
            let prefix = tokens.join(" ");
            let ai = &tokens[0];
            let dealer = &tokens[1];
            for content in [
                format!("{prefix} NOTIFY gamestart 南 {prefix}"),
                format!("{prefix} NOTIFY kyokustart 東 {dealer} 0 0"),
                format!("{ai} NOTIFY haipai {ai} 1m2m3m4m5m6m7m8m9m2p3p5s5s\n\n:mahjong_m1:"),
                format!("{ai} NOTIFY tsumo {ai} 69 1z"),
            ] {
                apply_notification_content(&mut controller, &mut seen, &config, &content);
            }
            let snapshot = controller.table_snapshot();
            assert_eq!(snapshot.remaining_tiles, Some(69));
            assert_eq!(snapshot.reached, [false; 4]);

            let event =
                build_request_event(42, richi_sutehai_content(), &request_tags(), &server_keys());
            let incoming = incoming_event_from_nostr(&event);
            let action = classify_incoming_event_with_state(
                &incoming,
                config.event_config(),
                &mut seen,
                &snapshot,
                &mut ReachAgent,
            )
            .unwrap();
            let ChiihouIncomingAction::Reply(reply) = action else {
                panic!("expected reply action, got: {action:?}");
            };
            assert!(reply.content.ends_with("sutehai? richi 1z"));
            assert_eq!(reply.kind, 42);
            assert_eq!(controller.table_snapshot().reached, [false; 4]);

            apply_notification_content(
                &mut controller,
                &mut seen,
                &config,
                &format!("{prefix} NOTIFY say {ai} richi"),
            );
            assert_eq!(
                controller.table_snapshot().reached,
                [true, false, false, false]
            );
        }

        #[test]
        fn naku_request_context_reflects_notified_table_state() {
            let context = recorded_context_for(&naku_content());
            assert_eq!(context.drawn_tile(), None);
            assert_eq!(
                context.hand_tiles(),
                &[tile_of("1m"), tile_of("2m"), tile_of("3m")]
            );
            assert_eq!(
                context.round_wind(),
                Some(tile_type_from_chiihou_wind(ChiihouWind::East))
            );
            assert_eq!(context.dora_indicators(), &[tile_of("5p")]);
            assert_eq!(context.player_id(), Some(0));
            assert_eq!(context.oya(), Some(1));
            assert_eq!(context.reached(), &[false, true, false, false]);
        }
    }

    #[tokio::test]
    async fn calls_are_published_only_when_idle_and_state_is_reset() {
        use std::collections::VecDeque;

        struct RecordingAgent(Vec<Vec<bot_logic::TileId>>);
        impl Agent for RecordingAgent {
            fn act(&mut self, ctx: &GameContext, legal_actions: &[LegalAction]) -> LegalAction {
                self.0.push(ctx.dora_indicators().to_vec());
                legal_actions.get(1).cloned().unwrap_or(LegalAction::None)
            }
        }

        let config = config(ChiihouChannel::Hanchan);
        let sub = SubscriptionId::new("chiihou");
        let players: Vec<String> = (1..=4)
            .map(|i| {
                format!(
                    "nostr:{}",
                    Keys::parse(&format!("{i:064x}"))
                        .unwrap()
                        .public_key()
                        .to_bech32()
                        .unwrap()
                )
            })
            .collect();
        let server = server_keys();
        let event =
            |kind, content: &str| build_request_event(kind, content, &request_tags(), &server);
        let idle_call = event(42, "join");
        let started_call = event(42, "game started join");
        let in_kyoku_call = event(20000, "in kyoku join");
        let waiting_call = event(42, "waiting gamestart");
        let end_scores = players
            .iter()
            .map(|p| format!("{p} 25000"))
            .collect::<Vec<_>>()
            .join(" ");
        let events = vec![
            idle_call,
            event(42, &format!("NOTIFY gamestart 東 {}", players.join(" "))),
            started_call.clone(),
            event(42, &format!("NOTIFY kyokustart 東 {} 0 0", players[0])),
            in_kyoku_call.clone(),
            event(42, "NOTIFY dora 5p"),
            event(42, &sutehai_content()),
            event(42, "NOTIFY kyokuend"),
            waiting_call.clone(),
            event(42, &format!("NOTIFY gameend {end_scores}")),
            started_call,
            in_kyoku_call,
            waiting_call,
            event(20000, &sutehai_content()),
            event(20000, "gamestart"),
            build_request_event(42, "join", &request_tags(), &ai_keys()),
        ];
        let mut notifications: VecDeque<_> = events
            .into_iter()
            .map(|event| ClientNotification::Event {
                relay_url: RelayUrl::parse("wss://relay.example.com").unwrap(),
                subscription_id: sub.clone(),
                event: Box::new(event),
            })
            .collect();
        let mut published = Vec::new();
        let mut agent = RecordingAgent(Vec::new());
        run_chiihou_request_loop(
            async || notifications.pop_front(),
            async |event| {
                published.push(event);
                Ok(())
            },
            sub,
            &config,
            ChiihouRuntimeOptions::default(),
            &mut agent,
            None,
        )
        .await
        .unwrap();

        assert_eq!(published.len(), 4);
        assert_eq!(
            published[0].content,
            format!("nostr:{} join", config.event_config().server_npub)
        );
        assert_eq!(
            published[3].content,
            format!("nostr:{} gamestart", config.event_config().server_npub)
        );
        assert!(published[1].content.contains("sutehai?"));
        assert!(published[2].content.contains("sutehai?"));
        assert_eq!(agent.0.len(), 2);
        assert_eq!(agent.0[0].len(), 1);
        assert!(agent.0[1].is_empty());
    }

    #[tokio::test]
    async fn match_notifications_open_and_close_separate_logs() {
        use nostr_sdk::prelude::FromBech32;
        use std::collections::VecDeque;
        use tracing_subscriber::layer::SubscriberExt;

        let base =
            std::env::temp_dir().join(format!("chiihou-runtime-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let control = client_logging::FileControl::default();
        let writer = control.clone();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.writer()),
        );
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        let config = config(ChiihouChannel::Hanchan);
        let sub = SubscriptionId::new("logging");
        let players = (1..=4)
            .map(|n| {
                format!(
                    "nostr:{}",
                    Keys::parse(&format!("{n:064x}"))
                        .unwrap()
                        .public_key()
                        .to_bech32()
                        .unwrap()
                )
            })
            .collect::<Vec<_>>();
        let content = format!("NOTIFY gamestart 東 {}", players.join(" "));
        let first = build_request_event(42, &content, &request_tags(), &server_keys());
        let second =
            build_request_event(42, &format!("{content} "), &request_tags(), &server_keys());
        assert_ne!(first.id, second.id);
        let scores = players
            .iter()
            .map(|p| format!("{p} 25000"))
            .collect::<Vec<_>>()
            .join(" ");
        let end = build_request_event(
            42,
            &format!("NOTIFY gameend {scores}"),
            &request_tags(),
            &server_keys(),
        );
        let end2 = build_request_event(
            42,
            &format!("NOTIFY gameend {scores} "),
            &request_tags(),
            &server_keys(),
        );
        let ids = [first.id, second.id];
        let mut events: VecDeque<_> = [first.clone(), first, end, second, end2]
            .into_iter()
            .map(|event| ClientNotification::Event {
                relay_url: RelayUrl::parse("wss://relay.example.com").unwrap(),
                subscription_id: sub.clone(),
                event: Box::new(event),
            })
            .collect();
        let mut index = 0;
        let mut output =
            GameOutput::new(base.clone(), control, crate::cli::ChiihouAgentKind::Normal);
        run_chiihou_request_loop(
            async || {
                let event = events.pop_front();
                if event.is_some() {
                    tracing::info!(sequence = index, "received test event");
                    index += 1;
                }
                event
            },
            async |_| Ok(()),
            sub,
            &config,
            ChiihouRuntimeOptions::default(),
            &mut PickSecondAgent,
            Some(&mut output),
        )
        .await
        .unwrap();
        tracing::info!("outside after");
        let dirs: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(dirs.len(), 1);
        let paths: Vec<_> = std::fs::read_dir(&dirs[0])
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(paths.len(), 2);
        let read_log = |id| {
            let path = paths
                .iter()
                .find(|path| {
                    let stem = path.file_stem().unwrap().to_str().unwrap();
                    let (time, encoded) = stem.split_once('_').unwrap();
                    assert_eq!(time.len(), 6);
                    assert!(time.bytes().all(|b| b.is_ascii_digit()));
                    nostr_sdk::prelude::nip19::Nip19Event::from_bech32(encoded).unwrap()
                        == nostr_sdk::prelude::nip19::Nip19Event::new(id)
                })
                .unwrap();
            std::fs::read_to_string(path).unwrap()
        };
        let first_log = read_log(ids[0]);
        let second_log = read_log(ids[1]);
        for log in [&first_log, &second_log] {
            assert_eq!(log.matches("game logging started").count(), 1, "{log}");
            assert!(log.contains("chiihou game ended"), "{log}");
            assert!(
                !log.contains("waiting for calls") && !log.contains("outside after"),
                "{log}"
            );
            assert!(
                !log.contains("sequence=0") && !log.contains("sequence=3"),
                "{log}"
            );
        }
        assert!(first_log.contains("sequence=1") && first_log.contains("sequence=2"));
        assert!(!first_log.contains("sequence=4"));
        assert!(second_log.contains("sequence=4"));
        assert!(!second_log.contains("sequence=1"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn join_call_is_published_without_response_delay() {
        let config = config(ChiihouChannel::Hanchan);
        let sub = SubscriptionId::new("chiihou");
        let event = build_request_event(20000, "join", &request_tags(), &server_keys());
        let mut notification = Some(ClientNotification::Event {
            relay_url: RelayUrl::parse("wss://relay.example.com").unwrap(),
            subscription_id: sub.clone(),
            event: Box::new(event),
        });
        let mut published = Vec::new();
        run_chiihou_request_loop(
            async || notification.take(),
            async |event| {
                published.push(event);
                Ok(())
            },
            sub,
            &config,
            ChiihouRuntimeOptions {
                response_delay: Duration::MAX,
                ..ChiihouRuntimeOptions::default()
            },
            &mut PickSecondAgent,
            None,
        )
        .await
        .unwrap();
        assert_eq!(published.len(), 1);
        assert_eq!(
            published[0].content,
            format!("nostr:{} join", config.event_config().server_npub)
        );
    }

    fn relay_url(url: &str) -> RelayUrl {
        RelayUrl::parse(url).unwrap()
    }

    fn subscribed_event() -> Event {
        build_request_event(42, &sutehai_content(), &request_tags(), &server_keys())
    }

    #[test]
    fn client_notification_event_for_the_subscription_is_handled() {
        let subscription_id = SubscriptionId::new("chiihou");
        let event = subscribed_event();
        let step = classify_client_notification(
            ClientNotification::Event {
                relay_url: relay_url("wss://relay1.example.com"),
                subscription_id: subscription_id.clone(),
                event: Box::new(event.clone()),
            },
            &subscription_id,
        );
        let ChiihouNotificationStep::Handle(handled) = step else {
            panic!("expected the event to be handled, got: {step:?}");
        };
        assert_eq!(*handled, event);
    }

    #[test]
    fn client_notification_event_for_another_subscription_is_ignored() {
        let step = classify_client_notification(
            ClientNotification::Event {
                relay_url: relay_url("wss://relay1.example.com"),
                subscription_id: SubscriptionId::new("other"),
                event: Box::new(subscribed_event()),
            },
            &SubscriptionId::new("chiihou"),
        );
        assert!(matches!(step, ChiihouNotificationStep::Ignore));
    }

    #[test]
    fn client_notification_message_is_ignored_even_for_the_subscription() {
        let subscription_id = SubscriptionId::new("chiihou");
        let step = classify_client_notification(
            ClientNotification::Message {
                relay_url: relay_url("wss://relay1.example.com"),
                message: Box::new(RelayMessage::event(
                    subscription_id.clone(),
                    subscribed_event(),
                )),
            },
            &subscription_id,
        );
        assert!(matches!(step, ChiihouNotificationStep::Ignore));
    }

    #[test]
    fn client_notification_shutdown_stops_the_loop() {
        let step = classify_client_notification(
            ClientNotification::Shutdown,
            &SubscriptionId::new("chiihou"),
        );
        assert!(matches!(step, ChiihouNotificationStep::Stop));
    }

    #[test]
    fn ensure_any_relay_succeeded_is_error_without_success() {
        let success: HashMap<RelayUrl, ()> = HashMap::new();
        let failed = HashMap::from([(
            relay_url("wss://relay1.example.com"),
            "connection refused".to_string(),
        )]);
        let result = ensure_any_relay_succeeded("subscription", &success, &failed);
        let message = result.unwrap_err();
        assert!(message.contains("subscription failed on all relays"));
        assert!(message.contains("relay1.example.com"));
    }

    #[test]
    fn ensure_any_relay_succeeded_is_ok_with_all_success() {
        let success = HashMap::from([(relay_url("wss://relay1.example.com"), ())]);
        let failed = HashMap::new();
        assert!(ensure_any_relay_succeeded("subscription", &success, &failed).is_ok());
    }

    #[test]
    fn ensure_any_relay_succeeded_is_ok_with_partial_failure() {
        let success = HashMap::from([(relay_url("wss://relay1.example.com"), ())]);
        let failed = HashMap::from([(
            relay_url("wss://relay2.example.com"),
            "connection refused".to_string(),
        )]);
        assert!(ensure_any_relay_succeeded("reply publish", &success, &failed).is_ok());
    }

    #[test]
    fn runtime_options_default_disables_auto_next() {
        assert!(!ChiihouRuntimeOptions::default().auto_next);
    }

    #[test]
    fn runtime_options_default_has_zero_response_delay() {
        assert_eq!(
            ChiihouRuntimeOptions::default().response_delay,
            Duration::ZERO
        );
    }

    #[tokio::test]
    async fn sleep_response_delay_returns_immediately_for_zero() {
        assert!(sleep_response_delay(Duration::ZERO).await.is_ok());
    }

    #[tokio::test]
    async fn response_delay_deadline_is_after_now_for_small_duration() {
        let now = tokio::time::Instant::now();
        let deadline = response_delay_deadline(now, Duration::from_millis(1000)).unwrap();
        assert!(deadline > now);
    }

    #[tokio::test]
    async fn response_delay_deadline_rejects_unrepresentable_duration() {
        let now = tokio::time::Instant::now();
        let result = response_delay_deadline(now, Duration::MAX);
        assert!(matches!(
            result,
            Err(ChiihouRuntimeError::ResponseDelayTooLarge(_))
        ));
    }

    #[test]
    fn controller_with_default_options_does_not_publish_next_on_kyokuend() {
        let options = ChiihouRuntimeOptions::default();
        let mut controller =
            ChiihouLifecycleController::new(ai_keys().public_key(), options.auto_next);
        assert_eq!(
            controller.apply(&crate::lifecycle::ChiihouLifecycleNotification::KyokuEnd),
            ChiihouLifecycleEffect::None
        );
    }

    #[test]
    fn signed_kind_20000_reply_drops_g_tag_without_value() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let mut tags = request_tags();
        tags.push(string_tag(&["g"]));
        tags.push(string_tag(&["g", "xn76"]));
        let event = build_request_event(20000, &sutehai_content(), &tags, &server_keys());
        let reply = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent)
            .unwrap()
            .unwrap();
        assert!(reply.verify().is_ok());
        let reply_tags = incoming_event_from_nostr(&reply).tags;
        assert_eq!(
            tag_values(&reply_tags, "g"),
            vec![string_tag(&["g", "xn76"])]
        );
    }

    #[test]
    fn malformed_request_is_event_error() {
        let config = config(ChiihouChannel::Hanchan);
        let mut seen = SeenEventIds::new();
        let ai_npub = ai_keys().public_key().to_bech32().unwrap();
        let content = format!(
            "\
:mahjong_m1::mahjong_m2: :mahjong_m3::mahjong_m4:
nostr:{ai_npub} GET sutehai?"
        );
        let event = build_request_event(42, &content, &request_tags(), &server_keys());
        let result = process_and_sign_nostr_event(&event, &config, &mut seen, &mut PickSecondAgent);
        assert!(matches!(result, Err(ChiihouRuntimeError::Event(_))));
    }
}
