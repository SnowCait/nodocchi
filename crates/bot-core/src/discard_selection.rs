use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::action::{LegalAction, preferred_dahai_action_for_type};
use crate::context::GameContext;
use crate::current_tenpai_continuation::{
    CurrentTenpaiContinuationDiagnostic, CurrentTenpaiContinuationInputs,
    diagnose_current_tenpai_continuation,
};
use crate::damaten_value::{
    DamatenValue, DamatenValueVerdict, tenpai_completed_hands_after_discard,
};
use crate::decision_timing::ForwardMetricsPhaseTimer;
use crate::decision_timing::{
    IishantenForwardCandidateDuration, NormalDiscardPhase, NormalDiscardPhaseDurations,
    NormalDiscardPhaseTimer, TwoShantenFullSelfTsumoObserver, TwoShantenSelfTsumoCandidateDuration,
};
use crate::offense_value::{
    TenpaiOffenseEvaluation, TenpaiOffenseMode, TenpaiOffenseValue, TenpaiScoringMode,
    evaluate_tenpai_offense_with_hands,
};
use crate::prospective_value::{
    ProductionProspectiveValuator, ProspectiveHanVerdict, ProspectiveLookaheadDiagnostic,
    continuation_han_verdict, direct_progress_ron_yaku, evaluate_prospective_lookahead_value,
    fold_ron_yaku, scored_han_verdict, selected_path_terminal_ron_yaku,
};
use crate::reach_policy::{
    ReachTimingDiagnostic, decide_permanent_furiten_reach_timing, evaluates_named_yakuman_damaten,
    evaluates_reach_timing, selects_named_yakuman_damaten,
};
use crate::tenpai_continuation::{
    TenpaiContinuationDiagnostic, TenpaiContinuationInputs, TenpaiSelfTsumoComparison,
    diagnose_tenpai_continuation, tenpai_candidate_self_tsumo_comparison,
};
use crate::tenpai_scoring::{NamedYakumanTsumo, evaluate_tenpai_tsumo, tenpai_tsumo_named_yakuman};
#[cfg(test)]
use bot_logic::best_discard_selection_index;
use bot_logic::tile::TileTypeSet;
use bot_logic::{
    CurrentTenpaiMetrics, DiscardCandidateDiagnostic, DiscardDecisionDiagnostic, DiscardEvaluation,
    DiscardFuritenDiagnostic, EffectiveAcceptanceTile, EffectiveShanten, FixedMeldCount,
    ForwardMetrics, IishantenContinuationScope, IishantenStableOrderFallbackMetrics,
    LookaheadDiagnostic, LookaheadInputs, Meld, OwnDiscards, SameShantenContinuationDepth,
    SearchStateMemoStats, SelfTsumoFacts, SelfTsumoHorizon, TenpaiCompletedHands,
    TenpaiWaitAvailability, ThreeShantenMetrics, ThreeShantenSearchStats, TileCounts, TileId,
    TileType, TwoShantenMetrics, TwoShantenProgressContinuation,
    TwoShantenProgressContinuationObserver, TwoShantenProgressSelfTsumoDiagnostic,
    TwoShantenSelfTsumoDiagnostic, TwoShantenSelfTsumoScope,
    best_discard_selection_index_with_forward_metrics,
    best_discard_selection_index_with_two_shanten_metrics,
    best_discard_selection_with_stable_order_ties,
    best_two_shanten_progress_discard_among_observed, compare_discard_evaluations,
    current_tenpai_continuation_targets, diagnose_discard_evaluations_with_stable_order_fallback,
    diagnose_discard_evaluations_with_three_shanten_metrics, diagnose_discard_furiten,
    diagnose_lookahead, diagnose_two_shanten_progress_self_tsumo_instrumented,
    diagnose_two_shanten_self_tsumo, discard_tenpai_wait_availability,
    evaluate_discards_from_tiles_with_fixed_melds_and_context,
    evaluate_discards_from_tiles_with_fixed_melds_and_visible_tiles, fixed_meld_count,
    forward_metrics, forward_metrics_for_candidate, forward_metrics_for_candidate_instrumented,
    forward_metrics_from_lookahead, forward_metrics_instrumented,
    forward_metrics_with_lookahead_for_candidate, forward_target_mask,
    iishanten_stable_order_fallback_cohort, resolve_two_shanten_expected_self_tsumo_value_axis,
    split_discarded_tile, three_shanten_progress_only_self_tsumo_value_for_candidate,
    three_shanten_progress_self_tsumo_value_for_candidate, tsumo_hit_probability,
    two_shanten_expected_self_tsumo_value_for_candidate_from_progress,
};

const LOG_TARGET: &str = "bot_core::discard_selection";

/// 1向聴の向聴数。押し引きへ渡す前方集計値の対象。
const IISHANTEN_SHANTEN: i8 = 1;
/// 現在聴牌の offense value 比較を適用する向聴数。
const TENPAI_SHANTEN: i8 = 0;
/// Progress-only self-tsumo value の比較を適用する現在打牌後の向聴数。
const SANSHANTEN_SHANTEN: i8 = 3;

/// 通常打牌選択の内部結果。
///
/// - `evaluation`: 合法 Dahai 候補の中の最善 `DiscardEvaluation`。合法候補が無ければ `None`。
/// - `action`: `evaluation` に対応する合法 Dahai。
/// - `iishanten_forward_metrics`: 選んだ打牌が1向聴の場合の前方集計値。
/// - `tenpai_wait` / `tenpai_offense_value` / `tenpai_reach_timing`: 複数の現在聴牌候補を比較した
///   場合の選択済み評価。
///
/// `evaluation` と `action` は常に同時に `Some` / `None` になり、`Some` のときは牌種が一致する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscardActionSelection {
    pub evaluation: Option<DiscardEvaluation>,
    pub action: Option<LegalAction>,
    /// 選んだ打牌が1向聴の場合の前方集計値。1向聴でなければ `None`。
    ///
    /// 打牌選択には影響しない観測値で、押し引きの offense state と診断へそのまま渡す。値の
    /// 出どころは選択に使った前方集計値そのもので、押し引き側で集計し直さない
    /// ([`selected_iishanten_forward_metrics`])。
    pub iishanten_forward_metrics: Option<ForwardMetrics>,
    /// 複数の現在聴牌候補を比較した場合に、選ばれた候補について計算済みの待ち。
    pub tenpai_wait: Option<TenpaiWaitAvailability>,
    /// 複数の現在聴牌候補を比較した場合に、選ばれた候補について計算済みの offense value。
    pub tenpai_offense_value: Option<TenpaiOffenseValue>,
    /// offense mode の決定時に計算済みなら、そのダマ打点診断。
    pub damaten_value: Option<crate::damaten_value::DamatenValueDiagnostic>,
    /// 候補比較が継続 timing を評価した場合に、選ばれた候補について計算済みの Reach timing。
    ///
    /// 候補比較の対象外だった場合 (現在聴牌候補が1件・cohort が新しい継続軸の対象外・継続評価を
    /// 走らせていない) は `None` で、後段のリーチ判断が選択済み1候補について従来どおり評価する。
    /// 値は既存 [`decide_permanent_furiten_reach_timing`] の結論そのもので、この field のために
    /// timing policy を複製しない。
    pub tenpai_reach_timing: Option<ReachTimingDiagnostic>,
    /// 通常打牌後が0〜2向聴の場合に、通常打牌選択で既に求めた合法な同向聴維持候補の1手評価。
    ///
    /// 元の候補順を保ち、別の安全候補集合に絞って既存の1手比較で選ぶために再利用する。
    /// 通常打牌の選択そのものには影響しない。
    pub best_shanten_evaluations: Vec<DiscardEvaluation>,
    /// StableOrder の直前まで攻撃評価が完全同値で、horizon ごとの値も確定した合法牌種 (元の候補順)。
    /// 押し引き判定後の単独リーチ一向聴 Push の safety tie-break にのみ利用する。
    pub iishanten_stable_order_tied_discards: Vec<TileType>,
}

impl DiscardActionSelection {
    pub(crate) fn iishanten_discards(&self) -> TileTypeSet {
        self.best_shanten_evaluations
            .iter()
            .filter(|evaluation| evaluation.min_shanten_after_discard() == 1)
            .map(|evaluation| evaluation.discard)
            .collect()
    }

    /// 通常打牌をまだ選んでいない状態。
    ///
    /// 明確な threat に対する確定 Fold を通常打牌選択より前に判定する経路が、既存の Fold
    /// action 優先順位 (防御 fallback → 通常打牌) へ「通常打牌なしで決まるか」を問い合わせる
    /// ために使う。通常打牌が必要な局面では選択結果が `None` になり、呼び出し側は従来どおり
    /// 通常打牌選択へ戻る。
    pub(crate) fn not_selected() -> Self {
        Self {
            evaluation: None,
            action: None,
            iishanten_forward_metrics: None,
            tenpai_wait: None,
            tenpai_offense_value: None,
            damaten_value: None,
            tenpai_reach_timing: None,
            best_shanten_evaluations: Vec::new(),
            iishanten_stable_order_tied_discards: Vec::new(),
        }
    }
}

/// 2手先診断をどこまで構築するか。
///
/// どの指定でも打牌選択の結果は変わらない。追加の深い探索ほど重くなるため、必要な経路が明示的に
/// 指定する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LookaheadDiagnosticScope {
    /// 2手先診断を構築しない。
    #[default]
    None,
    /// 全合法候補の2手先診断を構築する。
    ///
    /// 追加の深い探索は互いに独立で、要求されたものだけを構築する。どちらも2手先診断の枝を
    /// 起点にするため、2手先診断を構築しない場合は指定できない。
    Lookahead {
        /// 1向聴候補の same-shanten の枝をテンパイまでもう1段追うかどうか。
        ///
        /// 「same-shanten ツモ → 2手目 → 受け入れのツモ → 3手目 → テンパイ」まで探索するため
        /// 2手先診断だけの場合よりさらに重い。打牌選択にも押し引きにも使わない観測値。
        same_shanten_downstream: bool,
        /// 現在打牌後が2向聴の候補の ExpectedSelfTsumoValue を求めるかどうか。
        ///
        /// 「2向聴 → (Progress / 一度だけの SameShanten) → 1向聴 → 既存 continuation」まで
        /// 探索するため、この中で最も重い。production が選択に使う対象外も含む全候補診断。
        two_shanten_self_tsumo: bool,
    },
}

impl LookaheadDiagnosticScope {
    /// 2手先診断だけを構築する。
    #[cfg(test)]
    pub(crate) const LOOKAHEAD: Self = Self::Lookahead {
        same_shanten_downstream: false,
        two_shanten_self_tsumo: false,
    };
    /// 2手先診断に加えて、same-shanten の枝をテンパイまで追う。
    #[cfg(test)]
    pub(crate) const SAME_SHANTEN_DOWNSTREAM: Self = Self::Lookahead {
        same_shanten_downstream: true,
        two_shanten_self_tsumo: false,
    };
    /// 2手先診断に加えて、2向聴候補の ExpectedSelfTsumoValue を求める。
    pub(crate) const TWO_SHANTEN_SELF_TSUMO: Self = Self::Lookahead {
        same_shanten_downstream: false,
        two_shanten_self_tsumo: true,
    };

    fn builds_lookahead(self) -> bool {
        !matches!(self, Self::None)
    }

    fn builds_same_shanten_downstream(self) -> bool {
        matches!(
            self,
            Self::Lookahead {
                same_shanten_downstream: true,
                ..
            }
        )
    }

    fn builds_two_shanten_self_tsumo(self) -> bool {
        matches!(
            self,
            Self::Lookahead {
                two_shanten_self_tsumo: true,
                ..
            }
        )
    }
}

/// 通常打牌選択の結果と、その選択に使った全合法候補の構造化診断。
///
/// `selection` は `select_discard_action_with_evaluation()` と同じ helper で導出するため、
/// 診断を付けても選択結果は変わらない。`diagnostic` / `lookahead` は解析専用の追加情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscardActionSelectionWithDiagnostic {
    pub selection: DiscardActionSelection,
    pub diagnostic: DiscardDecisionDiagnostic,
    /// 全合法候補のフリテン診断。`diagnostic` と同じ候補集合・同じ順序。
    ///
    /// 打牌選択には一切使わない解析専用の情報で、選択結果を変えない。
    pub furiten: Vec<DiscardFuritenDiagnostic>,
    /// 全合法候補の詳細な2手先診断。要求された場合だけ構築する。
    ///
    /// 構築した場合は、選択に使う weighted forward metric もこの枝評価から集計して同じ枝を
    /// 2回計算しない。集計対象と集計規則は選択専用経路と同じなので、詳細診断の有無で選択結果は
    /// 変わらない。
    pub lookahead: Option<LookaheadDiagnostic>,
    /// `lookahead` の各枝が選んだ2手目打牌の先にあるテンパイの将来打点。`lookahead` を構築した
    /// 場合だけ持ち、同じ候補集合・同じ順序になる。
    ///
    /// 打牌選択にも2手目 `next_discard` の選択にも使わない解析専用の情報で、選択結果を変えない。
    pub lookahead_value: Option<ProspectiveLookaheadDiagnostic>,
    /// `lookahead` / `lookahead_value` の枝から絞り込んだ、現在聴牌候補をダマで継続した場合の
    /// 次の1巡。
    ///
    /// 2手先診断を構築し、かつ自分が未リーチと確定している局面だけ持つ。枝も打点も既存診断が
    /// 構築済みのものを絞り込むだけで、この診断のために探索も点数計算もやり直さない。
    ///
    /// 打牌選択にも押し引きにもリーチ判断にも使わない解析専用の情報で、選択結果を変えない。
    pub tenpai_continuation: Option<TenpaiContinuationDiagnostic>,
    /// 恒常フリテンが確定した現在聴牌 cohort の、`reach now` / `defer → forced Reach` 観測。
    ///
    /// 2手先診断を要求した場合だけ持つ。対象は AllPermanentFuriten cohort かつ base offense
    /// mode がリーチの候補だけで、構築済み `tenpai_continuation` の self-tsumo 比較を再利用する。
    ///
    /// 打牌選択にもリーチ判断にもリーチ timing にも使わない解析専用の情報で、選択結果を
    /// 変えない。
    pub current_tenpai_continuation: Option<CurrentTenpaiContinuationDiagnostic>,
    /// 現在打牌後が2向聴の候補の ExpectedSelfTsumoValue。要求された場合だけ構築する。
    ///
    /// 探索は `lookahead` よりさらに深く、既存の2手先評価と同じ helper だけを通る。
    /// production selection の Progress-first / 上位2候補 Full とは別の、解析用 Full 全候補診断。
    pub two_shanten_self_tsumo: Option<TwoShantenSelfTsumoDiagnostic>,
    /// self-tsumo continuation の集計に使った事実。材料が揃わない局面では `None`。
    ///
    /// 選択が実際に使った値そのもので、診断のために求め直さない。
    pub self_tsumo_facts: Option<SelfTsumoFacts>,
}

// 合法 Dahai へ絞り込み・物理牌補正済みの打牌候補評価集合と、その評価対象の物理牌一覧。
// 本番選択・構造化診断・tracing ログはすべてこの集合を共有する。
pub(crate) struct LegalDiscardEvaluations {
    pub(crate) tiles: Vec<TileId>,
    pub(crate) evaluations: Vec<DiscardEvaluation>,
}

impl LegalDiscardEvaluations {
    /// 合法打牌候補の最善向聴数。合法候補が無ければ `None`。
    ///
    /// 既存の1手評価が持つ値の最小値そのままで、ここで数え直さない。production selection は
    /// この集合から1件を選ぶので、選ばれる打牌の `min_shanten_after_discard` は必ずこの値以上に
    /// なる。
    pub(crate) fn best_shanten_after_discard(&self) -> Option<i8> {
        best_shanten_after_discard(&self.evaluations)
    }

    /// 打牌後の向聴数がちょうど1向聴になる合法打牌候補の牌種。既存の1手評価の値をそのまま使う。
    #[cfg(test)]
    pub(crate) fn iishanten_discards(&self) -> TileTypeSet {
        self.evaluations
            .iter()
            .filter(|evaluation| evaluation.min_shanten_after_discard() == 1)
            .map(|evaluation| evaluation.discard)
            .collect()
    }

    /// 打牌後の向聴数が最善向聴と等しい合法打牌候補の牌種。
    ///
    /// production comparator は向聴数を最初に比較するので、選ばれる打牌は必ずこの cohort に
    /// 含まれる。既存の1手評価が持つ値をそのまま使い、ここで評価し直さない。
    pub(crate) fn best_shanten_cohort_discards(&self) -> impl Iterator<Item = TileType> + '_ {
        let best = self.best_shanten_after_discard();
        self.evaluations
            .iter()
            .filter(move |evaluation| Some(evaluation.min_shanten_after_discard()) == best)
            .map(|evaluation| evaluation.discard)
    }
}

/// production の1向聴 StableOrder fallback 1回分の評価結果。
///
/// production horizon の全既存軸で winner と完全同値な cohort
/// ([`iishanten_stable_order_fallback_cohort`]) だけを [`SelfTsumoHorizon::UNTIL_RYUKYOKU`] で
/// 評価した値で、production horizon の前方集計値とは別に持つ。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct IishantenStableOrderFallback {
    /// `evaluations` と同じ順序。cohort 外の候補は `None`。発火しなかった局面では空。
    metrics: Vec<IishantenStableOrderFallbackMetrics>,
    /// `UNTIL_RYUKYOKU` で評価した cohort の候補数。発火しなかった局面では 0。
    candidates: usize,
}

// 打牌選択に使う前方集計値。`evaluations` と同じ順序・同じ件数で、前方評価を
// 計算しなかった候補は `None`。本番選択・構造化診断・tracing ログはこの1組を共有し、同じ枝を
// 二重に評価しない。
type SelectionForwardMetrics = Vec<ForwardMetrics>;

struct ProductionSelectionMetrics {
    forward: SelectionForwardMetrics,
    two_shanten: TwoShantenProductionSelection,
    /// production の3向聴 Progress-only 軸。対象外の局面では空。
    three_shanten: Vec<ThreeShantenMetrics>,
    /// 探索規模。計上を要求しなかった経路では既定値のまま。
    search: ThreeShantenSearchStats,
    /// 探索内の同一 state memo の利用数。memo を持たない経路では既定値のまま。
    memo: SearchStateMemoStats,
    /// 深い候補評価に実際に使った thread 数。逐次評価へ落ちた場合は 1。
    forward_workers: usize,
    /// 2向聴 Full 追加評価に実際に使った thread 数。逐次評価と gate 不発では 1。
    two_shanten_full_workers: usize,
}

/// production の2向聴二段階 selection。Progress の cohort 全体と Full の pair を
/// 別々に保持し、異なる尺度を同じ metric 配列に混ぜない。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TwoShantenProductionSelection {
    progress: Vec<TwoShantenMetrics>,
    full_pair: Option<TwoShantenFullPair>,
    selected: Option<usize>,
    #[cfg(test)]
    progress_diagnostic: TwoShantenProgressSelfTsumoDiagnostic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TwoShantenFullPair {
    indices: [usize; 2],
    metrics: [TwoShantenMetrics; 2],
}

/// production の2向聴 selection 1回と、Full 追加評価を分けたことで増えた探索基盤の計上。
///
/// 選択そのものは [`TwoShantenProductionSelection`] のままで、分け方では変わらない。
struct TwoShantenProductionRun {
    selection: TwoShantenProductionSelection,
    /// 並行評価の worker が作り直した探索基盤の計上。逐次評価では呼び出し側の `inputs` が
    /// すべて持つため既定値のまま。
    search: ThreeShantenSearchStats,
    memo: SearchStateMemoStats,
    /// Full 追加評価に実際に使った thread 数。逐次評価と gate 不発では 1。
    workers: usize,
}

impl TwoShantenProductionRun {
    fn sequential(selection: TwoShantenProductionSelection) -> Self {
        Self {
            selection,
            search: ThreeShantenSearchStats::default(),
            memo: SearchStateMemoStats::default(),
            workers: 1,
        }
    }
}

/// ドラ差 gate を通った pair の Full 値と、その評価で作り直した探索基盤の計上。
///
/// `metrics` は pair index 順で、どの thread がどちらを評価しても逐次評価と同じ値・同じ順序に
/// なる。`search` / `memo` だけが、探索基盤を2候補間で共有できなくなった分を映す。
struct TwoShantenFullPairMetrics {
    metrics: [TwoShantenMetrics; TWO_SHANTEN_FULL_PAIR_LEN],
    search: ThreeShantenSearchStats,
    memo: SearchStateMemoStats,
    workers: usize,
}

impl Default for TwoShantenFullPairMetrics {
    fn default() -> Self {
        Self {
            metrics: [TwoShantenMetrics::default(); TWO_SHANTEN_FULL_PAIR_LEN],
            search: ThreeShantenSearchStats::default(),
            memo: SearchStateMemoStats::default(),
            workers: 1,
        }
    }
}

// worker 1つ分の結果。候補 index を持ったまま返し、書き戻す側が pair index へ戻す。
struct WorkerTwoShantenFullMetrics {
    metrics: Vec<TwoShantenFullCandidateMetrics>,
    search: ThreeShantenSearchStats,
    memo: SearchStateMemoStats,
}

// 並行評価した候補1件。実測は worker が自分で計り、join 後に候補 index 順で観測器へ渡す。
// 計測しない run では `Instant` を取らないため `elapsed` も持たない。
struct TwoShantenFullCandidateMetrics {
    evaluation_index: usize,
    value: Option<u64>,
    elapsed: Option<Duration>,
}

/// 現在聴牌候補1件について、selection のために一度だけ求めた既存 wait / offense evaluation。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CurrentTenpaiCandidateEvaluation {
    wait: Option<TenpaiWaitAvailability>,
    offense: Option<TenpaiOffenseEvaluation>,
    expected_self_tsumo_value: Option<u64>,
    /// `expected_self_tsumo_value` と同じ terminal tenpai から求めたツモ和了確率。診断専用。
    self_tsumo_hit_probability: Option<u64>,
    /// 恒常フリテン確定 cohort の候補だけについて、既存 Reach timing policy を適用した結果。
    ///
    /// 対象外の cohort・対象外の候補では継続評価そのものを走らせないので `None`。
    continuation_timing: Option<ReachTimingDiagnostic>,
    /// 実際の base Reach / Damaten policy がこの候補でリーチを選ぶか。
    ///
    /// offense mode ([`decide_reach_reason`](crate::reach_policy::decide_reach_reason)) だけで
    /// なく、その前段の categorical rule
    /// ([`selects_named_yakuman_damaten`](crate::reach_policy::selects_named_yakuman_damaten))
    /// も含めた、リーチ判断と同じ結論。現在聴牌の評価対象外は `false`。
    base_selects_reach: bool,
}

type CurrentTenpaiCandidateEvaluations = Vec<CurrentTenpaiCandidateEvaluation>;

pub fn select_discard_action(
    context: &GameContext,
    legal_actions: &[LegalAction],
) -> Option<LegalAction> {
    select_discard_action_with_evaluation(context, legal_actions).action
}

/// 合法 Dahai 候補だけから最善の `DiscardEvaluation` を選び、対応する合法 Dahai を返す。
///
/// 全打牌候補を評価したうえで、合法 Dahai に対応する牌種だけへ絞り込み、各評価の物理牌依存
/// フィールド (`discards_red_five` / `discarded_dora_count`) を実際に切られる合法 Dahai の
/// 物理牌へ合わせてから、既存比較順で最善を選ぶ。これにより evaluation は必ず実際に切れる牌の
/// 評価になり、押し引き入力にもそのまま共有できる。
///
/// 不変条件:
///
/// - 合法 Dahai 候補がある: `evaluation == Some` かつ `action == Some` で牌種が一致する
/// - 合法 Dahai 候補がない: `evaluation == None` かつ `action == None`
/// - `evaluation.discards_red_five == action の TileId.is_red()`
/// - `evaluation.discarded_dora_count == count_dora(action の TileId, dora_indicators)`
///
/// DEBUG / TRACE 診断が有効な場合も、物理牌補正後の合法候補だけを対象にする。
pub(crate) fn select_discard_action_with_evaluation(
    context: &GameContext,
    legal_actions: &[LegalAction],
) -> DiscardActionSelection {
    select_discard_action_with_evaluation_instrumented(
        context,
        legal_actions,
        &mut NormalDiscardPhaseTimer::disabled(),
    )
}

/// `select_discard_action_with_evaluation()` と同じ選択を、内部処理別の optional な計測付きで行う。
///
/// `timing` は無効な場合に何もせず、有効な場合も通った経路の経過時間をその場で計上するだけ。
/// 候補生成も前方集計値も候補比較も1回ずつのままで、計測のために評価を再実行しない。選択結果は
/// 計測の有無で変わらない。
pub(crate) fn select_discard_action_with_evaluation_instrumented(
    context: &GameContext,
    legal_actions: &[LegalAction],
    timing: &mut NormalDiscardPhaseTimer,
) -> DiscardActionSelection {
    select_discard_action_with_continuation_scope_instrumented(
        context,
        legal_actions,
        PRODUCTION_THREE_SHANTEN_CONTINUATION,
        timing,
    )
    .selection
}

/// 3向聴 Progress 軸を指定した1向聴 continuation scope で評価した打牌選択。
///
/// `ProgressOnly` は production の打牌選択そのもので、`ProgressAndSameShanten` は比較用。
/// 3向聴軸の evaluator 以外は候補生成も前方集計値も他の軸も比較も production と同じ経路を
/// 1回ずつ通る。
pub(crate) fn select_discard_action_with_continuation_scope_instrumented(
    context: &GameContext,
    legal_actions: &[LegalAction],
    scope: IishantenContinuationScope,
    timing: &mut NormalDiscardPhaseTimer,
) -> ContinuationScopeDiscardSelection {
    let run = run_production_selection(
        context,
        legal_actions,
        scope,
        production_iishanten_continuation_settings(),
        timing,
    );

    ContinuationScopeDiscardSelection {
        three_shanten: run
            .legal
            .evaluations
            .iter()
            .zip(&run.metrics.three_shanten)
            .map(|(evaluation, metric)| (evaluation.discard, metric.progress_self_tsumo_value))
            .collect(),
        selection: run.selection,
    }
}

/// 通常打牌選択1回が使った候補集合・集計値・選択結果。
///
/// 診断はこの1組から後で構築する。選択そのものはこの struct を作る過程で1回だけ行う。
struct ProductionSelectionRun {
    legal: LegalDiscardEvaluations,
    metrics: ProductionSelectionMetrics,
    current_tenpai: CurrentTenpaiCandidateEvaluations,
    stable_order_fallback: IishantenStableOrderFallback,
    selection: DiscardActionSelection,
}

// 通常打牌選択1回。候補生成・前方集計値・向聴数別の軸・現在聴牌の補助評価・最終比較まで、
// production と同じ helper を同じ順で1回ずつ通る。`continuation` は診断専用の差し替えで、
// production 経路は必ず `production_iishanten_continuation_settings()` を渡す。
fn run_production_selection(
    context: &GameContext,
    legal_actions: &[LegalAction],
    scope: IishantenContinuationScope,
    continuation: IishantenContinuationSettings,
    timing: &mut NormalDiscardPhaseTimer,
) -> ProductionSelectionRun {
    let legal = legal_discard_evaluations(context, legal_actions);

    timing.enter(NormalDiscardPhase::ForwardMetrics);
    let metrics = production_selection_metrics_instrumented(
        context,
        &legal.tiles,
        &legal.evaluations,
        scope,
        continuation,
        timing,
    );

    timing.enter(NormalDiscardPhase::SelectionFinalize);
    let current_tenpai = current_tenpai_candidate_evaluations(
        context,
        &legal.tiles,
        &legal.evaluations,
        legal_actions,
    );
    let stable_order_fallback = iishanten_stable_order_fallback(
        context,
        &legal,
        &metrics.forward,
        &current_tenpai,
        &metrics.two_shanten,
        &metrics.three_shanten,
        continuation,
        timing,
    );

    if tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG) {
        log_discard_diagnostic(
            context,
            &legal.tiles,
            &diagnose_legal_evaluations(
                context,
                &legal,
                &metrics.forward,
                &current_tenpai,
                &metrics.two_shanten,
                &metrics.three_shanten,
                &stable_order_fallback,
            ),
        );
    }

    let selection = selection_from_legal_evaluations(
        context,
        &legal,
        &metrics.forward,
        &current_tenpai,
        &metrics.two_shanten,
        &metrics.three_shanten,
        &stable_order_fallback,
        legal_actions,
    );

    ProductionSelectionRun {
        legal,
        metrics,
        current_tenpai,
        stable_order_fallback,
        selection,
    }
}

/// 1向聴 continuation の探索設定。production は
/// [`production_iishanten_continuation_settings`] が返すものだけを使う。
///
/// 差し替えられるのは手変わりの深度と、それに必要な探索内 memo / 探索規模の計上と、深い候補
/// 評価の分け方だけで、候補の絞り込みも軸の解決も比較順も最終選択も production と同じ経路を
/// そのまま通る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IishantenContinuationSettings {
    /// 1向聴 state の continuation が手変わりを何回まで許すか。
    pub(crate) depth: SameShantenContinuationDepth,
    /// 1向聴の局面で探索内の同一 state memo を有効にするか。`false` では既存の判断
    /// ([`production_lookahead_inputs`]) のまま。2向聴・3向聴の memo 条件はこの指定に依らない。
    pub(crate) search_state_memo: bool,
    /// 探索規模を計上するか。値も枝も選択も変わらない。
    pub(crate) search_stats: bool,
    /// 深く評価する候補を何 thread まで並行に評価するか。`None` では逐次評価。
    ///
    /// 候補ごとの前方評価は互いに独立した純関数なので、分けても値も枝も cohort も選択も
    /// 変わらない。変わるのは探索基盤 (base 評価 memo・同一 state memo・thread-local の
    /// 向聴 / 受け入れ memo) を候補間で共有できる範囲だけで、共有を失った分は総仕事量として
    /// 増える。
    ///
    /// 指定しても実際に分けるのは最善向聴数が1向聴の局面だけ
    /// ([`parallel_forward_workers`])。2向聴・3向聴の前方集計値は逐次評価のまま。
    pub(crate) forward_workers: Option<NonZeroUsize>,
    /// 2向聴のドラ差 gate を通った provisional 上位2候補の Full 追加評価を、何 thread まで
    /// 並行に評価するか。`None` では逐次評価。
    ///
    /// 対象は常にこの2候補だけで、Progress の cohort も gate も上位2候補の選び方も変わらない。
    /// 候補1件の Full 値はその候補の打牌評価と探索設定と、渡す Progress 寄与だけで決まる純関数
    /// なので、分けても値は変わらない。変わるのは探索基盤を2候補間で共有できる範囲だけ。
    pub(crate) two_shanten_full_workers: Option<NonZeroUsize>,
}

impl IishantenContinuationSettings {
    /// production の depth / memo を逐次評価で使う設定。
    ///
    /// production の worker 上限は runtime の [`available_parallelism`] に依るため const へは
    /// 畳み込めない。実際の production 設定は
    /// [`production_iishanten_continuation_settings`] が実行時に解決する。同じ入力に同じ値を
    /// 返す純関数を候補単位で分けるだけなので、この逐次設定と production の並列設定は候補の
    /// 値も軸解決も比較理由も選択も bit-exact に一致する。
    pub(crate) const PRODUCTION_SEQUENTIAL: Self = Self {
        depth: SameShantenContinuationDepth::Twice,
        search_state_memo: true,
        search_stats: false,
        forward_workers: None,
        two_shanten_full_workers: None,
    };

    /// production へ追加深度を接続する前の旧設定。診断の比較 baseline としてだけ残る。
    pub(crate) const LEGACY_SHALLOW: Self = Self {
        depth: SameShantenContinuationDepth::Once,
        search_state_memo: false,
        search_stats: false,
        forward_workers: None,
        two_shanten_full_workers: None,
    };
}

/// production の1向聴 continuation 設定。
///
/// 深度と exact same-state memo は const だが、深い候補評価の worker 上限は runtime の
/// [`std::thread::available_parallelism`] に依るのでここで解決する。実際に使う worker 数は
/// `min(available_parallelism, 深く評価する候補数)` で、その頭打ちは
/// [`parallel_forward_metrics`] が行う。
///
/// 候補単位の並列評価が実際に発火するのは最善向聴数が1向聴の局面だけで、その判断は候補集合を
/// 見る [`parallel_forward_workers`] が行う。
///
/// 2向聴のドラ差 gate を通った Full 追加評価も同じ runtime の並列度から解決する。対象は常に
/// provisional 上位2候補だけなので、必要な worker も 2 を超えない。
pub(crate) fn production_iishanten_continuation_settings() -> IishantenContinuationSettings {
    // 並列度は呼ぶたびに求め直される値なので、この設定を作る間は1回だけ取得して使い回す。
    let available = available_parallelism();
    IishantenContinuationSettings {
        // 並列度 1 の環境では分ける相手がいないので、逐次評価をそのまま通す。
        forward_workers: NonZeroUsize::new(available).filter(|workers| workers.get() > 1),
        two_shanten_full_workers: NonZeroUsize::new(available.min(TWO_SHANTEN_FULL_PAIR_LEN))
            .filter(|workers| workers.get() > 1),
        ..IishantenContinuationSettings::PRODUCTION_SEQUENTIAL
    }
}

/// Full 追加評価の対象になる provisional 候補数。ドラ差 gate を通った上位2候補だけで、
/// この数はこの接続では変えない。必要な worker 数の上限もこれと同じ。
const TWO_SHANTEN_FULL_PAIR_LEN: usize = 2;

/// この候補集合で深い候補評価を分ける worker 上限。分けない場合は `None`。
///
/// 候補を thread へ分けるのは1向聴の追加深度を実用速度にするためなので、最善向聴数が1向聴の
/// 局面だけを対象にする。2向聴・3向聴の前方集計値は従来どおり1本の探索基盤を候補間で共有した
/// まま逐次で求め、memo の共有範囲も総仕事量も latency もこの接続では変わらない。
///
/// 最善向聴数の判断は既存の1手評価 ([`DiscardEvaluation::min_shanten_after_discard`]) の最小値
/// そのままで、深く評価する候補の絞り込み ([`forward_target_mask`]) も候補数の頭打ちも
/// [`parallel_forward_metrics`] が持つ既存の1本を通る。
fn parallel_forward_workers(
    evaluations: &[DiscardEvaluation],
    continuation: IishantenContinuationSettings,
) -> Option<NonZeroUsize> {
    let workers = continuation.forward_workers?;
    (best_shanten_after_discard(evaluations) == Some(IISHANTEN_SHANTEN)).then_some(workers)
}

/// 候補集合の最善向聴数。既存の1手評価が持つ値の最小値そのままで、ここで数え直さない。
fn best_shanten_after_discard(evaluations: &[DiscardEvaluation]) -> Option<i8> {
    evaluations
        .iter()
        .map(DiscardEvaluation::min_shanten_after_discard)
        .min()
}

/// この runtime で使える並列度。取得できない環境では 1 として扱い、逐次評価相当へ落ちる。
pub(crate) fn available_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1)
}

/// production の1向聴 continuation の深度と exact same-state memo を lookahead 入力へ適用する。
///
/// 打牌候補集合を丸ごと持たない経路 (鳴かない場合の継続評価、選んだ1候補だけの後追い評価、
/// 鳴いた後の1向聴候補比較) が、production の打牌選択と同じ尺度で値を求めるための入口。深い
/// 候補評価の分け方は production selection の候補集合だけの話なので、ここでは扱わない。
pub(crate) fn with_production_iishanten_continuation(
    inputs: LookaheadInputs<'_>,
) -> LookaheadInputs<'_> {
    let settings = IishantenContinuationSettings::PRODUCTION_SEQUENTIAL;
    let inputs = inputs.with_same_shanten_continuation_depth(settings.depth);
    if settings.search_state_memo {
        inputs.with_search_state_memo()
    } else {
        inputs
    }
}

/// production の3向聴軸と同じ Progress-only の1向聴 continuation を lookahead 入力へ適用する。
///
/// 3向聴起点の評価は1向聴到達後も Progress だけを追う
/// ([`PRODUCTION_THREE_SHANTEN_CONTINUATION`])。3向聴の打牌候補集合を丸ごと持たない経路
/// (鳴き後の2向聴候補比較) が、その到達先と同じ尺度で値を求めるための入口。
///
/// 深度と探索内 memo は [`with_production_iishanten_continuation`] と同じで、3向聴用の
/// Progress-only scope は2→1後の完全同値候補も同じ Progress 値で再比較する。
/// 探索内 memo の key は scope を含むので、別 scope の結果と混ざらない。
pub(crate) fn with_production_three_shanten_continuation(
    inputs: LookaheadInputs<'_>,
) -> LookaheadInputs<'_> {
    with_production_iishanten_continuation(inputs)
        .with_iishanten_continuation(PRODUCTION_THREE_SHANTEN_CONTINUATION)
}

/// 1向聴 continuation の探索設定を差し替えて行った打牌選択と、その観測値。
///
/// 選択は production と同じ経路を1回通ったもので、診断のために比較も候補絞り込みも作り直さない。
pub(crate) struct IishantenContinuationSelection {
    pub(crate) selection: DiscardActionSelection,
    /// 選択が使った値をそのまま載せた全合法候補の構造化診断。
    pub(crate) diagnostic: DiscardDecisionDiagnostic,
    /// 深い前方評価の対象になった候補。`diagnostic.candidates` と同じ順序。
    pub(crate) forward_targets: Vec<bool>,
    /// 前方集計値そのもの。cohort 単位の軸解決を通す前の値で、`diagnostic` が持つのは解決後。
    pub(crate) forward: Vec<ForwardMetrics>,
    pub(crate) search: ThreeShantenSearchStats,
    pub(crate) memo: SearchStateMemoStats,
    /// 深い候補評価に実際に使った thread 数。逐次評価では 1。
    pub(crate) forward_workers: usize,
    /// 2向聴 Full 追加評価に実際に使った thread 数。逐次評価とドラ差 gate 不発では 1。
    pub(crate) two_shanten_full_workers: usize,
    /// ドラ差 gate を通って Full 追加評価を行った provisional 上位2候補。gate 不発と2向聴 selection
    /// の対象外では `None`。値を確定できなかった候補も含む。
    pub(crate) two_shanten_full_pair: Option<[TileType; 2]>,
    /// production comparator が実際に評価した2向聴候補ごとの実測。計測しない run では空。
    pub(crate) two_shanten_self_tsumo_candidates: Vec<TwoShantenSelfTsumoCandidateDuration>,
    /// production が深い前方評価を実際に行った1向聴候補ごとの実測。計測しない run と、最善
    /// 向聴数が1向聴でない局面では空。
    pub(crate) iishanten_forward_candidates: Vec<IishantenForwardCandidateDuration>,
    /// 診断の構築を含まない、打牌選択1回の実測時間。
    pub(crate) elapsed: Duration,
    pub(crate) phases: NormalDiscardPhaseDurations,
}

/// 1向聴 continuation の探索設定を差し替えて通常打牌選択を1回行い、選択と観測値を返す。
///
/// 3向聴軸の scope は production のまま。診断は選択が終わってから、選択が使った集計値だけで
/// 構築するので、`elapsed` にも `phases` にも入らない。
///
/// `timing` は呼び出し側が選ぶ。`NormalDiscardPhaseTimer::disabled()` を渡した run は
/// `Instant` を一切取らないため、`elapsed` は production selection が実際に払うコストだけに
/// なる。`IishantenContinuationSettings::search_stats` も同じく `false` のままにすると、
/// 探索規模の計上も `elapsed` に入らない。
pub(crate) fn select_discard_action_with_iishanten_continuation_settings(
    context: &GameContext,
    legal_actions: &[LegalAction],
    continuation: IishantenContinuationSettings,
    mut timing: NormalDiscardPhaseTimer,
) -> IishantenContinuationSelection {
    let started = Instant::now();
    let run = run_production_selection(
        context,
        legal_actions,
        PRODUCTION_THREE_SHANTEN_CONTINUATION,
        continuation,
        &mut timing,
    );
    let elapsed = started.elapsed();
    let two_shanten_self_tsumo_candidates = timing.take_two_shanten_self_tsumo_candidates();
    let iishanten_forward_candidates = timing.take_iishanten_forward_candidates();
    let phases = timing.finish();

    let two_shanten_full_pair = run.metrics.two_shanten.full_pair.as_ref().map(|pair| {
        pair.indices
            .map(|index| run.legal.evaluations[index].discard)
    });

    IishantenContinuationSelection {
        two_shanten_full_pair,
        diagnostic: diagnose_legal_evaluations(
            context,
            &run.legal,
            &run.metrics.forward,
            &run.current_tenpai,
            &run.metrics.two_shanten,
            &run.metrics.three_shanten,
            &run.stable_order_fallback,
        ),
        forward_targets: forward_target_mask(&run.legal.evaluations),
        forward: run.metrics.forward,
        search: run.metrics.search,
        memo: run.metrics.memo,
        forward_workers: run.metrics.forward_workers,
        two_shanten_full_workers: run.metrics.two_shanten_full_workers,
        two_shanten_self_tsumo_candidates,
        iishanten_forward_candidates,
        elapsed,
        phases,
        selection: run.selection,
    }
}

/// 指定した continuation scope で行った打牌選択と、その3向聴 Progress 軸の値。
///
/// `three_shanten` は3向聴軸を評価した候補だけで、軸が発火しなかった局面では空になる。
pub(crate) struct ContinuationScopeDiscardSelection {
    pub(crate) selection: DiscardActionSelection,
    pub(crate) three_shanten: Vec<(TileType, Option<u64>)>,
}

/// `select_discard_action_with_evaluation()` と同じ選択結果に、全合法候補の構造化診断を添えて返す。
///
/// 合法候補の絞り込み・物理牌補正・最善選択はすべて通常経路と同じ helper を通すため、選択結果は
/// `select_discard_action_with_evaluation()` と一致する。`diagnostic` / `lookahead` は解析専用の
/// 追加情報で、候補ごとの形の内訳や2手先評価など通常経路では計算しない値を含むため、診断が必要な
/// 経路からのみ呼ぶ。
///
/// `scope` は2手先診断をどこまで構築するかどうか。2手先は
/// 「打牌候補 × 受け入れ牌 × 次打牌候補」の探索になり通常診断よりさらに重いため、明示的に
/// 要求された場合だけ構築する。構築の有無は選択結果を変えない。
pub(crate) fn select_discard_action_with_diagnostic(
    context: &GameContext,
    legal_actions: &[LegalAction],
    scope: LookaheadDiagnosticScope,
) -> DiscardActionSelectionWithDiagnostic {
    let legal = legal_discard_evaluations(context, legal_actions);

    // 2手先診断を構築する場合は、その枝評価から選択用の前方集計値も求める。同じ
    // 「現在打牌 × 受け入れ牌 × 次打牌評価」を2回計算しない。
    let valuator = ProductionProspectiveValuator::new(context);
    let continuation = production_iishanten_continuation_settings();
    let inputs = production_lookahead_inputs(
        context,
        &legal.tiles,
        &valuator,
        scope,
        &legal.evaluations,
        continuation,
    );
    let lookahead = scope
        .builds_lookahead()
        .then(|| diagnose_lookahead(&inputs, &legal.evaluations));
    let tenpai_wait = match lookahead.as_ref() {
        Some(lookahead) => forward_metrics_from_lookahead(&inputs, &legal.evaluations, lookahead),
        None => forward_metrics(&inputs, &legal.evaluations),
    };
    // production selection は診断 option に依らず常に Progress-first + ドラ差 gate。
    // opt-in の Full 全候補診断は選択と別の観測値として後から構築する。
    let two_shanten_selection = production_two_shanten_selection(
        context,
        &legal.tiles,
        &inputs,
        &legal.evaluations,
        &tenpai_wait,
        continuation,
        &mut (),
    )
    .selection;
    let three_shanten_selection =
        production_three_shanten_progress_metrics(&inputs, &legal.evaluations, &tenpai_wait);
    let two_shanten_diagnostic = scope.builds_two_shanten_self_tsumo().then(|| {
        diagnose_two_shanten_self_tsumo(
            &inputs,
            &legal.evaluations,
            TwoShantenSelfTsumoScope::AllCandidates,
        )
    });
    let two_shanten_self_tsumo = two_shanten_diagnostic;
    // 将来打点は構築済みの2手先診断の枝をそのまま評価対象にする。枝の探索も打牌比較もやり直さない。
    let lookahead_value = lookahead.as_ref().map(|lookahead| {
        evaluate_prospective_lookahead_value(context, &legal.tiles, &legal.evaluations, lookahead)
    });

    // 現在聴牌のダマ継続も構築済みの枝の絞り込みだけで、追加の探索は行わない。self-tsumo 比較の
    // ための点数計算も、打牌選択が使ったものと同じ評価器・同じ事実をそのまま渡す。現在局面の
    // リーチ可否は production のリーチ判断と同じく実際の合法手を source of truth にする。
    let tenpai_continuation =
        lookahead
            .as_ref()
            .zip(lookahead_value.as_ref())
            .and_then(|(lookahead, value)| {
                diagnose_tenpai_continuation(&TenpaiContinuationInputs {
                    context,
                    tiles: &legal.tiles,
                    valuator: &valuator,
                    reach_legal: legal_actions
                        .iter()
                        .any(|action| matches!(action, LegalAction::Reach)),
                    self_tsumo_facts: inputs.self_tsumo_facts(),
                    evaluations: &legal.evaluations,
                    lookahead,
                    value,
                })
            });

    // 選択が使う継続 timing も、構築済みの全候補継続診断から取り出す。同じ候補の2手先評価を
    // 選択用にもう一度走らせない。診断を構築していない場合だけ通常経路と同じ1候補評価を通る。
    let current_tenpai = current_tenpai_candidate_evaluations_with_continuation(
        context,
        &legal.tiles,
        &legal.evaluations,
        legal_actions,
        tenpai_continuation.as_ref(),
    );
    let stable_order_fallback = iishanten_stable_order_fallback(
        context,
        &legal,
        &tenpai_wait,
        &current_tenpai,
        &two_shanten_selection,
        &three_shanten_selection,
        continuation,
        &mut NormalDiscardPhaseTimer::disabled(),
    );

    let diagnostic = diagnose_legal_evaluations(
        context,
        &legal,
        &tenpai_wait,
        &current_tenpai,
        &two_shanten_selection,
        &three_shanten_selection,
        &stable_order_fallback,
    );

    if tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG) {
        log_discard_diagnostic(context, &legal.tiles, &diagnostic);
    }

    // 恒常フリテン確定 cohort の継続 timing は構築済みの2手先継続診断から self-tsumo 比較を
    // 取り出し、このために探索・将来打点・待ち・scoring を再実行しない。cohort 分類も base
    // offense mode も、打牌選択が既に求めた値そのものを渡す。
    let current_tenpai_continuation = tenpai_continuation.as_ref().map(|tenpai_continuation| {
        diagnose_current_tenpai_continuation(&CurrentTenpaiContinuationInputs {
            evaluations: &legal.evaluations,
            metrics: &current_tenpai_metrics(context, &current_tenpai),
            base_reach: &current_tenpai_base_reach(&current_tenpai),
            tenpai_continuation,
        })
    });

    DiscardActionSelectionWithDiagnostic {
        selection: selection_from_legal_evaluations(
            context,
            &legal,
            &tenpai_wait,
            &current_tenpai,
            &two_shanten_selection,
            &three_shanten_selection,
            &stable_order_fallback,
            legal_actions,
        ),
        diagnostic,
        furiten: furiten_from_legal_evaluations(context, &legal, &current_tenpai),
        lookahead,
        lookahead_value,
        tenpai_continuation,
        current_tenpai_continuation,
        two_shanten_self_tsumo,
        self_tsumo_facts: inputs.self_tsumo_facts(),
    }
}

// 評価対象の物理牌一覧を作り、全打牌候補を評価してから合法 Dahai へ絞り込み・物理牌補正する。
pub(crate) fn legal_discard_evaluations(
    context: &GameContext,
    legal_actions: &[LegalAction],
) -> LegalDiscardEvaluations {
    let tiles: Vec<_> = context
        .hand_tiles()
        .iter()
        .copied()
        .chain(context.drawn_tile())
        .collect();

    let evaluations = retain_legal_dahai_evaluations(
        evaluate_discard_candidates(context, &tiles),
        legal_actions,
        context.dora_indicators(),
    );

    LegalDiscardEvaluations { tiles, evaluations }
}

// 補正済みの合法候補集合から最善評価と対応する合法 Dahai を決める。全経路共通の選択処理。
//
// 選んだ打牌が1向聴の場合は、押し引きが観測する前方集計値も同時に決める。選択で使った
// `tenpai_wait` をそのまま再利用するので、比較に使った値と押し引きへ渡る値は同じになる。
#[allow(clippy::too_many_arguments)]
fn selection_from_legal_evaluations(
    context: &GameContext,
    legal: &LegalDiscardEvaluations,
    tenpai_wait: &[ForwardMetrics],
    current_tenpai: &[CurrentTenpaiCandidateEvaluation],
    two_shanten: &TwoShantenProductionSelection,
    three_shanten: &[ThreeShantenMetrics],
    stable_order_fallback: &IishantenStableOrderFallback,
    legal_actions: &[LegalAction],
) -> DiscardActionSelection {
    let current_tenpai_metrics = current_tenpai_metrics(context, current_tenpai);
    let (selected, tied_indices) = production_selection_with_ties(
        &legal.evaluations,
        tenpai_wait,
        &current_tenpai_metrics,
        two_shanten,
        three_shanten,
        stable_order_fallback,
    );
    let evaluation = selected.map(|index| legal.evaluations[index].clone());
    let action = evaluation
        .as_ref()
        .and_then(|evaluation| legal_dahai_for_evaluation(evaluation, legal_actions));
    let iishanten_forward_metrics = selected.and_then(|index| {
        selected_iishanten_forward_metrics(
            context,
            &legal.tiles,
            &legal.evaluations[index],
            tenpai_wait.get(index).copied().unwrap_or_default(),
        )
    });
    let selected_tenpai = selected.and_then(|index| current_tenpai.get(index));
    let best_shanten_evaluations = evaluation
        .as_ref()
        .map(DiscardEvaluation::min_shanten_after_discard)
        .filter(|shanten| matches!(shanten, 0..=2))
        .map(|shanten| {
            legal
                .evaluations
                .iter()
                .filter(|evaluation| evaluation.min_shanten_after_discard() == shanten)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    DiscardActionSelection {
        evaluation,
        action,
        iishanten_forward_metrics,
        tenpai_wait: selected_tenpai.and_then(|value| value.wait.clone()),
        tenpai_offense_value: selected_tenpai
            .and_then(|value| value.offense.as_ref())
            .map(|value| value.offense),
        damaten_value: selected_tenpai
            .and_then(|value| value.offense.as_ref())
            .and_then(|value| value.damaten_value.clone()),
        // 候補比較が使った timing をそのまま転記する。後段のリーチ判断は同じ候補について
        // 継続評価をやり直さない。
        tenpai_reach_timing: selected_tenpai.and_then(|value| value.continuation_timing),
        best_shanten_evaluations,
        iishanten_stable_order_tied_discards: tied_indices
            .into_iter()
            .map(|index| legal.evaluations[index].discard)
            .collect(),
    }
}

fn production_selection_with_ties(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten: &TwoShantenProductionSelection,
    three_shanten: &[ThreeShantenMetrics],
    stable_order_fallback: &IishantenStableOrderFallback,
) -> (Option<usize>, Vec<usize>) {
    if let Some(index) = two_shanten.selected {
        return (Some(index), Vec::new());
    }
    best_discard_selection_with_stable_order_ties(
        evaluations,
        forward_metrics,
        current_tenpai_metrics,
        &two_shanten.progress,
        three_shanten,
        &stable_order_fallback.metrics,
    )
}

/// production の1向聴 StableOrder fallback。
///
/// production horizon の comparator が使った入力 (合法候補・前方集計値・各 supplemental metric)
/// をそのまま渡し、winner と StableOrder の手前までの全既存軸で完全同値な cohort
/// ([`iishanten_stable_order_fallback_cohort`]) が2件以上ある場合だけ、その cohort の候補を
/// [`SelfTsumoHorizon::UNTIL_RYUKYOKU`] で評価する。cohort が空の局面 (既存軸で決着した・winner
/// が1向聴でない・2向聴 selection が決めた) では追加の探索を一切行わない。
///
/// 評価は production と同じ候補1件の前方評価 ([`forward_metrics_for_candidate`])・同じ
/// [`production_lookahead_inputs`]・同じ continuation 設定と候補単位の並列化
/// ([`parallel_candidate_forward_metrics`]) を通り、変えるのは context の horizon だけ。lookahead
/// 入力は horizon ごとに作り直すので、horizon で値が変わる探索内 memo を production horizon の
/// 評価と共有しない。
///
/// configured horizon がすでに流局までの semantics ([`SelfTsumoHorizon::is_until_ryukyoku`]) の
/// 場合は、`late_min_future_draws` に依らず同じ値で比べ直すだけになるので評価しない。
#[allow(clippy::too_many_arguments)]
fn iishanten_stable_order_fallback(
    context: &GameContext,
    legal: &LegalDiscardEvaluations,
    forward_metrics: &[ForwardMetrics],
    current_tenpai: &[CurrentTenpaiCandidateEvaluation],
    two_shanten: &TwoShantenProductionSelection,
    three_shanten: &[ThreeShantenMetrics],
    continuation: IishantenContinuationSettings,
    timing: &mut NormalDiscardPhaseTimer,
) -> IishantenStableOrderFallback {
    if two_shanten.selected.is_some() || context.self_tsumo_horizon().is_until_ryukyoku() {
        return IishantenStableOrderFallback::default();
    }
    let cohort = iishanten_stable_order_fallback_cohort(
        &legal.evaluations,
        forward_metrics,
        &current_tenpai_metrics(context, current_tenpai),
        &two_shanten.progress,
        three_shanten,
    );
    if cohort.is_empty() {
        return IishantenStableOrderFallback::default();
    }

    timing.enter(NormalDiscardPhase::IishantenStableOrderFallback);
    let until_ryukyoku = context
        .clone()
        .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
    let metrics = match parallel_forward_workers(&legal.evaluations, continuation) {
        Some(workers) => {
            parallel_candidate_forward_metrics(
                &until_ryukyoku,
                &legal.tiles,
                &legal.evaluations,
                &cohort,
                continuation,
                workers,
                &mut ForwardMetricsPhaseTimer::disabled(),
            )
            .metrics
        }
        None => {
            let valuator = ProductionProspectiveValuator::new(&until_ryukyoku);
            let inputs = production_lookahead_inputs(
                &until_ryukyoku,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
                &legal.evaluations,
                continuation,
            );
            let mut metrics = vec![ForwardMetrics::default(); legal.evaluations.len()];
            for &index in &cohort {
                metrics[index] = forward_metrics_for_candidate(&inputs, &legal.evaluations[index]);
            }
            metrics
        }
    };
    timing.record_iishanten_stable_order_fallback_candidates(cohort.len());
    timing.enter(NormalDiscardPhase::SelectionFinalize);

    let mut fallback = vec![IishantenStableOrderFallbackMetrics::default(); metrics.len()];
    for &index in &cohort {
        fallback[index].until_ryukyoku_expected_self_tsumo_value =
            metrics[index].expected_self_tsumo_value;
    }
    IishantenStableOrderFallback {
        metrics: fallback,
        candidates: cohort.len(),
    }
}

/// 最善向聴が現在聴牌で、競合する合法候補が複数ある場合だけ既存 wait / offense evaluator を
/// 各候補へ適用する。1向聴・2向聴以上・聴牌候補1件の production behavior と計算量は変えない。
///
/// 恒常フリテンが全候補で確定し、全候補の base offense mode がリーチの cohort についてだけ、
/// 続けて既存の1候補継続評価を通した timing 込みの self-tsumo value も求める
/// ([`attach_current_tenpai_continuation`])。それ以外の cohort では継続評価を構築しないので、
/// 従来の計算量のまま変わらない。
fn current_tenpai_candidate_evaluations(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    legal_actions: &[LegalAction],
) -> CurrentTenpaiCandidateEvaluations {
    current_tenpai_candidate_evaluations_with_continuation(
        context,
        tiles,
        evaluations,
        legal_actions,
        None,
    )
}

/// 2手先継続診断を構築済みの経路のための現在聴牌候補評価。
///
/// `tenpai_continuation` を渡した場合、継続 timing の材料は構築済みの全候補継続診断から取り出す
/// だけで、同じ候補の2手先評価を選択用にもう一度走らせない。渡さない場合は選択専用経路と同じく
/// 対象候補についてだけ既存の1候補継続 helper を通す。どちらの経路も対象の決め方も timing policy
/// も同じで、選択結果は診断の有無で変わらない。
fn current_tenpai_candidate_evaluations_with_continuation(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    legal_actions: &[LegalAction],
    tenpai_continuation: Option<&TenpaiContinuationDiagnostic>,
) -> CurrentTenpaiCandidateEvaluations {
    let mut candidates =
        base_current_tenpai_candidate_evaluations(context, tiles, evaluations, legal_actions);
    attach_current_tenpai_continuation(
        context,
        evaluations,
        &mut candidates,
        legal_actions
            .iter()
            .any(|action| matches!(action, LegalAction::Reach)),
        match tenpai_continuation {
            Some(continuation) => CurrentTenpaiContinuationSource::Diagnostic(continuation),
            None => CurrentTenpaiContinuationSource::Candidate(context),
        },
    );
    candidates
}

// 現在聴牌候補ごとの既存 wait / offense / self-tsumo 評価。継続 timing はまだ持たない。
fn base_current_tenpai_candidate_evaluations(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    legal_actions: &[LegalAction],
) -> CurrentTenpaiCandidateEvaluations {
    let best_shanten = evaluations
        .iter()
        .map(DiscardEvaluation::min_shanten_after_discard)
        .min();
    let target_count = evaluations
        .iter()
        .filter(|evaluation| evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
        .count();
    if best_shanten != Some(TENPAI_SHANTEN) || target_count <= 1 {
        return vec![CurrentTenpaiCandidateEvaluation::default(); evaluations.len()];
    }

    // 現在聴牌候補も1向聴の既存 self-tsumo 軸と同じ exact facts を使う。ここでは候補選択前の
    // base Reach / Damaten mode だけを使い、選択済み候補に対する Reach timing は評価しない。
    let valuator = ProductionProspectiveValuator::new(context);
    let self_tsumo_facts =
        lookahead_inputs(context, tiles, &valuator, LookaheadDiagnosticScope::None)
            .self_tsumo_facts();

    evaluations
        .iter()
        .map(|evaluation| {
            if evaluation.min_shanten_after_discard() != TENPAI_SHANTEN {
                return CurrentTenpaiCandidateEvaluation::default();
            }
            let wait = selected_discard_tenpai_wait_availability(context, evaluation);
            let hands = wait
                .as_ref()
                .and_then(|wait| tenpai_completed_hands_after_discard(context, evaluation, wait));
            let offense = wait.as_ref().map(|wait| {
                evaluate_tenpai_offense_with_hands(context, wait, legal_actions, hands.as_ref())
            });
            // 期待支払いとツモ和了確率は同じ terminal tenpai から一度に求め、点数計算も待ちも
            // 二重に評価しない。
            let self_tsumo = offense
                .as_ref()
                .zip(self_tsumo_facts)
                .and_then(|(offense, facts)| {
                    let hands = hands.as_ref()?;
                    let terminal = evaluate_tenpai_tsumo(
                        context,
                        hands,
                        TenpaiScoringMode::current(context, offense.offense.mode),
                    )
                    .value?;
                    Some((
                        terminal.expected_payment(facts.unknown_tiles, facts.own_future_draws),
                        tsumo_hit_probability(
                            facts.unknown_tiles,
                            terminal.winning_remaining,
                            facts.own_future_draws,
                        ),
                    ))
                });
            let base_selects_reach =
                base_policy_selects_reach(context, wait.as_ref(), hands.as_ref(), offense.as_ref());

            CurrentTenpaiCandidateEvaluation {
                wait,
                offense,
                expected_self_tsumo_value: self_tsumo.map(|(value, _)| value),
                self_tsumo_hit_probability: self_tsumo.map(|(_, probability)| probability),
                continuation_timing: None,
                base_selects_reach,
            }
        })
        .collect()
}

/// 継続 self-tsumo 比較の取得元。
///
/// どちらも同じ [`TenpaiSelfTsumoComparison`] を返し、対象の決め方も timing policy も共有する。
/// 継続の探索・将来打点・待ち・scoring はどちらの経路でも既存基盤そのままで、比較のために評価を
/// 追加しない。
enum CurrentTenpaiContinuationSource<'a> {
    /// 選択専用経路。対象候補についてだけ既存の1候補継続 helper を通す。
    Candidate(&'a GameContext),
    /// 2手先継続診断を構築済みの経路。全候補分の既存診断からそのまま取り出す。
    Diagnostic(&'a TenpaiContinuationDiagnostic),
}

impl CurrentTenpaiContinuationSource<'_> {
    fn self_tsumo(
        &self,
        evaluation: &DiscardEvaluation,
        reach_legal: bool,
    ) -> Option<TenpaiSelfTsumoComparison> {
        match self {
            Self::Candidate(context) => {
                tenpai_candidate_self_tsumo_comparison(context, evaluation, reach_legal)
            }
            Self::Diagnostic(continuation) => continuation
                .candidate(evaluation.discard)
                .map(|candidate| candidate.self_tsumo),
        }
    }
}

/// 恒常フリテン確定 cohort の候補について、既存 Reach timing policy を適用した結果を付ける。
///
/// 対象は「cohort が AllPermanentFuriten かつ cohort の全候補の base offense mode がリーチ」の
/// 候補だけで、cohort 判定は打牌選択と同じ [`current_tenpai_continuation_targets`] が source of
/// truth。さらに既存 [`evaluates_reach_timing`] の適用条件も満たす候補に限ることで、選択済み
/// 候補へ後段で適用される production の Reach timing と同じ意味の値になる。
///
/// 継続比較そのものは `source` が持つ既存評価で、この経路は探索も打点計算も待ち計算も持たない。
/// timing は取得元に依らず既存 [`decide_permanent_furiten_reach_timing`] だけが決める。対象外の
/// cohort では継続比較を1件も取得しない。
fn attach_current_tenpai_continuation(
    context: &GameContext,
    evaluations: &[DiscardEvaluation],
    candidates: &mut CurrentTenpaiCandidateEvaluations,
    reach_legal: bool,
    source: CurrentTenpaiContinuationSource,
) {
    // 残り自摸機会が確定しない局面では self-tsumo 確率模型の材料が揃わず、継続比較のどの値も
    // 確定しない。同じ材料から決まる cohort の expected self-tsumo value も確定しないので、
    // 評価しても必ず既存軸へ落ちる。exact fact だけで安く分かるので2手先評価の前に外す。
    if !reach_legal || own_future_draws(context).is_none() {
        return;
    }

    let metrics = current_tenpai_metrics(context, candidates);
    let base_reach = current_tenpai_base_reach(candidates);
    for (index, target) in current_tenpai_continuation_targets(evaluations, &metrics, &base_reach)
        .into_iter()
        .enumerate()
    {
        if !target {
            continue;
        }
        let candidate = &mut candidates[index];
        let evaluates_timing = candidate.wait.as_ref().is_some_and(|wait| {
            evaluates_reach_timing(wait.permanent_furiten(), wait.tsumo_remaining)
        });
        if !evaluates_timing {
            continue;
        }

        // ここへ来るのは合法手にリーチがあった経路だけ。リーチ可否は決め直さない。
        let comparison = source.self_tsumo(&evaluations[index], reach_legal);
        candidate.continuation_timing = Some(decide_permanent_furiten_reach_timing(
            comparison.and_then(|comparison| comparison.reach_now),
            comparison.and_then(|comparison| comparison.defer_forced_reach()),
        ));
    }
}

/// 現在聴牌候補1件について、実際の base Reach / Damaten policy がリーチを選ぶか。
///
/// offense mode ([`crate::reach_policy::decide_reach_reason`]) だけでなく、その前段の
/// categorical rule ([`selects_named_yakuman_damaten`]) も通した、リーチ判断と同じ結論。
///
/// 材料は候補評価が既に組み立てた待ちと完成手そのままで、この判定のために待ちも完成手も作り
/// 直さない。役満判定は「リーチを宣言しない場合のツモ」を見る既存 rule そのままなので Damaten
/// baseline で、期待支払い (base offense mode) とは baseline が違う。対象になるのは既存 rule の
/// 適用局面 ([`evaluates_named_yakuman_damaten`]) の base Reach 候補だけで、それ以外では役満
/// 判定そのものを走らせない。
fn base_policy_selects_reach(
    context: &GameContext,
    wait: Option<&TenpaiWaitAvailability>,
    hands: Option<&TenpaiCompletedHands>,
    offense: Option<&TenpaiOffenseEvaluation>,
) -> bool {
    if offense.map(|offense| offense.offense.mode) != Some(TenpaiOffenseMode::Reach) {
        return false;
    }
    let Some(wait) = wait else {
        return false;
    };

    // rule の対象局面でだけ役満判定を走らせる。対象外では点数計算そのものを行わない。
    let named_yakuman =
        evaluates_named_yakuman_damaten(wait.permanent_furiten(), wait.tsumo_remaining)
            .then(|| {
                hands.map(|hands| {
                    tenpai_tsumo_named_yakuman(context, hands, TenpaiScoringMode::Damaten)
                })
            })
            .flatten()
            .unwrap_or(NamedYakumanTsumo::NotEstablished);

    !selects_named_yakuman_damaten(
        wait.permanent_furiten(),
        wait.tsumo_remaining,
        named_yakuman.is_established(),
    )
}

// 候補ごとの「実際の base Reach / Damaten policy がリーチを選ぶか」。
//
// 判定そのものは候補評価が既存 rule で確定済みの値で、ここでリーチ・ダマを決め直さない。
fn current_tenpai_base_reach(evaluations: &[CurrentTenpaiCandidateEvaluation]) -> Vec<bool> {
    evaluations
        .iter()
        .map(|evaluation| evaluation.base_selects_reach)
        .collect()
}

fn current_tenpai_metrics(
    context: &GameContext,
    evaluations: &[CurrentTenpaiCandidateEvaluation],
) -> Vec<CurrentTenpaiMetrics> {
    let open_hand = context
        .own_melds()
        .is_some_and(|melds| !bot_logic::is_menzen(melds));
    evaluations
        .iter()
        .map(|evaluation| CurrentTenpaiMetrics {
            permanent_furiten: evaluation
                .wait
                .as_ref()
                .map(TenpaiWaitAvailability::permanent_furiten),
            offense_weighted_total: evaluation.offense.as_ref().and_then(|value| {
                value.offense.value.weighted_total().or_else(|| {
                    // 全生き待ちが役なしと確定した副露ダマ手は、現在待ちの比較上のみ0。
                    // 片和了・残枚数0・評価不能は従来どおり比較不能とし、押し引きの打点は変えない。
                    let damaten = value.damaten_value.as_ref()?;
                    (open_hand
                        && value.offense.mode == TenpaiOffenseMode::Damaten
                        && damaten.verdict == DamatenValueVerdict::NoYaku
                        && damaten
                            .winning_tile_values()
                            .all(|variant| variant.value == DamatenValue::NoYaku))
                    .then_some(0)
                })
            }),
            expected_self_tsumo_value: evaluation.expected_self_tsumo_value,
            self_tsumo_hit_probability: evaluation.self_tsumo_hit_probability,
            // 既存 timing policy が選んだ側の値そのもの。比較不能を 0 点で補わない。
            continuation_self_tsumo_value: evaluation
                .continuation_timing
                .as_ref()
                .and_then(ReachTimingDiagnostic::self_tsumo_value),
        })
        .collect()
}

/// 選んだ打牌1件について、押し引きが観測する1向聴の前方集計値を返す。
///
/// 選んだ打牌が1向聴でなければ `None`。2向聴以上の前方集計値は押し引きの判断にも診断にも
/// 使わないため、ここでは持ち回らない。
///
/// `selected` は選択が使った前方集計値。1向聴の前方比較を行った候補集合では最善候補にも必ず
/// 値が入っているので、その場合は再計算せずそのまま返す。前方比較が不要だった場合 (合法候補が
/// 1件など) だけ、選んだ1候補について既存の前方評価基盤 ([`bot_logic::forward_metrics_for_candidate`])
/// から求める。押し引き側で lookahead も打点集計も持たず、全候補分の詳細診断も構築しない。
fn selected_iishanten_forward_metrics(
    context: &GameContext,
    tiles: &[TileId],
    evaluation: &DiscardEvaluation,
    selected: ForwardMetrics,
) -> Option<ForwardMetrics> {
    if evaluation.min_shanten_after_discard() != IISHANTEN_SHANTEN {
        return None;
    }
    if selected.tenpai_wait.is_some() {
        return Some(selected);
    }

    let valuator = ProductionProspectiveValuator::new(context);
    // 前方比較が発火した経路と同じ1向聴 continuation の設定で評価する。選択が前方評価を必要と
    // したかどうかで、押し引きへ渡る値の意味が変わらないようにする。
    Some(forward_metrics_for_candidate(
        &with_production_iishanten_continuation(lookahead_inputs(
            context,
            tiles,
            &valuator,
            LookaheadDiagnosticScope::None,
        )),
        evaluation,
    ))
}

/// 選択結果を保持していない経路のための、選んだ打牌1件分の1向聴前方集計値。
///
/// 選択が使った値を持ち回れる経路 (`select_discard_action_with_evaluation` →
/// [`DiscardActionSelection::iishanten_forward_metrics`]) はそちらを再利用し、この入口は使わない。
/// `GameContext` と打牌評価だけから押し引き入力を組み立てる経路
/// (`push_pull_inputs_from_context`) 専用で、選んだ1候補についてだけ求める。
///
/// `evaluation` は同じ `context` の手牌から求めた評価であること。
pub(crate) fn selected_iishanten_forward_metrics_from_context(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
) -> Option<ForwardMetrics> {
    let tiles: Vec<_> = context
        .hand_tiles()
        .iter()
        .copied()
        .chain(context.drawn_tile())
        .collect();

    selected_iishanten_forward_metrics(context, &tiles, evaluation, ForwardMetrics::default())
}

/// 1向聴 Push/Fold の固定 threshold と比較する、選択済み打牌1件の ExpectedSelfTsumoValue
/// [[`bot_logic::SELF_TSUMO_VALUE_SCALE`]]。
///
/// 打牌候補は configured horizon ([`GameContext::self_tsumo_horizon`]) の通常打牌選択で決まるが、
/// その候補を固定 threshold と比較する scalar は horizon に依存しない尺度を保つため、
/// [`SelfTsumoHorizon::UNTIL_RYUKYOKU`] で評価する。選択の値 (`selection_metrics`) は configured
/// horizon の値なので、configured horizon がすでに `UNTIL_RYUKYOKU` の場合だけそのまま使い、
/// それ以外は選んだ1候補だけを同じ前方評価基盤で評価し直す。全候補を評価し直さない。
///
/// 選んだ打牌が1向聴でない場合と、残り山が unknown などで値を確定できない場合は `None`。
pub(crate) fn push_pull_iishanten_expected_self_tsumo_value(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
    selection_metrics: Option<ForwardMetrics>,
) -> Option<u64> {
    if evaluation.min_shanten_after_discard() != IISHANTEN_SHANTEN {
        return None;
    }
    if context.self_tsumo_horizon() == SelfTsumoHorizon::UNTIL_RYUKYOKU
        && let Some(metrics) = selection_metrics
    {
        return metrics.expected_self_tsumo_value;
    }

    let until_ryukyoku = context
        .clone()
        .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
    selected_iishanten_forward_metrics_from_context(&until_ryukyoku, evaluation)?
        .expected_self_tsumo_value
}

// 最善向聴を維持する複数候補について、打牌選択用の前方集計値を求める。
//
// 対象の絞り込み (最善向聴数が1以上 かつ それを維持する候補が複数) は bot-logic 側の入口が
// 行うため、テンパイ・候補1件では前方探索が走らない。現在打牌後の受け入れは既存評価
// (evaluations) が持つ値をそのまま入力にするため、現在の1手評価を再計算しない。
// 物理牌・副露済み面子数・visible tiles・ドラ表示牌・場風・自風は本番評価と同じ値を渡す。
// GameContext 自体は渡さず、bot-logic が必要とする値と将来打点の評価器だけを渡す。
#[cfg(test)]
fn selection_forward_metrics(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
) -> SelectionForwardMetrics {
    selection_forward_metrics_instrumented(
        context,
        tiles,
        evaluations,
        &mut ForwardMetricsPhaseTimer::disabled(),
    )
}

// `selection_forward_metrics()` と同じ集計を、内部処理別の optional な計測付きで行う。
//
// `timing` は無効な場合に何もせず、有効な場合も通った区切りの経過時間をその場で計上するだけ。
// 枝の探索も集計も1回ずつのままで、計測のために前方評価を再実行しない。集計結果は計測の有無で
// 変わらない。
#[cfg(test)]
fn selection_forward_metrics_instrumented(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    timing: &mut ForwardMetricsPhaseTimer,
) -> SelectionForwardMetrics {
    let valuator = ProductionProspectiveValuator::new(context);
    forward_metrics_instrumented(
        &lookahead_inputs(context, tiles, &valuator, LookaheadDiagnosticScope::None),
        evaluations,
        timing,
    )
}

// 通常打牌 selection が使う前方集計値と2向聴 EV を同じ LookaheadInputs から求める。
// 2向聴は ForwardTargets 全候補の Progress を1回ずつ評価し、ドラ差 gate を通った
// provisional 上位2候補だけ SameShanten 寄与を追加する。
fn production_selection_metrics_instrumented(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    scope: IishantenContinuationScope,
    continuation: IishantenContinuationSettings,
    timing: &mut NormalDiscardPhaseTimer,
) -> ProductionSelectionMetrics {
    let valuator = ProductionProspectiveValuator::new(context);
    let inputs = production_lookahead_inputs(
        context,
        tiles,
        &valuator,
        LookaheadDiagnosticScope::None,
        evaluations,
        continuation,
    );
    // 候補単位の実測を残すのは production が深い1向聴評価を行う局面だけ。判断は既存の1手評価が
    // 持つ最善向聴数そのままで、候補の絞り込みも評価の分け方もここでは作り直さない。
    let mut forward_timing = timing
        .forward_metrics_timer()
        .measuring_candidates(best_shanten_after_discard(evaluations) == Some(IISHANTEN_SHANTEN));
    let forward = match parallel_forward_workers(evaluations, continuation) {
        None => ParallelForwardMetrics::sequential(forward_metrics_instrumented(
            &inputs,
            evaluations,
            &mut forward_timing,
        )),
        Some(workers) => parallel_forward_metrics(
            context,
            tiles,
            evaluations,
            continuation,
            workers,
            &inputs,
            &mut forward_timing,
        ),
    };
    timing.record_iishanten_forward_candidates(forward_timing.take_candidates());
    timing.record_forward_metrics_phases(forward_timing.finish());
    let ParallelForwardMetrics {
        metrics: forward,
        search: forward_search,
        memo: forward_memo,
        workers: forward_workers,
    } = forward;

    let two_shanten = if has_competing_two_shanten_targets(evaluations, &forward) {
        timing.enter(NormalDiscardPhase::TwoShantenSelfTsumo);
        let mut two_shanten_timing = timing.two_shanten_self_tsumo_timer();
        let run = production_two_shanten_selection(
            context,
            tiles,
            &inputs,
            evaluations,
            &forward,
            continuation,
            &mut two_shanten_timing,
        );
        timing.record_two_shanten_self_tsumo_candidates(two_shanten_timing.finish());
        run
    } else {
        TwoShantenProductionRun::sequential(TwoShantenProductionSelection::default())
    };
    // 対象局面だけ phase を開くため、3向聴対象外では専用 phase が 0 のままになる。
    let three_shanten = if has_competing_three_shanten_targets(evaluations, &forward) {
        timing.enter(NormalDiscardPhase::ThreeShantenSelfTsumo);
        three_shanten_progress_metrics_with_continuation_scope(
            &inputs,
            evaluations,
            &forward,
            scope,
        )
    } else {
        Vec::new()
    };
    // 逐次評価では worker 側の計上が既定値、並列評価では前方評価分が `inputs` に載らないため、
    // どちらの経路でも同じ足し合わせで探索規模と memo 利用数が揃う。
    ProductionSelectionMetrics {
        forward,
        three_shanten,
        search: merged_search_stats(
            merged_search_stats(inputs.three_shanten_search_stats(), forward_search),
            two_shanten.search,
        ),
        memo: merged_memo_stats(
            merged_memo_stats(inputs.search_state_memo_stats(), forward_memo),
            two_shanten.memo,
        ),
        forward_workers,
        two_shanten_full_workers: two_shanten.workers,
        two_shanten: two_shanten.selection,
    }
}

fn production_selection_metrics(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
) -> ProductionSelectionMetrics {
    production_selection_metrics_instrumented(
        context,
        tiles,
        evaluations,
        PRODUCTION_THREE_SHANTEN_CONTINUATION,
        production_iishanten_continuation_settings(),
        &mut NormalDiscardPhaseTimer::disabled(),
    )
}

/// 深く評価する候補を候補単位で分けて評価した結果。
///
/// 候補ごとの前方評価は互いに独立した純関数なので、どの候補をどの thread が評価しても
/// `metrics` は逐次評価と同じ値・同じ順序になる。`search` / `memo` だけが、探索基盤を候補間で
/// 共有できなくなった分を映す。
struct ParallelForwardMetrics {
    metrics: SelectionForwardMetrics,
    search: ThreeShantenSearchStats,
    memo: SearchStateMemoStats,
    workers: usize,
}

impl ParallelForwardMetrics {
    // 逐次評価の結果。探索基盤は呼び出し側の `inputs` そのものなので、計上はそちらが持つ。
    fn sequential(metrics: SelectionForwardMetrics) -> Self {
        Self {
            metrics,
            search: ThreeShantenSearchStats::default(),
            memo: SearchStateMemoStats::default(),
            workers: 1,
        }
    }
}

/// 深い前方評価の対象になった候補を、候補単位で複数 thread に分けて評価する。
///
/// この入口へ来るのは最善向聴数が1向聴の局面だけで、その判断は [`parallel_forward_workers`]
/// が持つ。
///
/// 分けるのは「どの候補をどの thread が評価するか」だけで、対象候補の絞り込み
/// ([`forward_target_mask`]) も候補1件の評価 ([`forward_metrics_for_candidate`]) も
/// production と同じ helper をそのまま通る。候補1件の前方集計値はその候補の打牌評価と探索設定
/// だけで決まる純関数なので、評価の順も、どの thread が評価したかも値を変えない。結果は候補
/// index へ書き戻すため、thread の終了順にも依らない。
///
/// worker はそれぞれ自分の評価器と探索基盤を持つ。`LookaheadInputs` の memo は `Rc<RefCell<_>>`
/// で thread をまたげず、向聴・受け入れ・一向聴形の memo も thread ごとなので、候補間で暖まって
/// いた memo は worker の数だけ作り直しになる。値は変わらず、総仕事量だけが増える。
///
/// 深く評価する候補が1件以下の局面では分けずに、呼び出し側の `sequential` でそのまま評価する。
/// 前方評価そのものが不要な候補集合の判断を、この入口で作り直さないため。
fn parallel_forward_metrics(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    continuation: IishantenContinuationSettings,
    workers: NonZeroUsize,
    sequential: &LookaheadInputs<'_>,
    timing: &mut ForwardMetricsPhaseTimer,
) -> ParallelForwardMetrics {
    let targets: Vec<usize> = forward_target_mask(evaluations)
        .into_iter()
        .enumerate()
        .filter_map(|(index, target)| target.then_some(index))
        .collect();
    if targets.len() < 2 {
        return ParallelForwardMetrics::sequential(forward_metrics_instrumented(
            sequential,
            evaluations,
            timing,
        ));
    }
    parallel_candidate_forward_metrics(
        context,
        tiles,
        evaluations,
        &targets,
        continuation,
        workers,
        timing,
    )
}

/// 指定した候補だけを候補単位で複数 thread に分けて前方評価する。
///
/// 対象候補の決め方は呼び出し側が持つ。production の1向聴前方評価は [`forward_target_mask`] の
/// cohort を、1向聴 StableOrder fallback は完全同値 cohort を渡す。候補1件の評価も worker ごとの
/// 探索基盤も同じ helper を通り、対象外の候補は [`ForwardMetrics::default`] のまま返す。
fn parallel_candidate_forward_metrics(
    context: &GameContext,
    tiles: &[TileId],
    evaluations: &[DiscardEvaluation],
    targets: &[usize],
    continuation: IishantenContinuationSettings,
    workers: NonZeroUsize,
    timing: &mut ForwardMetricsPhaseTimer,
) -> ParallelForwardMetrics {
    // 空回りする worker を作らないよう、thread 数は深く評価する候補数を超えない。
    let worker_count = workers.get().min(targets.len());
    // 計測しない run は worker 側でも `Instant` を取らない。
    let measures = timing.measures_candidates();
    // 候補ごとに評価コストが大きく違うため、静的に分けず、空いた worker が次の候補を取る。
    let next = AtomicUsize::new(0);
    let evaluated: Vec<WorkerForwardMetrics> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..worker_count)
            .map(|_| {
                let next = &next;
                scope.spawn(move || {
                    let valuator = ProductionProspectiveValuator::new(context);
                    let inputs = production_lookahead_inputs(
                        context,
                        tiles,
                        &valuator,
                        LookaheadDiagnosticScope::None,
                        evaluations,
                        continuation,
                    );
                    let mut metrics = Vec::new();
                    let mut elapsed = Vec::new();
                    while let Some(&index) = targets.get(next.fetch_add(1, Ordering::Relaxed)) {
                        // 計測しない run は production の候補評価をそのまま通す。時計も候補の
                        // 計測器も観測器も作らないので、通常の打牌選択は計測を入れる前と同じ
                        // helper を同じだけ通る。
                        if !measures {
                            metrics.push((
                                index,
                                forward_metrics_for_candidate(&inputs, &evaluations[index]),
                            ));
                            continue;
                        }

                        // 候補1件の実測は、その候補を評価していた worker がその場で計る。
                        let started = Instant::now();
                        let mut candidate_timing = ForwardMetricsPhaseTimer::armed();
                        metrics.push((
                            index,
                            forward_metrics_for_candidate_instrumented(
                                &inputs,
                                &evaluations[index],
                                &mut candidate_timing,
                            ),
                        ));
                        // 内訳を閉じてから候補全体を閉じる。逆順では内訳が候補の実測を超え得る。
                        let phases = candidate_timing.finish();
                        elapsed.push((
                            index,
                            IishantenForwardCandidateDuration {
                                discard: evaluations[index].discard,
                                elapsed: started.elapsed(),
                                phases,
                            },
                        ));
                    }
                    WorkerForwardMetrics {
                        metrics,
                        elapsed,
                        search: inputs.three_shanten_search_stats(),
                        memo: inputs.search_state_memo_stats(),
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("候補評価 thread は panic しない"))
            .collect()
    });

    let mut collected = ParallelForwardMetrics {
        metrics: vec![ForwardMetrics::default(); evaluations.len()],
        search: ThreeShantenSearchStats::default(),
        memo: SearchStateMemoStats::default(),
        workers: worker_count,
    };
    let mut elapsed = Vec::new();
    for worker in evaluated {
        for (index, metrics) in worker.metrics {
            collected.metrics[index] = metrics;
        }
        elapsed.extend(worker.elapsed);
        collected.search = merged_search_stats(collected.search, worker.search);
        collected.memo = merged_memo_stats(collected.memo, worker.memo);
    }
    // 実測は thread の終了順ではなく、逐次評価と同じ候補 index 順で反映する。
    elapsed.sort_by_key(|&(index, _)| index);
    for (_, candidate) in elapsed {
        timing.record_candidate(candidate);
    }
    collected
}

// worker 1つ分の結果。候補 index を持ったまま返し、書き戻す側が既存の候補順へ戻す。
struct WorkerForwardMetrics {
    metrics: Vec<(usize, ForwardMetrics)>,
    /// この worker が評価した候補の実測。計測しない run では空。
    elapsed: Vec<(usize, IishantenForwardCandidateDuration)>,
    search: ThreeShantenSearchStats,
    memo: SearchStateMemoStats,
}

// 探索規模の足し合わせ。field を分解して受けるため、計上が増えたら足し忘れが compile error になる。
fn merged_search_stats(
    left: ThreeShantenSearchStats,
    right: ThreeShantenSearchStats,
) -> ThreeShantenSearchStats {
    let ThreeShantenSearchStats {
        three_to_two_variants,
        two_to_one_variants,
        iishanten_progress_variants,
        iishanten_same_shanten_variants,
        iishanten_downstream_variants,
        draw_variants,
        base_evaluation_calls,
        base_evaluation_misses,
        structural_evaluation_misses,
        same_shanten_enumerations,
        terminal_scorings,
    } = right;
    ThreeShantenSearchStats {
        three_to_two_variants: left.three_to_two_variants + three_to_two_variants,
        two_to_one_variants: left.two_to_one_variants + two_to_one_variants,
        iishanten_progress_variants: left.iishanten_progress_variants + iishanten_progress_variants,
        iishanten_same_shanten_variants: left.iishanten_same_shanten_variants
            + iishanten_same_shanten_variants,
        iishanten_downstream_variants: left.iishanten_downstream_variants
            + iishanten_downstream_variants,
        draw_variants: left.draw_variants + draw_variants,
        base_evaluation_calls: left.base_evaluation_calls + base_evaluation_calls,
        base_evaluation_misses: left.base_evaluation_misses + base_evaluation_misses,
        structural_evaluation_misses: left.structural_evaluation_misses
            + structural_evaluation_misses,
        same_shanten_enumerations: left.same_shanten_enumerations + same_shanten_enumerations,
        terminal_scorings: left.terminal_scorings + terminal_scorings,
    }
}

// 同一 state memo の利用数の足し合わせ。分解して受ける理由は探索規模と同じ。
fn merged_memo_stats(
    left: SearchStateMemoStats,
    right: SearchStateMemoStats,
) -> SearchStateMemoStats {
    let SearchStateMemoStats {
        two_shanten_hits,
        two_shanten_misses,
        iishanten_hits,
        iishanten_misses,
        next_discard_hits,
        next_discard_misses,
        same_shanten_next_discard_hits,
        same_shanten_next_discard_misses,
    } = right;
    SearchStateMemoStats {
        two_shanten_hits: left.two_shanten_hits + two_shanten_hits,
        two_shanten_misses: left.two_shanten_misses + two_shanten_misses,
        iishanten_hits: left.iishanten_hits + iishanten_hits,
        iishanten_misses: left.iishanten_misses + iishanten_misses,
        next_discard_hits: left.next_discard_hits + next_discard_hits,
        next_discard_misses: left.next_discard_misses + next_discard_misses,
        same_shanten_next_discard_hits: left.same_shanten_next_discard_hits
            + same_shanten_next_discard_hits,
        same_shanten_next_discard_misses: left.same_shanten_next_discard_misses
            + same_shanten_next_discard_misses,
    }
}

fn production_two_shanten_selection(
    context: &GameContext,
    tiles: &[TileId],
    inputs: &LookaheadInputs<'_>,
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    continuation: IishantenContinuationSettings,
    observer: &mut impl TwoShantenFullSelfTsumoObserver,
) -> TwoShantenProductionRun {
    if !has_competing_two_shanten_targets(evaluations, forward_metrics) {
        return TwoShantenProductionRun::sequential(TwoShantenProductionSelection::default());
    }

    let progress_diagnostic = diagnose_two_shanten_progress_self_tsumo_instrumented(
        inputs,
        evaluations,
        TwoShantenSelfTsumoScope::ForwardTargets,
        observer,
    );
    let progress = resolve_two_shanten_expected_self_tsumo_value_axis(
        evaluations,
        &two_shanten_metrics_from_progress_diagnostic(evaluations, &progress_diagnostic),
    );
    let Some(indices) = progress_top_two(evaluations, forward_metrics, &progress) else {
        return TwoShantenProductionRun::sequential(TwoShantenProductionSelection {
            progress,
            #[cfg(test)]
            progress_diagnostic,
            ..TwoShantenProductionSelection::default()
        });
    };

    let mut selected = indices[0];
    let progress_values = indices.map(|index| progress[index].expected_self_tsumo_value);
    let discarded_dora_counts = indices.map(|index| evaluations[index].discarded_dora_count);
    let (full_pair, full) = if two_shanten_full_gate(progress_values, discarded_dora_counts) {
        let [Some(first), Some(second)] = progress_values else {
            unreachable!("the full gate requires two known progress values")
        };
        let full = two_shanten_full_pair_metrics(
            context,
            tiles,
            inputs,
            evaluations,
            continuation,
            [(indices[0], first), (indices[1], second)],
            observer,
        );

        let pair_evaluations = indices.map(|index| evaluations[index].clone());
        let pair_forward_metrics =
            indices.map(|index| forward_metrics.get(index).copied().unwrap_or_default());
        if let Some(pair_selected) = best_discard_selection_index_with_two_shanten_metrics(
            &pair_evaluations,
            &pair_forward_metrics,
            &[],
            &full.metrics,
        ) {
            selected = indices[pair_selected];
        }
        (
            Some(TwoShantenFullPair {
                indices,
                metrics: full.metrics,
            }),
            full,
        )
    } else {
        (None, TwoShantenFullPairMetrics::default())
    };

    TwoShantenProductionRun {
        selection: TwoShantenProductionSelection {
            progress,
            full_pair,
            selected: Some(selected),
            #[cfg(test)]
            progress_diagnostic,
        },
        search: full.search,
        memo: full.memo,
        workers: full.workers,
    }
}

/// ドラ差 gate を通った provisional 上位2候補の Full 追加評価。
///
/// 分けるのは「どちらの候補をどの thread が評価するか」だけで、対象の2候補も、候補1件の評価
/// ([`two_shanten_expected_self_tsumo_value_for_candidate_from_progress`]) も、渡す Progress
/// 寄与も production と同じ helper をそのまま通る。候補1件の Full 値はその候補の打牌評価と探索
/// 設定と Progress 寄与だけで決まる純関数なので、評価の順も、どの thread が評価したかも値を
/// 変えない。結果は pair index へ書き戻すため、thread の終了順にも依らない。
fn two_shanten_full_pair_metrics(
    context: &GameContext,
    tiles: &[TileId],
    sequential: &LookaheadInputs<'_>,
    evaluations: &[DiscardEvaluation],
    continuation: IishantenContinuationSettings,
    pair: [(usize, u64); TWO_SHANTEN_FULL_PAIR_LEN],
    observer: &mut impl TwoShantenFullSelfTsumoObserver,
) -> TwoShantenFullPairMetrics {
    let Some(workers) = continuation
        .two_shanten_full_workers
        .filter(|workers| workers.get() > 1)
    else {
        let mut metrics = [TwoShantenMetrics::default(); TWO_SHANTEN_FULL_PAIR_LEN];
        for (pair_index, (evaluation_index, progress_value)) in pair.into_iter().enumerate() {
            observer.enter_candidate(evaluations[evaluation_index].discard);
            metrics[pair_index].expected_self_tsumo_value =
                two_shanten_expected_self_tsumo_value_for_candidate_from_progress(
                    sequential,
                    &evaluations[evaluation_index],
                    progress_value,
                );
        }
        return TwoShantenFullPairMetrics {
            metrics,
            ..TwoShantenFullPairMetrics::default()
        };
    };

    // 対象は常にこの2候補だけなので、thread も2を超えない。
    let worker_count = workers.get().min(pair.len());
    // 計測しない run は worker 側でも `Instant` を取らない。
    let measures = observer.measures_candidates();
    // Progress の最後の候補の区切りは、worker を起こす前にここで閉じる。
    observer.close_candidate();
    let next = AtomicUsize::new(0);
    let evaluated: Vec<WorkerTwoShantenFullMetrics> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..worker_count)
            .map(|_| {
                let next = &next;
                let pair = pair.as_slice();
                scope.spawn(move || {
                    let valuator = ProductionProspectiveValuator::new(context);
                    let inputs = production_lookahead_inputs(
                        context,
                        tiles,
                        &valuator,
                        LookaheadDiagnosticScope::None,
                        evaluations,
                        continuation,
                    );
                    let mut metrics = Vec::new();
                    while let Some(&(evaluation_index, progress_value)) =
                        pair.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        let started = measures.then(Instant::now);
                        let value =
                            two_shanten_expected_self_tsumo_value_for_candidate_from_progress(
                                &inputs,
                                &evaluations[evaluation_index],
                                progress_value,
                            );
                        metrics.push(TwoShantenFullCandidateMetrics {
                            evaluation_index,
                            value,
                            elapsed: started.map(|started| started.elapsed()),
                        });
                    }
                    WorkerTwoShantenFullMetrics {
                        metrics,
                        search: inputs.three_shanten_search_stats(),
                        memo: inputs.search_state_memo_stats(),
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .expect("2向聴 Full 評価 thread は panic しない")
            })
            .collect()
    });

    let mut collected = TwoShantenFullPairMetrics {
        workers: worker_count,
        ..TwoShantenFullPairMetrics::default()
    };
    let mut elapsed = [None; TWO_SHANTEN_FULL_PAIR_LEN];
    for worker in evaluated {
        for candidate in worker.metrics {
            let pair_index = pair
                .iter()
                .position(|&(evaluation_index, _)| evaluation_index == candidate.evaluation_index)
                .expect("worker は pair の候補だけを評価する");
            collected.metrics[pair_index].expected_self_tsumo_value = candidate.value;
            elapsed[pair_index] = candidate.elapsed;
        }
        collected.search = merged_search_stats(collected.search, worker.search);
        collected.memo = merged_memo_stats(collected.memo, worker.memo);
    }
    // 実測は thread の終了順ではなく、逐次評価と同じ候補 index 順で反映する。
    for (pair_index, elapsed) in elapsed.into_iter().enumerate() {
        if let Some(elapsed) = elapsed {
            observer.record_candidate(evaluations[pair[pair_index].0].discard, elapsed);
        }
    }
    collected
}

/// production の3向聴軸が使う1向聴 continuation。3向聴起点では 3→2 / 2→1 と同じく
/// Progress だけを追う。
///
/// 1向聴を直接評価する `ExpectedSelfTsumoValue` と2向聴の評価はこの定数を通らず、
/// 従来どおり SameShanten も追う。
const PRODUCTION_THREE_SHANTEN_CONTINUATION: IishantenContinuationScope =
    IishantenContinuationScope::ProgressOnly;

/// production の3向聴 Progress-only 軸。ForwardTargets cohort の候補だけを評価する。
///
/// 値は診断と同じ [`three_shanten_progress_only_self_tsumo_value_for_candidate`] そのもので、
/// production 用の別評価も別探索も持たない。候補ごとに探索基盤を作らず、forward metrics と
/// 同じ base 評価 memo を共有した1本の `LookaheadInputs` と1つの progress memo を全候補で
/// 使い回す。比較そのものは既存 comparator が行うため、ここでは順位も threshold も持たない。
fn production_three_shanten_progress_metrics(
    inputs: &LookaheadInputs<'_>,
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
) -> Vec<ThreeShantenMetrics> {
    three_shanten_progress_metrics_with_continuation_scope(
        inputs,
        evaluations,
        forward_metrics,
        PRODUCTION_THREE_SHANTEN_CONTINUATION,
    )
}

/// 3向聴 Progress 軸を、指定した1向聴 continuation scope の evaluator で評価する。
///
/// 対象候補の絞り込みと起点の比較は production と同じ。1向聴で追う枝と2→1後の
/// 完全同値候補の扱いが scope で変わる。
/// `ProgressOnly` は production と同じ値になり、`ProgressAndSameShanten` は比較用。
fn three_shanten_progress_metrics_with_continuation_scope(
    inputs: &LookaheadInputs<'_>,
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    scope: IishantenContinuationScope,
) -> Vec<ThreeShantenMetrics> {
    if !has_competing_three_shanten_targets(evaluations, forward_metrics) {
        return Vec::new();
    }

    let value_for_candidate = three_shanten_value_for_candidate(scope);
    evaluations
        .iter()
        .enumerate()
        .map(|(index, evaluation)| ThreeShantenMetrics {
            progress_self_tsumo_value: forward_metrics
                .get(index)
                .is_some_and(|metric| metric.next_acceptance.is_some())
                .then(|| value_for_candidate(inputs, evaluation))
                .flatten(),
        })
        .collect()
}

/// 指定した1向聴 continuation scope の3向聴 evaluator。値の意味が違うため、同じ入口へ
/// まとめず scope ごとに別の evaluator を返す。
pub(crate) fn three_shanten_value_for_candidate(
    scope: IishantenContinuationScope,
) -> fn(&LookaheadInputs<'_>, &DiscardEvaluation) -> Option<u64> {
    match scope {
        IishantenContinuationScope::ProgressAndSameShanten => {
            three_shanten_progress_self_tsumo_value_for_candidate
        }
        IishantenContinuationScope::ProgressOnly => {
            three_shanten_progress_only_self_tsumo_value_for_candidate
        }
    }
}

// 3向聴 Progress 軸の対象局面かどうか。最善向聴数が3向聴で、前方評価の対象候補が複数ある場合
// だけ評価する。候補が1件なら先行の categorical 軸で決着するため、深い探索を走らせない。
fn has_competing_three_shanten_targets(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
) -> bool {
    evaluations
        .iter()
        .map(DiscardEvaluation::min_shanten_after_discard)
        .min()
        == Some(SANSHANTEN_SHANTEN)
        && forward_metrics
            .iter()
            .filter(|metric| metric.next_acceptance.is_some())
            .count()
            > 1
}

fn two_shanten_full_gate(
    progress_values: [Option<u64>; 2],
    discarded_dora_counts: [u8; 2],
) -> bool {
    matches!(progress_values, [Some(first), Some(second)] if first != second)
        && discarded_dora_counts[0] != discarded_dora_counts[1]
}

// Progress-only を同じ尺度として既存 comparator に渡し、上位2候補を求める。
// 1位を除いた配列も相対順を保つため、完全同値の stable order も既存選択と同じ。
fn progress_top_two(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    progress: &[TwoShantenMetrics],
) -> Option<[usize; 2]> {
    let first = best_discard_selection_index_with_two_shanten_metrics(
        evaluations,
        forward_metrics,
        &[],
        progress,
    )?;
    let remaining_indices = (0..evaluations.len())
        .filter(|&index| index != first)
        .collect::<Vec<_>>();
    let remaining_evaluations = remaining_indices
        .iter()
        .map(|&index| evaluations[index].clone())
        .collect::<Vec<_>>();
    let remaining_forward_metrics = remaining_indices
        .iter()
        .map(|&index| forward_metrics.get(index).copied().unwrap_or_default())
        .collect::<Vec<_>>();
    let remaining_progress = remaining_indices
        .iter()
        .map(|&index| progress.get(index).copied().unwrap_or_default())
        .collect::<Vec<_>>();
    let second = best_discard_selection_index_with_two_shanten_metrics(
        &remaining_evaluations,
        &remaining_forward_metrics,
        &[],
        &remaining_progress,
    )?;
    Some([first, remaining_indices[second]])
}

fn has_competing_two_shanten_targets(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
) -> bool {
    evaluations
        .iter()
        .map(DiscardEvaluation::min_shanten_after_discard)
        .min()
        == Some(2)
        && forward_metrics
            .iter()
            .filter(|metric| metric.next_acceptance.is_some())
            .count()
            > 1
}

fn two_shanten_metrics_from_progress_diagnostic(
    evaluations: &[DiscardEvaluation],
    diagnostic: &TwoShantenProgressSelfTsumoDiagnostic,
) -> Vec<TwoShantenMetrics> {
    evaluations
        .iter()
        .map(|evaluation| TwoShantenMetrics {
            expected_self_tsumo_value: diagnostic
                .candidate(evaluation.discard)
                .and_then(|candidate| candidate.progress_self_tsumo_value),
        })
        .collect()
}

// 2手先評価の入力。本番選択・詳細診断・将来打点はこの1本を共有し、同じ枝を別々の入力で
// 評価しない。
//
// self-tsumo continuation の材料 (ツモ評価器と残り自摸機会) も同じ入口で渡す。残り自摸機会は
// 山の残枚数という exact fact からしか作らず、取得できない局面では渡さない。その場合 bot-logic
// 側で新しい軸を持たず、既存の比較へそのまま落ちる。
//
// 副露済み面子数は context から取り直さず、同時に渡す評価器が持つ evaluation hand state の値を
// 使う。仮想的な鳴きの後を評価する場合でも、2手先評価と将来打点評価が別の副露数で動かない。
pub(crate) fn lookahead_inputs<'a>(
    context: &'a GameContext,
    tiles: &'a [TileId],
    valuator: &'a ProductionProspectiveValuator<'a>,
    scope: LookaheadDiagnosticScope,
) -> LookaheadInputs<'a> {
    lookahead_inputs_with_own_future_draws(
        context,
        tiles,
        valuator,
        scope,
        own_future_draws(context),
    )
}

/// 通常打牌選択が使う lookahead 入力。
///
/// 探索内の同一 state memo を持たせるのは、最善向聴数が3向聴の局面 (3向聴 Progress 評価の
/// 同一 state / continuation を共有する既存条件) と、1向聴で `continuation` が exact memo を
/// 要求した局面 (追加深度 B の production 設定) だけ。2向聴の入力は [`lookahead_inputs`] と
/// 同じままで、探索も値も memo の共有範囲も変わらない。
///
/// memo が共有するのは同じ入力に必ず同じ値を返す純関数の結果だけなので、有無で値は変わらない。
fn production_lookahead_inputs<'a>(
    context: &'a GameContext,
    tiles: &'a [TileId],
    valuator: &'a ProductionProspectiveValuator<'a>,
    scope: LookaheadDiagnosticScope,
    evaluations: &[DiscardEvaluation],
    continuation: IishantenContinuationSettings,
) -> LookaheadInputs<'a> {
    let inputs = lookahead_inputs(context, tiles, valuator, scope)
        .with_same_shanten_continuation_depth(continuation.depth);
    let inputs = if continuation.search_stats {
        inputs.with_three_shanten_search_stats()
    } else {
        inputs
    };
    let best_shanten = best_shanten_after_discard(evaluations);
    let use_search_state_memo = (best_shanten == Some(IISHANTEN_SHANTEN)
        && continuation.search_state_memo)
        || best_shanten == Some(SANSHANTEN_SHANTEN);
    if use_search_state_memo {
        inputs.with_search_state_memo()
    } else {
        inputs
    }
}

/// 通常打牌とは開始地点が異なる経路向けに、残り自摸機会を明示して同じ lookahead 入力を作る。
/// その他の局面 fact と scoring evaluator は [`lookahead_inputs`] と共有する。
///
/// `own_future_draws` は流局までの raw な残り自摸機会で、self-tsumo facts へ渡す前にここで
/// context の soft horizon ([`effective_own_future_draws`]) を適用する。self-tsumo facts を作る
/// 経路はすべてこの入口を通るので、通常打牌・現在聴牌・Call / Pass・2向聴 / 3向聴の continuation
/// が同じ horizon を使う。
pub(crate) fn lookahead_inputs_with_own_future_draws<'a>(
    context: &'a GameContext,
    tiles: &'a [TileId],
    valuator: &'a ProductionProspectiveValuator<'a>,
    scope: LookaheadDiagnosticScope,
    own_future_draws: Option<u32>,
) -> LookaheadInputs<'a> {
    let inputs = LookaheadInputs::new(
        tiles,
        valuator.fixed_meld_count(),
        context.dora_indicators(),
        context.round_wind(),
        context.seat_wind(),
    )
    .with_visible_tiles(context.visible_tiles())
    .with_prospective_valuator(valuator)
    .with_tsumo_valuator(valuator);
    let inputs = match effective_own_future_draws(context, own_future_draws) {
        Some(draws) => inputs.with_own_future_draws(draws),
        None => inputs,
    };
    if scope.builds_same_shanten_downstream() {
        inputs.with_same_shanten_downstream()
    } else {
        inputs
    }
}

/// 現在打牌後に自分へ残っている自摸機会。山の残枚数が unknown な局面では `None`。
///
/// 未来の鳴き・槓を予測しない4人麻雀のモデルでは、現在打牌後に残っている山の枚数を4人で
/// 順に分けるので `floor(remaining_tiles / 4)` になる。`remaining_tiles` は自分がツモった後の
/// 山の残枚数なので、ここで1枚引き直さない。
///
/// 巡目や河の枚数からの推測はしない。exact な fact が無い局面では新しい軸を使わない。
///
/// これは流局までの raw な値で、self-tsumo continuation が実際に使う値は
/// [`effective_own_future_draws`] で soft horizon を適用した後の値。
pub fn own_future_draws(context: &GameContext) -> Option<u32> {
    Some(context.remaining_tiles()? / 4)
}

/// raw な残り自摸機会へ context の soft horizon ([`bot_logic::SelfTsumoHorizon`]) を適用した値。
/// raw が unknown なら unknown のまま。
pub fn effective_own_future_draws(
    context: &GameContext,
    raw_own_future_draws: Option<u32>,
) -> Option<u32> {
    raw_own_future_draws.map(|raw| context.self_tsumo_horizon().effective_future_draws(raw))
}

// 絞り込み済みの合法候補集合から既存の診断を構築する。診断と tracing ログはこの結果を共有する。
// block context の副露補正が本番評価とずれないよう、診断にも同じ副露済み面子数を渡す。
// 前方集計値は選択で使ったものをそのまま渡し、診断のために再計算しない。
fn diagnose_legal_evaluations(
    context: &GameContext,
    legal: &LegalDiscardEvaluations,
    tenpai_wait: &[ForwardMetrics],
    current_tenpai: &[CurrentTenpaiCandidateEvaluation],
    two_shanten: &TwoShantenProductionSelection,
    three_shanten: &[ThreeShantenMetrics],
    stable_order_fallback: &IishantenStableOrderFallback,
) -> DiscardDecisionDiagnostic {
    let counts = TileCounts::from_tiles(legal.tiles.iter().copied());
    let fixed_meld_count = evaluation_fixed_meld_count(context);
    let current_tenpai_metrics = current_tenpai_metrics(context, current_tenpai);
    let mut diagnostic = diagnose_discard_evaluations_with_stable_order_fallback(
        &counts,
        fixed_meld_count,
        &legal.evaluations,
        tenpai_wait,
        &current_tenpai_metrics,
        &two_shanten.progress,
        three_shanten,
        &stable_order_fallback.metrics,
    );

    // 汎用診断は TwoShantenMetrics を Full として表示する。production がそこへ
    // Progress を渡した場合だけ、値と理由を Progress 専用 field へ移す。
    for candidate in &mut diagnostic.candidates {
        candidate.two_shanten_progress_self_tsumo_value =
            candidate.two_shanten_expected_self_tsumo_value.take();
        if candidate.comparison_reason
            == bot_logic::DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue
        {
            candidate.comparison_reason =
                bot_logic::DiscardComparisonReason::TwoShantenProgressSelfTsumoValue;
        }
    }

    let Some(selected) = two_shanten.selected else {
        return diagnostic;
    };
    diagnostic.selected = Some(legal.evaluations[selected].clone());

    if let Some(full_pair) = &two_shanten.full_pair {
        for (pair_index, &evaluation_index) in full_pair.indices.iter().enumerate() {
            diagnostic.candidates[evaluation_index].two_shanten_expected_self_tsumo_value =
                full_pair.metrics[pair_index].expected_self_tsumo_value;
        }
    }

    for index in 0..legal.evaluations.len() {
        let is_selected = index == selected;
        diagnostic.candidates[index].selected = is_selected;
        if is_selected {
            diagnostic.candidates[index].selected_is_strictly_better_than_candidate = false;
            diagnostic.candidates[index].comparison_reason =
                bot_logic::DiscardComparisonReason::StableOrder;
            continue;
        }

        let uses_full_pair = two_shanten
            .full_pair
            .as_ref()
            .is_some_and(|pair| pair.indices.contains(&selected) && pair.indices.contains(&index));
        let pair_metrics = if uses_full_pair {
            let pair = two_shanten.full_pair.as_ref().expect("full pair exists");
            [selected, index].map(|evaluation_index| {
                let pair_index = pair
                    .indices
                    .iter()
                    .position(|&other| other == evaluation_index)
                    .expect("selected pair member");
                pair.metrics[pair_index]
            })
        } else {
            [selected, index].map(|evaluation_index| two_shanten.progress[evaluation_index])
        };
        let comparison = diagnose_two_shanten_pair(
            &counts,
            fixed_meld_count,
            &legal.evaluations,
            tenpai_wait,
            &current_tenpai_metrics,
            [selected, index],
            pair_metrics,
        );
        diagnostic.candidates[index].selected_is_strictly_better_than_candidate =
            comparison.selected_is_strictly_better_than_candidate;
        diagnostic.candidates[index].comparison_reason = match comparison.comparison_reason {
            bot_logic::DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue
                if !uses_full_pair =>
            {
                bot_logic::DiscardComparisonReason::TwoShantenProgressSelfTsumoValue
            }
            reason => reason,
        };
    }

    diagnostic
}

// 二段階 selection が実際に使った同一尺度の2候補だけで、既存 comparator の
// 比較理由を求める。ここで比較順を再実装しない。
fn diagnose_two_shanten_pair(
    counts: &TileCounts,
    fixed_meld_count: FixedMeldCount,
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    indices: [usize; 2],
    two_shanten_metrics: [TwoShantenMetrics; 2],
) -> DiscardCandidateDiagnostic {
    let pair_evaluations = indices.map(|index| evaluations[index].clone());
    let pair_forward_metrics =
        indices.map(|index| forward_metrics.get(index).copied().unwrap_or_default());
    let pair_current_tenpai_metrics = indices.map(|index| {
        current_tenpai_metrics
            .get(index)
            .copied()
            .unwrap_or_default()
    });
    let diagnostic = diagnose_discard_evaluations_with_three_shanten_metrics(
        counts,
        fixed_meld_count,
        &pair_evaluations,
        &pair_forward_metrics,
        &pair_current_tenpai_metrics,
        &two_shanten_metrics,
        &[],
    );
    diagnostic.candidates[1].clone()
}

// 絞り込み済みの合法候補集合からフリテン診断を構築する。現在聴牌の比較で待ちを計算済みの
// 候補はその値を転記し、診断表示のために同じ wait evaluation をやり直さない。
//
// ツモ側は既存の打牌評価が持つ受け入れをそのまま使い、恒常フリテン判定に使う構造上のアガリ牌種と
// 「context の自分の河 + その打牌」は bot-logic の pure helper 側で組み立てる。副露済み面子数は
// 本番評価と同じ値を渡す。player_id が無く自分の河を特定できない場合は player 0 などを推測せず
// Unknown として扱う。診断専用の情報で、打牌選択には使わない。
//
// 履歴依存フリテンは選択済み1件の経路 (selected_discard_tenpai_wait_availability) と同じ
// 「打牌後」へ補正した値を渡し、候補ごとに評価時点がずれないようにする。
fn furiten_from_legal_evaluations(
    context: &GameContext,
    legal: &LegalDiscardEvaluations,
    current_tenpai: &[CurrentTenpaiCandidateEvaluation],
) -> Vec<DiscardFuritenDiagnostic> {
    let counts = TileCounts::from_tiles(legal.tiles.iter().copied());
    if current_tenpai
        .iter()
        .all(|evaluation| evaluation.wait.is_none())
    {
        return diagnose_discard_furiten(
            &counts,
            evaluation_fixed_meld_count(context),
            &legal.evaluations,
            &OwnDiscards::from_optional_river(context.own_discards()),
            context.history_furiten_after_own_discard(),
        );
    }

    let own_discards = OwnDiscards::from_optional_river(context.own_discards());
    let history_furiten = context.history_furiten_after_own_discard();
    let fixed_meld_count = evaluation_fixed_meld_count(context);
    legal
        .evaluations
        .iter()
        .enumerate()
        .map(|(index, evaluation)| DiscardFuritenDiagnostic {
            discard: evaluation.discard,
            tenpai: current_tenpai
                .get(index)
                .and_then(|evaluation| evaluation.wait.clone())
                .or_else(|| {
                    discard_tenpai_wait_availability(
                        &counts,
                        fixed_meld_count,
                        evaluation,
                        &own_discards,
                        history_furiten,
                    )
                }),
        })
        .collect()
}

/// 通常打牌選択が選んだ打牌1件について、その打牌後のテンパイの待ちとロン可否を返す。
///
/// 全合法候補分のフリテン診断 (`furiten_from_legal_evaluations`) と同じ pure helper へ同じ
/// 入力を渡し、対象を選択済みの1件だけに絞る。ツモ側は渡された打牌評価が持つ受け入れをそのまま
/// 使い、向聴・受け入れ・残枚数・待ちを再計算しない。その打牌でテンパイにならない場合は `None`。
///
/// 履歴依存フリテンも全候補診断と同じく「その打牌を切り終えた時点」へ補正した値を渡す
/// (`GameContext::history_furiten_after_own_discard`)。返り値の `can_ron()` は恒常フリテンと
/// 履歴依存フリテンを合わせた総合値になる。
///
/// `evaluation` は同じ `context` の手牌から求めた評価であること。リーチ判断のように選択済みの
/// 1候補だけが必要な経路が、全候補分の診断を構築せずに待ちとフリテンを共有するために使う。
pub(crate) fn selected_discard_tenpai_wait_availability(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
) -> Option<TenpaiWaitAvailability> {
    let counts = TileCounts::from_tiles(
        context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile()),
    );
    discard_tenpai_wait_availability(
        &counts,
        evaluation_fixed_meld_count(context),
        evaluation,
        &OwnDiscards::from_optional_river(context.own_discards()),
        context.history_furiten_after_own_discard(),
    )
}

/// 打牌候補1件について、その打牌を1枚だけ除いた打牌後 concealed hand の物理牌一覧を返す。
///
/// 手牌とツモ牌を結合した物理牌一覧から、`evaluation.discard` の牌種かつ
/// `evaluation.discards_red_five` の赤フラグと一致する物理牌を1枚だけ除く。赤5と通常5では打点も
/// 押し引きの評価も変わるため、牌種だけでなく赤フラグも一致させる。一致する物理牌が無ければ、
/// 別の牌で代用せず `None`。
///
/// 打牌後の手牌を必要とする経路 (押し引きの打点 proxy・ダマ打点) はこの1本を共有し、同じ組み立てを
/// 複製しない。除去は1枚だけで、残りの牌の並びには意味を持たせない。
pub(crate) fn concealed_tiles_after_discard(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
) -> Option<Vec<TileId>> {
    let tiles: Vec<TileId> = context
        .hand_tiles()
        .iter()
        .copied()
        .chain(context.drawn_tile())
        .collect();

    split_discarded_tile(tiles, evaluation).map(|(_, remaining)| remaining)
}

// 選択された牌種に一致する合法 Dahai を返す。通常牌を赤牌より優先し、なければ赤牌を返す。
fn legal_dahai_for_evaluation(
    evaluation: &DiscardEvaluation,
    legal_actions: &[LegalAction],
) -> Option<LegalAction> {
    legal_dahai_tile_for_type(evaluation.discard, legal_actions)
        .map(|tile| LegalAction::Dahai { tile })
}

// 指定牌種の合法 Dahai として実際に切られる物理牌を返す。通常牌を赤牌より優先し、なければ
// 赤牌を返す。action 選択 (legal_dahai_for_evaluation) と評価補正 (evaluation_for_legal_dahai)
// が同じ物理牌を指すよう、物理牌選択は全経路共通の preferred_dahai_action_for_type へ委譲する。
fn legal_dahai_tile_for_type(tile_type: TileType, legal_actions: &[LegalAction]) -> Option<TileId> {
    match preferred_dahai_action_for_type(legal_actions, tile_type)? {
        LegalAction::Dahai { tile } => Some(*tile),
        _ => None,
    }
}

// context に応じた全打牌候補の評価一覧を返す。通常経路と診断経路で分岐を共有する。
//
// 自分の副露済み面子数が分かる場合はその値を fixed-meld 対応評価へ渡し、副露済み手牌でも
// 完成済み面子を含めた向聴・受け入れで評価する。分からない場合は
// evaluation_fixed_meld_count() の方針どおり門前評価へフォールバックする。
fn evaluate_discard_candidates(context: &GameContext, tiles: &[TileId]) -> Vec<DiscardEvaluation> {
    evaluate_discard_candidates_with_fixed_meld_count(
        context,
        tiles,
        evaluation_fixed_meld_count(context),
    )
}

// 副露済み面子数を明示して全打牌候補を評価する。visible tiles の有無による経路分岐・評価
// ロジックは通常経路と完全に共通で、使う副露済み面子数だけが違う。
//
// 鳴きシミュレーションのように GameContext がまだ鳴く前の状態である場合に、
// context の副露済み面子数ではなく鳴いた後の値で評価するために使う。
fn evaluate_discard_candidates_with_fixed_meld_count(
    context: &GameContext,
    tiles: &[TileId],
    fixed_meld_count: FixedMeldCount,
) -> Vec<DiscardEvaluation> {
    if context.visible_tiles().is_empty() {
        evaluate_discards_from_tiles_with_fixed_melds_and_context(
            tiles,
            fixed_meld_count,
            context.dora_indicators(),
            context.round_wind(),
            context.seat_wind(),
        )
    } else {
        evaluate_discards_from_tiles_with_fixed_melds_and_visible_tiles(
            tiles,
            fixed_meld_count,
            context.dora_indicators(),
            context.round_wind(),
            context.seat_wind(),
            context.visible_tiles(),
        )
    }
}

// 打牌評価に使う副露済み面子数。
//
// `player_id` が無いなど自分の副露が確定できない場合 (`own_fixed_meld_count() == None`) は、
// player 0 の副露数などを推測せず、既存の門前評価経路と同じ `FixedMeldCount::NONE` で評価する。
// これは情報不足時の fallback であり「副露0と確定した」という診断ではない。診断が報告する
// `own_fixed_meld_count` は引き続き `None` のままにする。
pub(crate) fn evaluation_fixed_meld_count(context: &GameContext) -> FixedMeldCount {
    evaluation_fixed_meld_count_of(context.own_melds())
}

// 評価対象の副露から求める打牌評価用の副露済み面子数。
//
// 副露済み面子数は副露そのものから導出される fact なので、既存の
// [`bot_logic::fixed_meld_count`] をそのまま source of truth にする。ここで新しい meld count の
// 妥当性規則は持たない。副露が unknown な場合と面子数として読めない場合は、
// `evaluation_fixed_meld_count()` と同じ `FixedMeldCount::NONE` の fallback になる。
//
// 仮想的な鳴きの後の副露のように、`GameContext` の副露と違う評価対象を持つ経路が同じ導出を
// 共有するための入口。
pub(crate) fn evaluation_fixed_meld_count_of(melds: Option<&[Meld]>) -> FixedMeldCount {
    melds
        .and_then(fixed_meld_count)
        .unwrap_or(FixedMeldCount::NONE)
}

// 合法 Dahai に対応する牌種を持つ評価候補だけを、元の順序を保って残す。
// さらに各評価の物理牌依存フィールド (discards_red_five / discarded_dora_count) を、実際に
// 切られる合法 Dahai の物理牌へ合わせる。牌種単位の向聴・受け入れ・shape_penalty 等は変更
// しない。評価一覧は牌種ごとに1件なので、同じ牌種の合法 Dahai が複数あっても評価は重複しない。
fn retain_legal_dahai_evaluations(
    evaluations: Vec<DiscardEvaluation>,
    legal_actions: &[LegalAction],
    dora_indicators: &[TileId],
) -> Vec<DiscardEvaluation> {
    evaluations
        .into_iter()
        .filter_map(|evaluation| {
            evaluation_for_legal_dahai(evaluation, legal_actions, dora_indicators)
        })
        .collect()
}

// 評価に対応する合法 Dahai が存在すれば、その物理牌へ物理牌依存フィールドを合わせた評価を返す。
// 存在しなければ None。物理牌は legal_dahai_tile_for_type と同じ通常牌優先・赤牌fallback方針で
// 選ぶため、返す評価と最終的に選ばれる action の物理牌は常に一致する。
fn evaluation_for_legal_dahai(
    mut evaluation: DiscardEvaluation,
    legal_actions: &[LegalAction],
    dora_indicators: &[TileId],
) -> Option<DiscardEvaluation> {
    let discarded_tile = legal_dahai_tile_for_type(evaluation.discard, legal_actions)?;
    evaluation.discards_red_five = discarded_tile.is_red();
    evaluation.discarded_dora_count = bot_logic::count_dora(discarded_tile, dora_indicators);
    Some(evaluation)
}

// 1手評価だけの既存比較順で最善評価を選ぶ。完全同値では先に現れた候補を維持する。
//
// 前方集計値を渡さないため、1向聴限定の weighted tenpai wait は適用しない。通常打牌選択が使う
// 比較は selection_from_legal_evaluations() /
// select_best_normal_discard_evaluation() 側にあり、こちらは意図的に1手比較だけを行う。
pub(crate) fn select_best_one_step_evaluation<'a>(
    evaluations: impl IntoIterator<Item = &'a DiscardEvaluation>,
) -> Option<&'a DiscardEvaluation> {
    evaluations.into_iter().reduce(|best, candidate| {
        if compare_discard_evaluations(candidate, best).candidate_is_better {
            candidate
        } else {
            best
        }
    })
}

/// 通常打牌選択で評価済みの候補から、指定条件を満たす最善の1手評価に対応する合法打牌を選ぶ。
/// 向聴数や安全性の条件は呼び出し側の policy に従い、ここでは再評価しない。
pub(crate) fn select_best_one_step_dahai_matching<'a, 'b>(
    legal_actions: &'a [LegalAction],
    evaluations: impl IntoIterator<Item = &'b DiscardEvaluation>,
    matches: impl Fn(&LegalAction, TileType) -> bool,
) -> Option<&'a LegalAction> {
    let best = select_best_one_step_evaluation(evaluations.into_iter().filter(|evaluation| {
        preferred_dahai_action_for_type(legal_actions, evaluation.discard)
            .is_some_and(|action| matches(action, evaluation.discard))
    }))?;
    preferred_dahai_action_for_type(legal_actions, best.discard)
}

/// 合法 Dahai を受け取らない経路のための、通常打牌としての best 評価。
///
/// 比較 semantics は合法 Dahai 付きの通常打牌選択 (`select_discard_action_with_evaluation`) と
/// 同じで、1向聴限定の weighted tenpai wait と現在聴牌の offense weighted total を含む。
/// `legal_actions` は現在聴牌候補の既存 Reach / Damaten policy に渡す。違いは対象候補だけで、
/// こちらは合法 Dahai による絞り込みと物理牌補正を行わず、手牌から切れる全打牌候補を対象にする。
///
/// 押し引き入力の単独構築 (`push_pull_inputs_from_context`) のように、`GameContext` だけから
/// 「通常打牌なら何を切るか」を求める経路で使う。鳴き後シミュレーションの1手評価は
/// [`post_call_discard_evaluations`] と [`select_best_one_step_evaluation`] を使い、こちらは使わない。
pub(crate) fn select_best_normal_discard_evaluation(
    context: &GameContext,
    tiles: &[TileId],
    legal_actions: &[LegalAction],
) -> Option<DiscardEvaluation> {
    let legal = LegalDiscardEvaluations {
        tiles: tiles.to_vec(),
        evaluations: evaluate_discard_candidates(context, tiles),
    };
    let metrics = production_selection_metrics(context, tiles, &legal.evaluations);
    let current_tenpai =
        current_tenpai_candidate_evaluations(context, tiles, &legal.evaluations, legal_actions);
    let stable_order_fallback = iishanten_stable_order_fallback(
        context,
        &legal,
        &metrics.forward,
        &current_tenpai,
        &metrics.two_shanten,
        &metrics.three_shanten,
        production_iishanten_continuation_settings(),
        &mut NormalDiscardPhaseTimer::disabled(),
    );

    production_selection_with_ties(
        &legal.evaluations,
        &metrics.forward,
        &current_tenpai_metrics(context, &current_tenpai),
        &metrics.two_shanten,
        &metrics.three_shanten,
        &stable_order_fallback,
    )
    .0
    .map(|index| legal.evaluations[index].clone())
}

/// 副露済み面子数と切れない牌種を明示した、テスト用の1手評価 best。
///
/// 候補評価そのものは通常経路と同じ helper を共有するが、比較は既存の
/// [`bot_logic::compare_discard_evaluations`] 相当の1手比較だけで、1向聴限定の weighted tenpai
/// wait や現在聴牌の offense 比較は**意図的に使わない**。production の鳴き判断は通常打牌
/// selector を直接使い、この helper は両者の差を固定する regression test だけに使う。
///
/// `forbidden_discards` は鳴いた直後に切れない牌種
/// ([`forbidden_discards_after_call`](crate::kuikae::forbidden_discards_after_call))。合法手の
/// 制約なので、比較する前に候補から取り除く。打牌候補の評価は牌種ごとに1件なので、除外も牌種
/// 単位になり、赤5と黒5の一方だけが残ることはない。実際に切る物理牌の赤黒 preference は残った
/// 候補の既存 semantics のままで変わらない。
#[cfg(test)]
pub(crate) fn select_best_one_step_discard_evaluation_with_fixed_meld_count(
    context: &GameContext,
    tiles: &[TileId],
    fixed_meld_count: FixedMeldCount,
    forbidden_discards: &[TileType],
) -> Option<DiscardEvaluation> {
    let evaluations =
        post_call_discard_evaluations(context, tiles, fixed_meld_count, forbidden_discards);
    select_best_one_step_evaluation(&evaluations).cloned()
}

/// 鳴き後の全合法打牌候補。喰い替え禁止牌は比較前に除外する。
pub(crate) fn post_call_discard_evaluations(
    context: &GameContext,
    tiles: &[TileId],
    fixed_meld_count: FixedMeldCount,
    forbidden_discards: &[TileType],
) -> Vec<DiscardEvaluation> {
    let mut evaluations =
        evaluate_discard_candidates_with_fixed_meld_count(context, tiles, fixed_meld_count);
    evaluations.retain(|evaluation| !forbidden_discards.contains(&evaluation.discard));
    evaluations
}

/// 鳴き後も1向聴の打牌候補の選択結果。
///
/// `forward_metrics` は選んだ打牌について選択に使った前方集計値そのもので、Call / Pass 比較・
/// 鳴き後の押し引き・診断表示のために探索し直さない。
pub(crate) struct PostCallIishantenSelection {
    pub evaluation: DiscardEvaluation,
    pub forward_metrics: ForwardMetrics,
    /// 要求翻数を渡した場合だけ求める、選んだ打牌の continuation が評価したテンパイの確定打点の
    /// 判定。
    ///
    /// 判定は選択に使った探索そのものから回収するので、候補を2回探索しない。要求しなかった場合は
    /// `None`。
    pub continuation_han: Option<ProspectiveHanVerdict>,
    pub direct_ron_yaku: Option<ProspectiveHanVerdict>,
}

/// 鳴き後も1向聴の打牌候補を、通常打牌と同じ forward/self-tsumo semantics で選ぶ。
///
/// `melds` は今回の鳴きを含む評価対象副露で、打牌評価の fixed meld count と terminal scoring /
/// future Reach legality の両方を同じ state から導出する。
///
/// `required_han` を渡すと、選択に使った前方評価の探索結果からそのまま
/// [`continuation_han_verdict`] を求める。探索も terminal scoring も候補1件につき1回だけで、
/// 判定のための追加探索は行わない。確定打点の下限を集める評価器にするのもこの場合だけで、
/// 判定を要求しない呼び出しは既定の評価器のまま通る。
pub(crate) fn select_best_iishanten_post_call_discard(
    context: &GameContext,
    tiles: &[TileId],
    melds: &[Meld],
    evaluations: &[DiscardEvaluation],
    required_han: Option<u8>,
    check_direct_ron_yaku: bool,
) -> Option<PostCallIishantenSelection> {
    let valuator = ProductionProspectiveValuator::new_with_hand_state(context, Some(melds))
        .collecting_han_floor(required_han.is_some());
    // 鳴いた後の1向聴候補も、通常打牌と同じ1向聴 continuation の設定で比べる。Pass 側と同じ
    // 尺度に揃えるためで、候補の絞り込みも comparator も既存のまま。
    let inputs = with_production_iishanten_continuation(lookahead_inputs(
        context,
        tiles,
        &valuator,
        LookaheadDiagnosticScope::None,
    ));
    let mut metrics: Vec<ForwardMetrics> = Vec::with_capacity(evaluations.len());
    let mut verdicts: Vec<Option<ProspectiveHanVerdict>> = Vec::with_capacity(evaluations.len());
    let mut progress_draws = Vec::new();
    for evaluation in evaluations {
        if evaluation.min_shanten_after_discard() != IISHANTEN_SHANTEN {
            metrics.push(ForwardMetrics::default());
            verdicts.push(None);
            if check_direct_ron_yaku {
                progress_draws.push(Vec::new());
            }
            continue;
        }
        // 集計値と枝を同じ探索から受け取る。翻数を要求されない場合も探索は1回で同じ値になる。
        let (candidate_metrics, lookahead) =
            forward_metrics_with_lookahead_for_candidate(&inputs, evaluation);
        verdicts.push(required_han.map(|required_han| {
            continuation_han_verdict(&valuator, tiles, evaluation, &lookahead, required_han)
        }));
        metrics.push(candidate_metrics);
        if check_direct_ron_yaku {
            progress_draws.push(
                lookahead
                    .draws
                    .into_iter()
                    .filter(|draw| draw.transition == bot_logic::DrawTransition::Progress)
                    .collect(),
            );
        }
    }
    let index = best_discard_selection_index_with_forward_metrics(evaluations, &metrics)?;
    Some(PostCallIishantenSelection {
        evaluation: evaluations[index].clone(),
        forward_metrics: metrics[index],
        continuation_han: verdicts[index],
        direct_ron_yaku: check_direct_ron_yaku.then(|| {
            direct_progress_ron_yaku(
                &valuator,
                tiles,
                &evaluations[index],
                &progress_draws[index],
            )
        }),
    })
}

/// 鳴き後も2向聴の打牌候補の選択結果。
///
/// `expected_self_tsumo_value` は選択に使った Progress-only の metric そのもので、診断表示の
/// ために探索し直さない。
pub(crate) struct PostCallTwoShantenSelection {
    pub evaluation: DiscardEvaluation,
    pub expected_self_tsumo_value: Option<u64>,
    /// 要求翻数を渡した場合だけ求める、この鳴き後 state の評価が scoring したテンパイの確定
    /// 打点の判定。
    ///
    /// 判定は選択に使った探索そのものから回収するので、候補を2回探索しない。要求しなかった
    /// 場合は `None`。
    pub scored_han: Option<ProspectiveHanVerdict>,
}

/// 鳴き後も2向聴の打牌候補を、3向聴 production の3→2到達先と同じ Progress-only semantics で
/// 選ぶ。
///
/// `melds` は今回の鳴きを含む評価対象副露で、打牌評価の fixed meld count と terminal scoring /
/// future Reach legality の両方を同じ state から導出する。
///
/// 候補ごとの値は既存の [`two_shanten_progress_self_tsumo_value_for_candidate`]、最良打牌の
/// 決定は既存の [`best_two_shanten_progress_discard_among_observed`] で、2向聴 Full gate は通らない。
/// 向聴・受け入れ・確率・打点・ドラ・役判定をこの層で持たない。
///
/// `required_han` を渡すと、選択された候補の Progress-only 評価の terminal scoring からそのまま
/// [`scored_han_verdict`] を求める。判定のための追加探索も追加の点数計算も行わず、確定打点の
/// 下限を集める評価器にするのもこの場合だけになる。
pub(crate) fn select_best_two_shanten_post_call_discard(
    context: &GameContext,
    tiles: &[TileId],
    melds: &[Meld],
    evaluations: &[DiscardEvaluation],
    required_han: Option<u8>,
) -> Option<PostCallTwoShantenSelection> {
    let valuator = ProductionProspectiveValuator::new_with_hand_state(context, Some(melds))
        .collecting_han_floor(required_han.is_some());
    // 鳴いた後の2向聴候補も、3向聴起点の production が3→2の到達先で使うのと同じ continuation
    // で比べる。Pass 側と同じ尺度に揃えるためで、候補の絞り込みも comparator も既存のまま。
    let inputs = with_production_three_shanten_continuation(lookahead_inputs(
        context,
        tiles,
        &valuator,
        LookaheadDiagnosticScope::None,
    ));
    let (index, expected_self_tsumo_value, scored_han) =
        best_two_shanten_progress_discard_among_observed(
            &inputs,
            evaluations,
            || valuator.reset_scored_han_floor(),
            || required_han.map(|han| scored_han_verdict(&valuator, han)),
        )?;
    Some(PostCallTwoShantenSelection {
        evaluation: evaluations[index].clone(),
        expected_self_tsumo_value,
        scored_han,
    })
}

/// 鳴き後も2向聴の打牌候補を、2向聴 production selection の Progress cohort と同じ尺度で選ぶ。
///
/// `現在2向聴 → Call → 2向聴のまま` の Call 側を、鳴かなかった2向聴 state の Pass Progress 値と
/// 同じ尺度で求める production の入口。探索規模を計上しない点だけが
/// [`select_two_shanten_progress_post_call_discard_observed`] と違い、選択も値も同じになる。
pub(crate) fn select_two_shanten_progress_post_call_discard(
    context: &GameContext,
    tiles: &[TileId],
    melds: &[Meld],
    evaluations: &[DiscardEvaluation],
) -> Option<PostCallTwoShantenSelection> {
    select_two_shanten_progress_post_call_discard_observed(
        context,
        tiles,
        melds,
        evaluations,
        false,
    )
    .selection
}

/// 鳴き後も2向聴の打牌候補を、2向聴 production selection の Progress cohort と同じ尺度で選んだ
/// 結果。
pub(crate) struct ObservedPostCallTwoShantenProgress {
    /// 選んだ打牌と、その Progress 値。合法な打牌候補が無ければ `None`。
    pub(crate) selection: Option<PostCallTwoShantenSelection>,
    /// 探索規模。計上を要求しなかった run では既定値のまま。
    pub(crate) search: ThreeShantenSearchStats,
    /// 探索内の同一 state memo の利用数。
    pub(crate) memo: SearchStateMemoStats,
}

/// 鳴き後も2向聴の打牌候補を、2向聴の Progress 値だけで選ぶ。探索規模の計上を要求できる。
///
/// production の鳴き判断は計上なしの [`select_two_shanten_progress_post_call_discard`] から通り、
/// observation は計上ありの run もこの入口で取る。`現在2向聴 → Call → 2向聴のまま` の Call 側を、
/// 鳴かなかった2向聴 state の Pass Progress 値と同じ尺度で求めるためにある。
///
/// 候補ごとの値は既存の [`two_shanten_progress_self_tsumo_value_for_candidate`](bot_logic::two_shanten_progress_self_tsumo_value_for_candidate)、
/// 最良打牌の決定は既存の [`best_two_shanten_progress_discard_among_observed`] で、2向聴 Full
/// gate は通らない。[`select_best_two_shanten_post_call_discard`] との違いは1向聴到達後の
/// continuation だけで、こちらは3向聴起点の Progress-only ではなく、2向聴 production selection・
/// Pass の [`with_production_iishanten_continuation`] と同じ1向聴 continuation を追う。
/// 向聴・受け入れ・確率・打点・ドラ・役判定をこの層で持たない。
pub(crate) fn select_two_shanten_progress_post_call_discard_observed(
    context: &GameContext,
    tiles: &[TileId],
    melds: &[Meld],
    evaluations: &[DiscardEvaluation],
    search_stats: bool,
) -> ObservedPostCallTwoShantenProgress {
    let valuator = ProductionProspectiveValuator::new_with_hand_state(context, Some(melds));
    let inputs = with_production_iishanten_continuation(lookahead_inputs(
        context,
        tiles,
        &valuator,
        LookaheadDiagnosticScope::None,
    ));
    let inputs = if search_stats {
        inputs.with_three_shanten_search_stats()
    } else {
        inputs
    };
    let selection =
        best_two_shanten_progress_discard_among_observed(&inputs, evaluations, || {}, || ()).map(
            |(index, expected_self_tsumo_value, ())| PostCallTwoShantenSelection {
                evaluation: evaluations[index].clone(),
                expected_self_tsumo_value,
                scored_han: None,
            },
        );
    ObservedPostCallTwoShantenProgress {
        selection,
        search: inputs.three_shanten_search_stats(),
        memo: inputs.search_state_memo_stats(),
    }
}

/// 鳴き後も2向聴の打牌候補1件の Progress 値と、terminal の役の2つの集約。
///
/// production と observation が共有する [`two_shanten_progress_post_call_terminal_ron_yakus`] が返す。
pub(crate) struct PostCallTerminalRonYakus {
    pub(crate) value: Option<u64>,
    /// 評価器が terminal scoring を通したテンパイ全体の結論。
    /// 旧 production の判定を observation で比較するための値。
    pub(crate) all_terminals: ProspectiveHanVerdict,
    /// そのうち1向聴 continuation の既存比較が選んだ将来打牌の経路上にある terminal だけの結論。
    /// 対象の terminal が1件も無い場合は `Unknown`。
    pub(crate) selected_path: ProspectiveHanVerdict,
}

/// 鳴き後打牌1件の Progress 値と、terminal 全体および選ばれる将来打牌経路上の役の
/// 結論を同じ評価1回から回収する。production は selected-path strict を使い、observation は両方を比較する。
/// 探索・terminal scoring を増やさず、次の方法で selected-path の結論を畳む。
///
/// - 評価器が畳む役の結論を、テンパイごとにも memo へ載せる
///   ([`ProductionProspectiveValuator::memoizing_terminal_ron_yaku`])
/// - 1向聴 continuation を探索するたびに、その探索結果の枝 (値の集計に使った枝そのもの) を
///   観測器で受け取り、選ばれた将来打牌の経路上の terminal の結論を memo から読んで畳む
///   ([`selected_path_terminal_ron_yaku`])
///
/// continuation の探索結果は値を集計した時点で捨てられ、探索内 memo も値しか持たないので、
/// 探索後に経路を辿り直すことはできない。そのため探索中に観測器で受け取る。探索内 memo の hit で
/// 通知されない continuation は、同じ評価の中で同じ入力を探索済みで、その経路は通知済みになる。
pub(crate) fn two_shanten_progress_post_call_terminal_ron_yakus(
    context: &GameContext,
    tiles: &[TileId],
    melds: &[Meld],
    evaluation: &DiscardEvaluation,
) -> PostCallTerminalRonYakus {
    let valuator = ProductionProspectiveValuator::new_with_hand_state(context, Some(melds))
        .collecting_terminal_ron_yaku(true)
        .memoizing_terminal_ron_yaku(true);
    let inputs = with_production_iishanten_continuation(lookahead_inputs(
        context,
        tiles,
        &valuator,
        LookaheadDiagnosticScope::None,
    ));
    let mut selected_path = SelectedPathRonYaku {
        valuator: &valuator,
        verdict: None,
    };
    let value = bot_logic::two_shanten_progress_self_tsumo_value_for_candidate_observed(
        &inputs,
        evaluation,
        &mut selected_path,
    );
    PostCallTerminalRonYakus {
        value,
        all_terminals: valuator.terminal_ron_yaku_verdict(),
        selected_path: selected_path
            .verdict
            .unwrap_or(ProspectiveHanVerdict::Unknown),
    }
}

// 1向聴 continuation の探索結果ごとに、選ばれた将来打牌の経路上の terminal の役の結論を畳む。
struct SelectedPathRonYaku<'v, 'a> {
    valuator: &'v ProductionProspectiveValuator<'a>,
    verdict: Option<ProspectiveHanVerdict>,
}

impl TwoShantenProgressContinuationObserver for SelectedPathRonYaku<'_, '_> {
    fn searched(&mut self, continuation: TwoShantenProgressContinuation<'_>) {
        self.verdict = fold_ron_yaku(
            self.verdict,
            selected_path_terminal_ron_yaku(self.valuator, &continuation),
        );
    }
}

fn tiles_to_mjai(tiles: &[TileId]) -> String {
    tiles
        .iter()
        .map(|tile| tile.to_mjai_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn log_discard_diagnostic(
    context: &GameContext,
    tiles: &[TileId],
    diagnostic: &DiscardDecisionDiagnostic,
) {
    let Some(selected) = diagnostic.selected.as_ref() else {
        return;
    };
    let selected_tenpai_wait = diagnostic
        .candidates
        .iter()
        .find(|candidate| candidate.selected)
        .and_then(|candidate| candidate.tenpai_wait);
    let selected_current_tenpai_offense_weighted_total = diagnostic
        .candidates
        .iter()
        .find(|candidate| candidate.selected)
        .and_then(|candidate| candidate.current_tenpai_offense_weighted_total);
    let selected_current_tenpai_expected_self_tsumo_value = diagnostic
        .candidates
        .iter()
        .find(|candidate| candidate.selected)
        .and_then(|candidate| candidate.current_tenpai_expected_self_tsumo_value);

    let hand_tiles = tiles_to_mjai(context.hand_tiles());
    let all_tiles = tiles_to_mjai(tiles);
    let drawn_tile = context.drawn_tile().map(|tile| tile.to_mjai_string());
    let dora_indicators = tiles_to_mjai(context.dora_indicators());
    let round_wind = context.round_wind().map(|wind| wind.to_mjai_string());
    let seat_wind = context.seat_wind().map(|wind| wind.to_mjai_string());

    tracing::debug!(
        target: LOG_TARGET,
        hand_tiles = %hand_tiles,
        drawn_tile = ?drawn_tile,
        all_tiles = %all_tiles,
        dora_indicators = %dora_indicators,
        round_wind = ?round_wind,
        seat_wind = ?seat_wind,
        visible_tile_count = context.visible_tiles().len(),
        candidate_count = diagnostic.candidates.len(),
        normal_discard = %selected.discard.to_mjai_string(),
        normal_standard_shanten = selected.shanten_after_discard.standard(),
        normal_chiitoitsu_shanten = ?chiitoitsu_shanten(selected.shanten_after_discard),
        normal_kokushi_shanten = ?kokushi_shanten(selected.shanten_after_discard),
        normal_min_shanten = selected.min_shanten_after_discard(),
        normal_acceptance_total_remaining = selected.acceptance_total_remaining(),
        normal_acceptance_type_count = selected.acceptance_type_count(),
        normal_weighted_tenpai_wait_remaining = ?selected_tenpai_wait
            .map(|metric| metric.weighted_remaining),
        normal_weighted_tenpai_wait_type_count = ?selected_tenpai_wait
            .map(|metric| metric.weighted_type_count),
        normal_current_tenpai_offense_weighted_total =
            ?selected_current_tenpai_offense_weighted_total,
        normal_current_tenpai_expected_self_tsumo_value =
            ?selected_current_tenpai_expected_self_tsumo_value,
        normal_shape_penalty = selected.shape_penalty,
        normal_iishanten_shape_after_discard = ?selected.standard_iishanten_shape_after_discard,
        normal_floating_tile_value = selected.floating_tile_value,
        normal_discards_isolated_tile = selected.discards_isolated_tile,
        normal_discarded_dora_count = selected.discarded_dora_count,
        normal_discarded_value_honor_count = selected.discarded_value_honor.count(),
        normal_discards_red_five = selected.discards_red_five,
        "normal discard evaluation",
    );

    if tracing::enabled!(target: LOG_TARGET, tracing::Level::TRACE) {
        for candidate in &diagnostic.candidates {
            log_discard_candidate(candidate);
        }
    }
}

// 副露済み面子がある場合、七対子・国士は完成形候補にできないため向聴数が存在しない。
// 適当な sentinel を表示せず `None` にして、意味の無い値をログへ出さない。
fn chiitoitsu_shanten(shanten: EffectiveShanten) -> Option<i8> {
    shanten.concealed().map(|shanten| shanten.chiitoitsu)
}

fn kokushi_shanten(shanten: EffectiveShanten) -> Option<i8> {
    shanten.concealed().map(|shanten| shanten.kokushi)
}

fn acceptance_tile_diagnostic(
    tile: &EffectiveAcceptanceTile,
) -> (String, u8, i8, Option<i8>, Option<i8>, i8) {
    (
        tile.tile.to_mjai_string(),
        tile.remaining,
        tile.shanten_after_draw.standard(),
        chiitoitsu_shanten(tile.shanten_after_draw),
        kokushi_shanten(tile.shanten_after_draw),
        tile.shanten_after_draw.min(),
    )
}

fn log_discard_candidate(candidate: &DiscardCandidateDiagnostic) {
    let evaluation = &candidate.evaluation;
    let acceptance_tiles = evaluation
        .acceptance_after_discard
        .tiles
        .iter()
        .map(acceptance_tile_diagnostic)
        .collect::<Vec<_>>();

    tracing::trace!(
        target: LOG_TARGET,
        discard = %evaluation.discard.to_mjai_string(),
        selected = candidate.selected,
        selected_is_strictly_better_than_candidate =
            candidate.selected_is_strictly_better_than_candidate,
        comparison_reason = ?candidate.comparison_reason,
        count_before_discard = evaluation.count_before_discard,
        standard_shanten_after_discard = evaluation.shanten_after_discard.standard(),
        chiitoitsu_shanten_after_discard = ?chiitoitsu_shanten(evaluation.shanten_after_discard),
        kokushi_shanten_after_discard = ?kokushi_shanten(evaluation.shanten_after_discard),
        min_shanten_after_discard = evaluation.min_shanten_after_discard(),
        acceptance_total_remaining = evaluation.acceptance_total_remaining(),
        acceptance_type_count = evaluation.acceptance_type_count(),
        acceptance_tiles = ?acceptance_tiles,
        weighted_tenpai_wait_remaining = ?candidate
            .tenpai_wait
            .map(|metric| metric.weighted_remaining),
        weighted_tenpai_wait_type_count = ?candidate
            .tenpai_wait
            .map(|metric| metric.weighted_type_count),
        weighted_next_acceptance_remaining = ?candidate
            .next_acceptance
            .map(|metric| metric.weighted_remaining),
        weighted_next_acceptance_type_count = ?candidate
            .next_acceptance
            .map(|metric| metric.weighted_type_count),
        current_tenpai_offense_weighted_total =
            ?candidate.current_tenpai_offense_weighted_total,
        current_tenpai_expected_self_tsumo_value =
            ?candidate.current_tenpai_expected_self_tsumo_value,
        current_tenpai_continuation_self_tsumo_value =
            ?candidate.current_tenpai_continuation_self_tsumo_value,
        current_tenpai_self_tsumo_hit_probability =
            ?candidate.current_tenpai_self_tsumo_hit_probability,
        two_shanten_progress_self_tsumo_value =
            ?candidate.two_shanten_progress_self_tsumo_value,
        two_shanten_full_self_tsumo_value =
            ?candidate.two_shanten_expected_self_tsumo_value,
        until_ryukyoku_expected_self_tsumo_value =
            ?candidate.until_ryukyoku_expected_self_tsumo_value,
        shape_penalty = evaluation.shape_penalty,
        iishanten_shape_after_discard = ?evaluation.standard_iishanten_shape_after_discard,
        floating_tile_value = evaluation.floating_tile_value,
        discards_isolated_tile = evaluation.discards_isolated_tile,
        discarded_dora_count = evaluation.discarded_dora_count,
        discarded_value_honor_count = evaluation.discarded_value_honor.count(),
        discards_red_five = evaluation.discards_red_five,
        shape_breakdown = ?candidate.shape_breakdown,
        pair_context = ?candidate.pair_context,
        block_context = ?candidate.block_context,
        floating_tile_value_breakdown = ?candidate.floating_tile_value_breakdown,
        "discard candidate",
    );
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use bot_logic::SelfTsumoHorizon;

    use super::*;
    use crate::context::TableStateFacts;
    use crate::decision_timing::ForwardMetricsPhaseDurations;
    use crate::nodocchi_test_support::{
        tenpai_actions, tenpai_context, three_shanten_progress_regression_context,
    };
    use crate::push_pull::{
        PushPullDecision, PushPullMode, PushPullOffenseState, PushPullReason, decide_push_pull,
        push_pull_inputs_from_threat_facts,
    };
    use crate::reach_policy::{ReachDecisionReason, ReachTimingDecision};
    use crate::tenpai_scoring::tenpai_tsumo_value_from_hands;
    use crate::threat::player_threat_facts_from_context;
    use bot_logic::{
        HistoryFuritenFacts, PermanentFuriten, TileId,
        best_discard_selection_index_with_forward_metrics,
        best_discard_selection_index_with_metrics,
    };

    fn tile(value: u8) -> TileId {
        TileId::new(value).unwrap()
    }

    fn dahai(value: u8) -> LegalAction {
        LegalAction::Dahai { tile: tile(value) }
    }

    #[test]
    fn the_two_shanten_full_gate_requires_strict_progress_and_a_dora_count_difference() {
        assert!(two_shanten_full_gate([Some(101), Some(100)], [0, 1]));
        assert!(!two_shanten_full_gate([Some(100), Some(100)], [0, 1]));
        assert!(!two_shanten_full_gate([Some(101), Some(100)], [0, 0]));
        assert!(!two_shanten_full_gate([Some(101), None], [0, 1]));
    }

    #[test]
    fn selected_iishanten_evaluations_preserve_the_one_step_comparator_for_every_subset() {
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();
        let legal = legal_discard_evaluations(&context, &actions);
        let candidates: Vec<_> = legal
            .evaluations
            .iter()
            .filter(|evaluation| evaluation.min_shanten_after_discard() == 1)
            .cloned()
            .collect();
        assert!(candidates.len() >= 2);
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.best_shanten_evaluations, candidates);
        assert_eq!(selection.iishanten_discards(), legal.iishanten_discards());

        // どの安全候補集合に絞っても、前方評価なしの従来 selector と同じ候補を選ぶ。
        // pairwise comparator の条件付き tie-break を変えず、元の候補順も維持する。
        for bits in 1..(1usize << candidates.len()) {
            let subset: Vec<_> = candidates
                .iter()
                .enumerate()
                .filter(|(index, _)| bits & (1 << index) != 0)
                .map(|(_, candidate)| candidate.clone())
                .collect();
            let allowed: TileTypeSet = subset.iter().map(|candidate| candidate.discard).collect();
            assert_eq!(
                select_best_one_step_evaluation(
                    selection
                        .best_shanten_evaluations
                        .iter()
                        .filter(|evaluation| allowed.contains(evaluation.discard))
                ),
                best_discard_selection_index(&subset, &[]).map(|index| &subset[index]),
                "subset {bits}"
            );
        }
    }

    #[test]
    fn the_selection_does_not_own_the_completed_hands() {
        // 通常打牌 selection は production の act() でも構築される。完成手 (TenpaiCompletedHands)
        // は待ちごとの解析を丸ごと所有する重い値なので、診断でしか使わない値を持たせない。
        // 診断用の field が増えるとこの構築が壊れる。
        let selection = DiscardActionSelection {
            evaluation: None,
            action: None,
            iishanten_forward_metrics: None,
            tenpai_wait: None,
            tenpai_offense_value: None,
            damaten_value: None,
            tenpai_reach_timing: None,
            best_shanten_evaluations: Vec::new(),
            iishanten_stable_order_tied_discards: Vec::new(),
        };

        assert_eq!(selection.action, None);
    }

    #[test]
    fn the_normal_discard_subphase_timing_does_not_change_the_selection() {
        let context = tenpai_context(&[]);
        let legal_actions = tenpai_actions();

        let mut timing = NormalDiscardPhaseTimer::started();
        let timed = select_discard_action_with_evaluation_instrumented(
            &context,
            &legal_actions,
            &mut timing,
        );

        assert_eq!(
            timed,
            select_discard_action_with_evaluation(&context, &legal_actions)
        );
    }

    #[test]
    fn the_instrumented_selection_runs_every_stage_only_once() {
        // 内訳の計測は既存の選択経路へ phase の区切りを入れるだけで、候補生成も前方集計値も
        // 候補比較も計測のために再実行しない。
        let instrumented = include_str!("discard_selection.rs")
            .split("pub(crate) fn select_discard_action_with_evaluation_instrumented(")
            .nth(1)
            .unwrap()
            .split("pub(crate) fn select_discard_action_with_diagnostic(")
            .next()
            .unwrap();

        for stage in [
            "legal_discard_evaluations(",
            "production_selection_metrics_instrumented(",
            "current_tenpai_candidate_evaluations(",
            "selection_from_legal_evaluations(",
        ] {
            assert_eq!(instrumented.matches(stage).count(), 1, "{stage}");
        }
    }

    #[test]
    fn the_production_two_shanten_ev_is_instrumented_without_a_second_search() {
        let production_metrics = include_str!("discard_selection.rs")
            .split("fn production_selection_metrics_instrumented(")
            .nth(1)
            .unwrap()
            .split("fn production_selection_metrics(")
            .next()
            .unwrap();

        // Progress 全候補と、必要な場合だけの top-2 Full deepening はこの1回の
        // production selection が所有する。内側の helper 名はここでは固定しない。
        assert_eq!(
            production_metrics
                .matches("production_two_shanten_selection(")
                .count(),
            1,
            "{production_metrics}"
        );
        assert_eq!(
            production_metrics
                .matches("forward_metrics_instrumented(")
                .count(),
            1,
            "{production_metrics}"
        );
    }

    #[test]
    fn the_uninstrumented_parallel_worker_keeps_the_production_candidate_evaluation() {
        // 計測しない run の worker は、計測を入れる前と同じ候補評価 helper をそのまま通る。
        // 時計も候補の計測器も観測器も作らないので、通常の打牌選択に計測のコストが残らない。
        let worker = include_str!("discard_selection.rs")
            .split("fn parallel_forward_metrics(")
            .nth(1)
            .unwrap()
            .split("struct WorkerForwardMetrics {")
            .next()
            .unwrap();
        let uninstrumented = worker
            .split("if !measures {")
            .nth(1)
            .expect("計測しない run は候補 loop の先頭で分かれる")
            .split("continue;")
            .next()
            .expect("計測しない run はその候補をそこで終える");

        // 分岐した先は既存の候補評価 helper を1回呼ぶだけ。
        assert!(
            uninstrumented.contains("forward_metrics_for_candidate(&inputs, &evaluations[index])"),
            "{uninstrumented}"
        );
        for instrumentation in [
            "Instant::now()",
            "ForwardMetricsPhaseTimer::",
            "forward_metrics_for_candidate_instrumented(",
            "IishantenForwardCandidateDuration {",
        ] {
            assert!(
                !uninstrumented.contains(instrumentation),
                "{instrumentation}: {uninstrumented}"
            );
            // 計測する run の枝にだけ1回ずつ現れる。
            assert_eq!(worker.matches(instrumentation).count(), 1, "{worker}");
        }
    }

    #[test]
    fn the_forward_metrics_subphase_timing_does_not_change_the_selection() {
        // 前方集計値を実際に通る1向聴局面で、計測の有無が選択を変えないことを固定する。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");

        let mut timing = NormalDiscardPhaseTimer::started();
        let timed =
            select_discard_action_with_evaluation_instrumented(&context, &actions, &mut timing);
        assert!(timing.take_two_shanten_self_tsumo_candidates().is_empty());
        let candidates = timing.take_iishanten_forward_candidates();
        let phases = timing.finish();

        // 選択と値は計測の有無で変わらない。
        assert_eq!(
            timed,
            select_discard_action_with_evaluation(&context, &actions)
        );
        assert_eq!(phases.two_shanten_self_tsumo, Duration::ZERO);

        // 深く評価した候補だけが、production の候補順そのままで並ぶ。
        let legal = legal_discard_evaluations(&context, &actions);
        let deep: Vec<TileType> = legal
            .evaluations
            .iter()
            .zip(forward_target_mask(&legal.evaluations))
            .filter_map(|(evaluation, target)| target.then_some(evaluation.discard))
            .collect();
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.discard)
                .collect::<Vec<_>>(),
            deep,
        );

        // 候補の内訳はその候補1件の実測を分けたものなので、その実測を超えない。
        for candidate in &candidates {
            assert!(
                candidate.phases.total() <= candidate.elapsed,
                "{candidate:?}"
            );
        }

        // phase 別の内訳は従来どおり前方集計値の実測を分けたもので、その合計は外側の phase を
        // 超えない。候補の内訳をここへ足し込んでいない。
        assert!(
            phases.forward_metrics_phases.total() <= phases.forward_metrics,
            "{phases:?}"
        );
    }

    #[test]
    fn splitting_the_deep_candidates_across_threads_keeps_the_forward_metrics() {
        // 候補評価を thread へ分けても、深く評価する候補も候補ごとの前方集計値も逐次評価と
        // 同じになる。分けて増えるのは、候補間で共有していた探索基盤を作り直す仕事量だけ。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let legal = legal_discard_evaluations(&context, &actions);
        let deep = forward_target_mask(&legal.evaluations)
            .into_iter()
            .filter(|&target| target)
            .count();
        assert!(deep > 1);

        let metrics = |forward_workers| {
            production_selection_metrics_instrumented(
                &context,
                &legal.tiles,
                &legal.evaluations,
                PRODUCTION_THREE_SHANTEN_CONTINUATION,
                IishantenContinuationSettings {
                    search_stats: true,
                    forward_workers,
                    ..IishantenContinuationSettings::PRODUCTION_SEQUENTIAL
                },
                &mut NormalDiscardPhaseTimer::disabled(),
            )
        };

        let sequential = metrics(None);
        assert_eq!(sequential.forward_workers, 1);
        for workers in [2, 4] {
            let parallel = metrics(NonZeroUsize::new(workers));
            assert_eq!(parallel.forward, sequential.forward, "{workers}");
            assert_eq!(parallel.forward_workers, workers.min(deep), "{workers}");
            assert!(
                parallel.search.base_evaluation_misses >= sequential.search.base_evaluation_misses,
                "{workers}",
            );
        }
    }

    #[test]
    fn the_production_exact_memo_reaches_the_one_shanten_selection_only() {
        // 追加深度 B が要求する exact same-state memo は1向聴の局面だけに入る。3向聴は既存条件で
        // memo を持ち、2向聴は従来どおり memo を作らない。
        let metrics = |context: &GameContext, legal: &LegalDiscardEvaluations| {
            production_selection_metrics_instrumented(
                context,
                &legal.tiles,
                &legal.evaluations,
                PRODUCTION_THREE_SHANTEN_CONTINUATION,
                IishantenContinuationSettings {
                    search_stats: true,
                    ..production_iishanten_continuation_settings()
                },
                &mut NormalDiscardPhaseTimer::disabled(),
            )
        };

        // 1向聴: production の設定が exact memo を要求するので、利用数が観測できる。
        let (context, actions) = same_shanten_next_discard_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        assert_eq!(
            best_shanten_after_discard(&legal.evaluations),
            Some(IISHANTEN_SHANTEN),
        );
        let iishanten = metrics(&context, &legal);
        assert!(memo_use_count(&iishanten.memo) > 0);
        assert!(iishanten.memo.next_discard_misses > 0);

        // 2向聴: memo を作らない。2向聴から1向聴へ進む枝は実際に評価しているので、memo が
        // あれば利用数が立つ。既定値のままなのは memo 自体が無いことを意味する。
        let (context, actions) = two_shanten_ev_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        assert_eq!(best_shanten_after_discard(&legal.evaluations), Some(2));
        let two_shanten = metrics(&context, &legal);
        assert!(two_shanten.search.two_to_one_variants > 0);
        assert_eq!(memo_use_count(&two_shanten.memo), 0);

        // 3向聴: 既存条件のまま memo を持つ。
        let (context, actions) = three_shanten_progress_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        assert_eq!(
            best_shanten_after_discard(&legal.evaluations),
            Some(SANSHANTEN_SHANTEN),
        );
        let three_shanten = metrics(&context, &legal);
        assert!(memo_use_count(&three_shanten.memo) > 0);
    }

    // 同一 state memo の利用数の合計。memo を持たない入力では 0 のままになる。field を分解して
    // 受けるため、計上が増えたら足し忘れが compile error になる。
    fn memo_use_count(memo: &SearchStateMemoStats) -> u64 {
        let SearchStateMemoStats {
            two_shanten_hits,
            two_shanten_misses,
            iishanten_hits,
            iishanten_misses,
            next_discard_hits,
            next_discard_misses,
            same_shanten_next_discard_hits,
            same_shanten_next_discard_misses,
        } = *memo;
        two_shanten_hits
            + two_shanten_misses
            + iishanten_hits
            + iishanten_misses
            + next_discard_hits
            + next_discard_misses
            + same_shanten_next_discard_hits
            + same_shanten_next_discard_misses
    }

    #[test]
    fn only_a_one_shanten_selection_splits_the_deep_candidates_across_threads() {
        // 候補を thread へ分けるのは1向聴の追加深度のためなので、最善向聴数が2向聴・3向聴の
        // 局面では worker を要求されても逐次評価のまま。前方集計値もどちらの経路でも同じ。
        let metrics = |context: &GameContext, legal: &LegalDiscardEvaluations, forward_workers| {
            production_selection_metrics_instrumented(
                context,
                &legal.tiles,
                &legal.evaluations,
                PRODUCTION_THREE_SHANTEN_CONTINUATION,
                IishantenContinuationSettings {
                    forward_workers,
                    ..IishantenContinuationSettings::PRODUCTION_SEQUENTIAL
                },
                &mut NormalDiscardPhaseTimer::disabled(),
            )
        };
        let best_shanten = |legal: &LegalDiscardEvaluations| {
            legal
                .evaluations
                .iter()
                .map(DiscardEvaluation::min_shanten_after_discard)
                .min()
        };

        // 1向聴では分ける。深く評価する候補が複数あるので worker は 1 を超えられる。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let legal = legal_discard_evaluations(&context, &actions);
        assert_eq!(best_shanten(&legal), Some(1));
        let parallel = metrics(&context, &legal, NonZeroUsize::new(4));
        assert!(parallel.forward_workers > 1, "{}", parallel.forward_workers);

        // 2向聴・3向聴は従来どおり逐次評価。
        for (context, actions, shanten) in [
            {
                let (context, actions) = two_shanten_ev_regression_context();
                (context, actions, 2)
            },
            {
                let (context, actions) = three_shanten_progress_regression_context();
                (context, actions, 3)
            },
        ] {
            let legal = legal_discard_evaluations(&context, &actions);
            assert_eq!(best_shanten(&legal), Some(shanten), "{shanten}");
            let deep = forward_target_mask(&legal.evaluations)
                .into_iter()
                .filter(|&target| target)
                .count();
            // 分ける対象そのものは存在するので、逐次のままなのは向聴数の判断による。
            assert!(deep > 1, "{shanten}");

            let parallel = metrics(&context, &legal, NonZeroUsize::new(4));
            let sequential = metrics(&context, &legal, None);
            assert_eq!(parallel.forward_workers, 1, "{shanten}");
            assert_eq!(sequential.forward_workers, 1, "{shanten}");
            assert_eq!(parallel.forward, sequential.forward, "{shanten}");
        }
    }

    #[test]
    fn the_push_pull_fallback_evaluates_the_selected_candidate_at_the_production_depth() {
        // 前方比較が発火した経路と、選択済み1候補だけを後から評価する fallback で、同じ1向聴
        // state の ExpectedSelfTsumoValue が一致する。選択が前方評価を必要としたかどうかで
        // 押し引きへ渡る値の意味が変わらない。
        let (context, actions) = same_shanten_next_discard_regression_context();
        let selection = select_discard_action_with_evaluation(&context, &actions);
        let evaluation = selection.evaluation.as_ref().expect("打牌候補がある");
        assert_eq!(evaluation.min_shanten_after_discard(), IISHANTEN_SHANTEN);
        assert_eq!(evaluation.discard.to_mjai_string(), "5p");

        // 選択が前方比較を通った経路の値。深度 B で確定した production の値そのもの。
        let selected = selection
            .iishanten_forward_metrics
            .expect("1向聴の前方集計値がある");
        assert_eq!(selected.expected_self_tsumo_value, Some(681_306_057));

        // 同じ候補を fallback (選択の値を持たない入口) で評価した値。この入口は選択の値を
        // 渡さないため、必ず後追いの1候補評価を通る。
        let fallback = selected_iishanten_forward_metrics_from_context(&context, evaluation)
            .expect("fallback でも1向聴の前方集計値を求められる");

        assert_eq!(
            fallback.expected_self_tsumo_value,
            selected.expected_self_tsumo_value,
        );
    }

    #[test]
    fn a_selection_without_deep_candidates_stays_on_the_sequential_evaluation() {
        // 深く評価する候補が1件以下の局面では分ける対象が無い。worker を要求されても逐次評価を
        // そのまま通り、前方集計値も逐次評価と同じになる。
        let context = tenpai_context(&[]);
        let legal_actions = tenpai_actions();
        let legal = legal_discard_evaluations(&context, &legal_actions);

        let metrics = |forward_workers| {
            production_selection_metrics_instrumented(
                &context,
                &legal.tiles,
                &legal.evaluations,
                PRODUCTION_THREE_SHANTEN_CONTINUATION,
                IishantenContinuationSettings {
                    forward_workers,
                    ..IishantenContinuationSettings::PRODUCTION_SEQUENTIAL
                },
                &mut NormalDiscardPhaseTimer::disabled(),
            )
        };

        let parallel = metrics(NonZeroUsize::new(4));
        assert_eq!(parallel.forward, metrics(None).forward);
        assert_eq!(parallel.forward_workers, 1);
    }

    #[test]
    fn a_selection_without_forward_metrics_keeps_the_forward_subphases_at_zero() {
        // 前方集計値を計算しないテンパイ局面では、通常打牌選択を通っても内訳は 0 のままになる。
        let context = tenpai_context(&[]);
        let legal_actions = tenpai_actions();

        let mut timing = NormalDiscardPhaseTimer::started();
        select_discard_action_with_evaluation_instrumented(&context, &legal_actions, &mut timing);
        assert!(timing.take_two_shanten_self_tsumo_candidates().is_empty());
        let phases = timing.finish();

        assert_eq!(
            phases.forward_metrics_phases,
            ForwardMetricsPhaseDurations::default()
        );
        assert_eq!(phases.two_shanten_self_tsumo, Duration::ZERO);
    }

    #[test]
    fn the_instrumented_forward_metrics_run_the_search_only_once() {
        // 前方集計値の内訳も既存の集計経路へ区切りを入れるだけで、計測のために枝探索も集計も
        // 再実行しない。
        let instrumented = include_str!("discard_selection.rs")
            .split("fn selection_forward_metrics_instrumented(")
            .nth(1)
            .unwrap()
            .split("\n}\n")
            .next()
            .unwrap();

        assert_eq!(
            instrumented
                .matches("forward_metrics_instrumented(")
                .count(),
            1,
            "{instrumented}"
        );
    }

    #[test]
    fn returns_none_for_empty_legal_actions() {
        let context = GameContext::from_parts(Some(tile(0)), vec![tile(4)]);
        assert_eq!(select_discard_action(&context, &[]), None);
    }

    #[test]
    fn returns_none_without_dahai_action() {
        let context = GameContext::from_parts(Some(tile(0)), vec![tile(1)]);
        let actions = vec![LegalAction::Reach, LegalAction::None];
        assert_eq!(select_discard_action(&context, &actions), None);
    }

    #[test]
    fn returns_none_without_context_tiles() {
        let context = GameContext::default();
        let actions = vec![dahai(0)];
        assert_eq!(select_discard_action(&context, &actions), None);
    }

    #[test]
    fn returns_dahai_matching_best_discard() {
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        let selected_action = select_discard_action(&context, &actions).unwrap();

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let selected_type = bot_logic::select_best_discard_from_tiles(&tiles)
            .unwrap()
            .discard;

        assert!(matches!(
            selected_action,
            LegalAction::Dahai { tile } if tile.tile_type() == selected_type
        ));
    }

    #[test]
    fn evaluates_drawn_tile() {
        let context = GameContext::with_drawn_tile(tile(0));
        let actions = vec![dahai(0)];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(0)));
    }

    #[test]
    fn evaluates_hand_tiles() {
        let context = GameContext::with_hand_tiles(vec![tile(0), tile(4), tile(8)]);
        let actions = vec![dahai(0), dahai(4), dahai(8)];
        assert!(matches!(
            select_discard_action(&context, &actions),
            Some(LegalAction::Dahai { .. })
        ));
    }

    #[test]
    fn returns_first_dahai_of_same_tile_type() {
        let context = GameContext::from_parts(Some(tile(16)), vec![tile(17)]);
        let actions = vec![dahai(17), dahai(16)];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(17)));
    }

    #[test]
    fn prefers_black_five_over_red_of_selected_type() {
        let context = GameContext::from_parts(None, vec![tile(16), tile(17)]);
        let actions = vec![dahai(16), dahai(17)];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(17)));
    }

    #[test]
    fn falls_back_to_red_five_when_only_red_available() {
        let context = GameContext::from_parts(None, vec![tile(16)]);
        let actions = vec![dahai(16)];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(16)));
    }

    #[test]
    fn returns_none_without_context_tiles_even_with_dahai() {
        let context = GameContext::default();
        let actions = vec![dahai(16)];
        assert_eq!(select_discard_action(&context, &actions), None);
    }

    #[test]
    fn returns_none_when_selected_type_has_no_dahai() {
        let context = GameContext::with_hand_tiles(vec![tile(0)]);
        let actions = vec![dahai(4)];
        assert_eq!(select_discard_action(&context, &actions), None);
    }

    #[test]
    fn perfect_tie_avoids_discarding_dora() {
        // 123m 456m 789m 123p + 東(浮き) 西(浮き), ドラ表示 南 -> 西 がドラ
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_dora(Some(tile(116)), hand, vec![tile(112)]);
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108, 116]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "E");
    }

    #[test]
    fn discards_dora_when_it_lowers_shanten() {
        // 5m を切るとテンパイになる形。5m がドラでも向聴を優先して切る
        let hand: Vec<_> = [40u8, 44, 48, 56, 60, 64, 76, 80, 84, 108, 109, 96, 100]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_dora(Some(tile(16)), hand, vec![tile(12)]);
        let actions: Vec<LegalAction> =
            [40u8, 44, 48, 56, 60, 64, 76, 80, 84, 108, 109, 96, 100, 16]
                .iter()
                .map(|&value| dahai(value))
                .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "5m");
    }

    #[test]
    fn prefers_black_five_over_red_with_dora_indicator() {
        // 赤5と通常5が併存する場合は通常5を切る
        let context =
            GameContext::from_parts_with_dora(None, vec![tile(16), tile(17)], vec![tile(12)]);
        let actions = vec![dahai(16), dahai(17)];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(17)));
    }

    fn current_tenpai_regression_context() -> (GameContext, Vec<LegalAction>) {
        current_tenpai_regression_context_with_facts(Default::default(), None, Some(0))
    }

    fn current_tenpai_regression_context_with_facts(
        discards: [Vec<TileId>; 4],
        remaining_tiles: Option<u32>,
        player_id: Option<u8>,
    ) -> (GameContext, Vec<LegalAction>) {
        // 34599m235p345567s。CLI regression と同じ14枚に、自席・河・履歴フリテンを既知として
        // 与え、既存 Reach / Damaten policy と scoring を確定できる局面にする。
        let hand = vec![
            tile(8),
            tile(12),
            tile(17),
            tile(32),
            tile(33),
            tile(40),
            tile(44),
            tile(53),
            tile(80),
            tile(84),
            tile(89),
            tile(90),
            tile(92),
            tile(96),
        ];
        let visible = hand
            .iter()
            .copied()
            .chain(discards.iter().flatten().copied())
            .collect();
        let actions = hand
            .iter()
            .copied()
            .map(|tile| LegalAction::Dahai { tile })
            .chain([LegalAction::Reach])
            .collect();
        let context = GameContext::from_parts_with_table_state(
            None,
            hand,
            vec![],
            TileType::from_mjai_type_str("E").ok(),
            TileType::from_mjai_type_str("N").ok(),
            visible,
            player_id,
            Some(1),
            discards,
            [false; 4],
        )
        .with_table_state_facts(TableStateFacts {
            remaining_tiles,
            ..Default::default()
        })
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });
        (context, actions)
    }

    // #403 の request 688 / 589 の手牌と待ち残枚数を再現する。
    #[test]
    fn current_tenpai_prefers_yaku_over_all_yakuless_waits() {
        for (hand, meld_tiles, extra_visible, dora, seat, winner, loser, loser_remaining) in [
            (
                &[13, 17, 20, 37, 38, 51, 58, 73, 78, 82, 24][..],
                [85, 90, 94],
                55,
                95,
                "N",
                "7m",
                "4m",
                3,
            ),
            (
                &[6, 7, 27, 33, 62, 65, 68, 74, 79, 81, 17][..],
                [96, 102, 104],
                29,
                85,
                "E",
                "5m",
                "9m",
                4,
            ),
        ] {
            let hand = tiles(hand);
            let meld = Meld::new(MeldKind::Chi, tiles(&meld_tiles), Some(tile(meld_tiles[0])));
            let visible = hand
                .iter()
                .copied()
                .chain(meld.tiles().iter().copied())
                .chain([tile(extra_visible), tile(dora)])
                .collect();
            let actions: Vec<_> = hand
                .iter()
                .copied()
                .map(|tile| LegalAction::Dahai { tile })
                .collect();
            let context = GameContext::from_parts_with_melds(
                hand.last().copied(),
                hand[..hand.len() - 1].to_vec(),
                vec![tile(dora)],
                TileType::from_mjai_type_str("S").ok(),
                TileType::from_mjai_type_str(seat).ok(),
                visible,
                Some(0),
                Some(if seat == "E" { 0 } else { 1 }),
                Default::default(),
                [false; 4],
                [vec![meld], vec![], vec![], vec![]],
            )
            .with_history_furiten_facts(HistoryFuritenFacts {
                same_turn: Some(false),
                riichi_missed_win: Some(false),
            });
            let result = select_discard_action_with_diagnostic(
                &context,
                &actions,
                LookaheadDiagnosticScope::None,
            );
            let candidate = |name: &str| {
                result
                    .diagnostic
                    .candidates
                    .iter()
                    .find(|candidate| candidate.evaluation.discard.to_mjai_string() == name)
                    .unwrap()
            };
            let winning = candidate(winner);
            let losing = candidate(loser);
            assert_eq!(
                winning.evaluation.min_shanten_after_discard(),
                TENPAI_SHANTEN
            );
            assert_eq!(
                losing.evaluation.min_shanten_after_discard(),
                TENPAI_SHANTEN
            );
            assert_eq!(winning.evaluation.acceptance_total_remaining(), 3);
            assert_eq!(
                losing.evaluation.acceptance_total_remaining(),
                loser_remaining
            );
            assert!(
                winning
                    .current_tenpai_offense_weighted_total
                    .is_some_and(|value| value > 0)
            );
            assert_eq!(losing.current_tenpai_offense_weighted_total, Some(0));
            assert_eq!(
                losing.comparison_reason,
                bot_logic::DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
            );
            assert!(winning.selected);
            assert_eq!(
                select_discard_action(&context, &actions),
                result.selection.action
            );
        }
    }

    #[test]
    fn current_tenpai_yakuless_zero_requires_all_live_waits_and_an_open_damaten() {
        // 234p 235s 789s 白白 + 234m: 2s切りは4s待ち役なし、5s切りは1s/4s待ち片和了。
        // 4sが全て見えた場合、2s切りは空聴、5s切りは生きた1sのみ役なし。
        for (open, dead_four_s, history_known, round_wind, expected_yakuless, expected_partial) in [
            (true, false, true, Some("E"), Some(0), None),
            (true, true, true, Some("E"), None, Some(0)),
            (true, false, false, Some("E"), None, None),
            (true, false, true, None, None, None),
            (false, false, true, Some("E"), None, None),
        ] {
            let mut hand = tiles(&[40, 44, 48, 76, 80, 96, 100, 104, 124, 125, 88]);
            let meld_tiles = tiles(&[4, 8, 12]);
            let mut visible = hand.clone();
            visible.extend(meld_tiles.iter().copied());
            let melds = if open {
                [
                    vec![Meld::new(MeldKind::Chi, meld_tiles.clone(), Some(tile(4)))],
                    vec![],
                    vec![],
                    vec![],
                ]
            } else {
                hand.extend(meld_tiles);
                Default::default()
            };
            if dead_four_s {
                visible.extend(tiles(&[84, 85, 86, 87]));
            }
            let actions: Vec<_> = hand
                .iter()
                .copied()
                .map(|tile| LegalAction::Dahai { tile })
                .collect();
            let context = GameContext::from_parts_with_melds(
                None,
                hand,
                vec![],
                round_wind.and_then(|wind| TileType::from_mjai_type_str(wind).ok()),
                TileType::from_mjai_type_str("N").ok(),
                visible,
                Some(0),
                Some(1),
                Default::default(),
                [false; 4],
                melds,
            )
            .with_history_furiten_facts(HistoryFuritenFacts {
                same_turn: Some(false),
                riichi_missed_win: history_known.then_some(false),
            });
            let legal = legal_discard_evaluations(&context, &actions);
            let current = current_tenpai_candidate_evaluations(
                &context,
                &legal.tiles,
                &legal.evaluations,
                &actions,
            );
            let metrics = current_tenpai_metrics(&context, &current);
            for (name, expected) in [("2s", expected_yakuless), ("5s", expected_partial)] {
                let index = legal
                    .evaluations
                    .iter()
                    .position(|evaluation| evaluation.discard.to_mjai_string() == name)
                    .unwrap();
                assert_eq!(
                    legal.evaluations[index].min_shanten_after_discard(),
                    TENPAI_SHANTEN
                );
                let offense = current[index].offense.as_ref().unwrap();
                assert_eq!(
                    offense.offense.value.weighted_total(),
                    None,
                    "押し引きの打点は従来どおり"
                );
                assert_eq!(
                    metrics[index].offense_weighted_total, expected,
                    "{name}: open={open}, dead_four_s={dead_four_s}, history_known={history_known}, round_wind={round_wind:?}"
                );
            }
        }
    }

    #[test]
    fn current_tenpai_selection_uses_the_existing_weighted_offense_value() {
        let (context, actions) = current_tenpai_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let candidate = |name: &str| {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == name)
                .expect("candidate exists");
            (&legal.evaluations[index], &current[index])
        };

        let (two_p, two_p_value) = candidate("2p");
        let two_p_wait = two_p_value.wait.as_ref().expect("2p wait");
        let two_p_offense = two_p_value.offense.as_ref().expect("2p offense").offense;
        assert_eq!(two_p.acceptance_total_remaining(), 4);
        assert_eq!(
            two_p_wait.live_waits,
            vec![TileType::from_mjai_type_str("4p").unwrap()]
        );
        assert_eq!(
            two_p_offense.mode,
            crate::offense_value::TenpaiOffenseMode::Reach
        );
        assert_eq!(two_p_offense.value.weighted_total(), Some(20_800));
        assert_eq!(two_p_offense.value.average_total(), Some(5_200));

        let (five_p, five_p_value) = candidate("5p");
        let five_p_wait = five_p_value.wait.as_ref().expect("5p wait");
        let five_p_offense = five_p_value.offense.as_ref().expect("5p offense").offense;
        assert_eq!(five_p.acceptance_total_remaining(), 8);
        assert_eq!(
            five_p_wait.live_waits,
            vec![
                TileType::from_mjai_type_str("1p").unwrap(),
                TileType::from_mjai_type_str("4p").unwrap(),
            ]
        );
        assert_eq!(
            five_p_offense.mode,
            crate::offense_value::TenpaiOffenseMode::Reach
        );
        assert_eq!(five_p_offense.value.weighted_total(), Some(16_000));
        assert_eq!(five_p_offense.value.average_total(), Some(2_000));

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert_eq!(
            result
                .selection
                .evaluation
                .as_ref()
                .map(|value| value.discard),
            Some(TileType::from_mjai_type_str("2p").unwrap())
        );
        assert_eq!(result.selection.tenpai_wait, Some(two_p_wait.clone()));
        assert_eq!(result.selection.tenpai_offense_value, Some(two_p_offense));
        let five_p_diagnostic = result
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "5p")
            .expect("5p diagnostic");
        assert_eq!(
            five_p_diagnostic.comparison_reason,
            bot_logic::DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        );
        // 全候補が非フリテンの cohort では継続評価も self-tsumo 軸も使わない。
        assert!(
            current
                .iter()
                .all(|value| value.continuation_timing.is_none())
        );
        assert!(result.diagnostic.candidates.iter().all(|candidate| {
            candidate.current_tenpai_expected_self_tsumo_value.is_none()
                && candidate
                    .current_tenpai_continuation_self_tsumo_value
                    .is_none()
        }));
    }

    // 全候補が恒常フリテンで、全候補の base offense mode がリーチになる局面。
    fn all_permanent_furiten_context() -> (GameContext, Vec<LegalAction>) {
        current_tenpai_regression_context_with_facts(
            [vec![tile(36), tile(48)], vec![], vec![], vec![]],
            Some(70),
            Some(0),
        )
    }

    #[test]
    fn permanent_furiten_current_tenpai_candidates_use_the_continuation_self_tsumo_value() {
        let (context, actions) = all_permanent_furiten_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let targets: Vec<_> = legal
            .evaluations
            .iter()
            .zip(&current)
            .filter(|(evaluation, _)| evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|(_, value)| {
            value
                .wait
                .as_ref()
                .map(TenpaiWaitAvailability::permanent_furiten)
                == Some(PermanentFuriten::Yes)
                && value.offense.as_ref().map(|offense| offense.offense.mode)
                    == Some(TenpaiOffenseMode::Reach)
                && value.expected_self_tsumo_value.is_some()
        }));
        // 候補値は既存 timing policy が選んだ側の self-tsumo value そのもの。
        assert!(targets.iter().all(|(_, value)| {
            let timing = value
                .continuation_timing
                .expect("継続 timing を評価している");
            timing.self_tsumo_value()
                == match timing.decision {
                    ReachTimingDecision::ReachNow => timing.reach_now,
                    ReachTimingDecision::DeferReach => timing.defer_forced_reach,
                }
        }));

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert_eq!(candidates.len(), 2);
        // 新しい軸を使う cohort では、現在の待ちのままの self-tsumo 軸は使わない。
        assert!(candidates.iter().all(|candidate| {
            candidate.current_tenpai_offense_weighted_total.is_none()
                && candidate.current_tenpai_expected_self_tsumo_value.is_none()
                && candidate
                    .current_tenpai_continuation_self_tsumo_value
                    .is_some()
        }));
        let winner = candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("selected current tenpai candidate");
        let loser = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up current tenpai candidate");
        assert_eq!(winner.evaluation.discard.to_mjai_string(), "2p");
        assert!(
            winner.current_tenpai_continuation_self_tsumo_value
                > loser.current_tenpai_continuation_self_tsumo_value
        );
        assert_eq!(
            loser.comparison_reason,
            bot_logic::DiscardComparisonReason::CurrentTenpaiContinuationSelfTsumoValue
        );
    }

    // 111m 222m 333m 99p 4s 5s5s。打 4s は 9p / 5s シャンポンの四暗刻で、打 5s は 3s6s 待ちの
    // 通常形。河の 9p / 3s でどちらも恒常フリテンになり、cohort は AllPermanentFuriten。
    fn named_yakuman_cohort_context() -> (GameContext, Vec<LegalAction>) {
        let hand: Vec<TileId> = [0u8, 1, 2, 4, 5, 6, 8, 9, 10, 68, 69, 84, 89, 90]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let river: Vec<TileId> = [70u8, 80].iter().map(|&value| tile(value)).collect();
        let visible: Vec<TileId> = hand.iter().chain(river.iter()).copied().collect();
        let actions: Vec<LegalAction> = hand
            .iter()
            .copied()
            .map(|tile| LegalAction::Dahai { tile })
            .chain([LegalAction::Reach])
            .collect();
        let context = GameContext::from_parts_with_table_state(
            None,
            hand,
            vec![],
            TileType::from_mjai_type_str("E").ok(),
            TileType::from_mjai_type_str("N").ok(),
            visible,
            Some(0),
            Some(1),
            [river, vec![], vec![], vec![]],
            [false; 4],
        )
        .with_table_state_facts(TableStateFacts {
            remaining_tiles: Some(70),
            scores: Some([25_000; 4]),
            ..Default::default()
        })
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });

        (context, actions)
    }

    #[test]
    fn a_named_yakuman_damaten_candidate_disables_the_continuation_axis_for_the_cohort() {
        // 恒常フリテンの named 役満候補は offense mode ではリーチだが、実際の base policy は
        // categorical rule でダマを選ぶ。リーチとダマが混ざる cohort なので、cohort 全体で
        // 継続軸を使わず既存の self-tsumo 軸へ落とす。
        let (context, actions) = named_yakuman_cohort_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let candidate = |discard: &str| {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
                .expect("candidate exists");
            &current[index]
        };
        let targets: Vec<_> = legal
            .evaluations
            .iter()
            .zip(&current)
            .filter(|(evaluation, _)| evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();

        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|(_, value)| {
            value
                .wait
                .as_ref()
                .map(TenpaiWaitAvailability::permanent_furiten)
                == Some(PermanentFuriten::Yes)
                && value.offense.as_ref().map(|offense| offense.offense.mode)
                    == Some(TenpaiOffenseMode::Reach)
        }));
        // offense mode はリーチでも、その前段の categorical rule がダマを選ぶ候補。
        assert!(!candidate("4s").base_selects_reach);
        assert!(candidate("5s").base_selects_reach);
        // 対象外の cohort なので、継続評価そのものを1件も走らせない。
        assert!(
            current
                .iter()
                .all(|value| value.continuation_timing.is_none())
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert!(candidates.iter().all(|candidate| {
            candidate
                .current_tenpai_continuation_self_tsumo_value
                .is_none()
                && candidate.current_tenpai_expected_self_tsumo_value.is_some()
                && candidate.comparison_reason
                    != bot_logic::DiscardComparisonReason::CurrentTenpaiContinuationSelfTsumoValue
        }));
        let loser = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up current tenpai candidate");
        assert_eq!(
            loser.comparison_reason,
            bot_logic::DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        );

        // 選ばれた named 役満候補には継続 timing が付かず、後段の base policy も従来どおり。
        assert_eq!(result.selection.tenpai_reach_timing, None);
        let reach = crate::agents::NodocchiAgent::diagnose_with_options(
            &context,
            &actions,
            crate::agents::DiagnosticOptions::NONE,
        )
        .reach
        .expect("リーチ判断がある");

        assert_eq!(reach.selected_discard, result.selection.action);
        assert_eq!(
            reach.selected_discard.as_ref().map(|action| match action {
                LegalAction::Dahai { tile } => tile.tile_type().to_mjai_string(),
                _ => panic!("expected dahai"),
            }),
            Some("4s".to_string())
        );
        assert_eq!(reach.reason, ReachDecisionReason::NamedYakumanDamaten);
        assert_eq!(reach.timing, None);
    }

    #[test]
    fn base_damaten_current_tenpai_candidates_keep_the_expected_self_tsumo_axis() {
        // 合法手にリーチが無ければ base offense mode はダマ。リーチ timing の比較対象ではない
        // ので継続評価そのものを構築せず、現在の待ちのままの self-tsumo 軸を維持する。
        let (context, actions) = all_permanent_furiten_context();
        let actions: Vec<_> = actions
            .into_iter()
            .filter(|action| !matches!(action, LegalAction::Reach))
            .collect();
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        assert!(current.iter().all(|value| {
            value.continuation_timing.is_none()
                && value.offense.as_ref().map(|offense| offense.offense.mode)
                    != Some(TenpaiOffenseMode::Reach)
        }));

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|candidate| {
            candidate
                .current_tenpai_continuation_self_tsumo_value
                .is_none()
                && candidate.current_tenpai_expected_self_tsumo_value.is_some()
        }));
        let loser = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up current tenpai candidate");
        assert_eq!(
            loser.comparison_reason,
            bot_logic::DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        );
    }

    #[test]
    fn the_selected_candidate_reach_timing_reuses_the_comparator_continuation() {
        // 候補比較が評価した継続 timing は選択結果へそのまま乗り、後段の Reach timing は同じ
        // 候補の2手先評価をやり直さずその値を使う。
        let (context, actions) = all_permanent_furiten_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let selected = best_discard_selection_index_with_metrics(
            &legal.evaluations,
            &selection_forward_metrics(&context, &legal.tiles, &legal.evaluations),
            &current_tenpai_metrics(&context, &current),
        )
        .expect("selected candidate");
        let comparator_timing = current[selected]
            .continuation_timing
            .expect("選択済み候補の継続 timing");

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.tenpai_reach_timing, Some(comparator_timing));

        let diagnostic = crate::agents::NodocchiAgent::diagnose_with_options(
            &context,
            &actions,
            crate::agents::DiagnosticOptions::NONE,
        );
        let reach = diagnostic.reach.expect("リーチ判断がある");

        assert_eq!(reach.timing, Some(comparator_timing));
        assert_eq!(
            comparator_timing.reason,
            crate::reach_policy::ReachTimingReason::PermanentFuritenSelfTsumo
        );
    }

    #[test]
    fn a_single_current_tenpai_candidate_falls_back_to_the_selected_candidate_timing() {
        // 現在聴牌候補が1件だけなら候補比較そのものが不要なので、継続評価も走らない。後段の
        // Reach timing は従来どおり選択済み1候補について評価する。
        let (context, actions) = all_permanent_furiten_context();
        let selected_discard = select_discard_action(&context, &actions).expect("打牌を選んでいる");
        let actions: Vec<_> = actions
            .into_iter()
            .filter(|action| matches!(action, LegalAction::Reach) || action == &selected_discard)
            .collect();

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.action, Some(selected_discard));
        assert_eq!(selection.tenpai_reach_timing, None);

        let diagnostic = crate::agents::NodocchiAgent::diagnose_with_options(
            &context,
            &actions,
            crate::agents::DiagnosticOptions::NONE,
        );
        let timing = diagnostic
            .reach
            .expect("リーチ判断がある")
            .timing
            .expect("base policy がリーチを選んでいる");

        assert_eq!(
            timing.reason,
            crate::reach_policy::ReachTimingReason::PermanentFuritenSelfTsumo
        );
        assert!(timing.reach_now.is_some(), "{timing:?}");
        assert!(timing.defer_forced_reach.is_some(), "{timing:?}");
    }

    #[test]
    fn mixed_current_tenpai_candidates_compare_only_expected_self_tsumo_value() {
        // 打5pの1p/4p待ちだけが1pの恒常フリテン。打2pの4p待ちは非フリテンのまま。
        let (context, actions) = current_tenpai_regression_context_with_facts(
            [vec![tile(36)], vec![], vec![], vec![]],
            Some(70),
            Some(0),
        );
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let value = |discard: &str| {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
                .expect("candidate exists");
            &current[index]
        };
        assert_eq!(
            value("2p")
                .wait
                .as_ref()
                .map(TenpaiWaitAvailability::permanent_furiten),
            Some(PermanentFuriten::No)
        );
        assert_eq!(
            value("5p")
                .wait
                .as_ref()
                .map(TenpaiWaitAvailability::permanent_furiten),
            Some(PermanentFuriten::Yes)
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        // 恒常フリテンと非フリテンが混ざる cohort では継続評価そのものを構築しない。
        assert!(
            current
                .iter()
                .all(|value| value.continuation_timing.is_none())
        );
        assert!(candidates.iter().all(|candidate| {
            candidate.current_tenpai_offense_weighted_total.is_none()
                && candidate.current_tenpai_expected_self_tsumo_value.is_some()
                && candidate
                    .current_tenpai_continuation_self_tsumo_value
                    .is_none()
        }));
        let winner = candidates
            .iter()
            .find(|candidate| candidate.selected)
            .expect("selected current tenpai candidate");
        let loser = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up current tenpai candidate");
        assert_eq!(winner.evaluation.discard.to_mjai_string(), "2p");
        assert!(
            winner.current_tenpai_expected_self_tsumo_value
                > loser.current_tenpai_expected_self_tsumo_value
        );
        assert_eq!(
            loser.comparison_reason,
            bot_logic::DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        );
    }

    #[test]
    fn unknown_current_tenpai_self_tsumo_value_disables_the_axis_for_the_cohort() {
        let (context, actions) = current_tenpai_regression_context_with_facts(
            [vec![tile(36)], vec![], vec![], vec![]],
            None,
            Some(0),
        );
        // 残り自摸機会が確定しないと継続比較のどの値も確定しないので、継続評価そのものを
        // 走らせない。
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        assert!(
            current
                .iter()
                .all(|value| value.continuation_timing.is_none())
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert!(candidates.iter().all(|candidate| {
            candidate.current_tenpai_offense_weighted_total.is_none()
                && candidate.current_tenpai_expected_self_tsumo_value.is_none()
                && candidate
                    .current_tenpai_continuation_self_tsumo_value
                    .is_none()
                && candidate.comparison_reason
                    != bot_logic::DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        }));
    }

    #[test]
    fn unknown_permanent_furiten_does_not_enable_the_current_tenpai_self_tsumo_axis() {
        let (context, actions) =
            current_tenpai_regression_context_with_facts(Default::default(), Some(70), None);
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        assert!(
            current
                .iter()
                .filter_map(|candidate| candidate.wait.as_ref())
                .all(|wait| wait.permanent_furiten() == PermanentFuriten::Unknown)
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert!(result.diagnostic.candidates.iter().all(|candidate| {
            candidate.current_tenpai_expected_self_tsumo_value.is_none()
                && candidate.comparison_reason
                    != bot_logic::DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        }));
    }

    #[test]
    fn current_tenpai_hit_probability_shares_the_expected_value_terminal() {
        let (context, actions) = current_tenpai_regression_context_with_facts(
            [vec![tile(36)], vec![], vec![], vec![]],
            Some(70),
            Some(0),
        );
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let index = legal
            .evaluations
            .iter()
            .position(|evaluation| evaluation.discard.to_mjai_string() == "2p")
            .expect("2p candidate");
        let evaluation = &legal.evaluations[index];
        let candidate = &current[index];
        let wait = candidate.wait.as_ref().expect("tenpai wait");
        let mode = candidate.offense.as_ref().expect("offense").offense.mode;
        let facts = lookahead_inputs(
            &context,
            &legal.tiles,
            &ProductionProspectiveValuator::new(&context),
            LookaheadDiagnosticScope::None,
        )
        .self_tsumo_facts()
        .expect("self-tsumo facts");
        let hands = tenpai_completed_hands_after_discard(&context, evaluation, wait)
            .expect("completed hands");
        let terminal = tenpai_tsumo_value_from_hands(
            &context,
            &hands,
            crate::offense_value::TenpaiScoringMode::current(&context, mode),
        )
        .expect("tsumo scoring");

        assert_eq!(
            candidate.expected_self_tsumo_value,
            Some(terminal.expected_payment(facts.unknown_tiles, facts.own_future_draws))
        );
        assert_eq!(
            candidate.self_tsumo_hit_probability,
            Some(tsumo_hit_probability(
                facts.unknown_tiles,
                terminal.winning_remaining,
                facts.own_future_draws,
            ))
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let diagnostic = result
            .diagnostic
            .candidates
            .iter()
            .find(|diagnostic| diagnostic.evaluation.discard.to_mjai_string() == "2p")
            .expect("2p diagnostic");
        assert_eq!(
            diagnostic.current_tenpai_self_tsumo_hit_probability,
            candidate.self_tsumo_hit_probability
        );
    }

    #[test]
    fn the_ron_axis_cohort_still_observes_the_current_tenpai_hit_probability() {
        // 非フリテン cohort は既存 Ron 軸のままで、期待支払いは軸解決で落ちる。診断専用の
        // 確率だけは落とさず、打点軸で選んだ候補の和了確率も観測できる。
        let (context, actions) =
            current_tenpai_regression_context_with_facts(Default::default(), Some(70), Some(0));
        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates: Vec<_> = result
            .diagnostic
            .candidates
            .iter()
            .filter(|candidate| candidate.evaluation.min_shanten_after_discard() == TENPAI_SHANTEN)
            .collect();
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|candidate| {
            candidate.current_tenpai_offense_weighted_total.is_some()
                && candidate.current_tenpai_expected_self_tsumo_value.is_none()
                && candidate
                    .current_tenpai_self_tsumo_hit_probability
                    .is_some()
        }));
        assert!(candidates.iter().any(|candidate| {
            candidate.comparison_reason
                == bot_logic::DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        }));
    }

    #[test]
    fn unknown_self_tsumo_facts_leave_the_current_tenpai_hit_probability_unknown() {
        let (context, actions) = current_tenpai_regression_context_with_facts(
            [vec![tile(36)], vec![], vec![], vec![]],
            None,
            Some(0),
        );
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        assert!(
            current
                .iter()
                .all(|candidate| candidate.self_tsumo_hit_probability.is_none())
        );

        let result = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert!(result.diagnostic.candidates.iter().all(|candidate| {
            candidate
                .current_tenpai_self_tsumo_hit_probability
                .is_none()
        }));
    }

    #[test]
    fn current_tenpai_self_tsumo_uses_the_production_base_mode() {
        let (context, actions) = current_tenpai_regression_context_with_facts(
            [vec![tile(36)], vec![], vec![], vec![]],
            Some(70),
            Some(0),
        );
        let legal = legal_discard_evaluations(&context, &actions);
        let current = current_tenpai_candidate_evaluations(
            &context,
            &legal.tiles,
            &legal.evaluations,
            &actions,
        );
        let index = legal
            .evaluations
            .iter()
            .position(|evaluation| evaluation.discard.to_mjai_string() == "2p")
            .expect("2p candidate");
        let evaluation = &legal.evaluations[index];
        let candidate = &current[index];
        let wait = candidate.wait.as_ref().expect("tenpai wait");
        let mode = candidate.offense.as_ref().expect("offense").offense.mode;
        assert_eq!(mode, crate::offense_value::TenpaiOffenseMode::Reach);
        let facts = lookahead_inputs(
            &context,
            &legal.tiles,
            &ProductionProspectiveValuator::new(&context),
            LookaheadDiagnosticScope::None,
        )
        .self_tsumo_facts()
        .expect("self-tsumo facts");
        let hands = tenpai_completed_hands_after_discard(&context, evaluation, wait)
            .expect("completed hands");
        let expected = |mode| {
            tenpai_tsumo_value_from_hands(
                &context,
                &hands,
                crate::offense_value::TenpaiScoringMode::current(&context, mode),
            )
            .map(|value| value.expected_payment(facts.unknown_tiles, facts.own_future_draws))
        };

        assert_eq!(candidate.expected_self_tsumo_value, expected(mode));
        assert_ne!(
            candidate.expected_self_tsumo_value,
            expected(crate::offense_value::TenpaiOffenseMode::Damaten)
        );

        // Reach が合法でない同じ局面は production base policy が Damaten を選ぶ。候補比較は
        // Reach timing を呼ばず、この base mode を Tsumo baseline へそのまま反映する。
        let damaten_actions: Vec<_> = actions
            .iter()
            .filter(|action| !matches!(action, LegalAction::Reach))
            .cloned()
            .collect();
        let damaten_legal = legal_discard_evaluations(&context, &damaten_actions);
        let damaten_current = current_tenpai_candidate_evaluations(
            &context,
            &damaten_legal.tiles,
            &damaten_legal.evaluations,
            &damaten_actions,
        );
        let damaten_index = damaten_legal
            .evaluations
            .iter()
            .position(|evaluation| evaluation.discard.to_mjai_string() == "2p")
            .expect("2p candidate");
        let damaten_candidate = &damaten_current[damaten_index];
        assert_eq!(
            damaten_candidate
                .offense
                .as_ref()
                .expect("offense")
                .offense
                .mode,
            crate::offense_value::TenpaiOffenseMode::Damaten
        );
        assert_eq!(
            damaten_candidate.expected_self_tsumo_value,
            expected(crate::offense_value::TenpaiOffenseMode::Damaten)
        );
    }

    #[test]
    fn empty_tiles_yield_no_action_with_dora() {
        let context = GameContext::from_parts_with_dora(None, vec![], vec![tile(12)]);
        let actions = vec![dahai(0)];
        assert_eq!(select_discard_action(&context, &actions), None);
    }

    #[test]
    fn perfect_tie_keeps_value_honor() {
        // 123m 456m 789m 123p + 中(浮き) 北(浮き)。役牌でない北を切る
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 132]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context =
            GameContext::from_parts_with_context(Some(tile(120)), hand, vec![], None, None);
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 132, 120]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "N");
    }

    #[test]
    fn round_wind_makes_wind_harder_to_discard() {
        // 東場。孤立した東(場風)と北(客風)では、役牌でない北を切る
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_context(
            Some(tile(120)),
            hand,
            vec![],
            Some(bot_logic::TileType::new(27).unwrap()),
            Some(bot_logic::TileType::new(28).unwrap()),
        );
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108, 120]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "N");
    }

    #[test]
    fn double_wind_kept_over_single_value_honor() {
        // 東場東家。ダブル東(場風かつ自風)と中(単役牌)では中を切る
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_context(
            Some(tile(132)),
            hand,
            vec![],
            Some(bot_logic::TileType::new(27).unwrap()),
            Some(bot_logic::TileType::new(27).unwrap()),
        );
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108, 132]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "C");
    }

    #[test]
    fn shanten_outranks_value_honor() {
        // 中を切るとテンパイ。中が役牌でも向聴を優先して切る
        let hand: Vec<_> = [40u8, 44, 48, 56, 60, 64, 76, 80, 84, 108, 109, 96, 100]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_context(
            Some(tile(132)),
            hand,
            vec![],
            Some(bot_logic::TileType::new(27).unwrap()),
            Some(bot_logic::TileType::new(28).unwrap()),
        );
        let actions: Vec<LegalAction> =
            [40u8, 44, 48, 56, 60, 64, 76, 80, 84, 108, 109, 96, 100, 132]
                .iter()
                .map(|&value| dahai(value))
                .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "C");
    }

    #[test]
    fn dora_outranks_value_honor() {
        // 中(役牌・非ドラ)と北(客風・ドラ)。ドラを温存し中を切る
        // ドラ表示 西 -> 北 がドラ
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 132]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_context(
            Some(tile(120)),
            hand,
            vec![tile(116)],
            Some(bot_logic::TileType::new(27).unwrap()),
            Some(bot_logic::TileType::new(28).unwrap()),
        );
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 132, 120]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "C");
    }

    fn tiles(values: &[u8]) -> Vec<TileId> {
        values.iter().map(|&value| tile(value)).collect()
    }

    #[test]
    fn uses_visible_tiles_when_present() {
        let hand = tiles(&[0, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36]);
        let mut visible = hand.clone();
        visible.extend(tiles(&[68, 69, 70, 71]));
        let context = GameContext::from_parts_with_visible_tiles(
            Some(tile(68)),
            hand,
            vec![],
            None,
            None,
            visible,
        );
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36, 68]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "9p");
    }

    #[test]
    fn empty_visible_tiles_falls_back_to_context_path() {
        let hand = tiles(&[0, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36]);
        let context =
            GameContext::from_parts_with_context(Some(tile(68)), hand, vec![], None, None);
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36, 68]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        let selected = select_discard_action(&context, &actions).unwrap();
        let LegalAction::Dahai { tile } = selected else {
            panic!("expected dahai");
        };
        assert_eq!(tile.tile_type().to_mjai_string(), "1p");
    }

    // 合法候補集合と前方集計値から診断と選択を作り、診断の selected と選択結果が一致することを
    // 確認する。本番経路と同じ helper だけを通す。
    fn assert_diagnostic_selection_matches(context: &GameContext, actions: &[LegalAction]) {
        let legal = legal_discard_evaluations(context, actions);
        let tenpai_wait = selection_forward_metrics(context, &legal.tiles, &legal.evaluations);
        let current_tenpai = current_tenpai_candidate_evaluations(
            context,
            &legal.tiles,
            &legal.evaluations,
            actions,
        );

        let two_shanten = TwoShantenProductionSelection::default();
        let diagnostic = diagnose_legal_evaluations(
            context,
            &legal,
            &tenpai_wait,
            &current_tenpai,
            &two_shanten,
            &[],
            &IishantenStableOrderFallback::default(),
        );
        let selection = selection_from_legal_evaluations(
            context,
            &legal,
            &tenpai_wait,
            &current_tenpai,
            &two_shanten,
            &[],
            &IishantenStableOrderFallback::default(),
            actions,
        );

        assert_eq!(diagnostic.selected, selection.evaluation);
        assert!(diagnostic.selected.is_some());
    }

    #[test]
    fn diagnostic_selection_matches_best_on_legal_candidates() {
        // 診断の selected と通常経路の選択結果が、同じ合法候補一覧に対して一致することを
        // 確認する。グローバル subscriber に依存しない。
        let hand_values = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts_with_context(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
            vec![tile(12)],
            Some(bot_logic::TileType::new(27).unwrap()),
            Some(bot_logic::TileType::new(28).unwrap()),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        assert_diagnostic_selection_matches(&context, &actions);
    }

    #[test]
    fn diagnostic_selection_matches_best_on_legal_candidates_with_visible_tiles() {
        let hand = tiles(&[0, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36]);
        let mut visible = hand.clone();
        visible.extend(tiles(&[68, 69, 70, 71]));
        let context = GameContext::from_parts_with_visible_tiles(
            Some(tile(68)),
            hand,
            vec![],
            None,
            None,
            visible,
        );
        let actions: Vec<LegalAction> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36, 68]
            .iter()
            .map(|&value| dahai(value))
            .collect();

        assert_diagnostic_selection_matches(&context, &actions);
    }

    #[test]
    fn acceptance_tile_diagnostic_preserves_all_shanten_kinds() {
        use bot_logic::{AcceptanceTile, Shanten, TileType};

        let source = AcceptanceTile {
            tile: TileType::from_mjai_type_str("5mr").unwrap(),
            remaining: 3,
            shanten_after_draw: EffectiveShanten::Concealed(Shanten {
                standard: 1,
                chiitoitsu: 2,
                kokushi: 5,
            }),
        };
        let before = source;

        let (tile, remaining, standard, chiitoitsu, kokushi, min) =
            acceptance_tile_diagnostic(&source);

        assert_eq!(tile, "5m");
        assert_eq!(remaining, 3);
        assert_eq!(standard, 1);
        assert_eq!(chiitoitsu, Some(2));
        assert_eq!(kokushi, Some(5));
        assert_eq!(min, 1);
        assert_eq!(source, before);
    }

    #[test]
    fn acceptance_tile_diagnostic_omits_chiitoitsu_and_kokushi_with_fixed_melds() {
        // 副露済み面子がある場合、七対子・国士の向聴数は存在しないので sentinel を出さない。
        use bot_logic::{AcceptanceTile, TileType};

        let source = AcceptanceTile {
            tile: TileType::from_mjai_type_str("5p").unwrap(),
            remaining: 4,
            shanten_after_draw: EffectiveShanten::Melded { standard: -1 },
        };

        let (_, _, standard, chiitoitsu, kokushi, min) = acceptance_tile_diagnostic(&source);

        assert_eq!(standard, -1);
        assert_eq!(chiitoitsu, None);
        assert_eq!(kokushi, None);
        assert_eq!(min, -1);
    }

    #[test]
    fn evaluation_carries_iishanten_shape_after_discard() {
        // 完全一向聴(1m2m3m4m5m6m EE 2p3p 5s6s C)へ余分な 1s を加えた14枚。
        // 1s を切ると完全一向聴へ戻るので、候補評価が Complete を保持する。
        use bot_logic::IishantenShape;

        let hand = tiles(&[0, 4, 8, 12, 17, 20, 108, 109, 40, 44, 88, 92, 132, 72]);
        let context = GameContext::from_parts(None, hand);
        let all_tiles = context.hand_tiles().to_vec();

        let evaluations = evaluate_discard_candidates(&context, &all_tiles);
        let one_s = evaluations
            .iter()
            .find(|evaluation| evaluation.discard == tile(72).tile_type())
            .unwrap();
        assert_eq!(
            one_s.standard_iishanten_shape_after_discard,
            IishantenShape::Complete
        );
    }

    #[test]
    fn does_not_select_non_dahai_actions() {
        let context = GameContext::with_drawn_tile(tile(0));
        let actions = vec![
            LegalAction::Hora,
            LegalAction::Reach,
            LegalAction::Ryukyoku,
            LegalAction::None,
            dahai(0),
        ];
        assert_eq!(select_discard_action(&context, &actions), Some(dahai(0)));
    }

    #[test]
    fn public_action_matches_internal_helper_action() {
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(select_discard_action(&context, &actions), selection.action);
    }

    #[test]
    fn internal_helper_evaluation_matches_best_selector_when_all_legal() {
        // 全牌種が合法な場合は、合法候補への絞り込み後も汎用 best selector と一致する。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let expected = select_best_normal_discard_evaluation(&context, &tiles, &actions);

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.evaluation, expected);
        assert!(selection.evaluation.is_some());
    }

    // 合法 Dahai がある選択では、evaluation と action の TileType が常に一致する。
    fn assert_evaluation_action_types_match(selection: &DiscardActionSelection) {
        let evaluation_type = selection
            .evaluation
            .as_ref()
            .map(|evaluation| evaluation.discard);
        let action_type = selection.action.as_ref().and_then(|action| match action {
            LegalAction::Dahai { tile } => Some(tile.tile_type()),
            _ => None,
        });
        assert_eq!(evaluation_type, action_type);
    }

    #[test]
    fn evaluation_and_action_tile_types_always_match() {
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert!(selection.evaluation.is_some());
        assert!(selection.action.is_some());
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn excludes_illegal_global_best_and_picks_best_legal_candidate() {
        // 全体最善候補(浮いた W)が合法 Dahai に含まれない場合、その非合法候補は使わず、
        // 合法候補の中の最善(5s)を選ぶ。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();

        let all = evaluate_discard_candidates(&context, &tiles);
        let global_best = select_best_one_step_evaluation(&all).unwrap().discard;

        // 全体最善(W=116)を除外し、他の牌種だけを合法にする。
        let actions: Vec<LegalAction> = hand_values.iter().map(|&value| dahai(value)).collect();
        assert!(legal_dahai_tile_for_type(global_best, &actions).is_none());

        let expected_best = select_best_one_step_evaluation(&retain_legal_dahai_evaluations(
            evaluate_discard_candidates(&context, &tiles),
            &actions,
            context.dora_indicators(),
        ))
        .unwrap()
        .clone();

        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.evaluation.as_ref(), Some(&expected_best));
        assert_ne!(selection.evaluation.as_ref().unwrap().discard, global_best);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn respects_tsumogiri_constraint_when_only_drawn_tile_is_legal() {
        // 手牌には複数の打牌候補があるが、合法 Dahai はツモ牌(5s)だけ。
        // 全体最善(浮いた W)は手牌内の非合法牌なので使わず、ツモ切りの評価を返す。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 116];
        let context = GameContext::from_parts(
            Some(tile(89)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let global_best =
            select_best_one_step_evaluation(&evaluate_discard_candidates(&context, &tiles))
                .unwrap()
                .discard;
        assert_ne!(global_best, tile(89).tile_type());

        let actions = vec![dahai(89)];
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(
            selection.evaluation.as_ref().unwrap().discard,
            tile(89).tile_type()
        );
        assert_eq!(selection.action, Some(dahai(89)));
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn single_legal_type_is_selected_regardless_of_evaluation() {
        // 合法 Dahai が 1 種類(1m)だけなら、評価上の優劣にかかわらずその牌種を選ぶ。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 116];
        let context = GameContext::from_parts(
            Some(tile(89)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions = vec![dahai(0)];
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(
            selection.evaluation.as_ref().unwrap().discard,
            tile(0).tile_type()
        );
        assert_eq!(selection.action, Some(dahai(0)));
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn duplicate_same_type_dahai_does_not_duplicate_evaluations() {
        // 赤5m と通常5m の両方が合法でも、5m の評価候補は1件だけ。
        let hand = tiles(&[16, 17, 0, 4]);
        let context = GameContext::from_parts(None, hand);
        let tiles_all: Vec<_> = context.hand_tiles().to_vec();
        let actions = vec![dahai(16), dahai(17), dahai(0), dahai(4)];

        let all = evaluate_discard_candidates(&context, &tiles_all);
        let legal =
            retain_legal_dahai_evaluations(all.clone(), &actions, context.dora_indicators());

        let five_type = tile(17).tile_type();
        assert_eq!(legal.iter().filter(|e| e.discard == five_type).count(), 1);
        // 3牌種(5m,1m,2m)がすべて合法なので、絞り込みで件数は変わらない。
        assert_eq!(legal.len(), all.len());
    }

    #[test]
    fn internal_helper_prefers_black_five_over_red() {
        let context = GameContext::from_parts(None, vec![tile(16), tile(17)]);
        let actions = vec![dahai(16), dahai(17)];
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.action, Some(dahai(17)));
    }

    #[test]
    fn internal_helper_falls_back_to_red_five() {
        let context = GameContext::from_parts(None, vec![tile(16)]);
        let actions = vec![dahai(16)];
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.action, Some(dahai(16)));
    }

    #[test]
    fn reports_none_evaluation_and_action_without_legal_dahai() {
        // 合法 Dahai の牌種(1m)が無い場合、evaluation も action も None にする。
        // 以前は evaluation == Some / action == None を許容していたが、その状態は廃止する。
        let context = GameContext::with_hand_tiles(vec![tile(0)]);
        let actions = vec![dahai(4)];
        let selection = select_discard_action_with_evaluation(&context, &actions);
        assert_eq!(selection.evaluation, None);
        assert_eq!(selection.action, None);
    }

    #[test]
    fn red_five_only_legal_marks_evaluation_as_red() {
        // 赤5m(16)と通常5m(17)を所持するが、合法 Dahai は赤5mだけ。
        // 評価も赤5mの物理牌情報に合わせる。
        let context = GameContext::from_parts(None, vec![tile(16), tile(17)]);
        let actions = vec![dahai(16)];
        let selection = select_discard_action_with_evaluation(&context, &actions);

        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(selection.action, Some(dahai(16)));
        assert_eq!(evaluation.discard, tile(16).tile_type());
        assert!(evaluation.discards_red_five);
        assert_eq!(evaluation.discarded_dora_count, 1);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn black_five_only_legal_keeps_evaluation_non_red() {
        // 赤5mと通常5mを所持するが、合法 Dahai は通常5mだけ。赤ドラ分は含めない。
        let context = GameContext::from_parts(None, vec![tile(16), tile(17)]);
        let actions = vec![dahai(17)];
        let selection = select_discard_action_with_evaluation(&context, &actions);

        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(selection.action, Some(dahai(17)));
        assert_eq!(evaluation.discard, tile(17).tile_type());
        assert!(!evaluation.discards_red_five);
        assert_eq!(evaluation.discarded_dora_count, 0);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn both_fives_legal_prefers_black_five() {
        // 赤5mと通常5mの両方が合法なら通常5mを優先し、評価も通常5mに合わせる。
        let context = GameContext::from_parts(None, vec![tile(16), tile(17)]);
        let actions = vec![dahai(16), dahai(17)];
        let selection = select_discard_action_with_evaluation(&context, &actions);

        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(selection.action, Some(dahai(17)));
        assert!(!evaluation.discards_red_five);
        assert_eq!(evaluation.discarded_dora_count, 0);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn red_five_only_legal_counts_indicator_and_red_dora() {
        // 4m(12)をドラ表示牌にすると5mがドラ。赤5mだけが合法なら表示牌ドラ+赤ドラの2枚。
        let context =
            GameContext::from_parts_with_dora(None, vec![tile(16), tile(17)], vec![tile(12)]);
        let actions = vec![dahai(16)];
        let selection = select_discard_action_with_evaluation(&context, &actions);

        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(selection.action, Some(dahai(16)));
        assert!(evaluation.discards_red_five);
        assert_eq!(evaluation.discarded_dora_count, 2);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn both_fives_legal_with_dora_indicator_counts_indicator_only() {
        // 5mがドラでも両方合法なら通常5mを優先し、赤ドラ分は含めず表示牌ドラのみ。
        let context =
            GameContext::from_parts_with_dora(None, vec![tile(16), tile(17)], vec![tile(12)]);
        let actions = vec![dahai(16), dahai(17)];
        let selection = select_discard_action_with_evaluation(&context, &actions);

        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(selection.action, Some(dahai(17)));
        assert!(!evaluation.discards_red_five);
        assert_eq!(evaluation.discarded_dora_count, 1);
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn legal_evaluations_carry_corrected_physical_fields_before_diagnostic() {
        // 診断 report へ渡す直前の評価(retain 後)が、赤5だけ合法のとき赤5の物理牌情報を持つ。
        let context =
            GameContext::from_parts_with_dora(None, vec![tile(16), tile(17)], vec![tile(12)]);
        let actions = vec![dahai(16)];
        let tiles = context.hand_tiles().to_vec();

        let legal = retain_legal_dahai_evaluations(
            evaluate_discard_candidates(&context, &tiles),
            &actions,
            context.dora_indicators(),
        );

        let five = legal
            .iter()
            .find(|evaluation| evaluation.discard == tile(16).tile_type())
            .unwrap();
        assert!(five.discards_red_five);
        assert_eq!(five.discarded_dora_count, 2);
    }

    // ---- 1向聴の weighted tenpai wait ----

    // 12m 68m 444p 5p 789p 567s の門前14枚。
    //
    // 打 5p は 12m の辺張と 68m の嵌張を残して受け入れが最も広く、打 1m は 45p の両面を残して
    // テンパイ後の待ちが広くなる。1手評価だけなら受け入れの多い 5p が選ばれる。
    pub(crate) const IISHANTEN_WAIT_TILES: [u8; 14] =
        [0, 4, 20, 28, 48, 49, 50, 53, 60, 64, 68, 89, 92, 96];

    pub(crate) fn iishanten_wait_context() -> GameContext {
        let tiles: Vec<_> = IISHANTEN_WAIT_TILES
            .iter()
            .map(|&value| tile(value))
            .collect();
        let (hand, drawn) = tiles.split_at(IISHANTEN_WAIT_TILES.len() - 1);
        GameContext::from_parts_with_visible_tiles(
            Some(drawn[0]),
            hand.to_vec(),
            vec![],
            None,
            None,
            tiles.clone(),
        )
    }

    // 手牌とツモ牌の物理牌一覧。合法 Dahai を受け取らない入口の検証で使う。
    pub(crate) fn iishanten_wait_tiles() -> Vec<TileId> {
        IISHANTEN_WAIT_TILES
            .iter()
            .map(|&value| tile(value))
            .collect()
    }

    // 1手評価だけで選ぶ best。通常打牌 selection との違いを固定するための検証用 helper で、
    // 副露済み面子数は本番評価と同じ値を使う。
    pub(crate) fn one_step_best_evaluation(
        context: &GameContext,
        tiles: &[TileId],
    ) -> Option<DiscardEvaluation> {
        select_best_one_step_discard_evaluation_with_fixed_meld_count(
            context,
            tiles,
            evaluation_fixed_meld_count(context),
            &[],
        )
    }

    // 検証対象の2候補だけを合法にする。1向聴を維持する候補が複数あるので前方評価は走る。
    fn iishanten_wait_actions() -> Vec<LegalAction> {
        vec![dahai(0), dahai(53)]
    }

    #[test]
    fn standalone_normal_discard_evaluation_uses_the_weighted_tenpai_wait() {
        // 合法 Dahai を制限せず、手牌から切れる全打牌候補を対象にした1向聴局面。
        let context = iishanten_wait_context();
        let tiles = iishanten_wait_tiles();

        let one_step = one_step_best_evaluation(&context, &tiles).expect("1手評価の best");
        let normal =
            select_best_normal_discard_evaluation(&context, &tiles, &[]).expect("通常打牌の best");

        assert_eq!(one_step.min_shanten_after_discard(), 1);
        assert_eq!(normal.min_shanten_after_discard(), 1);
        // 1手比較だけなら受け入れの多い候補、weighted wait 込みなら別候補が勝つ局面である。
        assert_ne!(normal.discard, one_step.discard);
        assert!(one_step.acceptance_total_remaining() > normal.acceptance_total_remaining());
    }

    #[test]
    fn standalone_normal_discard_evaluation_matches_the_legal_selection() {
        // 全打牌候補が合法な局面では、合法 Dahai 付きの通常打牌選択と同じ評価になる。
        let context = iishanten_wait_context();
        let actions: Vec<LegalAction> = IISHANTEN_WAIT_TILES
            .iter()
            .map(|&value| dahai(value))
            .collect();

        assert_eq!(
            select_discard_action_with_evaluation(&context, &actions).evaluation,
            select_best_normal_discard_evaluation(&context, &iishanten_wait_tiles(), &actions,),
        );
    }

    #[test]
    fn weighted_tenpai_wait_outranks_the_current_acceptance() {
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();

        let legal = legal_discard_evaluations(&context, &actions);
        // 1手評価だけなら受け入れの多い候補が選ばれる局面である。
        let one_step = select_best_one_step_evaluation(&legal.evaluations)
            .unwrap()
            .clone();

        let selection = select_discard_action_with_evaluation(&context, &actions);
        let selected = selection.evaluation.as_ref().unwrap();

        assert_ne!(selected.discard, one_step.discard);
        assert!(one_step.acceptance_total_remaining() > selected.acceptance_total_remaining());
        assert_eq!(selection.action, Some(dahai(0)));
        assert_evaluation_action_types_match(&selection);
    }

    #[test]
    fn diagnostic_reports_the_weighted_tenpai_wait_of_each_candidate() {
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidates = &with_diagnostic.diagnostic.candidates;
        let selected = candidates
            .iter()
            .find(|candidate| candidate.selected)
            .unwrap();
        let runner_up = candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .unwrap();

        assert_eq!(
            runner_up.comparison_reason,
            bot_logic::DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
        assert!(
            selected.tenpai_wait.unwrap().weighted_remaining
                > runner_up.tenpai_wait.unwrap().weighted_remaining
        );
    }

    #[test]
    fn lookahead_diagnostic_shares_the_weighted_tenpai_wait() {
        // 詳細2手先診断の有無で選択も診断も変わらない。同じ枝を2回計算しない経路を固定する。
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();

        let without = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let with = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        assert_eq!(without.selection, with.selection);
        assert_eq!(without.diagnostic, with.diagnostic);
        assert!(without.lookahead.is_none());
        assert!(with.lookahead.is_some());
        assert!(without.lookahead_value.is_none());
        assert!(with.lookahead_value.is_some());
    }

    #[test]
    fn prospective_value_does_not_change_the_discard_selection() {
        // 将来打点は解析専用の追加情報で、本番選択も候補比較も変えない。
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();

        let production = select_discard_action_with_evaluation(&context, &actions);
        let with_value = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );
        let without_value = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );

        assert_eq!(with_value.selection, production);
        for (with, without) in with_value
            .diagnostic
            .candidates
            .iter()
            .zip(without_value.diagnostic.candidates.iter())
        {
            assert_eq!(with.evaluation.discard, without.evaluation.discard);
            assert_eq!(with.selected, without.selected);
            assert_eq!(with.comparison_reason, without.comparison_reason);
            assert_eq!(with.tenpai_wait, without.tenpai_wait);
        }

        // 1向聴の比較軸そのものが変わっていないことも固定する。
        let runner_up = with_value
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .expect("runner-up がある");
        assert_eq!(
            runner_up.comparison_reason,
            bot_logic::DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
    }

    #[test]
    fn prospective_value_keeps_the_next_discard_of_each_branch() {
        // 将来打点は既存 lookahead が既存比較順で選んだ2手目打牌をそのまま対象にする。
        let context = iishanten_wait_context();
        let actions = iishanten_wait_actions();

        let selection = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );
        let lookahead = selection.lookahead.expect("2手先診断が構築されている");
        let value = selection.lookahead_value.expect("将来打点が構築されている");

        assert_eq!(value.candidates.len(), lookahead.candidates.len());
        for (candidate, values) in lookahead.candidates.iter().zip(value.candidates.iter()) {
            assert_eq!(candidate.discard, values.discard);
            assert_eq!(candidate.draws.len(), values.draws.len());
            for (draw, draw_value) in candidate.draws.iter().zip(values.draws.iter()) {
                assert_eq!(draw.draw, draw_value.draw);
                assert_eq!(draw.remaining, draw_value.remaining);
                assert_eq!(draw.variants.len(), draw_value.variants.len());
                for (variant, variant_value) in draw.variants.iter().zip(draw_value.variants.iter())
                {
                    assert_eq!(variant.drawn_tile, variant_value.drawn_tile);
                    assert_eq!(variant.remaining, variant_value.remaining);
                    assert_eq!(variant.next_discard_tile(), variant_value.next_discard);
                    // 診断は選択が使った値をそのまま持ち、打点を求め直さない。
                    assert_eq!(variant.prospective_value, variant_value.selection_value);
                }
            }
        }
    }

    #[test]
    fn non_iishanten_candidates_have_no_weighted_tenpai_wait() {
        // テンパイでは前方評価そのものを行わず、2向聴以上では weighted next acceptance のための
        // 前方評価を行う。どちらも1向聴限定の weighted tenpai wait は持たないので、意味の無い 0
        // ではなく None にする。
        let hands: [(&[u8], i8); 2] = [
            // 123m 456m 789m 12p 55s + ツモ 9p。最善はテンパイ。
            (&[0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 89, 90, 68], 0),
            // 13m 5m 8m 24p 6p 7p 13s 4s 55z 7z。最善は2向聴以上。
            (
                &[0, 8, 20, 28, 40, 48, 56, 60, 72, 80, 84, 112, 113, 132],
                2,
            ),
        ];

        for (values, expected_best) in hands {
            let tiles: Vec<_> = values.iter().map(|&value| tile(value)).collect();
            let (hand, drawn) = tiles.split_at(values.len() - 1);
            let context = GameContext::from_parts_with_visible_tiles(
                Some(drawn[0]),
                hand.to_vec(),
                vec![],
                None,
                None,
                tiles.clone(),
            );
            let actions: Vec<LegalAction> = values.iter().map(|&value| dahai(value)).collect();

            let with_diagnostic = select_discard_action_with_diagnostic(
                &context,
                &actions,
                LookaheadDiagnosticScope::None,
            );
            let best = with_diagnostic
                .diagnostic
                .candidates
                .iter()
                .map(|candidate| candidate.evaluation.min_shanten_after_discard())
                .min()
                .unwrap();
            if expected_best == 0 {
                assert_eq!(best, 0);
            } else {
                assert!(best >= expected_best, "{best}");
            }

            assert!(
                with_diagnostic
                    .diagnostic
                    .candidates
                    .iter()
                    .all(|candidate| candidate.tenpai_wait.is_none())
            );
        }
    }

    // ---- 2向聴以上の weighted next acceptance ----

    // 78m 4467p 446s WW FFF。打6sと打7pはいずれも2向聴、現在受け入れは34枚/11種で同値。
    // 既存1手比較では安定順の打6sだが、1手進んだ後の受け入れ加重合計は打7pが広い。
    const RYANSHANTEN_FORWARD_TILES: [u8; 14] =
        [116, 128, 92, 84, 85, 48, 60, 49, 56, 24, 129, 130, 28, 117];

    fn ryanshanten_forward_context() -> GameContext {
        let tiles: Vec<_> = RYANSHANTEN_FORWARD_TILES
            .iter()
            .map(|&value| tile(value))
            .collect();
        let (hand, drawn) = tiles.split_at(13);
        GameContext::from_parts_with_visible_tiles(
            Some(drawn[0]),
            hand.to_vec(),
            vec![],
            None,
            None,
            tiles.clone(),
        )
    }

    fn ryanshanten_forward_actions() -> Vec<LegalAction> {
        vec![dahai(92), dahai(60)]
    }

    fn ryanshanten_all_actions() -> Vec<LegalAction> {
        RYANSHANTEN_FORWARD_TILES
            .iter()
            .map(|&value| dahai(value))
            .collect()
    }

    #[test]
    fn weighted_next_acceptance_changes_a_real_hand_selection() {
        let context = ryanshanten_forward_context();
        let actions = ryanshanten_forward_actions();
        let legal = legal_discard_evaluations(&context, &actions);
        let one_step = select_best_one_step_evaluation(&legal.evaluations).unwrap();
        let selection = select_discard_action_with_evaluation(&context, &actions);
        let selected = selection.evaluation.as_ref().unwrap();

        assert_eq!(one_step.discard, tile(92).tile_type());
        assert_eq!(selected.discard, tile(60).tile_type());
        assert_eq!(selected.min_shanten_after_discard(), 2);
        assert!(one_step.acceptance_total_remaining() >= selected.acceptance_total_remaining());
    }

    #[test]
    fn weighted_next_acceptance_diagnostic_reuses_lookahead_and_keeps_selection_consistent() {
        let context = ryanshanten_forward_context();
        let actions = ryanshanten_forward_actions();
        let normal = select_discard_action_with_evaluation(&context, &actions);
        let without = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let with = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        assert_eq!(normal, without.selection);
        assert_eq!(without.selection, with.selection);
        assert_eq!(without.diagnostic, with.diagnostic);
        let selected = without
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .unwrap();
        let runner_up = without
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| !candidate.selected)
            .unwrap();
        assert_eq!(
            runner_up.comparison_reason,
            bot_logic::DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );
        assert!(
            selected.next_acceptance.unwrap().weighted_remaining
                > runner_up.next_acceptance.unwrap().weighted_remaining
        );
        assert_eq!(selected.tenpai_wait, None);
        assert!(with.lookahead.is_some());
    }

    #[test]
    fn weighted_next_acceptance_improves_selection_with_all_legal_discards() {
        let context = ryanshanten_forward_context();
        let actions = ryanshanten_all_actions();
        let legal = legal_discard_evaluations(&context, &actions);
        let one_step = select_best_one_step_evaluation(&legal.evaluations).unwrap();
        let normal = select_discard_action_with_evaluation(&context, &actions);
        let without = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let with = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        assert_eq!(legal.evaluations.len(), 9);
        assert_eq!(one_step.discard, tile(92).tile_type());
        assert_eq!(normal.action, Some(dahai(60)));
        assert_eq!(normal, without.selection);
        assert_eq!(without.selection, with.selection);
        assert_eq!(without.diagnostic, with.diagnostic);

        let selected = without
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.selected)
            .unwrap();
        let runner_up = without
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard == one_step.discard)
            .unwrap();
        assert_eq!(selected.evaluation.discard, tile(60).tile_type());
        assert_eq!(runner_up.evaluation.discard, tile(92).tile_type());
        assert_eq!(
            runner_up.comparison_reason,
            bot_logic::DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );
        assert_eq!(selected.next_acceptance.unwrap().weighted_remaining, 428);
        assert_eq!(selected.next_acceptance.unwrap().weighted_type_count, 138);
        assert_eq!(runner_up.next_acceptance.unwrap().weighted_remaining, 396);
        assert_eq!(runner_up.next_acceptance.unwrap().weighted_type_count, 128);
    }

    // ---- 構造化診断付き選択 (select_discard_action_with_diagnostic) ----

    #[test]
    fn diagnostic_path_selection_matches_normal_path() {
        // 診断付き経路の選択結果は通常経路と一致する。診断は選択に影響しない。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(116)])
            .collect();

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert_eq!(
            with_diagnostic.selection,
            select_discard_action_with_evaluation(&context, &actions)
        );
        assert_eq!(
            with_diagnostic.diagnostic.selected,
            with_diagnostic.selection.evaluation
        );
    }

    // 赤5m(16) と通常5m(17) を持つ14枚。5m 以外はすべて完成ブロックで、1手目に 5m を切って
    // E を引くと、2手目の最良打牌は残った 5m になる。
    const RED_FIVE_LOOKAHEAD_TILES: [u8; 14] =
        [16, 17, 40, 44, 48, 57, 61, 65, 76, 80, 84, 89, 90, 108];

    // 2手目に仮想ツモする E。物理牌は手牌の E(108) とは別の未使用コピーを使う。
    const RED_FIVE_LOOKAHEAD_DRAW: u8 = 109;

    fn red_five_lookahead_context() -> GameContext {
        let tiles: Vec<_> = RED_FIVE_LOOKAHEAD_TILES
            .iter()
            .map(|&value| tile(value))
            .collect();
        let (hand, drawn) = tiles.split_at(RED_FIVE_LOOKAHEAD_TILES.len() - 1);
        GameContext::from_parts_with_visible_tiles(
            Some(drawn[0]),
            hand.to_vec(),
            vec![],
            None,
            None,
            tiles.clone(),
        )
    }

    // 5m の片方の物理牌だけを合法にした Dahai 一覧。lookahead は「打牌候補 × 受け入れ牌 ×
    // 次打牌候補」の探索になるため、検証に必要な 5m 候補だけへ絞る。
    fn red_five_lookahead_actions(legal_five: u8) -> Vec<LegalAction> {
        vec![dahai(legal_five)]
    }

    // 1手目に実際の合法 Dahai を切った後の物理手牌から、既存の context-aware 評価で2手目の
    // 最良打牌を求める。テスト側で打牌評価を再実装しないための期待値。
    fn expected_next_discard_after(discarded: u8) -> Option<bot_logic::DiscardEvaluation> {
        let mut tiles: Vec<_> = RED_FIVE_LOOKAHEAD_TILES
            .iter()
            .filter(|&&value| value != discarded)
            .map(|&value| tile(value))
            .collect();
        tiles.push(tile(RED_FIVE_LOOKAHEAD_DRAW));

        let mut visible: Vec<_> = RED_FIVE_LOOKAHEAD_TILES
            .iter()
            .map(|&value| tile(value))
            .collect();
        visible.push(tile(RED_FIVE_LOOKAHEAD_DRAW));

        bot_logic::select_best_discard_from_tiles_with_visible_tiles(
            &tiles,
            &[],
            None,
            None,
            &visible,
        )
    }

    // 5m 候補の lookahead から、E を仮想ツモした場合の2手目評価を取り出す。
    fn lookahead_next_discard_for_five(legal_five: u8) -> bot_logic::DiscardEvaluation {
        let context = red_five_lookahead_context();
        let actions = red_five_lookahead_actions(legal_five);
        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        with_diagnostic
            .lookahead
            .expect("lookahead built on request")
            .candidate(tile(16).tile_type())
            .expect("5m candidate exists")
            .draw(tile(108).tile_type())
            .expect("E draw exists")
            .variants
            .first()
            .expect("E draw variant exists")
            .next_discard
            .clone()
            .expect("next discard exists")
    }

    #[test]
    fn lookahead_discards_the_red_five_when_only_the_red_five_is_legal() {
        // 赤5mだけが合法なら、1手目で赤5mが除かれ通常5mが残る。2手目評価は通常5mが残った
        // 物理手牌を起点とした既存 context-aware 評価と一致する。
        let next = lookahead_next_discard_for_five(16);

        assert_eq!(next.discard, tile(16).tile_type());
        assert!(!next.discards_red_five);
        assert_eq!(next.discarded_dora_count, 0);
        assert_eq!(Some(next), expected_next_discard_after(16));
    }

    #[test]
    fn lookahead_discards_the_black_five_when_only_the_black_five_is_legal() {
        // 通常5mだけが合法なら、1手目で通常5mが除かれ赤5mが残る。
        let next = lookahead_next_discard_for_five(17);

        assert_eq!(next.discard, tile(16).tile_type());
        assert!(next.discards_red_five);
        assert_eq!(next.discarded_dora_count, 1);
        assert_eq!(Some(next), expected_next_discard_after(17));
    }

    #[test]
    fn lookahead_prefers_the_black_five_when_both_fives_are_legal() {
        // 両方合法なら既存の黒牌優先方針どおり通常5mを切り、赤5mが残る。
        let context = red_five_lookahead_context();
        let actions = vec![dahai(16), dahai(17)];
        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        let next = with_diagnostic
            .lookahead
            .expect("lookahead built on request")
            .candidate(tile(16).tile_type())
            .expect("5m candidate exists")
            .draw(tile(108).tile_type())
            .expect("E draw exists")
            .variants
            .first()
            .expect("E draw variant exists")
            .next_discard
            .clone()
            .expect("next discard exists");

        assert!(next.discards_red_five);
        assert_eq!(Some(next), expected_next_discard_after(17));
    }

    #[test]
    fn lookahead_is_built_only_on_request_and_does_not_change_selection() {
        // 2手先診断は明示的に要求した場合だけ構築し、選択結果は要求の有無で変わらない。
        // 2手先は重い探索なので、小さい手牌で構造だけを確認する。
        let hand_values = [0, 4, 36, 40, 89];
        let context = GameContext::from_parts(
            Some(tile(90)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions: Vec<LegalAction> = hand_values
            .iter()
            .map(|&value| dahai(value))
            .chain([dahai(90)])
            .collect();

        let without = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let with = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );

        assert!(without.lookahead.is_none());
        assert_eq!(without.selection, with.selection);
        assert_eq!(without.diagnostic, with.diagnostic);

        let lookahead = with.lookahead.expect("lookahead built on request");
        assert!(with.diagnostic.candidates.len() > 1);
        assert_eq!(lookahead.candidates.len(), with.diagnostic.candidates.len());
        for (candidate_lookahead, candidate) in lookahead
            .candidates
            .iter()
            .zip(with.diagnostic.candidates.iter())
        {
            assert_eq!(candidate_lookahead.discard, candidate.evaluation.discard);
        }
    }

    #[test]
    fn diagnostic_candidates_contain_only_legal_dahai_types() {
        // 合法 Dahai が一部だけの局面では、診断候補も合法牌種だけに絞られる。
        let hand_values = [0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89];
        let context = GameContext::from_parts(
            Some(tile(116)),
            hand_values.iter().map(|&value| tile(value)).collect(),
        );
        let actions = vec![dahai(0), dahai(89), dahai(116)];

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidate_types: Vec<_> = with_diagnostic
            .diagnostic
            .candidates
            .iter()
            .map(|candidate| candidate.evaluation.discard)
            .collect();

        assert_eq!(
            candidate_types,
            vec![
                tile(0).tile_type(),
                tile(89).tile_type(),
                tile(116).tile_type()
            ]
        );
        assert_eq!(
            with_diagnostic
                .diagnostic
                .candidates
                .iter()
                .filter(|candidate| candidate.selected)
                .count(),
            1
        );
    }

    #[test]
    fn diagnostic_candidates_carry_physical_corrected_fields() {
        // 赤5mだけが合法な局面では、診断候補の物理牌依存フィールドも赤5mへ補正済み。
        let context =
            GameContext::from_parts_with_dora(None, vec![tile(16), tile(17)], vec![tile(12)]);
        let actions = vec![dahai(16)];

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let five = with_diagnostic
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard == tile(16).tile_type())
            .unwrap();

        assert_eq!(with_diagnostic.selection.action, Some(dahai(16)));
        assert!(five.evaluation.discards_red_five);
        assert_eq!(five.evaluation.discarded_dora_count, 2);
    }

    // ---- 副露済み手牌の通常打牌評価 ----

    use crate::meld::{Meld, MeldKind};

    // 白ポン1組。副露の種類によらず完成済み面子1として数える。
    fn white_dragon_pon() -> Meld {
        Meld::new(
            MeldKind::Pon,
            vec![tile(124), tile(125), tile(126)],
            Some(tile(124)),
        )
    }

    // 123456m 78p 55s (concealed) + ツモ N。白ポン1組を持つ player 0 の局面。
    fn one_meld_context(melds: [Vec<Meld>; 4], player_id: Option<u8>) -> GameContext {
        let hand = tiles(&[0, 4, 8, 12, 17, 20, 60, 64, 89, 90]);
        GameContext::from_parts_with_melds(
            Some(tile(120)),
            hand,
            vec![],
            None,
            None,
            Vec::new(),
            player_id,
            None,
            Default::default(),
            [false; 4],
            melds,
        )
    }

    fn one_meld_actions() -> Vec<LegalAction> {
        [0u8, 4, 8, 12, 17, 20, 60, 64, 89, 90, 120]
            .iter()
            .map(|&value| dahai(value))
            .collect()
    }

    fn acceptance_summary(evaluation: &DiscardEvaluation) -> Vec<(String, u8)> {
        evaluation
            .acceptance_after_discard
            .tiles
            .iter()
            .map(|entry| (entry.tile.to_mjai_string(), entry.remaining))
            .collect()
    }

    #[test]
    fn own_meld_makes_discard_evaluation_fixed_meld_aware() {
        let context = one_meld_context([vec![white_dragon_pon()], vec![], vec![], vec![]], Some(0));
        assert_eq!(
            context.own_fixed_meld_count().map(FixedMeldCount::get),
            Some(1)
        );

        let selection = select_discard_action_with_evaluation(&context, &one_meld_actions());
        let evaluation = selection.evaluation.as_ref().unwrap();

        assert_eq!(evaluation.discard.to_mjai_string(), "N");
        assert_eq!(evaluation.min_shanten_after_discard(), 0);
        assert_eq!(evaluation.shanten_after_discard.standard(), 0);
        assert_eq!(evaluation.shanten_after_discard.concealed(), None);
        assert_eq!(
            acceptance_summary(evaluation),
            vec![("6p".to_string(), 4), ("9p".to_string(), 4)]
        );
        assert_eq!(evaluation.acceptance_total_remaining(), 8);
        assert_eq!(selection.action, Some(dahai(120)));
    }

    #[test]
    fn opponent_melds_do_not_change_own_discard_evaluation() {
        // 他家の副露は自分の向聴数に影響しないため、門前評価のままになる。
        let context = one_meld_context([vec![], vec![white_dragon_pon()], vec![], vec![]], Some(0));
        assert_eq!(context.own_fixed_meld_count(), Some(FixedMeldCount::NONE));

        let selection = select_discard_action_with_evaluation(&context, &one_meld_actions());
        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(evaluation.min_shanten_after_discard(), 2);
        assert!(evaluation.shanten_after_discard.concealed().is_some());
    }

    #[test]
    fn missing_player_id_falls_back_to_the_concealed_evaluation() {
        // player_id が無い場合は player 0 の副露数を推測せず、門前評価へフォールバックする。
        let context = one_meld_context([vec![white_dragon_pon()], vec![], vec![], vec![]], None);
        assert_eq!(context.own_fixed_meld_count(), None);
        assert_eq!(evaluation_fixed_meld_count(&context), FixedMeldCount::NONE);

        let selection = select_discard_action_with_evaluation(&context, &one_meld_actions());
        let evaluation = selection.evaluation.as_ref().unwrap();
        assert_eq!(evaluation.min_shanten_after_discard(), 2);
        assert!(evaluation.shanten_after_discard.concealed().is_some());
    }

    #[test]
    fn diagnostic_path_shares_the_fixed_meld_aware_evaluation() {
        let context = one_meld_context([vec![white_dragon_pon()], vec![], vec![], vec![]], Some(0));
        let actions = one_meld_actions();

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert_eq!(
            with_diagnostic.selection,
            select_discard_action_with_evaluation(&context, &actions)
        );

        let selected = with_diagnostic.diagnostic.selected.as_ref().unwrap();
        assert_eq!(selected.discard.to_mjai_string(), "N");
        assert_eq!(selected.min_shanten_after_discard(), 0);

        // 診断の block context も本番評価と同じ副露済み面子数で求める。
        let counts = TileCounts::from_tiles(
            context
                .hand_tiles()
                .iter()
                .copied()
                .chain(context.drawn_tile()),
        );
        for candidate in &with_diagnostic.diagnostic.candidates {
            assert_eq!(
                candidate.block_context,
                bot_logic::discard_block_context_with_fixed_melds(
                    &counts,
                    candidate.evaluation.discard,
                    FixedMeldCount::new(1).unwrap(),
                )
            );
        }
    }

    #[test]
    fn fixed_meld_evaluation_uses_visible_tiles() {
        // 他家に見えている 6p 2枚を反映しても、副露込みのテンパイ判定は維持する。
        let hand = tiles(&[0, 4, 8, 12, 17, 20, 60, 64, 89, 90]);
        let mut visible = hand.clone();
        visible.push(tile(120));
        visible.extend(tiles(&[56, 57]));
        let context = GameContext::from_parts_with_melds(
            Some(tile(120)),
            hand,
            vec![],
            None,
            None,
            visible,
            Some(0),
            None,
            Default::default(),
            [false; 4],
            [vec![white_dragon_pon()], vec![], vec![], vec![]],
        );

        let selection = select_discard_action_with_evaluation(&context, &one_meld_actions());
        let evaluation = selection.evaluation.as_ref().unwrap();

        assert_eq!(evaluation.discard.to_mjai_string(), "N");
        assert_eq!(evaluation.min_shanten_after_discard(), 0);
        assert_eq!(
            acceptance_summary(evaluation),
            vec![("6p".to_string(), 2), ("9p".to_string(), 4)]
        );
        assert_eq!(evaluation.acceptance_total_remaining(), 6);
    }

    #[test]
    fn diagnostic_is_empty_without_legal_dahai() {
        let context = GameContext::with_hand_tiles(vec![tile(0)]);
        let actions = vec![LegalAction::Reach, LegalAction::None];

        let with_diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert_eq!(with_diagnostic.selection.action, None);
        assert_eq!(with_diagnostic.selection.evaluation, None);
        assert_eq!(with_diagnostic.diagnostic.selected, None);
        assert!(with_diagnostic.diagnostic.candidates.is_empty());
    }

    // ---- 打牌後 concealed hand ----

    // 打牌後の手牌の組み立てが読むのは discard 牌種と discards_red_five だけ。他はダミー。
    fn discard_evaluation(discard: TileType, discards_red_five: bool) -> DiscardEvaluation {
        let shanten = EffectiveShanten::Concealed(bot_logic::Shanten {
            standard: 1,
            chiitoitsu: 6,
            kokushi: 13,
        });
        DiscardEvaluation {
            discard,
            count_before_discard: 1,
            shanten_after_discard: shanten,
            acceptance_after_discard: bot_logic::Acceptance {
                current: shanten,
                tiles: Vec::new(),
            },
            shape_penalty: 0,
            floating_tile_value: 0,
            discarded_dora_count: 0,
            discarded_value_honor: bot_logic::ValueHonorKind::None,
            discards_red_five,
            discards_isolated_tile: false,
            standard_iishanten_shape_after_discard: bot_logic::IishantenShape::Unknown,
        }
    }

    #[test]
    fn concealed_tiles_after_discard_removes_one_physical_tile_from_hand_and_draw() {
        // 手牌とツモ牌を合わせた物理牌から、切る1枚だけを除く。
        let context = GameContext::from_parts(Some(tile(104)), vec![tile(0), tile(4), tile(5)]);
        let evaluation = discard_evaluation(tile(4).tile_type(), false);

        let tiles = concealed_tiles_after_discard(&context, &evaluation).expect("一致する物理牌");

        // 同じ牌種を2枚持っていても除くのは1枚だけ。
        let two_man = tile(4).tile_type();
        assert_eq!(tiles.len(), 3);
        assert_eq!(
            tiles
                .iter()
                .filter(|tile| tile.tile_type() == two_man)
                .count(),
            1
        );
        assert!(tiles.contains(&tile(0)));
        assert!(tiles.contains(&tile(104)));
    }

    #[test]
    fn concealed_tiles_after_discard_can_remove_the_drawn_tile() {
        let context = GameContext::from_parts(Some(tile(104)), vec![tile(0), tile(4)]);
        let evaluation = discard_evaluation(tile(104).tile_type(), false);

        let tiles = concealed_tiles_after_discard(&context, &evaluation).expect("一致する物理牌");

        assert_eq!(tiles, vec![tile(0), tile(4)]);
    }

    #[test]
    fn concealed_tiles_after_discard_distinguishes_red_and_black_fives() {
        // 赤5と通常5は同じ牌種なので、赤フラグまで一致させないと切る牌を取り違える。
        let context = GameContext::from_parts(None, vec![tile(16), tile(17), tile(0)]);
        let five = tile(16).tile_type();

        let discards_red = concealed_tiles_after_discard(&context, &discard_evaluation(five, true))
            .expect("赤5が手牌にある");
        assert!(!discards_red.contains(&tile(16)));
        assert!(discards_red.contains(&tile(17)));

        let discards_black =
            concealed_tiles_after_discard(&context, &discard_evaluation(five, false))
                .expect("通常5が手牌にある");
        assert!(discards_black.contains(&tile(16)));
        assert!(!discards_black.contains(&tile(17)));
    }

    #[test]
    fn concealed_tiles_after_discard_is_none_without_a_matching_physical_tile() {
        // 一致する物理牌が無ければ別の牌で代用せず None にする。
        let black_five_only = GameContext::from_parts(None, vec![tile(17), tile(0)]);
        assert_eq!(
            concealed_tiles_after_discard(
                &black_five_only,
                &discard_evaluation(tile(16).tile_type(), true)
            ),
            None
        );

        let red_five_only = GameContext::from_parts(None, vec![tile(16), tile(0)]);
        assert_eq!(
            concealed_tiles_after_discard(
                &red_five_only,
                &discard_evaluation(tile(16).tile_type(), false)
            ),
            None
        );

        assert_eq!(
            concealed_tiles_after_discard(
                &black_five_only,
                &discard_evaluation(tile(104).tile_type(), false)
            ),
            None
        );

        assert_eq!(
            concealed_tiles_after_discard(
                &GameContext::default(),
                &discard_evaluation(tile(0).tile_type(), false)
            ),
            None
        );
    }

    // ---- 1向聴 selection への将来打点の接続 ----

    // mjai 表記の14枚とドラ表示牌から、将来打点を確定できる局面を作る。
    //
    // 場風・自風・自分の席を既知にし、手牌とドラ表示牌をそのまま見え牌として渡す。合法 Dahai は
    // 手牌の全牌にする。
    fn value_context(hand: &[&str; 14], dora_indicator: &str) -> (GameContext, Vec<LegalAction>) {
        value_context_with_winds(hand, dora_indicator, true)
    }

    // `winds == false` では場風・自風を渡さず、点数計算の入力が足りない局面にする。将来打点を
    // どの枝でも確定できないため、既存 #175 と同じく打点込みの集計値だけが `None` になる。
    fn value_context_with_winds(
        hand: &[&str; 14],
        dora_indicator: &str,
        winds: bool,
    ) -> (GameContext, Vec<LegalAction>) {
        value_context_with_reached(hand, dora_indicator, winds, [false; 4])
    }

    fn value_context_with_reached(
        hand: &[&str; 14],
        dora_indicator: &str,
        winds: bool,
        reached: [bool; 4],
    ) -> (GameContext, Vec<LegalAction>) {
        let mut used: Vec<TileId> = Vec::new();
        let mut take = |mjai: &str| {
            let red = mjai.ends_with('r');
            let tile_type =
                TileType::from_mjai_type_str(mjai.trim_end_matches('r')).expect("牌種として読める");
            let tile = TileId::copies(tile_type)
                .find(|tile| tile.is_red() == red && !used.contains(tile))
                .expect("未使用の物理牌がある");
            used.push(tile);
            tile
        };

        let tiles: Vec<TileId> = hand.iter().map(|mjai| take(mjai)).collect();
        let dora_indicators = vec![take(dora_indicator)];
        let (hand_tiles, drawn) = tiles.split_at(tiles.len() - 1);
        let visible: Vec<TileId> = tiles
            .iter()
            .chain(dora_indicators.iter())
            .copied()
            .collect();

        let context = GameContext::from_parts_with_table_state(
            Some(drawn[0]),
            hand_tiles.to_vec(),
            dora_indicators,
            winds.then(|| TileType::from_mjai_type_str("E").expect("牌種として読める")),
            winds.then(|| TileType::from_mjai_type_str("S").expect("牌種として読める")),
            visible,
            Some(0),
            Some(3),
            Default::default(),
            reached,
        )
        // 履歴依存フリテンを既知にして、未来テンパイのロン可否まで確定できる局面にする。
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });
        let actions = tiles
            .iter()
            .map(|&tile| LegalAction::Dahai { tile })
            .collect();
        (context, actions)
    }

    // 打点込みの集計値を外した前方集計値。既存 weighted wait 以降だけで比較した場合を再現する。
    fn without_prospective_value(metrics: &[ForwardMetrics]) -> Vec<ForwardMetrics> {
        metrics
            .iter()
            .map(|metric| ForwardMetrics {
                prospective_value: None,
                ..*metric
            })
            .collect()
    }

    // 打点込みの評価器を渡さない2手先評価。既存比較順だけで2手目を選んだ場合を再現する。
    fn lookahead_without_valuator(
        context: &GameContext,
        tiles: &[TileId],
        evaluations: &[DiscardEvaluation],
    ) -> LookaheadDiagnostic {
        diagnose_lookahead(
            &LookaheadInputs::new(
                tiles,
                evaluation_fixed_meld_count(context),
                context.dora_indicators(),
                context.round_wind(),
                context.seat_wind(),
            )
            .with_visible_tiles(context.visible_tiles()),
            evaluations,
        )
    }

    fn discard_of(evaluations: &[DiscardEvaluation], index: usize) -> String {
        evaluations[index].discard.to_mjai_string()
    }

    fn metric_of(
        evaluations: &[DiscardEvaluation],
        metrics: &[ForwardMetrics],
        discard: &str,
    ) -> ForwardMetrics {
        let index = evaluations
            .iter()
            .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
            .expect("打牌候補がある");
        metrics[index]
    }

    // 123m 1p1p 2m2m 3m 7m 8m 9m 4p 5p 5p 6p 8p 相当の1向聴。ドラ表示牌 4p でドラは 5p。
    //
    // 打 5p の方が受け入れ後のテンパイ待ちは広いが、ドラ 5p を切ってしまうので将来打点が下がる。
    const VALUE_OVER_WAIT_HAND: [&str; 14] = [
        "4p", "2m", "5p", "7m", "8p", "9m", "1p", "1p", "3m", "1m", "6p", "5p", "2m", "8m",
    ];

    #[test]
    fn the_prospective_value_outranks_the_weighted_wait_in_the_selection() {
        // 待ち枚数が狭くても将来打点が高い打牌を選ぶ。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = selection_forward_metrics(&context, &legal.tiles, &legal.evaluations);

        let high_value = metric_of(&legal.evaluations, &metrics, "8p");
        let wide_wait = metric_of(&legal.evaluations, &metrics, "5p");
        assert!(high_value.prospective_value > wide_wait.prospective_value);
        assert!(
            high_value
                .tenpai_wait
                .expect("1向聴候補")
                .weighted_remaining
                < wide_wait.tenpai_wait.expect("1向聴候補").weighted_remaining,
            "待ち枚数では 5p が勝つ局面である"
        );

        let selected =
            best_discard_selection_index_with_forward_metrics(&legal.evaluations, &metrics)
                .expect("最善候補がある");
        assert_eq!(discard_of(&legal.evaluations, selected), "8p");

        // 打点を外すと従来どおり待ち枚数の広い 5p が選ばれる。
        let without = best_discard_selection_index_with_forward_metrics(
            &legal.evaluations,
            &without_prospective_value(&metrics),
        )
        .expect("最善候補がある");
        assert_eq!(discard_of(&legal.evaluations, without), "5p");

        assert_eq!(
            select_discard_action(&context, &actions),
            Some(LegalAction::Dahai {
                tile: legal_dahai_tile_for_type(legal.evaluations[selected].discard, &actions)
                    .expect("合法 Dahai がある")
            })
        );
    }

    // 11m 2m 33m 7m 8m 9m 2p 3p 4p 7p 9p E 相当の1向聴。ドラ表示牌 2m でドラは 3m。
    //
    // 打 E から 1m を引いた枝は、2m を切るか 3m を切るかで最終打点が変わる。
    const SECOND_DISCARD_HAND: [&str; 14] = [
        "3p", "4p", "9p", "1m", "8m", "1m", "2p", "3m", "7m", "3m", "2m", "9m", "E", "7p",
    ];

    #[test]
    fn the_second_discard_is_chosen_with_the_prospective_value() {
        // 2手目の最良打牌そのものが将来打点で変わる。
        let (context, actions) = value_context(&SECOND_DISCARD_HAND, "2m");
        let legal = legal_discard_evaluations(&context, &actions);
        let valuator = ProductionProspectiveValuator::new(&context);
        let aware = diagnose_lookahead(
            &lookahead_inputs(
                &context,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
            ),
            &legal.evaluations,
        );
        let plain = lookahead_without_valuator(&context, &legal.tiles, &legal.evaluations);

        let branch = |lookahead: &LookaheadDiagnostic| {
            lookahead
                .candidate(TileType::from_mjai_type_str("E").unwrap())
                .expect("打 E の候補がある")
                .draw(TileType::from_mjai_type_str("1m").unwrap())
                .expect("1m の受け入れがある")
                .variants
                .first()
                .expect("物理牌 variant がある")
                .clone()
        };

        let aware_branch = branch(&aware);
        let plain_branch = branch(&plain);
        assert_eq!(
            aware_branch.next_discard_tile().map(|t| t.to_mjai_string()),
            Some("2m".to_string()),
            "打点込みならドラの 3m を残す"
        );
        assert_eq!(
            plain_branch.next_discard_tile().map(|t| t.to_mjai_string()),
            Some("3m".to_string()),
            "打点を見なければ 3m を切る"
        );
        assert!(aware_branch.prospective_value.is_some());
        assert_eq!(plain_branch.prospective_value, None);
    }

    // 2m 3m 4m 4m 6m 6m 7m 8m 1p 2p 4p 4p 5p 6p 8p 相当の1向聴。ドラ表示牌 5m でドラは 6m。
    //
    // 打 8p の枝で2手目の最良打牌が打点込みだと変わり、その結果 1手目の weighted wait も変わる。
    const SECOND_DISCARD_FLIP_HAND: [&str; 14] = [
        "6m", "8p", "6p", "6m", "4p", "3m", "4m", "5p", "2p", "1p", "4p", "2m", "8m", "7m",
    ];

    #[test]
    fn the_value_aware_second_discard_changes_the_first_discard() {
        // 2手目の変更が1手目の集計値へ伝わり、現在打牌の選択そのものを変える。
        let (context, actions) = value_context(&SECOND_DISCARD_FLIP_HAND, "5m");
        let legal = legal_discard_evaluations(&context, &actions);
        let valuator = ProductionProspectiveValuator::new(&context);
        let aware = diagnose_lookahead(
            &lookahead_inputs(
                &context,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
            ),
            &legal.evaluations,
        );
        let plain = lookahead_without_valuator(&context, &legal.tiles, &legal.evaluations);

        // 打点込みで選んだ2手目から集計した weighted wait と、従来の2手目から集計した値は違う。
        let aware_metrics = without_prospective_value(&forward_metrics_from_lookahead(
            &lookahead_inputs(
                &context,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
            ),
            &legal.evaluations,
            &aware,
        ));
        let plain_metrics = without_prospective_value(&forward_metrics_from_lookahead(
            &lookahead_inputs(
                &context,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
            ),
            &legal.evaluations,
            &plain,
        ));
        assert_ne!(
            metric_of(&legal.evaluations, &aware_metrics, "8p"),
            metric_of(&legal.evaluations, &plain_metrics, "8p"),
        );

        // その差だけで現在打牌の選択が変わる。
        let aware_best =
            best_discard_selection_index_with_forward_metrics(&legal.evaluations, &aware_metrics)
                .expect("最善候補がある");
        let plain_best =
            best_discard_selection_index_with_forward_metrics(&legal.evaluations, &plain_metrics)
                .expect("最善候補がある");
        assert_eq!(discard_of(&legal.evaluations, aware_best), "6m");
        assert_eq!(discard_of(&legal.evaluations, plain_best), "8p");
    }

    // 2m 4m 6m 8m 9m 9m 1p 2p 3p 4p 6p 7p 8p 9p 相当の1向聴。ドラ表示牌 7m でドラは 8m。
    //
    // 打 2m から 5p を引く枝で、赤5p と黒5p では2手目の最良打牌が変わる。
    const RED_FIVE_BRANCH_HAND: [&str; 14] = [
        "6m", "4p", "2m", "4m", "2p", "6p", "9m", "7p", "8p", "1p", "9m", "8m", "9p", "3p",
    ];

    #[test]
    fn a_red_and_a_black_first_draw_can_choose_different_second_discards() {
        // 仮想ツモの赤5 / 黒5は打点だけでなく2手目の最良打牌そのものを変え得る。
        let (context, actions) = value_context(&RED_FIVE_BRANCH_HAND, "7m");
        let selection = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );
        let draw = selection
            .lookahead
            .expect("2手先診断が構築されている")
            .candidate(TileType::from_mjai_type_str("2m").unwrap())
            .expect("打 2m の候補がある")
            .draw(TileType::from_mjai_type_str("5p").unwrap())
            .expect("5p の受け入れがある")
            .clone();

        // 牌種単位の残枚数を赤 / 黒へ分け、合計は元の残枚数と一致する。
        assert_eq!(draw.variants.len(), 2);
        assert_eq!(
            draw.variants
                .iter()
                .map(|variant| u32::from(variant.remaining))
                .sum::<u32>(),
            u32::from(draw.remaining),
        );

        let variant = |red: bool| {
            draw.variants
                .iter()
                .find(|variant| variant.drawn_tile.is_red() == red)
                .expect("指定した物理牌 variant がある")
        };
        assert_eq!(variant(true).remaining, 1);
        assert_eq!(variant(false).remaining, draw.remaining - 1);
        assert_ne!(
            variant(true).next_discard_tile(),
            variant(false).next_discard_tile(),
        );
        assert_ne!(
            variant(true).prospective_value,
            variant(false).prospective_value,
        );
    }

    // ---- 1向聴 selected discard の前方集計値の押し引きへの受け渡し ----

    // 通常打牌選択と押し引き入力を、本番 act() と同じ helper だけを通して組み立てる。
    fn selected_offense(
        context: &GameContext,
        actions: &[LegalAction],
    ) -> (DiscardActionSelection, PushPullOffenseState) {
        let selection = select_discard_action_with_evaluation(context, actions);
        let inputs = push_pull_inputs_from_threat_facts(
            context,
            player_threat_facts_from_context(context),
            selection.evaluation.as_ref(),
            selection.iishanten_forward_metrics,
            selection.tenpai_wait.as_ref(),
            selection.tenpai_offense_value,
            actions,
        );
        let offense = inputs.offense.expect("攻撃評価がある");
        (selection, offense)
    }

    #[test]
    fn the_selected_iishanten_forward_metrics_reach_the_push_pull_offense_state() {
        // 選んだ1向聴打牌の前方集計値が、押し引きの offense state から観測できる。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let (selection, offense) = selected_offense(&context, &actions);

        assert_eq!(
            selection
                .evaluation
                .as_ref()
                .expect("選択できる")
                .discard
                .to_mjai_string(),
            "8p"
        );
        assert_eq!(offense.min_shanten_after_discard, 1);

        let forward = offense
            .iishanten_forward_metrics
            .expect("1向聴の前方集計値がある");
        let wait = forward.tenpai_wait.expect("テンパイ待ちの集計値がある");
        assert!(forward.prospective_value.is_some());
        assert_eq!(forward.prospective_value, wait.prospective_value);
        assert!(wait.weighted_remaining > 0);
        assert!(wait.weighted_type_count > 0);
    }

    #[test]
    fn the_push_pull_forward_metrics_are_the_ones_the_comparator_used() {
        // 押し引きへ渡る集計値は、通常打牌の比較へ入力した集計値そのもの。二重計算しない。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = selection_forward_metrics(&context, &legal.tiles, &legal.evaluations);
        let selected =
            best_discard_selection_index_with_forward_metrics(&legal.evaluations, &metrics)
                .expect("最善候補がある");

        let (_, offense) = selected_offense(&context, &actions);
        assert_eq!(offense.iishanten_forward_metrics, Some(metrics[selected]));
    }

    #[test]
    fn a_single_candidate_still_reports_the_selected_forward_metrics() {
        // 候補が1件で前方比較が要らない場合でも、選んだ打牌が1向聴なら診断用の集計値は取れる。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let single: Vec<LegalAction> = actions
            .iter()
            .filter(|action| match action {
                LegalAction::Dahai { tile } => tile.tile_type().to_mjai_string() == "8p",
                _ => false,
            })
            .cloned()
            .collect();

        // 候補1件では選択そのものに前方評価が要らないため、selection は集計値を持たない。
        let legal = legal_discard_evaluations(&context, &single);
        assert_eq!(legal.evaluations.len(), 1);
        assert_eq!(
            selection_forward_metrics(&context, &legal.tiles, &legal.evaluations),
            vec![ForwardMetrics::default()]
        );

        // 全候補を比較した経路が同じ打牌へ求めた集計値と一致する。別の計算器を作っていない。
        let all = legal_discard_evaluations(&context, &actions);
        let expected = metric_of(
            &all.evaluations,
            &selection_forward_metrics(&context, &all.tiles, &all.evaluations),
            "8p",
        );

        let (_, offense) = selected_offense(&context, &single);
        assert_eq!(offense.min_shanten_after_discard, 1);
        assert_eq!(offense.iishanten_forward_metrics, Some(expected));
    }

    #[test]
    fn a_multi_shanten_selection_has_no_iishanten_forward_metrics() {
        // 1向聴でない打牌では前方集計値を持ち回らない。2向聴以上の押し引きは今回変えない。
        let (context, actions) = value_context(&VALUE_OVER_WAIT_HAND, "4p");
        let single: Vec<LegalAction> = actions
            .iter()
            .filter(|action| match action {
                LegalAction::Dahai { tile } => tile.tile_type().to_mjai_string() == "1m",
                _ => false,
            })
            .cloned()
            .collect();

        let (selection, offense) = selected_offense(&context, &single);
        assert!(selection.evaluation.is_some());
        assert!(offense.min_shanten_after_discard > 1);
        assert_eq!(offense.iishanten_forward_metrics, None);
    }

    #[test]
    fn an_unknown_prospective_value_stays_unknown_in_the_offense_state() {
        // 打点を確定できない枝がある場合、押し引きへ渡る打点込みの集計値も 0 ではなく `None`。
        let (context, actions) = value_context_with_winds(&VALUE_OVER_WAIT_HAND, "4p", false);
        let (_, offense) = selected_offense(&context, &actions);

        assert_eq!(offense.min_shanten_after_discard, 1);
        let forward = offense
            .iishanten_forward_metrics
            .expect("1向聴の前方集計値がある");
        assert_eq!(forward.prospective_value, None);

        // 打点を確定できなくても既存 weighted wait は求まる。
        let wait = forward.tenpai_wait.expect("テンパイ待ちの集計値がある");
        assert_eq!(wait.prospective_value, None);
        assert!(wait.weighted_remaining > 0);
    }

    #[test]
    fn tenpai_and_multi_shanten_candidates_have_no_prospective_value() {
        // テンパイでは前方評価そのものを行わず、2向聴以上では既存 weighted next acceptance の
        // ための前方評価を行う。ただし将来打点は1向聴限定なので、どちらも打点込みの集計値は
        // 持たない。
        for hand in [
            // 123m 456m 789m 12p 55s + ツモ 9p。最善はテンパイ。
            [
                "1m", "2m", "3m", "4m", "5m", "6m", "7m", "8m", "9m", "1p", "2p", "5s", "5s", "9p",
            ],
            // 13m 5m 8m 24p 6p 7p 13s 4s 55z 7z。最善は2向聴以上。
            [
                "1m", "3m", "5m", "8m", "2p", "4p", "6p", "7p", "1s", "3s", "4s", "W", "W", "C",
            ],
        ] {
            let (context, actions) = value_context(&hand, "1m");
            let legal = legal_discard_evaluations(&context, &actions);
            let metrics = selection_forward_metrics(&context, &legal.tiles, &legal.evaluations);

            assert_ne!(
                legal
                    .evaluations
                    .iter()
                    .map(DiscardEvaluation::min_shanten_after_discard)
                    .min(),
                Some(1),
            );
            assert!(
                metrics
                    .iter()
                    .all(|metric| metric.prospective_value.is_none())
            );
        }
    }

    // ---- 1向聴 selection への self-tsumo continuation の接続 ----

    // 1267m 55567p 5888s + ツモ 9s の1向聴。打 5s と打 9s は打牌後の向聴が同じで、従来は既存
    // 比較順で 5s を選んでいた。手変わりを1回挟む経路まで含めた期待ツモ支払いでは 9s の方が
    // 高い。
    const SELF_TSUMO_FLIP_HAND: [&str; 14] = [
        "1m", "2m", "6m", "7m", "5p", "5p", "5p", "6p", "7p", "5s", "8s", "8s", "8s", "9s",
    ];

    // 山の残枚数を既知にした局面。self-tsumo continuation の材料が揃う。
    fn self_tsumo_context(
        hand: &[&str; 14],
        dora_indicator: &str,
        remaining_tiles: u32,
    ) -> (GameContext, Vec<LegalAction>) {
        let (context, actions) = value_context(hand, dora_indicator);
        let context = context.with_table_state_facts(bot_core_table_state(remaining_tiles));
        (context, actions)
    }

    fn bot_core_table_state(remaining_tiles: u32) -> crate::context::TableStateFacts {
        crate::context::TableStateFacts {
            remaining_tiles: Some(remaining_tiles),
            ..Default::default()
        }
    }

    fn selected_discard(context: &GameContext, actions: &[LegalAction]) -> String {
        select_discard_action_with_evaluation(context, actions)
            .evaluation
            .expect("打牌候補がある")
            .discard
            .to_mjai_string()
    }

    // 手変わりの枝で次打牌が分かれる1向聴局面。34567899m 5799p 34s は 1m / 2m のどちらを
    // ツモっても1向聴のままで、引いた牌を残す打牌と切り返す打牌のどちらも1向聴を保つ。
    fn same_shanten_next_discard_regression_context() -> (GameContext, Vec<LegalAction>) {
        const HAND: [&str; 14] = [
            "3m", "4m", "5m", "6m", "7m", "8m", "9m", "9m", "5p", "7p", "9p", "9p", "3s", "4s",
        ];
        self_tsumo_context(&HAND, "3m", 66)
    }

    #[test]
    fn the_hand_change_branch_keeps_the_drawn_tile_when_its_continuation_is_higher() {
        // 手変わりのツモ後の次打牌を、その打牌後の1向聴 continuation で選ぶ。ツモ牌をそのまま
        // 切り返す打牌と残す打牌のどちらも1向聴を保つ枝で、continuation の高い方を選ぶ。
        let (context, actions) = same_shanten_next_discard_regression_context();
        let selection = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::LOOKAHEAD,
        );
        let lookahead = selection.lookahead.as_ref().expect("2手先診断がある");
        let tile = |mjai: &str| TileType::from_mjai_type_str(mjai).expect("牌種として読める");
        let candidate = lookahead.candidate(tile("5p")).expect("5p 候補がある");
        let next_discard_after = |drawn: &str| {
            candidate
                .draw(tile(drawn))
                .expect("手変わり枝がある")
                .variants
                .first()
                .expect("物理牌 variant がある")
                .next_discard_tile()
                .expect("次打牌がある")
        };

        // 到達順が違うだけの 1m / 2m の手変わりは、同じ打牌で同じ1向聴へ進む。引いた牌を
        // そのまま切り返して手変わり前へ戻ることはない。
        assert_eq!(next_discard_after("1m"), next_discard_after("2m"));
        assert_ne!(next_discard_after("1m"), tile("1m"));
        assert_ne!(next_discard_after("2m"), tile("2m"));

        // 1向聴 self-tsumo 軸は 5p / 9p のどちらも確定でき、production の追加深度では 5p が
        // 9p を上回る。流局までの horizon で手変わり1回までの旧設定を使うと 9p が選ばれていた
        // 候補。
        let value_of = |selection: &DiscardActionSelectionWithDiagnostic, discard: &str| {
            selection
                .diagnostic
                .candidates
                .iter()
                .find(|candidate| candidate.evaluation.discard == tile(discard))
                .expect("候補がある")
                .expected_self_tsumo_value
                .expect("self-tsumo continuation を確定できる")
        };
        assert_eq!(value_of(&selection, "5p"), 681_306_057);
        assert_eq!(value_of(&selection, "9p"), 652_767_943);
        assert!(value_of(&selection, "5p") > value_of(&selection, "9p"));
        assert_eq!(selected_discard(&context, &actions), "5p");

        // horizon 18 は流局までの従来の値。
        let legacy = context
            .clone()
            .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
        let legacy_selection = select_discard_action_with_diagnostic(
            &legacy,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        assert_eq!(value_of(&legacy_selection, "5p"), 1_031_805_837);
        assert_eq!(value_of(&legacy_selection, "9p"), 989_272_961);
        assert_eq!(selected_discard(&legacy, &actions), "5p");
    }

    fn two_shanten_ev_regression_context() -> (GameContext, Vec<LegalAction>) {
        const HAND: [&str; 14] = [
            "1m", "1m", "2m", "5m", "8m", "2p", "3p", "4p", "7p", "8p", "9p", "1s", "3s", "9s",
        ];
        let mut used = Vec::new();
        let mut take = |mjai: &str| {
            let tile_type = TileType::from_mjai_type_str(mjai).expect("牌種として読める");
            let tile = TileId::copies(tile_type)
                .find(|tile| !tile.is_red() && !used.contains(tile))
                .expect("未使用の物理牌がある");
            used.push(tile);
            tile
        };
        let tiles: Vec<_> = HAND.iter().map(|tile| take(tile)).collect();
        let (hand, drawn) = tiles.split_at(13);
        let context = GameContext::from_parts_with_table_state(
            Some(drawn[0]),
            hand.to_vec(),
            vec![],
            Some(TileType::from_mjai_type_str("E").unwrap()),
            Some(TileType::from_mjai_type_str("N").unwrap()),
            tiles.clone(),
            Some(0),
            Some(1),
            Default::default(),
            [false; 4],
        )
        .with_table_state_facts(bot_core_table_state(66))
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });
        let actions = tiles
            .iter()
            .map(|&tile| LegalAction::Dahai { tile })
            .collect();
        (context, actions)
    }

    #[test]
    fn the_three_shanten_progress_value_changes_four_sou_to_two_sou() {
        // production の3向聴打牌比較が Progress self-tsumo value を使い、値の高い 2s が
        // 既存の後続軸で勝っていた 4s を上回る。深い値そのものは診断と同じ evaluator から
        // 来ることだけを確認し、全候補の値は固定しない。
        let (context, actions) = three_shanten_progress_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        let index_of = |discard: &str| {
            legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
                .unwrap_or_else(|| panic!("{discard} 候補がある"))
        };
        let value = |discard: &str| {
            metrics.three_shanten[index_of(discard)]
                .progress_self_tsumo_value
                .expect("3向聴 Progress 寄与を確定できる")
        };

        assert_eq!(legal.evaluations.len(), 12);
        assert!(value("2s") > value("4s"));

        // 3向聴 memo を持たせた入力でも既存の前方集計値は変わらない。
        assert_eq!(
            metrics.forward,
            selection_forward_metrics(&context, &legal.tiles, &legal.evaluations)
        );

        // 既存の後続軸だけなら 4s、3向聴 Progress 軸を渡すと 2s。
        let empty_current_tenpai =
            vec![CurrentTenpaiCandidateEvaluation::default(); metrics.forward.len()];
        let selected = |three_shanten: &[ThreeShantenMetrics]| {
            production_selection_with_ties(
                &legal.evaluations,
                &metrics.forward,
                &current_tenpai_metrics(&context, &empty_current_tenpai),
                &metrics.two_shanten,
                three_shanten,
                &IishantenStableOrderFallback::default(),
            )
            .0
            .map(|index| legal.evaluations[index].discard.to_mjai_string())
        };
        assert_eq!(selected(&[]).as_deref(), Some("4s"));
        assert_eq!(selected(&metrics.three_shanten).as_deref(), Some("2s"));

        // 通常打牌の公開入口も同じ打牌を選び、診断の比較理由も同じ軸になる。
        assert_eq!(selected_discard(&context, &actions), "2s");
        let diagnostic = diagnose_legal_evaluations(
            &context,
            &legal,
            &metrics.forward,
            &empty_current_tenpai,
            &metrics.two_shanten,
            &metrics.three_shanten,
            &IishantenStableOrderFallback::default(),
        );
        let candidate = |discard: &str| &diagnostic.candidates[index_of(discard)];
        assert!(candidate("2s").selected);
        assert_eq!(
            candidate("4s").comparison_reason,
            bot_logic::DiscardComparisonReason::ThreeShantenProgressSelfTsumoValue
        );
        assert_eq!(
            candidate("2s").three_shanten_progress_self_tsumo_value,
            Some(value("2s"))
        );
    }

    #[test]
    fn three_shanten_progress_retains_the_more_valuable_isolated_honor() {
        // 東1局4巡目、179m 123479p 1268s C の1mツモ。
        // 両方孤立・非ドラの三向聴候補だが、従来の IsolatedHonor では中切りに決着していた。
        let hand = [24, 35, 36, 42, 45, 50, 63, 69, 72, 79, 94, 102, 133].map(tile);
        let drawn = tile(1);
        let indicator = tile(83);
        let discards = [
            vec![tile(116), tile(128), tile(120)],
            vec![tile(104), tile(2), tile(3)],
            vec![tile(107), tile(123), tile(118)],
            vec![tile(119), tile(122), tile(132)],
        ];
        let visible = hand
            .iter()
            .copied()
            .chain([drawn, indicator])
            .chain(discards.iter().flatten().copied())
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(drawn),
            hand.to_vec(),
            vec![indicator],
            TileType::from_mjai_type_str("E").ok(),
            TileType::from_mjai_type_str("E").ok(),
            visible,
            Some(0),
            Some(0),
            discards,
            [false; 4],
        )
        .with_table_state_facts(TableStateFacts {
            remaining_tiles: Some(57),
            honba: Some(0),
            kyotaku_points: Some(0),
            scores: Some([25000; 4]),
            kyoku: Some(1),
        })
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });
        let actions: Vec<_> = hand
            .iter()
            .copied()
            .chain([drawn])
            .map(|tile| LegalAction::Dahai { tile })
            .collect();
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        let value = |discard: &str| {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
                .unwrap();
            let evaluation = &legal.evaluations[index];
            assert_eq!(evaluation.min_shanten_after_discard(), 3);
            assert!(evaluation.discards_isolated_tile);
            assert_eq!(evaluation.discarded_dora_count, 0);
            metrics.three_shanten[index]
                .progress_self_tsumo_value
                .unwrap()
        };
        assert!(value("1m") > value("C"));
        assert_eq!(selected_discard(&context, &actions), "1m");
    }

    #[test]
    fn three_shanten_progress_resolves_tied_iishanten_discards() {
        // 東3局2巡目。5s → 5p/1s の後で 8m と 7s の浅い比較が同値になり、
        // StableOrder だけで8mを選ぶと初手7s切りを僅かに過大評価していた局面。
        let hand = [0, 8, 21, 30, 37, 52, 55, 66, 72, 74, 83, 84, 96].map(tile);
        let drawn = tile(19);
        let indicator = tile(91);
        let discards = [
            vec![tile(69), tile(122)],
            vec![tile(110)],
            vec![tile(4), tile(15)],
            vec![tile(35), tile(116)],
        ];
        let visible = hand
            .iter()
            .copied()
            .chain([drawn, indicator])
            .chain(discards.iter().flatten().copied())
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(drawn),
            hand.to_vec(),
            vec![indicator],
            TileType::from_mjai_type_str("E").ok(),
            TileType::from_mjai_type_str("N").ok(),
            visible,
            Some(1),
            Some(2),
            discards,
            [false; 4],
        )
        .with_table_state_facts(TableStateFacts {
            remaining_tiles: Some(62),
            honba: Some(0),
            kyotaku_points: Some(0),
            scores: Some([21800, 14800, 20800, 42600]),
            kyoku: Some(3),
        })
        .with_history_furiten_facts(HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });
        let actions: Vec<_> = hand
            .iter()
            .copied()
            .chain([drawn])
            .map(|tile| LegalAction::Dahai { tile })
            .collect();
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        let value = |discard: &str| {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard.to_mjai_string() == discard)
                .unwrap();
            assert_eq!(legal.evaluations[index].min_shanten_after_discard(), 3);
            metrics.three_shanten[index]
                .progress_self_tsumo_value
                .unwrap()
        };
        assert!(value("1p") > 0);
        assert_eq!(value("1p"), value("7s"));
        assert_eq!(value("8p"), value("7s"));
        assert_eq!(selected_discard(&context, &actions), "1p");
    }

    #[test]
    fn the_production_three_shanten_axis_uses_the_progress_only_continuation() {
        // production の3向聴軸は、比較 CLI の B (ProgressOnly) と同じ evaluator を共有する。
        let (context, actions) = three_shanten_progress_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        let progress_only = crate::three_shanten_continuation_comparison::profile_three_shanten_continuation_scope(
            &context,
            &actions,
            crate::three_shanten_continuation_comparison::ThreeShantenContinuationScope::ProgressOnly,
        );

        assert_eq!(progress_only.candidates.len(), legal.evaluations.len());
        for (discard, value, _) in &progress_only.candidates {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard == *discard)
                .expect("比較 CLI の候補は production 候補と同じ");
            assert_eq!(
                metrics.three_shanten[index].progress_self_tsumo_value, *value,
                "{discard:?}"
            );
        }
        assert_eq!(selected_discard(&context, &actions), "2s");
    }

    #[test]
    fn the_three_shanten_diagnostics_measure_the_production_values() {
        // 診断 CLI の値は production 接続後も同じ evaluator から来る。
        let (context, actions) = three_shanten_progress_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let metrics = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        let measured =
            crate::three_shanten_self_tsumo_cost::measure_three_shanten_progress_self_tsumo(
                &context, &actions,
            );

        assert_eq!(measured.candidates.len(), legal.evaluations.len());
        for (discard, value, _) in &measured.candidates {
            let index = legal
                .evaluations
                .iter()
                .position(|evaluation| evaluation.discard == *discard)
                .expect("診断候補は production 候補と同じ");
            assert_eq!(
                metrics.three_shanten[index].progress_self_tsumo_value, *value,
                "{discard:?}"
            );
        }
    }

    #[test]
    fn three_shanten_phase_timing_measures_only_the_three_shanten_progress_evaluation() {
        // 深い3向聴局面は1回の評価が重いため、計測あり・なしの production 実行は公開入口の
        // 2回だけにする。
        use crate::{Agent, NodocchiAgent};
        let (context, actions) = three_shanten_progress_regression_context();
        let timed = NodocchiAgent.act_with_phase_timing(&context, &actions);
        let untimed = NodocchiAgent.act(&context, &actions);
        let phases = timed.phases.normal_discard_phases;

        assert_eq!(timed.action, untimed);
        assert!(
            matches!(untimed, LegalAction::Dahai { tile } if tile.tile_type().to_mjai_string() == "2s"),
            "{untimed:?}"
        );
        assert!(phases.three_shanten_self_tsumo > Duration::ZERO);
        assert_eq!(phases.two_shanten_self_tsumo, Duration::ZERO);
        assert_eq!(timed.two_shanten_self_tsumo_candidates().len(), 0);
        assert!(phases.total() <= timed.phases.normal_discard);
    }

    #[test]
    fn the_three_shanten_phase_stays_zero_outside_the_three_shanten_cohort() {
        let (context, actions) = two_shanten_ev_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let mut timing = NormalDiscardPhaseTimer::started();
        timing.enter(NormalDiscardPhase::ForwardMetrics);
        let metrics = production_selection_metrics_instrumented(
            &context,
            &legal.tiles,
            &legal.evaluations,
            IishantenContinuationScope::ProgressAndSameShanten,
            production_iishanten_continuation_settings(),
            &mut timing,
        );
        timing.enter(NormalDiscardPhase::SelectionFinalize);
        let phases = timing.finish();

        assert!(metrics.three_shanten.is_empty());
        assert_eq!(phases.three_shanten_self_tsumo, Duration::ZERO);
        assert!(phases.two_shanten_self_tsumo > Duration::ZERO);

        use crate::{Agent, NodocchiAgent};
        let timed_action = NodocchiAgent.act_with_phase_timing(&context, &actions);
        assert_eq!(timed_action.action, NodocchiAgent.act(&context, &actions));
        assert_eq!(
            timed_action
                .phases
                .normal_discard_phases
                .three_shanten_self_tsumo,
            Duration::ZERO
        );
    }

    #[test]
    fn two_shanten_phase_timing_preserves_values_and_the_timed_action_breakdown() {
        // 3副露の小さい2向聴局面。比較用に計測あり・なしを実行するが、各 production 実行は
        // それぞれ1回だけ探索する。cohort 外の候補を含む門前局面は下の EV regression で確認する。
        let tiles = [0, 53, 104, 124, 128].map(tile);
        let melds = [108, 112, 116].map(|base| {
            Meld::new(
                MeldKind::Pon,
                (base..base + 3).map(tile).collect(),
                Some(tile(base)),
            )
        });
        let visible = tiles
            .iter()
            .copied()
            .chain(melds.iter().flat_map(|meld| meld.tiles().iter().copied()))
            .collect();
        let context = GameContext::from_parts_with_melds(
            Some(tiles[4]),
            tiles[..4].to_vec(),
            vec![],
            TileType::from_mjai_type_str("E").ok(),
            TileType::from_mjai_type_str("N").ok(),
            visible,
            Some(0),
            Some(1),
            Default::default(),
            [false; 4],
            [melds.to_vec(), vec![], vec![], vec![]],
        )
        .with_table_state_facts(bot_core_table_state(66));
        let actions = tiles.map(|tile| LegalAction::Dahai { tile });
        let legal = legal_discard_evaluations(&context, &actions);
        let mut timing = NormalDiscardPhaseTimer::started();
        timing.enter(NormalDiscardPhase::ForwardMetrics);
        let timed = production_selection_metrics_instrumented(
            &context,
            &legal.tiles,
            &legal.evaluations,
            IishantenContinuationScope::ProgressAndSameShanten,
            production_iishanten_continuation_settings(),
            &mut timing,
        );
        timing.enter(NormalDiscardPhase::SelectionFinalize);
        let candidates = timing.take_two_shanten_self_tsumo_candidates();
        let phases = timing.finish();
        let untimed = production_selection_metrics(&context, &legal.tiles, &legal.evaluations);
        assert_eq!(timed.forward, untimed.forward);
        assert_eq!(timed.two_shanten, untimed.two_shanten);
        assert!(!candidates.is_empty());
        assert!(
            timed
                .two_shanten
                .progress_diagnostic
                .candidates
                .iter()
                .all(|candidate| candidate.progress_self_tsumo_value.is_some())
        );
        let targets = timed
            .two_shanten
            .progress_diagnostic
            .candidates
            .iter()
            .map(|candidate| candidate.discard)
            .collect::<Vec<_>>();
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.discard)
                .collect::<Vec<_>>(),
            targets
        );
        assert!(
            candidates
                .iter()
                .map(|candidate| candidate.elapsed)
                .sum::<Duration>()
                <= phases.two_shanten_self_tsumo
        );

        // 実際の公開入口まで候補が伝わることも確認する。判断は通常 act() と同じ。
        use crate::{Agent, NodocchiAgent};
        let timed_action = NodocchiAgent.act_with_phase_timing(&context, &actions);
        assert_eq!(timed_action.action, NodocchiAgent.act(&context, &actions));
        assert_eq!(
            timed_action
                .two_shanten_self_tsumo_candidates()
                .map(|(discard, _)| discard)
                .collect::<Vec<_>>(),
            targets
        );
        assert!(
            timed_action
                .two_shanten_self_tsumo_candidates()
                .map(|(_, elapsed)| elapsed)
                .sum::<Duration>()
                <= timed_action
                    .phases
                    .normal_discard_phases
                    .two_shanten_self_tsumo
        );
    }

    #[test]
    fn the_two_shanten_progress_value_changes_five_man_to_eight_man() {
        let (context, actions) = two_shanten_ev_regression_context();
        let legal = legal_discard_evaluations(&context, &actions);
        let mut timing = NormalDiscardPhaseTimer::started();
        timing.enter(NormalDiscardPhase::ForwardMetrics);
        let metrics = production_selection_metrics_instrumented(
            &context,
            &legal.tiles,
            &legal.evaluations,
            IishantenContinuationScope::ProgressAndSameShanten,
            production_iishanten_continuation_settings(),
            &mut timing,
        );
        timing.enter(NormalDiscardPhase::SelectionFinalize);
        let candidates = timing.take_two_shanten_self_tsumo_candidates();
        let phases = timing.finish();
        assert_eq!(metrics.two_shanten.progress_diagnostic.candidates.len(), 3);
        let value = |discard: &str| {
            metrics
                .two_shanten
                .progress_diagnostic
                .candidate(TileType::from_mjai_type_str(discard).unwrap())
                .and_then(|candidate| candidate.progress_self_tsumo_value)
                .expect("2向聴 Progress 寄与を確定できる")
        };

        // 全 ForwardTargets を同じ Progress-only 尺度で順位付けする。
        assert_eq!(value("5m"), 40_579_757);
        assert_eq!(value("8m"), 43_237_279);
        assert_eq!(value("9s"), 41_878_243);
        assert!(value("8m") > value("9s") && value("9s") > value("5m"));
        assert_eq!(metrics.two_shanten.full_pair, None);

        let empty_current_tenpai =
            vec![CurrentTenpaiCandidateEvaluation::default(); metrics.forward.len()];
        let no_two_shanten = TwoShantenProductionSelection::default();
        let before = selection_from_legal_evaluations(
            &context,
            &legal,
            &metrics.forward,
            &empty_current_tenpai,
            &no_two_shanten,
            &[],
            &IishantenStableOrderFallback::default(),
            &actions,
        );
        let after = selection_from_legal_evaluations(
            &context,
            &legal,
            &metrics.forward,
            &empty_current_tenpai,
            &metrics.two_shanten,
            &[],
            &IishantenStableOrderFallback::default(),
            &actions,
        );
        assert_eq!(before.evaluation.unwrap().discard.to_mjai_string(), "5m");
        assert_eq!(after.evaluation.unwrap().discard.to_mjai_string(), "8m");

        let diagnostic = diagnose_legal_evaluations(
            &context,
            &legal,
            &metrics.forward,
            &empty_current_tenpai,
            &metrics.two_shanten,
            &[],
            &IishantenStableOrderFallback::default(),
        );
        for (discard, expected) in [("8m", 43_237_279), ("9s", 41_878_243), ("5m", 40_579_757)] {
            let candidate = diagnostic
                .candidates
                .iter()
                .find(|candidate| candidate.evaluation.discard.to_mjai_string() == discard)
                .unwrap_or_else(|| panic!("{discard} 候補がある"));
            assert_eq!(
                candidate.two_shanten_progress_self_tsumo_value,
                Some(expected)
            );
            assert_eq!(candidate.two_shanten_expected_self_tsumo_value, None);
            assert_eq!(candidate.expected_self_tsumo_value, None);
        }
        let five_man = diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "5m")
            .expect("5m 候補がある");
        assert_eq!(
            five_man.comparison_reason,
            bot_logic::DiscardComparisonReason::TwoShantenProgressSelfTsumoValue
        );
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.discard.to_mjai_string())
                .collect::<Vec<_>>(),
            ["5m", "8m", "9s"]
        );
        assert_eq!(
            candidates.len(),
            metrics.two_shanten.progress_diagnostic.candidates.len()
        );
        assert!(
            candidates
                .iter()
                .map(|candidate| candidate.elapsed)
                .sum::<Duration>()
                <= phases.two_shanten_self_tsumo,
            "{phases:?}"
        );
        assert!(phases.forward_metrics_phases.total() <= phases.forward_metrics);
    }

    #[test]
    fn the_self_tsumo_continuation_changes_the_selected_discard() {
        // 山の残枚数が分かる局面だけ新しい軸が効き、選ぶ打牌が変わる。
        let (unknown_wall, actions) = value_context(&SELF_TSUMO_FLIP_HAND, "1p");
        let (known_wall, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);

        assert_eq!(selected_discard(&unknown_wall, &actions), "5s");
        assert_eq!(selected_discard(&known_wall, &actions), "9s");
    }

    // production comparator と同じ入力から1向聴 StableOrder fallback を1回求める。
    fn production_stable_order_fallback(
        context: &GameContext,
        actions: &[LegalAction],
    ) -> IishantenStableOrderFallback {
        let legal = legal_discard_evaluations(context, actions);
        let metrics = production_selection_metrics(context, &legal.tiles, &legal.evaluations);
        let current_tenpai = current_tenpai_candidate_evaluations(
            context,
            &legal.tiles,
            &legal.evaluations,
            actions,
        );
        iishanten_stable_order_fallback(
            context,
            &legal,
            &metrics.forward,
            &current_tenpai,
            &metrics.two_shanten,
            &metrics.three_shanten,
            production_iishanten_continuation_settings(),
            &mut NormalDiscardPhaseTimer::disabled(),
        )
    }

    #[test]
    fn the_stable_order_fallback_evaluates_nothing_without_a_full_h12_tie() {
        // 既存軸で決着する1向聴・2向聴・3向聴・聴牌では cohort ができず、UNTIL_RYUKYOKU の追加
        // 評価を1件も行わない。phase の計測も 0 のまま。
        let cases = [
            (
                "iishanten decided by ExpectedSelfTsumoValue",
                self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60),
            ),
            ("two shanten", two_shanten_ev_regression_context()),
            ("three shanten", three_shanten_progress_regression_context()),
            ("tenpai", (tenpai_context(&[]), tenpai_actions())),
        ];
        for (name, (context, actions)) in cases {
            assert_eq!(context.self_tsumo_horizon(), SelfTsumoHorizon::PRODUCTION);
            let fallback = production_stable_order_fallback(&context, &actions);
            assert_eq!(fallback, IishantenStableOrderFallback::default(), "{name}");
            assert_eq!(fallback.candidates, 0, "{name}");

            let mut timing = NormalDiscardPhaseTimer::started();
            let timed =
                select_discard_action_with_evaluation_instrumented(&context, &actions, &mut timing);
            assert_eq!(
                timing.finish().iishanten_stable_order_fallback,
                Duration::ZERO,
                "{name}"
            );
            assert_eq!(
                timed,
                select_discard_action_with_evaluation(&context, &actions),
                "{name}"
            );
        }

        // EV で決着した1向聴の winner は fallback の有無に依らず同じ。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let diagnostic = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        )
        .diagnostic;
        assert!(diagnostic.candidates.iter().all(|candidate| {
            candidate.until_ryukyoku_expected_self_tsumo_value.is_none()
                && candidate.comparison_reason
                    != bot_logic::DiscardComparisonReason::UntilRyukyokuExpectedSelfTsumoValue
        }));
        assert_eq!(selected_discard(&context, &actions), "9s");
    }

    #[test]
    fn the_new_winner_has_the_higher_expected_self_tsumo_value() {
        // 期待結果は threshold ではなく、確率 × ツモ支払いの計算結果そのものから決まる。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let legal = legal_discard_evaluations(&context, &actions);
        let valuator = ProductionProspectiveValuator::new(&context);
        let metrics = forward_metrics(
            &lookahead_inputs(
                &context,
                &legal.tiles,
                &valuator,
                LookaheadDiagnosticScope::None,
            ),
            &legal.evaluations,
        );

        let value = |discard: &str| {
            metric_of(&legal.evaluations, &metrics, discard)
                .expected_self_tsumo_value
                .expect("ツモ打点を確定できる")
        };
        assert!(
            value("9s") > value("5s"),
            "9s: {}, 5s: {}",
            value("9s"),
            value("5s")
        );
    }

    #[test]
    fn the_losing_candidate_reports_the_self_tsumo_axis() {
        // 診断の比較理由も production selection と同じ軸になる。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let selection = select_discard_action_with_diagnostic(
            &context,
            &actions,
            LookaheadDiagnosticScope::None,
        );
        let candidate = selection
            .diagnostic
            .candidates
            .iter()
            .find(|candidate| candidate.evaluation.discard.to_mjai_string() == "5s")
            .expect("打 5s の候補がある");

        assert!(!candidate.selected);
        assert_eq!(
            candidate.comparison_reason,
            bot_logic::DiscardComparisonReason::ExpectedSelfTsumoValue
        );
    }

    #[test]
    fn the_self_tsumo_axis_does_not_depend_on_the_candidate_order() {
        // 候補の列挙順を変えても選ぶ打牌は変わらない。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let mut reversed = actions.clone();
        reversed.reverse();

        assert_eq!(
            selected_discard(&context, &actions),
            selected_discard(&context, &reversed)
        );
    }

    #[test]
    fn the_diagnostic_scope_does_not_change_the_self_tsumo_selection() {
        // 詳細診断をどこまで構築しても、打牌選択の結果も使う値も変わらない。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let selections: Vec<_> = [
            LookaheadDiagnosticScope::None,
            LookaheadDiagnosticScope::LOOKAHEAD,
            LookaheadDiagnosticScope::SAME_SHANTEN_DOWNSTREAM,
        ]
        .into_iter()
        .map(|scope| select_discard_action_with_diagnostic(&context, &actions, scope))
        .collect();

        for selection in &selections {
            assert_eq!(selection.selection.action, selections[0].selection.action);
            assert_eq!(
                selection.selection.iishanten_forward_metrics,
                selections[0].selection.iishanten_forward_metrics,
            );
        }
        assert!(
            selections[0]
                .selection
                .iishanten_forward_metrics
                .expect("1向聴の前方集計値がある")
                .expected_self_tsumo_value
                .is_some()
        );
    }

    #[test]
    fn a_two_shanten_candidate_set_does_not_reuse_the_iishanten_value_field() {
        // 2向聴 EV を有効化しても1向聴用フィールドは `None` のままで、意味を混ぜない。
        let hand: [&str; 14] = [
            "1m", "4m", "7m", "1p", "4p", "7p", "1s", "4s", "7s", "E", "S", "W", "N", "P",
        ];
        let (unknown_wall, actions) = value_context(&hand, "1p");
        let (known_wall, _) = self_tsumo_context(&hand, "1p", 60);

        let metrics = |context: &GameContext| {
            let legal = legal_discard_evaluations(context, &actions);
            let valuator = ProductionProspectiveValuator::new(context);
            forward_metrics(
                &lookahead_inputs(
                    context,
                    &legal.tiles,
                    &valuator,
                    LookaheadDiagnosticScope::None,
                ),
                &legal.evaluations,
            )
        };

        assert_eq!(metrics(&known_wall), metrics(&unknown_wall));
        assert!(
            metrics(&known_wall)
                .iter()
                .all(|metric| metric.expected_self_tsumo_value.is_none())
        );
    }

    #[test]
    fn the_own_future_draws_come_from_the_remaining_wall() {
        // 残り自摸機会は山の残枚数の4分の1で、巡目や河の枚数から推測しない。
        let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        assert_eq!(own_future_draws(&context), Some(15));

        let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 3);
        assert_eq!(own_future_draws(&context), Some(0));

        let (unknown_wall, _) = value_context(&SELF_TSUMO_FLIP_HAND, "1p");
        assert_eq!(own_future_draws(&unknown_wall), None);
    }

    fn self_tsumo_facts_of(context: &GameContext) -> Option<bot_logic::SelfTsumoFacts> {
        let valuator = ProductionProspectiveValuator::new(context);
        lookahead_inputs(
            context,
            context.hand_tiles(),
            &valuator,
            LookaheadDiagnosticScope::None,
        )
        .self_tsumo_facts()
    }

    fn with_horizon(
        context: &GameContext,
        horizon_turn: u32,
        late_min_future_draws: u32,
    ) -> GameContext {
        context.clone().with_self_tsumo_horizon(SelfTsumoHorizon {
            horizon_turn,
            late_min_future_draws,
        })
    }

    #[test]
    fn the_self_tsumo_facts_use_the_production_soft_horizon() {
        let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        assert_eq!(context.self_tsumo_horizon(), SelfTsumoHorizon::PRODUCTION);
        assert_eq!(own_future_draws(&context), Some(15));
        assert_eq!(
            effective_own_future_draws(&context, own_future_draws(&context)),
            Some(9)
        );
        assert_eq!(
            self_tsumo_facts_of(&context).map(|facts| facts.own_future_draws),
            Some(9)
        );

        for (remaining_tiles, effective) in [(40, 4), (32, 2), (20, 2), (8, 2), (7, 1), (3, 0)] {
            let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", remaining_tiles);
            assert_eq!(
                self_tsumo_facts_of(&context).map(|facts| facts.own_future_draws),
                Some(effective),
                "remaining {remaining_tiles}"
            );
        }
    }

    #[test]
    fn the_until_ryukyoku_horizon_keeps_the_raw_own_future_draws() {
        // horizon 18 は従来の floor(remaining_tiles / 4) と同じ自摸機会になる。
        for remaining_tiles in [69, 60, 33, 12, 7, 4, 3, 0] {
            let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", remaining_tiles);
            let legacy = context
                .clone()
                .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
            assert_eq!(
                self_tsumo_facts_of(&legacy).map(|facts| facts.own_future_draws),
                Some(remaining_tiles / 4),
                "remaining {remaining_tiles}"
            );
            assert_eq!(
                self_tsumo_facts_of(&with_horizon(&context, 18, 2)),
                self_tsumo_facts_of(&legacy)
            );
        }
    }

    #[test]
    fn the_effective_own_future_draws_follow_the_horizon_turn() {
        let (context, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 64);
        let draws = |turn| {
            self_tsumo_facts_of(&with_horizon(&context, turn, 2))
                .map(|facts| facts.own_future_draws)
        };
        assert_eq!(
            [12, 14, 16, 18].map(draws),
            [Some(10), Some(12), Some(14), Some(16)]
        );

        let (late, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 28);
        let draws = |turn| {
            self_tsumo_facts_of(&with_horizon(&late, turn, 2)).map(|facts| facts.own_future_draws)
        };
        assert_eq!(
            [12, 14, 16, 18].map(draws),
            [Some(2), Some(3), Some(5), Some(7)]
        );
    }

    #[test]
    fn an_unknown_wall_stays_unknown_under_any_horizon() {
        let (unknown_wall, _) = value_context(&SELF_TSUMO_FLIP_HAND, "1p");
        for horizon_turn in [0, 12, 18] {
            let context = with_horizon(&unknown_wall, horizon_turn, 2);
            assert_eq!(
                effective_own_future_draws(&context, own_future_draws(&context)),
                None
            );
            assert_eq!(self_tsumo_facts_of(&context), None);
        }
    }

    #[test]
    fn a_longer_horizon_never_lowers_the_iishanten_expected_self_tsumo_value() {
        let (base, actions) = same_shanten_next_discard_regression_context();
        let values = |turn| {
            let context = with_horizon(&base, turn, 2);
            let legal = legal_discard_evaluations(&context, &actions);
            let valuator = ProductionProspectiveValuator::new(&context);
            forward_metrics(
                &lookahead_inputs(
                    &context,
                    &legal.tiles,
                    &valuator,
                    LookaheadDiagnosticScope::None,
                ),
                &legal.evaluations,
            )
            .iter()
            .map(|metric| metric.expected_self_tsumo_value)
            .collect::<Vec<_>>()
        };
        let by_turn = [12, 14, 16, 18].map(values);
        assert!(by_turn[0].iter().any(Option::is_some));
        for pair in by_turn.windows(2) {
            for (shorter, longer) in pair[0].iter().zip(&pair[1]) {
                assert_eq!(shorter.is_some(), longer.is_some());
                assert!(shorter <= longer, "{shorter:?} > {longer:?}");
            }
            assert!(
                pair[0]
                    .iter()
                    .zip(&pair[1])
                    .any(|(shorter, longer)| shorter < longer)
            );
        }
    }

    // 34567899m 5799p 34s の1向聴に下家リーチが入った局面。Push/Fold が1向聴の攻撃価値を使う。
    fn reach_threat_iishanten_context(
        remaining_tiles: u32,
        horizon_turn: u32,
    ) -> (GameContext, Vec<LegalAction>) {
        const HAND: [&str; 14] = [
            "3m", "4m", "5m", "6m", "7m", "8m", "9m", "9m", "5p", "7p", "9p", "9p", "3s", "4s",
        ];
        let (context, actions) =
            value_context_with_reached(&HAND, "3m", true, [false, true, false, false]);
        let context = context
            .with_table_state_facts(bot_core_table_state(remaining_tiles))
            .with_self_tsumo_horizon(SelfTsumoHorizon {
                horizon_turn,
                late_min_future_draws: 2,
            });
        (context, actions)
    }

    // 全1向聴候補を UNTIL_RYUKYOKU で評価した値。検証用の baseline で、production の Push/Fold
    // はこの全候補評価を行わない。
    fn until_ryukyoku_values(
        context: &GameContext,
        actions: &[LegalAction],
    ) -> Vec<(TileType, Option<u64>)> {
        let context = context
            .clone()
            .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
        let legal = legal_discard_evaluations(&context, actions);
        let valuator = ProductionProspectiveValuator::new(&context);
        let inputs = with_production_iishanten_continuation(lookahead_inputs(
            &context,
            &legal.tiles,
            &valuator,
            LookaheadDiagnosticScope::None,
        ));
        legal
            .evaluations
            .iter()
            .filter(|evaluation| evaluation.min_shanten_after_discard() == IISHANTEN_SHANTEN)
            .map(|evaluation| {
                (
                    evaluation.discard,
                    forward_metrics_for_candidate(&inputs, evaluation).expected_self_tsumo_value,
                )
            })
            .collect()
    }

    #[test]
    fn the_push_pull_expected_self_tsumo_value_does_not_follow_the_configured_horizon() {
        let runs = [12, 14, 16, 18].map(|turn| {
            let (context, actions) = reach_threat_iishanten_context(66, turn);
            let (selection, offense) = selected_offense(&context, &actions);
            (
                selection.evaluation.expect("選択できる").discard,
                offense.iishanten_selection_expected_self_tsumo_value(),
                offense.iishanten_push_pull_expected_self_tsumo_value(),
            )
        });

        // どの horizon でも同じ候補を選び、Push/Fold 用の値は UNTIL_RYUKYOKU の尺度で一定。
        let (discard, _, push_pull) = runs[0];
        assert_eq!(discard.to_mjai_string(), "5p");
        assert!(push_pull.is_some());
        for &(other, _, other_push_pull) in &runs {
            assert_eq!(other, discard);
            assert_eq!(other_push_pull, push_pull);
        }

        // 選択用の値は configured horizon に追従する。
        for pair in runs.windows(2) {
            assert!(pair[0].1 < pair[1].1, "{:?} >= {:?}", pair[0].1, pair[1].1);
        }
        // horizon 18 では選択用の値と Push/Fold 用の値が一致する。
        assert_eq!(runs[3].1, push_pull);

        let (context, actions) = reach_threat_iishanten_context(66, 12);
        assert_eq!(
            until_ryukyoku_values(&context, &actions)
                .into_iter()
                .find(|&(candidate, _)| candidate == discard)
                .map(|(_, value)| value),
            Some(push_pull)
        );
    }

    #[test]
    fn a_combined_threat_does_not_evaluate_the_push_pull_expected_self_tsumo_value() {
        // Combined threat の一向聴は攻撃価値によらず降りるので、Push/Fold 用の値を評価し直さない。
        let (context, actions) = reach_threat_iishanten_context(66, 12);
        let selection = select_discard_action_with_evaluation(&context, &actions);
        let mut facts = player_threat_facts_from_context(&context);
        facts[2].meld_count = 3;
        facts[2].open_meld_count = 3;
        let inputs = push_pull_inputs_from_threat_facts(
            &context,
            facts,
            selection.evaluation.as_ref(),
            selection.iishanten_forward_metrics,
            selection.tenpai_wait.as_ref(),
            selection.tenpai_offense_value,
            &actions,
        );
        assert!(inputs.has_combined_threat());
        let offense = inputs.offense.expect("攻撃評価がある");
        assert_eq!(offense.min_shanten_after_discard, IISHANTEN_SHANTEN);
        assert!(
            offense
                .iishanten_selection_expected_self_tsumo_value()
                .is_some()
        );
        assert_eq!(
            offense.iishanten_push_pull_expected_self_tsumo_value(),
            None
        );
        assert_eq!(
            decide_push_pull(&inputs).reason,
            PushPullReason::IishantenAgainstCombinedThreat
        );

        let (_, reach_offense) = selected_offense(&context, &actions);
        assert!(
            reach_offense
                .iishanten_push_pull_expected_self_tsumo_value()
                .is_some()
        );
    }

    #[test]
    fn multiple_reaches_do_not_evaluate_the_push_pull_expected_self_tsumo_value() {
        // 他家リーチ2人以上の一向聴は攻撃価値によらず降りるので、Push/Fold 用の値を評価し直さない。
        let (context, actions) = reach_threat_iishanten_context(66, 12);
        let selection = select_discard_action_with_evaluation(&context, &actions);
        for extra_reachers in [&[2][..], &[2, 3][..]] {
            let mut facts = player_threat_facts_from_context(&context);
            for &seat in extra_reachers {
                facts[seat].reached = true;
            }
            let inputs = push_pull_inputs_from_threat_facts(
                &context,
                facts,
                selection.evaluation.as_ref(),
                selection.iishanten_forward_metrics,
                selection.tenpai_wait.as_ref(),
                selection.tenpai_offense_value,
                &actions,
            );
            assert_eq!(
                usize::from(inputs.opponent_reach_count),
                1 + extra_reachers.len()
            );
            assert!(!inputs.has_combined_threat());
            let offense = inputs.offense.expect("攻撃評価がある");
            assert_eq!(offense.min_shanten_after_discard, IISHANTEN_SHANTEN);
            assert!(
                offense
                    .iishanten_selection_expected_self_tsumo_value()
                    .is_some()
            );
            assert_eq!(
                offense.iishanten_push_pull_expected_self_tsumo_value(),
                None
            );
            assert_eq!(
                decide_push_pull(&inputs),
                PushPullDecision {
                    mode: PushPullMode::Fold,
                    reason: PushPullReason::IishantenAgainstReach,
                }
            );
        }

        let (_, reach_offense) = selected_offense(&context, &actions);
        assert!(
            reach_offense
                .iishanten_push_pull_expected_self_tsumo_value()
                .is_some()
        );
    }

    #[test]
    fn an_until_ryukyoku_configured_horizon_reuses_the_selection_value() {
        let (context, actions) = reach_threat_iishanten_context(66, 18);
        let context = context.with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
        let (selection, offense) = selected_offense(&context, &actions);
        let evaluation = selection.evaluation.as_ref().expect("選択できる");

        assert!(
            offense
                .iishanten_selection_expected_self_tsumo_value()
                .is_some()
        );
        assert_eq!(
            offense.iishanten_push_pull_expected_self_tsumo_value(),
            offense.iishanten_selection_expected_self_tsumo_value()
        );
        // 再評価しても同じ値になる。
        assert_eq!(
            offense.iishanten_push_pull_expected_self_tsumo_value(),
            push_pull_iishanten_expected_self_tsumo_value(&context, evaluation, None)
        );
    }

    #[test]
    fn a_changed_selection_is_evaluated_at_until_ryukyoku_for_the_push_pull() {
        // 終盤では horizon によって選ぶ打牌が変わる。Push/Fold 用の値はそれぞれ選ばれた候補の
        // UNTIL_RYUKYOKU 値になる。
        let baseline = {
            let (context, actions) = reach_threat_iishanten_context(30, 18);
            until_ryukyoku_values(&context, &actions)
        };
        let value_of = |discard: TileType| {
            baseline
                .iter()
                .find(|&&(candidate, _)| candidate == discard)
                .and_then(|&(_, value)| value)
        };

        let runs = [12, 18].map(|turn| {
            let (context, actions) = reach_threat_iishanten_context(30, turn);
            let (selection, offense) = selected_offense(&context, &actions);
            (
                selection.evaluation.expect("選択できる").discard,
                offense.iishanten_push_pull_expected_self_tsumo_value(),
            )
        });
        assert_ne!(runs[0].0, runs[1].0, "{runs:?}");
        for (discard, push_pull) in runs {
            assert!(push_pull.is_some());
            assert_eq!(push_pull, value_of(discard), "{}", discard.to_mjai_string());
        }
    }

    #[test]
    fn the_push_pull_value_reevaluates_only_the_selected_candidate() {
        use crate::prospective_value::tenpai_value_memo_counter;

        let (context, actions) = reach_threat_iishanten_context(66, 12);
        let selection = select_discard_action_with_evaluation(&context, &actions);
        let evaluation = selection.evaluation.as_ref().expect("選択できる");

        let (value, hits, misses) = tenpai_value_memo_counter::count_during(|| {
            push_pull_iishanten_expected_self_tsumo_value(
                &context,
                evaluation,
                selection.iishanten_forward_metrics,
            )
        });
        assert!(value.is_some());

        // 選んだ1候補だけを UNTIL_RYUKYOKU で評価した場合と同じ仕事量で、全候補の評価より少ない。
        let until = context
            .clone()
            .with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
        let (single, single_hits, single_misses) = tenpai_value_memo_counter::count_during(|| {
            selected_iishanten_forward_metrics_from_context(&until, evaluation)
        });
        assert_eq!(
            single.and_then(|metrics| metrics.expected_self_tsumo_value),
            value
        );
        assert_eq!((hits, misses), (single_hits, single_misses));

        let (_, all_hits, all_misses) =
            tenpai_value_memo_counter::count_during(|| until_ryukyoku_values(&context, &actions));
        assert!(hits + misses < all_hits + all_misses);
    }

    #[test]
    fn the_push_pull_value_is_not_evaluated_without_a_threat_or_a_known_wall() {
        // 明確な threat が無い局面では Push/Fold がこの値を使わないので評価しない。
        let (context, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let (_, offense) = selected_offense(&context, &actions);
        assert!(
            offense
                .iishanten_selection_expected_self_tsumo_value()
                .is_some()
        );
        assert_eq!(
            offense.iishanten_push_pull_expected_self_tsumo_value(),
            None
        );

        // 残り山が unknown なら UNTIL_RYUKYOKU の値も確定せず、押さない。
        const HAND: [&str; 14] = [
            "3m", "4m", "5m", "6m", "7m", "8m", "9m", "9m", "5p", "7p", "9p", "9p", "3s", "4s",
        ];
        let (unknown_wall, actions) =
            value_context_with_reached(&HAND, "3m", true, [false, true, false, false]);
        let selection = select_discard_action_with_evaluation(&unknown_wall, &actions);
        let inputs = push_pull_inputs_from_threat_facts(
            &unknown_wall,
            player_threat_facts_from_context(&unknown_wall),
            selection.evaluation.as_ref(),
            selection.iishanten_forward_metrics,
            None,
            None,
            &actions,
        );
        let offense = inputs.offense.expect("攻撃評価がある");
        assert_eq!(offense.min_shanten_after_discard, 1);
        assert_eq!(
            offense.iishanten_push_pull_expected_self_tsumo_value(),
            None
        );
        assert_eq!(
            crate::push_pull::decide_push_pull(&inputs).mode,
            crate::push_pull::PushPullMode::Fold
        );
    }

    #[test]
    fn the_soft_horizon_only_shifts_the_starting_own_draws() {
        // 経路確率も terminal scoring も変えないので、horizon 12 の値は自摸機会が同じになる
        // horizon 18 の値と一致する。
        let (production, actions) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 60);
        let (legacy, _) = self_tsumo_context(&SELF_TSUMO_FLIP_HAND, "1p", 36);
        let legacy = legacy.with_self_tsumo_horizon(SelfTsumoHorizon::UNTIL_RYUKYOKU);
        let metrics = |context: &GameContext| {
            let legal = legal_discard_evaluations(context, &actions);
            let valuator = ProductionProspectiveValuator::new(context);
            forward_metrics(
                &lookahead_inputs(
                    context,
                    &legal.tiles,
                    &valuator,
                    LookaheadDiagnosticScope::None,
                ),
                &legal.evaluations,
            )
            .iter()
            .map(|metric| metric.expected_self_tsumo_value)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            self_tsumo_facts_of(&production),
            self_tsumo_facts_of(&legacy)
        );
        assert_eq!(metrics(&production), metrics(&legacy));
    }
}
