use std::time::Duration;

use bot_analysis::{
    AnalysisCall, AnalysisCallReasonSource, AnalysisCallSelfTsumo, AnalysisDamaten,
    AnalysisDefense, AnalysisDiscardTile, AnalysisKan, AnalysisKanCandidate,
    AnalysisOpponentHonorValue, AnalysisPushPull, AnalysisReach, AnalysisReachVerdict,
    AnalysisResult, AnalysisRyukyoku, RankedChoice, RankedChoiceComparisonValues, Scenario,
};
use bot_core::{
    AgentActionSource, CallCandidateDiagnostic, CallDecisionDiagnostic,
    CallIishantenAcceptanceDiagnostic, CallIishantenComparison, CallIishantenSelfTsumoDiagnostic,
    CallThreeShantenPassEvaluation, CallThreeShantenSelfTsumoDiagnostic,
    CallTwoShantenPassEvaluation, CallTwoShantenSelfTsumoDiagnostic,
    CallTwoShantenStaySelfTsumoDiagnostic, CallWaitYaku, CombinedDefenseCandidateDiagnostic,
    CombinedDefenseDiagnostic, CurrentTenpaiContinuationCandidate,
    CurrentTenpaiContinuationDiagnostic, DamatenValue, DamatenValueDiagnostic,
    DefenseCandidateDiagnostic, DefenseDecisionDiagnostic, GameContext, KakanChankanDiagnostic,
    KakanChankanSafety, KanCandidateDiagnostic, KanDecisionDiagnostic, KanHandDiagnostic,
    LegalAction, Meld, MeldKind, MeldKindCounts, MeldThreatDiagnostic, NodocchiDecisionDiagnostic,
    OffenseValue, OpenHandDefenseCandidateDiagnostic, OpenHandDefenseDiagnostic,
    OpenHandThreatAssessment, PlayerThreatDiagnostic, ProspectiveBaselineValue,
    ProspectiveDiscardValue, ProspectiveDrawValue, ProspectiveDrawVariantValue,
    ProspectiveHanVerdict, ProspectiveLookaheadDiagnostic, ProspectiveOutcome,
    ProspectiveUnavailable, ProspectiveWaitValue, PushPullDecision, PushPullInputs,
    PushPullOffenseState, ReachDamatenComparisonDiagnostic, ReachDecisionDiagnostic,
    ReachPublicSafetyEvidence, ReachRonBaselineDiagnostic, ReachTimingDiagnostic,
    ReachTimingReason, RonOpportunityDiagnostic, RonOpportunityExternalThreats,
    RonOpportunityWaitDiagnostic, RyukyokuVerdict, StrongTenpaiRequirement,
    StructuralExpectedDealInLossDiagnostic, StructuralExpectedDealInLossEvidence,
    TenpaiContinuationBranch, TenpaiContinuationCandidate, TenpaiContinuationDiagnostic,
    TenpaiOffenseValue, TenpaiSelfTsumoComparison, TenpaiVariantUnknownReason, TenpaiVariantValue,
    ThreatDefenseTarget, TwoShantenProgressSelfTsumoCost, TwoShantenSelfTsumoCost,
    discard_selection::{effective_own_future_draws, own_future_draws},
};
use bot_logic::{
    DiscardCandidateDiagnostic, DiscardDecisionDiagnostic, DiscardEvaluation,
    DiscardFuritenDiagnostic, DiscardLookaheadDiagnostic, DrawLookaheadDiagnostic, DrawTransition,
    DrawVariantLookaheadDiagnostic, EffectiveAcceptanceTile, EffectiveShanten, FixedMeldCount,
    LookaheadDiagnostic, PermanentFuriten, SELF_TSUMO_VALUE_SCALE, SelfTsumoFacts, SelfTsumoPath,
    Shanten, TSUMO_PROBABILITY_SCALE, TenpaiWaitAvailability, TenpaiWaitMetric, TileId, TileType,
    TwoShantenSelfTsumoDiagnostic, TwoShantenSelfTsumoScope,
};

const NONE: &str = "none";
const ABSENT: &str = "-";
const UNKNOWN: &str = "unknown";
const NOT_EVALUATED: &str = "not evaluated";
// 条件を満たさず policy が適用されなかったこと。評価しなかったこととは区別する。
const NOT_APPLIED: &str = "not applied";
// 評価していない値。0 点と混同しないよう、確定した打点とは別の表記にする。
const UNAVAILABLE: &str = "unavailable";

// テンパイの向聴数。
const TENPAI_SHANTEN: i8 = 0;

// Summary へ並べる choice の上限。
const SUMMARY_CHOICE_LIMIT: usize = 3;
// 最上位 choice の順位。防御情報と比較は専用の節が出すので、この順位では繰り返さない。
const FIRST_SUMMARY_CHOICE_RANK: usize = 1;

pub fn format_diagnostic(
    scenario: &Scenario,
    diagnostic: &NodocchiDecisionDiagnostic,
    verbose: bool,
) -> String {
    let mut sections = vec![
        format_scenario(scenario, verbose),
        format_table_state(&scenario.context),
        format_self_tsumo_horizon(&scenario.context),
        format_history_furiten(diagnostic),
        format_final_decision(diagnostic),
        format_call(diagnostic.call.as_ref(), verbose),
        format_normal_discard(diagnostic),
    ];

    if let Some(section) = format_normal_discard_candidates(
        diagnostic.normal_discard.as_ref(),
        diagnostic.normal_discard_furiten.as_deref(),
        verbose,
    ) {
        sections.push(section);
    }

    if let Some(section) = format_lookahead(
        diagnostic.normal_discard_lookahead.as_ref(),
        diagnostic.normal_discard_lookahead_value.as_ref(),
        diagnostic.normal_discard_self_tsumo_facts,
        verbose,
    ) {
        sections.push(section);
    }

    if let Some(section) = format_two_shanten_self_tsumo(
        diagnostic.normal_discard_two_shanten_self_tsumo.as_ref(),
        diagnostic.normal_discard_self_tsumo_facts,
    ) {
        sections.push(section);
    }

    if let Some(section) = format_tenpai_continuation(
        diagnostic.normal_discard_tenpai_continuation.as_ref(),
        verbose,
    ) {
        sections.push(section);
    }

    if let Some(section) = format_current_tenpai_continuation(
        diagnostic
            .normal_discard_current_tenpai_continuation
            .as_ref(),
        diagnostic.normal_discard.as_ref(),
    ) {
        sections.push(section);
    }

    sections.push(format_push_pull(
        diagnostic.push_pull_inputs.as_ref(),
        diagnostic.push_pull_decision.as_ref(),
    ));
    sections.push(format_reach(diagnostic.reach.as_ref()));
    sections.push(format_kan(diagnostic.kan.as_ref()));
    sections.push(format_reach_damaten_comparison(
        diagnostic.reach_damaten_comparison.as_ref(),
    ));
    sections.push(format_defense(diagnostic.defense.as_ref()));

    if let Some(section) = format_defense_candidates(diagnostic.defense.as_ref()) {
        sections.push(section);
    }

    if let Some(section) = format_structural_expected_deal_in_loss(
        diagnostic
            .normal_discard_structural_expected_deal_in_loss
            .as_ref(),
    ) {
        sections.push(section);
    }

    sections.push(format_open_hand_defense(&diagnostic.open_hand_defense));
    sections.push(format_combined_defense(&diagnostic.combined_defense));
    sections.push(format_player_threats(diagnostic));
    sections.push(format_summary(scenario, diagnostic));

    sections.join("\n\n")
}

// 現在時点 (今回の打牌の前) の履歴依存フリテン。打牌後の評価時点へ補正した facts は
// 各打牌候補とリーチ判断の待ち診断が別に出す。
fn format_history_furiten(diagnostic: &NodocchiDecisionDiagnostic) -> String {
    format!(
        "History furiten\n  same turn: {}\n  riichi missed win: {}",
        optional_bool_label(diagnostic.history_furiten.same_turn),
        optional_bool_label(diagnostic.history_furiten.riichi_missed_win)
    )
}

fn optional_bool_label(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => UNKNOWN,
    }
}

// ロン可否の判定に実際に使った、その打牌を切り終えた時点の履歴依存フリテン。トップの
// "History furiten" は打牌前の現在時点なので、自分のツモを経た打牌では同巡内フリテンの値が
// 食い違う。この行があることで「current same turn: true なのに ron: yes」が矛盾ではなく
// 「自摸後の打牌で解除された」と読める。
fn format_history_furiten_after_discard(tenpai: &TenpaiWaitAvailability) -> String {
    let facts = tenpai.history_furiten();
    format!(
        "same turn {} / riichi missed win {}",
        optional_bool_label(facts.same_turn),
        optional_bool_label(facts.riichi_missed_win)
    )
}

pub(crate) fn format_scenario(scenario: &Scenario, verbose: bool) -> String {
    let context = &scenario.context;
    let mut lines = vec!["Scenario".to_string()];

    lines.push(format!("  hand: {}", format_tiles(context.hand_tiles())));
    lines.push(format!(
        "  draw: {}",
        context
            .drawn_tile()
            .map(|tile| tile.to_mjai_string())
            .unwrap_or_else(|| "None".to_string())
    ));
    lines.push(format!(
        "  dora indicators: {}",
        format_tiles(context.dora_indicators())
    ));
    lines.push(format!(
        "  round wind: {}",
        format_wind(context.round_wind())
    ));
    lines.push(format!("  seat wind: {}", format_wind(context.seat_wind())));
    lines.push(format!("  player id: {}", format_seat(context.player_id())));
    lines.push(format!(
        "  reaction source player: {}",
        format_seat(context.reaction_source_player())
    ));
    lines.push(format!("  oya: {}", format_seat(context.oya())));
    lines.push(format!("  reached players: {}", format_reached(context)));

    for (player, discards) in context.discards().iter().enumerate() {
        if !discards.is_empty() {
            lines.push(format!("  discards[{player}]: {}", format_tiles(discards)));
        }
    }

    for (player, passed) in context.post_reach_passed_tiles().iter().enumerate() {
        if !passed.is_empty() {
            lines.push(format!(
                "  post reach passed[{player}]: {}",
                format_tile_types(passed)
            ));
        }
    }

    if let Some(temporary_passed) = context.temporary_passed_tiles() {
        for (player, passed) in temporary_passed.iter().enumerate() {
            if !passed.is_empty() {
                lines.push(format!(
                    "  temporary passed[{player}]: {}",
                    format_tile_types(passed)
                ));
            }
        }
    }

    if let Some(same_hand_passed) = context.same_hand_passed_tiles() {
        for (player, passed) in same_hand_passed.iter().enumerate() {
            if !passed.is_empty() {
                lines.push(format!(
                    "  same hand passed[{player}]: {}",
                    format_tile_types(passed)
                ));
            }
        }
    }

    for (player, melds) in context.melds().iter().enumerate() {
        if !melds.is_empty() {
            lines.push(format!("  melds[{player}]: {}", format_melds(melds)));
        }
    }
    lines.push(format!(
        "  own fixed meld count: {}",
        format_fixed_meld_count(context.own_fixed_meld_count())
    ));

    if verbose {
        lines.push(format!(
            "  visible tiles: {}",
            format_tiles(context.visible_tiles())
        ));
    } else {
        lines.push(format!(
            "  visible tiles: {} tiles",
            context.visible_tiles().len()
        ));
    }

    lines.push(format!(
        "  legal actions: {}",
        format_actions(&scenario.legal_actions)
    ));

    lines.join("\n")
}

// 現時点では AI policy の入力ではなく、局面調査のための観測事実として表示するだけ。
pub(crate) fn format_table_state(context: &GameContext) -> String {
    let table_state = context.table_state();
    [
        "Table state".to_string(),
        format!(
            "  remaining tiles: {}",
            format_optional_count(table_state.remaining_tiles)
        ),
        format!("  honba: {}", format_optional_count(table_state.honba)),
        format!(
            "  kyotaku: {}",
            format_optional_points(table_state.kyotaku_points)
        ),
        format!("  scores: {}", format_scores(table_state.scores)),
        format!("  kyoku: {}", format_optional_count(table_state.kyoku)),
    ]
    .join("\n")
}

// self-tsumo continuation が使う将来自摸機会の soft horizon。raw は流局までの値で、effective
// が self-tsumo facts に渡る値。
pub(crate) fn format_self_tsumo_horizon(context: &GameContext) -> String {
    let horizon = context.self_tsumo_horizon();
    let raw = own_future_draws(context);
    [
        "Self-tsumo horizon".to_string(),
        format!("  horizon turn: {}", horizon.horizon_turn),
        format!(
            "  late minimum future draws: {}",
            horizon.late_min_future_draws
        ),
        format!("  raw future own draws: {}", format_optional_count(raw)),
        format!(
            "  effective future own draws: {}",
            format_optional_count(effective_own_future_draws(context, raw))
        ),
    ]
    .join("\n")
}

fn format_optional_count<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| UNKNOWN.to_string(), |value| value.to_string())
}

fn format_optional_points(points: Option<u32>) -> String {
    points.map_or_else(|| UNKNOWN.to_string(), |points| format!("{points} points"))
}

fn format_scores(scores: Option<[i32; 4]>) -> String {
    let Some(scores) = scores else {
        return UNKNOWN.to_string();
    };
    scores
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(" / ")
}

fn format_final_decision(diagnostic: &NodocchiDecisionDiagnostic) -> String {
    let mut lines = vec!["Final decision".to_string()];
    lines.push(format!(
        "  action: {}",
        action_label(&diagnostic.selected_action)
    ));
    if let Some(discard) = selected_reach_discard(diagnostic) {
        lines.push(format!("  discard: {}", action_label(discard)));
    }
    lines.push(format!(
        "  source: {}",
        source_label(diagnostic.selected_source)
    ));
    if let Some(kind) = diagnostic.defense_fallback_kind() {
        lines.push(format!("  defense kind: {kind:?}"));
    }
    if let Some(category) = diagnostic.open_hand_defense_category() {
        lines.push(format!("  open hand defense category: {category:?}"));
    }
    if let Some(category) = diagnostic.combined_defense_category() {
        lines.push(format!("  combined defense category: {category:?}"));
    }
    lines.join("\n")
}

fn selected_reach_discard(diagnostic: &NodocchiDecisionDiagnostic) -> Option<&LegalAction> {
    if !matches!(diagnostic.selected_action, LegalAction::Reach) {
        return None;
    }
    diagnostic.reach.as_ref()?.selected_discard.as_ref()
}

fn format_call(call: Option<&CallDecisionDiagnostic>, verbose: bool) -> String {
    let mut lines = vec!["Call".to_string()];

    let Some(call) = call else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  evaluated".to_string());
    match call.selected.as_ref() {
        Some(action) => lines.push(format!("  selected: {}", action_label(action))),
        None => lines.push(format!("  selected: {NONE}")),
    }
    lines.push(format!("  reason: {:?}", call.reason));
    lines.push(format!("  candidates: {}", call.candidates.len()));

    for candidate in &call.candidates {
        lines.extend(format_call_candidate(candidate, verbose));
    }

    lines.join("\n")
}

// カン判断の section。合法なカンが並ばなかった局面と、カン判断まで進まなかった局面では
// `not evaluated` を出し、評価していないことと「カンしない」を混同しないようにする。
fn format_kan(kan: Option<&KanDecisionDiagnostic>) -> String {
    let mut lines = vec!["Kan".to_string()];

    let Some(kan) = kan else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  evaluated".to_string());
    match kan.selected.as_ref() {
        Some(action) => lines.push(format!("  selected: {}", action_label(action))),
        None => lines.push(format!("  selected: {NONE}")),
    }
    lines.push(format!("  reason: {:?}", kan.reason));
    lines.push(format!("  candidates: {}", kan.candidates.len()));

    for candidate in &kan.candidates {
        lines.extend(format_kan_candidate(candidate));
    }

    lines.join("\n")
}

fn format_kan_candidate(candidate: &KanCandidateDiagnostic) -> Vec<String> {
    let mut lines = vec![format!("  {}", action_label(&candidate.action))];

    lines.push(format!("    selected: {}", yes_no(candidate.selected)));
    lines.push(format!("    eligible: {}", yes_no(candidate.eligible)));
    lines.push(format!("    reason: {:?}", candidate.reason));
    lines.push(format!("    kind: {:?}", candidate.kind));
    lines.push(format!(
        "    tile: {}",
        candidate
            .tile
            .map(|tile| tile.to_mjai_string())
            .unwrap_or_else(|| ABSENT.to_string())
    ));
    lines.push(format!(
        "    matching pon: {}",
        candidate
            .matching_pon
            .as_ref()
            .map(format_meld)
            .unwrap_or_else(|| ABSENT.to_string())
    ));
    lines.extend(format_kan_chankan(candidate.chankan.as_ref()));
    lines.push(format!(
        "    current fixed meld count: {}",
        format_fixed_meld_count(candidate.current_fixed_meld_count)
    ));
    lines.push(format!(
        "    post-kan fixed meld count: {}",
        format_fixed_meld_count(candidate.post_kan_fixed_meld_count)
    ));
    lines.push(format!(
        "    baseline discard: {}",
        candidate
            .baseline_discard
            .map(|tile| tile.to_mjai_string())
            .unwrap_or_else(|| ABSENT.to_string())
    ));
    lines.push(format!(
        "    baseline: {}",
        format_kan_hand(candidate.baseline)
    ));
    lines.push(format!(
        "    post-kan: {}",
        format_kan_hand(candidate.post_kan)
    ));

    lines
}

// 加槓牌の搶槓 hard-safe 判定。加槓以外と、判定まで進まなかった候補では1行だけ出す。
//
// hard-safe の根拠は他家ごとに違うので、3家ぶんの内訳をそのまま並べる。どの家がどの根拠で
// 安全なのか、どの家で落ちたのかが読めるようにするためである。
fn format_kan_chankan(chankan: Option<&KakanChankanDiagnostic>) -> Vec<String> {
    let Some(chankan) = chankan else {
        return vec![format!("    chankan hard-safe: {ABSENT}")];
    };

    let mut lines = vec![format!(
        "    chankan hard-safe: {} ({})",
        yes_no(chankan.hard_safe),
        chankan.tile.to_mjai_string()
    )];
    for opponent in &chankan.opponents {
        lines.push(format!(
            "      player {}: {} / river furiten {} / structural completion {}",
            opponent.player,
            format_kan_chankan_safety(opponent.safety),
            yes_no(opponent.river_furiten),
            opponent
                .structural_completion_weight
                .map(|weight| weight.to_string())
                .unwrap_or_else(|| NOT_EVALUATED.to_string())
        ));
    }
    lines
}

// 他家1人分の hard-safe 根拠。安全と判定できなかった理由も同じ軸で出す。
fn format_kan_chankan_safety(safety: KakanChankanSafety) -> &'static str {
    match safety {
        KakanChankanSafety::RiverFuriten => "hard-safe RiverFuriten",
        KakanChankanSafety::NoStructuralCompletion => "hard-safe NoStructuralCompletion",
        KakanChankanSafety::StructuralCompletionPossible => "unsafe StructuralCompletionPossible",
        KakanChankanSafety::StructuralModelUnavailable => "unknown StructuralModelUnavailable",
    }
}

// 比較に使った13枚相当 state 1つ分。評価しなかった側は `-` で、0 と混同しない。
//
// 受け入れは `shanten` が同じ state 同士でしか同じ意味を持たないので、向聴数を必ず並べて出す。
// 打点はテンパイの場合だけ攻撃モードと残枚数加重合計を出し、テンパイでない state は
// `not evaluated` にする。
fn format_kan_hand(hand: Option<KanHandDiagnostic>) -> String {
    match hand {
        None => ABSENT.to_string(),
        Some(hand) => format!(
            "shanten {} / acceptance {} / {} types / {}",
            hand.shanten,
            hand.acceptance_remaining,
            hand.acceptance_type_count,
            format_kan_offense(hand.offense)
        ),
    }
}

// テンパイ1件分の攻撃モードと攻撃打点。押し引きが threshold 判定に使うのと同じ残枚数加重合計。
fn format_kan_offense(offense: Option<TenpaiOffenseValue>) -> String {
    match offense {
        None => NOT_EVALUATED.to_string(),
        Some(offense) => format!("{:?} {}", offense.mode, weighted_total_label(offense.value)),
    }
}

fn format_call_candidate(candidate: &CallCandidateDiagnostic, verbose: bool) -> Vec<String> {
    let mut lines = vec![format!("  {}", action_label(&candidate.action))];

    lines.push(format!("    selected: {}", yes_no(candidate.selected)));
    lines.push(format!("    eligible: {}", yes_no(candidate.eligible)));
    lines.push(format!("    reason: {:?}", candidate.reason));
    lines.push(format!("    kind: {:?}", candidate.kind));
    lines.push(format!(
        "    current shanten: {}",
        optional(candidate.current_shanten)
    ));
    lines.push(format!(
        "    current fixed meld count: {}",
        format_fixed_meld_count(candidate.current_fixed_meld_count)
    ));
    lines.push(format!(
        "    post-call fixed meld count: {}",
        format_fixed_meld_count(candidate.post_call_fixed_meld_count)
    ));
    lines.push(format!(
        "    forbidden discards: {}",
        format_forbidden_discards(candidate.post_call_forbidden_discards.as_deref())
    ));

    let Some(evaluation) = candidate.post_call_discard.as_ref() else {
        lines.push(format!("    best discard: {ABSENT}"));
        lines.push(format!("    shanten after discard: {ABSENT}"));
        lines.push(format!("    acceptance: {ABSENT}"));
        lines.push(format!("    live wait remaining: {ABSENT}"));
        lines.push(format!("    can ron: {ABSENT}"));
        lines.push(format!("    live waits have yaku: {ABSENT}"));
        return lines;
    };

    lines.push(format!("    best discard: {}", discard_label(evaluation)));
    lines.push(format!(
        "    shanten after discard: {}",
        evaluation.min_shanten_after_discard()
    ));
    lines.push(format!(
        "    acceptance: {} / {} types",
        evaluation.acceptance_total_remaining(),
        evaluation.acceptance_type_count()
    ));

    lines.push(format!(
        "    live wait remaining: {}",
        optional(candidate.live_wait_remaining())
    ));
    lines.push(format!(
        "    can ron: {}",
        format_optional_yes_no(candidate.can_ron())
    ));
    lines.push(format!(
        "    live waits have yaku: {}",
        format_optional_yes_no(candidate.live_waits_have_yaku())
    ));

    lines.extend(format_call_iishanten_acceptance(
        candidate.iishanten_acceptance.as_ref(),
    ));
    lines.extend(format_call_iishanten_self_tsumo(
        candidate.iishanten_self_tsumo.as_ref(),
    ));
    lines.extend(format_call_two_shanten_self_tsumo(
        candidate.two_shanten_self_tsumo.as_ref(),
    ));
    lines.extend(format_call_two_shanten_stay_self_tsumo(
        candidate.two_shanten_stay_self_tsumo.as_ref(),
    ));
    lines.extend(format_call_three_shanten_self_tsumo(
        candidate.three_shanten_self_tsumo.as_ref(),
    ));
    lines.extend(format_call_post_call_push_pull(candidate));

    if verbose {
        lines.push("    acceptance tiles:".to_string());
        if evaluation.acceptance_after_discard.tiles.is_empty() {
            lines.push(format!("      {NONE}"));
        }
        for tile in &evaluation.acceptance_after_discard.tiles {
            lines.push(format!(
                "      {}: {} remaining, shanten after draw {}",
                tile.tile.to_mjai_string(),
                tile.remaining,
                tile.shanten_after_draw.min()
            ));
        }

        lines.push("    winning tile yaku:".to_string());
        match candidate.post_call_wait_yaku.as_deref() {
            None => lines.push(format!("      {NOT_EVALUATED}")),
            Some([]) => lines.push(format!("      {NONE}")),
            Some(waits) => {
                for wait in waits {
                    lines.push(format!(
                        "      {}: {} remaining, yaku {}",
                        wait.winning_tile.to_mjai_string(),
                        wait.remaining,
                        call_wait_yaku_label(wait.yaku)
                    ));
                }
            }
        }
    }

    lines
}

// 鳴き後の既存 Push/Pull を評価した候補だけに出す。非テンパイ Call では Call / Pass 比較で
// 成立した理由も並べ、比較では成立したが鳴き後 Push/Pull で落ちたことを追えるようにする。
fn format_call_post_call_push_pull(candidate: &CallCandidateDiagnostic) -> Vec<String> {
    let Some(decision) = candidate.post_call_push_pull else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Some(reason) = candidate.call_pass_eligible_reason() {
        lines.push(format!("    call / pass eligible reason: {reason:?}"));
    }
    lines.push(format!(
        "    post-call push/pull: {}",
        push_pull_decision_label(decision)
    ));
    lines
}

fn push_pull_decision_label(decision: PushPullDecision) -> String {
    format!("{:?} ({:?})", decision.mode, decision.reason)
}

fn format_call_iishanten_self_tsumo(
    comparison: Option<&CallIishantenSelfTsumoDiagnostic>,
) -> Vec<String> {
    let Some(comparison) = comparison else {
        return Vec::new();
    };
    vec![
        format!(
            "    iishanten self-tsumo: pass {} / call {}",
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
        ),
        format!(
            "    iishanten comparison: {}",
            call_iishanten_comparison_label(comparison.comparison)
        ),
        format!(
            "    reaction source player: {}",
            format_seat(comparison.reaction_source_player)
        ),
    ]
}

fn call_iishanten_comparison_label(comparison: CallIishantenComparison) -> &'static str {
    match comparison {
        CallIishantenComparison::CallHigher => "call higher",
        CallIishantenComparison::PassNotLower => "pass not lower",
        CallIishantenComparison::Unknown => UNKNOWN,
    }
}

fn format_call_two_shanten_self_tsumo(
    comparison: Option<&CallTwoShantenSelfTsumoDiagnostic>,
) -> Vec<String> {
    let Some(comparison) = comparison else {
        return Vec::new();
    };
    vec![
        format!(
            "    two-shanten self-tsumo: pass {} {} / call {}",
            call_two_shanten_pass_evaluation_label(comparison.pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
        ),
        format!(
            "    two-shanten comparison: {}",
            call_iishanten_comparison_label(comparison.comparison)
        ),
        format!(
            "    direct progress ron yaku: {}",
            call_two_shanten_speed_han_label(comparison.direct_ron_yaku)
        ),
        format!(
            "    two-shanten speed: draws {} / han {} -> {}",
            format_optional_count(comparison.speed.own_future_draws),
            call_two_shanten_speed_han_label(comparison.speed.han),
            if comparison.speed.overrides_pass {
                "overrides pass"
            } else {
                NOT_APPLIED
            },
        ),
        format!(
            "    reaction source player: {}",
            format_seat(comparison.reaction_source_player)
        ),
    ]
}

// 残り自摸機会の条件で先に落ちた候補は将来打点を評価しないので、評価しなかったことと
// 「翻数を確定できない」を区別する。
fn call_two_shanten_speed_han_label(han: Option<ProspectiveHanVerdict>) -> &'static str {
    match han {
        None => ABSENT,
        Some(ProspectiveHanVerdict::AtLeast) => "at least",
        Some(ProspectiveHanVerdict::Below) => "below",
        Some(ProspectiveHanVerdict::Unknown) => UNKNOWN,
    }
}

fn call_two_shanten_pass_evaluation_label(
    evaluation: CallTwoShantenPassEvaluation,
) -> &'static str {
    match evaluation {
        CallTwoShantenPassEvaluation::Full => "full",
        CallTwoShantenPassEvaluation::Progress => "progress",
    }
}

// `現在2向聴 → 2向聴のまま` の候補だけに出る。片和了の strict 判定は Progress が call higher の
// 候補だけが持ち、判定しなかったことと「役を確定できない」を区別する。
fn format_call_two_shanten_stay_self_tsumo(
    comparison: Option<&CallTwoShantenStaySelfTsumoDiagnostic>,
) -> Vec<String> {
    let Some(comparison) = comparison else {
        return Vec::new();
    };
    vec![
        format!(
            "    two-shanten stay self-tsumo: pass {} {} / call {}",
            call_two_shanten_pass_evaluation_label(comparison.pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
        ),
        format!(
            "    two-shanten stay comparison: {}",
            call_iishanten_comparison_label(comparison.comparison)
        ),
        format!(
            "    two-shanten stay ron yaku (RequireAllLiveWaits): {}",
            call_two_shanten_stay_ron_yaku_label(comparison.ron_yaku)
        ),
        format!(
            "    reaction source player: {}",
            format_seat(comparison.reaction_source_player)
        ),
    ]
}

fn call_two_shanten_stay_ron_yaku_label(ron_yaku: Option<ProspectiveHanVerdict>) -> &'static str {
    match ron_yaku {
        None => NOT_EVALUATED,
        Some(ProspectiveHanVerdict::AtLeast) => "yaku on every live variant",
        Some(ProspectiveHanVerdict::Below) => "no-yaku live variant",
        Some(ProspectiveHanVerdict::Unknown) => UNKNOWN,
    }
}

fn format_call_three_shanten_self_tsumo(
    comparison: Option<&CallThreeShantenSelfTsumoDiagnostic>,
) -> Vec<String> {
    let Some(comparison) = comparison else {
        return Vec::new();
    };
    vec![
        format!(
            "    three-shanten self-tsumo: pass {} {} / call {}",
            call_three_shanten_pass_evaluation_label(comparison.pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
        ),
        format!(
            "    three-shanten comparison: {}",
            call_iishanten_comparison_label(comparison.comparison)
        ),
        format!(
            "    three-shanten speed: draws {} / han {} -> {}",
            format_optional_count(comparison.speed.own_future_draws),
            call_two_shanten_speed_han_label(comparison.speed.han),
            if comparison.speed.overrides_pass {
                "overrides pass"
            } else {
                NOT_APPLIED
            },
        ),
        format!(
            "    reaction source player: {}",
            format_seat(comparison.reaction_source_player)
        ),
    ]
}

fn call_three_shanten_pass_evaluation_label(
    evaluation: CallThreeShantenPassEvaluation,
) -> &'static str {
    match evaluation {
        CallThreeShantenPassEvaluation::ProgressOnly => "progress-only",
    }
}

// 鳴いても1向聴のままの候補についてだけ出る観測用の受け入れ比較。対象外の候補には行を足さない。
fn format_call_iishanten_acceptance(
    acceptance: Option<&CallIishantenAcceptanceDiagnostic>,
) -> Vec<String> {
    let Some(acceptance) = acceptance else {
        return Vec::new();
    };

    vec![
        format!(
            "    iishanten acceptance: pass {} / {} types -> call {} / {} types (delta {:+} / {:+} types)",
            acceptance.pass_acceptance_remaining,
            acceptance.pass_acceptance_type_count,
            acceptance.post_call_acceptance_remaining,
            acceptance.post_call_acceptance_type_count,
            acceptance.acceptance_remaining_delta(),
            acceptance.acceptance_type_delta(),
        ),
        format!(
            "    fixed meld yaku guaranteed: {}",
            yes_no(acceptance.fixed_melds_guarantee_yaku)
        ),
    ]
}

// 喰い替えで切れない牌種。評価しなかった場合と、禁止牌が無い場合を区別する。
fn format_forbidden_discards(forbidden: Option<&[TileType]>) -> String {
    match forbidden {
        None => ABSENT.to_string(),
        Some([]) => NONE.to_string(),
        Some(tiles) => tiles
            .iter()
            .map(|tile| tile.to_mjai_string())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn call_wait_yaku_label(yaku: CallWaitYaku) -> &'static str {
    match yaku {
        CallWaitYaku::Present => "yes",
        CallWaitYaku::Absent => "no",
        CallWaitYaku::Unknown => UNKNOWN,
    }
}

fn format_normal_discard(diagnostic: &NodocchiDecisionDiagnostic) -> String {
    let mut lines = vec!["Normal discard".to_string()];

    let Some(normal_discard) = diagnostic.normal_discard.as_ref() else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  evaluated".to_string());
    match diagnostic.normal_discard_action.as_ref() {
        Some(action) => lines.push(format!("  selected action: {}", action_label(action))),
        None => lines.push(format!("  selected action: {NONE}")),
    }
    lines.push(format!("  candidates: {}", normal_discard.candidates.len()));

    lines.join("\n")
}

fn format_normal_discard_candidates(
    normal_discard: Option<&DiscardDecisionDiagnostic>,
    furiten: Option<&[DiscardFuritenDiagnostic]>,
    verbose: bool,
) -> Option<String> {
    let normal_discard = normal_discard?;
    if normal_discard.candidates.is_empty() {
        return None;
    }

    let mut blocks = vec!["Normal discard candidates".to_string()];
    for candidate in &normal_discard.candidates {
        blocks.push(format_normal_discard_candidate(
            candidate,
            furiten_for_candidate(furiten, candidate),
            verbose,
        ));
    }
    Some(blocks.join("\n\n"))
}

// 打牌候補に対応する恒常フリテン診断。診断専用に判定し直さず、production と同じ pure helper が
// 返した結果をそのまま引く。
fn furiten_for_candidate<'a>(
    furiten: Option<&'a [DiscardFuritenDiagnostic]>,
    candidate: &DiscardCandidateDiagnostic,
) -> Option<&'a DiscardFuritenDiagnostic> {
    furiten?
        .iter()
        .find(|diagnostic| diagnostic.discard == candidate.evaluation.discard)
}

fn format_normal_discard_candidate(
    candidate: &DiscardCandidateDiagnostic,
    furiten: Option<&DiscardFuritenDiagnostic>,
    verbose: bool,
) -> String {
    let evaluation = &candidate.evaluation;
    let mut lines = vec![discard_label(evaluation)];

    lines.push(format!("  selected: {}", yes_no(candidate.selected)));
    lines.push(format!(
        "  shanten: {}",
        evaluation.min_shanten_after_discard()
    ));
    lines.push(format!(
        "  acceptance: {} / {} types",
        evaluation.acceptance_total_remaining(),
        evaluation.acceptance_type_count()
    ));
    lines.push(format!(
        "  weighted tenpai wait: {}",
        format_tenpai_wait(candidate.tenpai_wait)
    ));
    lines.push(format!(
        "  weighted next acceptance: {}",
        format_tenpai_wait(candidate.next_acceptance)
    ));
    // 打牌選択が実際に使った scalar そのもの。表示のために探索も集計もやり直さない。
    lines.push(format!(
        "  expected self-tsumo value: {}",
        format_self_tsumo_value(candidate.expected_self_tsumo_value)
    ));
    // 1向聴 StableOrder fallback が比較に使った cohort の候補だけに出す。
    if let Some(value) = candidate.until_ryukyoku_expected_self_tsumo_value {
        lines.push(format!(
            "  stable-order fallback self-tsumo value (until ryukyoku): {}",
            format_self_tsumo_value(Some(value))
        ));
    }
    lines.push(format!(
        "  two-shanten progress self-tsumo value: {}",
        if evaluation.min_shanten_after_discard() == 2 {
            format_self_tsumo_value(candidate.two_shanten_progress_self_tsumo_value)
        } else {
            ABSENT.to_string()
        }
    ));
    lines.push(format!(
        "  two-shanten full self-tsumo value: {}",
        if evaluation.min_shanten_after_discard() == 2 {
            format_self_tsumo_value(candidate.two_shanten_expected_self_tsumo_value)
        } else {
            ABSENT.to_string()
        }
    ));
    lines.push(format!(
        "  three-shanten progress self-tsumo value: {}",
        if evaluation.min_shanten_after_discard() == 3 {
            format_self_tsumo_value(candidate.three_shanten_progress_self_tsumo_value)
        } else {
            ABSENT.to_string()
        }
    ));
    lines.push(format!(
        "  current tenpai offense weighted total: {}",
        if evaluation.min_shanten_after_discard() == 0 {
            format_optional_value(candidate.current_tenpai_offense_weighted_total)
        } else {
            ABSENT.to_string()
        }
    ));
    lines.push(format!(
        "  current tenpai expected self-tsumo value: {}",
        if evaluation.min_shanten_after_discard() == 0 {
            format_self_tsumo_value(candidate.current_tenpai_expected_self_tsumo_value)
        } else {
            ABSENT.to_string()
        }
    ));
    // 恒常フリテン確定 cohort だけで打牌選択が使った、Reach timing 込みの値そのもの。
    lines.push(format!(
        "  current tenpai continuation self-tsumo value: {}",
        if evaluation.min_shanten_after_discard() == 0 {
            format_self_tsumo_value(candidate.current_tenpai_continuation_self_tsumo_value)
        } else {
            ABSENT.to_string()
        }
    ));
    // 期待支払いと同じ terminal tenpai から得た観測値。打牌選択には使わない。
    lines.push(format!(
        "  current tenpai self-tsumo hit probability: {}",
        if evaluation.min_shanten_after_discard() == 0 {
            format_optional_probability(candidate.current_tenpai_self_tsumo_hit_probability)
        } else {
            ABSENT.to_string()
        }
    ));
    lines.extend(format_candidate_furiten(furiten));
    lines.push(format!(
        "  iishanten shape: {:?}",
        evaluation.standard_iishanten_shape_after_discard
    ));
    lines.push(format!("  shape penalty: {}", evaluation.shape_penalty));
    lines.push(format!(
        "  floating tile value: {}",
        evaluation.floating_tile_value
    ));
    lines.push(format!(
        "  isolated: {}",
        yes_no(evaluation.discards_isolated_tile)
    ));
    lines.push(format!(
        "  discarded dora: {}",
        evaluation.discarded_dora_count
    ));
    lines.push(format!(
        "  discarded value honor: {} ({:?})",
        evaluation.discarded_value_honor.count(),
        evaluation.discarded_value_honor
    ));
    lines.push(format!(
        "  red five: {}",
        yes_no(evaluation.discards_red_five)
    ));

    if !candidate.selected {
        lines.push(format!("  lost by: {:?}", candidate.comparison_reason));
    }

    if verbose {
        lines.push(format!(
            "  standard shanten: {}",
            evaluation.shanten_after_discard.standard()
        ));
        lines.push(format!(
            "  chiitoitsu shanten: {}",
            format_concealed_only_shanten(evaluation.shanten_after_discard, |shanten| shanten
                .chiitoitsu)
        ));
        lines.push(format!(
            "  kokushi shanten: {}",
            format_concealed_only_shanten(evaluation.shanten_after_discard, |shanten| shanten
                .kokushi)
        ));
        lines.push("  acceptance tiles:".to_string());
        if evaluation.acceptance_after_discard.tiles.is_empty() {
            lines.push(format!("    {NONE}"));
        }
        for tile in &evaluation.acceptance_after_discard.tiles {
            lines.push(format!(
                "    {}: {} remaining, shanten after draw {}",
                tile.tile.to_mjai_string(),
                tile.remaining,
                tile.shanten_after_draw.min()
            ));
        }
        lines.push(format!(
            "  shape breakdown: {:?}",
            candidate.shape_breakdown
        ));
        lines.push(format!("  pair context: {:?}", candidate.pair_context));
        lines.push(format!("  block context: {:?}", candidate.block_context));
        lines.push(format!(
            "  floating tile value breakdown: {:?}",
            candidate.floating_tile_value_breakdown
        ));
    }

    lines.join("\n")
}

// 打牌選択に使った1向聴限定の前方集計値。前方評価を計算していない候補は "-" にして、
// 待ちがすべて死んでいる場合の有効な 0 と区別する。
fn format_tenpai_wait(tenpai_wait: Option<TenpaiWaitMetric>) -> String {
    match tenpai_wait {
        Some(metric) => format!(
            "{} remaining / {} types",
            metric.weighted_remaining, metric.weighted_type_count
        ),
        None => ABSENT.to_string(),
    }
}

// その打牌でテンパイになる場合のフリテン診断。テンパイにならない打牌候補では何も出さない。
//
// 表示専用にフリテンを判定し直さず、production の打牌選択が使ったものと同じ pure helper
// ([`bot_logic::diagnose_discard_furiten`]) の結果をそのまま出す。`ron` は恒常フリテンと
// 打牌後の履歴依存フリテンを合わせた総合値。
fn format_candidate_furiten(furiten: Option<&DiscardFuritenDiagnostic>) -> Vec<String> {
    let Some(tenpai) = furiten.and_then(|furiten| furiten.tenpai.as_ref()) else {
        return Vec::new();
    };

    vec![
        format!(
            "  permanent furiten: {}",
            permanent_furiten_label(tenpai.permanent_furiten())
        ),
        format!(
            "  history furiten after discard: {}",
            format_history_furiten_after_discard(tenpai)
        ),
        format!("  ron: {}", format_optional_yes_no(tenpai.can_ron())),
        // 構造上のアガリ牌種。残枚数 0 の牌種も含み、恒常フリテン判定に使う。
        format!(
            "  tenpai waits: {}",
            format_tile_types(&tenpai.structural_waits)
        ),
        // 実際に残っているツモ可能牌。見え牌を反映した既存受け入れそのもの。
        format!(
            "  live tenpai waits: {}",
            format_tile_types(&tenpai.live_waits)
        ),
        format!("  discarded waits: {}", format_discarded_waits(tenpai)),
    ]
}

fn permanent_furiten_label(status: PermanentFuriten) -> &'static str {
    match status {
        PermanentFuriten::Yes => "yes",
        PermanentFuriten::No => "no",
        PermanentFuriten::Unknown => UNKNOWN,
    }
}

// 自分の河が特定できない場合は「重複なし」と読めてしまう none ではなく ABSENT を出す。
fn format_discarded_waits(tenpai: &TenpaiWaitAvailability) -> String {
    match tenpai.permanent_furiten() {
        PermanentFuriten::Unknown => ABSENT.to_string(),
        _ => format_tile_types(tenpai.discarded_waits()),
    }
}

// 2向聴の打牌候補を、1向聴と同じ self-tsumo 尺度で並べた表示。打牌選択には一切使われない
// 解析専用の情報で、探索も集計も既存 lookahead 基盤そのもの。
fn format_two_shanten_self_tsumo(
    diagnostic: Option<&TwoShantenSelfTsumoDiagnostic>,
    facts: Option<SelfTsumoFacts>,
) -> Option<String> {
    let diagnostic = diagnostic?;
    if diagnostic.candidates.is_empty() {
        return None;
    }

    let mut lines = vec!["Two-shanten expected self-tsumo value".to_string()];
    lines.extend(format_self_tsumo_facts(facts));
    for candidate in &diagnostic.candidates {
        lines.push(format!(
            "  {}: {}",
            candidate.discard.to_mjai_string(),
            format_self_tsumo_value(candidate.expected_self_tsumo_value)
        ));
    }
    Some(lines.join("\n"))
}

// 2向聴 ExpectedSelfTsumoValue の実行コスト計測の表示。値は同じ診断そのもので、対象範囲と
// 実測時間だけを添える。
pub fn format_two_shanten_self_tsumo_cost(
    scope: TwoShantenSelfTsumoScope,
    cost: &TwoShantenSelfTsumoCost,
    facts: Option<SelfTsumoFacts>,
) -> String {
    let mut lines = vec!["Two-shanten expected self-tsumo cost".to_string()];
    lines.push(format!(
        "  scope: {}",
        two_shanten_self_tsumo_scope_label(scope)
    ));
    lines.push(format!(
        "  two-shanten candidates: {}",
        cost.two_shanten_candidates
    ));
    lines.push(format!(
        "  evaluated candidates: {}",
        cost.diagnostic.candidates.len()
    ));
    lines.push(format!("  total: {}", format_elapsed(cost.total)));
    lines.extend(format_self_tsumo_facts(facts));
    for (candidate, (discard, elapsed)) in cost.diagnostic.candidates.iter().zip(&cost.candidates) {
        lines.push(format!(
            "  {}: {} ({})",
            discard.to_mjai_string(),
            format_self_tsumo_value_precise(candidate.expected_self_tsumo_value),
            format_elapsed(*elapsed),
        ));
    }
    lines.join("\n")
}

/// 2向聴 Progress-only 寄与の実行コストと候補値を表示する。
pub fn format_two_shanten_progress_self_tsumo_cost(
    scope: TwoShantenSelfTsumoScope,
    cost: &TwoShantenProgressSelfTsumoCost,
    facts: Option<SelfTsumoFacts>,
) -> String {
    let mut lines = vec!["Two-shanten progress-only self-tsumo cost".to_string()];
    lines.push(format!(
        "  scope: {}",
        two_shanten_self_tsumo_scope_label(scope)
    ));
    lines.push(format!(
        "  two-shanten candidates: {}",
        cost.two_shanten_candidates
    ));
    lines.push(format!(
        "  evaluated candidates: {}",
        cost.diagnostic.candidates.len()
    ));
    lines.push(format!("  total: {}", format_elapsed(cost.total)));
    lines.extend(format_self_tsumo_facts(facts));
    for (candidate, (discard, elapsed)) in cost.diagnostic.candidates.iter().zip(&cost.candidates) {
        lines.push(format!(
            "  {}: {} ({})",
            discard.to_mjai_string(),
            format_self_tsumo_value_precise(candidate.progress_self_tsumo_value),
            format_elapsed(*elapsed),
        ));
    }
    lines.join("\n")
}

fn two_shanten_self_tsumo_scope_label(scope: TwoShantenSelfTsumoScope) -> &'static str {
    match scope {
        TwoShantenSelfTsumoScope::AllCandidates => "all",
        TwoShantenSelfTsumoScope::ForwardTargets => "forward-targets",
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    format!("{:.3} s", elapsed.as_secs_f64())
}

pub fn format_three_shanten_progress_self_tsumo_cost(
    cost: &bot_core::ThreeShantenProgressSelfTsumoCost,
    facts: Option<SelfTsumoFacts>,
) -> String {
    let mut lines = vec![
        "Three-shanten progress self-tsumo value".to_string(),
        "  same evaluator as the production three-shanten discard comparison".to_string(),
        "  3->2, 2->1 and 1->0: Progress only".to_string(),
        "  2-shanten discard selection: Progress self-tsumo value (existing comparator)"
            .to_string(),
        format!("  evaluated candidates: {}", cost.candidates.len()),
        format!(
            "  total elapsed: {:.3} ms",
            cost.total.as_secs_f64() * 1000.0
        ),
    ];
    lines.push(format!(
        "  memo hits / misses: two-shanten {} / {}, iishanten {} / {}, next-discard {} / {}",
        cost.memo.two_shanten_hits,
        cost.memo.two_shanten_misses,
        cost.memo.iishanten_hits,
        cost.memo.iishanten_misses,
        cost.memo.next_discard_hits,
        cost.memo.next_discard_misses
    ));
    lines.extend(format_self_tsumo_facts(facts));
    for (discard, value, elapsed) in &cost.candidates {
        lines.push(format!(
            "  {}: {}, elapsed: {:.3} ms",
            discard.to_mjai_string(),
            format_self_tsumo_value_precise(*value),
            elapsed.as_secs_f64() * 1000.0
        ));
    }
    lines.join("\n")
}

// cost 計測は比較対象の差を後から再計算できるよう、固定小数点の全桁を表示する。
fn format_self_tsumo_value_precise(scaled: Option<u64>) -> String {
    let Some(scaled) = scaled else {
        return UNKNOWN.to_string();
    };
    format!(
        "{}.{:06}",
        scaled / SELF_TSUMO_VALUE_SCALE,
        scaled % SELF_TSUMO_VALUE_SCALE
    )
}

// 2手先診断 (lookahead) の表示。通常表示は現在の打牌候補ごとの概要だけにして出力を短く保ち、
// verbose で各受け入れ牌の詳細と、その枝の将来打点を出す。この節の値は選択に一切使われない
// 解析専用の情報。
fn format_lookahead(
    lookahead: Option<&LookaheadDiagnostic>,
    value: Option<&ProspectiveLookaheadDiagnostic>,
    facts: Option<SelfTsumoFacts>,
    verbose: bool,
) -> Option<String> {
    let lookahead = lookahead?;
    if lookahead.candidates.is_empty() {
        return None;
    }

    let mut lines = vec!["Lookahead".to_string()];
    lines.extend(format_self_tsumo_facts(facts));
    for candidate in &lookahead.candidates {
        lines.extend(format_lookahead_candidate(
            candidate,
            value.and_then(|value| value.candidate(candidate.discard)),
            facts,
            verbose,
        ));
    }
    Some(lines.join("\n"))
}

// self-tsumo continuation の集計に使った局面共通の事実。候補ごとに変わらないので節の先頭で
// 1回だけ出す。材料が揃わない局面では新しい軸そのものを使っていないので、その旨だけを出す。
fn format_self_tsumo_facts(facts: Option<SelfTsumoFacts>) -> Vec<String> {
    let Some(facts) = facts else {
        return vec![format!("  self-tsumo continuation: {NOT_EVALUATED}")];
    };

    vec![
        "  self-tsumo continuation".to_string(),
        format!("    unknown tiles: {}", facts.unknown_tiles),
        format!("    current future own draws: {}", facts.own_future_draws),
    ]
}

fn format_lookahead_candidate(
    candidate: &DiscardLookaheadDiagnostic,
    value: Option<&ProspectiveDiscardValue>,
    facts: Option<SelfTsumoFacts>,
    verbose: bool,
) -> Vec<String> {
    let mut lines = vec![format!("  {}", candidate.discard.to_mjai_string())];

    // 向聴数を下げる仮想ツモと維持する仮想ツモを1行にまとめて、通常表示の長さを保つ。
    lines.push(format!(
        "    draws: {}, same-shanten {}",
        format_draw_summary(candidate, DrawTransition::Progress),
        format_draw_summary(candidate, DrawTransition::SameShanten),
    ));

    if !verbose {
        return lines;
    }

    // same-shanten の枝をテンパイまで追った場合だけ、その候補分の重み付き打点を1行で出す。
    // 追っていない診断では枝が値を持たないため、表示のために探索し直さず省く。
    if candidate
        .draws_with(DrawTransition::SameShanten)
        .any(|draw| {
            draw.variants
                .iter()
                .any(|variant| variant.downstream.is_some())
        })
    {
        lines.push(format!(
            "    same-shanten downstream value: {}",
            format_optional_value(candidate.same_shanten_downstream_value())
        ));
    }

    if candidate.draws.is_empty() {
        lines.push(format!("    {NONE}"));
    }
    for draw in &candidate.draws {
        lines.extend(format_lookahead_draw(
            draw,
            value.and_then(|value| value.draw(draw.draw)),
            DRAW_INDENT,
            facts.map(SelfTsumoStep::first),
        ));
    }
    lines
}

// 仮想ツモ枝1つ分の self-tsumo continuation を表示するための、その枝までの経路。
#[derive(Debug, Clone, Copy)]
struct SelfTsumoStep {
    facts: SelfTsumoFacts,
    // 1段目の手変わりツモの残枚数。手変わりの先の段だけが持つ。
    first_remaining: Option<u8>,
}

impl SelfTsumoStep {
    fn first(facts: SelfTsumoFacts) -> Self {
        Self {
            facts,
            first_remaining: None,
        }
    }

    // 手変わりの枝の先へ進んだ段。1段目のツモ牌の残枚数を経路確率へ持ち越す。
    fn after_same_shanten(self, remaining: u8) -> Self {
        Self {
            first_remaining: Some(remaining),
            ..self
        }
    }

    // この段の物理牌 variant 1つ分の経路。
    fn path(self, remaining: u8) -> Option<SelfTsumoPath> {
        match self.first_remaining {
            None => SelfTsumoPath::immediate(remaining, self.facts.unknown_tiles),
            Some(first) => {
                SelfTsumoPath::via_same_shanten(first, remaining, self.facts.unknown_tiles)
            }
        }
    }
}

// 仮想ツモ枝の見出しの字下げ。深い段はここから4つずつ下げて、どの段の枝かを字下げで示す。
const DRAW_INDENT: usize = 4;

fn format_optional_value(value: Option<u64>) -> String {
    value.map_or_else(|| UNKNOWN.to_string(), |value| value.to_string())
}

// 分類ごとの仮想ツモ牌の種類数と残枚数。
fn format_draw_summary(
    candidate: &DiscardLookaheadDiagnostic,
    transition: DrawTransition,
) -> String {
    let draws: Vec<_> = candidate.draws_with(transition).collect();
    let total_remaining: u32 = draws.iter().map(|draw| u32::from(draw.remaining)).sum();
    format!("{} types / {total_remaining} remaining", draws.len())
}

fn format_lookahead_draw(
    draw: &DrawLookaheadDiagnostic,
    value: Option<&ProspectiveDrawValue>,
    indent: usize,
    step: Option<SelfTsumoStep>,
) -> Vec<String> {
    let mut lines = vec![format!(
        "{:indent$}draw {}: {} remaining, shanten after draw {}, transition {:?}",
        "",
        draw.draw.to_mjai_string(),
        draw.remaining,
        draw.shanten_after_draw.min(),
        draw.transition,
    )];

    for variant in &draw.variants {
        lines.extend(format_lookahead_draw_variant(
            variant,
            value.and_then(|value| value.variant(variant.drawn_tile)),
            indent,
            step,
        ));
    }
    lines
}

// 仮想ツモ牌の物理牌 variant 1つ分。赤5と黒5では2手目の最良打牌も打点も変わり得るので、
// variant ごとに並べる。
fn format_lookahead_draw_variant(
    variant: &DrawVariantLookaheadDiagnostic,
    value: Option<&ProspectiveDrawVariantValue>,
    indent: usize,
    step: Option<SelfTsumoStep>,
) -> Vec<String> {
    let variant_indent = indent + 2;
    let detail = indent + 4;
    let mut lines = vec![format!(
        "{:variant_indent$}drawn {}: {} remaining",
        "",
        variant.drawn_tile.to_mjai_string(),
        variant.remaining
    )];

    let Some(next) = variant.next_discard.as_ref() else {
        lines.push(format!("{:detail$}next discard: {ABSENT}", ""));
        lines.extend(format_prospective_value(variant, value, detail));
        return lines;
    };
    let step = step.map(|step| (step, step.path(variant.remaining)));

    lines.push(format!(
        "{:detail$}next discard: {}",
        "",
        next.discard.to_mjai_string()
    ));
    lines.push(format!(
        "{:detail$}next shanten: {}",
        "",
        next.min_shanten_after_discard()
    ));
    lines.push(format!(
        "{:detail$}next acceptance: {} / {} types",
        "",
        next.acceptance_total_remaining(),
        next.acceptance_type_count()
    ));
    lines.push(format!(
        "{:detail$}next iishanten shape: {:?}",
        "", next.standard_iishanten_shape_after_discard
    ));
    // 2手目の打牌後がテンパイなら、その受け入れがそのまま最終待ちになる。
    if next.min_shanten_after_discard() == TENPAI_SHANTEN {
        lines.push(format!(
            "{:detail$}final wait: {}",
            "",
            format_wait_tiles(&next.acceptance_after_discard.tiles)
        ));
    }
    lines.extend(format_prospective_value(variant, value, detail));
    if let Some((_, path)) = step {
        lines.extend(format_self_tsumo_continuation(
            variant,
            value,
            path,
            step.map(|(step, _)| step.facts),
            detail,
        ));
    }
    lines.extend(format_lookahead_downstream(
        variant,
        detail,
        step.map(|(step, _)| step.after_same_shanten(variant.remaining)),
    ));
    lines
}

// テンパイへ到達した枝1つ分の self-tsumo continuation。閉形式の材料と結果をそのまま出し、
// テンパイでない枝とツモ打点を確定できない枝は理由だけを出す。
//
// 表示のために探索も点数計算もやり直さず、2手先評価が枝に持っている値だけを使う。
fn format_self_tsumo_continuation(
    variant: &DrawVariantLookaheadDiagnostic,
    value: Option<&ProspectiveDrawVariantValue>,
    path: Option<SelfTsumoPath>,
    facts: Option<SelfTsumoFacts>,
    indent: usize,
) -> Vec<String> {
    let is_tenpai = variant
        .next_discard
        .as_ref()
        .is_some_and(|next| next.min_shanten_after_discard() == TENPAI_SHANTEN);
    if !is_tenpai {
        return Vec::new();
    }

    let (Some(path), Some(facts)) = (path, facts) else {
        return vec![format!("{:indent$}tsumo continuation: {UNKNOWN}", "")];
    };
    let detail = indent + 2;
    let mut lines = vec![
        format!("{:indent$}tsumo continuation", ""),
        format!(
            "{:detail$}path probability: {}",
            "",
            format_probability(path.probability())
        ),
    ];

    let Some(terminal) = variant.tsumo_continuation else {
        lines.push(format!("{:detail$}terminal tenpai: {UNKNOWN}", ""));
        return lines;
    };

    let unknown = path.terminal_unknown_tiles(facts);
    let draws = path.terminal_own_future_draws(facts);
    lines.push(format!("{:detail$}terminal tenpai", ""));
    let terminal_detail = detail + 2;
    lines.push(format!(
        "{:terminal_detail$}mode: {}",
        "",
        offense_mode_label(value)
    ));
    lines.push(format!("{:terminal_detail$}unknown tiles: {unknown}", ""));
    lines.push(format!("{:terminal_detail$}future own draws: {draws}", ""));
    lines.push(format!(
        "{:terminal_detail$}winning variants: {}",
        "", terminal.winning_remaining
    ));
    lines.push(format!(
        "{:terminal_detail$}hit probability: {}",
        "",
        format_probability(bot_logic::tsumo_hit_probability(
            unknown,
            terminal.winning_remaining,
            draws
        ))
    ));
    lines.push(format!(
        "{:terminal_detail$}weighted tsumo payment: {}",
        "", terminal.weighted_total
    ));
    lines.push(format!(
        "{:terminal_detail$}continuation value: {}",
        "",
        format_self_tsumo_value(Some(terminal.expected_payment(unknown, draws)))
    ));
    lines.push(format!(
        "{:detail$}path continuation value: {}",
        "",
        format_self_tsumo_value(Some(path.expected_payment(facts, terminal)))
    ));
    lines
}

// テンパイ到達後にどちらの baseline で評価したか。攻撃モードは既存の将来打点診断が持つ値を
// そのまま読む。
fn offense_mode_label(value: Option<&ProspectiveDrawVariantValue>) -> String {
    match value.and_then(|value| value.outcome.evaluated()) {
        Some(tenpai) => format!("{:?}", tenpai.mode),
        None => UNKNOWN.to_string(),
    }
}

// 固定小数点の確率を小数表記へ直す。表示のためだけの変換で、比較にも選択にも使わない。
fn format_probability(scaled: u64) -> String {
    let fraction = (scaled % TSUMO_PROBABILITY_SCALE) * 1_000_000 / TSUMO_PROBABILITY_SCALE;
    format!("{}.{fraction:06}", scaled / TSUMO_PROBABILITY_SCALE)
}

// 確定しなかった確率を 0 で埋めずに unknown のまま出す。表記は既存 formatter をそのまま使う。
fn format_optional_probability(scaled: Option<u64>) -> String {
    match scaled {
        Some(scaled) => format_probability(scaled),
        None => UNKNOWN.to_string(),
    }
}

// 固定小数点の期待支払いを点数表記へ直す。表示のためだけの変換で、比較にも選択にも使わない。
pub(crate) fn format_self_tsumo_value(scaled: Option<u64>) -> String {
    let Some(scaled) = scaled else {
        return UNKNOWN.to_string();
    };
    let fraction = (scaled % SELF_TSUMO_VALUE_SCALE) * 1_000 / SELF_TSUMO_VALUE_SCALE;
    format!("{}.{fraction:03}", scaled / SELF_TSUMO_VALUE_SCALE)
}

// same-shanten の枝の先にある将来テンパイ。次段の枝は同じ formatter を字下げだけ変えて通す。
//
// この段の将来打点は2手先評価が持つ値そのもので、表示のために探索も点数計算もやり直さない。
fn format_lookahead_downstream(
    variant: &DrawVariantLookaheadDiagnostic,
    indent: usize,
    step: Option<SelfTsumoStep>,
) -> Vec<String> {
    let Some(downstream) = variant.downstream.as_ref() else {
        return Vec::new();
    };

    let mut lines = vec![format!(
        "{:indent$}downstream value: {}",
        "",
        format_optional_value(downstream.weighted_value())
    )];
    if downstream.draws.is_empty() {
        lines.push(format!("{:indent$}{NONE}", ""));
    }
    for draw in downstream.draws.iter() {
        lines.extend(format_lookahead_draw(draw, None, indent, step));
    }
    lines
}

// 現在聴牌をダマで継続した場合 (`現在聴牌 → 非和了ツモ → 最善打牌 → 再び聴牌`) の表示。
//
// 待ちが変わる枝も、ツモ切りで元の待ちを維持する枝も同じ枝集合に並べる。枝も次打牌も打点も
// 既存2手先評価 / 将来打点診断が持つ値そのもので、この節のために探索も点数計算もやり直さない。
// 通常表示は候補ごとの概要だけにして出力を短く保ち、verbose で枝ごとの詳細を出す。現時点では
// 打牌選択に接続していない観測値。
fn format_tenpai_continuation(
    continuation: Option<&TenpaiContinuationDiagnostic>,
    verbose: bool,
) -> Option<String> {
    let continuation = continuation?;
    if continuation.candidates.is_empty() {
        return None;
    }

    let mut lines = vec![
        "Tenpai continuation".to_string(),
        "  diagnostics only, not connected to discard selection".to_string(),
    ];
    for candidate in &continuation.candidates {
        lines.extend(format_tenpai_continuation_candidate(candidate, verbose));
    }
    Some(lines.join("\n"))
}

fn format_tenpai_continuation_candidate(
    candidate: &TenpaiContinuationCandidate,
    verbose: bool,
) -> Vec<String> {
    let mut lines = vec![
        format!("  {}", candidate.discard.to_mjai_string()),
        format!(
            "    current wait: {} / {} remaining",
            format_wait_tiles(&candidate.current_wait),
            candidate.current_wait_remaining()
        ),
        format!(
            "    continuation branches: {} / {} remaining",
            candidate.branches.len(),
            candidate.branch_remaining()
        ),
    ];
    lines.extend(format_tenpai_self_tsumo_comparison(&candidate.self_tsumo));

    if !verbose {
        return lines;
    }

    if candidate.branches.is_empty() {
        lines.push(format!("    {NONE}"));
    }
    for branch in &candidate.branches {
        lines.extend(format_tenpai_continuation_branch(branch));
    }
    lines
}

// 「今すぐリーチ」と、同じ1巡後の手変わりを3つの terminal mode で評価した値を並べる。
//
// 値は継続診断が既存 self-tsumo 確率模型で求めたものそのもので、表示のために評価をやり直さない。
// 評価できなかった値は 0 点にせず unknown として出す。
fn format_tenpai_self_tsumo_comparison(comparison: &TenpaiSelfTsumoComparison) -> Vec<String> {
    vec![
        "    self-tsumo comparison".to_string(),
        format!(
            "      reach now: {}",
            format_self_tsumo_value(comparison.reach_now)
        ),
        "      defer one draw".to_string(),
        format!(
            "        production policy: {}",
            format_self_tsumo_value(comparison.defer_production())
        ),
        format!(
            "        forced Reach: {}",
            format_self_tsumo_value(comparison.defer_forced_reach())
        ),
        format!(
            "        forced Damaten: {}",
            format_self_tsumo_value(comparison.defer_forced_damaten())
        ),
        format!(
            "        immediate Damaten tsumo: {}",
            format_self_tsumo_value(comparison.damaten_immediate_tsumo)
        ),
    ]
}

// 恒常フリテン確定 cohort の現在聴牌候補について、既存継続診断から再利用した self-tsumo
// 比較と diagnostics-only の timing を並べる。selected / runner-up を同じ候補欄で追えるよう、
// 通常打牌診断が持つ selected flag も牌種で対応付けて表示する。
fn format_current_tenpai_continuation(
    continuation: Option<&CurrentTenpaiContinuationDiagnostic>,
    normal_discard: Option<&DiscardDecisionDiagnostic>,
) -> Option<String> {
    let continuation = continuation?;
    if continuation.candidates.is_empty() {
        return None;
    }

    let mut lines = vec![
        "Current tenpai continuation".to_string(),
        "  diagnostics only, not connected to discard selection or Reach timing".to_string(),
    ];
    for candidate in &continuation.candidates {
        let selected = normal_discard.and_then(|normal_discard| {
            normal_discard
                .candidates
                .iter()
                .find(|normal| normal.evaluation.discard == candidate.discard)
                .map(|normal| normal.selected)
        });
        lines.extend(format_current_tenpai_continuation_candidate(
            candidate, selected,
        ));
    }
    Some(lines.join("\n"))
}

fn format_current_tenpai_continuation_candidate(
    candidate: &CurrentTenpaiContinuationCandidate,
    selected: Option<bool>,
) -> Vec<String> {
    vec![
        format!("  {}", candidate.discard.to_mjai_string()),
        format!("    selected: {}", format_optional_yes_no(selected)),
        format!(
            "    reach now: {}",
            format_self_tsumo_value(candidate.reach_now())
        ),
        "    defer one draw".to_string(),
        format!(
            "      forced Reach: {}",
            format_self_tsumo_value(candidate.defer_forced_reach())
        ),
        format!("    timing decision: {:?}", candidate.timing.decision),
        format!("    timing reason: {:?}", candidate.timing.reason),
        format!(
            "    timing self-tsumo value: {}",
            format_self_tsumo_value(candidate.timing_self_tsumo_value())
        ),
    ]
}

// 成立した継続枝1件。非和了ツモの物理牌から次の待ちと攻撃モードまでを1つの塊で並べ、
// 「どのツモで何を切るとどの待ちになるか」を追えるようにする。
fn format_tenpai_continuation_branch(branch: &TenpaiContinuationBranch) -> Vec<String> {
    let indent = DRAW_INDENT;
    let detail = indent + 2;
    let mut lines = vec![format!(
        "{:indent$}drawn {}: {} remaining ({}: {} remaining)",
        "",
        branch.drawn_tile().to_mjai_string(),
        branch.remaining(),
        branch.draw.to_mjai_string(),
        branch.draw_remaining
    )];

    lines.push(format!(
        "{:detail$}next discard: {}",
        "",
        branch
            .next_discard()
            .map_or_else(|| ABSENT.to_string(), |tile| tile.to_mjai_string())
    ));
    lines.push(format!(
        "{:detail$}new wait: {} / {} remaining / {} types",
        "",
        format_prospective_wait_tiles(branch.waits()),
        branch.wait_remaining(),
        branch.wait_type_count()
    ));
    lines.push(format!(
        "{:detail$}mode: {}",
        "",
        branch
            .offense_mode()
            .map_or_else(|| UNKNOWN.to_string(), |mode| format!("{mode:?}"))
    ));
    lines.push(format!(
        "{:detail$}prospective value: {}",
        "",
        format_optional_value(branch.prospective_value())
    ));
    lines
}

// 継続後の待ち。既存将来打点診断が持つ待ち牌種と残枚数そのままで、既存 lookahead の
// `final wait` と同じ形で並べる。
fn format_prospective_wait_tiles(waits: &[ProspectiveWaitValue]) -> String {
    if waits.is_empty() {
        return NONE.to_string();
    }
    waits
        .iter()
        .map(|wait| format!("{}({})", wait.winning_tile.to_mjai_string(), wait.remaining))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_wait_tiles(tiles: &[EffectiveAcceptanceTile]) -> String {
    if tiles.is_empty() {
        return NONE.to_string();
    }
    tiles
        .iter()
        .map(|tile| format!("{}({})", tile.tile.to_mjai_string(), tile.remaining))
        .collect::<Vec<_>>()
        .join(" ")
}

// 2手目の打牌後がテンパイの場合の将来打点。ダマ / リーチ両方の baseline の値をそのまま出し、
// 表示専用に打点を求め直さない。評価しなかった枝は理由だけを出す。
//
// `selection value` は打牌選択が実際に使った値で、2手先評価が持つ値そのもの。
fn format_prospective_value(
    variant: &DrawVariantLookaheadDiagnostic,
    value: Option<&ProspectiveDrawVariantValue>,
    indent: usize,
) -> Vec<String> {
    let mut lines = vec![format!(
        "{:indent$}selection value: {}",
        "",
        format_optional_value(variant.prospective_value)
    )];

    let Some(value) = value else {
        return lines;
    };

    match &value.outcome {
        ProspectiveOutcome::NoNextDiscard => {
            lines.push(format!("{:indent$}prospective value: {NONE}", ""));
        }
        ProspectiveOutcome::NotTenpai => {
            lines.push(format!(
                "{:indent$}prospective value: {NOT_EVALUATED} (not tenpai)",
                ""
            ));
        }
        ProspectiveOutcome::Unavailable(reason) => lines.push(format!(
            "{:indent$}prospective value: {UNKNOWN} ({})",
            "",
            prospective_unavailable_label(*reason)
        )),
        ProspectiveOutcome::Evaluated(tenpai) => {
            // 採用した baseline と、ダマ打点を確定値に使えるかどうかのロン可否を並べる。
            lines.push(format!(
                "{:indent$}prospective value ({:?}, can ron: {})",
                "",
                tenpai.mode,
                format_optional_yes_no(tenpai.can_ron)
            ));
            lines.extend(format_prospective_baseline("damaten", &tenpai.damaten));
            lines.extend(format_prospective_baseline("reach", &tenpai.reach));
        }
    }
    lines
}

// baseline 1つ分の将来打点。残枚数加重平均のあとに、和了牌の物理牌ごとの支払いを並べる。
fn format_prospective_baseline(label: &str, value: &ProspectiveBaselineValue) -> Vec<String> {
    let mut lines = vec![format!(
        "          {label}: {}",
        offense_value_label(value.weighted_average)
    )];
    for winning_tile in value.winning_tile_values() {
        lines.push(format!(
            "            {}: {} remaining / {}",
            winning_tile.winning_tile.to_mjai_string(),
            winning_tile.remaining,
            prospective_value_label(winning_tile.value)
        ));
    }
    lines
}

fn prospective_value_label(value: TenpaiVariantValue) -> String {
    match value {
        TenpaiVariantValue::Known {
            payment,
            is_yakuman: true,
            ..
        } => format!("{} yakuman", payment.total()),
        TenpaiVariantValue::Known { payment, .. } => payment.total().to_string(),
        TenpaiVariantValue::NoYaku => "no yaku".to_string(),
        TenpaiVariantValue::Unknown(reason) => {
            format!("{UNKNOWN} ({})", prospective_unknown_reason_label(reason))
        }
    }
}

fn prospective_unknown_reason_label(reason: TenpaiVariantUnknownReason) -> String {
    match reason {
        TenpaiVariantUnknownReason::IndeterminateBonusHan => "indeterminate".to_string(),
        TenpaiVariantUnknownReason::Scoring(error) => format!("scoring error: {error}"),
        TenpaiVariantUnknownReason::MissingPayment => "no payment".to_string(),
    }
}

fn prospective_unavailable_label(reason: ProspectiveUnavailable) -> &'static str {
    match reason {
        ProspectiveUnavailable::CompletedHand => "completed hand",
    }
}

fn format_push_pull(
    inputs: Option<&PushPullInputs>,
    decision: Option<&PushPullDecision>,
) -> String {
    let mut lines = vec!["Push/Pull".to_string()];

    if inputs.is_none() && decision.is_none() {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    }

    if let Some(decision) = decision {
        lines.push(format!("  mode: {:?}", decision.mode));
        lines.push(format!("  reason: {:?}", decision.reason));
    }

    if let Some(inputs) = inputs {
        lines.push(format!(
            "  opponent reach count: {}",
            inputs.opponent_reach_count
        ));
        lines.push(format!("  dealer reacher: {}", inputs.dealer_reacher));
        lines.push(format!("  self dealer: {}", inputs.self_dealer));
        if let Some(zero) = inputs.selected_normal_discard_open_hand_exact_zero_risk {
            lines.push(format!(
                "  normal discard open-hand exact zero ron risk: {zero}"
            ));
        }

        if let Some(risk) = inputs.iishanten_reach_ron_risk
            && let Some(exact) = risk.exact
            && let Some((tile, evidence)) = exact.safer_tied_discard
        {
            lines.push(format!(
                "  safer attack-equivalent iishanten discard: {} (R/T: {} / {}; normal {}: {} / {})",
                tile.to_mjai_string(), evidence.ron_capable_weight, evidence.tenpai_weight,
                risk.selected_discard.to_mjai_string(), exact.selected.ron_capable_weight, exact.selected.tenpai_weight,
            ));
        }

        match inputs.offense.as_ref() {
            None => lines.push(format!("  offense: {NONE}")),
            Some(offense) => {
                lines.push("  offense".to_string());
                lines.push(format!(
                    "    min shanten after discard: {}",
                    offense.min_shanten_after_discard
                ));
                lines.push(format!(
                    "    acceptance: {} / {} types",
                    offense.acceptance_total_remaining, offense.acceptance_type_count
                ));
                lines.push(format!(
                    "    standard iishanten shape: {:?}",
                    offense.standard_iishanten_shape_after_discard
                ));
                // 押し引きが強いテンパイを判定するときに見る事実。テンパイにならない打牌では出ない。
                match offense.tenpai_wait_after_discard.as_ref() {
                    None => lines.push(format!("    tenpai wait after discard: {NONE}")),
                    Some(wait) => {
                        lines.push("    tenpai wait after discard".to_string());
                        lines.push(format!(
                            "      live wait: {} remaining / {} types",
                            wait.tsumo_remaining, wait.tsumo_type_count
                        ));
                        lines.push(format!(
                            "      permanent furiten: {}",
                            permanent_furiten_label(wait.permanent_furiten)
                        ));
                        lines.push(format!(
                            "      ron: {}",
                            format_optional_yes_no(wait.can_ron)
                        ));
                    }
                }
                lines.extend(format_tenpai_offense_value(offense, inputs.dealer_reacher));
                lines.extend(format_iishanten_forward_metrics(offense, inputs));
                lines.push(format!(
                    "    dora after discard: {}",
                    offense.dora_count_after_discard
                ));
                lines.push(format!(
                    "    red dora after discard: {}",
                    offense.red_dora_count_after_discard
                ));
                lines.push(format!(
                    "    value honor han proxy after discard: {}",
                    offense.value_honor_han_proxy_after_discard
                ));
                lines.push(format!(
                    "    simple value proxy after discard: {}",
                    offense.simple_value_proxy_after_discard()
                ));
            }
        }
    }

    lines.join("\n")
}

// 攻撃継続時の確定打点と、それによって決まった強いテンパイの条件。判断に使った値そのもので、
// 表示専用に打点や threshold を求め直さない。打牌後がテンパイでない場合と恒常フリテンの場合は
// 打点を評価していないので、その旨だけを出す。
fn format_tenpai_offense_value(
    offense: &PushPullOffenseState,
    dealer_reacher: bool,
) -> Vec<String> {
    let mut lines = match offense.tenpai_offense_value_after_discard {
        None => vec![format!("    tenpai offense value: {NOT_EVALUATED}")],
        Some(TenpaiOffenseValue { mode, value }) => vec![
            "    tenpai offense value".to_string(),
            format!("      offense mode: {mode:?}"),
            format!("      weighted average: {}", offense_value_label(value)),
            format!("      weighted total: {}", weighted_total_label(value)),
        ],
    };

    lines.push(format!(
        "    strong tenpai requirement: {}",
        strong_tenpai_requirement_label(offense.strong_tenpai_requirement(dealer_reacher))
    ));
    lines
}

// 通常打牌選択が選んだ打牌が1向聴の場合の前方集計値。選択が使った値をそのまま出し、表示用に
// 2手先探索も打点集計もやり直さない。打牌後が1向聴でなければ持っていない。
//
// `weighted prospective value` は将来テンパイの確定打点を1手目・和了牌の残枚数で重み付けした
// 合計で、確定できない枝がある場合と集計対象の枝が無い場合は `unknown`。平均へ正規化した値でも
// 完全な EV でもない。forward metrics は configured horizon の通常打牌選択の値で、押し引きが一向聴の
// threshold と比べるのは選択候補を UNTIL_RYUKYOKU で評価し直した
// `push/pull expected self-tsumo value (until ryukyoku)` だけ。
// 明確な threat が無い局面では Push/Fold 用の値を評価しないので、その旨だけを出す。
fn format_iishanten_forward_metrics(
    offense: &PushPullOffenseState,
    inputs: &PushPullInputs,
) -> Vec<String> {
    let mut lines = Vec::new();
    if offense.min_shanten_after_discard == 1 {
        let clear_threat =
            inputs.opponent_reach_count >= 1 || inputs.has_actionable_open_hand_threat();
        lines.push(format!(
            "    push/pull expected self-tsumo value (until ryukyoku): {}",
            if clear_threat {
                format_self_tsumo_value(offense.iishanten_push_pull_expected_self_tsumo_value())
            } else {
                NOT_EVALUATED.to_string()
            }
        ));
    }
    let Some(metrics) = offense.iishanten_forward_metrics else {
        lines.push(format!("    iishanten forward metrics: {NONE}"));
        return lines;
    };

    lines.extend([
        "    iishanten forward metrics".to_string(),
        format!(
            "      expected self-tsumo value: {}",
            format_self_tsumo_value(metrics.expected_self_tsumo_value)
        ),
        format!(
            "      weighted prospective value: {}",
            prospective_total_label(metrics.prospective_value)
        ),
        format!(
            "      weighted tenpai wait: {}",
            format_tenpai_wait(metrics.tenpai_wait)
        ),
    ]);
    lines
}

fn prospective_total_label(total: Option<u64>) -> String {
    match total {
        Some(total) => total.to_string(),
        None => UNKNOWN.to_string(),
    }
}

fn offense_value_label(value: OffenseValue) -> String {
    match value.average_total() {
        Some(total) => total.to_string(),
        None => UNKNOWN.to_string(),
    }
}

fn weighted_total_label(value: OffenseValue) -> String {
    match value.weighted_total() {
        Some(total) => total.to_string(),
        None => UNKNOWN.to_string(),
    }
}

// 押すために要求する条件。exact 打点を使う局面は残枚数加重合計、使えない局面は待ち枚数を出す。
fn strong_tenpai_requirement_label(requirement: Option<StrongTenpaiRequirement>) -> String {
    match requirement {
        Some(StrongTenpaiRequirement::WeightedTotal(min_total)) => {
            format!("weighted total >= {min_total}")
        }
        Some(StrongTenpaiRequirement::LiveWait(min_remaining)) => {
            format!("live wait >= {min_remaining}")
        }
        None => ABSENT.to_string(),
    }
}

// リーチ判断。通常打牌 selection が選んだ打牌と、その打牌後のテンパイの待ち・フリテンを
// そのまま出す。表示専用に待ちやフリテンを求め直さない。
fn format_reach(reach: Option<&ReachDecisionDiagnostic>) -> String {
    let mut lines = vec!["Reach".to_string()];

    let Some(reach) = reach else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  evaluated".to_string());
    lines.push(format!(
        "  base decision: {}",
        yes_no(reach.base_selects_reach())
    ));
    lines.push(format!("  base reason: {:?}", reach.reason));
    match reach.selected_discard.as_ref() {
        Some(action) => lines.push(format!("  selected discard: {}", action_label(action))),
        None => lines.push(format!("  selected discard: {NONE}")),
    }
    lines.push(format!(
        "  shanten: {}",
        reach
            .shanten_after_discard
            .map_or_else(|| ABSENT.to_string(), |shanten| shanten.to_string())
    ));

    let Some(tenpai) = reach.tenpai_wait.as_ref() else {
        return lines.join("\n");
    };

    // ツモ和了できる待ち。選ばれた打牌評価の受け入れそのもので、見え牌を反映済み。
    lines.push(format!(
        "  live wait: {} remaining / {} types",
        tenpai.tsumo_remaining, tenpai.tsumo_type_count
    ));
    lines.push(format!(
        "  permanent furiten: {}",
        permanent_furiten_label(tenpai.permanent_furiten())
    ));
    lines.push(format!(
        "  history furiten after discard: {}",
        format_history_furiten_after_discard(tenpai)
    ));
    lines.push(format!(
        "  ron: {}",
        format_optional_yes_no(tenpai.can_ron())
    ));
    lines.push(format!(
        "  tenpai waits: {}",
        format_tile_types(&tenpai.structural_waits)
    ));
    lines.push(format!(
        "  live tenpai waits: {}",
        format_tile_types(&tenpai.live_waits)
    ));
    lines.push(format!(
        "  discarded waits: {}",
        format_discarded_waits(tenpai)
    ));
    lines.extend(format_damaten_value(reach.damaten_value.as_ref()));
    lines.extend(format_reach_timing(reach.timing.as_ref()));

    lines.join("\n")
}

// base policy がリーチを選んだ場合に、そのリーチを今回宣言するかどうかの判断。
//
// base の decision / reason はこの節が上書きしない。恒常フリテンが確定した聴牌以外は評価対象
// ではないので、その旨だけを出して self-tsumo 比較を行わない。値は production が実際に比べた
// ものそのもので、表示のために評価をやり直さない。
fn format_reach_timing(timing: Option<&ReachTimingDiagnostic>) -> Vec<String> {
    let Some(timing) = timing else {
        return Vec::new();
    };

    let mut lines = vec![
        "  timing".to_string(),
        format!("    decision: {:?}", timing.decision),
        format!("    reason: {:?}", timing.reason),
    ];
    if matches!(
        timing.reason,
        ReachTimingReason::NotPermanentFuriten
            | ReachTimingReason::NonFuritenBadWaitHeuristicNotEligible
    ) {
        return lines;
    }

    lines.push(format!(
        "    reach now: {}",
        format_self_tsumo_value(timing.reach_now)
    ));
    lines.push("    defer one draw".to_string());
    lines.push(format!(
        "      forced Reach: {}",
        format_self_tsumo_value(timing.defer_forced_reach)
    ));
    lines
}

// ダマ打点による production の結論。判断に使った値そのもので、表示専用に打点を求め直さない。
// ダマでロンできない場合とロン可否が unknown の場合は評価していないので、その旨だけを出す。
//
// 待ちごとの打点は、リーチ Ron baseline と並べて比べられる `Reach / Damaten comparison` の
// ダマ baseline が出す。同じ値をこの節でも並べない。
fn format_damaten_value(damaten: Option<&DamatenValueDiagnostic>) -> Vec<String> {
    let Some(damaten) = damaten else {
        return vec![format!("  damaten value: {NONE}")];
    };

    vec![format!("  damaten verdict: {:?}", damaten.verdict)]
}

// Reach / Damaten の判断材料をまとめた統合表示。
//
// self-tsumo と Ron は単位の違う別の軸なので、節の中でも別の軸として並べる。self-tsumo は
// 自摸確率を含んだ期待支払い、Ron baseline は「その待ちで和了した場合の支払い」で、ロンの
// 発生確率を含まない。したがって2つを足した合計も、どちらを選ぶかの結論も出さない。
//
// self-tsumo と production facts は判断と既存診断が持つ値そのままで、この節のために探索も集計も
// やり直さない。リーチ Ron baseline だけは診断が評価した観測値で、表示側で求め直さない。
fn format_reach_damaten_comparison(
    comparison: Option<&ReachDamatenComparisonDiagnostic>,
) -> String {
    let mut lines = vec!["Reach / Damaten comparison".to_string()];

    let Some(comparison) = comparison else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  diagnostics only, not connected to the Reach / Damaten decision".to_string());
    match comparison.selected_discard.as_ref() {
        Some(action) => lines.push(format!("  discard: {}", action_label(action))),
        None => lines.push(format!("  discard: {NONE}")),
    }

    lines.push("  production".to_string());
    lines.push(format!("    reason: {:?}", comparison.production_reason));
    lines.push(format!(
        "    selected: {}",
        yes_no(comparison.production_should_reach)
    ));

    lines.extend(format_comparison_self_tsumo(comparison));
    lines.extend(format_comparison_ron(comparison));

    lines.join("\n")
}

// 確率込みの期待ツモ支払い。継続診断が持つ値そのもので、2手先探索を要求していない局面と選んだ
// 打牌に対応する継続候補が無い局面では材料が無いことだけを出す。
fn format_comparison_self_tsumo(comparison: &ReachDamatenComparisonDiagnostic) -> Vec<String> {
    let Some(self_tsumo) = comparison.self_tsumo else {
        return vec![format!("  self-tsumo: {UNAVAILABLE}")];
    };

    vec![
        "  self-tsumo (expected tsumo payment)".to_string(),
        format!(
            "    reach now: {}",
            format_self_tsumo_value(self_tsumo.reach_now)
        ),
        "    defer one draw".to_string(),
        format!(
            "      production policy: {}",
            format_self_tsumo_value(self_tsumo.defer_production())
        ),
        format!(
            "      forced Reach: {}",
            format_self_tsumo_value(self_tsumo.defer_forced_reach())
        ),
        format!(
            "      forced Damaten: {}",
            format_self_tsumo_value(self_tsumo.defer_forced_damaten())
        ),
        format!(
            "      immediate Damaten tsumo: {}",
            format_self_tsumo_value(self_tsumo.damaten_immediate_tsumo)
        ),
    ]
}

// 和了した場合の支払い。ロンの発生確率を含まないので、self-tsumo の期待支払いとは足さない。
//
// リーチ側は「今リーチしてその待ちでロンした場合」の最低保証打点、ダマ側は production 判断が
// 評価したダマ打点そのもの。どちらもロンできない局面とロン可否が unknown の局面は評価して
// いないので、0 点ではなく評価していないことを出す。
fn format_comparison_ron(comparison: &ReachDamatenComparisonDiagnostic) -> Vec<String> {
    let mut lines = vec![
        "  Ron (payment when winning, no ron probability)".to_string(),
        format!("    reach legal: {}", yes_no(comparison.reach_legal)),
    ];
    lines.extend(format_reach_ron_baseline(
        comparison.reach_ron_baseline.as_ref(),
    ));
    lines.push(format!(
        "    can ron: {}",
        format_optional_yes_no(comparison.can_ron)
    ));
    lines.extend(format_damaten_ron_baseline(
        comparison.damaten_ron_value.as_ref(),
    ));
    lines.extend(format_ron_opportunity(comparison.ron_opportunity.as_ref()));
    lines
}

// 待ちが公開情報上どう見えるかの structural facts。ロン確率でも放銃率でもなく、既存 Defense
// helper の観測値そのままを並べる。
//
// 実際にロンできない局面 (フリテン・ロン可否 unknown) では診断が構築されないので、0 として
// 扱わず評価していないことだけを出す。
fn format_ron_opportunity(opportunity: Option<&RonOpportunityDiagnostic>) -> Vec<String> {
    let Some(opportunity) = opportunity else {
        return vec![format!("    opportunity: {UNAVAILABLE}")];
    };

    let mut lines = vec!["    opportunity (structural facts, no ron probability)".to_string()];
    if opportunity.waits.is_empty() {
        lines.push(format!("      waits: {NONE}"));
    }
    for wait in &opportunity.waits {
        lines.extend(format_ron_opportunity_wait(wait));
    }
    lines.extend(format_ron_opportunity_external_threats(
        &opportunity.external_threats,
    ));
    lines
}

// 生きている待ち牌1種。赤5 / 黒5は同じ牌種として1件にまとめる。
fn format_ron_opportunity_wait(wait: &RonOpportunityWaitDiagnostic) -> Vec<String> {
    let mut lines = vec![
        format!("      wait {}", wait.tile.to_mjai_string()),
        format!("        live copies: {}", wait.live_copies),
    ];
    lines.extend(format_reach_public_safety(
        wait.reach_public_safety.as_ref(),
    ));
    lines.push("        if Damaten".to_string());
    lines.push(format!(
        "          declaration visible: {}",
        yes_no(wait.damaten_declaration_visible)
    ));
    lines
}

// リーチを宣言した場合の公開 safety evidence。リーチが合法でない局面では評価しない。
fn format_reach_public_safety(safety: Option<&ReachPublicSafetyEvidence>) -> Vec<String> {
    let Some(safety) = safety else {
        return vec![format!("        if Reach: {UNAVAILABLE}")];
    };

    let mut lines = vec![
        "        if Reach".to_string(),
        format!(
            "          declaration visible: {}",
            yes_no(safety.declaration_visible)
        ),
        format!("          genbutsu: {}", yes_no(safety.genbutsu)),
    ];
    if let Some(suited) = safety.suited {
        lines.push("          suited safety".to_string());
        lines.push(format!("            suji: {:?}", suited.suji_rank));
        lines.push(format!("            wall: {:?}", suited.wall_rank));
        lines.push(format!("            combined: {:?}", suited.legacy_rank()));
    }
    if let Some(honor) = safety.honor {
        lines.push("          honor safety".to_string());
        lines.push(format!("            rank: {:?}", honor.rank));
        lines.push(format!("            visible: {}", honor.visible_count));
    }
    lines
}

// 他家 threat の存在。既存 classification の観測値そのもので、確率へは変換しない。
fn format_ron_opportunity_external_threats(threats: &RonOpportunityExternalThreats) -> Vec<String> {
    vec![
        "      external threats".to_string(),
        format!(
            "        reached opponents: {}",
            format_threat_players(&threats.reached_opponents)
        ),
        format!(
            "        high open-hand targets: {}",
            format_threat_players(&threats.actionable_open_hand_targets)
        ),
    ]
}

// 席数と、0 人でない場合はその席番号。数と席番号を取り違えないよう別に書く。
fn format_threat_players(players: &[usize]) -> String {
    if players.is_empty() {
        return players.len().to_string();
    }

    let ids: Vec<String> = players.iter().map(usize::to_string).collect();
    format!("{} (players {})", players.len(), ids.join(", "))
}

// リーチしてロン和了した場合の最低保証打点。リーチ1翻を含み、一発・裏ドラ・河底は含まない。
// 集約は押し引きの攻撃打点と同じ残枚数加重で、赤5 / 黒5は別 variant のまま並べる。
fn format_reach_ron_baseline(baseline: Option<&ReachRonBaselineDiagnostic>) -> Vec<String> {
    let Some(baseline) = baseline else {
        return vec![format!("    reach baseline: {UNAVAILABLE}")];
    };

    let mut lines = vec![
        "    reach baseline".to_string(),
        format!(
            "      weighted average: {}",
            offense_value_label(baseline.value)
        ),
        format!(
            "      weighted total: {}",
            weighted_total_label(baseline.value)
        ),
    ];
    for winning_tile in baseline.winning_tile_values() {
        lines.push(format!(
            "      {}: {} remaining / {}",
            winning_tile.winning_tile.to_mjai_string(),
            winning_tile.remaining,
            match winning_tile.total {
                Some(total) => total.to_string(),
                None => UNKNOWN.to_string(),
            }
        ));
    }
    lines
}

// ダマのままロン和了した場合の打点。production 判断が評価した診断そのもので、表示のために
// 点数計算をやり直さない。
fn format_damaten_ron_baseline(damaten: Option<&DamatenValueDiagnostic>) -> Vec<String> {
    let Some(damaten) = damaten else {
        return vec![format!("    damaten baseline: {UNAVAILABLE}")];
    };

    let mut lines = vec![
        "    damaten baseline".to_string(),
        format!("      verdict: {:?}", damaten.verdict),
    ];
    for winning_tile in damaten.winning_tile_values() {
        lines.push(format!(
            "      {}: {} remaining / {}",
            winning_tile.winning_tile.to_mjai_string(),
            winning_tile.remaining,
            damaten_value_label(winning_tile.value)
        ));
    }
    lines
}

fn damaten_value_label(value: DamatenValue) -> String {
    match value {
        DamatenValue::Known {
            payment,
            is_yakuman: true,
        } => format!("{} yakuman", payment.total()),
        DamatenValue::Known { payment, .. } => payment.total().to_string(),
        DamatenValue::NoYaku => "no yaku".to_string(),
        DamatenValue::Unknown => UNKNOWN.to_string(),
    }
}

pub(crate) fn format_defense(defense: Option<&DefenseDecisionDiagnostic>) -> String {
    let mut lines = vec!["Defense".to_string()];

    let Some(defense) = defense else {
        lines.push(format!("  {NOT_EVALUATED}"));
        return lines.join("\n");
    };

    lines.push("  evaluated".to_string());

    let Some(selected) = defense.selected.as_ref() else {
        lines.push(format!("  selected: {NONE}"));
        return lines.join("\n");
    };

    lines.push(format!("  selected action: {}", selected.selected_action));
    lines.push(format!("  selected kind: {:?}", selected.selected_kind));
    lines.push(format!(
        "  opponent reach count: {}",
        selected.opponent_reach_count
    ));
    lines.push(format!(
        "  genbutsu: {}",
        selected.selected_genbutsu_for_all
    ));
    lines.push(format!(
        "  honor safety: {}",
        optional(selected.selected_honor_safety_rank)
    ));
    lines.push(format!(
        "  opponent honor value: {}",
        optional(selected.selected_opponent_honor_value)
    ));
    lines.push(format!("  wall: {}", optional(selected.selected_wall_rank)));
    lines.push(format!(
        "  suji: {}",
        optional(selected.selected_suji_for_all_reached)
    ));
    lines.push(format!(
        "  suji safety: {}",
        optional(selected.selected_suji_safety_rank_for_all_reached)
    ));
    lines.push(format!(
        "  suited safety: {}",
        optional(selected.selected_suited_safety_rank)
    ));
    lines.push(format!(
        "  ron capable weight: {}",
        optional(
            selected
                .selected_ron_risk_evidence()
                .map(|evidence| evidence.ron_capable_weight)
        )
    ));
    lines.push(format!(
        "  tenpai weight: {}",
        optional(
            selected
                .selected_ron_risk_evidence()
                .map(|evidence| evidence.tenpai_weight)
        )
    ));
    if let Some(evidence) = selected
        .selected_player_ron_risk_evidence
        .as_ref()
        .filter(|evidence| evidence.len() > 1)
    {
        for player in evidence {
            lines.push(format!(
                "  player {} ron risk: {} / {}",
                player.player, player.evidence.ron_capable_weight, player.evidence.tenpai_weight
            ));
        }
    }

    lines.join("\n")
}

pub(crate) fn format_defense_candidates(
    defense: Option<&DefenseDecisionDiagnostic>,
) -> Option<String> {
    let defense = defense?;
    if defense.candidates.is_empty() {
        return None;
    }

    let mut blocks = vec!["Defense candidates".to_string()];
    for candidate in &defense.candidates {
        blocks.push(format_defense_candidate(candidate));
    }
    Some(blocks.join("\n\n"))
}

fn format_defense_candidate(candidate: &DefenseCandidateDiagnostic) -> String {
    let mut lines = vec![action_label(&candidate.action)];

    lines.push(format!("  selected: {}", yes_no(candidate.selected)));
    lines.push(format!("  genbutsu: {}", candidate.genbutsu_for_all));
    lines.push(format!(
        "  honor safety: {}",
        optional(candidate.honor_safety_rank)
    ));
    lines.push(format!(
        "  opponent honor value: {}",
        optional(candidate.opponent_honor_value)
    ));
    lines.push(format!("  wall: {}", optional(candidate.wall_rank)));
    lines.push(format!(
        "  suji: {}",
        optional(candidate.suji_for_all_reached)
    ));
    lines.push(format!(
        "  suji safety: {}",
        optional(candidate.suji_safety_rank_for_all_reached)
    ));
    lines.push(format!(
        "  suited safety: {}",
        optional(candidate.suited_safety_rank)
    ));
    lines.push(format!(
        "  ron capable weight: {}",
        optional(
            candidate
                .ron_risk_evidence()
                .map(|evidence| evidence.ron_capable_weight)
        )
    ));
    lines.push(format!(
        "  tenpai weight: {}",
        optional(
            candidate
                .ron_risk_evidence()
                .map(|evidence| evidence.tenpai_weight)
        )
    ));
    if let Some(evidence) = candidate
        .player_ron_risk_evidence
        .as_ref()
        .filter(|evidence| evidence.len() > 1)
    {
        for player in evidence {
            lines.push(format!(
                "  player {} ron risk: {} / {}",
                player.player, player.evidence.ron_capable_weight, player.evidence.tenpai_weight
            ));
        }
    }

    lines.join("\n")
}

// 通常打牌 selector が選んだ打牌について、単独リーチ相手への structural expected deal-in loss。
//
// 既存 `R/T` と同じ行にまとめて、比率と期待損失を並べて読めるようにする。表示の百分率と小数は
// どちらも整数 evidence から作る派生値で、比較・集計の source of truth は整数のままである。
// 期待損失を確定できない場合は理由をそのまま出し、0 点や最低打点で埋めない。
fn format_structural_expected_deal_in_loss(
    diagnostic: Option<&StructuralExpectedDealInLossDiagnostic>,
) -> Option<String> {
    let diagnostic = diagnostic?;
    let mut lines = vec![
        "Selected discard structural deal-in risk".to_string(),
        format!("  discard: {}", diagnostic.discard.to_mjai_string()),
        format!("  player {}:", diagnostic.player),
    ];

    match diagnostic.ron_risk {
        Some(risk) => {
            lines.push(format!(
                "    ron capable weight: {}",
                risk.ron_capable_weight
            ));
            lines.push(format!("    tenpai weight: {}", risk.tenpai_weight));
            lines.push(format!(
                "    structural ron risk: {}",
                format_ratio_percent(risk.ron_capable_weight, risk.tenpai_weight)
            ));
        }
        None => {
            lines.push(format!("    ron capable weight: {ABSENT}"));
            lines.push(format!("    tenpai weight: {ABSENT}"));
            lines.push(format!("    structural ron risk: {ABSENT}"));
        }
    }

    match &diagnostic.expected_loss {
        Ok(evidence) => {
            lines.push(format!(
                "    loss weighted sum: {}",
                evidence.loss_weighted_sum
            ));
            lines.push(format!(
                "    ura arrangement weight: {}",
                evidence.ura_arrangement_weight
            ));
            lines.push(format!(
                "    structural expected deal-in loss: {}",
                format_expected_loss(evidence)
            ));
        }
        Err(unavailable) => {
            lines.push(format!("    loss weighted sum: {ABSENT}"));
            lines.push(format!("    ura arrangement weight: {ABSENT}"));
            lines.push(format!(
                "    structural expected deal-in loss: {UNAVAILABLE} ({unavailable:?})"
            ));
        }
    }
    lines.push(format!(
        "    enumerated states: {} (scoring evaluations: {}, elapsed: {})",
        diagnostic.metrics.ron_capable_states,
        diagnostic.metrics.scoring_evaluations,
        format_elapsed(diagnostic.metrics.elapsed)
    ));

    Some(lines.join("\n"))
}

// 表示専用の期待損失 [点]。整数分子と整数分母から小数第1位まで作る。
fn format_expected_loss(evidence: &StructuralExpectedDealInLossEvidence) -> String {
    match evidence.weight_denominator() {
        Some(denominator) => format_fixed_point(evidence.loss_weighted_sum, denominator, 1),
        None => UNAVAILABLE.to_string(),
    }
}

// 表示専用の百分率。分母が 0 の場合は比率を推測しない。
fn format_ratio_percent(numerator: u128, denominator: u128) -> String {
    match numerator.checked_mul(100) {
        Some(numerator) => format!("{}%", format_fixed_point(numerator, denominator, 2)),
        None => UNAVAILABLE.to_string(),
    }
}

// 整数の分子・分母から固定小数点の表示文字列を作る。浮動小数点を経由しない。
//
// 分母が 0、または桁合わせが `u128` に収まらない場合は、値を推測せず unavailable にする。
fn format_fixed_point(numerator: u128, denominator: u128, decimals: u32) -> String {
    let scale = 10u128.pow(decimals);
    let Some(scaled) = numerator
        .checked_mul(scale)
        .and_then(|scaled| scaled.checked_div(denominator))
    else {
        return UNAVAILABLE.to_string();
    };
    format!(
        "{}.{:0width$}",
        scaled / scale,
        scaled % scale,
        width = decimals as usize
    )
}

// actionable OpenHandThreat 相手に対する防御 safety。診断が持つ pure helper の結果をそのまま出し、
// 表示用に安全度を計算し直さない。target がいない局面は候補を出さず、target なしと分かる表示に
// する。`selected` は production selector が選んだ結果そのもので、表示側で選び直さない。
pub(crate) fn format_open_hand_defense(open_hand_defense: &OpenHandDefenseDiagnostic) -> String {
    let mut header = vec![
        "OpenHand defense".to_string(),
        format!("  targets: {}", format_targets(&open_hand_defense.targets)),
    ];
    match open_hand_defense.selected.as_ref() {
        Some(selected) => {
            header.push(format!(
                "  selected action: {}",
                action_label(&selected.selected_action)
            ));
            header.push(format!(
                "  selected category: {:?}",
                selected.selected_category
            ));
            if let Some(evidence) = &selected.selected_player_ron_risk_evidence {
                for player in evidence {
                    header.push(format!(
                        "  player {} ron risk: {} / {}",
                        player.player,
                        player.evidence.ron_capable_weight,
                        player.evidence.tenpai_weight
                    ));
                }
            }
        }
        None => header.push(format!("  selected: {NONE}")),
    }

    let mut blocks = vec![header.join("\n")];
    for candidate in &open_hand_defense.candidates {
        blocks.push(format_open_hand_defense_candidate(candidate));
    }
    blocks.join("\n\n")
}

fn format_targets(targets: &[usize]) -> String {
    if targets.is_empty() {
        return NONE.to_string();
    }
    targets
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_open_hand_defense_candidate(candidate: &OpenHandDefenseCandidateDiagnostic) -> String {
    let mut lines = vec![action_label(&candidate.action)];

    lines.push(format!("  selected: {}", yes_no(candidate.selected)));
    lines.push(format!(
        "  discarded by all targets: {}",
        yes_no(candidate.discarded_by_all_targets)
    ));
    lines.push(format!(
        "  ron safe for all targets: {}",
        yes_no(candidate.ron_safe_for_all_targets)
    ));
    if candidate.same_hand_passed_for_all_targets {
        lines.push("  same hand passed for all targets: yes".to_string());
    }
    for target in &candidate.targets {
        lines.push(format!(
            "  discarded by target[{}]: {}",
            target.player,
            yes_no(target.discarded_by_target)
        ));
        lines.push(format!(
            "  ron safe[{}]: {}",
            target.player,
            yes_no(target.ron_safe)
        ));
        if target.same_hand_passed {
            lines.push(format!("  same hand passed[{}]: yes", target.player));
        }
    }
    if let Some(evidence) = &candidate.player_ron_risk_evidence {
        for player in evidence {
            lines.push(format!(
                "  player {} ron risk: {} / {}",
                player.player, player.evidence.ron_capable_weight, player.evidence.tenpai_weight
            ));
        }
    }
    lines.push(format!(
        "  honor safety: {}",
        optional(candidate.honor_safety_rank)
    ));
    lines.push(format!(
        "  opponent honor value: {}",
        optional(candidate.opponent_honor_value)
    ));
    lines.push(format!("  wall: {}", optional(candidate.wall_rank)));
    for target in &candidate.targets {
        lines.push(format!(
            "  suji safety[{}]: {}",
            target.player,
            optional(target.suji_safety_rank)
        ));
    }
    lines.push(format!(
        "  suji safety: {}",
        optional(candidate.suji_safety_rank)
    ));
    lines.push(format!(
        "  suited safety: {}",
        optional(candidate.suited_safety_rank)
    ));
    lines.push(format!("  category: {}", optional(candidate.category)));

    lines.join("\n")
}

// リーチ者と actionable OpenHandThreat の相手が同時にいる複合 threat 局面の防御 safety。診断が持つ
// pure helper の結果をそのまま出し、表示用に安全度を計算し直さない。複合 threat でない局面は
// target を持たないので候補も出さない。`selected` は production selector が選んだ結果そのもの。
pub(crate) fn format_combined_defense(combined_defense: &CombinedDefenseDiagnostic) -> String {
    let mut header = vec![
        "Combined defense".to_string(),
        format!(
            "  targets: {}",
            format_threat_targets(&combined_defense.targets)
        ),
    ];
    match combined_defense.selected.as_ref() {
        Some(selected) => {
            header.push(format!(
                "  selected action: {}",
                action_label(&selected.selected_action)
            ));
            header.push(format!(
                "  selected category: {:?}",
                selected.selected_category
            ));
            if let Some(evidence) = &selected.selected_player_ron_risk_evidence {
                for player in evidence {
                    header.push(format!(
                        "  player {} ron risk: {} / {}",
                        player.player,
                        player.evidence.ron_capable_weight,
                        player.evidence.tenpai_weight
                    ));
                }
            }
        }
        None => header.push(format!("  selected: {NONE}")),
    }

    let mut blocks = vec![header.join("\n")];
    for candidate in &combined_defense.candidates {
        blocks.push(format_combined_defense_candidate(candidate));
    }
    blocks.join("\n\n")
}

// target は席だけでなく種類も出す。リーチ者と Caution / Danger の副露相手ではロン安全の根拠が違うため。
fn format_threat_targets(targets: &[ThreatDefenseTarget]) -> String {
    if targets.is_empty() {
        return NONE.to_string();
    }
    targets
        .iter()
        .map(|target| format!("{}({:?})", target.player, target.kind))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_combined_defense_candidate(candidate: &CombinedDefenseCandidateDiagnostic) -> String {
    let mut lines = vec![action_label(&candidate.action)];

    lines.push(format!("  selected: {}", yes_no(candidate.selected)));
    lines.push(format!(
        "  safe against all threats: {}",
        yes_no(candidate.safe_against_all_threats)
    ));
    if candidate.same_hand_passed_for_all_threats {
        lines.push("  same hand passed for all threats: yes".to_string());
    }
    for target in &candidate.targets {
        lines.push(format!(
            "  ron safe[{} {:?}]: {}",
            target.player(),
            target.kind(),
            yes_no(target.ron_safe)
        ));
        if target.same_hand_passed {
            lines.push(format!(
                "  same hand passed[{} {:?}]: yes",
                target.player(),
                target.kind()
            ));
        }
    }
    if let Some(evidence) = &candidate.player_ron_risk_evidence {
        for player in evidence {
            lines.push(format!(
                "  player {} ron risk: {} / {}",
                player.player, player.evidence.ron_capable_weight, player.evidence.tenpai_weight
            ));
        }
    }
    lines.push(format!(
        "  honor safety: {}",
        optional(candidate.honor_safety_rank)
    ));
    lines.push(format!(
        "  opponent honor value: {}",
        optional(candidate.opponent_honor_value)
    ));
    lines.push(format!("  wall: {}", optional(candidate.wall_rank)));
    for target in &candidate.targets {
        lines.push(format!(
            "  suji safety[{}]: {}",
            target.player(),
            optional(target.suji_safety_rank)
        ));
    }
    lines.push(format!(
        "  suji safety: {}",
        optional(candidate.suji_safety_rank)
    ));
    lines.push(format!(
        "  suited safety: {}",
        optional(candidate.suited_safety_rank)
    ));
    lines.push(format!("  category: {}", optional(candidate.category)));

    lines.join("\n")
}

// player ごとの脅威診断。診断が持つ観測事実をそのまま出し、表示用に副露やドラを解析し直さない。
// 危険度の判断は含まず、押し引きにもまだ反映していない。
fn format_player_threats(diagnostic: &NodocchiDecisionDiagnostic) -> String {
    let mut blocks = vec!["Player threats".to_string()];
    for threat in &diagnostic.player_threats {
        blocks.push(format_player_threat(threat));
    }
    blocks.join("\n\n")
}

fn format_player_threat(threat: &PlayerThreatDiagnostic) -> String {
    let facts = threat.facts;
    let mut lines = vec![format!("player {}", facts.player)];

    lines.push(format!(
        "  opponent: {}",
        format_optional_yes_no(facts.is_opponent())
    ));
    lines.push(format!("  reached: {}", yes_no(facts.reached)));
    lines.push(format!(
        "  dealer: {}",
        format_optional_yes_no(facts.is_dealer)
    ));
    lines.push(format!("  seat wind: {}", format_wind(facts.seat_wind)));
    lines.push(format!("  discards: {}", facts.discard_count));
    lines.push(format!("  melds: {}", facts.meld_count));
    lines.push(format!("  open melds: {}", facts.open_meld_count));
    lines.push(format!("  kans: {}", facts.kan_count));
    lines.push(format!(
        "  meld kinds: {}",
        format_meld_kind_counts(facts.meld_kinds)
    ));
    lines.push(format!("  meld dora: {}", facts.meld_dora_count));
    lines.push(format!("  meld red dora: {}", facts.meld_red_dora_count));
    lines.push(format!(
        "  confirmed value honor: {}",
        facts.value_honor_melds.confirmed
    ));
    lines.push(format!(
        "  fixed meld visible han proxy: {}",
        facts.fixed_meld_visible_han_proxy()
    ));
    lines.push(format!("  open meld dora: {}", facts.open_meld_dora_count));
    lines.push(format!(
        "  open meld red dora: {}",
        facts.open_meld_red_dora_count
    ));
    lines.push(format!(
        "  open confirmed value honor: {}",
        facts.open_value_honor_melds.confirmed
    ));
    lines.push(format!(
        "  open visible han proxy: {}",
        facts.open_visible_han_proxy()
    ));
    lines.push(format!(
        "  open hand threat: {}",
        format_open_hand_threat(threat.open_hand_threat)
    ));
    lines.push(format!(
        "  open hand threat reason: {}",
        optional(threat.open_hand_threat.reason())
    ));

    for (index, meld) in threat.melds.iter().enumerate() {
        lines.extend(format_meld_threat(index + 1, meld));
    }

    lines.join("\n")
}

// 対象外の席を「危険度なし」と読ませないため、level と対象外を別の表記にする。
fn format_open_hand_threat(assessment: OpenHandThreatAssessment) -> String {
    match assessment {
        OpenHandThreatAssessment::Classified(decision) => format!("{:?}", decision.level),
        OpenHandThreatAssessment::NotApplicable(exclusion) => {
            format!("not applicable ({exclusion:?})")
        }
    }
}

fn format_meld_threat(number: usize, meld: &MeldThreatDiagnostic) -> Vec<String> {
    let facts = meld.facts;
    let mut lines = vec![format!(
        "  meld {number}: {:?} {}",
        facts.kind,
        format_tiles(&meld.tiles)
    )];

    lines.push(format!("    open: {}", yes_no(facts.is_open)));
    lines.push(format!("    kan: {}", yes_no(facts.is_kan)));
    lines.push(format!("    dora: {}", facts.dora_count));
    lines.push(format!("    red dora: {}", facts.red_dora_count));

    // 役牌になり得ない Chi・数牌の刻子槓子では役牌の行自体を出さない。
    if let Some(value_honor) = facts.value_honor {
        lines.push(format!("    dragon: {}", yes_no(value_honor.is_dragon)));
        lines.push(format!(
            "    round wind: {}",
            format_optional_yes_no(value_honor.is_round_wind)
        ));
        lines.push(format!(
            "    seat wind: {}",
            format_optional_yes_no(value_honor.is_seat_wind)
        ));
    }

    lines
}

fn format_meld_kind_counts(counts: MeldKindCounts) -> String {
    let labels: Vec<String> = [
        MeldKind::Chi,
        MeldKind::Pon,
        MeldKind::Daiminkan,
        MeldKind::Ankan,
        MeldKind::Kakan,
    ]
    .into_iter()
    .filter(|&kind| counts.get(kind) > 0)
    .map(|kind| format!("{kind:?} {}", counts.get(kind)))
    .collect();

    if labels.is_empty() {
        return NONE.to_string();
    }
    labels.join(", ")
}

/// 選択結果とその主な理由だけを1画面へ集めた要約。
///
/// 表示する値の選択は `bot-analysis` の [`AnalysisResult`] が済ませている。ここは受け取った
/// 構造化結果を文字列化するだけで、診断を読み直すことも、表示専用の評価や comparator を持つ
/// こともしない。
pub fn format_summary(scenario: &Scenario, diagnostic: &NodocchiDecisionDiagnostic) -> String {
    format_analysis_summary(&AnalysisResult::from_decision(
        &scenario.context,
        &scenario.legal_actions,
        diagnostic,
        SUMMARY_CHOICE_LIMIT,
    ))
}

fn format_analysis_summary(result: &AnalysisResult) -> String {
    let mut groups = vec![
        summary_choice(1, &result.choices[0]),
        summary_ryukyoku(result.ryukyoku.as_ref()),
        summary_push_pull(result.push_pull.as_ref()),
        summary_reach(&result.reach),
        summary_call(result.call.as_ref()),
        summary_kan(result.kan.as_ref()),
        summary_defense(result.defense.as_ref()),
    ];
    groups.extend(
        result
            .choices
            .iter()
            .enumerate()
            .skip(1)
            .map(|(index, choice)| summary_choice(index + 1, choice)),
    );

    let body = groups
        .into_iter()
        .filter(|lines| !lines.is_empty())
        .map(|lines| lines.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\n");

    format!("Summary\n{body}")
}

fn summary_choice(rank: usize, choice: &RankedChoice) -> Vec<String> {
    let prefix = format!("choice {rank}");
    let mut lines = vec![format!(
        "  {prefix}: {}",
        action_label(&choice.selected_action)
    )];
    if let Some(discard) = choice.selected_discard.as_ref() {
        lines.push(format!("  {prefix} discard: {}", action_label(discard)));
    }
    lines.push(format!(
        "  {prefix} source: {}",
        source_label(choice.selected_source)
    ));

    // choice 1 の防御情報と比較は既存の defense group とこの節の残りが表示する。下位 choice だけ
    // 順位名付きで出す。
    if rank == FIRST_SUMMARY_CHOICE_RANK {
        return lines;
    }
    if let Some(kind) = choice.defense_fallback_kind {
        lines.push(format!("  {prefix} detail: {kind:?}"));
    }
    if let Some(category) = choice.open_hand_defense_category {
        lines.push(format!("  {prefix} detail: {category:?}"));
    }
    if let Some(category) = choice.combined_defense_category {
        lines.push(format!("  {prefix} detail: {category:?}"));
    }
    if let Some(value) = choice.opponent_honor_value {
        lines.push(format!(
            "  {prefix} opponent honor value: {}",
            opponent_honor_value_label(value)
        ));
    }
    if let Some(comparison) = choice.comparison.as_ref() {
        let reason = comparison.reason;
        lines.push(format!("  {prefix} lost by: {reason:?}"));
        if let Some(values) = comparison.values {
            let (winner_value, loser_value) = choice_comparison_value_labels(values);
            lines.push(format!(
                "  {prefix} comparison: choice {} {winner_value} > choice {rank} {loser_value}",
                rank - 1
            ));
        }
        if let Some(probability) = comparison.current_tenpai_self_tsumo_hit_probability {
            lines.push(format!(
                "  {prefix} self-tsumo hit probability: choice {} {} / choice {rank} {}",
                rank - 1,
                format_optional_probability(probability.winner),
                format_optional_probability(probability.loser),
            ));
        }
    }

    lines
}

fn opponent_honor_value_label(value: AnalysisOpponentHonorValue) -> String {
    match value {
        AnalysisOpponentHonorValue::Known(value) => format!("{value:?}"),
        AnalysisOpponentHonorValue::Unknown => ABSENT.to_string(),
    }
}

// 比較値の尺度は軸ごとに違う。self-tsumo 期待支払いだけスケールを戻し、他の軸は選択が使った値を
// そのまま出す。ここで値を組み立て直さない。
fn choice_comparison_value_labels(values: RankedChoiceComparisonValues) -> (String, String) {
    match values {
        RankedChoiceComparisonValues::CurrentTenpaiOffenseWeightedTotal { winner, loser }
        | RankedChoiceComparisonValues::WeightedProspectiveValue { winner, loser }
        | RankedChoiceComparisonValues::WeightedCount { winner, loser }
        | RankedChoiceComparisonValues::Count { winner, loser } => {
            (winner.to_string(), loser.to_string())
        }
        RankedChoiceComparisonValues::SelfTsumoValue { winner, loser } => (
            format_self_tsumo_value(Some(winner)),
            format_self_tsumo_value(Some(loser)),
        ),
    }
}

// 九種九牌が合法だった局面だけ、宣言 / 続行の結論と判断に使った3種類の向聴数を出す。
// 通常局面では行を追加しない。
fn summary_ryukyoku(ryukyoku: Option<&AnalysisRyukyoku>) -> Vec<String> {
    let Some(ryukyoku) = ryukyoku else {
        return Vec::new();
    };
    vec![
        format!("  ryukyoku: {}", ryukyoku_verdict_label(ryukyoku.verdict)),
        format!("  ryukyoku shanten: {}", summary_ryukyoku_shanten(ryukyoku)),
    ]
}

fn ryukyoku_verdict_label(verdict: RyukyokuVerdict) -> &'static str {
    match verdict {
        RyukyokuVerdict::Declare => "declare",
        RyukyokuVerdict::Continue => "continue",
    }
}

// 手牌を評価できなかった場合は 0 や適当な向聴数で埋めず unknown のまま出す。
fn summary_ryukyoku_shanten(ryukyoku: &AnalysisRyukyoku) -> String {
    format!(
        "standard {} / chiitoitsu {} / kokushi {}",
        format_optional_count(ryukyoku.standard_shanten),
        format_optional_count(ryukyoku.chiitoitsu_shanten),
        format_optional_count(ryukyoku.kokushi_shanten)
    )
}

fn summary_push_pull(push_pull: Option<&AnalysisPushPull>) -> Vec<String> {
    let Some(push_pull) = push_pull else {
        return Vec::new();
    };
    let mut lines = vec![
        format!("  push/pull: {:?}", push_pull.mode),
        format!("  push/pull reason: {:?}", push_pull.reason),
    ];

    // 打牌後がテンパイの局面だけ、押し引きが見た待ち・フリテン・攻撃打点と適用 threshold を
    // 添える。テンパイでなければ判断材料にならないので行そのものを出さない。
    let Some(offense) = push_pull.tenpai_offense.as_ref() else {
        return lines;
    };

    lines.push(format!(
        "  offense live wait: {} remaining / {} types",
        offense.live_wait_remaining, offense.live_wait_type_count
    ));
    lines.push(format!(
        "  offense furiten: {}",
        permanent_furiten_label(offense.permanent_furiten)
    ));
    lines.push(format!(
        "  offense ron: {}",
        format_optional_yes_no(offense.can_ron)
    ));
    lines.push(format!(
        "  offense value: {}",
        summary_offense_value(offense.value)
    ));
    lines.push(format!(
        "  strong tenpai requirement: {}",
        strong_tenpai_requirement_label(offense.strong_tenpai_requirement)
    ));
    lines
}

// 攻撃モード・残枚数加重平均打点・残枚数加重合計を1行にまとめる。評価していない場合はその旨だけ出す。
fn summary_offense_value(offense_value: Option<TenpaiOffenseValue>) -> String {
    match offense_value {
        None => NOT_EVALUATED.to_string(),
        Some(TenpaiOffenseValue { mode, value }) => format!(
            "{mode:?} {} / total: {}",
            offense_value_label(value),
            weighted_total_label(value)
        ),
    }
}

fn summary_reach(reach: &AnalysisReach) -> Vec<String> {
    let decision = match reach {
        AnalysisReach::Absent => return Vec::new(),
        AnalysisReach::NotEvaluated => return vec![format!("  reach: {NOT_EVALUATED}")],
        AnalysisReach::Evaluated(decision) => decision,
    };

    let mut lines = vec![
        format!("  reach: {}", reach_verdict_label(decision.verdict)),
        format!("  reach base reason: {:?}", decision.base_reason),
    ];

    // timing で今回の宣言を見送った場合だけ、その理由を判別できるようにする。重い枝の内訳は
    // Summary に入れず、`Reach` 節が持つ。
    if let Some(reason) = decision.timing_reason {
        lines.push(format!("  reach timing reason: {reason:?}"));
    }

    if let Some(tenpai) = decision.tenpai_wait {
        lines.push(format!(
            "  live wait: {} remaining / {} types",
            tenpai.live_wait_remaining, tenpai.live_wait_type_count
        ));
        lines.push(format!("  ron: {}", format_optional_yes_no(tenpai.can_ron)));
    }

    if let Some(damaten) = decision.damaten.as_ref() {
        lines.push(format!("  damaten verdict: {:?}", damaten.verdict));
        lines.push(format!(
            "  damaten values: {}",
            summary_damaten_values(damaten)
        ));
    }

    lines
}

// リーチの採否。宣言しない理由は verdict では区別せず、base policy がリーチを選んだうえで
// timing が今回の宣言を見送った局面だけを別表示にする。
fn reach_verdict_label(verdict: AnalysisReachVerdict) -> &'static str {
    match verdict {
        AnalysisReachVerdict::Reach => "yes",
        AnalysisReachVerdict::NoReach => "no",
        AnalysisReachVerdict::Deferred => "deferred",
    }
}

fn summary_damaten_values(damaten: &AnalysisDamaten) -> String {
    let values: Vec<_> = damaten
        .winning_tiles
        .iter()
        .map(|winning_tile| {
            format!(
                "{}={}",
                winning_tile.winning_tile.to_mjai_string(),
                damaten_value_label(winning_tile.value)
            )
        })
        .collect();

    if values.is_empty() {
        return NONE.to_string();
    }
    values.join(", ")
}

// カン判断。合法なカンが1件も無い局面では Summary へ出さない。
//
// 候補ごとに種別・対象牌・搶槓 hard-safe・理由・採否を1行ずつ並べ、加槓が搶槓 hard-safe で
// 落ちたのか速度や打点で落ちたのかを Summary だけで読めるようにする。
fn summary_kan(kan: Option<&AnalysisKan>) -> Vec<String> {
    let Some(kan) = kan else {
        return Vec::new();
    };

    let mut lines = vec![
        format!(
            "  kan: {}",
            kan.selected
                .as_ref()
                .map_or_else(|| "no".to_string(), action_label)
        ),
        format!("  kan reason: {:?}", kan.reason),
    ];
    lines.extend(kan.candidates.iter().map(summary_kan_candidate));
    lines
}

fn summary_kan_candidate(candidate: &AnalysisKanCandidate) -> String {
    format!(
        "  kan candidate: {:?} {} / chankan hard-safe {} / {:?} / selected {}",
        candidate.kind,
        candidate
            .tile
            .map(|tile| tile.to_mjai_string())
            .unwrap_or_else(|| ABSENT.to_string()),
        candidate.chankan_hard_safe.map(yes_no).unwrap_or(ABSENT),
        candidate.reason,
        yes_no(candidate.selected)
    )
}

fn summary_call(call: Option<&AnalysisCall>) -> Vec<String> {
    call.map(summary_call_lines).unwrap_or_default()
}

fn summary_call_lines(call: &AnalysisCall) -> Vec<String> {
    let mut lines = vec![
        format!(
            "  call: {}",
            call.selected
                .as_ref()
                .map_or_else(|| "no".to_string(), action_label)
        ),
        format!("  call reason: {}", summary_call_reason(call)),
    ];
    let Some(candidate) = call.compared_candidate.as_ref() else {
        return lines;
    };

    if !candidate.is_reason_source {
        lines.push(format!(
            "  call compared candidate: {} ({:?})",
            action_label(&candidate.action),
            candidate.reason
        ));
    }
    lines.push(summary_call_self_tsumo_comparison(candidate.self_tsumo));
    lines.push(format!(
        "  call post-call discard: {}",
        candidate
            .post_call_discard
            .map(discard_tile_label)
            .unwrap_or_else(|| UNKNOWN.to_string())
    ));
    if let Some(decision) = candidate.post_call_push_pull {
        lines.push(format!(
            "  call post-call push/pull: {}",
            push_pull_decision_label(decision)
        ));
    }
    lines
}

// 採用が無い局面の理由は最初の候補が落ちた理由。どの候補由来かは analysis result が決める。
fn summary_call_reason(call: &AnalysisCall) -> String {
    match call.reason_source {
        AnalysisCallReasonSource::SelectedCandidate => format!("{:?}", call.reason),
        AnalysisCallReasonSource::FirstCandidate | AnalysisCallReasonSource::NoCandidate => {
            format!("{:?} (first candidate)", call.reason)
        }
    }
}

fn summary_call_self_tsumo_comparison(self_tsumo: AnalysisCallSelfTsumo) -> String {
    match self_tsumo {
        AnalysisCallSelfTsumo::Iishanten(compared) => format!(
            "  call self-tsumo: pass {} / call {} ({})",
            format_self_tsumo_value(compared.pass_expected_self_tsumo_value),
            format_self_tsumo_value(compared.call_expected_self_tsumo_value),
            call_iishanten_comparison_label(compared.verdict),
        ),
        AnalysisCallSelfTsumo::TwoShanten {
            pass_evaluation,
            comparison,
        } => format!(
            "  call two-shanten self-tsumo: pass {} {} / call {} ({})",
            call_two_shanten_pass_evaluation_label(pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
            call_iishanten_comparison_label(comparison.verdict),
        ),
        AnalysisCallSelfTsumo::TwoShantenStay {
            pass_evaluation,
            comparison,
            ron_yaku,
        } => format!(
            "  call two-shanten stay self-tsumo: pass {} {} / call {} ({}, ron yaku {})",
            call_two_shanten_pass_evaluation_label(pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
            call_iishanten_comparison_label(comparison.verdict),
            call_two_shanten_stay_ron_yaku_label(ron_yaku),
        ),
        AnalysisCallSelfTsumo::ThreeShanten {
            pass_evaluation,
            comparison,
        } => format!(
            "  call three-shanten self-tsumo: pass {} {} / call {} ({})",
            call_three_shanten_pass_evaluation_label(pass_evaluation),
            format_self_tsumo_value(comparison.pass_expected_self_tsumo_value),
            format_self_tsumo_value(comparison.call_expected_self_tsumo_value),
            call_iishanten_comparison_label(comparison.verdict),
        ),
    }
}

fn summary_defense(defense: Option<&AnalysisDefense>) -> Vec<String> {
    let Some(defense) = defense else {
        return Vec::new();
    };

    match defense {
        AnalysisDefense::ReachThreatWithoutSelection => vec![format!("  defense: {NONE}")],
        AnalysisDefense::ReachThreat(selected) => {
            let mut lines = vec![
                format!("  defense: {}", action_label(&selected.action)),
                format!("  defense detail: {:?}", selected.kind),
            ];
            if let Some(value) = selected.opponent_honor_value {
                lines.push(format!(
                    "  defense opponent honor value: {}",
                    opponent_honor_value_label(value)
                ));
            }
            lines
        }
        AnalysisDefense::CombinedThreat { action, category } => vec![
            format!("  defense: {}", action_label(action)),
            format!("  defense detail: {category:?}"),
        ],
        AnalysisDefense::OpenHand { action, category } => vec![
            format!("  defense: {}", action_label(action)),
            format!("  defense detail: {category:?}"),
        ],
    }
}

fn discard_tile_label(discard: AnalysisDiscardTile) -> String {
    let mut label = discard.tile.to_mjai_string();
    if discard.red_five {
        label.push('r');
    }
    label
}

fn discard_label(evaluation: &DiscardEvaluation) -> String {
    let mut label = evaluation.discard.to_mjai_string();
    if evaluation.discards_red_five {
        label.push('r');
    }
    label
}

pub fn action_label(action: &LegalAction) -> String {
    match action {
        LegalAction::Dahai { tile } => tile.to_mjai_string(),
        LegalAction::Pon { tile, consumed } => format!(
            "Pon {} <- {}",
            tile.to_mjai_string(),
            format_tiles(consumed)
        ),
        LegalAction::Ankan { consumed } => format!("Ankan {}", format_tiles(consumed)),
        LegalAction::Kakan { tile, consumed } => format!(
            "Kakan {} <- {}",
            tile.to_mjai_string(),
            format_tiles(consumed)
        ),
        LegalAction::Daiminkan { tile, consumed } => format!(
            "Daiminkan {} <- {}",
            tile.to_mjai_string(),
            format_tiles(consumed)
        ),
        LegalAction::Reach => "Reach".to_string(),
        LegalAction::Hora => "Hora".to_string(),
        LegalAction::Ryukyoku => "Ryukyoku".to_string(),
        LegalAction::None => "None".to_string(),
        other => format!("{other:?}"),
    }
}

fn source_label(source: AgentActionSource) -> String {
    match source {
        AgentActionSource::DefenseFallback(_) => "DefenseFallback".to_string(),
        AgentActionSource::OpenHandDefenseFallback(_) => "OpenHandDefenseFallback".to_string(),
        AgentActionSource::CombinedThreatDefenseFallback(_) => {
            "CombinedThreatDefenseFallback".to_string()
        }
        other => format!("{other:?}"),
    }
}

fn format_actions(actions: &[LegalAction]) -> String {
    if actions.is_empty() {
        return NONE.to_string();
    }
    actions
        .iter()
        .map(action_label)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_tiles(tiles: &[TileId]) -> String {
    if tiles.is_empty() {
        return NONE.to_string();
    }
    tiles
        .iter()
        .map(|tile| tile.to_mjai_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_tile_types(tiles: &[TileType]) -> String {
    if tiles.is_empty() {
        return NONE.to_string();
    }
    tiles
        .iter()
        .map(|tile| tile.to_mjai_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_melds(melds: &[Meld]) -> String {
    if melds.is_empty() {
        return NONE.to_string();
    }
    melds.iter().map(format_meld).collect::<Vec<_>>().join(", ")
}

fn format_meld(meld: &Meld) -> String {
    let mut label = format!("{:?} {}", meld.kind(), format_tiles(meld.tiles()));
    if let Some(called_tile) = meld.called_tile() {
        label.push_str(&format!(" (called {})", called_tile.to_mjai_string()));
    }
    label
}

// 七対子・国士のように門前でしか意味を持たない向聴数の表示。副露済み面子がある場合は
// これらを完成形候補にできないため、適当な sentinel を表示せず ABSENT にする。
fn format_concealed_only_shanten(
    shanten: EffectiveShanten,
    select: impl Fn(Shanten) -> i8,
) -> String {
    shanten
        .concealed()
        .map(|shanten| select(shanten).to_string())
        .unwrap_or_else(|| ABSENT.to_string())
}

fn format_fixed_meld_count(fixed_meld_count: Option<FixedMeldCount>) -> String {
    fixed_meld_count
        .map(|count| count.get().to_string())
        .unwrap_or_else(|| "None".to_string())
}

fn format_wind(wind: Option<bot_logic::TileType>) -> String {
    wind.map(|wind| wind.to_mjai_string())
        .unwrap_or_else(|| "None".to_string())
}

fn format_seat(seat: Option<u8>) -> String {
    seat.map(|seat| seat.to_string())
        .unwrap_or_else(|| "None".to_string())
}

fn format_reached(context: &GameContext) -> String {
    let reached: Vec<String> = context
        .reached()
        .iter()
        .enumerate()
        .filter(|(_, reached)| **reached)
        .map(|(player, _)| player.to_string())
        .collect();

    if reached.is_empty() {
        NONE.to_string()
    } else {
        reached.join(", ")
    }
}

fn optional<T: std::fmt::Debug>(value: Option<T>) -> String {
    value
        .map(|value| format!("{value:?}"))
        .unwrap_or_else(|| ABSENT.to_string())
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

// 判断できない場合を「no」と読ませないための三値表示。
fn format_optional_yes_no(value: Option<bool>) -> &'static str {
    value.map_or(UNKNOWN, yes_no)
}

#[cfg(test)]
mod tests {
    #[test]
    fn three_shanten_progress_formats_known_and_unknown_values() {
        let cost = bot_core::ThreeShantenProgressSelfTsumoCost {
            memo: Default::default(),
            candidates: vec![
                (
                    bot_logic::TileType::new(21).unwrap(),
                    Some(1_234_567),
                    std::time::Duration::from_millis(2),
                ),
                (
                    bot_logic::TileType::new(19).unwrap(),
                    None,
                    std::time::Duration::from_millis(3),
                ),
            ],
            total: std::time::Duration::from_millis(5),
        };
        let output = super::format_three_shanten_progress_self_tsumo_cost(&cost, None);
        assert!(
            output.contains("4s: 1.234567, elapsed: 2.000 ms"),
            "{output}"
        );
        assert!(
            output.contains("2s: unknown, elapsed: 3.000 ms"),
            "{output}"
        );
        assert!(output.contains("total elapsed: 5.000 ms"));
        assert!(
            output.contains("same evaluator as the production three-shanten discard comparison")
        );
    }
    use super::*;
    use bot_analysis::{AnalysisCallCandidate, AnalysisCallSelfTsumoComparison, ScenarioSpec};
    use bot_core::{
        Agent, CallDecisionReason, CombinedDefenseSelectionDiagnostic, DefenseFallbackKind,
        DiagnosticOptions, KakanChankanOpponent, KakanChankanSafety, KanDecisionReason, KanKind,
        MenzenAgent, NodocchiAgent, OpenHandDefenseCategory, OpenHandDefenseSelectionDiagnostic,
        PlayerRonRiskEvidence, RonRiskEvidence, TenpaiOffenseMode, TenpaiOffenseValue,
    };
    use bot_logic::{
        DiscardComparisonReason, TileCounts, TwoShantenSelfTsumoCandidate,
        calculate_acceptance_with_visible_tiles,
    };
    use std::sync::LazyLock;

    const KAKAN_HARD_SAFE_SCENARIO: &str = include_str!("../scenarios/kakan_hard_safe.json");

    fn scenario_from_json(json: &str) -> Scenario {
        let spec: ScenarioSpec = serde_json::from_str(json).unwrap();
        Scenario::resolve(&spec).unwrap()
    }

    fn diagnose(scenario: &Scenario) -> NodocchiDecisionDiagnostic {
        NodocchiAgent::diagnose(&scenario.context, &scenario.legal_actions)
    }

    fn rendered(json: &str, verbose: bool) -> (Scenario, NodocchiDecisionDiagnostic, String) {
        let scenario = scenario_from_json(json);
        let diagnostic = diagnose(&scenario);
        let output = format_diagnostic(&scenario, &diagnostic, verbose);
        (scenario, diagnostic, output)
    }

    // 単独リーチ相手への期待放銃損失は隠れ手牌状態を1件ずつ点数計算するので、表示の確認には
    // 暗槓3つでリーチ者の隠れ手牌が4枚に固定された小さい局面だけを使う。
    const STRUCTURAL_EXPECTED_DEAL_IN_LOSS_SCENARIO: &str = r#"{
        "hand": "123456789m1235p",
        "draw": "9s",
        "dora_indicators": "9m",
        "round_wind": "E",
        "player_id": 0,
        "oya": 0,
        "reached": [false, true, false, false],
        "discards": ["", "123z", "", ""],
        "reach_discard_indices": [null, 1, null, null],
        "melds": [
            [],
            [
                {"kind": "ankan", "tiles": "8888s"},
                {"kind": "ankan", "tiles": "6666z"},
                {"kind": "ankan", "tiles": "7777z"}
            ],
            [],
            []
        ],
        "remaining_tiles": 40,
        "honba": 1,
        "kyotaku_points": 1000,
        "riichi_situation": {
            "declared_double_riichi": [null, false, null, null],
            "ippatsu": [null, false, null, null]
        }
    }"#;

    fn rendered_with_structural_expected_deal_in_loss(json: &str) -> RenderedDiagnostic {
        let scenario = scenario_from_json(json);
        let diagnostic = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_STRUCTURAL_EXPECTED_DEAL_IN_LOSS,
        );
        RenderedDiagnostic {
            rendered: format_diagnostic(&scenario, &diagnostic, false),
            diagnostic,
        }
    }

    // 2手先診断は「打牌候補 × 受け入れ牌 × 次打牌候補」の探索になり重いため、表示の確認には
    // 小さい手牌の局面だけを使う。
    const LOOKAHEAD_SCENARIO: &str = r#"{
        "hand": "12m12p55s",
        "draw": "9p"
    }"#;

    fn rendered_with_lookahead(json: &str, verbose: bool) -> String {
        rendered_with_lookahead_diagnostic(json, verbose).rendered
    }

    // 表示と、その表示の元になった診断。表示した値が診断の値そのものであることを確認する
    // テストが、同じ局面を2回探索しなくてよいように1回の構築から両方を取り出す。
    struct RenderedDiagnostic {
        rendered: String,
        diagnostic: NodocchiDecisionDiagnostic,
    }

    fn rendered_with_lookahead_diagnostic(json: &str, verbose: bool) -> RenderedDiagnostic {
        let scenario = scenario_from_json(json);
        let diagnostic = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_LOOKAHEAD,
        );
        RenderedDiagnostic {
            rendered: format_diagnostic(&scenario, &diagnostic, verbose),
            diagnostic,
        }
    }

    // same-shanten の枝をテンパイまで追った詳細診断。深い探索なので必要なテストだけで使う。
    fn rendered_with_same_shanten_downstream(json: &str) -> String {
        let scenario = scenario_from_json(json);
        let diagnostic = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_SAME_SHANTEN_DOWNSTREAM,
        );
        format_diagnostic(&scenario, &diagnostic, true)
    }

    fn section(output: &str, header: &str) -> String {
        output
            .split("\n\n")
            .find(|section| section.starts_with(header))
            .unwrap_or_else(|| panic!("missing section {header} in:\n{output}"))
            .to_string()
    }

    fn summary_section(output: &str) -> String {
        let index = output
            .rfind("\n\nSummary\n")
            .map(|index| index + 2)
            .or_else(|| output.starts_with("Summary\n").then_some(0))
            .unwrap_or_else(|| panic!("missing section Summary in:\n{output}"));
        output[index..].to_string()
    }

    fn is_section_header(block: &str) -> bool {
        matches!(
            block.lines().next().unwrap_or_default(),
            "Scenario"
                | "Table state"
                | "History furiten"
                | "Final decision"
                | "Pon"
                | "Normal discard"
                | "Normal discard candidates"
                | "Lookahead"
                | "Tenpai continuation"
                | "Push/Pull"
                | "Reach"
                | "Reach / Damaten comparison"
                | "Defense"
                | "Defense candidates"
                | "OpenHand defense"
                | "Combined defense"
                | "Player threats"
                | "Summary"
        )
    }

    fn sections(output: &str) -> Vec<&str> {
        output.split("\n\n").collect()
    }

    #[test]
    fn formats_known_and_unknown_history_furiten() {
        let (_, _, known) = rendered(
            r#"{"hand":"123m","history_furiten":{"same_turn":true,"riichi_missed_win":false}}"#,
            false,
        );
        let known = section(&known, "History furiten");
        assert!(known.contains("  same turn: true"));
        assert!(known.contains("  riichi missed win: false"));

        let (_, _, unknown) = rendered(r#"{"hand":"123m"}"#, false);
        let unknown = section(&unknown, "History furiten");
        assert!(unknown.contains("  same turn: unknown"));
        assert!(unknown.contains("  riichi missed win: unknown"));
    }

    fn candidate_block(output: &str, header: &str, tile: &str) -> String {
        let mut blocks = output
            .split("\n\n")
            .skip_while(|block| !block.starts_with(header));
        blocks.next();
        blocks
            .take_while(|block| !is_section_header(block))
            .find(|block| block.lines().next() == Some(tile))
            .unwrap_or_else(|| panic!("missing candidate {tile} in:\n{output}"))
            .to_string()
    }

    const NORMAL_SCENARIO: &str = r#"{
        "hand": "234m455p789s1123z",
        "draw": "N",
        "dora_indicators": "3p",
        "round_wind": "E",
        "seat_wind": "S",
        "player_id": 0,
        "oya": 3
    }"#;

    const DEFENSE_SCENARIO: &str = r#"{
        "hand": "19m19p1478s23467z",
        "draw": "4p",
        "dora_indicators": "3p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 1,
        "reached": [false, true, false, false],
        "discards": ["", "1m 4m 7p E", "", ""]
    }"#;

    // 単独の子リーチに対するテンパイ。押し引きの強いテンパイ判定を表示で確認するための局面。
    const TENPAI_UNDER_REACH_SCENARIO: &str = r#"{
        "hand": "234m 567m 88m 345p 67p",
        "draw": "N",
        "player_id": 0,
        "oya": 2,
        "reached": [false, true, false, false],
        "discards": ["1s", "9m", "", ""]
    }"#;

    // 単独の子リーチに対する子の Weak 一向聴。打点だけが違う対照ケース。
    const LOW_VALUE_IISHANTEN_SCENARIO: &str = r#"{
        "hand": "123456789m23p5s1z",
        "draw": "C",
        "player_id": 0,
        "oya": 2,
        "reached": [false, true, false, false],
        "extra_visible_tiles": "111444p5s",
        "legal_dahai": "C"
    }"#;

    const HIGH_VALUE_IISHANTEN_SCENARIO: &str = r#"{
        "hand": "123406789m23p0s1z",
        "draw": "C",
        "dora_indicators": "4m4s",
        "player_id": 0,
        "oya": 2,
        "reached": [false, true, false, false],
        "extra_visible_tiles": "111444p5s",
        "legal_dahai": "C"
    }"#;

    const HALF_SUJI_SCENARIO: &str = r#"{
        "hand": "444p147m258p123s7s",
        "draw": "9m",
        "player_id": 0,
        "oya": 3,
        "reached": [false, true, false, false],
        "discards": ["", "1p 4s", "", ""],
        "legal_dahai": "4p 7s"
    }"#;

    #[test]
    fn defense_shows_pure_suji_safety_rank() {
        // 4p は 1p だけ河にある片スジ、7s は 4s でスジ。legacy diagnostic を残しつつ、単独
        // リーチ production selection は exact R/T の小さい4pを選ぶことを表示で確認する。
        let (_, diagnostic, output) = rendered(HALF_SUJI_SCENARIO, false);

        let four_pin = candidate_block(&output, "Defense candidates", "4p");
        assert!(four_pin.contains("  suji: false"), "{four_pin}");
        assert!(four_pin.contains("  suji safety: HalfSuji"), "{four_pin}");
        assert!(four_pin.contains("  suited safety: HalfSuji"), "{four_pin}");
        assert!(four_pin.contains("  ron capable weight: "), "{four_pin}");
        assert!(four_pin.contains("  tenpai weight: "), "{four_pin}");

        let seven_sou = candidate_block(&output, "Defense candidates", "7s");
        assert!(seven_sou.contains("  suji: true"), "{seven_sou}");
        assert!(seven_sou.contains("  suji safety: Suji"), "{seven_sou}");

        let defense = section(&output, "Defense\n");
        assert!(defense.contains("  selected action: 4p"), "{defense}");
        assert!(
            defense.contains("  selected kind: ExactRonRisk"),
            "{defense}"
        );
        assert!(defense.contains("  suji safety: HalfSuji"), "{defense}");

        let candidates = &diagnostic.defense.as_ref().unwrap().candidates;
        let four_pin_r = candidates[0]
            .ron_risk_evidence()
            .unwrap()
            .ron_capable_weight;
        let seven_sou_r = candidates[1]
            .ron_risk_evidence()
            .unwrap()
            .ron_capable_weight;
        assert!(four_pin_r < seven_sou_r);
    }

    const MULTI_REACH_EXACT_DEFENSE_SCENARIO: &str = r#"{
        "hand": "444p147m258p123s7s",
        "draw": "9m",
        "player_id": 0,
        "oya": 3,
        "reached": [false, true, true, false],
        "discards": ["", "1p 4s", "9p", ""],
        "legal_dahai": "4p 7s"
    }"#;

    #[test]
    fn multiple_reach_defense_candidates_show_each_players_exact_ratio() {
        let (_, diagnostic, output) = rendered(MULTI_REACH_EXACT_DEFENSE_SCENARIO, false);
        let defense = diagnostic.defense.as_ref().unwrap();
        assert_eq!(
            defense.selected_kind(),
            Some(DefenseFallbackKind::ExactRonRisk)
        );

        for tile in ["4p", "7s"] {
            let candidate = candidate_block(&output, "Defense candidates", tile);
            assert!(candidate.contains("  player 1 ron risk: "), "{candidate}");
            assert!(candidate.contains("  player 2 ron risk: "), "{candidate}");
        }
        assert!(defense.candidates.iter().all(|candidate| {
            candidate
                .player_ron_risk_evidence
                .as_ref()
                .is_some_and(|evidence| evidence.len() == 2)
        }));
    }

    const TABLE_STATE_SCENARIO: &str = r#"{
        "hand": "234m455p789s1123z",
        "draw": "N",
        "remaining_tiles": 42,
        "honba": 1,
        "kyotaku_points": 0,
        "scores": [25000, 24000, 26000, 25000],
        "kyoku": 2
    }"#;

    #[test]
    fn table_state_section_lists_every_fact() {
        let (_, _, output) = rendered(TABLE_STATE_SCENARIO, false);
        assert_eq!(
            section(&output, "Table state"),
            "Table state\n  \
             remaining tiles: 42\n  \
             honba: 1\n  \
             kyotaku: 0 points\n  \
             scores: 25000 / 24000 / 26000 / 25000\n  \
             kyoku: 2"
        );
    }

    #[test]
    fn table_state_section_marks_unknown_facts() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        assert_eq!(
            section(&output, "Table state"),
            "Table state\n  \
             remaining tiles: unknown\n  \
             honba: unknown\n  \
             kyotaku: unknown\n  \
             scores: unknown\n  \
             kyoku: unknown"
        );
    }

    #[test]
    fn table_state_section_distinguishes_a_known_zero_from_unknown() {
        let (_, _, output) = rendered(
            r#"{"hand": "234m455p789s1123z", "draw": "N", "remaining_tiles": 0, "honba": 0}"#,
            false,
        );
        let table_state = section(&output, "Table state");
        assert!(
            table_state.contains("  remaining tiles: 0"),
            "{table_state}"
        );
        assert!(table_state.contains("  honba: 0"), "{table_state}");
        assert!(table_state.contains("  kyotaku: unknown"), "{table_state}");
        assert!(table_state.contains("  scores: unknown"), "{table_state}");
    }

    #[test]
    fn table_state_does_not_change_the_selected_action() {
        let (_, plain, plain_output) = rendered(NORMAL_SCENARIO, false);
        let (_, with_table_state, table_state_output) = rendered(
            r#"{
                "hand": "234m455p789s1123z",
                "draw": "N",
                "dora_indicators": "3p",
                "round_wind": "E",
                "seat_wind": "S",
                "player_id": 0,
                "oya": 3,
                "remaining_tiles": 4,
                "honba": 5,
                "kyotaku_points": 3000,
                "scores": [12300, 28700, 40100, 18900],
                "kyoku": 4
            }"#,
            false,
        );

        assert_eq!(
            with_table_state.selected_action, plain.selected_action,
            "{table_state_output}"
        );
        assert_eq!(with_table_state.selected_source, plain.selected_source);
        assert_eq!(
            with_table_state.push_pull_decision,
            plain.push_pull_decision
        );
        assert_eq!(with_table_state.reach, plain.reach);
        assert_eq!(
            section(&table_state_output, "Final decision"),
            section(&plain_output, "Final decision")
        );
        assert_eq!(
            summary_section(&table_state_output),
            summary_section(&plain_output)
        );
    }

    #[test]
    fn scenario_section_lists_inputs() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(
            scenario.contains("  hand: 2m 3m 4m 4p 5p 5p 7s 8s 9s E E S W"),
            "{scenario}"
        );
        assert!(scenario.contains("  draw: N"), "{scenario}");
        assert!(scenario.contains("  dora indicators: 3p"), "{scenario}");
        assert!(scenario.contains("  round wind: E"), "{scenario}");
        assert!(scenario.contains("  seat wind: S"), "{scenario}");
        assert!(scenario.contains("  player id: 0"), "{scenario}");
        assert!(scenario.contains("  oya: 3"), "{scenario}");
    }

    const OWN_PON_SCENARIO: &str = r#"{
        "hand": "234m455p789s",
        "draw": "N",
        "player_id": 0,
        "oya": 1,
        "discards": ["", "E", "", ""],
        "melds": [
            [{"kind": "pon", "tiles": "E E E", "called_tile": "E"}],
            [],
            [],
            []
        ]
    }"#;

    #[test]
    fn scenario_section_lists_melds_and_own_fixed_meld_count() {
        let (_, _, output) = rendered(OWN_PON_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(
            scenario.contains("  melds[0]: Pon E E E (called E)"),
            "{scenario}"
        );
        assert!(scenario.contains("  own fixed meld count: 1"), "{scenario}");
    }

    #[test]
    fn scenario_section_shows_ankan_melds() {
        let (_, _, output) = rendered(
            r#"{
                "hand": "234m455p789s",
                "player_id": 0,
                "melds": [[{"kind": "ankan", "tiles": "1111z"}], [], [], []]
            }"#,
            false,
        );
        let scenario = section(&output, "Scenario");
        assert!(scenario.contains("  melds[0]: Ankan E E E E"), "{scenario}");
        assert!(!scenario.contains("(called"), "{scenario}");
        assert!(scenario.contains("  own fixed meld count: 1"), "{scenario}");
    }

    const POST_REACH_GENBUTSU_SCENARIO: &str =
        include_str!("../scenarios/post_reach_genbutsu.json");

    #[test]
    fn scenario_section_shows_post_reach_passed_tiles() {
        let (_, _, output) = rendered(POST_REACH_GENBUTSU_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(
            scenario.contains("  post reach passed[1]: 4s"),
            "{scenario}"
        );
        assert!(!scenario.contains("  post reach passed[0]"), "{scenario}");
        assert!(!scenario.contains("  post reach passed[2]"), "{scenario}");
    }

    #[test]
    fn scenario_section_omits_post_reach_passed_when_empty() {
        let (_, _, output) = rendered(r#"{"hand": "234m455p789s"}"#, false);
        let scenario = section(&output, "Scenario");
        assert!(!scenario.contains("post reach passed"), "{scenario}");
    }

    #[test]
    fn post_reach_genbutsu_scenario_reports_genbutsu_in_the_defense_section() {
        let (_, _, output) = rendered(POST_REACH_GENBUTSU_SCENARIO, false);
        let defense = section(&output, "Defense");
        assert!(defense.contains("  selected action: 4s"), "{defense}");
        assert!(defense.contains("  selected kind: Genbutsu"), "{defense}");
        assert!(defense.contains("  opponent reach count: 2"), "{defense}");
        assert!(defense.contains("  genbutsu: true"), "{defense}");
    }

    #[test]
    fn post_reach_genbutsu_scenario_discards_the_passed_tile() {
        let (_, _, output) = rendered(POST_REACH_GENBUTSU_SCENARIO, false);
        assert!(
            output.contains("Final decision\n  action: 4s\n  source: DefenseFallback"),
            "{output}"
        );
    }

    const IISHANTEN_TENPAI_WAIT_SCENARIO: &str =
        include_str!("../scenarios/iishanten_tenpai_wait.json");
    const CURRENT_TENPAI_OFFENSE_SCENARIO: &str =
        include_str!("../scenarios/current_tenpai_offense.json");
    const CURRENT_TENPAI_SELF_TSUMO_SCENARIO: &str =
        include_str!("../scenarios/current_tenpai_self_tsumo.json");
    const RYANSHANTEN_NEXT_ACCEPTANCE_SCENARIO: &str =
        include_str!("../scenarios/ryanshanten_next_acceptance.json");
    const TWO_SHANTEN_EV_SELECTION_SCENARIO: &str = r#"{
        "hand": "11258m234789p13s",
        "draw": "9s",
        "remaining_tiles": 66,
        "round_wind": "E",
        "seat_wind": "N",
        "player_id": 0,
        "oya": 1,
        "history_furiten": {
            "same_turn": false,
            "riichi_missed_win": false
        }
    }"#;

    #[test]
    fn current_tenpai_offense_scenario_selects_the_higher_weighted_total() {
        let (_, diagnostic, output) = rendered(CURRENT_TENPAI_OFFENSE_SCENARIO, false);
        let candidates = &diagnostic.normal_discard.as_ref().unwrap().candidates;
        let two_p = candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "2p")
            .unwrap();
        let five_p = candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "5p")
            .unwrap();

        assert!(two_p.selected);
        assert_eq!(two_p.current_tenpai_offense_weighted_total, Some(20_800));
        assert_eq!(five_p.current_tenpai_offense_weighted_total, Some(16_000));
        assert_eq!(
            five_p.comparison_reason,
            DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        );
        assert!(
            output.contains("Final decision\n  action: Reach\n  discard: 2p"),
            "{output}"
        );
        assert!(
            output.contains("  current tenpai offense weighted total: 20800"),
            "{output}"
        );
        assert!(
            output.contains("  lost by: CurrentTenpaiOffenseWeightedTotal"),
            "{output}"
        );
    }

    // 混フリテンの current-tenpai 比較は自摸打点の探索が重いので、軸とツモ和了確率の表示を
    // 1回の探索結果からまとめて確認する。
    #[test]
    fn mixed_furiten_current_tenpai_scenario_reports_the_self_tsumo_axis_and_hit_probability() {
        let (_, diagnostic, output) = rendered(CURRENT_TENPAI_SELF_TSUMO_SCENARIO, false);
        let candidates = &diagnostic.normal_discard.as_ref().unwrap().candidates;
        let two_p = candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "2p")
            .unwrap();
        let five_p = candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "5p")
            .unwrap();
        let summary = summary_section(&output);

        assert!(two_p.selected);
        assert!(two_p.current_tenpai_expected_self_tsumo_value.is_some());
        assert!(five_p.current_tenpai_expected_self_tsumo_value.is_some());
        assert_eq!(two_p.current_tenpai_offense_weighted_total, None);
        assert_eq!(five_p.current_tenpai_offense_weighted_total, None);
        assert_eq!(
            five_p.comparison_reason,
            DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        );
        assert!(
            output.contains("  current tenpai expected self-tsumo value:"),
            "{output}"
        );
        assert!(
            output.contains("  lost by: CurrentTenpaiExpectedSelfTsumoValue"),
            "{output}"
        );
        assert!(
            summary.contains("  choice 2 lost by: CurrentTenpaiExpectedSelfTsumoValue"),
            "{summary}"
        );

        // 打点で勝った 2p の方がツモ和了確率は低い。診断はその差をそのまま表示する。
        assert!(
            two_p.current_tenpai_expected_self_tsumo_value
                > five_p.current_tenpai_expected_self_tsumo_value
        );
        assert!(
            two_p.current_tenpai_self_tsumo_hit_probability
                < five_p.current_tenpai_self_tsumo_hit_probability
        );
        assert!(
            output.contains(&format!(
                "  current tenpai self-tsumo hit probability: {}",
                format_probability(two_p.current_tenpai_self_tsumo_hit_probability.unwrap())
            )),
            "{output}"
        );
        assert!(
            summary.contains(&format!(
                "  choice 2 self-tsumo hit probability: choice 1 {} / choice 2 {}",
                format_probability(two_p.current_tenpai_self_tsumo_hit_probability.unwrap()),
                format_probability(five_p.current_tenpai_self_tsumo_hit_probability.unwrap()),
            )),
            "{summary}"
        );
    }

    #[test]
    fn unknown_self_tsumo_facts_keep_the_hit_probability_unknown() {
        let (_, diagnostic, output) = rendered(CURRENT_TENPAI_OFFENSE_SCENARIO, false);
        let candidates = &diagnostic.normal_discard.as_ref().unwrap().candidates;
        let tenpai: Vec<_> = candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == 0)
            .collect();

        assert_eq!(tenpai.len(), 2);
        assert!(tenpai.iter().all(|candidate| {
            candidate
                .current_tenpai_self_tsumo_hit_probability
                .is_none()
        }));
        assert!(
            output.contains("  current tenpai self-tsumo hit probability: unknown"),
            "{output}"
        );
        // 確率が unknown でも既存の打点軸の選択と比較理由は変わらない。
        assert!(
            output.contains("Final decision\n  action: Reach\n  discard: 2p"),
            "{output}"
        );
        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 3 lost by: CurrentTenpaiOffenseWeightedTotal"),
            "{summary}"
        );
        assert!(!summary.contains("self-tsumo hit probability"), "{summary}");
    }

    #[test]
    fn ryanshanten_scenario_reports_weighted_next_acceptance_selection() {
        let (_, diagnostic, output) = rendered(RYANSHANTEN_NEXT_ACCEPTANCE_SCENARIO, true);
        let candidates = &diagnostic.normal_discard.as_ref().unwrap().candidates;
        assert_eq!(candidates.len(), 9, "all discard tile types must be legal");
        let selected = candidates
            .iter()
            .find(|candidate| candidate.selected)
            .unwrap();
        let runner_up = candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "6s")
            .unwrap();
        assert_eq!(selected.evaluation.discard.to_mjai_string(), "7p");
        assert_eq!(runner_up.evaluation.discard.to_mjai_string(), "6s");
        assert_eq!(
            runner_up.comparison_reason,
            DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );
        assert!(
            selected.next_acceptance.unwrap().weighted_remaining
                > runner_up.next_acceptance.unwrap().weighted_remaining
        );
        assert!(
            output.contains("weighted next acceptance: 428 remaining / 138 types"),
            "{output}"
        );
        assert!(
            output.contains("choice 2 lost by: WeightedNextAcceptanceRemaining"),
            "{output}"
        );
    }

    #[test]
    fn ryanshanten_scenario_keeps_act_and_diagnostics_consistent() {
        let scenario = scenario_from_json(RYANSHANTEN_NEXT_ACCEPTANCE_SCENARIO);
        let mut agent = NodocchiAgent;
        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        let diagnosed = diagnose(&scenario);
        let with_lookahead = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_LOOKAHEAD,
        );

        assert_eq!(scenario.legal_actions.len(), 9);
        assert_eq!(acted, diagnosed.selected_action);
        assert_eq!(acted, with_lookahead.selected_action);
        assert_eq!(
            acted,
            LegalAction::Dahai {
                tile: TileId::new(60).unwrap()
            }
        );
    }

    #[test]
    fn two_shanten_progress_selection_values_are_visible_in_candidates_and_summary() {
        let (_, diagnostic, output) = rendered(TWO_SHANTEN_EV_SELECTION_SCENARIO, false);
        assert_eq!(action_label(&diagnostic.selected_action), "8m");

        for (discard, expected, formatted) in [
            ("8m", 43_237_279, "43.237"),
            ("9s", 41_878_243, "41.878"),
            ("5m", 40_579_757, "40.579"),
        ] {
            let candidate = cohort_candidate(&diagnostic, discard);
            assert_eq!(
                candidate.two_shanten_progress_self_tsumo_value,
                Some(expected)
            );
            assert_eq!(candidate.two_shanten_expected_self_tsumo_value, None);
            assert_eq!(candidate.expected_self_tsumo_value, None);

            let block = candidate_block(&output, "Normal discard candidates", discard);
            assert!(
                block.contains("  expected self-tsumo value: unknown"),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  two-shanten progress self-tsumo value: {formatted}"
                )),
                "{block}"
            );
        }

        for discard in ["9s", "5m"] {
            assert_eq!(
                cohort_candidate(&diagnostic, discard).comparison_reason,
                DiscardComparisonReason::TwoShantenProgressSelfTsumoValue
            );
        }

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: 8m"), "{summary}");
        assert!(
            summary.contains(
                "  choice 2: 9s\n  choice 2 source: NormalDiscard\n  choice 2 lost by: TwoShantenProgressSelfTsumoValue\n  choice 2 comparison: choice 1 43.237 > choice 2 41.878"
            ),
            "{summary}"
        );
        assert!(
            summary.contains(
                "  choice 3: 5m\n  choice 3 source: NormalDiscard\n  choice 3 lost by: TwoShantenProgressSelfTsumoValue\n  choice 3 comparison: choice 2 41.878 > choice 3 40.579"
            ),
            "{summary}"
        );
    }

    // 1向聴の2候補だけを合法にした scenario から、selected と runner-up の候補診断を取り出す。
    fn iishanten_tenpai_wait_candidates() -> (
        DiscardCandidateDiagnostic,
        DiscardCandidateDiagnostic,
        String,
    ) {
        let (_, diagnostic, output) = rendered(IISHANTEN_TENPAI_WAIT_SCENARIO, false);
        let candidates = diagnostic
            .normal_discard
            .as_ref()
            .expect("normal discard evaluated")
            .candidates
            .clone();
        assert_eq!(candidates.len(), 2);

        let selected = candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("selected candidate")
            .clone();
        let runner_up = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up candidate")
            .clone();
        (selected, runner_up, output)
    }

    #[test]
    fn iishanten_tenpai_wait_scenario_prefers_the_wider_tenpai() {
        // 受け入れは runner-up の方が広いが、テンパイ後の待ちが広い候補を選ぶ。
        let (selected, runner_up, output) = iishanten_tenpai_wait_candidates();

        assert_eq!(selected.evaluation.min_shanten_after_discard(), 1);
        assert_eq!(runner_up.evaluation.min_shanten_after_discard(), 1);
        assert!(
            runner_up.evaluation.acceptance_total_remaining()
                > selected.evaluation.acceptance_total_remaining()
        );

        // 修正前の1手比較では、受け入れの多い runner-up が勝っていた。
        let before =
            bot_logic::compare_discard_evaluations(&runner_up.evaluation, &selected.evaluation);
        assert!(before.candidate_is_better);
        assert_eq!(before.reason, DiscardComparisonReason::AcceptanceRemaining);

        // 修正後は weighted tenpai wait remaining で決着する。
        assert_eq!(
            runner_up.comparison_reason,
            DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
        assert!(
            selected
                .tenpai_wait
                .expect("weighted wait")
                .weighted_remaining
                > runner_up
                    .tenpai_wait
                    .expect("weighted wait")
                    .weighted_remaining
        );
        assert!(
            output.contains("  choice 2 lost by: WeightedTenpaiWaitRemaining"),
            "{output}"
        );
    }

    #[test]
    fn iishanten_tenpai_wait_scenario_shows_the_weighted_wait_of_both_candidates() {
        let (selected, runner_up, output) = iishanten_tenpai_wait_candidates();

        for candidate in [&selected, &runner_up] {
            let metric = candidate.tenpai_wait.expect("weighted wait");
            let block = candidate_block(
                &output,
                "Normal discard candidates",
                &candidate.evaluation.discard.to_mjai_string(),
            );
            assert!(
                block.contains(&format!(
                    "  weighted tenpai wait: {} remaining / {} types",
                    metric.weighted_remaining, metric.weighted_type_count
                )),
                "{block}"
            );
        }
    }

    #[test]
    fn weighted_wait_is_absent_for_non_iishanten_candidates() {
        // 1向聴以外では計算しないので、意味の無い 0 ではなく "-" を出す。
        let (_, diagnostic, output) = rendered(LOOKAHEAD_SCENARIO, false);
        let normal_discard = diagnostic
            .normal_discard
            .as_ref()
            .expect("normal discard evaluated");

        assert!(
            normal_discard
                .candidates
                .iter()
                .all(|candidate| candidate.tenpai_wait.is_none())
        );
        assert!(output.contains("  weighted tenpai wait: -"), "{output}");
        assert!(
            !output.contains("  weighted tenpai wait: 0 remaining"),
            "{output}"
        );
    }

    #[test]
    fn iishanten_tenpai_wait_scenario_selects_the_same_action_with_lookahead() {
        // act() / diagnose() / --lookahead 付き診断で selected action が一致する。
        let scenario = scenario_from_json(IISHANTEN_TENPAI_WAIT_SCENARIO);
        let mut agent = NodocchiAgent;

        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        let diagnostic = diagnose(&scenario);
        let with_lookahead = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_LOOKAHEAD,
        );

        assert_eq!(diagnostic.selected_action, acted);
        assert_eq!(with_lookahead.selected_action, acted);
        assert_eq!(with_lookahead.normal_discard, diagnostic.normal_discard);
    }

    const PERMANENT_FURITEN_SCENARIO: &str = include_str!("../scenarios/permanent_furiten.json");

    // 同じ手牌・同じ待ちで、自分の河だけを変えた対照 scenario。総合ロン可否が自分の河だけで
    // 決まるよう、履歴依存フリテンは両軸とも非該当だと明示する。
    const OPPONENT_RIVER_FURITEN_SCENARIO: &str = r#"{
        "hand": "123456789m123p5s",
        "draw": "9s",
        "player_id": 0,
        "oya": 0,
        "discards": ["E", "5s", "", ""],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false },
        "legal_dahai": "9s 1m"
    }"#;

    // player_id が無く自分の河を特定できない scenario。
    const UNKNOWN_PLAYER_FURITEN_SCENARIO: &str = r#"{
        "hand": "123456789m123p5s",
        "draw": "9s",
        "discards": ["5s E", "", "", ""],
        "legal_dahai": "9s 1m"
    }"#;

    #[test]
    fn permanent_furiten_scenario_reports_the_furiten_tenpai() {
        let (_, diagnostic, output) = rendered(PERMANENT_FURITEN_SCENARIO, false);
        let block = candidate_block(&output, "Normal discard candidates", "9s");

        assert!(block.contains("  permanent furiten: yes"), "{block}");
        assert!(block.contains("  ron: no"), "{block}");
        assert!(block.contains("  tenpai waits: 5s"), "{block}");
        assert!(block.contains("  live tenpai waits: 5s"), "{block}");
        assert!(block.contains("  discarded waits: 5s"), "{block}");
        // ツモ側の残枚数・種類数は既存受け入れのままで、フリテンでも 0 に書き換えない。
        assert!(block.contains("  acceptance: 2 / 1 types"), "{block}");

        // 表示は production と同じ pure helper の結果そのもので、表示専用の判定を持たない。
        let furiten = diagnostic
            .normal_discard_furiten
            .as_ref()
            .expect("恒常フリテン診断がある")
            .iter()
            .find(|furiten| furiten.discard.to_mjai_string() == "9s")
            .expect("打 9s の候補がある");
        let tenpai = furiten.tenpai.as_ref().expect("テンパイになる");
        assert_eq!(furiten.permanent_furiten(), Some(PermanentFuriten::Yes));
        assert_eq!(tenpai.can_ron(), Some(false));
        assert_eq!(tenpai.tsumo_remaining, 2);
        assert_eq!(tenpai.tsumo_type_count, 1);
    }

    const PERMANENT_FURITEN_VISIBLE_WAIT_SCENARIO: &str =
        include_str!("../scenarios/permanent_furiten_visible_wait.json");

    #[test]
    fn a_fully_visible_discarded_wait_is_still_reported_as_furiten() {
        // 3面待ちのうち 3s を自分が捨てていて 3s が4枚とも見えている局面。3s は既存受け入れから
        // 消えるが、恒常フリテンは解除されない。
        let (_, diagnostic, output) = rendered(PERMANENT_FURITEN_VISIBLE_WAIT_SCENARIO, false);
        let block = candidate_block(&output, "Normal discard candidates", "1p");

        assert!(block.contains("  permanent furiten: yes"), "{block}");
        assert!(block.contains("  ron: no"), "{block}");
        assert!(block.contains("  tenpai waits: 3s 6s 9s"), "{block}");
        assert!(block.contains("  live tenpai waits: 6s 9s"), "{block}");
        assert!(block.contains("  discarded waits: 3s"), "{block}");
        // ツモ側は見え牌を反映した既存受け入れのまま。
        assert!(block.contains("  acceptance: 6 / 2 types"), "{block}");

        let furiten = diagnostic
            .normal_discard_furiten
            .as_ref()
            .expect("恒常フリテン診断がある")
            .iter()
            .find(|furiten| furiten.discard.to_mjai_string() == "1p")
            .expect("打 1p の候補がある");
        let tenpai = furiten.tenpai.as_ref().expect("テンパイになる");
        assert_eq!(tenpai.structural_waits.len(), 3);
        assert_eq!(tenpai.live_waits.len(), 2);
        assert_eq!(tenpai.tsumo_type_count, 2);
        assert_eq!(tenpai.tsumo_remaining, 6);
    }

    #[test]
    fn candidates_that_do_not_reach_tenpai_show_no_furiten_lines() {
        let (_, _, output) = rendered(PERMANENT_FURITEN_SCENARIO, false);
        let block = candidate_block(&output, "Normal discard candidates", "1m");

        assert!(block.contains("  shanten: 1"), "{block}");
        assert!(!block.contains("permanent furiten"), "{block}");
    }

    #[test]
    fn a_wait_in_the_opponent_river_is_not_reported_as_furiten() {
        let (_, _, output) = rendered(OPPONENT_RIVER_FURITEN_SCENARIO, false);
        let block = candidate_block(&output, "Normal discard candidates", "9s");

        assert!(block.contains("  permanent furiten: no"), "{block}");
        assert!(block.contains("  ron: yes"), "{block}");
        assert!(block.contains("  discarded waits: none"), "{block}");
    }

    #[test]
    fn an_unknown_player_id_is_not_reported_as_non_furiten() {
        let (scenario, _, output) = rendered(UNKNOWN_PLAYER_FURITEN_SCENARIO, false);
        assert_eq!(scenario.context.player_id(), None);

        let block = candidate_block(&output, "Normal discard candidates", "9s");
        assert!(block.contains("  permanent furiten: unknown"), "{block}");
        assert!(block.contains("  ron: unknown"), "{block}");
        assert!(block.contains("  discarded waits: -"), "{block}");
        assert!(!block.contains("  permanent furiten: no"), "{block}");
    }

    #[test]
    fn permanent_furiten_scenario_selects_the_same_action_everywhere() {
        // フリテン診断は事実の表現だけで、act() / diagnose() / --lookahead の選択を変えない。
        let scenario = scenario_from_json(PERMANENT_FURITEN_SCENARIO);
        let mut agent = NodocchiAgent;

        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        let diagnostic = diagnose(&scenario);
        let with_lookahead = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_LOOKAHEAD,
        );

        assert_eq!(action_label(&acted), "9s");
        assert_eq!(diagnostic.selected_action, acted);
        assert_eq!(with_lookahead.selected_action, acted);
        assert_eq!(
            with_lookahead.normal_discard_furiten,
            diagnostic.normal_discard_furiten
        );
    }

    // 現在は同巡内フリテンだが、自摸 → 今回の打牌で解除される scenario。恒常フリテンにはならない。
    const HISTORY_FURITEN_SAME_TURN_SCENARIO: &str =
        include_str!("../scenarios/history_furiten_same_turn.json");

    #[test]
    fn the_same_turn_furiten_is_cleared_by_the_own_draw_discard() {
        // 現在時点の facts と、ロン可否に使った打牌後の facts を診断上で区別できる。
        let (_, _, output) = rendered(HISTORY_FURITEN_SAME_TURN_SCENARIO, false);
        let history = section(&output, "History furiten");
        assert!(history.contains("  same turn: true"), "{history}");
        assert!(history.contains("  riichi missed win: false"), "{history}");

        let block = candidate_block(&output, "Normal discard candidates", "9s");
        assert!(block.contains("  permanent furiten: no"), "{block}");
        assert!(
            block.contains(
                "  history furiten after discard: same turn false / riichi missed win false"
            ),
            "{block}"
        );
        assert!(block.contains("  ron: yes"), "{block}");
    }

    #[test]
    fn history_furiten_scenario_selects_the_same_action_everywhere() {
        // 履歴依存フリテンを含む局面でも act() / diagnose() / --lookahead の選択は一致する。
        let scenario = scenario_from_json(HISTORY_FURITEN_SAME_TURN_SCENARIO);
        let mut agent = NodocchiAgent;

        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        let diagnostic = diagnose(&scenario);
        let with_lookahead = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_LOOKAHEAD,
        );

        assert_eq!(action_label(&acted), "Reach");
        assert_eq!(
            diagnostic.normal_discard_action.as_ref().map(action_label),
            Some("9s".to_string())
        );
        assert_eq!(diagnostic.selected_action, acted);
        assert_eq!(with_lookahead.selected_action, acted);
        assert_eq!(
            with_lookahead.normal_discard_furiten,
            diagnostic.normal_discard_furiten
        );
        assert_eq!(
            diagnostic.history_furiten,
            scenario.context.history_furiten()
        );
    }

    // 追加オプション無しで打 W の 4p / 7p テンパイになり、リーチが合法手として自動生成される
    // 何切る局面。ダマに役が無いので最終 action は Reach になる。
    const AUTO_REACH_SCENARIO: &str = r#"{
        "hand": "12388m56p234789s3z",
        "dora_indicators": "7s"
    }"#;

    #[test]
    fn an_auto_generated_reach_is_selected_and_matches_act() {
        let (scenario, diagnostic, output) = rendered(AUTO_REACH_SCENARIO, false);
        let mut agent = NodocchiAgent;

        assert!(scenario.legal_actions.contains(&LegalAction::Reach));

        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        assert_eq!(action_label(&acted), "Reach");
        assert_eq!(diagnostic.selected_action, acted);
        assert!(
            diagnostic
                .reach
                .as_ref()
                .is_some_and(ReachDecisionDiagnostic::should_reach),
            "{diagnostic:?}"
        );

        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 1: Reach\n  choice 1 discard: W\n  choice 1 source: Reach"),
            "{summary}"
        );
    }

    const PON_REACTION_SCENARIO: &str =
        include_str!("../../bot-analysis/scenarios/pon_reaction.json");

    #[test]
    fn scenario_section_shows_pon_legal_action() {
        let (_, _, output) = rendered(PON_REACTION_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(
            scenario.contains("  legal actions: Pon P <- P P None"),
            "{scenario}"
        );
        assert!(scenario.contains("  own fixed meld count: 0"), "{scenario}");
        assert!(!scenario.contains("  melds["), "{scenario}");
    }

    #[test]
    fn pon_reaction_selects_the_value_honor_pon() {
        let (scenario, diagnostic, output) = rendered(PON_REACTION_SCENARIO, false);
        assert_eq!(scenario.legal_actions.len(), 2);
        assert!(matches!(scenario.legal_actions[0], LegalAction::Pon { .. }));
        assert_eq!(scenario.legal_actions[1], LegalAction::None);

        let mut agent = NodocchiAgent;
        assert_eq!(
            agent.act(&scenario.context, &scenario.legal_actions),
            scenario.legal_actions[0]
        );
        assert_eq!(diagnostic.selected_action, scenario.legal_actions[0]);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Call);

        assert!(
            output.contains("Final decision\n  action: Pon P <- P P\n  source: Call"),
            "{output}"
        );
    }

    #[test]
    fn pon_reaction_section_shows_why_the_call_is_eligible() {
        let (_, _, output) = rendered(PON_REACTION_SCENARIO, false);
        let call = section(&output, "Call\n");

        assert_eq!(
            call,
            "Call\n  \
             evaluated\n  \
             selected: Pon P <- P P\n  \
             reason: EligibleTenpai\n  \
             candidates: 1\n  \
             Pon P <- P P\n    \
             selected: yes\n    \
             eligible: yes\n    \
             reason: EligibleTenpai\n    \
             kind: Pon\n    \
             current shanten: 1\n    \
             current fixed meld count: 0\n    \
             post-call fixed meld count: 1\n    \
             forbidden discards: P\n    \
             best discard: N\n    \
             shanten after discard: 0\n    \
             acceptance: 8 / 2 types\n    \
             live wait remaining: 8\n    \
             can ron: yes\n    \
             live waits have yaku: yes\n    \
             post-call push/pull: Push (NoThreat)"
        );
    }

    #[test]
    fn verbose_call_candidate_lists_the_live_acceptance_and_yaku() {
        let (_, _, output) = rendered(PON_REACTION_SCENARIO, true);
        let call = section(&output, "Call\n");

        assert!(call.contains("    acceptance tiles:"), "{call}");
        assert!(
            call.contains("      6s: 4 remaining, shanten after draw -1"),
            "{call}"
        );
        assert!(
            call.contains("      9s: 4 remaining, shanten after draw -1"),
            "{call}"
        );
        assert!(call.contains("    winning tile yaku:"), "{call}");
        assert!(call.contains("      6s: 4 remaining, yaku yes"), "{call}");
        assert!(call.contains("      9s: 4 remaining, yaku yes"), "{call}");
    }

    // 234567m 68p 24s E FF の一向聴。FF を Pon して E を切っても一向聴のままで、鳴くと受け入れ
    // だけが増える局面。
    const IISHANTEN_PON_REACTION_SCENARIO: &str = r#"{
        "hand": "234567m68p24s166z",
        "round_wind": "E",
        "player_id": 0,
        "oya": 0,
        "discards": ["", "F", "", ""],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false },
        "legal_dahai": "",
        "legal_pon": [{ "from_player": 1, "tile": "F", "consumed": "F F" }],
        "allow_none": true
    }"#;

    // 既存2副露 + CC 55p E S W の2向聴。C を Pon した後、最良打牌で1向聴になる。
    const TWO_SHANTEN_PON_CALL_SCENARIO: &str = r#"{
        "hand": "55p12377z",
        "round_wind": "E",
        "seat_wind": "E",
        "player_id": 0,
        "oya": 0,
        "discards": ["", "P F C", "", ""],
        "melds": [
            [
                { "kind": "pon", "tiles": "P P P", "called_tile": "P" },
                { "kind": "pon", "tiles": "F F F", "called_tile": "F" }
            ],
            [],
            [],
            []
        ],
        "remaining_tiles": 32,
        "history_furiten": { "same_turn": false, "riichi_missed_win": false },
        "legal_dahai": "",
        "legal_pon": [{ "from_player": 1, "tile": "C", "consumed": "C C" }],
        "allow_none": true
    }"#;

    #[test]
    fn a_two_shanten_call_with_a_higher_value_is_selected_and_visible() {
        let (scenario, diagnostic, output) = rendered(TWO_SHANTEN_PON_CALL_SCENARIO, false);
        let mut agent = NodocchiAgent;
        let acted = agent.act(&scenario.context, &scenario.legal_actions);
        let call = diagnostic.call.as_ref().expect("call diagnostic");
        let candidate = &call.candidates[0];
        let comparison = candidate
            .two_shanten_self_tsumo
            .expect("2向聴 Call / Pass 比較");

        assert_eq!(acted, candidate.action);
        assert_eq!(diagnostic.selected_action, acted);
        assert_eq!(call.selected.as_ref(), Some(&candidate.action));
        assert!(candidate.eligible);
        assert_eq!(
            candidate.reason,
            bot_core::CallDecisionReason::EligibleTwoShantenSelfTsumo
        );
        assert_eq!(candidate.kind, bot_core::CallKind::Pon);
        assert!(matches!(
            &candidate.action,
            LegalAction::Pon { consumed, .. } if consumed.len() == 2
        ));
        assert_eq!(candidate.post_call_shanten(), Some(1));
        assert!(comparison.call_expected_self_tsumo_value.is_some());
        assert!(comparison.pass_expected_self_tsumo_value.is_some());
        assert_eq!(
            comparison.pass_evaluation,
            CallTwoShantenPassEvaluation::Full
        );
        assert_eq!(comparison.comparison, CallIishantenComparison::CallHigher);

        let call_output = section(&output, "Call\n");
        assert!(call_output.contains("Pon C <- C C"), "{call_output}");
        assert!(call_output.contains("    kind: Pon"), "{call_output}");
        assert!(call_output.contains("    best discard: "), "{call_output}");
        assert!(
            call_output.contains("    shanten after discard: 1"),
            "{call_output}"
        );
        assert!(
            call_output.contains("    two-shanten self-tsumo: pass full ")
                && call_output.contains(" / call "),
            "{call_output}"
        );
        assert!(
            call_output.contains("    two-shanten comparison: call higher"),
            "{call_output}"
        );
        // 残り自摸機会が速度優先 policy の閾値未満なので翻数は評価せず、policy も適用されない。
        assert!(
            call_output.contains("    two-shanten speed: draws 8 / han - -> not applied"),
            "{call_output}"
        );
        let summary = summary_section(&output);
        assert!(
            summary.contains("  call two-shanten self-tsumo: pass full ")
                && summary.contains(" / call ")
                && summary.contains("(call higher)"),
            "{summary}"
        );
        assert!(summary.contains("  call post-call discard: "), "{summary}");
    }

    #[test]
    fn a_call_declined_by_the_post_call_push_pull_shows_both_decisions() {
        // Issue #348 の代表局面。Call / Pass 比較では成立したが、鳴き後の既存 Push/Pull が Fold
        // なので鳴かない。
        let (_, _, output) = rendered(
            include_str!("../scenarios/issue_348_pon_5s_before_call.json"),
            false,
        );
        let call = section(&output, "Call\n");
        assert!(call.contains("    reason: PostCallNotPush"), "{call}");
        assert!(
            call.contains("    two-shanten comparison: call higher"),
            "{call}"
        );
        assert!(
            call.contains("    call / pass eligible reason: EligibleTwoShantenSelfTsumo"),
            "{call}"
        );
        assert!(
            call.contains("    post-call push/pull: Fold (IishantenAgainstHighOpenHand)"),
            "{call}"
        );

        let summary = summary_section(&output);
        assert!(summary.contains("  call: no"), "{summary}");
        assert!(
            summary.contains("  call reason: PostCallNotPush (first candidate)"),
            "{summary}"
        );
        assert!(summary.contains("(call higher)"), "{summary}");
        assert!(
            summary.contains("  call post-call push/pull: Fold (IishantenAgainstHighOpenHand)"),
            "{summary}"
        );
    }

    #[test]
    fn an_iishanten_call_candidate_shows_the_pass_and_post_call_acceptance() {
        let (_, diagnostic, output) = rendered(IISHANTEN_PON_REACTION_SCENARIO, false);
        let call = section(&output, "Call\n");

        assert_eq!(
            call,
            "Call\n  \
             evaluated\n  \
             selected: none\n  \
             reason: IishantenSelfTsumoUnknown\n  \
             candidates: 1\n  \
             Pon F <- F F\n    \
             selected: no\n    \
             eligible: no\n    \
             reason: IishantenSelfTsumoUnknown\n    \
             kind: Pon\n    \
             current shanten: 1\n    \
             current fixed meld count: 0\n    \
             post-call fixed meld count: 1\n    \
             forbidden discards: F\n    \
             best discard: E\n    \
             shanten after discard: 1\n    \
             acceptance: 20 / 6 types\n    \
             live wait remaining: -\n    \
             can ron: unknown\n    \
             live waits have yaku: unknown\n    \
             iishanten acceptance: pass 8 / 2 types -> call 20 / 6 types (delta +12 / +4 types)\n    \
             fixed meld yaku guaranteed: yes\n    \
             iishanten self-tsumo: pass unknown / call unknown\n    \
             iishanten comparison: unknown\n    \
             reaction source player: 1"
        );

        // 表示した値は診断が持つ値そのもので、formatter は受け入れも役保証も求め直さない。
        let candidate = &diagnostic.call.as_ref().unwrap().candidates[0];
        let acceptance = candidate.iishanten_acceptance.unwrap();
        assert_eq!(acceptance.pass_acceptance_remaining, 8);
        assert_eq!(acceptance.pass_acceptance_type_count, 2);
        assert_eq!(acceptance.post_call_acceptance_remaining, 20);
        assert_eq!(acceptance.post_call_acceptance_type_count, 6);
        assert_eq!(acceptance.acceptance_remaining_delta(), 12);
        assert_eq!(acceptance.acceptance_type_delta(), 4);
        assert!(acceptance.fixed_melds_guarantee_yaku);
    }

    #[test]
    fn an_iishanten_call_candidate_is_still_not_selected() {
        let (scenario, diagnostic, output) = rendered(IISHANTEN_PON_REACTION_SCENARIO, false);

        let mut agent = NodocchiAgent;
        assert_eq!(
            agent.act(&scenario.context, &scenario.legal_actions),
            LegalAction::None
        );
        assert_eq!(diagnostic.call.as_ref().unwrap().selected, None);
        assert!(
            output.contains("Final decision\n  action: None"),
            "{output}"
        );
    }

    #[test]
    fn summary_only_reports_the_production_iishanten_call_comparison() {
        // 門前のまま進めた方が手変わりの経路を多く持つため、Call が上回るのは残り自摸機会が
        // 少ない局面。
        let json = IISHANTEN_PON_REACTION_SCENARIO.replace(
            "\"allow_none\": true",
            "\"remaining_tiles\": 12, \"allow_none\": true",
        );
        let (scenario, diagnostic, output) = rendered(&json, false);
        let mut agent = NodocchiAgent;
        let acted = agent.act(&scenario.context, &scenario.legal_actions);

        assert_eq!(diagnostic.selected_action, acted);
        assert!(matches!(acted, LegalAction::Pon { .. }));
        let summary = summary_section(&output);
        assert!(
            summary.contains("  call reason: EligibleIishantenSelfTsumo"),
            "{summary}"
        );
        assert!(
            summary.contains("  call self-tsumo: pass ")
                && summary.contains(" / call ")
                && summary.contains("(call higher)"),
            "{summary}"
        );
        assert!(summary.contains("  call post-call discard: E"), "{summary}");
    }

    #[test]
    fn kan_section_is_not_evaluated_without_a_legal_kan() {
        assert_eq!(format_kan(None), "Kan\n  not evaluated");
    }

    // 自己リーチ前の暗槓。scenario から section まで通しで、暗槓前後の比較値を確認する。
    #[test]
    fn kan_section_reports_the_production_ankan_of_a_scenario() {
        let scenario = scenario_from_json(
            r#"{
                "hand": "123456789m1p111z",
                "draw": "E",
                "player_id": 0,
                "oya": 0,
                "round_wind": "E",
                "history_furiten": { "same_turn": false, "riichi_missed_win": false },
                "legal_ankan": ["E E E E"]
            }"#,
        );
        let diagnostic = diagnose(&scenario);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Kan);

        let output = format_diagnostic(&scenario, &diagnostic, false);
        assert!(
            output.contains("Final decision\n  action: Ankan E E E E\n  source: Kan"),
            "{output}"
        );
        let kan = section(&output, "Kan\n");
        assert!(kan.contains("  selected: Ankan E E E E"), "{kan}");
        assert!(kan.contains("  reason: EligibleAnkanNoRegression"), "{kan}");
        // 暗槓前後の既存評価をそのまま並べる。向聴・受け入れだけでなく攻撃打点も出す。
        assert!(
            kan.contains("    baseline: shanten 0 / acceptance 3 / 1 types / Damaten "),
            "{kan}"
        );
        assert!(
            kan.contains("    post-kan: shanten 0 / acceptance 3 / 1 types / Damaten "),
            "{kan}"
        );
    }

    // 加槓は合法手として渡した1件が候補に並び、搶槓 hard-safe の内訳を3家ぶん出す。
    //
    // 牌136枚の物理制約と矛盾しない局面で、3家とも hard-safe になり加槓を採用する。
    #[test]
    fn kan_section_reports_the_chankan_hard_safety_of_a_kakan_scenario() {
        let scenario = scenario_from_json(KAKAN_HARD_SAFE_SCENARIO);
        let diagnostic = diagnose(&scenario);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Kan);

        let output = format_diagnostic(&scenario, &diagnostic, false);
        let kan = section(&output, "Kan\n");
        assert!(kan.contains("  selected: Kakan E <- E E E"), "{kan}");
        assert!(kan.contains("  reason: EligibleKakanNoRegression"), "{kan}");
        assert!(kan.contains("    kind: Kakan"), "{kan}");
        // tile は追加する4枚目で、元 Pon はそのまま診断に残す。
        assert!(kan.contains("    tile: E"), "{kan}");
        assert!(
            kan.contains("    matching pon: Pon E E E (called E)"),
            "{kan}"
        );
        // 加槓は Pon の置換なので副露済み面子数は変わらない。
        assert!(kan.contains("    current fixed meld count: 1"), "{kan}");
        assert!(kan.contains("    post-kan fixed meld count: 1"), "{kan}");
        // player 1 は Pon の元になった東を捨てた本人、player 2 / 3 は公開副露者で東の
        // structural completion が 0。根拠の違いが3家ぶん読める。
        assert!(kan.contains("    chankan hard-safe: yes (E)"), "{kan}");
        assert!(
            kan.contains(
                "      player 1: hard-safe RiverFuriten / river furiten yes / structural completion not evaluated"
            ),
            "{kan}"
        );
        for player in [2, 3] {
            assert!(
                kan.contains(&format!(
                    "      player {player}: hard-safe NoStructuralCompletion / river furiten no / structural completion 0"
                )),
                "{kan}"
            );
        }

        // Summary からも候補の種別・対象牌・搶槓 hard-safe・理由・採否を読める。
        let summary = summary_section(&output);
        assert!(summary.contains("  kan: Kakan E <- E E E"), "{summary}");
        assert!(
            summary.contains("  kan reason: EligibleKakanNoRegression"),
            "{summary}"
        );
        assert!(
            summary.contains(
                "  kan candidate: Kakan E / chankan hard-safe yes / EligibleKakanNoRegression / selected yes"
            ),
            "{summary}"
        );
    }

    // 自己リーチ後の暫定 policy。比較を行わないので、両 side の値は `-` のままになる。
    #[test]
    fn kan_section_reports_the_provisional_ankan_after_own_reach() {
        let scenario = scenario_from_json(
            r#"{
                "hand": "123456789m1p111z",
                "draw": "E",
                "player_id": 0,
                "oya": 0,
                "round_wind": "E",
                "reached": [true, false, false, false],
                "legal_dahai": "E",
                "legal_ankan": ["E E E E"]
            }"#,
        );
        let diagnostic = diagnose(&scenario);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Kan);

        let output = format_diagnostic(&scenario, &diagnostic, false);
        let kan = section(&output, "Kan\n");
        assert!(kan.contains("  selected: Ankan E E E E"), "{kan}");
        assert!(
            kan.contains("  reason: EligibleAnkanAfterOwnReach"),
            "{kan}"
        );
        assert!(kan.contains("    baseline discard: -"), "{kan}");
        assert!(kan.contains("    baseline: -"), "{kan}");
        assert!(kan.contains("    post-kan: -"), "{kan}");
    }

    #[test]
    fn kan_section_shows_the_compared_hands_of_every_candidate() {
        let ankan = LegalAction::Ankan {
            consumed: (108..112)
                .map(|value| TileId::new(value).unwrap())
                .collect(),
        };
        let kakan = LegalAction::Kakan {
            tile: TileId::new(132).unwrap(),
            consumed: (133..136)
                .map(|value| TileId::new(value).unwrap())
                .collect(),
        };
        let kan = KanDecisionDiagnostic {
            selected: Some(ankan.clone()),
            reason: KanDecisionReason::EligibleAnkanNoRegression,
            candidates: vec![
                KanCandidateDiagnostic {
                    action: kakan,
                    kind: KanKind::Kakan,
                    tile: TileType::from_mjai_type_str("C").ok(),
                    matching_pon: Some(Meld::new(
                        MeldKind::Pon,
                        (133..136)
                            .map(|value| TileId::new(value).unwrap())
                            .collect(),
                        TileId::new(133),
                    )),
                    chankan: Some(KakanChankanDiagnostic {
                        tile: TileType::from_mjai_type_str("C").expect("中"),
                        opponents: vec![
                            KakanChankanOpponent {
                                player: 1,
                                river_furiten: true,
                                structural_completion_weight: None,
                                safety: KakanChankanSafety::RiverFuriten,
                            },
                            KakanChankanOpponent {
                                player: 2,
                                river_furiten: false,
                                structural_completion_weight: Some(12),
                                safety: KakanChankanSafety::StructuralCompletionPossible,
                            },
                            KakanChankanOpponent {
                                player: 3,
                                river_furiten: false,
                                structural_completion_weight: None,
                                safety: KakanChankanSafety::StructuralModelUnavailable,
                            },
                        ],
                        hard_safe: false,
                    }),
                    current_fixed_meld_count: FixedMeldCount::new(1),
                    post_kan_fixed_meld_count: FixedMeldCount::new(1),
                    baseline_discard: None,
                    baseline: None,
                    post_kan: None,
                    eligible: false,
                    selected: false,
                    reason: KanDecisionReason::KakanChankanNotHardSafe,
                },
                KanCandidateDiagnostic {
                    action: ankan,
                    kind: KanKind::Ankan,
                    tile: TileType::from_mjai_type_str("E").ok(),
                    matching_pon: None,
                    chankan: None,
                    current_fixed_meld_count: FixedMeldCount::new(0),
                    post_kan_fixed_meld_count: FixedMeldCount::new(1),
                    baseline_discard: TileType::from_mjai_type_str("E").ok(),
                    baseline: Some(KanHandDiagnostic {
                        shanten: 0,
                        acceptance_remaining: 3,
                        acceptance_type_count: 1,
                        offense: Some(TenpaiOffenseValue {
                            mode: TenpaiOffenseMode::Damaten,
                            value: OffenseValue::Known {
                                weighted_total: 11_700,
                                total_remaining: 3,
                            },
                        }),
                    }),
                    post_kan: Some(KanHandDiagnostic {
                        shanten: 0,
                        acceptance_remaining: 3,
                        acceptance_type_count: 1,
                        offense: Some(TenpaiOffenseValue {
                            mode: TenpaiOffenseMode::Damaten,
                            value: OffenseValue::Known {
                                weighted_total: 24_000,
                                total_remaining: 3,
                            },
                        }),
                    }),
                    eligible: true,
                    selected: true,
                    reason: KanDecisionReason::EligibleAnkanNoRegression,
                },
            ],
        };

        assert_eq!(
            format_kan(Some(&kan)),
            "Kan\n  \
             evaluated\n  \
             selected: Ankan E E E E\n  \
             reason: EligibleAnkanNoRegression\n  \
             candidates: 2\n  \
             Kakan C <- C C C\n    \
             selected: no\n    \
             eligible: no\n    \
             reason: KakanChankanNotHardSafe\n    \
             kind: Kakan\n    \
             tile: C\n    \
             matching pon: Pon C C C (called C)\n    \
             chankan hard-safe: no (C)\n      \
             player 1: hard-safe RiverFuriten / river furiten yes / structural completion not evaluated\n      \
             player 2: unsafe StructuralCompletionPossible / river furiten no / structural completion 12\n      \
             player 3: unknown StructuralModelUnavailable / river furiten no / structural completion not evaluated\n    \
             current fixed meld count: 1\n    \
             post-kan fixed meld count: 1\n    \
             baseline discard: -\n    \
             baseline: -\n    \
             post-kan: -\n  \
             Ankan E E E E\n    \
             selected: yes\n    \
             eligible: yes\n    \
             reason: EligibleAnkanNoRegression\n    \
             kind: Ankan\n    \
             tile: E\n    \
             matching pon: -\n    \
             chankan hard-safe: -\n    \
             current fixed meld count: 0\n    \
             post-kan fixed meld count: 1\n    \
             baseline discard: E\n    \
             baseline: shanten 0 / acceptance 3 / 1 types / Damaten 11700\n    \
             post-kan: shanten 0 / acceptance 3 / 1 types / Damaten 24000"
        );
    }

    #[test]
    fn summary_shows_the_compared_call_candidate_of_the_analysis_result() {
        // 比較対象の候補を選ぶのは bot-analysis で、formatter はその候補の値を並べるだけ。
        let action = LegalAction::Pon {
            tile: TileId::new(16).unwrap(),
            consumed: vec![TileId::new(17).unwrap(), TileId::new(18).unwrap()],
        };
        let call = AnalysisCall {
            selected: None,
            reason: CallDecisionReason::PostCallNotIishanten,
            reason_source: AnalysisCallReasonSource::FirstCandidate,
            compared_candidate: Some(AnalysisCallCandidate {
                action: action.clone(),
                reason: CallDecisionReason::PassSelfTsumoNotLower,
                is_reason_source: false,
                post_call_discard: Some(AnalysisDiscardTile {
                    tile: TileType::new(4).unwrap(),
                    red_five: true,
                }),
                self_tsumo: AnalysisCallSelfTsumo::TwoShanten {
                    pass_evaluation: CallTwoShantenPassEvaluation::Full,
                    comparison: AnalysisCallSelfTsumoComparison {
                        pass_expected_self_tsumo_value: Some(378_060_000),
                        call_expected_self_tsumo_value: Some(41_069_000),
                        verdict: CallIishantenComparison::PassNotLower,
                    },
                },
                post_call_push_pull: None,
            }),
        };

        assert_eq!(
            summary_call_lines(&call),
            [
                "  call: no".to_string(),
                "  call reason: PostCallNotIishanten (first candidate)".to_string(),
                format!(
                    "  call compared candidate: {} (PassSelfTsumoNotLower)",
                    action_label(&action)
                ),
                "  call two-shanten self-tsumo: pass full 378.060 / call 41.069 (pass not lower)"
                    .to_string(),
                "  call post-call discard: 5mr".to_string(),
            ]
        );
    }

    #[test]
    fn an_immediate_tenpai_call_candidate_has_no_iishanten_acceptance_lines() {
        let (_, diagnostic, output) = rendered(PON_REACTION_SCENARIO, false);
        let call = section(&output, "Call\n");

        assert_eq!(
            diagnostic.call.as_ref().unwrap().candidates[0].iishanten_acceptance,
            None
        );
        assert!(!call.contains("iishanten acceptance"), "{call}");
        assert!(!call.contains("fixed meld yaku guaranteed"), "{call}");
    }

    #[test]
    fn pon_reaction_summary_reports_the_call_source() {
        let (_, _, output) = rendered(PON_REACTION_SCENARIO, false);
        let summary = summary_section(&output);
        assert_eq!(
            summary,
            "Summary\n  \
             choice 1: Pon P <- P P\n  \
             choice 1 source: Call\n\n  \
             call: Pon P <- P P\n  \
             call reason: EligibleTenpai"
        );
    }

    #[test]
    fn menzen_agent_keeps_none_on_the_pon_reaction_scenario() {
        let scenario = scenario_from_json(PON_REACTION_SCENARIO);

        let mut menzen = MenzenAgent::default();
        assert_eq!(
            menzen.act(&scenario.context, &scenario.legal_actions),
            LegalAction::None
        );

        let mut nodocchi = NodocchiAgent;
        assert_eq!(
            nodocchi.act(&scenario.context, &scenario.legal_actions),
            scenario.legal_actions[0]
        );
    }

    #[test]
    fn call_section_is_not_evaluated_without_a_legal_chi_or_pon() {
        let (_, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        assert_eq!(diagnostic.call, None);
        assert_eq!(section(&output, "Call\n"), "Call\n  not evaluated");
    }

    #[test]
    fn scenario_section_omits_meld_lines_without_melds() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(!scenario.contains("  melds["), "{scenario}");
        assert!(scenario.contains("  own fixed meld count: 0"), "{scenario}");
    }

    #[test]
    fn scenario_section_shows_no_fixed_meld_count_without_player_id() {
        let (_, _, output) = rendered(r#"{"hand": "123m456p789s11z"}"#, false);
        let scenario = section(&output, "Scenario");
        assert!(
            scenario.contains("  own fixed meld count: None"),
            "{scenario}"
        );
    }

    // 白ポン1組 + 123456m 78p 55s + ツモ N。N を切ると副露込みの通常形テンパイ (待ち 6p / 9p)。
    const ONE_MELD_TENPAI_SCENARIO: &str = r#"{
        "hand": "123456m78p55s",
        "draw": "N",
        "player_id": 0,
        "oya": 1,
        "discards": ["", "P", "", ""],
        "melds": [
            [{"kind": "pon", "tiles": "P P P", "called_tile": "P"}],
            [],
            [],
            []
        ]
    }"#;

    #[test]
    fn normal_discard_candidates_use_the_fixed_meld_aware_evaluation() {
        let (_, _, output) = rendered(ONE_MELD_TENPAI_SCENARIO, false);
        let scenario = section(&output, "Scenario");
        assert!(scenario.contains("  own fixed meld count: 1"), "{scenario}");

        let north = candidate_block(&output, "Normal discard candidates", "N");
        assert!(north.contains("  selected: yes"), "{north}");
        assert!(north.contains("  shanten: 0"), "{north}");
        assert!(north.contains("  acceptance: 8 / 2 types"), "{north}");
    }

    #[test]
    fn fixed_meld_aware_summary_selects_the_tenpai_discard() {
        let (_, _, output) = rendered(ONE_MELD_TENPAI_SCENARIO, false);
        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: N"), "{summary}");
        assert!(
            summary.contains("  choice 1 source: NormalDiscard"),
            "{summary}"
        );
        assert!(summary.contains("  choice 2 lost by: Shanten"), "{summary}");

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains("    min shanten after discard: 0"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    acceptance: 8 / 2 types"),
            "{push_pull}"
        );
    }

    #[test]
    fn verbose_candidate_shows_no_chiitoitsu_or_kokushi_with_fixed_melds() {
        let (_, _, output) = rendered(ONE_MELD_TENPAI_SCENARIO, true);
        let north = candidate_block(&output, "Normal discard candidates", "N");

        assert!(north.contains("  standard shanten: 0"), "{north}");
        assert!(north.contains("  chiitoitsu shanten: -"), "{north}");
        assert!(north.contains("  kokushi shanten: -"), "{north}");
        assert!(
            north.contains("    6p: 4 remaining, shanten after draw -1"),
            "{north}"
        );
        assert!(
            north.contains("    9p: 4 remaining, shanten after draw -1"),
            "{north}"
        );
    }

    #[test]
    fn verbose_candidate_keeps_chiitoitsu_and_kokushi_without_melds() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, true);
        let north = candidate_block(&output, "Normal discard candidates", "N");

        assert!(north.contains("  standard shanten: 2"), "{north}");
        assert!(north.contains("  chiitoitsu shanten: 4"), "{north}");
        assert!(north.contains("  kokushi shanten: 8"), "{north}");
    }

    #[test]
    fn concealed_scenario_selection_is_unchanged() {
        // 副露が無い既存 scenario の上位 choice は fixed meld 対応後も変わらない。
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: W"), "{summary}");
        assert!(summary.contains("  choice 2: N"), "{summary}");
        assert!(summary.contains("  choice 3: S"), "{summary}");
        assert!(
            summary.contains("  choice 2 lost by: StableOrder"),
            "{summary}"
        );
        assert!(
            summary.contains("  choice 3 lost by: ValueHonor"),
            "{summary}"
        );
    }

    #[test]
    fn diagnostic_own_fixed_meld_count_matches_the_context() {
        let (scenario, diagnostic, _) = rendered(OWN_PON_SCENARIO, false);
        assert_eq!(
            diagnostic.own_fixed_meld_count,
            scenario.context.own_fixed_meld_count()
        );
        assert_eq!(
            diagnostic.own_fixed_meld_count.map(FixedMeldCount::get),
            Some(1)
        );
    }

    #[test]
    fn scenario_section_marks_missing_inputs() {
        let (_, _, output) = rendered(r#"{"hand": "123m456p789s11z"}"#, false);
        let scenario = section(&output, "Scenario");
        assert!(scenario.contains("  draw: None"), "{scenario}");
        assert!(scenario.contains("  dora indicators: none"), "{scenario}");
        assert!(scenario.contains("  round wind: None"), "{scenario}");
        assert!(scenario.contains("  seat wind: None"), "{scenario}");
        assert!(scenario.contains("  player id: None"), "{scenario}");
        assert!(scenario.contains("  oya: None"), "{scenario}");
        assert!(scenario.contains("  reached players: none"), "{scenario}");
    }

    #[test]
    fn final_decision_comes_from_the_diagnostic() {
        let (_, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        let final_decision = section(&output, "Final decision");
        assert!(
            final_decision.contains(&format!(
                "  action: {}",
                action_label(&diagnostic.selected_action)
            )),
            "{final_decision}"
        );
        assert!(
            final_decision.contains(&format!(
                "  source: {}",
                source_label(diagnostic.selected_source)
            )),
            "{final_decision}"
        );
    }

    #[test]
    fn final_action_matches_agent_act() {
        for json in [NORMAL_SCENARIO, DEFENSE_SCENARIO] {
            let scenario = scenario_from_json(json);
            let diagnostic = diagnose(&scenario);
            let mut agent = NodocchiAgent;
            let acted = agent.act(&scenario.context, &scenario.legal_actions);
            assert_eq!(diagnostic.selected_action, acted);

            let output = format_diagnostic(&scenario, &diagnostic, false);
            let final_decision = section(&output, "Final decision");
            assert!(
                final_decision.contains(&format!("  action: {}", action_label(&acted))),
                "{final_decision}"
            );
        }
    }

    #[test]
    fn normal_discard_section_shows_every_candidate() {
        let (_, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        let normal_discard = diagnostic.normal_discard.as_ref().unwrap();
        assert!(!normal_discard.candidates.is_empty());

        let candidates = section(&output, "Normal discard candidates");
        for candidate in &normal_discard.candidates {
            assert!(
                output.contains(&format!(
                    "\n{}\n  selected:",
                    discard_label(&candidate.evaluation)
                )),
                "missing candidate {} in:\n{candidates}",
                discard_label(&candidate.evaluation)
            );
        }
    }

    #[test]
    fn normal_discard_candidate_shows_default_fields() {
        let (_, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        let selected = diagnostic
            .normal_discard
            .as_ref()
            .unwrap()
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .unwrap();
        let block = candidate_block(
            &output,
            "Normal discard candidates",
            &discard_label(&selected.evaluation),
        );

        assert!(block.contains("  selected: yes"), "{block}");
        assert!(
            block.contains(&format!(
                "  shanten: {}",
                selected.evaluation.min_shanten_after_discard()
            )),
            "{block}"
        );
        assert!(
            block.contains(&format!(
                "  acceptance: {} / {} types",
                selected.evaluation.acceptance_total_remaining(),
                selected.evaluation.acceptance_type_count()
            )),
            "{block}"
        );
        assert!(block.contains("  iishanten shape:"), "{block}");
        assert!(block.contains("  shape penalty:"), "{block}");
        assert!(block.contains("  floating tile value:"), "{block}");
        assert!(block.contains("  isolated:"), "{block}");
        assert!(block.contains("  discarded dora:"), "{block}");
        assert!(block.contains("  discarded value honor:"), "{block}");
        assert!(block.contains("  red five:"), "{block}");
        assert!(!block.contains("  lost by:"), "{block}");
    }

    #[test]
    fn normal_discard_candidate_shows_comparison_reason() {
        let (_, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        let losers: Vec<&DiscardCandidateDiagnostic> = diagnostic
            .normal_discard
            .as_ref()
            .unwrap()
            .candidates
            .iter()
            .filter(|candidate| !candidate.selected)
            .collect();
        assert!(!losers.is_empty());

        for candidate in losers {
            let block = candidate_block(
                &output,
                "Normal discard candidates",
                &discard_label(&candidate.evaluation),
            );
            assert!(block.contains("  selected: no"), "{block}");
            assert!(
                block.contains(&format!("  lost by: {:?}", candidate.comparison_reason)),
                "{block}"
            );
        }
    }

    #[test]
    fn verbose_adds_candidate_details() {
        let (_, _, default_output) = rendered(NORMAL_SCENARIO, false);
        let (_, _, verbose_output) = rendered(NORMAL_SCENARIO, true);

        assert!(!default_output.contains("standard shanten:"));
        assert!(!default_output.contains("acceptance tiles:"));
        assert!(!default_output.contains("shape breakdown:"));

        assert!(verbose_output.contains("  standard shanten:"));
        assert!(verbose_output.contains("  chiitoitsu shanten:"));
        assert!(verbose_output.contains("  kokushi shanten:"));
        assert!(verbose_output.contains("  acceptance tiles:"));
        assert!(verbose_output.contains("  shape breakdown:"));
        assert!(verbose_output.contains("  pair context:"));
        assert!(verbose_output.contains("  block context:"));
        assert!(verbose_output.contains("  floating tile value breakdown:"));
        assert!(verbose_output.len() > default_output.len());
    }

    #[test]
    fn push_pull_section_matches_diagnostic() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let decision = diagnostic.push_pull_decision.unwrap();
        let inputs = diagnostic.push_pull_inputs.unwrap();

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains(&format!("  mode: {:?}", decision.mode)),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!("  reason: {:?}", decision.reason)),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "  opponent reach count: {}",
                inputs.opponent_reach_count
            )),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!("  dealer reacher: {}", inputs.dealer_reacher)),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!("  self dealer: {}", inputs.self_dealer)),
            "{push_pull}"
        );

        if let Some(offense) = inputs.offense {
            assert!(
                push_pull.contains(&format!(
                    "    min shanten after discard: {}",
                    offense.min_shanten_after_discard
                )),
                "{push_pull}"
            );
            assert!(
                push_pull.contains(&format!(
                    "    acceptance: {} / {} types",
                    offense.acceptance_total_remaining, offense.acceptance_type_count
                )),
                "{push_pull}"
            );
            assert!(
                push_pull.contains(&format!(
                    "    standard iishanten shape: {:?}",
                    offense.standard_iishanten_shape_after_discard
                )),
                "{push_pull}"
            );
        }
    }

    #[test]
    fn push_pull_section_shows_the_tenpai_offense_value() {
        // 攻撃継続時の攻撃モード・確定打点・適用 threshold は判断に使った値そのものを出す。
        let (_, diagnostic, output) = rendered(DAMATEN_HIGH_VALUE_SCENARIO, false);
        let inputs = diagnostic.push_pull_inputs.unwrap();
        let offense = inputs.offense.unwrap();
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains(&format!("      offense mode: {:?}", value.mode)),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      weighted average: {}",
                value.value.average_total().expect("攻撃打点が確定している")
            )),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      weighted total: {}",
                value
                    .value
                    .weighted_total()
                    .expect("攻撃打点が確定している")
            )),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "    strong tenpai requirement: {}",
                strong_tenpai_requirement_label(
                    offense.strong_tenpai_requirement(inputs.dealer_reacher)
                )
            )),
            "{push_pull}"
        );
    }

    #[test]
    fn push_pull_section_reports_an_unevaluated_tenpai_offense_value() {
        // 打牌後がテンパイでなければ攻撃打点を評価しないので、その旨だけを出す。
        let (_, diagnostic, output) = rendered(LOW_VALUE_IISHANTEN_SCENARIO, false);
        let inputs = diagnostic.push_pull_inputs.unwrap();
        let offense = inputs.offense.unwrap();
        assert_eq!(offense.tenpai_offense_value_after_discard, None);
        assert_eq!(
            offense.strong_tenpai_requirement(inputs.dealer_reacher),
            None
        );

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains("    tenpai offense value: not evaluated"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    strong tenpai requirement: -"),
            "{push_pull}"
        );
    }

    // 場風と自分の席まで既知の1向聴。将来打点まで確定できる局面。
    const KNOWN_VALUE_IISHANTEN_SCENARIO: &str = r#"{
        "hand": "12m68m445p789p567s",
        "draw": "4p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 2,
        "history_furiten": { "same_turn": false, "riichi_missed_win": false },
        "legal_dahai": "1m 5p"
    }"#;

    #[test]
    fn push_pull_section_shows_the_iishanten_forward_metrics() {
        // 選んだ打牌が1向聴なら、通常打牌選択が使った前方集計値をそのまま出す。
        let (_, diagnostic, output) = rendered(KNOWN_VALUE_IISHANTEN_SCENARIO, false);
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();
        assert_eq!(offense.min_shanten_after_discard, 1);
        let forward = offense
            .iishanten_forward_metrics
            .expect("1向聴の前方集計値がある");
        let value = forward.prospective_value.expect("将来打点を確定できる");
        let wait = forward.tenpai_wait.expect("テンパイ待ちの集計値がある");

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains(&format!("      weighted prospective value: {value}")),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      weighted tenpai wait: {} remaining / {} types",
                wait.weighted_remaining, wait.weighted_type_count
            )),
            "{push_pull}"
        );
    }

    #[test]
    fn push_pull_section_reports_an_unknown_prospective_value() {
        // 打点を確定できない枝がある1向聴では、0点へ潰さず unknown と出す。待ちは出る。
        let (_, diagnostic, output) = rendered(LOW_VALUE_IISHANTEN_SCENARIO, false);
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();
        let forward = offense
            .iishanten_forward_metrics
            .expect("1向聴の前方集計値がある");
        assert_eq!(forward.prospective_value, None);

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains("      weighted prospective value: unknown"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      weighted tenpai wait: {}",
                format_tenpai_wait(forward.tenpai_wait)
            )),
            "{push_pull}"
        );
    }

    #[test]
    fn push_pull_section_reports_no_forward_metrics_outside_iishanten() {
        // 1向聴でない打牌では前方集計値を持たないので、その旨だけを出す。
        let (_, diagnostic, output) = rendered(HIGH_VALUE_TENPAI_UNDER_REACH_SCENARIO, false);
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();
        assert_eq!(offense.min_shanten_after_discard, TENPAI_SHANTEN);
        assert_eq!(offense.iishanten_forward_metrics, None);

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains("    iishanten forward metrics: none"),
            "{push_pull}"
        );
    }

    // 単独の子リーチに対する 6s 待ち3枚のテンパイ。ダマ 7700 なので打点を理由に押す。
    const HIGH_VALUE_TENPAI_UNDER_REACH_SCENARIO: &str = r#"{
        "hand": "234678m 22p 34455s",
        "draw": "N",
        "dora_indicators": "1p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 2,
        "reached": [false, true, false, false],
        "extra_visible_tiles": "333s 6s",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    #[test]
    fn summary_shows_the_tenpai_offense_value_behind_a_push() {
        // 3枚待ちでも打点が 5200 以上なので押す。summary だけで理由をたどれる。
        let (_, _, output) = rendered(HIGH_VALUE_TENPAI_UNDER_REACH_SCENARIO, false);
        let summary = summary_section(&output);

        assert!(summary.contains("  push/pull: Push"), "{summary}");
        assert!(
            summary.contains("  push/pull reason: StrongTenpaiAgainstReach"),
            "{summary}"
        );
        assert!(
            summary.contains("  offense live wait: 3 remaining / 1 types"),
            "{summary}"
        );
        assert!(summary.contains("  offense furiten: no"), "{summary}");
        assert!(summary.contains("  offense ron: yes"), "{summary}");
        assert!(
            summary.contains("  offense value: Damaten 7700 / total: 23100"),
            "{summary}"
        );
        assert!(
            summary.contains("  strong tenpai requirement: weighted total >= 15600"),
            "{summary}"
        );
    }

    #[test]
    fn summary_shows_the_fallback_threshold_without_a_scoring_context() {
        // 場風・自風が不明で打点を確定できない局面は、従来どおり6枚が境界になる。
        let (_, _, output) = rendered(TENPAI_UNDER_REACH_SCENARIO, false);
        let summary = summary_section(&output);

        assert!(
            summary.contains("  offense value: Reach unknown / total: unknown"),
            "{summary}"
        );
        assert!(
            summary.contains("  strong tenpai requirement: live wait >= 6"),
            "{summary}"
        );
    }

    #[test]
    fn push_pull_section_shows_simple_value_proxy() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains(&format!(
                "    simple value proxy after discard: {}",
                offense.simple_value_proxy_after_discard()
            )),
            "{push_pull}"
        );
    }

    // 自分の白ポンと concealed のドラ 4p。簡易打点 proxy が concealed + 自分の fixed meld になる。
    const OWN_MELD_VALUE_SCENARIO: &str = r#"{
        "hand": "234m455p789s",
        "draw": "N",
        "dora_indicators": "3p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 0,
        "discards": ["", "P", "", ""],
        "melds": [
            [{"kind": "pon", "tiles": "P P P", "called_tile": "P"}],
            [],
            [],
            []
        ]
    }"#;

    // 同じ concealed hand で fixed meld だけを外した対照ケース。
    const CONCEALED_ONLY_VALUE_SCENARIO: &str = r#"{
        "hand": "234m455p789s",
        "draw": "N",
        "dora_indicators": "3p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 0
    }"#;

    #[test]
    fn push_pull_section_shows_the_own_fixed_meld_value() {
        let (_, diagnostic, output) = rendered(OWN_MELD_VALUE_SCENARIO, false);
        let push_pull = section(&output, "Push/Pull");

        assert!(
            push_pull.contains("    dora after discard: 1"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    red dora after discard: 0"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    value honor han proxy after discard: 1"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    simple value proxy after discard: 2"),
            "{push_pull}"
        );

        // 表示は production の PushPullOffenseState そのままで、表示用に数え直さない。
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();
        assert_eq!(offense.value_honor_han_proxy_after_discard, 1);
        assert_eq!(offense.simple_value_proxy_after_discard(), 2);
    }

    #[test]
    fn push_pull_section_without_own_melds_shows_the_concealed_value_only() {
        let (_, _, output) = rendered(CONCEALED_ONLY_VALUE_SCENARIO, false);
        let push_pull = section(&output, "Push/Pull");

        assert!(
            push_pull.contains("    dora after discard: 1"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    value honor han proxy after discard: 0"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    simple value proxy after discard: 1"),
            "{push_pull}"
        );
    }

    #[test]
    fn push_pull_section_shows_the_tenpai_wait_after_discard() {
        // 押し引きが強いテンパイを判定するときに見る事実をそのまま出す。
        let (_, diagnostic, output) = rendered(TENPAI_UNDER_REACH_SCENARIO, false);
        let wait = diagnostic
            .push_pull_inputs
            .unwrap()
            .offense
            .unwrap()
            .tenpai_wait_after_discard
            .expect("テンパイの待ち facts がある");
        let push_pull = section(&output, "Push/Pull");

        assert!(
            push_pull.contains("    tenpai wait after discard\n"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      live wait: {} remaining / {} types",
                wait.tsumo_remaining, wait.tsumo_type_count
            )),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      permanent furiten: {}",
                permanent_furiten_label(wait.permanent_furiten)
            )),
            "{push_pull}"
        );
        assert!(
            push_pull.contains(&format!(
                "      ron: {}",
                format_optional_yes_no(wait.can_ron)
            )),
            "{push_pull}"
        );
    }

    #[test]
    fn push_pull_section_shows_no_tenpai_wait_without_a_tenpai() {
        let (_, diagnostic, output) = rendered(LOW_VALUE_IISHANTEN_SCENARIO, false);
        let offense = diagnostic.push_pull_inputs.unwrap().offense.unwrap();
        assert_eq!(offense.min_shanten_after_discard, 1);
        assert_eq!(offense.tenpai_wait_after_discard, None);

        let push_pull = section(&output, "Push/Pull");
        assert!(
            push_pull.contains("    tenpai wait after discard: none"),
            "{push_pull}"
        );
    }

    #[test]
    fn low_value_iishanten_folds_under_single_non_dealer_reach() {
        let (_, _, output) = rendered(LOW_VALUE_IISHANTEN_SCENARIO, false);
        let push_pull = section(&output, "Push/Pull");

        assert!(push_pull.contains("  mode: Fold"), "{push_pull}");
        assert!(
            push_pull.contains("  reason: IishantenAgainstReach"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    min shanten after discard: 1"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    simple value proxy after discard: 0"),
            "{push_pull}"
        );
    }

    #[test]
    fn high_value_iishanten_also_folds_under_single_non_dealer_reach() {
        // 簡易打点 proxy は診断に出るだけで、押し引きには影響しない。
        let (_, _, output) = rendered(HIGH_VALUE_IISHANTEN_SCENARIO, false);
        let push_pull = section(&output, "Push/Pull");

        assert!(push_pull.contains("  mode: Fold"), "{push_pull}");
        assert!(
            push_pull.contains("  reason: IishantenAgainstReach"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    min shanten after discard: 1"),
            "{push_pull}"
        );
        assert!(
            push_pull.contains("    simple value proxy after discard: 4"),
            "{push_pull}"
        );
    }

    #[test]
    fn value_only_differs_between_low_and_high_value_iishanten_scenarios() {
        // 打牌後の牌種構造・向聴数・受け入れが同じで、打点 proxy だけが違うことを確認する。
        let (_, low, _) = rendered(LOW_VALUE_IISHANTEN_SCENARIO, false);
        let (_, high, _) = rendered(HIGH_VALUE_IISHANTEN_SCENARIO, false);
        let low = low.push_pull_inputs.unwrap().offense.unwrap();
        let high = high.push_pull_inputs.unwrap().offense.unwrap();

        assert_eq!(
            low.min_shanten_after_discard,
            high.min_shanten_after_discard
        );
        assert_eq!(
            low.acceptance_total_remaining,
            high.acceptance_total_remaining
        );
        assert_eq!(low.acceptance_type_count, high.acceptance_type_count);
        assert_eq!(
            low.standard_iishanten_shape_after_discard,
            high.standard_iishanten_shape_after_discard
        );
        assert_eq!(low.simple_value_proxy_after_discard(), 0);
        assert_eq!(high.simple_value_proxy_after_discard(), 4);
    }

    #[test]
    fn defense_section_matches_diagnostic() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let defense = diagnostic.defense.as_ref().unwrap();
        let selected = defense.selected.as_ref().unwrap();

        let section = section(&output, "Defense\n");
        assert!(section.contains("  evaluated"), "{section}");
        assert!(
            section.contains(&format!("  selected action: {}", selected.selected_action)),
            "{section}"
        );
        assert!(
            section.contains(&format!("  selected kind: {:?}", selected.selected_kind)),
            "{section}"
        );
    }

    #[test]
    fn defense_candidates_match_diagnostic() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let defense = diagnostic.defense.as_ref().unwrap();
        assert!(!defense.candidates.is_empty());

        for candidate in &defense.candidates {
            let block = candidate_block(
                &output,
                "Defense candidates",
                &action_label(&candidate.action),
            );
            assert!(
                block.contains(&format!("  selected: {}", yes_no(candidate.selected))),
                "{block}"
            );
            assert!(
                block.contains(&format!("  genbutsu: {}", candidate.genbutsu_for_all)),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  honor safety: {}",
                    optional(candidate.honor_safety_rank)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  opponent honor value: {}",
                    optional(candidate.opponent_honor_value)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!("  wall: {}", optional(candidate.wall_rank))),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  suji: {}",
                    optional(candidate.suji_for_all_reached)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  suji safety: {}",
                    optional(candidate.suji_safety_rank_for_all_reached)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!(
                    "  suited safety: {}",
                    optional(candidate.suited_safety_rank)
                )),
                "{block}"
            );
        }
    }

    #[test]
    fn defense_fallback_shows_defense_kind() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let Some(kind) = diagnostic.defense_fallback_kind() else {
            panic!("defense scenario must end in a defense fallback:\n{output}");
        };
        let final_decision = section(&output, "Final decision");
        assert!(
            final_decision.contains("  source: DefenseFallback"),
            "{final_decision}"
        );
        assert!(
            final_decision.contains(&format!("  defense kind: {kind:?}")),
            "{final_decision}"
        );
    }

    #[test]
    fn hora_scenario_reports_unevaluated_sections() {
        let (_, diagnostic, output) = rendered(
            r#"{"hand": "123m456p789s11z", "draw": "9s", "allow_hora": true}"#,
            false,
        );
        assert_eq!(diagnostic.selected_action, LegalAction::Hora);
        assert!(diagnostic.normal_discard.is_none());
        assert!(diagnostic.push_pull_decision.is_none());
        assert!(diagnostic.defense.is_none());

        assert!(
            output.contains("Final decision\n  action: Hora\n  source: Hora"),
            "{output}"
        );
        assert!(
            output.contains("Normal discard\n  not evaluated"),
            "{output}"
        );
        assert!(output.contains("Push/Pull\n  not evaluated"), "{output}");
        assert!(output.contains("Defense\n  not evaluated"), "{output}");
    }

    #[test]
    fn evaluated_defense_without_selection_is_distinguished() {
        let (_, diagnostic, output) = rendered(
            r#"{"hand": "19m19p19s1234z", "draw": "5z", "legal_dahai": ""}"#,
            false,
        );
        assert!(diagnostic.defense.is_some());
        assert!(diagnostic.defense.as_ref().unwrap().selected.is_none());
        assert!(
            output.contains("Defense\n  evaluated\n  selected: none"),
            "{output}"
        );
    }

    #[test]
    fn red_five_is_kept_in_output() {
        let (_, diagnostic, output) = rendered(
            r#"{"hand": "234m0m5m789s112z", "draw": "N", "dora_indicators": "3p"}"#,
            false,
        );
        let candidates = &diagnostic.normal_discard.as_ref().unwrap().candidates;
        let five_man: Vec<&DiscardCandidateDiagnostic> = candidates
            .iter()
            .filter(|candidate| candidate.evaluation.discard.to_mjai_string() == "5m")
            .collect();
        assert_eq!(five_man.len(), 1);

        let scenario = scenario_from_json(
            r#"{"hand": "234m0m5m789s112z", "draw": "N", "dora_indicators": "3p"}"#,
        );
        let dahai: Vec<String> = scenario.legal_actions.iter().map(action_label).collect();
        assert!(dahai.contains(&"5m".to_string()), "{dahai:?}");
        assert!(dahai.contains(&"5mr".to_string()), "{dahai:?}");
        assert!(output.contains("5mr"), "{output}");
    }

    #[test]
    fn sections_are_separated_by_blank_lines() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        assert!(output.starts_with("Scenario\n"));
        assert!(output.contains("\n\nFinal decision\n"));
        assert!(output.contains("\n\nNormal discard\n"));
        assert!(output.contains("\n\nPush/Pull\n"));
        assert!(output.contains("\n\nDefense\n"));
        assert!(!output.ends_with('\n'));
    }

    const RED_FIVE_SCENARIO: &str = r#"{
        "hand": "0m5m234m789p123s11z",
        "legal_dahai": "5m 5mr"
    }"#;

    const SINGLE_ACTION_SCENARIO: &str = r#"{
        "hand": "234m455p789s1123z",
        "draw": "N",
        "legal_dahai": "N"
    }"#;

    // 打 北 で 2p / 5p の両面テンパイになり、待ちは8枚。
    const REACH_SCENARIO: &str = r#"{
        "hand": "123456789m34p55s",
        "draw": "N"
    }"#;

    // 打 北 で 5s 単騎テンパイになり、待ちは3枚。14枚をそのまま評価すると受け入れは
    // {5s, 北} の6枚に見えるが、リーチ判断は実際に選んだ打牌後の3枚で行う。
    const REACH_TANKI_WAIT_SCENARIO: &str = include_str!("../scenarios/reach_tanki_wait.json");

    // 打 北 で 3s / 6s の両面テンパイになる平和 + 断幺。3s を全て見せて 6s の1種待ちにし、
    // 場風・自風・自分の河・履歴依存フリテンを既知にしてダマでロンできる状態にする。ドラだけを
    // 変えて、ダマ打点が threshold 以上 / 未満の対照ケースを作る。
    const DAMATEN_HIGH_VALUE_SCENARIO: &str = r#"{
        "hand": "234678m 22p 34455s",
        "draw": "N",
        "dora_indicators": "1p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "extra_visible_tiles": "333s",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    const DAMATEN_LOW_VALUE_SCENARIO: &str = r#"{
        "hand": "234678m 22p 34455s",
        "draw": "N",
        "dora_indicators": "1m",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "extra_visible_tiles": "333s",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    // 打 5m で13面待ちの国士無双テンパイ。自分の河の 1m で恒常フリテンになり、生きた待ちは
    // すべてツモ和了の役満だけになる。
    const PERMANENT_FURITEN_KOKUSHI_SCENARIO: &str = r#"{
        "hand": "19m19p19s1234567z",
        "draw": "5m",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "discards": ["1m", "", "", ""],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    // 同じ単騎テンパイで 5s を1枚、北 を2枚見せた局面。打 北 の待ちは2枚に減る。
    const REACH_SCARCE_TANKI_WAIT_SCENARIO: &str = r#"{
        "hand": "123456789m123p5s",
        "draw": "N",
        "player_id": 0,
        "oya": 0,
        "history_furiten": { "same_turn": false, "riichi_missed_win": false },
        "extra_visible_tiles": "5s N N"
    }"#;

    fn without_selected_action(
        legal_actions: &[LegalAction],
        selected: &LegalAction,
    ) -> Vec<LegalAction> {
        let mut remaining = legal_actions.to_vec();
        let index = remaining
            .iter()
            .position(|action| action == selected)
            .unwrap_or_else(|| panic!("selected action must be legal"));
        remaining.remove(index);
        remaining
    }

    fn expected_choices(scenario: &Scenario, limit: usize) -> Vec<NodocchiDecisionDiagnostic> {
        let mut remaining = scenario.legal_actions.clone();
        let mut choices = Vec::new();
        while choices.len() < limit && !remaining.is_empty() {
            let choice = NodocchiAgent::diagnose(&scenario.context, &remaining);
            if choice.selected_action == LegalAction::None {
                if choices.is_empty() {
                    choices.push(choice);
                }
                break;
            }
            remaining = without_selected_action(&remaining, &choice.selected_action);
            choices.push(choice);
        }
        choices
    }

    #[test]
    fn summary_is_the_last_section() {
        for json in [
            NORMAL_SCENARIO,
            DEFENSE_SCENARIO,
            HALF_SUJI_SCENARIO,
            REACH_SCENARIO,
        ] {
            for verbose in [false, true] {
                let (_, _, output) = rendered(json, verbose);
                let summary = summary_section(&output);
                assert!(summary.starts_with("Summary\n"), "{output}");
                assert_eq!(
                    sections(&output)
                        .iter()
                        .filter(|section| section.starts_with("Summary"))
                        .count(),
                    1,
                    "{output}"
                );
                assert!(output.ends_with(&summary), "{output}");
            }
        }
    }

    #[test]
    fn summary_shows_three_normal_discard_choices() {
        let (scenario, diagnostic, output) = rendered(NORMAL_SCENARIO, false);
        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);

        let choices = expected_choices(&scenario, 3);
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0], diagnostic);
        assert!(
            choices
                .iter()
                .all(|choice| choice.selected_source == AgentActionSource::NormalDiscard),
            "{output}"
        );

        let summary = summary_section(&output);
        for (index, choice) in choices.iter().enumerate() {
            let rank = index + 1;
            assert!(
                summary.contains(&format!(
                    "  choice {rank}: {}\n  choice {rank} source: NormalDiscard",
                    action_label(&choice.selected_action)
                )),
                "{summary}"
            );
        }
        assert!(
            summary.contains("  choice 2 lost by: StableOrder"),
            "{summary}"
        );
        assert!(
            summary.contains("  choice 3 lost by: ValueHonor"),
            "{summary}"
        );
    }

    const CURRENT_TENPAI_OFFENSE_WITHOUT_REACH_SCENARIO: &str = r#"{
        "hand": "34599m235p345567s",
        "round_wind": "E",
        "player_id": 0,
        "oya": 1,
        "discards": ["", "", "", ""],
        "remaining_tiles": 3,
        "history_furiten": {
            "same_turn": false,
            "riichi_missed_win": false
        }
    }"#;

    fn cohort_candidate<'a>(
        diagnostic: &'a NodocchiDecisionDiagnostic,
        tile: &str,
    ) -> &'a DiscardCandidateDiagnostic {
        diagnostic
            .normal_discard
            .as_ref()
            .expect("normal discard evaluated")
            .candidates
            .iter()
            .find(|candidate| discard_label(&candidate.evaluation) == tile)
            .unwrap_or_else(|| panic!("missing candidate {tile}"))
    }

    fn cohort_winner(diagnostic: &NodocchiDecisionDiagnostic) -> &DiscardCandidateDiagnostic {
        diagnostic
            .normal_discard
            .as_ref()
            .expect("normal discard evaluated")
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("selected candidate")
    }

    // current-tenpai の比較は自摸打点の探索が重いので、Summary の表示だけを1回の探索結果から
    // 確認する。choice の算出そのものは bot-analysis 側で検証する。
    #[test]
    fn summary_shows_the_current_tenpai_offense_comparison() {
        let (_, diagnostic, output) =
            rendered(CURRENT_TENPAI_OFFENSE_WITHOUT_REACH_SCENARIO, false);
        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);

        let winner = cohort_candidate(&diagnostic, "2p");
        let loser = cohort_candidate(&diagnostic, "5p");
        assert!(winner.selected);
        assert_eq!(
            loser.comparison_reason,
            DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        );

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: 2p"), "{summary}");
        assert!(summary.contains("  choice 2: 5p"), "{summary}");
        assert!(
            summary.contains("  choice 2 lost by: CurrentTenpaiOffenseWeightedTotal"),
            "{summary}"
        );
        assert!(
            summary.contains(&format!(
                "  choice 2 comparison: choice 1 {} > choice 2 {}",
                winner
                    .current_tenpai_offense_weighted_total
                    .expect("winner weighted total"),
                loser
                    .current_tenpai_offense_weighted_total
                    .expect("loser weighted total"),
            )),
            "{summary}"
        );

        assert!(summary.contains("  choice 3 lost by: Shanten"), "{summary}");
        assert!(!summary.contains("  choice 3 comparison:"), "{summary}");
    }

    #[test]
    fn summary_shows_the_weighted_tenpai_wait_comparison() {
        let (selected, runner_up, output) = iishanten_tenpai_wait_candidates();

        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 2 lost by: WeightedTenpaiWaitRemaining"),
            "{summary}"
        );
        assert!(
            summary.contains(&format!(
                "  choice 2 comparison: choice 1 {} > choice 2 {}",
                selected
                    .tenpai_wait
                    .expect("weighted wait")
                    .weighted_remaining,
                runner_up
                    .tenpai_wait
                    .expect("weighted wait")
                    .weighted_remaining,
            )),
            "{summary}"
        );
    }

    #[test]
    fn summary_compares_choice_3_against_choice_2() {
        let (scenario, _, output) = rendered(RYANSHANTEN_NEXT_ACCEPTANCE_SCENARIO, false);
        let choices = expected_choices(&scenario, 3);
        let deciding = &choices[1];
        let winner = cohort_winner(deciding);
        let loser = cohort_candidate(deciding, &action_label(&choices[2].selected_action));
        assert_eq!(
            loser.comparison_reason,
            DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );

        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 3 lost by: WeightedNextAcceptanceRemaining"),
            "{summary}"
        );
        assert!(
            summary.contains(&format!(
                "  choice 3 comparison: choice 2 {} > choice 3 {}",
                winner
                    .next_acceptance
                    .expect("winner next acceptance")
                    .weighted_remaining,
                loser
                    .next_acceptance
                    .expect("loser next acceptance")
                    .weighted_remaining,
            )),
            "{summary}"
        );
    }

    #[test]
    fn summary_comparison_comes_from_the_diagnostic_that_decided_the_loss() {
        let (scenario, diagnostic, output) = rendered(CURRENT_TENPAI_OFFENSE_SCENARIO, false);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Reach);

        let choices = expected_choices(&scenario, 3);
        let deciding = &choices[1];
        let winner = cohort_candidate(deciding, "2p");
        let loser = cohort_candidate(deciding, "5p");
        assert!(winner.selected);

        let first_choice_winner = cohort_candidate(&diagnostic, "2p")
            .current_tenpai_offense_weighted_total
            .expect("winner weighted total");
        assert_ne!(
            Some(first_choice_winner),
            winner.current_tenpai_offense_weighted_total
        );

        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 3 lost by: CurrentTenpaiOffenseWeightedTotal"),
            "{summary}"
        );
        assert!(
            summary.contains(&format!(
                "  choice 3 comparison: choice 2 {} > choice 3 {}",
                winner
                    .current_tenpai_offense_weighted_total
                    .expect("winner weighted total"),
                loser
                    .current_tenpai_offense_weighted_total
                    .expect("loser weighted total"),
            )),
            "{summary}"
        );
        assert!(
            !summary.contains(&format!("choice 2 {first_choice_winner}")),
            "{summary}"
        );
    }

    #[test]
    fn summary_omits_the_comparison_for_a_non_numeric_reason() {
        let (_, _, output) = rendered(NORMAL_SCENARIO, false);
        let summary = summary_section(&output);
        assert!(
            summary.contains("  choice 2 lost by: StableOrder"),
            "{summary}"
        );
        assert!(
            summary.contains("  choice 3 lost by: ValueHonor"),
            "{summary}"
        );
        assert!(!summary.contains("comparison:"), "{summary}");
    }

    #[test]
    fn summary_shows_defense_fallback_details() {
        let (scenario, diagnostic, output) = rendered(HALF_SUJI_SCENARIO, false);
        let choices = expected_choices(&scenario, 3);
        let choice_2 = &choices[1];

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: 4p"), "{summary}");
        assert!(
            summary.contains("  choice 1 source: DefenseFallback"),
            "{summary}"
        );
        assert!(summary.contains("  defense: 4p"), "{summary}");
        assert!(
            summary.contains("  defense detail: ExactRonRisk"),
            "{summary}"
        );
        assert!(summary.contains("  choice 2: 7s"), "{summary}");
        assert!(
            summary.contains("  choice 2 source: DefenseFallback"),
            "{summary}"
        );
        assert!(
            summary.contains("  choice 2 detail: ExactRonRisk"),
            "{summary}"
        );
        assert!(!summary.contains("  choice 2 lost by:"), "{summary}");

        assert_eq!(
            summary,
            format!(
                "Summary\n  \
                 choice 1: {}\n  \
                 choice 1 source: {}\n\n  \
                 push/pull: Fold\n  \
                 push/pull reason: TwoOrMoreShantenAgainstReach\n\n  \
                 reach: not evaluated\n\n  \
                 defense: {}\n  \
                 defense detail: {:?}\n\n  \
                 choice 2: {}\n  \
                 choice 2 source: {}\n  \
                 choice 2 detail: {:?}",
                action_label(&diagnostic.selected_action),
                source_label(diagnostic.selected_source),
                action_label(&diagnostic.selected_action),
                diagnostic.defense_fallback_kind().unwrap(),
                action_label(&choice_2.selected_action),
                source_label(choice_2.selected_source),
                choice_2.defense_fallback_kind().unwrap(),
            )
        );
    }

    // Player 3's open Pon intentionally makes exact reach evaluation unavailable so these
    // formatter regressions continue to exercise the legacy honor fallback.
    const HONOR_GUEST_VS_VALUE_SCENARIO: &str = r#"{
        "hand": "19m19p1478s23467z",
        "draw": "4p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "reached": [false, true, false, true],
        "discards": ["", "1m 4m 7p", "", ""],
        "melds": [[], [], [], [{"kind": "pon", "tiles": "111m", "called_tile": "1m"}]],
        "legal_dahai": "C N"
    }"#;

    const HONOR_VALUE_VS_DOUBLE_SCENARIO: &str = r#"{
        "hand": "19m19p1478s13467z",
        "draw": "4p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 1,
        "reached": [false, true, false, true],
        "discards": ["", "1m 4m 7p", "", ""],
        "melds": [[], [], [], [{"kind": "pon", "tiles": "111m", "called_tile": "1m"}]],
        "legal_dahai": "E C"
    }"#;

    #[test]
    fn defense_candidates_show_opponent_honor_value() {
        let (_, _, output) = rendered(HONOR_VALUE_VS_DOUBLE_SCENARIO, false);

        let east = candidate_block(&output, "Defense candidates", "E");
        assert!(east.contains("  honor safety: OneVisible"), "{east}");
        assert!(
            east.contains("  opponent honor value: DoubleWind"),
            "{east}"
        );

        let chun = candidate_block(&output, "Defense candidates", "C");
        assert!(chun.contains("  honor safety: OneVisible"), "{chun}");
        assert!(
            chun.contains("  opponent honor value: SingleValueHonor"),
            "{chun}"
        );
    }

    #[test]
    fn summary_shows_opponent_honor_value_for_guest_wind_over_value_honor() {
        let (_, _, output) = rendered(HONOR_GUEST_VS_VALUE_SCENARIO, false);
        assert_eq!(
            summary_section(&output),
            "Summary\n  \
             choice 1: N\n  \
             choice 1 source: DefenseFallback\n\n  \
             push/pull: Fold\n  \
             push/pull reason: TwoOrMoreShantenAgainstReach\n\n  \
             reach: not evaluated\n\n  \
             defense: N\n  \
             defense detail: HonorSafety(OneVisible)\n  \
             defense opponent honor value: GuestWind\n\n  \
             choice 2: C\n  \
             choice 2 source: DefenseFallback\n  \
             choice 2 detail: HonorSafety(OneVisible)\n  \
             choice 2 opponent honor value: SingleValueHonor"
        );
    }

    #[test]
    fn summary_shows_opponent_honor_value_for_value_honor_over_double_wind() {
        let (_, _, output) = rendered(HONOR_VALUE_VS_DOUBLE_SCENARIO, false);
        assert_eq!(
            summary_section(&output),
            "Summary\n  \
             choice 1: C\n  \
             choice 1 source: DefenseFallback\n\n  \
             push/pull: Fold\n  \
             push/pull reason: TwoOrMoreShantenAgainstReach\n\n  \
             reach: not evaluated\n\n  \
             defense: C\n  \
             defense detail: HonorSafety(OneVisible)\n  \
             defense opponent honor value: SingleValueHonor\n\n  \
             choice 2: E\n  \
             choice 2 source: DefenseFallback\n  \
             choice 2 detail: HonorSafety(OneVisible)\n  \
             choice 2 opponent honor value: DoubleWind"
        );
    }

    #[test]
    fn honor_safety_selection_does_not_depend_on_legal_action_order() {
        for (json, expected) in [
            (HONOR_GUEST_VS_VALUE_SCENARIO, "N"),
            (HONOR_VALUE_VS_DOUBLE_SCENARIO, "C"),
        ] {
            let scenario = scenario_from_json(json);
            let forward = diagnose(&scenario);
            assert_eq!(action_label(&forward.selected_action), expected);

            let mut reversed_actions = scenario.legal_actions.clone();
            reversed_actions.reverse();
            let reversed = NodocchiAgent::diagnose(&scenario.context, &reversed_actions);
            assert_eq!(action_label(&reversed.selected_action), expected);
        }
    }

    #[test]
    fn summary_omits_opponent_honor_value_outside_honor_safety() {
        for json in [HALF_SUJI_SCENARIO, NORMAL_SCENARIO] {
            let (_, _, output) = rendered(json, false);
            let summary = summary_section(&output);
            assert!(!summary.contains("opponent honor value"), "{summary}");
        }
    }

    #[test]
    fn summary_shows_the_other_five_as_the_lower_choice() {
        let (scenario, diagnostic, output) = rendered(RED_FIVE_SCENARIO, false);
        assert_eq!(
            scenario
                .legal_actions
                .iter()
                .map(action_label)
                .collect::<Vec<_>>(),
            ["5m", "5mr"]
        );
        assert_eq!(action_label(&diagnostic.selected_action), "5m");

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: 5m\n"), "{summary}");
        assert!(summary.contains("  choice 2: 5mr"), "{summary}");
        assert!(!summary.contains("  choice 3:"), "{summary}");
    }

    #[test]
    fn summary_omits_missing_choices() {
        let (scenario, _, output) = rendered(SINGLE_ACTION_SCENARIO, false);
        assert_eq!(scenario.legal_actions.len(), 1);

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: N"), "{summary}");
        assert!(!summary.contains("  choice 2:"), "{summary}");
        assert!(!summary.contains("  choice 3:"), "{summary}");
    }

    #[test]
    fn summary_choice_source_can_differ_from_the_previous_choice() {
        let (scenario, diagnostic, output) = rendered(REACH_SCENARIO, false);
        assert_eq!(diagnostic.selected_action, LegalAction::Reach);
        assert_eq!(diagnostic.selected_source, AgentActionSource::Reach);

        let choices = expected_choices(&scenario, 3);
        let choice_2 = &choices[1];
        assert_eq!(choice_2.selected_source, AgentActionSource::NormalDiscard);
        assert!(matches!(
            choice_2.selected_action,
            LegalAction::Dahai { .. }
        ));

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: Reach"), "{summary}");
        assert!(summary.contains("  choice 1 discard: N"), "{summary}");
        assert!(summary.contains("  choice 1 source: Reach"), "{summary}");
        assert!(
            summary.contains(&format!(
                "  choice 2: {}",
                action_label(&choice_2.selected_action)
            )),
            "{summary}"
        );
        assert!(
            summary.contains("  choice 2 source: NormalDiscard"),
            "{summary}"
        );
        assert!(!summary.contains("  choice 2 lost by:"), "{summary}");
    }

    #[test]
    fn summary_does_not_change_the_final_decision() {
        for json in [
            NORMAL_SCENARIO,
            DEFENSE_SCENARIO,
            HALF_SUJI_SCENARIO,
            REACH_SCENARIO,
        ] {
            let scenario = scenario_from_json(json);
            let diagnostic = diagnose(&scenario);
            let output = format_diagnostic(&scenario, &diagnostic, false);

            let mut agent = NodocchiAgent;
            assert_eq!(
                diagnostic.selected_action,
                agent.act(&scenario.context, &scenario.legal_actions)
            );
            assert_eq!(diagnose(&scenario), diagnostic);

            let final_decision = section(&output, "Final decision");
            let summary = summary_section(&output);
            let action = action_label(&diagnostic.selected_action);
            let source = source_label(diagnostic.selected_source);
            if diagnostic.selected_action == LegalAction::Reach {
                assert!(
                    final_decision.contains("  action: Reach\n  discard: N\n  source: Reach"),
                    "{final_decision}"
                );
                assert!(
                    summary.contains(
                        "  choice 1: Reach\n  choice 1 discard: N\n  choice 1 source: Reach"
                    ),
                    "{summary}"
                );
            } else {
                assert!(
                    final_decision.contains(&format!("  action: {action}\n  source: {source}")),
                    "{final_decision}"
                );
                assert!(
                    summary.contains(&format!(
                        "  choice 1: {action}\n  choice 1 source: {source}"
                    )),
                    "{summary}"
                );
            }
        }
    }

    #[test]
    fn reach_choices_in_lower_ranks_include_their_discard() {
        // 合法な Ryukyoku を足しても、テンパイ手では九種九牌を宣言せず続行するので順位は
        // 変わらない。
        for earlier_actions in [
            vec![LegalAction::Hora],
            vec![LegalAction::Hora, LegalAction::Ryukyoku],
        ] {
            let mut scenario = scenario_from_json(REACH_SCENARIO);
            scenario.legal_actions.splice(0..0, earlier_actions);
            let diagnostic = diagnose(&scenario);
            let summary = format_summary(&scenario, &diagnostic);

            assert!(
                summary.contains(
                    "  choice 1: Hora\n  choice 1 source: Hora\n\n  choice 2: Reach\n  choice 2 discard: N\n  choice 2 source: Reach"
                ),
                "{summary}"
            );
        }
    }

    // 九種九牌が成立する么九牌9種・対子なしの手牌。国士4向聴で通常手・七対子も遠い。
    const RYUKYOKU_DECLARE_SCENARIO: &str = r#"{
        "hand": "158m158p5s123456z",
        "draw": "7z",
        "allow_ryukyoku": true
    }"#;

    // 九種九牌が成立する么九牌10種・対子なしの手牌。国士3向聴なので続行する。
    const RYUKYOKU_CONTINUE_SCENARIO: &str = r#"{
        "hand": "158m15p15s123456z",
        "draw": "7z",
        "allow_ryukyoku": true
    }"#;

    // 自摸牌が分からない局面。自摸後手牌を復元できないので向聴数は unknown のままにする。
    const RYUKYOKU_UNKNOWN_HAND_SCENARIO: &str = r#"{
        "hand": "158m158p5s123456z",
        "allow_ryukyoku": true
    }"#;

    #[test]
    fn summary_reports_a_declared_ryukyoku() {
        let (_, diagnostic, output) = rendered(RYUKYOKU_DECLARE_SCENARIO, false);
        assert_eq!(diagnostic.selected_action, LegalAction::Ryukyoku);

        let summary = summary_section(&output);
        assert!(summary.contains("  choice 1: Ryukyoku"), "{summary}");
        assert!(summary.contains("  ryukyoku: declare"), "{summary}");
        assert!(
            summary.contains("  ryukyoku shanten: standard 8 / chiitoitsu 6 / kokushi 4"),
            "{summary}"
        );
    }

    #[test]
    fn summary_reports_a_continued_ryukyoku() {
        let (_, diagnostic, output) = rendered(RYUKYOKU_CONTINUE_SCENARIO, false);
        assert!(matches!(
            diagnostic.selected_action,
            LegalAction::Dahai { .. }
        ));

        let summary = summary_section(&output);
        assert!(summary.contains("  ryukyoku: continue"), "{summary}");
        assert!(
            summary.contains("  ryukyoku shanten: standard 8 / chiitoitsu 6 / kokushi 3"),
            "{summary}"
        );
    }

    #[test]
    fn summary_reports_an_unevaluable_hand_as_unknown() {
        let (_, diagnostic, output) = rendered(RYUKYOKU_UNKNOWN_HAND_SCENARIO, false);
        assert_eq!(diagnostic.selected_action, LegalAction::Ryukyoku);

        let summary = summary_section(&output);
        assert!(summary.contains("  ryukyoku: declare"), "{summary}");
        assert!(
            summary.contains(
                "  ryukyoku shanten: standard unknown / chiitoitsu unknown / kokushi unknown"
            ),
            "{summary}"
        );
    }

    #[test]
    fn summary_omits_the_ryukyoku_lines_without_a_legal_ryukyoku() {
        for json in [NORMAL_SCENARIO, DEFENSE_SCENARIO, REACH_SCENARIO] {
            let (scenario, diagnostic, output) = rendered(json, false);
            assert!(!scenario.legal_actions.contains(&LegalAction::Ryukyoku));
            assert_eq!(diagnostic.ryukyoku, None);

            let summary = summary_section(&output);
            assert!(!summary.contains("  ryukyoku"), "{summary}");
        }
    }

    const RED_FIVE_DAMATEN_SCENARIO: &str = r#"{
        "hand": "123456789m123p5s",
        "draw": "N",
        "round_wind": "E",
        "seat_wind": "E",
        "player_id": 0,
        "oya": 0,
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    #[test]
    fn summary_reports_the_push_pull_decision() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        let summary = summary_section(&output);
        let decision = diagnostic
            .push_pull_decision
            .expect("押し引きまで進んでいる");

        assert!(summary.contains("  push/pull: Fold"), "{summary}");
        assert!(
            summary.contains("  push/pull reason: TwoOrMoreShantenAgainstReach"),
            "{summary}"
        );
        assert!(
            summary.contains(&format!("  push/pull: {:?}", decision.mode)),
            "{summary}"
        );
        assert!(
            summary.contains(&format!("  push/pull reason: {:?}", decision.reason)),
            "{summary}"
        );
    }

    #[test]
    fn summary_marks_an_unevaluated_reach() {
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        assert!(diagnostic.reach.is_none());
        assert!(diagnostic.push_pull_decision.is_some());

        let summary = summary_section(&output);
        assert!(summary.contains("  reach: not evaluated"), "{summary}");
        assert!(!summary.contains("  reach base reason:"), "{summary}");
    }

    #[test]
    fn summary_omits_the_reach_line_when_the_decision_ends_before_push_pull() {
        let (_, diagnostic, output) = rendered(PON_REACTION_SCENARIO, false);
        assert!(diagnostic.push_pull_decision.is_none());

        let summary = summary_section(&output);
        assert!(!summary.contains("  reach"), "{summary}");
        assert!(summary.contains("  call: Pon P <- P P"), "{summary}");
        assert!(
            summary.contains("  call reason: EligibleTenpai"),
            "{summary}"
        );
    }

    #[test]
    fn summary_reports_the_reach_decision_with_its_damaten_value() {
        let (_, diagnostic, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let summary = summary_section(&output);
        let decision = diagnostic.reach.as_ref().expect("リーチを検討している");

        assert_eq!(action_label(&diagnostic.selected_action), "Reach");
        assert!(summary.contains("  reach: yes"), "{summary}");
        assert!(
            summary.contains("  reach base reason: EligibleLowValue"),
            "{summary}"
        );
        assert!(
            summary.contains("  live wait: 4 remaining / 1 types"),
            "{summary}"
        );
        assert!(summary.contains("  ron: yes"), "{summary}");
        assert!(
            summary.contains("  damaten verdict: BelowThreshold"),
            "{summary}"
        );
        assert!(summary.contains("  damaten values: 6s=3900"), "{summary}");

        assert_eq!(decision.tsumo_remaining(), Some(4));
        assert_eq!(decision.tsumo_type_count(), Some(1));
        assert_eq!(decision.can_ron(), Some(true));
        assert!(
            summary.contains(&format!("  reach base reason: {:?}", decision.reason)),
            "{summary}"
        );
        assert!(
            summary.contains(&format!(
                "  damaten verdict: {:?}",
                decision.damaten_verdict().unwrap()
            )),
            "{summary}"
        );
    }

    #[test]
    fn reach_diagnostics_report_the_permanent_furiten_named_yakuman_damaten() {
        // 恒常フリテンの named 役満は専用 reason で Damaten になり、base policy がダマなので
        // timing 節そのものを出さない。
        let (_, diagnostic, output) = rendered(PERMANENT_FURITEN_KOKUSHI_SCENARIO, false);
        let reach = section(&output, "Reach");
        let summary = summary_section(&output);

        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);
        assert_eq!(action_label(&diagnostic.selected_action), "5m");
        assert!(reach.contains("  base decision: no"), "{reach}");
        assert!(
            reach.contains("  base reason: NamedYakumanDamaten"),
            "{reach}"
        );
        assert!(reach.contains("  permanent furiten: yes"), "{reach}");
        assert!(reach.contains("  ron: no"), "{reach}");
        assert!(!reach.contains("  timing"), "{reach}");

        assert!(summary.contains("  reach: no"), "{summary}");
        assert!(
            summary.contains("  reach base reason: NamedYakumanDamaten"),
            "{summary}"
        );
        assert!(!summary.contains("  reach timing"), "{summary}");
    }

    #[test]
    fn summary_reports_a_high_value_damaten_as_no_reach() {
        let (_, diagnostic, output) = rendered(DAMATEN_HIGH_VALUE_SCENARIO, false);
        let summary = summary_section(&output);

        assert_eq!(action_label(&diagnostic.selected_action), "N");
        assert!(summary.contains("  reach: no"), "{summary}");
        assert!(
            summary.contains("  reach base reason: HighValueDamaten"),
            "{summary}"
        );
        assert!(summary.contains("  ron: yes"), "{summary}");
        assert!(
            summary.contains("  damaten verdict: AboveThreshold"),
            "{summary}"
        );
        assert!(summary.contains("  damaten values: 6s=7700"), "{summary}");
    }

    #[test]
    fn summary_distinguishes_the_red_and_black_five_damaten_values() {
        let (_, diagnostic, output) = rendered(RED_FIVE_DAMATEN_SCENARIO, false);
        let summary = summary_section(&output);
        let damaten = diagnostic
            .reach
            .as_ref()
            .and_then(|decision| decision.damaten_value.as_ref())
            .expect("ダマ打点を評価している");

        assert_eq!(
            damaten
                .winning_tile_values()
                .map(|value| (value.winning_tile.to_mjai_string(), value.value.total()))
                .collect::<Vec<_>>(),
            [
                ("5sr".to_string(), Some(7700)),
                ("5s".to_string(), Some(3900))
            ]
        );
        assert!(
            summary.contains("  damaten values: 5sr=7700, 5s=3900"),
            "{summary}"
        );
        assert!(
            summary.contains("  damaten verdict: BelowThreshold"),
            "{summary}"
        );
    }

    #[test]
    fn summary_omits_the_damaten_value_when_ron_is_unknown() {
        let (_, _, output) = rendered(REACH_SCENARIO, false);
        let summary = summary_section(&output);

        assert!(summary.contains("  ron: unknown"), "{summary}");
        assert!(!summary.contains("  damaten"), "{summary}");
    }

    // ---- Reach 表示 ----

    // 345m 678m 789p 22s 55s の 2s / 5s シャンポンテンパイ。2s を自分で切ってあるので恒常
    // フリテンで、山の残枚数と持ち点まで既知なので self-tsumo 比較が確定する。
    const DEFERRED_REACH_SCENARIO: &str = r#"{
        "hand": "345678m789p2255s",
        "draw": "4z",
        "round_wind": "1z",
        "player_id": 0,
        "oya": 3,
        "discards": ["2s", "", "", ""],
        "remaining_tiles": 70,
        "scores": [25000, 25000, 25000, 25000],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    // 非フリテンの限定 heuristic の代表局面。ドラなし、打 3s → 4s 単騎3枚で、Reach public safety は
    // NoSafety、external threat は無く、defer → forced Reach が reach now を上回る。
    const NON_FURITEN_BAD_WAIT_DEFERRED_REACH_SCENARIO: &str = r#"{
        "hand": "345678m789p4789s",
        "draw": "3s",
        "round_wind": "1z",
        "player_id": 0,
        "oya": 3,
        "remaining_tiles": 70,
        "scores": [25000, 25000, 25000, 25000],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    static NON_FURITEN_BAD_WAIT_DEFERRED_REACH: LazyLock<RenderedDiagnostic> =
        LazyLock::new(|| {
            let (_, diagnostic, rendered) =
                rendered(NON_FURITEN_BAD_WAIT_DEFERRED_REACH_SCENARIO, false);
            RenderedDiagnostic {
                rendered,
                diagnostic,
            }
        });

    // 恒常フリテンの timing 評価は選択済み1候補の継続枝を辿るため重い。Reach 節と Summary の
    // 両方をこの1回の探索結果から確認する。
    #[test]
    fn a_deferred_reach_reports_its_timing_in_the_reach_section_and_the_summary() {
        let (_, diagnostic, output) = rendered(DEFERRED_REACH_SCENARIO, false);
        let reach = section(&output, "Reach");
        let summary = summary_section(&output);
        let timing = diagnostic
            .reach
            .as_ref()
            .and_then(|reach| reach.timing)
            .expect("base policy がリーチを選んでいる");

        // base の decision / reason は timing で上書きしない。
        assert!(reach.contains("  base decision: yes"), "{reach}");
        assert!(reach.contains("  base reason: Eligible"), "{reach}");
        assert!(reach.contains("  permanent furiten: yes"), "{reach}");

        assert!(
            reach.contains(
                "  timing\n    decision: DeferReach\n    reason: PermanentFuritenSelfTsumo"
            ),
            "{reach}"
        );
        // 表示は production が実際に比べた値そのもの。
        assert!(
            reach.contains(&format!(
                "    reach now: {}\n    defer one draw\n      forced Reach: {}",
                format_self_tsumo_value(timing.reach_now),
                format_self_tsumo_value(timing.defer_forced_reach),
            )),
            "{reach}"
        );

        assert!(matches!(
            diagnostic.selected_action,
            LegalAction::Dahai { .. }
        ));
        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);
        assert!(summary.contains("  reach: deferred"), "{summary}");
        assert!(
            summary.contains("  reach base reason: Eligible"),
            "{summary}"
        );
        assert!(
            summary.contains("  reach timing reason: PermanentFuritenSelfTsumo"),
            "{summary}"
        );
    }

    #[test]
    fn the_non_furiten_bad_wait_heuristic_is_visible_in_reach_and_summary() {
        let diagnostic = &NON_FURITEN_BAD_WAIT_DEFERRED_REACH.diagnostic;
        let reach = diagnostic.reach.as_ref().expect("リーチを検討している");
        let timing = reach.timing.expect("base policy がリーチを選んでいる");
        let reach_section = section(&NON_FURITEN_BAD_WAIT_DEFERRED_REACH.rendered, "Reach");
        let summary = summary_section(&NON_FURITEN_BAD_WAIT_DEFERRED_REACH.rendered);

        assert_eq!(action_label(&diagnostic.selected_action), "3s");
        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);
        assert!(reach.base_selects_reach());
        assert_eq!(reach.permanent_furiten(), Some(PermanentFuriten::No));
        assert_eq!(reach.can_ron(), Some(true));
        assert_eq!(reach.tsumo_type_count(), Some(1));
        assert_eq!(reach.tsumo_remaining(), Some(3));
        assert_eq!(timing.decision, bot_core::ReachTimingDecision::DeferReach);
        assert_eq!(timing.reason, ReachTimingReason::NonFuritenBadWaitHeuristic);

        assert!(
            reach_section.contains(
                "  timing\n    decision: DeferReach\n    reason: NonFuritenBadWaitHeuristic"
            ),
            "{reach_section}"
        );
        assert!(
            timing.reach_now.is_some() && timing.defer_forced_reach > timing.reach_now,
            "{timing:?}"
        );
        assert!(
            reach_section.contains(&format!(
                "    reach now: {}\n    defer one draw\n      forced Reach: {}",
                format_self_tsumo_value(timing.reach_now),
                format_self_tsumo_value(timing.defer_forced_reach),
            )),
            "{reach_section}"
        );
        assert!(summary.contains("  reach: deferred"), "{summary}");
        assert!(
            summary.contains("  reach timing reason: NonFuritenBadWaitHeuristic"),
            "{summary}"
        );
    }

    #[test]
    fn a_non_furiten_reach_reports_a_lightweight_timing() {
        // timing evaluation の対象外は、評価しなかったことだけを軽量に出す。self-tsumo 比較の
        // 値は production でも構築しない。
        let (_, diagnostic, output) = rendered(REACH_SCENARIO, false);
        let reach = section(&output, "Reach");
        let timing = diagnostic
            .reach
            .as_ref()
            .and_then(|reach| reach.timing)
            .expect("base policy がリーチを選んでいる");

        assert_eq!(timing.reach_now, None);
        assert_eq!(timing.defer_forced_reach, None);
        assert!(
            reach.contains("  timing\n    decision: ReachNow\n    reason: NotPermanentFuriten"),
            "{reach}"
        );
        assert!(!reach.contains("    reach now:"), "{reach}");
        assert!(!summary_section(&output).contains("  reach timing reason:"));
    }

    #[test]
    fn reach_section_reports_the_selected_discard_and_its_wait() {
        let (_, diagnostic, output) = rendered(REACH_SCENARIO, false);
        let reach = section(&output, "Reach");
        let decision = diagnostic.reach.as_ref().expect("リーチを検討している");

        assert_eq!(diagnostic.selected_action, LegalAction::Reach);
        assert!(reach.contains("  base decision: yes"), "{reach}");
        assert!(reach.contains("  base reason: Eligible"), "{reach}");
        assert!(reach.contains("  selected discard: N"), "{reach}");
        assert!(reach.contains("  shanten: 0"), "{reach}");
        assert!(
            reach.contains("  live wait: 8 remaining / 2 types"),
            "{reach}"
        );
        assert!(reach.contains("  permanent furiten: unknown"), "{reach}");
        assert!(reach.contains("  ron: unknown"), "{reach}");
        assert!(reach.contains("  tenpai waits: 2p 5p"), "{reach}");
        assert!(reach.contains("  live tenpai waits: 2p 5p"), "{reach}");
        assert!(reach.contains("  discarded waits: -"), "{reach}");

        // 表示は診断が持つ値そのもので、表示専用に待ちを求め直さない。
        assert_eq!(decision.tsumo_remaining(), Some(8));
        assert_eq!(decision.tsumo_type_count(), Some(2));
        assert_eq!(
            decision.selected_discard.as_ref(),
            diagnostic.normal_discard_action.as_ref()
        );
    }

    #[test]
    fn reach_section_reports_the_tanki_wait_of_the_selected_discard() {
        // 14枚をそのまま評価すると {5s, 北} の6枚に見えるが、実際に切る 北 を決めた後の待ちは
        // 5s の3枚。リーチ判断は選んだ打牌後の待ちで行い、生牌の単騎3枚は境界を満たす。
        let (scenario, diagnostic, output) = rendered(REACH_TANKI_WAIT_SCENARIO, false);
        let reach = section(&output, "Reach");

        // 打牌前の14枚をそのまま評価した受け入れとは別物であることを固定する。
        let counts = TileCounts::from_tiles(
            scenario
                .context
                .hand_tiles()
                .iter()
                .copied()
                .chain(scenario.context.drawn_tile()),
        );
        let whole_hand =
            calculate_acceptance_with_visible_tiles(&counts, scenario.context.visible_tiles());
        assert_eq!(whole_hand.current.min(), 0);
        assert_eq!(whole_hand.total_remaining(), 6);

        assert_eq!(diagnostic.selected_source, AgentActionSource::Reach);
        assert_eq!(action_label(&diagnostic.selected_action), "Reach");
        assert!(reach.contains("  base decision: yes"), "{reach}");
        assert!(reach.contains("  base reason: Eligible"), "{reach}");
        assert!(reach.contains("  selected discard: N"), "{reach}");
        assert!(reach.contains("  shanten: 0"), "{reach}");
        assert!(
            reach.contains("  live wait: 3 remaining / 1 types"),
            "{reach}"
        );
        assert!(reach.contains("  tenpai waits: 5s"), "{reach}");
        assert!(reach.contains("  permanent furiten: no"), "{reach}");
        assert!(reach.contains("  ron: yes"), "{reach}");
    }

    #[test]
    fn reach_section_reports_the_insufficient_wait_of_the_selected_discard() {
        // 同じ単騎テンパイでも待ちが2枚まで減ると、リーチせず通常打牌になる。
        let (_, diagnostic, output) = rendered(REACH_SCARCE_TANKI_WAIT_SCENARIO, false);
        let reach = section(&output, "Reach");

        assert_eq!(diagnostic.selected_source, AgentActionSource::NormalDiscard);
        assert_eq!(action_label(&diagnostic.selected_action), "N");
        assert!(reach.contains("  base decision: no"), "{reach}");
        assert!(
            reach.contains("  base reason: InsufficientLiveWait"),
            "{reach}"
        );
        assert!(reach.contains("  selected discard: N"), "{reach}");
        assert!(
            reach.contains("  live wait: 2 remaining / 1 types"),
            "{reach}"
        );
        assert!(reach.contains("  tenpai waits: 5s"), "{reach}");
    }

    #[test]
    fn reach_section_reports_the_damaten_value_of_each_wait() {
        // ダマ打点が threshold 以上ならリーチせず、待ちごとの実点数をそのまま出す。
        let (_, diagnostic, output) = rendered(DAMATEN_HIGH_VALUE_SCENARIO, false);
        let reach = section(&output, "Reach");
        let decision = diagnostic.reach.as_ref().expect("リーチを検討している");

        assert_eq!(action_label(&diagnostic.selected_action), "N");
        assert!(reach.contains("  base decision: no"), "{reach}");
        assert!(reach.contains("  base reason: HighValueDamaten"), "{reach}");
        assert!(reach.contains("  ron: yes"), "{reach}");
        assert!(
            reach.contains("  live wait: 4 remaining / 1 types"),
            "{reach}"
        );
        assert!(
            reach.contains("  damaten verdict: AboveThreshold"),
            "{reach}"
        );
        // 待ちごとの実点数は、リーチ Ron baseline と並ぶ統合表示のダマ baseline が出す。
        assert!(!reach.contains("    6s: 4 remaining"), "{reach}");
        let comparison = section(&output, "Reach / Damaten comparison");
        assert!(
            comparison.contains("      6s: 4 remaining / 7700"),
            "{comparison}"
        );

        // 表示は診断が持つ値そのもので、表示専用に打点を求め直さない。
        let damaten = decision
            .damaten_value
            .as_ref()
            .expect("ダマ打点を評価している");
        assert_eq!(
            damaten
                .winning_tile_values()
                .map(|value| value.value.total())
                .collect::<Vec<_>>(),
            [Some(7700)]
        );
    }

    #[test]
    fn reach_section_reports_a_damaten_value_below_the_threshold() {
        // 同じ手牌でもダマ打点が threshold 未満ならリーチする。
        let (_, diagnostic, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let reach = section(&output, "Reach");

        assert_eq!(action_label(&diagnostic.selected_action), "Reach");
        assert!(reach.contains("  base decision: yes"), "{reach}");
        assert!(reach.contains("  base reason: EligibleLowValue"), "{reach}");
        assert!(
            reach.contains("  damaten verdict: BelowThreshold"),
            "{reach}"
        );
        let comparison = section(&output, "Reach / Damaten comparison");
        assert!(
            comparison.contains("      6s: 4 remaining / 3900"),
            "{comparison}"
        );
    }

    #[test]
    fn reach_section_reports_an_indeterminate_damaten_value() {
        // 場風・自風が不明でダマ打点を確定できない場合は、推測せず unknown のまま出し、
        // 待ち枚数だけを見る既存判断へ落ちる。
        let (_, _, output) = rendered(REACH_TANKI_WAIT_SCENARIO, false);
        let reach = section(&output, "Reach");

        assert!(reach.contains("  ron: yes"), "{reach}");
        assert!(
            reach.contains("  damaten verdict: Indeterminate"),
            "{reach}"
        );
        assert!(reach.contains("  base reason: Eligible"), "{reach}");

        // 赤5と黒5は別 variant として並ぶ。
        let comparison = section(&output, "Reach / Damaten comparison");
        assert!(
            comparison.contains("      5sr: 1 remaining / unknown"),
            "{comparison}"
        );
        assert!(
            comparison.contains("      5s: 2 remaining / unknown"),
            "{comparison}"
        );
    }

    #[test]
    fn reach_section_reports_an_unevaluated_damaten_value() {
        // ロン可否が unknown ならダマ打点そのものを評価しない。
        let (_, diagnostic, output) = rendered(REACH_SCENARIO, false);
        let reach = section(&output, "Reach");

        assert_eq!(
            diagnostic
                .reach
                .as_ref()
                .and_then(|decision| decision.damaten_value.as_ref()),
            None
        );
        assert!(reach.contains("  ron: unknown"), "{reach}");
        assert!(reach.contains("  damaten value: none"), "{reach}");
    }

    // ---- Reach / Damaten comparison 表示 ----

    #[test]
    fn the_comparison_section_lines_up_both_ron_baselines() {
        // リーチ Ron baseline はリーチ1翻を含む最低保証打点、ダマ側は production 判断が評価した
        // 打点そのもの。どちらも和了した場合の支払いで、ロンの発生確率は含まない。
        let (_, diagnostic, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let comparison = section(&output, "Reach / Damaten comparison");
        let facts = diagnostic
            .reach_damaten_comparison
            .as_ref()
            .expect("統合診断がある");

        assert!(comparison.contains("  discard: N"), "{comparison}");
        assert!(
            comparison.contains("  production\n    reason: EligibleLowValue\n    selected: yes"),
            "{comparison}"
        );
        assert!(
            comparison.contains(
                &[
                    "  Ron (payment when winning, no ron probability)",
                    "    reach legal: yes",
                    "    reach baseline",
                    "      weighted average: 7700",
                    "      weighted total: 30800",
                    "      6s: 4 remaining / 7700",
                    "    can ron: yes",
                    "    damaten baseline",
                    "      verdict: BelowThreshold",
                    "      6s: 4 remaining / 3900",
                ]
                .join("\n")
            ),
            "{comparison}"
        );

        // 表示は診断が持つ値そのもので、表示専用に打点を求め直さない。
        assert_eq!(
            facts
                .reach_ron_baseline
                .as_ref()
                .expect("リーチ Ron baseline がある")
                .winning_tile_values()
                .map(|value| value.total)
                .collect::<Vec<_>>(),
            [Some(7700)]
        );
        // 2つの軸を足した aggregate は表示にも診断にも無い。
        assert!(!comparison.contains("38500"), "{comparison}");
    }

    #[test]
    fn the_comparison_section_has_no_self_tsumo_without_the_lookahead() {
        // 統合表示のために2手先探索を追加しない。材料が無いことをそのまま出す。
        let (_, diagnostic, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let comparison = section(&output, "Reach / Damaten comparison");

        assert!(diagnostic.normal_discard_tenpai_continuation.is_none());
        assert!(
            comparison.contains(&format!("  self-tsumo: {UNAVAILABLE}")),
            "{comparison}"
        );
    }

    #[test]
    fn the_comparison_section_keeps_furiten_ron_unavailable_but_self_tsumo_available() {
        // リーチが合法でもフリテンなら両 Ron baseline は評価しない。Tsumo 側は独立して表示する。
        // 山の残枚数など self-tsumo の入力も揃え、どちらの選択打牌でも待ちが自分の河と重なる
        // 局面にする。
        let rendered = rendered_with_lookahead_diagnostic(
            r#"{
                "hand": "234567789m345p10s",
                "round_wind": "E",
                "player_id": 0,
                "oya": 1,
                "remaining_tiles": 70,
                "discards": ["1s 5s", "", "", ""],
                "legal_dahai": "1s",
                "history_furiten": { "same_turn": false, "riichi_missed_win": false }
            }"#,
            false,
        );
        let comparison = section(&rendered.rendered, "Reach / Damaten comparison");
        let facts = rendered
            .diagnostic
            .reach_damaten_comparison
            .as_ref()
            .expect("統合診断がある");

        assert!(facts.reach_legal);
        assert_eq!(facts.can_ron, Some(false));
        assert_eq!(facts.reach_ron_baseline, None);
        assert_eq!(facts.damaten_ron_value, None);
        assert!(facts.reach_now_self_tsumo().is_some());
        assert!(facts.damaten_continuation_self_tsumo().is_some());
        assert!(comparison.contains("    reach legal: yes"), "{comparison}");
        assert!(
            comparison.contains(&format!("    reach baseline: {UNAVAILABLE}")),
            "{comparison}"
        );
        assert!(comparison.contains("    can ron: no"), "{comparison}");
        assert!(
            comparison.contains(&format!("    damaten baseline: {UNAVAILABLE}")),
            "{comparison}"
        );
        assert!(
            comparison.contains("  self-tsumo (expected tsumo payment)\n    reach now:"),
            "{comparison}"
        );
        assert!(!comparison.contains("baseline: 0"), "{comparison}");
    }

    #[test]
    fn the_comparison_section_keeps_an_unknown_ron_availability_unavailable() {
        // ロン可否が unknown なら非フリテンだと推測せず、ダマ打点も評価しない。
        let (_, diagnostic, output) = rendered(REACH_SCENARIO, false);
        let comparison = section(&output, "Reach / Damaten comparison");

        let facts = diagnostic
            .reach_damaten_comparison
            .as_ref()
            .expect("統合診断がある");
        assert!(facts.reach_legal);
        assert_eq!(facts.can_ron, None);
        assert_eq!(facts.reach_ron_baseline, None);
        assert_eq!(facts.damaten_ron_value, None);
        assert!(comparison.contains("    reach legal: yes"), "{comparison}");
        assert!(
            comparison.contains(&format!("    reach baseline: {UNAVAILABLE}")),
            "{comparison}"
        );
        assert!(comparison.contains("    can ron: unknown"), "{comparison}");
        assert!(
            comparison.contains(&format!("    damaten baseline: {UNAVAILABLE}")),
            "{comparison}"
        );
    }

    // 南単騎の門前テンパイ。待ちが字牌1種なので字牌 safety を表示する。
    const HONOR_WAIT_SCENARIO: &str = r#"{
        "hand": "123456789m 123p E",
        "draw": "S",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "legal_dahai": "E",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    #[test]
    fn the_comparison_section_shows_the_structural_ron_opportunity() {
        // 待ちが公開情報上どう見えるかの structural facts。ロン確率でも放銃率でもない。
        let (_, diagnostic, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let comparison = section(&output, "Reach / Damaten comparison");
        let opportunity = diagnostic
            .reach_damaten_comparison
            .as_ref()
            .and_then(|facts| facts.ron_opportunity.as_ref())
            .expect("Ron opportunity がある");

        assert!(
            comparison.contains(
                &[
                    "    opportunity (structural facts, no ron probability)",
                    "      wait 6s",
                    "        live copies: 4",
                    "        if Reach",
                    "          declaration visible: yes",
                    "          genbutsu: no",
                    "          suited safety",
                    "            suji: NoSuji",
                    "            wall: NoWall",
                    "            combined: NoSafety",
                    "        if Damaten",
                    "          declaration visible: no",
                    "      external threats",
                    "        reached opponents: 0",
                    "        high open-hand targets: 0",
                ]
                .join("\n")
            ),
            "{comparison}"
        );

        // 表示は診断が持つ値そのもの。
        assert_eq!(
            opportunity
                .waits
                .iter()
                .map(|wait| (wait.tile.to_mjai_string(), wait.live_copies))
                .collect::<Vec<_>>(),
            [("6s".to_string(), 4)]
        );
        // 確率も score も表示しない。
        assert!(!comparison.contains("probability:"), "{comparison}");
        assert!(!comparison.contains("ron risk"), "{comparison}");
    }

    #[test]
    fn the_comparison_section_shows_the_honor_safety_of_an_honor_wait() {
        let (_, _, output) = rendered(HONOR_WAIT_SCENARIO, false);
        let comparison = section(&output, "Reach / Damaten comparison");

        assert!(
            comparison.contains(
                &[
                    "      wait S",
                    "        live copies: 3",
                    "        if Reach",
                    "          declaration visible: yes",
                    "          genbutsu: no",
                    "          honor safety",
                    "            rank: OneVisible",
                    "            visible: 1",
                ]
                .join("\n")
            ),
            "{comparison}"
        );
        assert!(!comparison.contains("suited safety"), "{comparison}");
    }

    #[test]
    fn the_comparison_section_keeps_the_ron_opportunity_unavailable_without_ron() {
        // フリテンとロン可否 unknown では、ロン不能な待ちを確率候補のように並べない。
        let furiten_rendered = rendered_with_lookahead_diagnostic(
            r#"{
                "hand": "234567789m345p10s",
                "round_wind": "E",
                "player_id": 0,
                "oya": 1,
                "remaining_tiles": 70,
                "discards": ["1s 5s", "", "", ""],
                "legal_dahai": "1s",
                "history_furiten": { "same_turn": false, "riichi_missed_win": false }
            }"#,
            false,
        );
        let furiten = section(&furiten_rendered.rendered, "Reach / Damaten comparison");

        assert_eq!(
            furiten_rendered
                .diagnostic
                .reach_damaten_comparison
                .as_ref()
                .and_then(|facts| facts.ron_opportunity.as_ref()),
            None
        );
        assert!(furiten.contains("    can ron: no"), "{furiten}");
        assert!(
            furiten.contains(&format!("    opportunity: {UNAVAILABLE}")),
            "{furiten}"
        );

        let (_, _, output) = rendered(REACH_SCENARIO, false);
        let unknown = section(&output, "Reach / Damaten comparison");

        assert!(unknown.contains("    can ron: unknown"), "{unknown}");
        assert!(
            unknown.contains(&format!("    opportunity: {UNAVAILABLE}")),
            "{unknown}"
        );
    }

    #[test]
    fn the_tenpai_continuation_section_does_not_repeat_the_ron_opportunity() {
        // 同じ structural facts を継続診断の枝ごとに重複表示しない。
        let output = rendered_with_lookahead(LOOKAHEAD_SCENARIO, true);

        for header in ["Tenpai continuation", "Lookahead"] {
            let Some(block) = output.split("\n\n").find(|block| block.starts_with(header)) else {
                continue;
            };
            assert!(!block.contains("declaration visible"), "{block}");
            assert!(!block.contains("live copies"), "{block}");
        }
    }

    #[test]
    fn the_comparison_section_is_not_evaluated_outside_push() {
        // 防御局面 (Fold) ではリーチを検討しないので、統合診断も作らない。
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);

        assert!(diagnostic.reach_damaten_comparison.is_none());
        assert_eq!(
            section(&output, "Reach / Damaten comparison"),
            "Reach / Damaten comparison\n  not evaluated"
        );
    }

    #[test]
    fn the_summary_does_not_grow_with_the_comparison() {
        // Summary には self-tsumo も Ron baseline の詳細も足さない。
        let (_, _, output) = rendered(DAMATEN_LOW_VALUE_SCENARIO, false);
        let summary = summary_section(&output);

        assert!(!summary.contains("reach baseline"), "{summary}");
        assert!(!summary.contains("damaten baseline"), "{summary}");
        assert!(!summary.contains("self-tsumo"), "{summary}");
        assert!(!summary.contains("opportunity"), "{summary}");
        assert!(!summary.contains("declaration visible"), "{summary}");
    }

    #[test]
    fn reach_section_is_not_evaluated_outside_push() {
        // 防御局面 (Fold) ではリーチを検討しない。
        let (_, diagnostic, output) = rendered(DEFENSE_SCENARIO, false);
        assert!(diagnostic.reach.is_none());
        assert_eq!(section(&output, "Reach"), "Reach\n  not evaluated");
    }

    // ---- Two-shanten expected self-tsumo value 表示 ----

    const TWO_SHANTEN_PROGRESS_FIRST_BASELINE: &str =
        include_str!("../scenarios/two_shanten_progress_first_baseline.json");
    const TWO_SHANTEN_DORA_GATE_ONE_SOU: &str =
        include_str!("../scenarios/two_shanten_dora_gate_one_sou.json");
    const TWO_SHANTEN_DORA_GATE_CHUN: &str =
        include_str!("../scenarios/two_shanten_dora_gate_chun.json");
    const TWO_SHANTEN_PROGRESS_ONLY_HEAVY: &str =
        include_str!("../scenarios/two_shanten_progress_only_heavy.json");

    fn selected_normal_discard(diagnostic: &NodocchiDecisionDiagnostic) -> String {
        diagnostic
            .normal_discard
            .as_ref()
            .and_then(|normal| normal.selected.as_ref())
            .expect("normal discard selected")
            .discard
            .to_mjai_string()
    }

    #[test]
    fn production_two_shanten_selection_is_progress_first_with_the_dora_pair_gate() {
        let baseline = diagnose(&scenario_from_json(TWO_SHANTEN_PROGRESS_FIRST_BASELINE));
        assert_eq!(selected_normal_discard(&baseline), "8m");
        assert!(
            cohort_candidate(&baseline, "8m")
                .two_shanten_expected_self_tsumo_value
                .is_none()
        );

        let one_sou = diagnose(&scenario_from_json(TWO_SHANTEN_DORA_GATE_ONE_SOU));
        assert_eq!(selected_normal_discard(&one_sou), "1s");
        let one_sou_candidate = cohort_candidate(&one_sou, "1s");
        let chun_candidate = cohort_candidate(&one_sou, "C");
        assert!(
            chun_candidate.two_shanten_progress_self_tsumo_value
                > one_sou_candidate.two_shanten_progress_self_tsumo_value
        );
        assert!(
            one_sou_candidate.two_shanten_expected_self_tsumo_value
                > chun_candidate.two_shanten_expected_self_tsumo_value
        );
        assert_ne!(
            one_sou_candidate.evaluation.discarded_dora_count,
            chun_candidate.evaluation.discarded_dora_count
        );
        assert_eq!(
            chun_candidate.comparison_reason,
            DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue
        );

        let chun = diagnose(&scenario_from_json(TWO_SHANTEN_DORA_GATE_CHUN));
        assert_eq!(selected_normal_discard(&chun), "C");
        let nine_pin_candidate = cohort_candidate(&chun, "9p");
        let chun_candidate = cohort_candidate(&chun, "C");
        assert!(
            nine_pin_candidate.two_shanten_progress_self_tsumo_value
                > chun_candidate.two_shanten_progress_self_tsumo_value
        );
        assert!(
            chun_candidate.two_shanten_expected_self_tsumo_value
                > nine_pin_candidate.two_shanten_expected_self_tsumo_value
        );
        assert_ne!(
            nine_pin_candidate.evaluation.discarded_dora_count,
            chun_candidate.evaluation.discarded_dora_count
        );
        assert_eq!(
            nine_pin_candidate.comparison_reason,
            DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue
        );

        let heavy = diagnose(&scenario_from_json(TWO_SHANTEN_PROGRESS_ONLY_HEAVY));
        assert_eq!(selected_normal_discard(&heavy), "9p");
        let nine_pin_candidate = cohort_candidate(&heavy, "9p");
        let one_pin_candidate = cohort_candidate(&heavy, "1p");
        assert!(
            nine_pin_candidate.two_shanten_progress_self_tsumo_value
                > one_pin_candidate.two_shanten_progress_self_tsumo_value
        );
        assert_eq!(nine_pin_candidate.evaluation.discarded_dora_count, 0);
        assert_eq!(one_pin_candidate.evaluation.discarded_dora_count, 0);
        assert_eq!(
            nine_pin_candidate.two_shanten_expected_self_tsumo_value,
            None
        );
        assert_eq!(
            one_pin_candidate.two_shanten_expected_self_tsumo_value,
            None
        );
        assert_eq!(
            one_pin_candidate.comparison_reason,
            DiscardComparisonReason::TwoShantenProgressSelfTsumoValue
        );
    }

    // 3副露済みの concealed 5枚 1m 5p 9s 白 發。どの牌を切っても2向聴のままになる小さい局面で、
    // 節の構造だけを確認する。山の残枚数を渡していないので、値は unknown になる。
    const TWO_SHANTEN_SCENARIO: &str = r#"{
        "hand": "1m5p9s5z",
        "draw": "6z",
        "round_wind": "E",
        "seat_wind": "N",
        "player_id": 0,
        "discards": ["", "E S W", "", ""],
        "melds": [
            [
                {"kind": "pon", "tiles": "E E E", "called_tile": "E"},
                {"kind": "pon", "tiles": "S S S", "called_tile": "S"},
                {"kind": "pon", "tiles": "W W W", "called_tile": "W"}
            ],
            [],
            [],
            []
        ],
        "history_furiten": {"same_turn": false, "riichi_missed_win": false}
    }"#;

    fn rendered_with_two_shanten_self_tsumo(json: &str) -> String {
        let scenario = scenario_from_json(json);
        let diagnostic = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_TWO_SHANTEN_SELF_TSUMO,
        );
        format_diagnostic(&scenario, &diagnostic, false)
    }

    #[test]
    fn the_two_shanten_self_tsumo_section_is_absent_without_the_option() {
        let output = rendered_with_lookahead(TWO_SHANTEN_SCENARIO, true);
        assert!(
            !output.contains("Two-shanten expected self-tsumo value"),
            "{output}"
        );
    }

    #[test]
    fn the_two_shanten_self_tsumo_section_lists_every_two_shanten_candidate() {
        let output = rendered_with_two_shanten_self_tsumo(TWO_SHANTEN_SCENARIO);
        let two_shanten = section(&output, "Two-shanten expected self-tsumo value");

        // 材料が揃わない局面なので、値は 0 点で補完せず unknown のままになる。
        for tile in ["1m", "5p", "9s", "P", "F"] {
            assert!(
                two_shanten.contains(&format!("\n  {tile}: {UNKNOWN}")),
                "{two_shanten}"
            );
            let candidate = candidate_block(&output, "Normal discard candidates", tile);
            assert!(
                candidate.contains(&format!(
                    "  two-shanten progress self-tsumo value: {UNKNOWN}"
                )),
                "{candidate}"
            );
            assert!(
                candidate.contains(&format!("  two-shanten full self-tsumo value: {UNKNOWN}")),
                "{candidate}"
            );
        }
        assert!(
            two_shanten.contains(&format!("  self-tsumo continuation: {NOT_EVALUATED}")),
            "{two_shanten}"
        );
    }

    #[test]
    fn the_two_shanten_self_tsumo_section_shows_the_value_of_each_candidate() {
        // 表示は診断が持つ値をそのまま点数表記へ直すだけで、確定しない候補と区別する。
        let facts = SelfTsumoFacts {
            unknown_tiles: 122,
            own_future_draws: 16,
        };
        let diagnostic = TwoShantenSelfTsumoDiagnostic {
            candidates: vec![
                TwoShantenSelfTsumoCandidate {
                    discard: TileType::from_mjai_type_str("5m").unwrap(),
                    expected_self_tsumo_value: Some(125_188_000),
                },
                TwoShantenSelfTsumoCandidate {
                    discard: TileType::from_mjai_type_str("8m").unwrap(),
                    expected_self_tsumo_value: None,
                },
            ],
        };

        assert_eq!(
            format_two_shanten_self_tsumo(Some(&diagnostic), Some(facts)),
            Some(
                [
                    "Two-shanten expected self-tsumo value",
                    "  self-tsumo continuation",
                    "    unknown tiles: 122",
                    "    current future own draws: 16",
                    "  5m: 125.188",
                    &format!("  8m: {UNKNOWN}"),
                ]
                .join("\n")
            )
        );
    }

    #[test]
    fn the_two_shanten_self_tsumo_section_is_absent_without_a_two_shanten_candidate() {
        // 比較できる候補が無い診断では節そのものを出さない。
        assert_eq!(
            format_two_shanten_self_tsumo(Some(&TwoShantenSelfTsumoDiagnostic::default()), None),
            None
        );
        assert_eq!(format_two_shanten_self_tsumo(None, None), None);
    }

    // ---- Lookahead (2手先診断) 表示 ----

    #[test]
    fn lookahead_section_is_absent_without_the_option() {
        let (_, _, output) = rendered(LOOKAHEAD_SCENARIO, true);
        assert!(!output.contains("Lookahead"), "{output}");
    }

    #[test]
    fn lookahead_summarises_every_current_discard_candidate() {
        let output = rendered_with_lookahead(LOOKAHEAD_SCENARIO, false);
        let lookahead = section(&output, "Lookahead");
        let candidates = section(&output, "Normal discard candidates");

        for tile in ["1m", "2m", "1p", "2p", "5s", "9p"] {
            assert!(
                candidates.contains(tile) || output.contains(tile),
                "{output}"
            );
            assert!(lookahead.contains(&format!("\n  {tile}\n")), "{lookahead}");
        }
        assert!(lookahead.contains("draws: "), "{lookahead}");
        assert!(lookahead.contains(" types / "), "{lookahead}");
        // 通常表示では受け入れ牌ごとの詳細を出さない。
        assert!(!lookahead.contains("next discard:"), "{lookahead}");
    }

    // 13m 68m 456789p 5s + ツモ 9s。打 9s で1向聴 (受け入れ 2m / 7m の8枚) になり、4m を
    // ツモってもまだ1向聴だが、5s を切ると 13m の嵌張が 34m の両面へ変わって受け入れが広がる。
    const SAME_SHANTEN_SCENARIO: &str = r#"{
        "hand": "1368m456789p5s11z",
        "draw": "9s"
    }"#;

    #[test]
    fn lookahead_summary_separates_the_same_shanten_draws() {
        // 通常表示は分類ごとの種類数と残枚数を1行にまとめる。
        let output = rendered_with_lookahead(SAME_SHANTEN_SCENARIO, false);
        let lookahead = section(&output, "Lookahead");

        assert!(
            lookahead.contains(
                "    draws: 2 types / 8 remaining, same-shanten 32 types / 114 remaining"
            ),
            "{lookahead}"
        );
        assert!(!lookahead.contains("transition"), "{lookahead}");
    }

    #[test]
    fn verbose_lookahead_shows_the_same_shanten_hand_change() {
        // 向聴数を維持する枝も、分類と次打牌後の状態まで追える。
        let output = rendered_with_lookahead(SAME_SHANTEN_SCENARIO, true);
        let lookahead = section(&output, "Lookahead");

        let branch = [
            "    draw 4m: 4 remaining, shanten after draw 1, transition SameShanten",
            "      drawn 4m: 4 remaining",
            "        next discard: 5s",
            "        next shanten: 1",
            "        next acceptance: 12 / 3 types",
        ]
        .join("\n");
        assert!(lookahead.contains(&branch), "{lookahead}");
        assert!(
            lookahead.contains("shanten after draw 0, transition Progress"),
            "{lookahead}"
        );
    }

    #[test]
    fn verbose_lookahead_lists_each_draw() {
        let output = rendered_with_lookahead(LOOKAHEAD_SCENARIO, true);
        let lookahead = section(&output, "Lookahead");

        assert!(lookahead.contains("    draw "), "{lookahead}");
        assert!(
            lookahead.contains("remaining, shanten after draw"),
            "{lookahead}"
        );
        assert!(lookahead.contains("      next discard: "), "{lookahead}");
        assert!(lookahead.contains("      next shanten: "), "{lookahead}");
        assert!(lookahead.contains("      next acceptance: "), "{lookahead}");
        assert!(
            lookahead.contains("      next iishanten shape: "),
            "{lookahead}"
        );
    }

    // 111m 222m 33m 44p 79p 1s + ツモ 9s の1向聴。打 1s から 3m を引くと 9s を切って 8p の
    // 嵌張テンパイ、2s ではなく 8p を引くと 3m / 4p のシャンポンテンパイになる。将来打点を
    // 確定できるよう場風・自風・ドラ表示牌を既知にする。
    const PROSPECTIVE_VALUE_SCENARIO: &str = r#"{
        "hand": "111m222m33m44p79p1s",
        "draw": "9s",
        "dora_indicators": "1p",
        "round_wind": "E",
        "seat_wind": "S",
        "player_id": 0,
        "oya": 3
    }"#;

    // 将来打点まで確定する局面の詳細表示。2手先探索は重いので、同じ表示を確認する複数の
    // テストで構築結果を共有する。
    static PROSPECTIVE_VALUE_VERBOSE: LazyLock<String> =
        LazyLock::new(|| rendered_with_lookahead(PROSPECTIVE_VALUE_SCENARIO, true));

    #[test]
    fn verbose_lookahead_shows_the_final_wait_and_the_prospective_value() {
        // selected / runner-up のどちらの枝も、最終待ちとダマ / リーチ両方の将来打点まで追える。
        let lookahead = section(&PROSPECTIVE_VALUE_VERBOSE, "Lookahead");

        let branch = [
            "        next discard: 9s",
            "        next shanten: 0",
            "        next acceptance: 4 / 1 types",
            "        next iishanten shape: Unknown",
            "        final wait: 8p(4)",
            // ダマ 3200 は threshold 未満なので production 判断はリーチ。選択に使う値は
            // リーチ打点 6400 × 残枚数 4。
            "        selection value: 25600",
            "        prospective value (Reach, can ron: unknown)",
            "          damaten: 3200",
            "            8p: 4 remaining / 3200",
            "          reach: 6400",
            "            8p: 4 remaining / 6400",
        ]
        .join("\n");
        assert!(lookahead.contains(&branch), "{lookahead}");
    }

    #[test]
    fn verbose_lookahead_keeps_every_wait_of_a_multi_wait_branch() {
        // 複数待ちは待ちごとの残枚数と支払いを並べ、ダマ役なしを0点として平均へ入れない。
        let lookahead = section(&PROSPECTIVE_VALUE_VERBOSE, "Lookahead");

        let branch = [
            "        final wait: 3m(2) 4p(2)",
            // ダマでは役が無い待ちがあるので production 判断はリーチ。2600 × 2 + 1600 × 2。
            "        selection value: 8400",
            "        prospective value (Reach, can ron: unknown)",
            "          damaten: unknown",
            "            3m: 2 remaining / 1300",
            "            4p: 2 remaining / no yaku",
            "          reach: 2100",
            "            3m: 2 remaining / 2600",
            "            4p: 2 remaining / 1600",
        ]
        .join("\n");
        assert!(lookahead.contains(&branch), "{lookahead}");
    }

    #[test]
    fn verbose_lookahead_reports_branches_without_a_prospective_value() {
        // 2手目の打牌後がテンパイでない枝は最終待ちも将来打点も持たない。
        let lookahead = section(&PROSPECTIVE_VALUE_VERBOSE, "Lookahead");

        assert!(
            lookahead.contains("      prospective value: not evaluated (not tenpai)"),
            "{lookahead}"
        );
    }

    #[test]
    fn lookahead_summary_stays_free_of_the_prospective_value() {
        // 通常表示は候補ごとの概要だけにして出力を短く保つ。
        let output = rendered_with_lookahead(PROSPECTIVE_VALUE_SCENARIO, false);
        let lookahead = section(&output, "Lookahead");

        assert!(!lookahead.contains("prospective value"), "{lookahead}");
        assert!(!lookahead.contains("final wait"), "{lookahead}");
    }

    #[test]
    fn the_prospective_value_label_keeps_every_outcome() {
        // 役なし・裏ドラ未確定・点数計算エラーを 0 点や同じ unknown へ潰さずに書き分ける。
        assert_eq!(
            prospective_value_label(TenpaiVariantValue::Known {
                payment: bot_logic::evaluate_payment(1920, false, bot_logic::WinMethod::Ron)
                    .expect("子のロン"),
                is_yakuman: false,
                han: Some(4),
            }),
            "7700"
        );
        assert_eq!(
            prospective_value_label(TenpaiVariantValue::NoYaku),
            "no yaku"
        );
        assert_eq!(
            prospective_value_label(TenpaiVariantValue::Unknown(
                TenpaiVariantUnknownReason::IndeterminateBonusHan
            )),
            "unknown (indeterminate)"
        );
        assert_eq!(
            prospective_value_label(TenpaiVariantValue::Unknown(
                TenpaiVariantUnknownReason::MissingPayment
            )),
            "unknown (no payment)"
        );
        assert!(
            prospective_value_label(TenpaiVariantValue::Unknown(
                TenpaiVariantUnknownReason::Scoring(
                    bot_logic::NormalScoringError::IncompleteContext(
                        bot_logic::MissingScoringFact::RoundWind
                    )
                    .into()
                )
            ))
            .starts_with("unknown (scoring error: "),
        );
        assert_eq!(
            prospective_unavailable_label(ProspectiveUnavailable::CompletedHand),
            "completed hand"
        );
    }

    #[test]
    fn lookahead_does_not_change_the_existing_sections() {
        let (_, _, without) = rendered(LOOKAHEAD_SCENARIO, true);
        let with = rendered_with_lookahead(LOOKAHEAD_SCENARIO, true);

        for header in [
            "Final decision",
            "Normal discard",
            "Push/Pull",
            "Defense",
            "Player threats",
        ] {
            assert_eq!(section(&without, header), section(&with, header));
        }
        assert_eq!(summary_section(&without), summary_section(&with));
    }

    const OPPONENT_THREAT_SCENARIO: &str = include_str!("../scenarios/opponent_threat.json");

    // "Player threats" 直後の player ブロックを取り出す。
    fn player_threat_block(output: &str, player: usize) -> String {
        let mut blocks = output
            .split("\n\n")
            .skip_while(|block| !block.starts_with("Player threats"));
        blocks.next();
        blocks
            .take_while(|block| !is_section_header(block))
            .find(|block| block.lines().next() == Some(&format!("player {player}")))
            .unwrap_or_else(|| panic!("missing player {player} in:\n{output}"))
            .to_string()
    }

    #[test]
    fn player_threats_section_shows_every_seat() {
        let (_, diagnostic, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        assert_eq!(diagnostic.player_threats.len(), 4);

        for player in 0..4 {
            let block = player_threat_block(&output, player);
            assert!(block.contains("  melds: "), "{block}");
        }
    }

    #[test]
    fn player_threats_section_shows_the_open_hand_facts() {
        let (_, _, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        assert_eq!(
            player_threat_block(&output, 1),
            "player 1\n  \
             opponent: yes\n  \
             reached: no\n  \
             dealer: no\n  \
             seat wind: S\n  \
             discards: 0\n  \
             melds: 2\n  \
             open melds: 2\n  \
             kans: 0\n  \
             meld kinds: Chi 1, Pon 1\n  \
             meld dora: 2\n  \
             meld red dora: 1\n  \
             confirmed value honor: 1\n  \
             fixed meld visible han proxy: 3\n  \
             open meld dora: 2\n  \
             open meld red dora: 1\n  \
             open confirmed value honor: 1\n  \
             open visible han proxy: 3\n  \
             open hand threat: Danger\n  \
             open hand threat reason: TwoOrMoreWithVisibleHan\n  \
             meld 1: Pon P P P\n    \
             open: yes\n    \
             kan: no\n    \
             dora: 0\n    \
             red dora: 0\n    \
             dragon: yes\n    \
             round wind: no\n    \
             seat wind: no\n  \
             meld 2: Chi 4m 5mr 6m\n    \
             open: yes\n    \
             kan: no\n    \
             dora: 2\n    \
             red dora: 1"
        );
    }

    #[test]
    fn player_threats_section_keeps_ankan_out_of_the_open_meld_count() {
        let (_, _, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        let block = player_threat_block(&output, 2);

        assert!(block.contains("  melds: 1"), "{block}");
        assert!(block.contains("  open melds: 0"), "{block}");
        assert!(block.contains("  kans: 1"), "{block}");
        assert!(block.contains("  meld kinds: Ankan 1"), "{block}");
        // 暗槓の自風は fixed meld 全体では役牌でも、open meld 限定では数えない。
        assert!(block.contains("  confirmed value honor: 1"), "{block}");
        assert!(
            block.contains("  fixed meld visible han proxy: 1"),
            "{block}"
        );
        assert!(block.contains("  open meld dora: 0"), "{block}");
        assert!(block.contains("  open meld red dora: 0"), "{block}");
        assert!(block.contains("  open confirmed value honor: 0"), "{block}");
        assert!(block.contains("  open visible han proxy: 0"), "{block}");
        // 完成面子1つぶんの進行度はあるので、序盤でも None ではなく Present。
        assert!(block.contains("  open hand threat: Present"), "{block}");
        assert!(
            block.contains("  open hand threat reason: FixedMeldPresent"),
            "{block}"
        );
        assert!(
            block.contains("  meld 1: Ankan W W W W\n    open: no\n    kan: yes"),
            "{block}"
        );
        // 自風の暗槓なので、場風ではなく自風として診断されている。
        assert!(
            block.contains("    round wind: no\n    seat wind: yes"),
            "{block}"
        );
    }

    #[test]
    fn player_threats_section_shows_the_reached_player() {
        let (_, _, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        let block = player_threat_block(&output, 3);

        assert!(block.contains("  reached: yes"), "{block}");
        assert!(block.contains("  melds: 0"), "{block}");
        // リーチ者の threat は既存のリーチ情報が source of truth なので OpenHandThreat の対象外。
        assert!(
            block.contains("  open hand threat: not applicable (Reached)"),
            "{block}"
        );
        assert!(block.contains("  open hand threat reason: -"), "{block}");
    }

    #[test]
    fn player_threats_section_shows_the_self_seat() {
        let (_, _, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        let block = player_threat_block(&output, 0);

        assert!(block.contains("  opponent: no"), "{block}");
        assert!(block.contains("  dealer: yes"), "{block}");
        assert!(block.contains("  discards: 2"), "{block}");
        assert!(
            block.contains("  open hand threat: not applicable (SelfSeat)"),
            "{block}"
        );
    }

    #[test]
    fn player_threats_section_shows_the_late_round_open_hand_threat() {
        // 1副露でも河が12枚に達した非リーチ相手は暫定 heuristic で Caution になる。
        let (_, diagnostic, output) = rendered(
            r#"{
                "hand": "234m 567m 88m 345p 67p",
                "draw": "N",
                "player_id": 0,
                "oya": 0,
                "discards": ["1s", "E E E E S S S S W W W W", "", ""],
                "melds": [[], [{"kind": "chi", "tiles": "1s 2s 3s", "called_tile": "1s"}], [], []]
            }"#,
            false,
        );
        let block = player_threat_block(&output, 1);

        assert_eq!(diagnostic.player_threats[1].facts.discard_count, 12);
        assert!(block.contains("  discards: 12"), "{block}");
        assert!(block.contains("  open melds: 1"), "{block}");
        assert!(block.contains("  open hand threat: Caution"), "{block}");
        assert!(
            block.contains("  open hand threat reason: OpenMeldFromTwelveDiscards"),
            "{block}"
        );
        // Caution / Danger の副露相手がいても、待ちが広い非フリテンのテンパイなら押す。
        assert!(
            section(&output, "Push/Pull").contains(
                "  mode: Push\n  reason: StrongTenpaiAgainstHighOpenHand\n  opponent reach count: 0"
            ),
            "{output}"
        );
    }

    const OPEN_HAND_DEFENSE_SCENARIO: &str = include_str!("../scenarios/open_hand_defense.json");

    #[test]
    fn open_hand_defense_section_reports_exact_risk_for_each_target() {
        let selected_action = LegalAction::Dahai {
            tile: TileId::new(0).unwrap(),
        };
        let diagnostic = OpenHandDefenseDiagnostic {
            targets: vec![1, 3],
            selected: Some(OpenHandDefenseSelectionDiagnostic {
                selected_action,
                selected_category: OpenHandDefenseCategory::ExactRonRisk,
                selected_player_ron_risk_evidence: Some(vec![
                    PlayerRonRiskEvidence {
                        player: 1,
                        evidence: RonRiskEvidence {
                            ron_capable_weight: 2,
                            tenpai_weight: 5,
                        },
                    },
                    PlayerRonRiskEvidence {
                        player: 3,
                        evidence: RonRiskEvidence {
                            ron_capable_weight: 1,
                            tenpai_weight: 4,
                        },
                    },
                ]),
            }),
            candidates: Vec::new(),
        };

        assert_eq!(
            format_open_hand_defense(&diagnostic),
            "OpenHand defense\n  targets: 1, 3\n  selected action: 1m\n  selected category: ExactRonRisk\n  player 1 ron risk: 2 / 5\n  player 3 ron risk: 1 / 4"
        );
    }

    #[test]
    fn open_hand_defense_section_lists_the_actionable_targets_and_their_safety() {
        let (_, diagnostic, output) = rendered(OPEN_HAND_DEFENSE_SCENARIO, false);
        let open_hand_defense = section(&output, "OpenHand defense");

        assert_eq!(diagnostic.open_hand_defense.targets, vec![1, 3]);
        assert!(open_hand_defense.contains("  targets: 1, 3"), "{output}");

        // 本人の河にある牌が第一分類。post_reach_passed は使わない。
        let five_man = candidate_block(&output, "OpenHand defense", "5m");
        assert!(
            five_man.contains("  discarded by all targets: yes"),
            "{five_man}"
        );
        assert!(
            five_man.contains("  discarded by target[1]: yes"),
            "{five_man}"
        );
        assert!(
            five_man.contains("  discarded by target[3]: yes"),
            "{five_man}"
        );
        assert!(
            five_man.contains("  category: SafeAgainstAllTargets"),
            "{five_man}"
        );

        // 字牌は既存 Defense と同じ見え枚数の safety と役牌価値を出す。
        let east = candidate_block(&output, "OpenHand defense", "E");
        assert!(east.contains("  honor safety: OneVisible"), "{east}");
        assert!(
            east.contains("  opponent honor value: DoubleWind"),
            "{east}"
        );
        assert!(
            east.contains("  category: HonorSafety(OneVisible)"),
            "{east}"
        );

        // 数牌は target ごとのスジと、その集約 (最も危険な rank) の両方を出す。
        let three_sou = candidate_block(&output, "OpenHand defense", "3s");
        assert!(three_sou.contains("  suji safety[1]: Suji"), "{three_sou}");
        assert!(
            three_sou.contains("  suji safety[3]: NoSuji"),
            "{three_sou}"
        );
        assert!(three_sou.contains("  suji safety: NoSuji"), "{three_sou}");
        assert!(
            three_sou.contains("  suited safety: NoSafety"),
            "{three_sou}"
        );

        // 壁は見え牌由来で、スジより優先する。
        let nine_man = candidate_block(&output, "OpenHand defense", "9m");
        assert!(nine_man.contains("  wall: NoChance"), "{nine_man}");
        assert!(nine_man.contains("  suited safety: NoChance"), "{nine_man}");
    }

    #[test]
    fn open_hand_defense_section_reports_no_target_without_an_actionable_threat() {
        // Present の副露相手しかいない局面は「target なし」と分かる表示にする。
        let (_, diagnostic, output) = rendered(
            r#"{
                "hand": "234m 567m 88m 345p 67p",
                "draw": "N",
                "player_id": 0,
                "oya": 0,
                "discards": ["1s", "", "", ""],
                "melds": [[], [{"kind": "chi", "tiles": "1s 2s 3s", "called_tile": "1s"}], [], []]
            }"#,
            false,
        );

        assert!(!diagnostic.open_hand_defense.has_target());
        assert_eq!(
            section(&output, "OpenHand defense"),
            "OpenHand defense\n  targets: none\n  selected: none"
        );
    }

    #[test]
    fn open_hand_defense_section_is_the_production_diagnostic() {
        // 表示用に safety を計算し直さず、診断が持つ値をそのまま出す。
        let (_, diagnostic, output) = rendered(OPEN_HAND_DEFENSE_SCENARIO, false);

        for candidate in &diagnostic.open_hand_defense.candidates {
            let block = candidate_block(
                &output,
                "OpenHand defense",
                &candidate.tile.to_mjai_string(),
            );
            assert!(
                block.contains(&format!(
                    "  suited safety: {}",
                    optional(candidate.suited_safety_rank)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!("  category: {}", optional(candidate.category))),
                "{block}"
            );
        }
    }

    const COMBINED_THREAT_DEFENSE_SCENARIO: &str =
        include_str!("../scenarios/combined_threat_defense.json");

    #[test]
    fn combined_defense_section_reports_exact_risk_for_each_threat_kind() {
        let diagnostic = CombinedDefenseDiagnostic {
            targets: vec![
                bot_core::ThreatDefenseTarget::riichi(1),
                bot_core::ThreatDefenseTarget::high_open_hand(3),
            ],
            selected: Some(CombinedDefenseSelectionDiagnostic {
                selected_action: LegalAction::Dahai {
                    tile: TileId::new(0).unwrap(),
                },
                selected_category: bot_core::CombinedDefenseCategory::ExactRonRisk,
                selected_player_ron_risk_evidence: Some(vec![
                    PlayerRonRiskEvidence {
                        player: 1,
                        evidence: RonRiskEvidence {
                            ron_capable_weight: 2,
                            tenpai_weight: 5,
                        },
                    },
                    PlayerRonRiskEvidence {
                        player: 3,
                        evidence: RonRiskEvidence {
                            ron_capable_weight: 1,
                            tenpai_weight: 4,
                        },
                    },
                ]),
            }),
            candidates: Vec::new(),
        };

        assert_eq!(
            format_combined_defense(&diagnostic),
            "Combined defense\n  targets: 1(Riichi), 3(HighOpenHand)\n  selected action: 1m\n  selected category: ExactRonRisk\n  player 1 ron risk: 2 / 5\n  player 3 ron risk: 1 / 4"
        );
    }

    #[test]
    fn combined_defense_section_lists_both_threat_kinds_and_their_safety() {
        let (_, diagnostic, output) = rendered(COMBINED_THREAT_DEFENSE_SCENARIO, false);
        let combined_defense = section(&output, "Combined defense");

        assert_eq!(
            diagnostic.combined_defense.targets,
            vec![
                bot_core::ThreatDefenseTarget::riichi(1),
                bot_core::ThreatDefenseTarget::high_open_hand(3),
            ]
        );
        // target は席だけでなく種類も出す。ロン安全の根拠が種類で変わるため。
        assert!(
            combined_defense.contains("  targets: 1(Riichi), 3(HighOpenHand)"),
            "{output}"
        );
        assert!(
            combined_defense.contains("  selected action: 5m"),
            "{output}"
        );
        assert!(
            combined_defense.contains("  selected category: SafeAgainstAllThreats"),
            "{output}"
        );

        // 全 target にロンされない牌が第一分類。
        let five_man = candidate_block(&output, "Combined defense", "5m");
        assert!(five_man.contains("  selected: yes"), "{five_man}");
        assert!(
            five_man.contains("  safe against all threats: yes"),
            "{five_man}"
        );
        assert!(five_man.contains("  ron safe[1 Riichi]: yes"), "{five_man}");
        assert!(
            five_man.contains("  ron safe[3 HighOpenHand]: yes"),
            "{five_man}"
        );
        assert!(
            five_man.contains("  category: SafeAgainstAllThreats"),
            "{five_man}"
        );

        // post_reach_passed はリーチ者にだけ効く。副露相手には安全根拠にしない。
        let nine_man = candidate_block(&output, "Combined defense", "9m");
        assert!(nine_man.contains("  ron safe[1 Riichi]: yes"), "{nine_man}");
        assert!(
            nine_man.contains("  ron safe[3 HighOpenHand]: no"),
            "{nine_man}"
        );
        assert!(
            nine_man.contains("  safe against all threats: no"),
            "{nine_man}"
        );

        // 字牌は既存 Defense と同じ見え枚数の safety と、ロン可能な target の役牌価値を出す。
        let east = candidate_block(&output, "Combined defense", "E");
        assert!(east.contains("  honor safety: OneVisible"), "{east}");
        assert!(
            east.contains("  opponent honor value: DoubleWind"),
            "{east}"
        );

        // 数牌は target ごとのスジと、その集約 (最も危険な rank) の両方を出す。
        let three_sou = candidate_block(&output, "Combined defense", "3s");
        assert!(three_sou.contains("  suji safety[1]: Suji"), "{three_sou}");
        assert!(
            three_sou.contains("  suji safety[3]: NoSuji"),
            "{three_sou}"
        );
        assert!(three_sou.contains("  suji safety: NoSuji"), "{three_sou}");
        assert!(
            three_sou.contains("  suited safety: NoSafety"),
            "{three_sou}"
        );
    }

    #[test]
    fn combined_defense_section_reports_no_target_without_a_combined_threat() {
        // リーチ者だけの局面は複合 threat ではないので「target なし」と分かる表示にする。
        let (_, diagnostic, output) = rendered(POST_REACH_GENBUTSU_SCENARIO, false);

        assert!(!diagnostic.combined_defense.has_target());
        assert_eq!(
            section(&output, "Combined defense"),
            "Combined defense\n  targets: none\n  selected: none"
        );
    }

    #[test]
    fn combined_defense_section_is_the_production_diagnostic() {
        // 表示用に safety を計算し直さず、診断が持つ値をそのまま出す。
        let (_, diagnostic, output) = rendered(COMBINED_THREAT_DEFENSE_SCENARIO, false);

        for candidate in &diagnostic.combined_defense.candidates {
            let block = candidate_block(
                &output,
                "Combined defense",
                &candidate.tile.to_mjai_string(),
            );
            assert!(
                block.contains(&format!(
                    "  suited safety: {}",
                    optional(candidate.suited_safety_rank)
                )),
                "{block}"
            );
            assert!(
                block.contains(&format!("  category: {}", optional(candidate.category))),
                "{block}"
            );
        }
    }

    #[test]
    fn the_combined_defense_fallback_is_reported_as_its_own_source() {
        // 最終 action の経路は既存の DefenseFallback / OpenHandDefenseFallback と区別できる。
        let (_, diagnostic, output) = rendered(COMBINED_THREAT_DEFENSE_SCENARIO, false);
        let final_decision = section(&output, "Final decision");
        let summary = summary_section(&output);

        assert_eq!(
            diagnostic.selected_source,
            AgentActionSource::CombinedThreatDefenseFallback(
                bot_core::CombinedDefenseCategory::SafeAgainstAllThreats
            )
        );
        assert!(
            final_decision.contains("  source: CombinedThreatDefenseFallback"),
            "{output}"
        );
        assert!(
            final_decision.contains("  combined defense category: SafeAgainstAllThreats"),
            "{output}"
        );
        assert!(!final_decision.contains("  defense kind:"), "{output}");
        assert!(
            !final_decision.contains("  open hand defense category:"),
            "{output}"
        );
        assert!(
            summary.contains("  choice 1 source: CombinedThreatDefenseFallback"),
            "{output}"
        );
        assert!(
            summary.contains("  defense detail: SafeAgainstAllThreats"),
            "{output}"
        );
        assert!(
            summary.contains(
                "  choice 2: E\n  choice 2 source: CombinedThreatDefenseFallback\n  choice 2 detail: HonorSafety(OneVisible)"
            ),
            "{output}"
        );
        assert!(
            summary.contains(
                "  choice 3: 9m\n  choice 3 source: CombinedThreatDefenseFallback\n  choice 3 detail: SuitedSafety(NoChance)"
            ),
            "{output}"
        );
    }

    #[test]
    fn player_threats_open_hand_threat_is_the_production_classification() {
        // 表示用に分類し直さず、診断が持つ classification をそのまま出す。
        let (_, diagnostic, output) = rendered(OPPONENT_THREAT_SCENARIO, false);

        for (player, threat) in diagnostic.player_threats.iter().enumerate() {
            assert_eq!(
                threat.open_hand_threat,
                bot_core::classify_open_hand_threat(threat.facts),
                "player {player}"
            );

            let block = player_threat_block(&output, player);
            let expected = match threat.open_hand_threat.level() {
                Some(level) => format!("  open hand threat: {level:?}"),
                None => "  open hand threat: not applicable".to_string(),
            };
            assert!(block.contains(&expected), "{block}");
        }
    }

    #[test]
    fn player_threats_section_does_not_guess_the_self_seat_without_player_id() {
        let (_, _, output) = rendered(
            r#"{"hand": "234m455p789s1123z", "draw": "N", "melds": [[], [{"kind": "chi", "tiles": "1m 2m 3m", "called_tile": "1m"}], [], []], "discards": ["1m", "", "", ""]}"#,
            false,
        );

        for player in 0..4 {
            let block = player_threat_block(&output, player);
            assert!(block.contains("  opponent: unknown"), "{block}");
            assert!(block.contains("  dealer: unknown"), "{block}");
            assert!(block.contains("  seat wind: None"), "{block}");
            // 席が不明な相手を他家と推測して分類しない。危険度なしにも確定させない。
            assert!(
                block.contains("  open hand threat: not applicable (UnknownSeat)"),
                "{block}"
            );
        }
        assert!(
            player_threat_block(&output, 1).contains("  melds: 1"),
            "{output}"
        );
    }

    #[test]
    fn player_threats_are_the_production_diagnostic_values() {
        // 表示専用に副露やドラを解析し直さず、診断が持つ値をそのまま出す。
        let (_, diagnostic, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        let facts = diagnostic.player_threats[1].facts;
        let block = player_threat_block(&output, 1);

        assert!(
            block.contains(&format!("  melds: {}", facts.meld_count)),
            "{block}"
        );
        assert!(
            block.contains(&format!("  open melds: {}", facts.open_meld_count)),
            "{block}"
        );
        assert!(
            block.contains(&format!("  meld dora: {}", facts.meld_dora_count)),
            "{block}"
        );
        assert!(
            block.contains(&format!("  meld red dora: {}", facts.meld_red_dora_count)),
            "{block}"
        );
    }

    #[test]
    fn player_threats_section_uses_the_push_pull_threat_facts() {
        // 表示・押し引き・診断が同じ軽量 facts を共有していることを固定する。
        let (_, diagnostic, output) = rendered(OPPONENT_THREAT_SCENARIO, false);
        let inputs = diagnostic.push_pull_inputs.expect("押し引き入力がある");

        for player in 0..4 {
            assert_eq!(
                inputs.player_threats[player], diagnostic.player_threats[player].facts,
                "player {player}"
            );
        }

        let facts = inputs.player_threats[1];
        let block = player_threat_block(&output, 1);
        assert!(
            block.contains(&format!("  open melds: {}", facts.open_meld_count)),
            "{block}"
        );
        assert!(
            block.contains(&format!("  meld dora: {}", facts.meld_dora_count)),
            "{block}"
        );
        // 白ポンは役牌と確定し、暗槓した自風も確定した役牌として数える。
        assert_eq!(facts.value_honor_melds.dragon, 1);
        assert_eq!(facts.value_honor_melds.confirmed, 1);
        assert_eq!(
            inputs.player_threats[2].value_honor_melds.seat_wind, 1,
            "{output}"
        );
    }

    #[test]
    fn opponent_melds_do_not_change_the_push_pull_section() {
        // Present の副露相手だけの局面では、押し引きは従来どおり NoThreat → Push。
        let (_, diagnostic, output) = rendered(
            r#"{
                "hand": "234m455p789s1123z",
                "draw": "N",
                "player_id": 0,
                "oya": 0,
                "melds": [[], [{"kind": "pon", "tiles": "P P P", "called_tile": "P"}], [], []],
                "discards": ["P", "", "", ""]
            }"#,
            false,
        );

        assert_eq!(diagnostic.player_threats[1].facts.open_meld_count, 1);
        assert!(
            section(&output, "Push/Pull")
                .contains("  mode: Push\n  reason: NoThreat\n  opponent reach count: 0"),
            "{output}"
        );
    }

    #[test]
    fn verbose_lookahead_follows_the_same_shanten_branch_to_a_tenpai() {
        // same-shanten の枝は2手目のあとも同じ formatter を字下げだけ変えて続き、3手目の打牌後の
        // 最終待ちまで追える。候補ごとの scalar もこの探索の結果をそのまま出す。
        let output = rendered_with_same_shanten_downstream(PROSPECTIVE_VALUE_SCENARIO);
        let lookahead = section(&output, "Lookahead");

        assert!(
            lookahead.contains("    same-shanten downstream value: "),
            "{lookahead}"
        );
        for line in [
            "        downstream value:",
            "        draw ",
            "          drawn ",
            "            next discard:",
            "            final wait:",
            "            selection value:",
        ] {
            assert!(
                lookahead.lines().any(|rendered| rendered.starts_with(line)),
                "{line} が無い:\n{lookahead}"
            );
        }
    }

    #[test]
    fn verbose_lookahead_keeps_the_existing_output_without_the_downstream_option() {
        // 深い探索を要求しない診断では先の枝を出さず、既存の表示のまま変わらない。
        let output = &*PROSPECTIVE_VALUE_VERBOSE;
        assert!(!output.contains("downstream"), "{output}");
    }

    // ---- Tenpai continuation (現在聴牌のダマ継続) 表示 ----

    // 123m 456m 789m 123p 東 + ツモ 南 の単騎テンパイ。打 E で南単騎、打 S で東単騎になり、
    // どちらも非和了牌を1枚引くとダマで継続できる。将来打点まで確定するよう場風・自風と
    // 自分の席を既知にする。
    const TENPAI_CONTINUATION_SCENARIO: &str = r#"{
        "hand": "123m456m789m123p1z",
        "draw": "2z",
        "round_wind": "E",
        "seat_wind": "S",
        "player_id": 0,
        "oya": 3
    }"#;

    // 2手先探索は重いので、同じ表示を確認する複数のテストで構築結果を共有する。
    static TENPAI_CONTINUATION: LazyLock<String> =
        LazyLock::new(|| rendered_with_lookahead(TENPAI_CONTINUATION_SCENARIO, false));
    static TENPAI_CONTINUATION_VERBOSE: LazyLock<String> =
        LazyLock::new(|| rendered_with_lookahead(TENPAI_CONTINUATION_SCENARIO, true));

    // 打 6s (2s / 5s 待ち) と打 3s (5s 待ち) が同じ current-tenpai cohort に入り、どちらも
    // 自分の河の 5s により恒常フリテンになる。base policy は両方 Reach。
    const CURRENT_TENPAI_CONTINUATION_SCENARIO: &str = r#"{
        "hand": "234678m789p99s34s",
        "draw": "6s",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "discards": ["5s", "", "", ""],
        "remaining_tiles": 70,
        "scores": [25000, 25000, 25000, 25000],
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    static CURRENT_TENPAI_CONTINUATION: LazyLock<RenderedDiagnostic> = LazyLock::new(|| {
        rendered_with_lookahead_diagnostic(CURRENT_TENPAI_CONTINUATION_SCENARIO, false)
    });

    // 候補1件分の表示を取り出す。候補の見出しは字下げ2、枝の詳細は字下げ4以上なので、次に
    // 現れる字下げ2の行が候補の区切りになる。
    fn continuation_candidate(output: &str, discard: &str) -> String {
        let heading = format!("  {discard}");
        let section = section(output, "Tenpai continuation");
        let mut lines = section.lines().skip_while(|line| *line != heading);
        let first = lines
            .next()
            .unwrap_or_else(|| panic!("打 {discard} の候補が無い:\n{section}"));

        std::iter::once(first)
            .chain(lines.take_while(|line| line.starts_with("    ")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn current_tenpai_continuation_candidate(output: &str, discard: TileType) -> String {
        let heading = format!("  {}", discard.to_mjai_string());
        let section = section(output, "Current tenpai continuation");
        let mut lines = section.lines().skip_while(|line| *line != heading);
        let first = lines
            .next()
            .unwrap_or_else(|| panic!("打 {discard:?} の候補が無い:\n{section}"));

        std::iter::once(first)
            .chain(lines.take_while(|line| line.starts_with("    ")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn current_tenpai_continuation_shows_selected_and_runner_up_timing_values() {
        let rendered = &*CURRENT_TENPAI_CONTINUATION;
        let continuation = rendered
            .diagnostic
            .normal_discard_current_tenpai_continuation
            .as_ref()
            .expect("最終診断が current-tenpai continuation を保持している");
        assert_eq!(continuation.candidates.len(), 2);

        let selected = rendered
            .diagnostic
            .normal_discard
            .as_ref()
            .expect("通常打牌診断がある")
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("selected candidate がある")
            .evaluation
            .discard;
        let runner_up = continuation
            .candidates
            .iter()
            .find(|candidate| candidate.discard != selected)
            .expect("runner-up も current-tenpai continuation にある")
            .discard;

        for (discard, selected_label) in [(selected, "yes"), (runner_up, "no")] {
            let candidate = continuation.candidate(discard).expect("対象候補がある");
            let block = current_tenpai_continuation_candidate(&rendered.rendered, discard);
            assert!(candidate.reach_now().is_some(), "{candidate:?}");
            assert!(candidate.defer_forced_reach().is_some(), "{candidate:?}");
            for expected in [
                format!("    selected: {selected_label}"),
                format!(
                    "    reach now: {}",
                    format_self_tsumo_value(candidate.reach_now())
                ),
                format!(
                    "      forced Reach: {}",
                    format_self_tsumo_value(candidate.defer_forced_reach())
                ),
                format!("    timing decision: {:?}", candidate.timing.decision),
                format!(
                    "    timing self-tsumo value: {}",
                    format_self_tsumo_value(candidate.timing_self_tsumo_value())
                ),
            ] {
                assert!(block.contains(&expected), "{block}");
            }
        }
    }

    #[test]
    fn tenpai_continuation_section_is_absent_without_the_option() {
        let (_, _, output) = rendered(TENPAI_CONTINUATION_SCENARIO, true);
        assert!(!output.contains("Tenpai continuation"), "{output}");
    }

    #[test]
    fn tenpai_continuation_summarises_every_current_tenpai_candidate() {
        // 通常表示は現在待ちと成立枝の枚数だけにまとめ、枝ごとの詳細は出さない。
        let continuation = section(&TENPAI_CONTINUATION, "Tenpai continuation");

        assert!(
            continuation.contains("  diagnostics only, not connected to discard selection"),
            "{continuation}"
        );
        for candidate in [
            "  E\n    current wait: S(3) / 3 remaining\n    continuation branches: 36 / 119 remaining",
            "  S\n    current wait: E(3) / 3 remaining\n    continuation branches: 36 / 119 remaining",
        ] {
            assert!(continuation.contains(candidate), "{continuation}");
        }
        assert!(!continuation.contains("next discard:"), "{continuation}");
    }

    #[test]
    fn verbose_tenpai_continuation_follows_a_branch_to_the_next_wait() {
        // 現在待ち → 非和了ツモ → 次打牌 → 次の待ち → mode / value まで1つの塊で追える。
        let continuation = section(&TENPAI_CONTINUATION_VERBOSE, "Tenpai continuation");

        let branch = [
            "    drawn 1m: 3 remaining (1m: 3 remaining)",
            "      next discard: S",
            "      new wait: 1m(2) 4m(3) 7m(3) / 8 remaining / 3 types",
            "      mode: Reach",
            "      prospective value: 27400",
        ]
        .join("\n");
        assert!(continuation.contains(&branch), "{continuation}");
    }

    #[test]
    fn verbose_tenpai_continuation_keeps_the_red_five_variant_separate() {
        // 赤5と黒5は別の枝で、待ちは同じでも将来打点が変わる。
        let continuation = section(&TENPAI_CONTINUATION_VERBOSE, "Tenpai continuation");

        let red = [
            "    drawn 5mr: 1 remaining (5m: 3 remaining)",
            "      next discard: 5m",
            "      new wait: S(3) / 3 remaining / 1 types",
            "      mode: Reach",
            "      prospective value: 24000",
        ]
        .join("\n");
        let black = [
            "    drawn 5m: 2 remaining (5m: 3 remaining)",
            "      next discard: 5m",
            "      new wait: S(3) / 3 remaining / 1 types",
            "      mode: Reach",
            "      prospective value: 15600",
        ]
        .join("\n");
        assert!(continuation.contains(&red), "{continuation}");
        assert!(continuation.contains(&black), "{continuation}");
    }

    #[test]
    fn verbose_tenpai_continuation_excludes_the_current_winning_tile() {
        // 打 E の現在待ちは南なので、南を引いた枝は継続ではなく和了。
        let candidate = continuation_candidate(&TENPAI_CONTINUATION_VERBOSE, "E");
        assert!(candidate.contains("current wait: S(3)"), "{candidate}");
        assert!(!candidate.contains("drawn S:"), "{candidate}");
        assert!(candidate.contains("drawn E:"), "{candidate}");
    }

    #[test]
    fn seen_tiles_reduce_the_continuation_remaining() {
        // 1m が2枚見えている局面では、その枝の有効枚数だけが減る。
        let seen = rendered_with_lookahead(
            r#"{
                "hand": "123m456m789m123p1z",
                "draw": "2z",
                "extra_visible_tiles": "11m",
                "round_wind": "E",
                "seat_wind": "S",
                "player_id": 0,
                "oya": 3
            }"#,
            false,
        );
        let continuation = section(&seen, "Tenpai continuation");

        assert!(
            continuation.contains("    continuation branches: 36 / 117 remaining"),
            "{continuation}"
        );
    }

    #[test]
    fn tenpai_continuation_is_absent_for_a_reached_hand() {
        // 既にリーチしていればダマで継続する選択肢が無いので、継続を探索しない。
        let reached = rendered_with_lookahead(
            r#"{
                "hand": "123m456m789m123p1z",
                "draw": "2z",
                "reached": [true, false, false, false],
                "round_wind": "E",
                "seat_wind": "S",
                "player_id": 0,
                "oya": 3
            }"#,
            true,
        );

        assert!(!reached.contains("Tenpai continuation"), "{reached}");
        // 既存の2手先診断そのものは変わらず構築する。
        assert!(reached.contains("\n\nLookahead\n"), "{reached}");
    }

    // 345m 678m 789p 789s + 34s の実戦形 (5m は赤5)。打 3s で 4s 単騎テンパイになり、そこから
    // 3m を引いて 4s を切ると 3m / 6m / 9m の三面待ちへ変わる。簡易 CLI と同じ baseline を明示し、
    // 山の残枚数まで既知にして self-tsumo 比較の材料も揃える。
    const TENPAI_CONTINUATION_REAL_SCENARIO: &str = r#"{
        "hand": "340678m789p34789s",
        "round_wind": "E",
        "player_id": 0,
        "oya": 1,
        "remaining_tiles": 70
    }"#;

    const DAMATEN_HIGH_VALUE_LOOKAHEAD_SCENARIO: &str = r#"{
        "hand": "234678m 22p 34455s",
        "draw": "N",
        "dora_indicators": "1p",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "remaining_tiles": 70,
        "extra_visible_tiles": "333s",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    const DAMATEN_LOW_VALUE_LOOKAHEAD_SCENARIO: &str = r#"{
        "hand": "234678m 22p 34455s",
        "draw": "N",
        "dora_indicators": "1m",
        "round_wind": "E",
        "player_id": 0,
        "oya": 3,
        "remaining_tiles": 70,
        "extra_visible_tiles": "333s",
        "history_furiten": { "same_turn": false, "riichi_missed_win": false }
    }"#;

    static TENPAI_CONTINUATION_REAL: LazyLock<RenderedDiagnostic> = LazyLock::new(|| {
        rendered_with_lookahead_diagnostic(TENPAI_CONTINUATION_REAL_SCENARIO, true)
    });
    static DAMATEN_HIGH_VALUE_LOOKAHEAD: LazyLock<RenderedDiagnostic> = LazyLock::new(|| {
        rendered_with_lookahead_diagnostic(DAMATEN_HIGH_VALUE_LOOKAHEAD_SCENARIO, true)
    });
    static DAMATEN_LOW_VALUE_LOOKAHEAD: LazyLock<RenderedDiagnostic> = LazyLock::new(|| {
        rendered_with_lookahead_diagnostic(DAMATEN_LOW_VALUE_LOOKAHEAD_SCENARIO, true)
    });

    // 継続診断が持つ self-tsumo 比較。表示した値が診断の値そのものであることを確認するために
    // 使い、テスト側で期待値を組み立て直さない。
    fn tenpai_continuation_self_tsumo(
        rendered: &RenderedDiagnostic,
        discard: &str,
    ) -> TenpaiSelfTsumoComparison {
        rendered
            .diagnostic
            .normal_discard_tenpai_continuation
            .as_ref()
            .expect("継続診断がある")
            .candidates
            .iter()
            .find(|candidate| candidate.discard.to_mjai_string() == discard)
            .unwrap_or_else(|| panic!("打 {discard} の候補がある"))
            .self_tsumo
    }

    fn selected_tenpai_continuation<'a>(
        rendered: &'a RenderedDiagnostic,
        discard: &str,
    ) -> &'a TenpaiContinuationCandidate {
        rendered
            .diagnostic
            .normal_discard_tenpai_continuation
            .as_ref()
            .expect("継続診断がある")
            .candidates
            .iter()
            .find(|candidate| candidate.discard.to_mjai_string() == discard)
            .unwrap_or_else(|| panic!("打 {discard} の候補がある"))
    }

    #[test]
    fn verbose_tenpai_continuation_follows_a_real_tenpai_to_a_three_sided_wait() {
        // 打 3s の 4s 単騎から 3m ツモ → 打 4s で 3m / 6m / 9m の9枚待ちへ変わる。待ちも残枚数も
        // 既存 next discard 評価の受け入れそのもの。
        let continuation = continuation_candidate(&TENPAI_CONTINUATION_REAL.rendered, "3s");

        assert!(
            continuation.contains("    current wait: 4s(3) / 3 remaining"),
            "{continuation}"
        );
        let branch = [
            "    drawn 3m: 3 remaining (3m: 3 remaining)",
            "      next discard: 4s",
            "      new wait: 3m(2) 6m(3) 9m(4) / 9 remaining / 3 types",
            "      mode: Reach",
            "      prospective value: 51500",
        ]
        .join("\n");
        assert!(continuation.contains(&branch), "{continuation}");
    }

    #[test]
    fn tenpai_continuation_shows_the_self_tsumo_comparison() {
        // 「今すぐリーチ」と同じ1巡後の手変わりを3 terminal mode で評価した値を並べる。
        let continuation = continuation_candidate(&TENPAI_CONTINUATION_REAL.rendered, "3s");
        let comparison = tenpai_continuation_self_tsumo(&TENPAI_CONTINUATION_REAL, "3s");

        assert!(
            continuation.contains(
                &[
                    "    self-tsumo comparison",
                    &format!(
                        "      reach now: {}",
                        format_self_tsumo_value(comparison.reach_now)
                    ),
                    "      defer one draw",
                    &format!(
                        "        production policy: {}",
                        format_self_tsumo_value(comparison.defer_production())
                    ),
                    &format!(
                        "        forced Reach: {}",
                        format_self_tsumo_value(comparison.defer_forced_reach())
                    ),
                    &format!(
                        "        forced Damaten: {}",
                        format_self_tsumo_value(comparison.defer_forced_damaten())
                    ),
                    &format!(
                        "        immediate Damaten tsumo: {}",
                        format_self_tsumo_value(comparison.damaten_immediate_tsumo)
                    ),
                ]
                .join("\n")
            ),
            "{continuation}"
        );
        assert!(comparison.reach_now.is_some(), "{continuation}");
        assert!(
            comparison.damaten_continuation().is_some(),
            "{continuation}"
        );
    }

    #[test]
    fn high_value_damaten_still_has_an_independent_forced_reach_defer_value() {
        let rendered = &*DAMATEN_HIGH_VALUE_LOOKAHEAD;
        let comparison = section(&rendered.rendered, "Reach / Damaten comparison");
        let candidate = selected_tenpai_continuation(rendered, "N");
        let branch = candidate
            .branches
            .iter()
            .find(|branch| {
                branch.offense_mode() == Some(TenpaiOffenseMode::Damaten)
                    && branch.forced_reach_tsumo_continuation()
                        != branch.forced_damaten_tsumo_continuation()
            })
            .expect("production Damaten と forced Reach の打点が異なる枝がある");

        assert!(
            comparison.contains("    reason: HighValueDamaten"),
            "{comparison}"
        );
        assert!(comparison.contains("      forced Reach:"), "{comparison}");
        assert_eq!(
            branch.tsumo_continuation,
            branch.forced_damaten_tsumo_continuation()
        );
        assert!(candidate.self_tsumo.defer_forced_reach().is_some());
    }

    #[test]
    fn low_value_reach_still_has_an_independent_forced_damaten_defer_value() {
        let rendered = &*DAMATEN_LOW_VALUE_LOOKAHEAD;
        let comparison = section(&rendered.rendered, "Reach / Damaten comparison");
        let candidate = selected_tenpai_continuation(rendered, "N");
        let branch = candidate
            .branches
            .iter()
            .find(|branch| {
                branch.offense_mode() == Some(TenpaiOffenseMode::Reach)
                    && branch.forced_reach_tsumo_continuation()
                        != branch.forced_damaten_tsumo_continuation()
            })
            .expect("production Reach と forced Damaten の打点が異なる枝がある");

        assert!(
            comparison.contains("    reason: EligibleLowValue"),
            "{comparison}"
        );
        assert!(comparison.contains("      forced Damaten:"), "{comparison}");
        assert_eq!(
            branch.tsumo_continuation,
            branch.forced_reach_tsumo_continuation()
        );
        assert!(candidate.self_tsumo.defer_forced_damaten().is_some());
    }

    #[test]
    fn the_comparison_section_reuses_the_selected_discard_self_tsumo() {
        // 通常打牌 selection が選んだ打 3s に対応する継続候補の値そのものを統合表示へ載せる。
        // 統合のために探索も集計もやり直さない。
        let rendered = &*TENPAI_CONTINUATION_REAL;
        let comparison = section(&rendered.rendered, "Reach / Damaten comparison");
        let candidate = tenpai_continuation_self_tsumo(rendered, "3s");
        let facts = rendered
            .diagnostic
            .reach_damaten_comparison
            .as_ref()
            .expect("統合診断がある");

        assert_eq!(facts.self_tsumo, Some(candidate));
        assert!(comparison.contains("  discard: 3s"), "{comparison}");
        assert!(
            comparison.contains(
                &[
                    "  self-tsumo (expected tsumo payment)",
                    &format!(
                        "    reach now: {}",
                        format_self_tsumo_value(candidate.reach_now)
                    ),
                    "    defer one draw",
                    &format!(
                        "      production policy: {}",
                        format_self_tsumo_value(candidate.defer_production())
                    ),
                    &format!(
                        "      forced Reach: {}",
                        format_self_tsumo_value(candidate.defer_forced_reach())
                    ),
                    &format!(
                        "      forced Damaten: {}",
                        format_self_tsumo_value(candidate.defer_forced_damaten())
                    ),
                    &format!(
                        "      immediate Damaten tsumo: {}",
                        format_self_tsumo_value(candidate.damaten_immediate_tsumo)
                    ),
                ]
                .join("\n")
            ),
            "{comparison}"
        );

        // 別候補 (打 4s) の値を結び付けない。
        assert_ne!(
            rendered
                .diagnostic
                .normal_discard_tenpai_continuation
                .as_ref()
                .expect("継続診断がある")
                .candidates
                .iter()
                .find(|other| other.discard.to_mjai_string() == "4s")
                .map(|other| other.self_tsumo),
            None
        );
        assert_eq!(
            facts.selected_discard.as_ref().map(action_label),
            Some("3s".to_string())
        );
    }

    #[test]
    fn the_self_tsumo_comparison_is_unknown_without_the_remaining_tiles() {
        // 山の残枚数が分からない局面では自摸機会を推測しないので、0 点ではなく unknown を出す。
        let continuation = continuation_candidate(&TENPAI_CONTINUATION_VERBOSE, "E");

        for line in [
            format!("      reach now: {UNKNOWN}"),
            format!("        production policy: {UNKNOWN}"),
            format!("        forced Reach: {UNKNOWN}"),
            format!("        forced Damaten: {UNKNOWN}"),
            format!("        immediate Damaten tsumo: {UNKNOWN}"),
        ] {
            assert!(continuation.contains(&line), "{line}\n{continuation}");
        }
    }

    #[test]
    fn tenpai_continuation_keeps_the_branch_that_holds_the_current_wait() {
        // ツモ切りで元の待ちを維持する枝も継続枝に含める。「今すぐリーチ」と「ダマ継続」を
        // 比べるには待ちが変わらない場合の価値も必要なので、待ちが変わる枝だけへは絞らない。
        let continuation = continuation_candidate(&TENPAI_CONTINUATION_REAL.rendered, "3s");

        let branch = [
            "    drawn 1p: 4 remaining (1p: 4 remaining)",
            "      next discard: 1p",
            "      new wait: 4s(3) / 3 remaining / 1 types",
        ]
        .join("\n");
        assert!(continuation.contains(&branch), "{continuation}");
    }

    // ---- self-tsumo continuation の表示 ----

    // 山の残枚数まで既知にした same-shanten 局面。self-tsumo continuation の材料が揃う。
    const SELF_TSUMO_SCENARIO: &str = r#"{
        "hand": "1368m456789p5s11z",
        "draw": "9s",
        "dora_indicators": "1p",
        "round_wind": "E",
        "seat_wind": "S",
        "player_id": 0,
        "oya": 3,
        "remaining_tiles": 60,
        "history_furiten": {"same_turn": false, "riichi_missed_win": false}
    }"#;

    // 2手先探索は重いので、局面共通の facts と枝の詳細を1回の探索結果からまとめて確認する。
    #[test]
    fn the_verbose_lookahead_shows_the_self_tsumo_facts_and_a_tenpai_branch_continuation() {
        let lookahead = section(
            &rendered_with_lookahead(SELF_TSUMO_SCENARIO, true),
            "Lookahead",
        );

        // 局面共通の未確認牌と残り自摸機会を節の先頭に1回だけ出す。
        // 手牌14枚 + ドラ表示牌1枚が見えているので未確認は 121枚。残り山 60枚を4人で分けた
        // 15回へ production の soft horizon を適用して 9回。
        let facts = [
            "  self-tsumo continuation",
            "    unknown tiles: 121",
            "    current future own draws: 9",
        ]
        .join("\n");
        assert!(lookahead.contains(&facts), "{lookahead}");

        // テンパイへ到達した枝は、経路確率と閉形式の材料・結果まで追える。
        let branch = [
            "        tsumo continuation",
            "          path probability: 0.033057",
            "          terminal tenpai",
            "            mode: Reach",
            "            unknown tiles: 120",
            "            future own draws: 8",
        ]
        .join("\n");
        assert!(lookahead.contains(&branch), "{lookahead}");
        assert!(
            lookahead.contains("            hit probability: "),
            "{lookahead}"
        );
        assert!(
            lookahead.contains("            weighted tsumo payment: "),
            "{lookahead}"
        );
        assert!(
            lookahead.contains("            continuation value: "),
            "{lookahead}"
        );
        assert!(
            lookahead.contains("          path continuation value: "),
            "{lookahead}"
        );
    }

    #[test]
    fn the_candidate_summary_shows_the_selection_scalar() {
        // 打牌選択が実際に使った scalar を候補ごとの概要で確認できる。
        let (_, diagnostic, output) = rendered(SELF_TSUMO_SCENARIO, false);

        let selected = diagnostic
            .normal_discard
            .as_ref()
            .expect("通常打牌診断がある")
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("選択候補がある");
        let value = selected
            .expected_self_tsumo_value
            .expect("ツモ打点を確定できる");

        assert!(
            output.contains(&format!(
                "  expected self-tsumo value: {}",
                format_self_tsumo_value(Some(value))
            )),
            "{output}"
        );
        let selected_block = candidate_block(
            &output,
            "Normal discard candidates",
            &discard_label(&selected.evaluation),
        );
        assert!(
            selected_block.contains("  two-shanten progress self-tsumo value: -"),
            "{selected_block}"
        );
        assert!(
            selected_block.contains("  two-shanten full self-tsumo value: -"),
            "{selected_block}"
        );
    }

    #[test]
    fn an_unknown_remaining_wall_reports_an_unavailable_continuation() {
        // 山の残枚数が分からない局面では軸そのものを使わないと分かる表示にする。
        let output = rendered_with_lookahead(SAME_SHANTEN_SCENARIO, false);

        assert!(
            output.contains("  self-tsumo continuation: not evaluated"),
            "{output}"
        );
        assert!(
            output.contains("  expected self-tsumo value: unknown"),
            "{output}"
        );
    }

    #[test]
    fn the_self_tsumo_value_label_is_a_point_value() {
        assert_eq!(format_self_tsumo_value(None), UNKNOWN);
        assert_eq!(format_self_tsumo_value(Some(0)), "0.000");
        assert_eq!(
            format_self_tsumo_value(Some(SELF_TSUMO_VALUE_SCALE * 1234 + 567_000)),
            "1234.567"
        );
    }

    #[test]
    fn the_probability_label_is_a_fraction_of_one() {
        assert_eq!(format_probability(0), "0.000000");
        assert_eq!(format_probability(TSUMO_PROBABILITY_SCALE), "1.000000");
        assert_eq!(format_probability(TSUMO_PROBABILITY_SCALE / 4), "0.250000");
        assert_eq!(format_optional_probability(Some(0)), "0.000000");
        assert_eq!(format_optional_probability(None), "unknown");
    }

    #[test]
    fn the_structural_expected_deal_in_loss_section_is_opt_in() {
        let (_, _, output) = rendered(STRUCTURAL_EXPECTED_DEAL_IN_LOSS_SCENARIO, false);

        assert!(
            !output.contains("Selected discard structural deal-in risk"),
            "{output}"
        );
    }

    #[test]
    fn the_structural_expected_deal_in_loss_section_shows_the_ron_risk_and_the_expected_loss() {
        let rendered = rendered_with_structural_expected_deal_in_loss(
            STRUCTURAL_EXPECTED_DEAL_IN_LOSS_SCENARIO,
        );
        let section = section(
            &rendered.rendered,
            "Selected discard structural deal-in risk",
        );
        let diagnostic = rendered
            .diagnostic
            .normal_discard_structural_expected_deal_in_loss
            .as_ref()
            .expect("単独リーチなので構築されている");
        let risk = diagnostic.ron_risk.expect("exact model が使える");
        let evidence = diagnostic
            .expected_loss
            .as_ref()
            .expect("scoring 事実が揃っている");

        // 表示するのは診断が持つ整数 evidence そのもので、表示のために数え直さない。
        assert!(
            section.contains(&format!(
                "    ron capable weight: {}",
                risk.ron_capable_weight
            )),
            "{section}"
        );
        assert!(
            section.contains(&format!("    tenpai weight: {}", risk.tenpai_weight)),
            "{section}"
        );
        assert!(
            section.contains(&format!(
                "    loss weighted sum: {}",
                evidence.loss_weighted_sum
            )),
            "{section}"
        );
        assert!(
            section.contains(&format!(
                "    ura arrangement weight: {}",
                evidence.ura_arrangement_weight
            )),
            "{section}"
        );
        assert!(
            section.contains(&format!("  player {}:", diagnostic.player)),
            "{section}"
        );
        assert!(
            section.contains(&format!(
                "  discard: {}",
                diagnostic.discard.to_mjai_string()
            )),
            "{section}"
        );

        // 百分率と小数は整数 evidence から作る表示専用の派生値。
        assert!(
            section.contains(&format!(
                "    structural ron risk: {}",
                format_ratio_percent(risk.ron_capable_weight, risk.tenpai_weight)
            )),
            "{section}"
        );
        assert!(
            section.contains(&format!(
                "    structural expected deal-in loss: {}",
                format_expected_loss(evidence)
            )),
            "{section}"
        );
        assert!(evidence.loss_weighted_sum > 0, "{evidence:?}");
    }

    #[test]
    fn an_unknown_riichi_kind_renders_the_expected_loss_as_unavailable() {
        // リーチ状況依存役を確定できない局面では、0 点や最低打点で埋めず理由を出す。既存 `R/T`
        // はそのまま読める。
        let json = STRUCTURAL_EXPECTED_DEAL_IN_LOSS_SCENARIO
            .replace(r#""riichi_situation": {"#, r#""x_riichi_situation": {"#);
        let json = json.replace(
            r#""x_riichi_situation": {
            "declared_double_riichi": [null, false, null, null],
            "ippatsu": [null, false, null, null]
        }"#,
            r#""kyoku": 1"#,
        );
        let rendered = rendered_with_structural_expected_deal_in_loss(&json);
        let section = section(
            &rendered.rendered,
            "Selected discard structural deal-in risk",
        );

        assert!(
            section.contains("structural expected deal-in loss: unavailable (UnknownDoubleRiichi)"),
            "{section}"
        );
        assert!(section.contains("    loss weighted sum: -"), "{section}");
        assert!(section.contains("    ron capable weight: "), "{section}");
    }

    #[test]
    fn the_structural_expected_deal_in_loss_section_does_not_change_the_other_sections() {
        let scenario = scenario_from_json(STRUCTURAL_EXPECTED_DEAL_IN_LOSS_SCENARIO);
        let without = diagnose(&scenario);
        let with = NodocchiAgent::diagnose_with_options(
            &scenario.context,
            &scenario.legal_actions,
            DiagnosticOptions::WITH_STRUCTURAL_EXPECTED_DEAL_IN_LOSS,
        );

        assert_eq!(with.selected_action, without.selected_action);
        assert_eq!(with.normal_discard_action, without.normal_discard_action);
        assert_eq!(with.push_pull_decision, without.push_pull_decision);
        assert_eq!(with.reach, without.reach);
        assert_eq!(with.defense, without.defense);

        let with_output = format_diagnostic(&scenario, &with, false);
        let without_output = format_diagnostic(&scenario, &without, false);
        let stripped: Vec<_> = with_output
            .split("\n\n")
            .filter(|block| !block.starts_with("Selected discard structural deal-in risk"))
            .collect();
        assert_eq!(stripped.join("\n\n"), without_output);
    }
}
