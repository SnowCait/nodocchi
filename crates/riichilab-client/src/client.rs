use std::time::Instant;

use bot_core::{Agent, GameContext};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::{Error as WsError, Message, Utf8Bytes};
use tracing::{debug, error, info, warn};

use crate::capture::{capture_client_action, capture_server_event};
use crate::config::ClientConfig;
use crate::convert::{
    checked_legal_action_to_mjai_action, fallback_mjai_action_from_possible_actions,
    possible_actions_to_legal_actions,
};
use crate::logging::DETAIL_EVENT_NAME;
use crate::observation::{ObservationPayload, game_context_from_decoded_observation};
use crate::protocol::{
    ActionAckStatus, MjaiAction, MjaiEvent, MjaiPossibleAction, mjai_action_type,
    parse_server_event, request_time_budget,
};
use crate::state::ValidationState;
use crate::validation_policy::game_context_from_validation_state;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("bot token is not a valid Authorization header value")]
    InvalidToken,
    #[error("websocket error: {0}")]
    WebSocket(#[from] WsError),
    #[error("failed to serialize response: {0}")]
    Serialize(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientExitCondition {
    EndGame,
    ValidationResult,
}

pub(crate) fn should_finish_after_event(
    exit_condition: ClientExitCondition,
    event: &MjaiEvent,
) -> bool {
    matches!(
        (exit_condition, event),
        (ClientExitCondition::EndGame, MjaiEvent::EndGame { .. })
            | (
                ClientExitCondition::ValidationResult,
                MjaiEvent::ValidationResult { .. }
            )
    )
}

pub fn build_response_for_request<A: Agent>(
    actor: u8,
    request_id: u64,
    possible_actions: &[MjaiPossibleAction],
    observation: &ObservationPayload,
    agent: &mut A,
) -> Option<MjaiAction> {
    debug!(
        request_id,
        observation_len = observation.as_base64().len(),
        "building response"
    );
    let context = observation
        .decode_4p()
        .ok()
        .as_ref()
        .map(game_context_from_decoded_observation)
        .unwrap_or_default();
    build_response_for_request_with_context(actor, request_id, possible_actions, &context, agent)
}

// response 構築の流れ:
//   1. possible_actions を LegalAction に変換
//   2. Agent が LegalAction を選ぶ
//   3. checked_legal_action_to_mjai_action() で response 化を試す
//   4. 失敗したら fallback_mjai_action_from_possible_actions() を試す
//   5. それでも response が作れない場合は None を返す（呼び出し側で返信しない）
//
// possible_actions に無い none を fallback として送らないため、fallback も必ず
// possible_actions に基づいて選ぶ。合法 response が作れない場合は None を返し、
// chombo risk のある response を送るより server default に任せる。
pub fn build_response_for_request_with_context<A: Agent>(
    actor: u8,
    request_id: u64,
    possible_actions: &[MjaiPossibleAction],
    context: &GameContext,
    agent: &mut A,
) -> Option<MjaiAction> {
    let legal_actions = possible_actions_to_legal_actions(possible_actions);
    if legal_actions.is_empty() {
        warn!(request_id, "no convertible legal actions; falling back");
    }
    let chosen = agent.act(context, &legal_actions);
    // Agent の選択は agent decision の DEBUG で追跡でき、実際に送信した action は
    // `action sent` の INFO で1件だけ記録する。ここは選択過程の DEBUG に留める。
    debug!(
        request_id,
        legal_actions = legal_actions.len(),
        chosen = ?chosen,
        "request_action"
    );

    if let Some(response) =
        checked_legal_action_to_mjai_action(&chosen, actor, request_id, possible_actions, context)
    {
        return Some(response);
    }

    warn!(
        request_id,
        chosen = ?chosen,
        possible_actions = possible_actions.len(),
        "checked conversion failed; selecting protocol-safe fallback"
    );

    match fallback_mjai_action_from_possible_actions(actor, request_id, possible_actions, context) {
        Some(fallback) => {
            warn!(
                request_id,
                chosen = ?chosen,
                fallback_type = mjai_action_type(&fallback),
                fallback_reason = "checked conversion failed",
                possible_actions = possible_actions.len(),
                "sending fallback response"
            );
            Some(fallback)
        }
        None => {
            error!(
                request_id,
                chosen = ?chosen,
                possible_actions = possible_actions.len(),
                "no legal fallback response; not replying and relying on server default"
            );
            None
        }
    }
}

pub(crate) fn context_for_request(
    observation: &ObservationPayload,
    state: &ValidationState,
    request_id: u64,
) -> GameContext {
    let decoded_observation = match observation.decode_4p() {
        Ok(decoded) => {
            debug!(
                request_id,
                player_id = decoded.player_id,
                drawn_tile = ?decoded.drawn_tile,
                "decoded observation"
            );
            Some(decoded)
        }
        Err(error) => {
            debug!(
                request_id,
                error = %error,
                "failed to decode observation; using validation state context"
            );
            None
        }
    };

    state.context_with_history(
        decoded_observation
            .as_ref()
            .map(game_context_from_decoded_observation)
            .unwrap_or_else(|| game_context_from_validation_state(state)),
    )
}

/// 送信 action から `action sent` INFO ログ用のフィールドを抽出する pure helper。
///
/// `action_type` は `mjai_action_type` と一致し、Dahai のときだけ `tile` / `tsumogiri` を持つ。
/// `actor` は Ryukyoku / None を除く全 action に存在する。`request_id` は送信する `MjaiAction`
/// 自身の値で、受信した RequestAction の id とは区別する。`tile` は `action` を借用するため
/// clone を伴わない。tracing への依存なしにテストできる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SentActionLogFields<'a> {
    pub request_id: Option<u64>,
    pub actor: Option<u8>,
    pub action_type: &'static str,
    pub tile: Option<&'a str>,
    pub tsumogiri: Option<bool>,
}

pub(crate) fn sent_action_log_fields(action: &MjaiAction) -> SentActionLogFields<'_> {
    let action_type = mjai_action_type(action);
    match action {
        MjaiAction::Dahai {
            actor,
            pai,
            tsumogiri,
            request_id,
        } => SentActionLogFields {
            request_id: *request_id,
            actor: Some(*actor),
            action_type,
            tile: Some(pai.as_str()),
            tsumogiri: *tsumogiri,
        },
        MjaiAction::Reach { actor, request_id } => SentActionLogFields {
            request_id: *request_id,
            actor: Some(*actor),
            action_type,
            tile: None,
            tsumogiri: None,
        },
        MjaiAction::Hora {
            actor, request_id, ..
        }
        | MjaiAction::Chi {
            actor, request_id, ..
        }
        | MjaiAction::Pon {
            actor, request_id, ..
        }
        | MjaiAction::Daiminkan {
            actor, request_id, ..
        }
        | MjaiAction::Ankan {
            actor, request_id, ..
        }
        | MjaiAction::Kakan {
            actor, request_id, ..
        } => SentActionLogFields {
            request_id: *request_id,
            actor: Some(*actor),
            action_type,
            tile: None,
            tsumogiri: None,
        },
        MjaiAction::Ryukyoku { request_id } | MjaiAction::None { request_id } => {
            SentActionLogFields {
                request_id: *request_id,
                actor: None,
                action_type,
                tile: None,
                tsumogiri: None,
            }
        }
    }
}

fn log_start_game(actor: u8, game_uuid: Option<&str>, exit_condition: ClientExitCondition) {
    if exit_condition == ClientExitCondition::EndGame
        && let Some(game_uuid) = game_uuid.filter(|id| crate::session::valid_game_uuid(id))
    {
        info!(actor, replay_url = %format_args!("https://riichi.dev/games/{game_uuid}"), "start_game");
    } else {
        info!(actor, "start_game");
    }
}

/// WebSocket へ送った payload そのものを `action sent` INFO へ1件だけ記録する。
///
/// module の INFO 無効時は `enabled!` で先に打ち切る。event 名による console filter は
/// `info!` 側で適用される。
pub(crate) fn log_action_sent(response: &MjaiAction, request_action_id: u64, json: &str) {
    if !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let sent = sent_action_log_fields(response);
    info!(
        name: DETAIL_EVENT_NAME,
        request_id = ?sent.request_id,
        request_action_id,
        actor = ?sent.actor,
        action_type = sent.action_type,
        tile = ?sent.tile,
        tsumogiri = ?sent.tsumogiri,
        response = %json,
        "action sent"
    );
}

/// server が実際に適用した副露を、送信 payload と突き合わせられるよう INFO で記録する。
pub(crate) fn log_meld_applied(actor: u8, target: u8, pai: &str, consumed: &[String]) {
    info!(name: DETAIL_EVENT_NAME, actor, target, pai = ?pai, consumed = ?consumed, "meld applied");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EndGameLogFields {
    pub placement: u8,
    pub score: i32,
}

pub(crate) fn end_game_log_fields(scores: &[i32], seat_id: Option<u8>) -> Option<EndGameLogFields> {
    if scores.len() != 4 {
        return None;
    }
    let seat = usize::from(seat_id?);
    let score = *scores.get(seat)?;
    let better = scores
        .iter()
        .enumerate()
        .filter(|&(index, &other)| other > score || (other == score && index < seat))
        .count();
    let placement = u8::try_from(better + 1).ok()?;
    Some(EndGameLogFields { placement, score })
}

pub async fn run_riichilab_client<A, P>(
    config: ClientConfig,
    agent: &mut A,
    policy: P,
    exit_condition: ClientExitCondition,
    mut output: Option<crate::session::GameOutput>,
) -> Result<(), ClientError>
where
    A: Agent,
    P: Fn(&ValidationState, &GameContext, u64, &[MjaiPossibleAction]) -> Option<MjaiAction>,
{
    info!(endpoint = %config.endpoint, "connecting");
    let mut request = config.endpoint.as_str().into_client_request()?;
    let authorization = HeaderValue::from_str(&format!("Bearer {}", config.token))
        .map_err(|_| ClientError::InvalidToken)?;
    request.headers_mut().insert(AUTHORIZATION, authorization);

    let (mut ws_stream, _) = connect_async(request).await?;
    info!("connected");

    let mut state = ValidationState::new();

    while let Some(message) = ws_stream.next().await {
        let message = match message {
            Ok(message) => message,
            Err(e) => {
                error!(error = %e, "websocket error");
                return Err(e.into());
            }
        };
        match message {
            Message::Text(text) => {
                let event = match parse_server_event(text.as_str()) {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(e) => {
                        warn!(error = %e, text = %text, "failed to parse event");
                        continue;
                    }
                };
                let finish = should_finish_after_event(exit_condition, &event);
                if let MjaiEvent::StartGame { game_uuid, .. } = &event
                    && let Some(output) = output.as_mut()
                {
                    output.start(game_uuid.as_deref());
                }
                capture_server_event(
                    output.as_mut().and_then(|output| output.capture()),
                    text.as_str(),
                );
                state.on_event(&event);
                match event {
                    MjaiEvent::StartGame { id, game_uuid } => {
                        log_start_game(id, game_uuid.as_deref(), exit_condition);
                    }
                    MjaiEvent::StartKyoku {
                        kyoku, honba, oya, ..
                    } => {
                        info!(kyoku = ?kyoku, honba = ?honba, oya = ?oya, "start_kyoku");
                    }
                    MjaiEvent::Tsumo { actor, pai } => {
                        debug!(actor, pai = %pai, "tsumo");
                    }
                    MjaiEvent::Dahai {
                        actor,
                        pai,
                        tsumogiri,
                    } => {
                        debug!(actor, pai = %pai, tsumogiri = ?tsumogiri, "dahai");
                    }
                    MjaiEvent::Chi {
                        actor,
                        target,
                        pai,
                        consumed,
                    }
                    | MjaiEvent::Pon {
                        actor,
                        target,
                        pai,
                        consumed,
                    }
                    | MjaiEvent::Daiminkan {
                        actor,
                        target,
                        pai,
                        consumed,
                    } => {
                        log_meld_applied(actor, target, &pai, &consumed);
                    }
                    MjaiEvent::Ankan { actor, consumed } => {
                        debug!(actor, consumed = ?consumed, "ankan");
                    }
                    MjaiEvent::Kakan {
                        actor,
                        pai,
                        consumed,
                    } => {
                        debug!(actor, pai = %pai, consumed = ?consumed, "kakan");
                    }
                    MjaiEvent::Reach { actor } => {
                        debug!(actor, "reach");
                    }
                    MjaiEvent::Hora { actor, target, pai } => {
                        info!(name: DETAIL_EVENT_NAME, actor, target = ?target, pai = ?pai, "hora");
                    }
                    MjaiEvent::Ryukyoku { reason } => {
                        info!(name: DETAIL_EVENT_NAME, reason = ?reason, "ryukyoku");
                    }
                    MjaiEvent::EndKyoku { .. } => {
                        info!(name: DETAIL_EVENT_NAME, "end_kyoku");
                    }
                    MjaiEvent::RequestAction {
                        request_id,
                        time,
                        possible_actions,
                        observation,
                    } => {
                        let budget = request_time_budget(time.as_ref());
                        debug!(
                            request_id,
                            possible_actions = possible_actions.len(),
                            grace_ms = ?budget.grace_ms,
                            bank_ms = ?budget.bank_ms,
                            deadline_ms = ?budget.deadline_ms,
                            "request_action received"
                        );
                        if state.seat_id().is_none() {
                            warn!("actor not set before request_action; falling back to 0");
                        }
                        let request_start = Instant::now();
                        let observation = ObservationPayload::new(observation);
                        let context = context_for_request(&observation, &state, request_id);
                        let context_ms = request_start.elapsed().as_millis() as u64;

                        let policy_start = Instant::now();
                        let response = policy(&state, &context, request_id, &possible_actions)
                            .inspect(|response| {
                                debug!(
                                    request_id,
                                    response = ?response,
                                    "policy selected response"
                                );
                            })
                            .or_else(|| {
                                build_response_for_request_with_context(
                                    state.actor_or_default(),
                                    request_id,
                                    &possible_actions,
                                    &context,
                                    agent,
                                )
                            });
                        let policy_ms = policy_start.elapsed().as_millis() as u64;

                        // 合法 response が構築できない場合は、possible_actions に無い none を
                        // 無条件送信して chombo を招くより、返信せず server default に任せる。
                        // timeout 単体は chombo ではなく server default 適用になる。
                        let Some(response) = response else {
                            error!(
                                request_id,
                                possible_actions = possible_actions.len(),
                                policy_ms,
                                "no legal response constructed; not replying to rely on server default"
                            );
                            continue;
                        };
                        let response_type = mjai_action_type(&response);

                        let serialize_start = Instant::now();
                        // String の buffer をそのまま Utf8Bytes へ move し、送信と logging は
                        // その cheap clone で共有する。payload 全体の copy も再 serialize もしない。
                        let payload = Utf8Bytes::from(serde_json::to_string(&response)?);
                        let serialize_ms = serialize_start.elapsed().as_millis() as u64;

                        debug!(
                            request_id,
                            possible_actions = possible_actions.len(),
                            response_type,
                            response = %payload,
                            "sending response"
                        );

                        let send_start = Instant::now();
                        ws_stream.send(Message::Text(payload.clone())).await?;
                        state.on_action_response(
                            possible_actions
                                .iter()
                                .any(|action| matches!(action, MjaiPossibleAction::Hora)),
                            matches!(response, MjaiAction::Hora { .. }),
                        );
                        let send_ms = send_start.elapsed().as_millis() as u64;

                        log_action_sent(&response, request_id, &payload);
                        capture_client_action(
                            output.as_mut().and_then(|output| output.capture()),
                            &payload,
                        );

                        let total_ms = request_start.elapsed().as_millis() as u64;

                        let over_deadline = budget
                            .deadline_ms
                            .is_some_and(|deadline| total_ms >= deadline);
                        let over_grace = budget.grace_ms.is_some_and(|grace| total_ms >= grace);
                        let over_fallback = budget.grace_ms.is_none()
                            && budget.deadline_ms.is_none()
                            && total_ms >= 1000;

                        if over_deadline {
                            error!(
                                request_id,
                                response_type,
                                context_ms,
                                policy_ms,
                                serialize_ms,
                                send_ms,
                                total_ms,
                                grace_ms = ?budget.grace_ms,
                                deadline_ms = ?budget.deadline_ms,
                                "request_action response exceeded deadline"
                            );
                        } else if over_grace || over_fallback {
                            warn!(
                                request_id,
                                response_type,
                                context_ms,
                                policy_ms,
                                serialize_ms,
                                send_ms,
                                total_ms,
                                grace_ms = ?budget.grace_ms,
                                deadline_ms = ?budget.deadline_ms,
                                "slow request_action response"
                            );
                            warn!(
                                target: crate::logging::SLOW_REQUEST_TARGET,
                                request_id,
                                response_type,
                                context_ms,
                                policy_ms,
                                serialize_ms,
                                send_ms,
                                total_ms,
                                grace_ms = ?budget.grace_ms,
                                deadline_ms = ?budget.deadline_ms,
                                "slow request_action response"
                            );
                        } else {
                            debug!(
                                request_id,
                                response_type,
                                context_ms,
                                policy_ms,
                                serialize_ms,
                                send_ms,
                                total_ms,
                                grace_ms = ?budget.grace_ms,
                                deadline_ms = ?budget.deadline_ms,
                                "request_action response timing"
                            );
                        }
                    }
                    MjaiEvent::ActionAck {
                        request_id,
                        status,
                        elapsed_ms,
                        bank_consumed_ms,
                        bank_ms,
                        message,
                        reason,
                        action,
                        attempted,
                        legal_types,
                    } => match status {
                        ActionAckStatus::Accepted => {
                            info!(
                                name: DETAIL_EVENT_NAME,
                                request_id,
                                status = ?status,
                                elapsed_ms = ?elapsed_ms,
                                bank_consumed_ms = ?bank_consumed_ms,
                                bank_ms = ?bank_ms,
                                "action_ack accepted"
                            );
                        }
                        ActionAckStatus::Defaulted => {
                            warn!(
                                request_id,
                                status = ?status,
                                elapsed_ms = ?elapsed_ms,
                                bank_consumed_ms = ?bank_consumed_ms,
                                bank_ms = ?bank_ms,
                                action = ?action,
                                message = ?message,
                                "action_ack defaulted; server substituted default action after timeout"
                            );
                        }
                        ActionAckStatus::Stale => {
                            warn!(
                                request_id,
                                status = ?status,
                                elapsed_ms = ?elapsed_ms,
                                bank_ms = ?bank_ms,
                                message = ?message,
                                "action_ack stale; reply was late or for an old request_id"
                            );
                        }
                        ActionAckStatus::Rejected => {
                            error!(
                                request_id,
                                status = ?status,
                                reason = ?reason,
                                message = ?message,
                                attempted = ?attempted,
                                legal_types = ?legal_types,
                                "action_ack rejected; chombo risk"
                            );
                        }
                        ActionAckStatus::Unparseable => {
                            error!(
                                request_id,
                                status = ?status,
                                reason = ?reason,
                                message = ?message,
                                "action_ack unparseable; chombo risk"
                            );
                        }
                    },
                    MjaiEvent::EndGame { scores } => {
                        match end_game_log_fields(&scores, state.seat_id()) {
                            Some(fields) => info!(
                                placement = fields.placement,
                                score = fields.score,
                                scores = ?scores,
                                "end_game"
                            ),
                            None => info!(
                                seat_id = ?state.seat_id(),
                                scores = ?scores,
                                "end_game"
                            ),
                        }
                    }
                    MjaiEvent::ValidationResult { passed, reason } => {
                        if passed {
                            info!(reason = ?reason, "validation_result: passed");
                        } else {
                            error!(reason = ?reason, "validation_result: failed");
                        }
                    }
                }
                if finish {
                    info!(exit_condition = ?exit_condition, "exit condition met; finishing client");
                    if let Err(e) = ws_stream.send(Message::Close(None)).await {
                        debug!(error = %e, "failed to send close frame");
                    }
                    break;
                }
            }
            Message::Close(frame) => {
                info!(frame = ?frame, "connection closed by server");
                break;
            }
            other => {
                debug!(message = ?other, "ignoring non-text message");
            }
        }
    }

    info!("client finished");
    if let Some(output) = &output {
        output.finish();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::temporary_tile_id_from_mjai_pai;
    use crate::observation::{fixture_base64, fixture_base64_with_discards};
    use bot_core::{
        AgentActionSource, CallDecisionReason, LegalAction, NodocchiAgent, NormalAgent,
        TsumogiriAgent,
    };
    use bot_logic::{FixedMeldCount, HistoryFuritenFacts, TileId, TileType};

    fn possible_dahai(pai: &str) -> MjaiPossibleAction {
        MjaiPossibleAction::Dahai {
            pai: pai.to_string(),
            tsumogiri: None,
        }
    }

    fn possible_pon() -> MjaiPossibleAction {
        MjaiPossibleAction::Pon {
            pai: "E".to_string(),
            consumed: vec!["E".to_string(), "E".to_string()],
        }
    }

    #[test]
    fn start_game_logs_public_replay_url_only_for_ranked_with_valid_uuid() {
        const GAME: &str = "3f2a9c1e-5b7d-4e8a-9c16-0d2f4a6b8c1e";
        let contents = crate::logging::capture_investigation_log("start-game-replay", || {
            log_start_game(0, Some(GAME), ClientExitCondition::EndGame);
            log_start_game(1, None, ClientExitCondition::EndGame);
            log_start_game(2, Some("invalid"), ClientExitCondition::EndGame);
            log_start_game(3, Some(GAME), ClientExitCondition::ValidationResult);
        });
        let lines: Vec<_> = contents.lines().collect();
        assert_eq!(lines.len(), 4, "{contents}");
        for (actor, line) in lines.iter().enumerate() {
            assert!(
                line.contains("start_game") && line.contains(&format!("actor={actor}")),
                "{line}"
            );
        }
        assert!(
            lines[0].contains(&format!("replay_url=https://riichi.dev/games/{GAME}")),
            "{contents}"
        );
        assert!(
            lines[1..].iter().all(|line| !line.contains("replay_url=")),
            "{contents}"
        );
    }

    #[test]
    fn sent_action_log_fields_extracts_dahai() {
        let action = MjaiAction::Dahai {
            actor: 1,
            pai: "4p".to_string(),
            tsumogiri: Some(false),
            request_id: Some(425),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(425));
        assert_eq!(fields.actor, Some(1));
        assert_eq!(fields.action_type, "dahai");
        assert_eq!(fields.tile, Some("4p"));
        assert_eq!(fields.tsumogiri, Some(false));
    }

    #[test]
    fn sent_action_log_fields_uses_action_request_id_not_received_id() {
        // 受信 RequestAction の id が 100 でも、送信 MjaiAction 自身の request_id(200)を返す。
        // `action sent` の主 request_id が送信 action 由来であることを保証する。
        let received_request_id: u64 = 100;
        let action = MjaiAction::Dahai {
            actor: 1,
            pai: "4p".to_string(),
            tsumogiri: Some(false),
            request_id: Some(200),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(200));
        assert_ne!(fields.request_id, Some(received_request_id));
    }

    #[test]
    fn sent_action_log_fields_extracts_reach() {
        let action = MjaiAction::Reach {
            actor: 2,
            request_id: Some(7),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(7));
        assert_eq!(fields.actor, Some(2));
        assert_eq!(fields.action_type, "reach");
        assert_eq!(fields.tile, None);
        assert_eq!(fields.tsumogiri, None);
    }

    #[test]
    fn sent_action_log_fields_extracts_hora() {
        let action = MjaiAction::Hora {
            actor: 3,
            target: Some(1),
            pai: Some("3m".to_string()),
            request_id: Some(42),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(42));
        assert_eq!(fields.actor, Some(3));
        assert_eq!(fields.action_type, "hora");
        assert_eq!(fields.tile, None);
        assert_eq!(fields.tsumogiri, None);
    }

    #[test]
    fn sent_action_log_fields_extracts_ryukyoku() {
        let action = MjaiAction::Ryukyoku {
            request_id: Some(9),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(9));
        assert_eq!(fields.actor, None);
        assert_eq!(fields.action_type, "ryukyoku");
        assert_eq!(fields.tile, None);
        assert_eq!(fields.tsumogiri, None);
    }

    #[test]
    fn sent_action_log_fields_extracts_none() {
        let action = MjaiAction::None {
            request_id: Some(11),
        };
        let fields = sent_action_log_fields(&action);
        assert_eq!(fields.request_id, Some(11));
        assert_eq!(fields.actor, None);
        assert_eq!(fields.action_type, "none");
        assert_eq!(fields.tile, None);
        assert_eq!(fields.tsumogiri, None);
    }

    #[test]
    fn context_for_request_prefers_decoded_observation() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![]));
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "1m".to_string());
        let context = context_for_request(&observation, &state, 1);
        assert_eq!(context.drawn_tile(), TileId::new(56));
    }

    #[test]
    fn context_for_request_has_hand_tiles_from_observation() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![0, 16, 104]));
        let state = ValidationState::new();
        let context = context_for_request(&observation, &state, 1);
        assert_eq!(context.drawn_tile(), TileId::new(56));
        assert_eq!(
            context.hand_tiles(),
            &[
                TileId::new(0).unwrap(),
                TileId::new(16).unwrap(),
                TileId::new(104).unwrap(),
            ]
        );
    }

    #[test]
    fn context_for_request_falls_back_to_state_when_decode_fails() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "6p".to_string());
        let context = context_for_request(&observation, &state, 2);
        assert_eq!(context.drawn_tile(), TileId::new(56));
        assert!(context.hand_tiles().is_empty());
    }

    #[test]
    fn context_for_request_without_any_source_is_default() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let state = ValidationState::new();
        let context = context_for_request(&observation, &state, 3);
        assert_eq!(context, GameContext::default());
    }

    #[test]
    fn context_for_request_uses_empty_decoded_observation_over_state() {
        let observation = ObservationPayload::new(fixture_base64(0, None, vec![]));
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "6p".to_string());
        let context = context_for_request(&observation, &state, 4);
        assert_eq!(context.drawn_tile(), None);
    }

    #[test]
    fn context_for_request_keeps_hand_tiles_without_drawn_tile() {
        let observation = ObservationPayload::new(fixture_base64(0, None, vec![0, 104]));
        let state = ValidationState::new();
        let context = context_for_request(&observation, &state, 5);
        assert_eq!(context.drawn_tile(), None);
        assert_eq!(
            context.hand_tiles(),
            &[TileId::new(0).unwrap(), TileId::new(104).unwrap()]
        );
    }

    #[test]
    fn context_for_request_carries_the_observed_reaction_source() {
        let observation = ObservationPayload::new(fixture_base64(0, None, vec![]));
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_dahai(2, "4s");

        let context = context_for_request(&observation, &state, 6);
        assert_eq!(context.reaction_source_player(), Some(2));

        state.on_tsumo(3, "?".to_string());
        let context = context_for_request(&observation, &state, 7);
        assert_eq!(context.reaction_source_player(), None);
    }

    #[test]
    fn context_for_request_carries_the_double_riichi_facts_from_the_event_stream() {
        // observation にはダブル立直かどうかの情報が無いので、event 履歴の結論をそのまま渡す。
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![]));
        let mut state = ValidationState::new();
        state.on_start_game(0);

        // 局の開始を観測するまでは第一巡かどうかを判別できない。
        assert_eq!(
            context_for_request(&observation, &state, 9).double_riichi(),
            bot_core::DoubleRiichiFacts::default()
        );

        state.on_start_kyoku();
        state.on_tsumo(0, "6p".to_string());
        assert_eq!(
            context_for_request(&observation, &state, 10).double_riichi(),
            bot_core::DoubleRiichiFacts {
                eligible: Some(true),
                declared: None,
            }
        );

        state.on_reach(0);
        state.on_dahai(0, "1m");
        assert_eq!(
            context_for_request(&observation, &state, 11).double_riichi(),
            bot_core::DoubleRiichiFacts {
                eligible: Some(false),
                declared: Some(true),
            }
        );
    }

    fn state_after_two_reaches() -> ValidationState {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_reach(1);
        state.on_dahai(1, "3p");
        state.on_reach(2);
        state.on_dahai(2, "4s");
        state
    }

    #[test]
    fn context_for_request_carries_post_reach_passed_tiles_from_the_event_stream() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![]));
        let state = state_after_two_reaches();
        let context = context_for_request(&observation, &state, 6);
        let four_sou = TileType::from_mjai_type_str("4s").unwrap();
        assert!(context.is_post_reach_passed(four_sou, 1));
        assert!(!context.is_post_reach_passed(four_sou, 2));
    }

    #[test]
    fn context_for_request_carries_post_reach_passed_tiles_when_decode_fails() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let state = state_after_two_reaches();
        let context = context_for_request(&observation, &state, 7);
        let four_sou = TileType::from_mjai_type_str("4s").unwrap();
        assert!(context.is_post_reach_passed(four_sou, 1));
    }

    #[test]
    fn context_for_request_carries_confirmed_temporary_passed_tiles() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_dahai(1, "9m");
        state.on_tsumo(0, "8s".to_string());

        let context = context_for_request(&observation, &state, 8);
        let nine_man = TileType::from_mjai_type_str("9m").unwrap();
        assert!(context.is_temporary_passed(nine_man, 3));
        assert!(!context.is_temporary_passed(nine_man, 0));
    }

    #[test]
    fn context_for_request_carries_a_confirmed_kakan_tile() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_kakan(2, "5m");
        state.on_tsumo(2, "?".to_string());

        let context = context_for_request(&observation, &state, 8);
        let five_man = TileType::from_mjai_type_str("5m").unwrap();
        assert!(context.is_temporary_passed(five_man, 1));
        assert!(!context.is_temporary_passed(five_man, 2));
    }

    #[test]
    fn context_for_request_carries_confirmed_same_hand_passed_tiles() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_dahai_with_tsumogiri(1, "9m", Some(false));
        state.on_tsumo(3, "?".to_string());

        let context = context_for_request(&observation, &state, 8);
        let nine_man = TileType::from_mjai_type_str("9m").unwrap();
        assert!(context.is_same_hand_passed(nine_man, 3));
        assert!(!context.is_temporary_passed(nine_man, 3));
    }

    #[test]
    fn context_for_request_keeps_unavailable_temporary_history_unknown() {
        let observation = ObservationPayload::new("not-valid-base64!!");
        let mut state = ValidationState::new();
        state.on_start_game(0);
        let context = context_for_request(&observation, &state, 8);
        assert_eq!(context.temporary_passed_tiles(), None);
        assert_eq!(context.same_hand_passed_tiles(), None);
    }

    #[test]
    fn context_for_request_has_no_post_reach_passed_tiles_before_any_reach() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![]));
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_dahai(2, "4s");
        let context = context_for_request(&observation, &state, 8);
        assert!(context.post_reach_passed_tiles().iter().all(Vec::is_empty));
    }

    #[test]
    fn context_for_request_carries_history_furiten_from_event_state() {
        let observation = ObservationPayload::new("not base64".to_string());
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_start_kyoku();
        state.on_action_response(true, false);
        let context = context_for_request(&observation, &state, 9);
        assert_eq!(context.history_furiten().same_turn, Some(true));
        assert_eq!(context.history_furiten().riichi_missed_win, Some(false));
    }

    #[test]
    fn prefers_hora_response() {
        let possible_actions = vec![
            MjaiPossibleAction::Dahai {
                pai: "1m".to_string(),
                tsumogiri: None,
            },
            MjaiPossibleAction::Hora,
            MjaiPossibleAction::None,
        ];
        let mut agent = NormalAgent;
        let observation = ObservationPayload::new("dummy-base64");
        let response =
            build_response_for_request(1, 42, &possible_actions, &observation, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::Hora {
                actor: 1,
                target: None,
                pai: None,
                request_id: Some(42),
            })
        );
    }

    #[test]
    fn dahai_only_returns_dahai_response() {
        let possible_actions = vec![MjaiPossibleAction::Dahai {
            pai: "5mr".to_string(),
            tsumogiri: None,
        }];
        let mut agent = NormalAgent;
        let observation = ObservationPayload::new("dummy-base64");
        let response =
            build_response_for_request(0, 43, &possible_actions, &observation, &mut agent).unwrap();
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"type":"dahai","actor":0,"pai":"5mr","request_id":43}"#
        );
    }

    #[test]
    fn echoes_request_id() {
        let possible_actions = vec![MjaiPossibleAction::None];
        let mut agent = NormalAgent;
        let observation = ObservationPayload::new("dummy-base64");
        let response =
            build_response_for_request(0, 7, &possible_actions, &observation, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::None {
                request_id: Some(7)
            })
        );
    }

    #[test]
    fn sets_actor_from_argument() {
        let possible_actions = vec![MjaiPossibleAction::Reach];
        let mut agent = NormalAgent;
        let observation = ObservationPayload::new("dummy-base64");
        let response =
            build_response_for_request(3, 1, &possible_actions, &observation, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::Reach {
                actor: 3,
                request_id: Some(1),
            })
        );
    }

    #[test]
    fn empty_possible_actions_do_not_construct_a_response() {
        // possible_actions が空だと合法 response は構築できない。
        // possible_actions に無い none を無条件送信せず、None を返して返信しない。
        let mut agent = NormalAgent;
        let observation = ObservationPayload::new("dummy-base64");
        let response = build_response_for_request(0, 9, &[], &observation, &mut agent);
        assert_eq!(response, None);
    }

    #[test]
    fn uses_observation_context_for_tsumogiri() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![]));
        let possible_actions = vec![possible_dahai("1m"), possible_dahai("6p")];
        let mut agent = TsumogiriAgent;
        let response =
            build_response_for_request(0, 90, &possible_actions, &observation, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::Dahai {
                actor: 0,
                pai: "6p".to_string(),
                tsumogiri: Some(true),
                request_id: Some(90),
            })
        );
    }

    #[test]
    fn builds_dahai_with_hand_tiles_from_observation() {
        let observation = ObservationPayload::new(fixture_base64(0, Some(59), vec![0, 16, 104]));
        let possible_actions = vec![possible_dahai("1m"), possible_dahai("6p")];
        let mut agent = NodocchiAgent;
        let response =
            build_response_for_request(0, 91, &possible_actions, &observation, &mut agent);
        assert!(matches!(response, Some(MjaiAction::Dahai { .. })));
    }

    #[test]
    fn with_context_uses_passed_context() {
        let context = GameContext::with_drawn_tile(TileId::new(56).unwrap());
        let possible_actions = vec![possible_dahai("1m"), possible_dahai("6p")];
        let mut agent = TsumogiriAgent;
        let response =
            build_response_for_request_with_context(1, 92, &possible_actions, &context, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::Dahai {
                actor: 1,
                pai: "6p".to_string(),
                tsumogiri: Some(true),
                request_id: Some(92),
            })
        );
    }

    #[test]
    fn end_game_log_fields_uses_score_descending_placement() {
        let scores = vec![31200, 27400, 21800, 19600];
        assert_eq!(
            end_game_log_fields(&scores, Some(2)),
            Some(EndGameLogFields {
                placement: 3,
                score: 21800,
            })
        );
        assert_eq!(
            end_game_log_fields(&scores, Some(0)),
            Some(EndGameLogFields {
                placement: 1,
                score: 31200,
            })
        );
        assert_eq!(
            end_game_log_fields(&scores, Some(3)),
            Some(EndGameLogFields {
                placement: 4,
                score: 19600,
            })
        );
    }

    #[test]
    fn end_game_log_fields_breaks_ties_by_player_index() {
        let scores = vec![25000, 30000, 25000, 20000];
        assert_eq!(
            end_game_log_fields(&scores, Some(0)),
            Some(EndGameLogFields {
                placement: 2,
                score: 25000,
            })
        );
        assert_eq!(
            end_game_log_fields(&scores, Some(2)),
            Some(EndGameLogFields {
                placement: 3,
                score: 25000,
            })
        );
    }

    #[test]
    fn end_game_log_fields_is_none_for_unknown_seat_or_missing_scores() {
        let scores = vec![31200, 27400, 21800, 19600];
        assert_eq!(end_game_log_fields(&scores, None), None);
        assert_eq!(end_game_log_fields(&[], Some(0)), None);
        assert_eq!(end_game_log_fields(&scores, Some(4)), None);
    }

    #[test]
    fn end_game_log_fields_is_none_unless_scores_has_four_players() {
        assert_eq!(end_game_log_fields(&[], Some(0)), None);
        assert_eq!(end_game_log_fields(&[31200, 27400, 21800], Some(0)), None);
        assert_eq!(
            end_game_log_fields(&[31200, 27400, 21800, 19600, 19600], Some(0)),
            None
        );
    }

    #[test]
    fn ranked_finishes_after_end_game() {
        let event = MjaiEvent::EndGame { scores: vec![] };
        assert!(should_finish_after_event(
            ClientExitCondition::EndGame,
            &event
        ));
    }

    #[test]
    fn validate_does_not_finish_after_end_game() {
        let event = MjaiEvent::EndGame {
            scores: vec![35000, 25000, 20000, 20000],
        };
        assert!(!should_finish_after_event(
            ClientExitCondition::ValidationResult,
            &event
        ));
    }

    #[test]
    fn validate_finishes_after_validation_result() {
        let event = MjaiEvent::ValidationResult {
            passed: true,
            reason: None,
        };
        assert!(should_finish_after_event(
            ClientExitCondition::ValidationResult,
            &event
        ));
    }

    #[test]
    fn ranked_does_not_finish_after_validation_result() {
        let event = MjaiEvent::ValidationResult {
            passed: false,
            reason: Some("disconnected".to_string()),
        };
        assert!(!should_finish_after_event(
            ClientExitCondition::EndGame,
            &event
        ));
    }

    #[test]
    fn other_events_never_finish() {
        let event = MjaiEvent::EndKyoku {
            raw: serde_json::json!({"type": "end_kyoku"}),
        };
        assert!(!should_finish_after_event(
            ClientExitCondition::EndGame,
            &event
        ));
        assert!(!should_finish_after_event(
            ClientExitCondition::ValidationResult,
            &event
        ));
    }

    #[test]
    fn with_context_returns_none_when_chosen_action_is_not_possible() {
        let possible_actions = vec![possible_pon()];
        let mut agent = TsumogiriAgent;
        let response = build_response_for_request_with_context(
            0,
            93,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(response, None);
    }

    // fallback safety 検証用に、意図的に副露・カンを選ぶテスト専用 Agent。
    // 実運用 Agent の選択方針は変えない。
    struct ClaimingAgent;

    impl Agent for ClaimingAgent {
        fn act(&mut self, _ctx: &GameContext, legal_actions: &[LegalAction]) -> LegalAction {
            legal_actions
                .iter()
                .find(|a| {
                    matches!(
                        a,
                        LegalAction::Chi { .. }
                            | LegalAction::Pon { .. }
                            | LegalAction::Daiminkan { .. }
                            | LegalAction::Ankan { .. }
                            | LegalAction::Kakan { .. }
                    )
                })
                .cloned()
                .unwrap_or(LegalAction::None)
        }
    }

    // possible_actions に無い Pon を選ぶ、fallback 経路検証用のテスト専用 Agent。
    struct MismatchedPonAgent;

    impl Agent for MismatchedPonAgent {
        fn act(&mut self, _ctx: &GameContext, _legal_actions: &[LegalAction]) -> LegalAction {
            LegalAction::Pon {
                tile: TileId::new(104).unwrap(),
                consumed: vec![TileId::new(104).unwrap(), TileId::new(104).unwrap()],
            }
        }
    }

    fn possible_kakan() -> MjaiPossibleAction {
        MjaiPossibleAction::Kakan {
            pai: "P".to_string(),
            consumed: vec!["P".to_string(), "P".to_string(), "P".to_string()],
        }
    }

    fn possible_chi() -> MjaiPossibleAction {
        MjaiPossibleAction::Chi {
            pai: "3m".to_string(),
            consumed: vec!["1m".to_string(), "2m".to_string()],
        }
    }

    fn possible_daiminkan() -> MjaiPossibleAction {
        MjaiPossibleAction::Daiminkan {
            pai: "E".to_string(),
            consumed: vec!["E".to_string(), "E".to_string(), "E".to_string()],
        }
    }

    #[test]
    fn chi_choice_builds_chi_via_checked_conversion() {
        let possible_actions = vec![possible_chi(), MjaiPossibleAction::None];
        let mut agent = ClaimingAgent;
        let response = build_response_for_request_with_context(
            0,
            94,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::Chi {
                actor: 0,
                pai: "3m".to_string(),
                consumed: vec!["1m".to_string(), "2m".to_string()],
                request_id: Some(94),
            })
        );
        assert_eq!(
            serde_json::to_string(&response.unwrap()).unwrap(),
            r#"{"type":"chi","actor":0,"pai":"3m","consumed":["1m","2m"],"request_id":94}"#
        );
    }

    #[test]
    fn pon_choice_builds_pon_via_checked_conversion() {
        let possible_actions = vec![possible_pon(), MjaiPossibleAction::None];
        let mut agent = ClaimingAgent;
        let response = build_response_for_request_with_context(
            1,
            95,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::Pon {
                actor: 1,
                pai: "E".to_string(),
                consumed: vec!["E".to_string(), "E".to_string()],
                request_id: Some(95),
            })
        );
        assert_eq!(
            serde_json::to_string(&response.unwrap()).unwrap(),
            r#"{"type":"pon","actor":1,"pai":"E","consumed":["E","E"],"request_id":95}"#
        );
    }

    #[test]
    fn daiminkan_choice_builds_daiminkan_via_checked_conversion() {
        let possible_actions = vec![possible_daiminkan(), MjaiPossibleAction::None];
        let mut agent = ClaimingAgent;
        let response = build_response_for_request_with_context(
            2,
            96,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::Daiminkan {
                actor: 2,
                pai: "E".to_string(),
                consumed: vec!["E".to_string(), "E".to_string(), "E".to_string()],
                request_id: Some(96),
            })
        );
        assert_eq!(
            serde_json::to_string(&response.unwrap()).unwrap(),
            r#"{"type":"daiminkan","actor":2,"pai":"E","consumed":["E","E","E"],"request_id":96}"#
        );
    }

    #[test]
    fn mismatched_pon_choice_falls_back_to_none_when_none_is_possible() {
        // possible_actions に一致する Pon が無ければ checked conversion は失敗し、
        // None が possible なら none fallback になる。
        let possible_actions = vec![possible_pon(), MjaiPossibleAction::None];
        let mut agent = MismatchedPonAgent;
        let response = build_response_for_request_with_context(
            0,
            97,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::None {
                request_id: Some(97),
            })
        );
    }

    #[test]
    fn mismatched_pon_choice_does_not_return_none_without_possible_none() {
        // possible_actions に None が無い場合、無条件 none は返さない。
        let possible_actions = vec![possible_pon()];
        let mut agent = MismatchedPonAgent;
        let response = build_response_for_request_with_context(
            0,
            98,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(response, None);
    }

    // 同じ pai に複数の chi 候補があるとき、指定した consumed の候補だけを選ぶテスト専用 Agent。
    struct FixedChiAgent {
        tile: TileId,
        consumed: Vec<TileId>,
    }

    impl Agent for FixedChiAgent {
        fn act(&mut self, _ctx: &GameContext, legal_actions: &[LegalAction]) -> LegalAction {
            legal_actions
                .iter()
                .find(|a| {
                    matches!(
                        a,
                        LegalAction::Chi { tile, consumed }
                            if *tile == self.tile && *consumed == self.consumed
                    )
                })
                .cloned()
                .unwrap_or(LegalAction::None)
        }
    }

    fn possible_chi_pai(pai: &str, consumed: [&str; 2]) -> MjaiPossibleAction {
        MjaiPossibleAction::Chi {
            pai: pai.to_string(),
            consumed: consumed.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn tile_of(pai: &str) -> TileId {
        temporary_tile_id_from_mjai_pai(pai).unwrap()
    }

    fn chi_7p_possible_actions() -> Vec<MjaiPossibleAction> {
        vec![
            possible_chi_pai("7p", ["5p", "6p"]),
            possible_chi_pai("7p", ["6p", "8p"]),
            MjaiPossibleAction::None,
        ]
    }

    fn chi_7p_response(consumed: [&str; 2]) -> MjaiAction {
        let mut agent = FixedChiAgent {
            tile: tile_of("7p"),
            consumed: consumed.iter().map(|pai| tile_of(pai)).collect(),
        };
        build_response_for_request_with_context(
            1,
            131,
            &chi_7p_possible_actions(),
            &GameContext::default(),
            &mut agent,
        )
        .expect("chi response should be built")
    }

    #[test]
    fn chi_sends_the_selected_consumed_when_the_same_pai_has_multiple_candidates() {
        // 実戦症状の再現: 7p を 5p6p でも 6p8p でも鳴ける状況で 6p8p を選んだ場合、
        // 送信 payload の consumed が 6p8p のままであることを固定する。
        let response = chi_7p_response(["6p", "8p"]);
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"type":"chi","actor":1,"pai":"7p","consumed":["6p","8p"],"request_id":131}"#
        );
    }

    #[test]
    fn chi_does_not_send_another_candidate_consumed_for_the_same_pai() {
        let six_eight = chi_7p_response(["6p", "8p"]);
        let five_six = chi_7p_response(["5p", "6p"]);
        let MjaiAction::Chi { consumed, .. } = &six_eight else {
            panic!("expected chi response: {six_eight:?}");
        };
        assert_eq!(consumed, &["6p".to_string(), "8p".to_string()]);
        assert_ne!(six_eight, five_six);
        assert_eq!(
            serde_json::to_string(&five_six).unwrap(),
            r#"{"type":"chi","actor":1,"pai":"7p","consumed":["5p","6p"],"request_id":131}"#
        );
    }

    #[test]
    fn action_sent_records_the_exact_json_sent_over_the_websocket() {
        // production と同じ ownership: serialize した String を Utf8Bytes へ move し、
        // 送信 message と log は同じ buffer を cheap clone で共有する。
        let response = chi_7p_response(["6p", "8p"]);
        let payload = Utf8Bytes::from(serde_json::to_string(&response).unwrap());
        let message = Message::Text(payload.clone());
        let contents = crate::logging::capture_investigation_log("action-sent-response", || {
            log_action_sent(&response, 131, &payload);
        });

        let sent = message.into_text().expect("text message");
        assert_eq!(sent.as_str(), payload.as_str());
        assert_eq!(sent.as_ptr(), payload.as_ptr());
        assert!(contents.contains("action sent"), "{contents}");
        assert!(contents.contains(&format!("response={sent}")), "{contents}");
        assert!(
            contents.contains(r#"response={"type":"chi","actor":1,"pai":"7p","consumed":["6p","8p"],"request_id":131}"#),
            "{contents}"
        );
    }

    #[test]
    fn action_sent_keeps_the_existing_fields() {
        let response = MjaiAction::Dahai {
            actor: 1,
            pai: "4p".to_string(),
            tsumogiri: Some(false),
            request_id: Some(200),
        };
        let payload = Utf8Bytes::from(serde_json::to_string(&response).unwrap());
        let contents = crate::logging::capture_investigation_log("action-sent-fields", || {
            log_action_sent(&response, 131, &payload);
        });

        for field in [
            "request_id=Some(200)",
            "request_action_id=131",
            "actor=Some(1)",
            "action_type=\"dahai\"",
            "tile=Some(\"4p\")",
            "tsumogiri=Some(false)",
            &format!("response={payload}"),
        ] {
            assert!(contents.contains(field), "{field}: {contents}");
        }
    }

    #[test]
    fn meld_applied_records_pai_and_consumed_from_the_server_event() {
        let contents = crate::logging::capture_investigation_log("meld-applied", || {
            log_meld_applied(1, 0, "7p", &["5p".to_string(), "6p".to_string()]);
        });

        assert!(contents.contains("meld applied"), "{contents}");
        assert!(contents.contains("actor=1"), "{contents}");
        assert!(contents.contains("target=0"), "{contents}");
        assert!(contents.contains(r#"pai="7p""#), "{contents}");
        assert!(contents.contains(r#"consumed=["5p", "6p"]"#), "{contents}");
    }

    #[test]
    fn nodocchi_agent_still_passes_on_claims() {
        // 送信できるようになっても、NodocchiAgent の鳴き判断は変えない。
        for claim in [possible_chi(), possible_pon(), possible_daiminkan()] {
            let possible_actions = vec![claim.clone(), MjaiPossibleAction::None];
            let mut agent = NodocchiAgent;
            let response = build_response_for_request_with_context(
                0,
                99,
                &possible_actions,
                &GameContext::default(),
                &mut agent,
            );
            assert_eq!(
                response,
                Some(MjaiAction::None {
                    request_id: Some(99),
                }),
                "claim: {claim:?}"
            );
        }
    }

    #[test]
    fn nodocchi_agent_still_prefers_hora_over_claims() {
        let possible_actions = vec![
            MjaiPossibleAction::Hora,
            possible_pon(),
            MjaiPossibleAction::None,
        ];
        let mut agent = NodocchiAgent;
        let response = build_response_for_request_with_context(
            0,
            100,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::Hora {
                actor: 0,
                target: None,
                pai: None,
                request_id: Some(100),
            })
        );
    }

    #[test]
    fn kakan_choice_builds_kakan_via_checked_conversion() {
        // 対応する possible_actions があれば checked conversion で kakan response になる。
        let possible_actions = vec![possible_kakan()];
        let mut agent = ClaimingAgent;
        let response = build_response_for_request_with_context(
            2,
            96,
            &possible_actions,
            &GameContext::default(),
            &mut agent,
        );
        assert_eq!(
            response,
            Some(MjaiAction::Kakan {
                actor: 2,
                pai: "P".to_string(),
                consumed: vec!["P".to_string(), "P".to_string(), "P".to_string()],
                request_id: Some(96),
            })
        );
    }

    const PON_OBSERVATION_HAND: [u8; 13] = [0, 4, 8, 12, 17, 20, 53, 54, 96, 100, 120, 124, 125];

    const PON_DISCARDED_TILE: u8 = 126;

    fn pon_reaction_observation() -> ObservationPayload {
        let mut discards: [Vec<u8>; 4] = Default::default();
        discards[1] = vec![PON_DISCARDED_TILE];
        ObservationPayload::new(fixture_base64_with_discards(
            0,
            None,
            PON_OBSERVATION_HAND.to_vec(),
            vec![],
            discards,
        ))
    }

    // 鳴き判断はロン可否が確定していることを求めるので、production の game_context_from_request と
    // 同じく state が持つ履歴依存フリテンを渡した context を使う。observation だけでは履歴が
    // 分からず unknown のままになる。
    fn pon_reaction_context() -> GameContext {
        let decoded = pon_reaction_observation().decode_4p().unwrap();
        game_context_from_decoded_observation(&decoded).with_history_furiten_facts(
            HistoryFuritenFacts {
                same_turn: Some(false),
                riichi_missed_win: Some(false),
            },
        )
    }

    fn pon_reaction_possible_actions() -> Vec<MjaiPossibleAction> {
        vec![
            MjaiPossibleAction::Pon {
                pai: "P".to_string(),
                consumed: vec!["P".to_string(), "P".to_string()],
            },
            MjaiPossibleAction::None,
        ]
    }

    #[test]
    fn pon_reaction_observation_decodes_to_the_expected_hand() {
        let decoded = pon_reaction_observation().decode_4p().unwrap();
        assert_eq!(
            decoded
                .hand_tiles
                .iter()
                .map(|tile| tile.to_mjai_string())
                .collect::<Vec<_>>(),
            [
                "1m", "2m", "3m", "4m", "5m", "6m", "5p", "5p", "7s", "8s", "N", "P", "P"
            ]
        );
        assert_eq!(decoded.player_id, 0);
        assert_eq!(decoded.drawn_tile, None);
        assert_eq!(decoded.reached, [false; 4]);
        assert!(decoded.melds.iter().all(|melds| melds.is_empty()));
    }

    #[test]
    fn pon_consumed_tiles_match_the_observation_hand_tiles() {
        // possible_actions の mjai 牌文字列と Observation の raw 物理牌 ID は、非赤牌なら
        // 同じ牌種代表の temporary TileId へ正規化される。手牌の P 2枚と consumed の P 2枚が
        // 物理牌 ID として対応するため、NodocchiAgent の consumed 除去が InvalidConsumed に
        // ならずに Pon まで到達する。
        let decoded = pon_reaction_observation().decode_4p().unwrap();
        let legal_actions = possible_actions_to_legal_actions(&pon_reaction_possible_actions());
        let Some(LegalAction::Pon { tile, consumed }) = legal_actions.first() else {
            panic!("expected pon legal action");
        };

        assert_eq!(Some(*tile), temporary_tile_id_from_mjai_pai("P"));
        assert_eq!(consumed, &[*tile, *tile]);
        assert_eq!(
            decoded
                .hand_tiles
                .iter()
                .filter(|&held| held == tile)
                .count(),
            2
        );
        assert_eq!(legal_actions.last(), Some(&LegalAction::None));
    }

    #[test]
    fn nodocchi_agent_pons_value_honor_through_the_observation_path() {
        let context = pon_reaction_context();
        let possible_actions = pon_reaction_possible_actions();
        let mut agent = NodocchiAgent;
        let response = build_response_for_request_with_context(
            0,
            116,
            &possible_actions,
            &context,
            &mut agent,
        )
        .expect("pon response");

        assert_eq!(
            response,
            MjaiAction::Pon {
                actor: 0,
                pai: "P".to_string(),
                consumed: vec!["P".to_string(), "P".to_string()],
                request_id: Some(116),
            }
        );
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"type":"pon","actor":0,"pai":"P","consumed":["P","P"],"request_id":116}"#
        );
    }

    #[test]
    fn pon_through_the_observation_path_keeps_the_bot_core_call_judgement() {
        let context = pon_reaction_context();
        let legal_actions = possible_actions_to_legal_actions(&pon_reaction_possible_actions());

        assert_eq!(context.drawn_tile(), None);
        assert_eq!(context.own_fixed_meld_count(), Some(FixedMeldCount::NONE));
        assert!(!context.any_opponent_reached());

        let diagnostic = NodocchiAgent::diagnose(&context, &legal_actions);
        assert_eq!(diagnostic.selected_action, legal_actions[0]);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Call);

        let call = diagnostic.call.as_ref().unwrap();
        assert_eq!(call.reason, CallDecisionReason::EligibleTenpai);
        assert_eq!(call.candidates.len(), 1);

        let candidate = &call.candidates[0];
        assert_eq!(candidate.current_shanten, Some(1));
        assert_eq!(candidate.post_call_shanten(), Some(0));
        assert_eq!(candidate.post_call_acceptance_total_remaining(), Some(8));
        assert_eq!(candidate.post_call_acceptance_type_count(), Some(2));
        assert_eq!(candidate.can_ron(), Some(true));
        assert_eq!(candidate.live_waits_have_yaku(), Some(true));

        let evaluation = candidate.post_call_discard.as_ref().unwrap();
        assert_eq!(evaluation.discard.to_mjai_string(), "N");
        assert_eq!(
            evaluation
                .acceptance_after_discard
                .tiles
                .iter()
                .map(|entry| (entry.tile.to_mjai_string(), entry.remaining))
                .collect::<Vec<_>>(),
            [("6s".to_string(), 4), ("9s".to_string(), 4)]
        );
    }

    mod capture_session {
        use super::*;
        use crate::capture::{self, CaptureDirection, CaptureRecord, CapturedRequestAction};
        use bot_core::NodocchiAgent;

        const CAPTURED_HAND: [u8; 13] = [0, 4, 8, 12, 17, 20, 53, 54, 96, 100, 120, 124, 125];

        const CAPTURED_DRAWN_TILE: u8 = 59;

        const CAPTURED_DAHAI: [&str; 12] = [
            "1m", "2m", "3m", "4m", "5m", "6m", "5p", "6p", "7s", "8s", "N", "P",
        ];

        fn captured_observation() -> String {
            fixture_base64(0, Some(CAPTURED_DRAWN_TILE), CAPTURED_HAND.to_vec())
        }

        fn request_action_text(request_id: u64, observation: &str) -> String {
            let possible_actions = CAPTURED_DAHAI
                .iter()
                .map(|pai| format!(r#"{{"type":"dahai","pai":"{pai}","tsumogiri":false}}"#))
                .collect::<Vec<_>>()
                .join(",");
            format!(
                r#"{{"type":"request_action","request_id":{request_id},"possible_actions":[{possible_actions}],"observation":"{observation}"}}"#
            )
        }

        fn captured_request_action(text: &str) -> CapturedRequestAction {
            CaptureRecord::from_json_line(
                &capture::record_line(CaptureDirection::Server, text).unwrap(),
            )
            .unwrap()
            .request_action()
            .unwrap()
            .unwrap()
        }

        fn temp_capture_path(name: &str) -> std::path::PathBuf {
            std::env::temp_dir().join(format!(
                "riichilab-client-client-capture-{name}-{}.jsonl",
                std::process::id()
            ))
        }

        fn response_for(text: &str) -> Option<MjaiAction> {
            let MjaiEvent::RequestAction {
                request_id,
                possible_actions,
                observation,
                ..
            } = parse_server_event(text).unwrap().unwrap()
            else {
                panic!("expected a request_action");
            };
            build_response_for_request(
                0,
                request_id,
                &possible_actions,
                &ObservationPayload::new(observation),
                &mut NodocchiAgent,
            )
        }

        /// production の送信経路と同じ ownership で payload を作り、送信 message と capture が
        /// 同じ buffer を共有することを確かめたうえで capture 済みの record を返す。
        fn capture_sent_action(
            name: &str,
            response: &MjaiAction,
        ) -> (String, String, CaptureRecord) {
            let path = temp_capture_path(name);
            let _ = std::fs::remove_file(&path);

            let payload = Utf8Bytes::from(serde_json::to_string(response).unwrap());
            let message = Message::Text(payload.clone());

            let (mut capture, guard) = capture::init(&path).unwrap();
            capture_client_action(Some(&mut capture), &payload);
            drop(capture);
            drop(guard);

            let contents = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);

            let sent = message.into_text().expect("text message");
            assert_eq!(sent.as_str(), payload.as_str());
            assert_eq!(sent.as_ptr(), payload.as_ptr());

            let line = contents.lines().next().expect("one capture record");
            let record = CaptureRecord::from_json_line(line).unwrap();
            assert_eq!(record.direction(), CaptureDirection::Client);
            (sent.as_str().to_string(), line.to_string(), record)
        }

        #[test]
        fn capture_does_not_change_the_sent_action() {
            let path = temp_capture_path("same-action");
            let _ = std::fs::remove_file(&path);
            let text = request_action_text(300, &captured_observation());

            let (mut capture, guard) = capture::init(&path).unwrap();
            capture_server_event(Some(&mut capture), &text);
            let with_capture = response_for(&text);
            drop(capture);
            drop(guard);

            capture_server_event(None, &text);
            let without_capture = response_for(&text);

            let contents = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);

            assert!(with_capture.is_some());
            assert_eq!(with_capture, without_capture);
            assert_eq!(contents.lines().count(), 1);
        }

        #[test]
        fn the_captured_client_action_is_the_websocket_payload_itself() {
            let response = chi_7p_response(["6p", "8p"]);
            let (sent, line, record) = capture_sent_action("client-payload", &response);

            // 再 serialize ではなく送信 payload の文字列そのものを event に載せる。
            assert_eq!(
                line,
                format!(r#"{{"version":1,"direction":"client","event":{sent}}}"#)
            );
            assert_eq!(
                record.event(),
                &serde_json::from_str::<serde_json::Value>(&sent).unwrap()
            );
        }

        #[test]
        fn the_captured_meld_keeps_the_sent_pai_and_consumed() {
            let response = chi_7p_response(["6p", "8p"]);
            let (sent, _, record) = capture_sent_action("client-chi", &response);
            assert_eq!(
                sent,
                r#"{"type":"chi","actor":1,"pai":"7p","consumed":["6p","8p"],"request_id":131}"#
            );
            assert_eq!(record.event_type(), Some("chi"));
            assert_eq!(record.event()["pai"], serde_json::json!("7p"));
            assert_eq!(record.event()["consumed"], serde_json::json!(["6p", "8p"]));

            let pon = MjaiAction::Pon {
                actor: 2,
                pai: "5p".to_string(),
                consumed: vec!["5p".to_string(), "5pr".to_string()],
                request_id: Some(132),
            };
            let (sent, _, record) = capture_sent_action("client-pon", &pon);
            assert_eq!(
                sent,
                r#"{"type":"pon","actor":2,"pai":"5p","consumed":["5p","5pr"],"request_id":132}"#
            );
            assert_eq!(record.event_type(), Some("pon"));
            assert_eq!(record.event()["pai"], serde_json::json!("5p"));
            assert_eq!(record.event()["consumed"], serde_json::json!(["5p", "5pr"]));
        }

        #[test]
        fn the_captured_client_action_keeps_the_sent_request_id() {
            let response = MjaiAction::Reach {
                actor: 1,
                request_id: Some(133),
            };
            let (sent, _, record) = capture_sent_action("client-request-id", &response);

            assert_eq!(sent, r#"{"type":"reach","actor":1,"request_id":133}"#);
            assert_eq!(record.event()["request_id"], serde_json::json!(133));
            assert_eq!(
                sent_action_log_fields(&response).request_id,
                record.event()["request_id"].as_u64()
            );
        }

        #[test]
        fn a_request_action_and_the_answering_client_action_share_the_request_id() {
            let path = temp_capture_path("session-order");
            let _ = std::fs::remove_file(&path);
            let text = request_action_text(303, &captured_observation());
            let response = response_for(&text).unwrap();
            let payload = Utf8Bytes::from(serde_json::to_string(&response).unwrap());

            let (mut capture, guard) = capture::init(&path).unwrap();
            capture_server_event(Some(&mut capture), &text);
            capture_client_action(Some(&mut capture), &payload);
            capture_server_event(
                Some(&mut capture),
                r#"{"type":"action_ack","request_id":303,"status":"accepted"}"#,
            );
            drop(capture);
            drop(guard);

            let contents = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);

            let records: Vec<CaptureRecord> = contents
                .lines()
                .map(|line| CaptureRecord::from_json_line(line).unwrap())
                .collect();
            assert_eq!(
                records
                    .iter()
                    .map(|record| (record.direction(), record.event_type().unwrap()))
                    .collect::<Vec<_>>(),
                [
                    (CaptureDirection::Server, "request_action"),
                    (CaptureDirection::Client, "dahai"),
                    (CaptureDirection::Server, "action_ack"),
                ]
            );
            assert_eq!(records[1].event()["request_id"], serde_json::json!(303));
            assert_eq!(
                records
                    .iter()
                    .filter_map(|record| record.request_action().unwrap())
                    .map(|request| request.request_id)
                    .collect::<Vec<_>>(),
                [303]
            );
        }

        #[test]
        fn captured_record_reproduces_the_client_context_and_legal_actions() {
            let observation = captured_observation();
            let text = request_action_text(301, &observation);
            let record = captured_request_action(&text);

            let MjaiEvent::RequestAction {
                possible_actions, ..
            } = parse_server_event(&text).unwrap().unwrap()
            else {
                panic!("expected a request_action");
            };

            let payload = ObservationPayload::new(observation);
            let decoded = payload.decode_4p().unwrap();
            assert_eq!(
                record.game_context().unwrap(),
                game_context_from_decoded_observation(&decoded)
            );
            assert_eq!(
                record.legal_actions(),
                possible_actions_to_legal_actions(&possible_actions)
            );
        }

        #[test]
        fn act_diagnose_and_the_sent_action_agree_for_a_captured_record() {
            let text = request_action_text(302, &captured_observation());
            let record = captured_request_action(&text);
            let context = record.game_context().unwrap();
            let legal_actions = record.legal_actions();

            let acted = NodocchiAgent.act(&context, &legal_actions);
            let diagnosed = NodocchiAgent::diagnose(&context, &legal_actions);
            assert_eq!(diagnosed.selected_action, acted);

            let response = response_for(&text).unwrap();
            assert_eq!(
                Some(response),
                checked_legal_action_to_mjai_action(
                    &diagnosed.selected_action,
                    0,
                    record.request_id,
                    &record.possible_actions,
                    &context,
                )
            );
        }
    }

    #[test]
    fn mismatched_pon_choice_falls_back_to_dahai_when_none_absent() {
        // None が無く Dahai が possible なら、fallback は dahai (ツモ切り一致で tsumogiri: true)。
        let possible_actions = vec![possible_pon(), possible_dahai("6p")];
        let context = GameContext::with_drawn_tile(TileId::new(56).unwrap());
        let mut agent = MismatchedPonAgent;
        let response =
            build_response_for_request_with_context(1, 97, &possible_actions, &context, &mut agent);
        assert_eq!(
            response,
            Some(MjaiAction::Dahai {
                actor: 1,
                pai: "6p".to_string(),
                tsumogiri: Some(true),
                request_id: Some(97),
            })
        );
    }
}
