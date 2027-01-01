//! Local four-player matches using the same observation and response path as RiichiLab.
use std::collections::HashMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use bot_core::NormalAgent;
use riichienv_core::action::Action;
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
    actions: Vec<Action>,
    raw: Value,
    possible: MjaiPossibleAction,
}

// Expose one candidate per MJAI action to the agent, while retaining all
// physical engine actions that can match the response's tsumogiri flag.
fn action_candidates(observation: &Observation) -> Result<Vec<Candidate>, Box<dyn Error>> {
    let mut candidates: Vec<Candidate> = Vec::new();
    for action in observation.legal_actions_method() {
        let raw: Value = serde_json::from_str(&action.to_mjai())?;
        let possible: MjaiPossibleAction = serde_json::from_value(raw.clone())?;
        if let Some(existing) = candidates
            .iter_mut()
            .find(|candidate| candidate.possible == possible)
        {
            existing.actions.push(action);
        } else {
            candidates.push(Candidate {
                actions: vec![action],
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
    drawn_tile: Option<u8>,
) -> Result<Action, Box<dyn Error>> {
    let mut possible: MjaiPossibleAction = serde_json::from_value(serde_json::to_value(response)?)?;
    // Match the MJAI name first, then disambiguate identical physical tiles
    // using the response flag. An omitted flag keeps the engine's candidate
    // order, as in RiichiEnv's MJAI selector.
    let tsumogiri = match &mut possible {
        MjaiPossibleAction::Dahai { tsumogiri, .. } => tsumogiri.take(),
        _ => None,
    };
    candidates
        .iter()
        .find(|candidate| candidate.possible == possible)
        .and_then(|candidate| {
            candidate.actions.iter().find(|action| {
                tsumogiri.is_none_or(|expected| (action.tile == drawn_tile) == expected)
            })
        })
        .cloned()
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

struct RoundProgress {
    round_wind: u8,
    kyoku: u8,
    honba: u8,
    start_event_count: usize,
}

impl RoundProgress {
    fn from_game(game: &GameState) -> Self {
        Self {
            round_wind: game.round_wind,
            kyoku: game.kyoku_idx + 1,
            honba: game.honba,
            start_event_count: game.kyoku_start_event_counts[0],
        }
    }

    fn write(&self, output: &mut impl Write, event: &str, game: &GameState) -> std::io::Result<()> {
        let bakaze = ["E", "S", "W", "N"][usize::from(self.round_wind % 4)];
        let scores = game.players.each_ref().map(|player| player.score);
        writeln!(
            output,
            "{event} bakaze={bakaze} kyoku={} honba={} scores={scores:?}",
            self.kyoku, self.honba
        )
    }
}

fn step_with_progress(
    game: &mut GameState,
    actions: &HashMap<u8, Action>,
    progress: &mut impl Write,
) -> std::io::Result<()> {
    let previous = RoundProgress::from_game(game);
    game.step(actions);
    let current = RoundProgress::from_game(game);

    // RiichiEnv settles the hand and may immediately initialize the next
    // round in the same step. The start event offset changes for every new
    // round, including a dealer repeat, without consuming any observations.
    if game.is_done || current.start_event_count != previous.start_event_count {
        previous.write(progress, "end_kyoku", game)?;
        if !game.is_done {
            current.write(progress, "start_kyoku", game)?;
        }
    }
    Ok(())
}

fn play_match(
    seed: u64,
    agents: [AgentKind; PLAYER_COUNT],
    mut outputs: Option<&mut [impl Write; PLAYER_COUNT]>,
    progress: &mut impl Write,
) -> Result<MatchResult, Box<dyn Error>> {
    let mut game = GameState::new(2, false, Some(seed), 0, GameRule::default_tenhou());
    let mut states = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| ValidationState::new());
    let mut request_id = 0;
    let mut fallback_agent = NormalAgent;
    RoundProgress::from_game(&game).write(progress, "start_kyoku", &game)?;

    while !game.is_done {
        if game.needs_initialize_next_round {
            step_with_progress(&mut game, &HashMap::new(), progress)?;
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
            let action = response_candidate(&candidates, &response, observation.drawn_tile)?;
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
        step_with_progress(&mut game, &actions, progress)?;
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
    let result = play_match(
        seed,
        options.agents,
        outputs.as_mut(),
        &mut std::io::stderr(),
    )?;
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
    fn discard_response_respects_tsumogiri_and_red_tile_variants() {
        // Deal red 5s (88) and normal 5s (89) to the dealer, then draw
        // normal 5s (91) as the 53rd tile. Avoid depending on the shuffle RNG.
        let mut wall: Vec<u8> = (0..riichienv_core::types::TILES_4P as u8).collect();
        wall.swap(0, 88);
        wall.swap(1, 89);
        wall.swap(52, 91);
        let mut game = GameState::new(2, true, Some(0), 0, GameRule::default_tenhou());
        game._initialize_round(0, 0, 0, 0, Some(wall), None);
        let observation = observation_for_seat(&mut game, 0);
        assert_eq!(observation.drawn_tile, Some(91));
        let candidates = action_candidates(&observation).unwrap();
        let response = |pai: &str, tsumogiri| MjaiAction::Dahai {
            actor: 0,
            pai: pai.to_string(),
            tsumogiri,
            request_id: Some(1),
        };
        for (pai, tsumogiri, expected) in [
            ("5s", Some(true), 91),
            ("5s", Some(false), 89),
            ("5s", None, 89),
            ("5sr", Some(false), 88),
            ("5sr", None, 88),
        ] {
            let action = response_candidate(
                &candidates,
                &response(pai, tsumogiri),
                observation.drawn_tile,
            )
            .unwrap();
            assert_eq!(
                action.action_type,
                riichienv_core::action::ActionType::Discard
            );
            assert_eq!(action.tile, Some(expected), "{pai} {tsumogiri:?}");
        }
        assert!(
            response_candidate(
                &candidates,
                &response("5sr", Some(true)),
                observation.drawn_tile,
            )
            .is_err()
        );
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
    fn seeded_match_is_reproducible_with_seat_captures_and_round_progress() {
        let agents = [AgentKind::Tsumogiri; PLAYER_COUNT];
        let mut outputs = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| Vec::new());
        let mut progress = Vec::new();
        let result = play_match(42, agents, Some(&mut outputs), &mut progress).unwrap();
        let mut repeated_outputs = std::array::from_fn::<_, PLAYER_COUNT, _>(|_| Vec::new());
        let repeated_result = play_match(
            42,
            agents,
            Some(&mut repeated_outputs),
            &mut std::io::sink(),
        )
        .unwrap();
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

        // Compare console progress with the engine events recorded from one
        // seat: every actual round must have one start and one end, using
        // the settled scores carried into the next round (or final result).
        let events: Vec<_> = std::str::from_utf8(&outputs[0])
            .unwrap()
            .lines()
            .map(|line| CaptureRecord::from_json_line(line).unwrap())
            .filter(|record| {
                matches!(
                    record.event_type(),
                    Some("start_kyoku" | "end_kyoku" | "end_game")
                )
            })
            .collect();
        let progress: Vec<_> = std::str::from_utf8(&progress).unwrap().lines().collect();
        assert_eq!(progress.len() + 1, events.len());
        assert!(progress.len() > 2);
        for (round, window) in events.windows(3).step_by(2).enumerate() {
            let start = window[0].event();
            let end = window[1].event();
            let next = window[2].event();
            assert_eq!(start["type"], "start_kyoku");
            assert_eq!(end["type"], "end_kyoku");
            let label = format!(
                "bakaze={} kyoku={} honba={}",
                start["bakaze"].as_str().unwrap(),
                start["kyoku"],
                start["honba"]
            );
            let start_scores: [i32; PLAYER_COUNT] =
                serde_json::from_value(start["scores"].clone()).unwrap();
            let end_scores: [i32; PLAYER_COUNT] =
                serde_json::from_value(next["scores"].clone()).unwrap();
            assert_eq!(
                progress[round * 2],
                format!("start_kyoku {label} scores={start_scores:?}")
            );
            assert_eq!(
                progress[round * 2 + 1],
                format!("end_kyoku {label} scores={end_scores:?}")
            );
        }
    }
}
