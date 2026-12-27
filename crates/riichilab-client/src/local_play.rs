//! Local four-player matches using the same observation and response path as RiichiLab.
use std::collections::HashMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use bot_core::NormalAgent;
use riichienv_core::action::{Action, ActionType};
use riichienv_core::observation::Observation;
use riichienv_core::rule::GameRule;
use riichienv_core::state::GameState;
use serde_json::{Value, json};

use crate::capture::{CaptureDirection, record_line};
use crate::client::{build_response_for_request_with_context, context_for_request};
use crate::observation::ObservationPayload;
use crate::protocol::{MjaiAction, MjaiPossibleAction, parse_server_event_value};
use crate::state::ValidationState;
use crate::validation_policy::AgentKind;

const PLAYER_COUNT: usize = 4;
const USAGE: &str =
    "usage: local-play [--seed <u64>] [--agents <agent,agent,agent,agent>] [--log-dir <PATH>]";

#[derive(Debug, PartialEq, Eq)]
struct Options {
    seed: Option<u64>,
    agents: [AgentKind; PLAYER_COUNT],
    log_dir: Option<PathBuf>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut args = args.into_iter();
        let mut options = Self {
            seed: None,
            agents: [AgentKind::Nodocchi; PLAYER_COUNT],
            log_dir: None,
        };
        while let Some(arg) = args.next() {
            let value = args
                .next()
                .ok_or_else(|| format!("missing value for {arg}"))?;
            match arg.as_str() {
                "--seed" => options.seed = Some(value.parse()?),
                "--agents" => {
                    if value.split(',').any(|name| name.trim().is_empty()) {
                        return Err("--agents requires four non-empty agent names".into());
                    }
                    let agents = value
                        .split(',')
                        .map(str::parse)
                        .collect::<Result<Vec<AgentKind>, _>>()?;
                    options.agents = agents.try_into().map_err(
                        |_| "--agents requires four comma-separated agent names, in seat order",
                    )?;
                }
                "--log-dir" => options.log_dir = Some(value.into()),
                _ => return Err(format!("unknown option: {arg}").into()),
            }
        }
        Ok(options)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MatchResult {
    scores: [i32; PLAYER_COUNT],
    ranks: [usize; PLAYER_COUNT],
}

fn ranks(scores: [i32; PLAYER_COUNT]) -> [usize; PLAYER_COUNT] {
    // Same seat-order tie break as the engine's end-of-match deposit settlement.
    let mut seats = [0, 1, 2, 3];
    seats.sort_by_key(|&seat| (std::cmp::Reverse(scores[seat]), seat));
    let mut ranks = [0; PLAYER_COUNT];
    for (rank, seat) in seats.into_iter().enumerate() {
        ranks[seat] = rank + 1;
    }
    ranks
}

// The engine's drawn_tile is table-wide even in a response observation.
// In particular, when a kakan opens a chankan window the source's draw
// can still be set. Do not give another player's draw to a reacting agent.
fn observation_for_seat(game: &mut GameState, seat: u8) -> Observation {
    let mut observation = game.get_observation(seat);
    if game.current_player != seat {
        observation.drawn_tile = None;
    }
    observation
}

struct Candidate {
    action: Action,
    raw: Value,
    possible: MjaiPossibleAction,
}

// Keep one representative engine action per MJAI action. Different physical
// copies of normal tiles have identical MJAI names; prefer the actual drawn
// tile for a discard of that name, matching the existing response conversion.
fn action_candidates(observation: &Observation) -> Result<Vec<Candidate>, Box<dyn Error>> {
    let mut candidates: Vec<Candidate> = Vec::new();
    for action in observation.legal_actions_method() {
        let raw: Value = serde_json::from_str(&action.to_mjai())?;
        let possible: MjaiPossibleAction = serde_json::from_value(raw.clone())?;
        if let Some(existing) = candidates
            .iter_mut()
            .find(|candidate| candidate.possible == possible)
        {
            if action.action_type == ActionType::Discard && action.tile == observation.drawn_tile {
                existing.action = action;
            }
        } else {
            candidates.push(Candidate {
                action,
                raw,
                possible,
            });
        }
    }
    Ok(candidates)
}

fn response_candidate(
    candidates: &[Candidate],
    response: &MjaiAction,
) -> Result<Action, Box<dyn Error>> {
    let mut possible: MjaiPossibleAction = serde_json::from_value(serde_json::to_value(response)?)?;
    // The protocol expresses tsumogiri in responses, not in engine action
    // names. The representative discard already prefers the drawn tile.
    if let MjaiPossibleAction::Dahai { tsumogiri, .. } = &mut possible {
        *tsumogiri = None;
    }
    candidates
        .iter()
        .find(|candidate| candidate.possible == possible)
        .map(|candidate| candidate.action.clone())
        .ok_or_else(|| format!("response has no matching legal engine action: {response:?}").into())
}

fn capture(
    output: Option<&mut impl Write>,
    direction: CaptureDirection,
    value: &Value,
) -> Result<(), Box<dyn Error>> {
    if let Some(output) = output {
        let line = record_line(direction, &value.to_string()).ok_or("invalid capture payload")?;
        writeln!(output, "{line}")?;
    }
    Ok(())
}

fn apply_events(
    observation: &Observation,
    state: &mut ValidationState,
    seed: u64,
    agents: [AgentKind; PLAYER_COUNT],
    mut output: Option<&mut impl Write>,
) -> Result<(), Box<dyn Error>> {
    for raw in observation.new_events() {
        let mut event: Value = serde_json::from_str(&raw)?;
        // The local engine has one common start_game event. The RiichiLab
        // capture/replay schema instead identifies the recipient on that event.
        if event["type"] == "start_game" {
            event["id"] = json!(observation.player_id);
            event["seed"] = json!(seed);
            event["agents"] = json!(agents.map(|agent| agent.to_string()));
            event["git_revision"] = json!(env!("GIT_REVISION"));
        }
        if event["type"] == "end_game" {
            event["scores"] = json!(observation.scores);
        }
        // Match the live client's capture boundary: unknown engine event
        // types are not recorded as server events.
        if let Some(parsed) = parse_server_event_value(event.clone())? {
            state.on_event(&parsed);
            capture(output.as_deref_mut(), CaptureDirection::Server, &event)?;
        }
    }
    Ok(())
}

fn play_match(
    seed: u64,
    agents: [AgentKind; PLAYER_COUNT],
    mut outputs: Option<&mut [impl Write; PLAYER_COUNT]>,
) -> Result<MatchResult, Box<dyn Error>> {
    let mut game = GameState::new(2, false, Some(seed), 0, GameRule::default_tenhou());
    let mut states = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| ValidationState::new());
    let mut request_id = 0;
    let mut fallback_agent = NormalAgent;

    while !game.is_done {
        if game.needs_initialize_next_round {
            game.step(&HashMap::new());
            continue;
        }

        let mut actions = HashMap::new();
        // Every acting/claiming player observes the same pre-step game state.
        // Submit all reactions together so the engine resolves priority/ron.
        for (seat, state) in states.iter_mut().enumerate() {
            if !game.active_players.contains(&(seat as u8)) {
                continue;
            }
            let observation = observation_for_seat(&mut game, seat as u8);
            let mut output = outputs.as_deref_mut().map(|outputs| &mut outputs[seat]);
            apply_events(&observation, state, seed, agents, output.as_deref_mut())?;
            let candidates = action_candidates(&observation)?;
            if candidates.is_empty() {
                return Err(format!("no legal actions for active seat {seat}").into());
            }
            let payload = observation.serialize_to_base64()?;
            request_id += 1;
            let possible_actions: Vec<_> = candidates
                .iter()
                .map(|candidate| candidate.possible.clone())
                .collect();
            if let Some(output) = output.as_deref_mut() {
                let request = json!({
                    "type": "request_action",
                    "actor": seat,
                    "request_id": request_id,
                    "observation": payload,
                    "possible_actions": candidates.iter().map(|candidate| &candidate.raw).collect::<Vec<_>>(),
                });
                capture(Some(output), CaptureDirection::Server, &request)?;
            }

            let _request = tracing::info_span!(
                "local_request", seat, request_id, agent = %agents[seat]
            )
            .entered();
            let context = context_for_request(&ObservationPayload::new(payload), state, request_id);
            let response =
                agents[seat].response_policy()(state, &context, request_id, &possible_actions)
                    .or_else(|| {
                        build_response_for_request_with_context(
                            seat as u8,
                            request_id,
                            &possible_actions,
                            &context,
                            &mut fallback_agent,
                        )
                    })
                    .ok_or_else(|| format!("agent at seat {seat} produced no legal response"))?;
            let action = response_candidate(&candidates, &response)?;
            tracing::info!(?response, "action selected");
            state.on_action_response(
                possible_actions
                    .iter()
                    .any(|action| matches!(action, MjaiPossibleAction::Hora)),
                matches!(response, MjaiAction::Hora { .. }),
            );
            if let Some(output) = output {
                capture(
                    Some(output),
                    CaptureDirection::Client,
                    &serde_json::to_value(response)?,
                )?;
            }
            actions.insert(seat as u8, action);
        }
        if actions.is_empty() {
            return Err("game is not finished but no player can act".into());
        }
        game.step(&actions);
        if let Some(error) = &game.last_error {
            return Err(error.clone().into());
        }
    }

    let scores = std::array::from_fn(|seat| game.players[seat].score);
    for (seat, state) in states.iter_mut().enumerate() {
        let observation = observation_for_seat(&mut game, seat as u8);
        let output = outputs.as_deref_mut().map(|outputs| &mut outputs[seat]);
        apply_events(&observation, state, seed, agents, output)?;
    }
    Ok(MatchResult {
        scores,
        ranks: ranks(scores),
    })
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let options = Options::parse(args).inspect_err(|_| eprintln!("{USAGE}"))?;
    let seed = options.seed.unwrap_or_else(rand::random);
    eprintln!("seed={seed}");
    let mut outputs: Option<[BufWriter<File>; PLAYER_COUNT]> = if let Some(directory) =
        options.log_dir
    {
        fs::create_dir_all(&directory)?;
        let decision_log = File::create_new(directory.join(format!("{seed}-decisions.log")))?;
        let policy =
            client_logging::resolve_filter_policy(std::env::var("RUST_LOG").ok().as_deref(), true);
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(decision_log))
            .with_env_filter(client_logging::env_filter(
                policy.file.as_deref().expect("file filter requested"),
            ))
            .try_init()
            .map_err(|error| error.to_string())?;
        let files: Vec<_> = (0..PLAYER_COUNT)
            .map(|seat| {
                File::create_new(directory.join(format!("{seed}-seat-{seat}-capture.jsonl")))
                    .map(BufWriter::new)
            })
            .collect::<Result<_, _>>()?;
        Some(
            files
                .try_into()
                .map_err(|_| "expected four capture files")?,
        )
    } else {
        None
    };

    tracing::info!(seed, "starting local match");
    let result = play_match(seed, options.agents, outputs.as_mut())?;
    if let Some(outputs) = &mut outputs {
        for output in outputs {
            output.flush()?;
        }
    }
    println!(
        "{}",
        json!({
            "seed": seed,
            "agents": options.agents.map(|agent| agent.to_string()),
            "scores": result.scores,
            "ranks": result.ranks,
            "git_revision": env!("GIT_REVISION"),
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CaptureRecord;

    #[test]
    fn default_and_explicit_seat_assignments() {
        let defaults = Options::parse([]).unwrap();
        assert_eq!(defaults.seed, None);
        assert_eq!(defaults.agents, [AgentKind::Nodocchi; PLAYER_COUNT]);
        assert_eq!(
            Options::parse(["--seed", "0"].map(str::to_owned))
                .unwrap()
                .seed,
            Some(0)
        );
        let options = Options::parse(
            [
                "--seed",
                "42",
                "--agents",
                "nodocchi,normal,menzen,tsumogiri",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(options.seed, Some(42));
        assert_eq!(
            options.agents,
            [
                AgentKind::Nodocchi,
                AgentKind::Normal,
                AgentKind::Menzen,
                AgentKind::Tsumogiri
            ]
        );
        assert!(Options::parse(["--agents", "normal,tsumogiri"].map(str::to_owned)).is_err());
    }

    #[test]
    fn only_the_drawing_seat_observes_the_drawn_tile() {
        let mut game = GameState::new(2, false, Some(42), 0, GameRule::default_tenhou());
        let dealer = game.current_player;
        let other = (dealer + 1) % PLAYER_COUNT as u8;
        let draw = game.drawn_tile;
        assert!(draw.is_some());
        assert_eq!(observation_for_seat(&mut game, dealer).drawn_tile, draw);
        assert_eq!(observation_for_seat(&mut game, other).drawn_tile, None);
    }

    #[test]
    fn rank_ties_follow_seat_order() {
        assert_eq!(ranks([25000, 30000, 15000, 30000]), [3, 1, 4, 2]);
    }

    #[test]
    fn seeded_match_is_reproducible_and_captures_are_seat_scoped() {
        let agents = [AgentKind::Tsumogiri; PLAYER_COUNT];
        let mut outputs = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| Vec::new());
        let result = play_match(42, agents, Some(&mut outputs)).unwrap();
        let mut repeated_outputs = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| Vec::new());
        let repeated_result = play_match(42, agents, Some(&mut repeated_outputs)).unwrap();
        assert_eq!(result, repeated_result);
        assert_eq!(outputs, repeated_outputs);
        assert_eq!(result.scores.iter().sum::<i32>(), 100000);

        for (seat, output) in outputs.iter().enumerate() {
            let text = std::str::from_utf8(output).unwrap();
            let records: Vec<_> = text
                .lines()
                .map(|line| CaptureRecord::from_json_line(line).unwrap())
                .collect();
            assert_eq!(records.first().unwrap().event()["id"], seat);
            assert_eq!(records.last().unwrap().event()["type"], "end_game");
            assert_eq!(
                records.last().unwrap().event()["scores"],
                json!(result.scores)
            );
            let mut decisions = 0;
            for pair in records.windows(2) {
                if let Some(request) = pair[0].request_action().unwrap() {
                    let observation = request.decode_observation().unwrap();
                    assert_eq!(request.actor, Some(seat as u8));
                    assert_eq!(observation.player_id, seat as u8);
                    assert!(pair[1].client_action().is_some());
                    assert_eq!(pair[0].event()["request_id"], pair[1].event()["request_id"]);
                    decisions += 1;
                }
            }
            assert!(decisions > 0);
        }
    }
}
