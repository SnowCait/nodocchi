use std::num::NonZeroUsize;
use std::path::PathBuf;

use crate::config::ClientConfig;
use crate::validation_policy::AgentKind;

pub const USAGE: &str = "usage: riichilab-client [validate|ranked] [--agent normal|tsumogiri|nodocchi|menzen] [--log-dir <PATH>] [--capture] [--repeat <N> (ranked only)]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    #[default]
    Validate,
    Ranked,
}

impl ConnectionMode {
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Validate => ClientConfig::DEFAULT_VALIDATE_ENDPOINT,
            Self::Ranked => ClientConfig::RANKED_ENDPOINT,
        }
    }
}

impl std::fmt::Display for ConnectionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validate => write!(f, "validate"),
            Self::Ranked => write!(f, "ranked"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliArgs {
    pub mode: ConnectionMode,
    pub agent: Option<AgentKind>,
    pub log_dir: Option<PathBuf>,
    pub capture: bool,
    pub repeat: Option<NonZeroUsize>,
}

impl CliArgs {
    pub fn parse<I>(args: I) -> Result<Self, CliError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut args = args.into_iter();
        let mut mode = None;
        let mut agent = None;
        let mut log_dir = None;
        let mut capture = false;
        let mut repeat = None;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "validate" if mode.is_none() => mode = Some(ConnectionMode::Validate),
                "ranked" if mode.is_none() => mode = Some(ConnectionMode::Ranked),
                "--agent" => {
                    let value = args.next().ok_or(CliError::MissingAgentValue)?;
                    agent = Some(
                        value
                            .parse::<AgentKind>()
                            .map_err(|_| CliError::UnknownAgent(value))?,
                    );
                }
                "--log-dir" => {
                    let value = args
                        .next()
                        .filter(|value| !value.starts_with('-'))
                        .ok_or(CliError::MissingLogDirValue)?;
                    log_dir = Some(PathBuf::from(value));
                }
                "--capture" => capture = true,
                "--repeat" => {
                    let value = args.next().ok_or(CliError::MissingRepeatValue)?;
                    repeat = Some(
                        value
                            .parse::<NonZeroUsize>()
                            .map_err(|_| CliError::InvalidRepeatValue(value))?,
                    );
                }
                other if other.starts_with('-') => {
                    return Err(CliError::UnknownOption(other.to_string()));
                }
                other => return Err(CliError::UnknownMode(other.to_string())),
            }
        }

        if capture && log_dir.is_none() {
            return Err(CliError::CaptureRequiresLogDir);
        }
        let mode = mode.unwrap_or_default();
        if repeat.is_some() && mode != ConnectionMode::Ranked {
            return Err(CliError::RepeatRequiresRanked);
        }
        Ok(Self {
            mode,
            agent,
            log_dir,
            capture,
            repeat,
        })
    }
}

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum CliError {
    #[error("unknown mode: {0}")]
    UnknownMode(String),

    #[error("unknown option: {0}")]
    UnknownOption(String),

    #[error("--agent requires a value")]
    MissingAgentValue,

    #[error("unknown agent: {0}")]
    UnknownAgent(String),

    #[error("--log-dir requires a value")]
    MissingLogDirValue,

    #[error("--capture requires --log-dir")]
    CaptureRequiresLogDir,

    #[error("--repeat requires a value")]
    MissingRepeatValue,

    #[error("--repeat must be a positive integer: {0}")]
    InvalidRepeatValue(String),

    #[error("--repeat is only supported in ranked mode")]
    RepeatRequiresRanked,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<CliArgs, CliError> {
        CliArgs::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn defaults_to_validate_mode_without_agent() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.mode, ConnectionMode::Validate);
        assert_eq!(args.agent, None);
        assert_eq!(args.log_dir, None);
        assert!(!args.capture);
        assert_eq!(args.repeat, None);
    }

    #[test]
    fn parses_validate_mode() {
        let args = parse(&["validate"]).unwrap();
        assert_eq!(args.mode, ConnectionMode::Validate);
    }

    #[test]
    fn parses_ranked_mode() {
        let args = parse(&["ranked"]).unwrap();
        assert_eq!(args.mode, ConnectionMode::Ranked);
    }

    #[test]
    fn parses_repeat_only_for_ranked() {
        assert_eq!(parse(&["ranked"]).unwrap().repeat, None);
        assert_eq!(
            parse(&["ranked", "--repeat", "1"]).unwrap().repeat,
            NonZeroUsize::new(1)
        );
        assert_eq!(
            parse(&["--repeat", "10", "ranked"]).unwrap().repeat,
            NonZeroUsize::new(10)
        );
        for args in [vec!["validate", "--repeat", "1"], vec!["--repeat", "10"]] {
            assert_eq!(parse(&args), Err(CliError::RepeatRequiresRanked));
        }
    }

    #[test]
    fn rejects_missing_or_invalid_repeat() {
        assert_eq!(
            parse(&["ranked", "--repeat"]),
            Err(CliError::MissingRepeatValue)
        );
        for value in ["0", "-1", "1.5", "abc"] {
            assert_eq!(
                parse(&["ranked", "--repeat", value]),
                Err(CliError::InvalidRepeatValue(value.into()))
            );
        }
    }

    #[test]
    fn parses_agent_option() {
        let args = parse(&["validate", "--agent", "nodocchi"]).unwrap();
        assert_eq!(args.mode, ConnectionMode::Validate);
        assert_eq!(args.agent, Some(AgentKind::Nodocchi));
    }

    #[test]
    fn parses_agent_menzen() {
        let args = parse(&["validate", "--agent", "menzen"]).unwrap();
        assert_eq!(args.agent, Some(AgentKind::Menzen));
    }

    #[test]
    fn parses_agent_option_without_mode() {
        let args = parse(&["--agent", "tsumogiri"]).unwrap();
        assert_eq!(args.mode, ConnectionMode::Validate);
        assert_eq!(args.agent, Some(AgentKind::Tsumogiri));
    }

    #[test]
    fn parses_log_dir_and_capture_in_either_order() {
        for args in [
            vec![
                "ranked",
                "--agent",
                "nodocchi",
                "--log-dir",
                "logs",
                "--capture",
            ],
            vec![
                "ranked",
                "--capture",
                "--log-dir",
                "logs",
                "--agent",
                "nodocchi",
            ],
        ] {
            let args = parse(&args).unwrap();
            assert_eq!(args.mode, ConnectionMode::Ranked);
            assert_eq!(args.agent, Some(AgentKind::Nodocchi));
            assert_eq!(args.log_dir, Some(PathBuf::from("logs")));
            assert!(args.capture);
        }
        assert!(!parse(&["--log-dir", "logs"]).unwrap().capture);
    }

    #[test]
    fn rejects_missing_directory_and_old_options() {
        assert_eq!(parse(&["--capture"]), Err(CliError::CaptureRequiresLogDir));
        assert_eq!(parse(&["--log-dir"]), Err(CliError::MissingLogDirValue));
        assert_eq!(
            parse(&["--log-dir", "--capture"]),
            Err(CliError::MissingLogDirValue)
        );
        for option in ["--log-file", "--capture-file"] {
            assert_eq!(
                parse(&[option, "path"]),
                Err(CliError::UnknownOption(option.into()))
            );
        }
    }

    #[test]
    fn rejects_unknown_mode() {
        assert_eq!(
            parse(&["practice"]),
            Err(CliError::UnknownMode("practice".to_string()))
        );
    }

    #[test]
    fn rejects_duplicate_mode() {
        assert_eq!(
            parse(&["validate", "ranked"]),
            Err(CliError::UnknownMode("ranked".to_string()))
        );
    }

    #[test]
    fn rejects_unknown_option() {
        assert_eq!(
            parse(&["--endpoint"]),
            Err(CliError::UnknownOption("--endpoint".to_string()))
        );
    }

    #[test]
    fn rejects_missing_agent_value() {
        assert_eq!(parse(&["--agent"]), Err(CliError::MissingAgentValue));
    }

    #[test]
    fn rejects_unknown_agent() {
        assert_eq!(
            parse(&["--agent", "unknown"]),
            Err(CliError::UnknownAgent("unknown".to_string()))
        );
    }

    #[test]
    fn rejects_removed_shanten_agent() {
        assert_eq!(
            parse(&["--agent", "shanten"]),
            Err(CliError::UnknownAgent("shanten".to_string()))
        );
    }

    #[test]
    fn validate_mode_uses_validate_endpoint() {
        assert_eq!(
            ConnectionMode::Validate.endpoint(),
            "wss://game.riichi.dev/ws/validate"
        );
    }

    #[test]
    fn ranked_mode_uses_ranked_endpoint() {
        assert_eq!(
            ConnectionMode::Ranked.endpoint(),
            "wss://game.riichi.dev/ws/ranked"
        );
    }
}
