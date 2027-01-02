//! 打牌選択用の前方集計値と、それを含む打牌比較。
//!
//! [`DiscardEvaluation`] は「その打牌をした直後の13枚」を1手だけ見る評価で、この module が持つ
//! のは「有効牌を引いた後の形」を比較する selection 専用の集計値。1向聴ではテンパイ待ち、
//! 2向聴以上では次打牌後の受け入れとして解釈する。責務が
//! 別なので前方集計値を [`DiscardEvaluation`] へ持ち込まず、`evaluate_discards_with_seen()` が
//! 再帰的に前方探索を始める構造も作らない。
//!
//! 集計値そのものは既存の2手先評価 ([`crate::lookahead`]) が返す next best
//! [`DiscardEvaluation`] から求める。テンパイ専用の待ち計算器は持たず、テンパイ形の
//! `acceptance_total_remaining()` / `acceptance_type_count()` をそのまま和了牌の残枚数・待ち牌
//! 種類数として使う。
//!
//! # 打点込みの集計値
//!
//! 将来テンパイの確定打点を重みに含めた [`WeightedForwardMetric::prospective_value`] も持つ。
//! 打点そのものは bot-logic の責務ではないため、上位層が渡す評価器
//! ([`crate::lookahead::ProspectiveTenpaiValuator`]) の結果をそのまま集計するだけで、ここでは
//! Reach / Damaten policy も点数計算も持たない。確定できない枝がある候補と、集計対象の枝が
//! 1つも無い候補は打点込みの値を持たない (`None`)。
//!
//! # 打点込みの軸は候補集合単位で決める
//!
//! 打点を確定できない候補が混ざる場合に「その2候補だけ打点軸を飛ばす」と比較が循環する。
//!
//! ```text
//! A: 打点 100 / 待ち 1
//! B: 打点  50 / 待ち 3
//! C: 打点 不明 / 待ち 2
//!
//! A > B (打点) / B > C (待ち) / C > A (待ち)
//! ```
//!
//! そのため軸の有効・無効は候補ごとや比較ごとではなく、pre-acceptance 軸まで同順位になる候補
//! 集合 (cohort) 単位で決める ([`resolve_prospective_value_axis`] /
//! [`resolve_current_tenpai_value_axis`])。cohort の全候補で打点が
//! 確定している場合だけ軸を残し、1件でも確定しない場合は cohort 全体で軸を無効化して既存
//! weighted wait 以降へ委ねる。
//!
//! # self-tsumo continuation の軸
//!
//! 1向聴では、向聴数を下げる枝と1回だけ手変わりする枝を同じ尺度へ揃えた
//! [`ForwardMetrics::expected_self_tsumo_value`] を打点込みの軸より先に比較する。値そのものは
//! 2手先評価 ([`crate::lookahead`]) が [`crate::self_tsumo`] の確率模型で集計したもので、ここでは
//! 係数も threshold も持たない。確定しない値を持ち得る点も同じなので、軸の有効・無効は打点込みの
//! 軸と同じ cohort 単位の解決を通す。
//!
//! 2向聴では、production はまず Progress 枝だけの
//! [`TwoShantenMetrics::expected_self_tsumo_value`] で ForwardTargets cohort 全体を順位付ける。
//! provisional 上位2候補の値が異なり、かつ捨てる通常ドラ枚数が異なる場合だけ、
//! その2候補を Progress + 1回だけの SameShanten の Full 値で pairwise 再比較する。
//! Progress と Full は同じ候補配列に混ぜず、どちらもそれぞれ同一尺度の集合として
//! この comparator を通る。起点の異なる1向聴の値とは別 field で保持し、1向聴や
//! 3向聴以上の候補には適用しない。
//!
//! 3向聴では、Progress 枝だけの
//! [`ThreeShantenMetrics::progress_self_tsumo_value`] を1つの軸として比較する。SameShanten の
//! 再比較段は持たず、同値または cohort 単位で軸が無効な場合はそのまま既存の後続軸へ落ちる。
//! 2向聴とも1向聴とも起点が違うため別 field で保持し、3向聴以外の候補には適用しない。
//!
//! 現在聴牌では、全候補が非フリテンの cohort は既存 Ron offense weighted total を維持する。
//! `PermanentFuriten::Yes` を含み、全候補の恒常フリテンと self-tsumo value が確定した cohort
//! だけ、Ron を含まない共通尺度として current-tenpai self-tsumo expected payment を使う。
//! Ron の生値との加算や換算は行わない。
//!
//! 全候補が恒常フリテンの cohort については、上位層が Reach timing policy を織り込んだ
//! self-tsumo value を全候補分確定できた場合だけ、そちらを尺度にする
//! ([`current_tenpai_continuation_targets`])。1件でも確定しない場合は現在の待ちのままの
//! self-tsumo expected payment へ戻る。どちらの値も上位層が求めたもので、この層は timing
//! policy も threshold も持たない。
//!
//! # 1向聴 StableOrder fallback
//!
//! 1向聴で production horizon の全既存軸が決着しなかった場合だけ、winner と完全同値な cohort を
//! [`crate::self_tsumo::SelfTsumoHorizon::UNTIL_RYUKYOKU`] の ExpectedSelfTsumoValue で比べ直す
//! ([`iishanten_stable_order_fallback_cohort`] /
//! [`best_discard_selection_index_with_stable_order_fallback`])。軸は StableOrder の直前にだけ
//! 置き、値は cohort の全候補で確定した場合だけ cohort に入れるので、既存軸で決着する候補の組の
//! 順序は変わらない。値そのものは上位層が既存の1向聴 continuation で求める。

use crate::discard::{
    DiscardComparison, DiscardComparisonReason, DiscardEvaluation, DiscardEvaluationView,
    compare_discard_before_acceptance, compare_discard_from_acceptance,
};
use crate::furiten::PermanentFuriten;

/// 既存 weighted tenpai wait を適用する現在打牌後の向聴数。
pub(crate) const TENPAI_WAIT_TARGET_SHANTEN: i8 = 1;
/// 現在聴牌の offense value を適用する現在打牌後の向聴数。
const CURRENT_TENPAI_SHANTEN: i8 = 0;

/// 1手目の有効牌の残枚数で、その後の受け入れを重み付けした共通集計値。
///
/// - `weighted_remaining` = Σ(first draw remaining × next discard acceptance remaining)
/// - `weighted_type_count` = Σ(first draw remaining × next discard acceptance type count)
///
/// `next_discard.min_shanten_after_discard()` が呼び出し側の `required_next_shanten` と一致する
/// 枝だけを集計する。1向聴では `required_next_shanten = 0` なので next acceptance をテンパイ待ち
/// として解釈し、2向聴以上では1手進んだ後の次の有効牌として解釈する。
/// どちらも平均や確率へ正規化しない生の重み付き合計で、桁溢れを避けるため `u32` で保持する。
///
/// `prospective_value` は同じ枝を将来テンパイの確定打点で重み付けした
/// Σ(1手目の物理牌 variant 残枚数 × Σ(最終和了牌 variant 残枚数 × 支払い合計))。打点を確定
/// できない枝が1つでもある候補と、集計対象の枝が1つも無い候補は `None` で、0点として集計
/// しない。打点を評価しなかった場合も同じく `None` になり、どれもこの軸を使わないという同じ
/// 意味になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WeightedForwardMetric {
    pub weighted_remaining: u32,
    pub weighted_type_count: u32,
    pub prospective_value: Option<u64>,
}

/// 受け入れ牌の枝を1つずつ加算して [`WeightedForwardMetric`] を組み立てる accumulator。
///
/// 打点込みの集計は「1つでも確定しない枝があれば候補全体が確定しない」という規則なので、
/// 加算途中の状態を [`WeightedForwardMetric`] とは別に持つ。集計結果は加算した枝の値だけで
/// 決まるので、詳細診断から集計する経路と選択専用経路は必ず同じ値になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ForwardMetricAccumulator {
    weighted_remaining: u32,
    weighted_type_count: u32,
    // 集計対象になった枝が1つでもあったか。1つも無ければ打点込みの集計値を持たない。
    accumulated_any: bool,
    // 集計対象の枝がすべて確定している場合だけ `Some`。
    prospective_total: Option<u64>,
}

impl ForwardMetricAccumulator {
    pub(crate) fn new() -> Self {
        Self {
            prospective_total: Some(0),
            ..Self::default()
        }
    }

    /// 受け入れ牌の物理牌 variant 1つ分の枝を加算する。
    ///
    /// `next_discard` は2手目の最良打牌。`None` の場合、または次打牌後の向聴数が
    /// `required_next_shanten` と一致しない場合、その枝は集計対象にならず寄与も 0 になる。
    ///
    /// `prospective_value` は2手目の最良打牌後のテンパイの確定打点。集計対象の枝で `None`
    /// (打点を確定できない・評価しなかった) が1つでもあれば、候補全体の打点込み集計値を
    /// `None` にする。確定しない打点を 0 点として集計しない。
    pub(crate) fn accumulate(
        &mut self,
        first_draw_remaining: u8,
        required_next_shanten: i8,
        next_discard: Option<&DiscardEvaluation>,
        prospective_value: Option<u64>,
    ) {
        let Some(next) = next_discard else {
            return;
        };
        if next.min_shanten_after_discard() != required_next_shanten {
            return;
        }

        let weight = u32::from(first_draw_remaining);
        self.weighted_remaining += weight * u32::from(next.acceptance_total_remaining());
        self.weighted_type_count += weight * next.acceptance_type_count() as u32;

        self.accumulated_any = true;
        self.prospective_total = self
            .prospective_total
            .zip(prospective_value)
            .map(|(total, value)| total + u64::from(first_draw_remaining) * value);
    }

    pub(crate) fn finish(self) -> WeightedForwardMetric {
        WeightedForwardMetric {
            weighted_remaining: self.weighted_remaining,
            weighted_type_count: self.weighted_type_count,
            prospective_value: self.prospective_total.filter(|_| self.accumulated_any),
        }
    }
}

/// 1向聴で next acceptance をテンパイ待ちとして解釈する alias。
pub type TenpaiWaitMetric = WeightedForwardMetric;
/// 2向聴以上で next acceptance を1手進んだ後の次の有効牌として解釈する alias。
pub type NextAcceptanceMetric = WeightedForwardMetric;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForwardMetrics {
    pub tenpai_wait: Option<TenpaiWaitMetric>,
    pub next_acceptance: Option<NextAcceptanceMetric>,
    /// 向聴数に依らない打点込みの集計値。確定できない場合と集計しなかった場合は `None`。
    ///
    /// 現在打牌の比較では [`TenpaiWaitMetric::prospective_value`] と同じ値を持ち、2手目の打牌
    /// 候補の比較ではそのテンパイ自身の確定打点をそのまま持つ。
    pub prospective_value: Option<u64>,
    /// 1向聴限定の self-tsumo continuation 期待支払い
    /// [[`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`]]。
    ///
    /// Σ(経路確率 × テンパイ到達後の期待ツモ支払い)。現在打牌の比較では Progress と
    /// SameShanten を同じ尺度へ揃えた値を持ち、手変わりのツモ後の2手目打牌の比較では、その
    /// 打牌後の1向聴から Progress 枝だけを進めた値を持つ。どちらも起点が1向聴の同じ尺度だが、
    /// 1回の比較に渡す候補集合はどちらか一方の枝集合だけで、混ぜない。材料が揃わない局面・
    /// 確定できない枝がある候補・1向聴以外は `None`。
    pub expected_self_tsumo_value: Option<u64>,
}

/// 2向聴起点の self-tsumo continuation を選択に渡す supplemental metric。
///
/// [`ForwardMetrics::expected_self_tsumo_value`] は1向聴限定の意味を保ち、起点の異なる値を
/// 同じ field に混ぜない。値は [`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`] の固定小数点。
/// 1回の比較に渡す集合は Progress-only または Full のどちらか同一尺度に限り、
/// 異なる尺度を同じ候補集合に混ぜない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TwoShantenMetrics {
    pub expected_self_tsumo_value: Option<u64>,
}

/// 3向聴起点の Progress-only self-tsumo continuation を選択に渡す supplemental metric。
///
/// 1向聴の [`ForwardMetrics::expected_self_tsumo_value`] とも2向聴の
/// [`TwoShantenMetrics::expected_self_tsumo_value`] とも起点が違うため、同じ field に混ぜない。
/// 値は [`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`] の固定小数点で、尺度は Progress-only の
/// 1種類だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThreeShantenMetrics {
    pub progress_self_tsumo_value: Option<u64>,
}

/// 現在打牌の直後に成立する聴牌を比較するための supplemental metric。
///
/// 点数計算や Reach / Damaten policy は上位層の責務で、bot-logic は確定済みの
/// 候補ごとの恒常フリテンと、Ron / self-tsumo の各尺度を保持する。どちらを比較へ使うかは
/// cohort 全体の恒常フリテン状態から [`resolve_current_tenpai_value_axis`] が決める。前方探索の
/// 値ではないため [`ForwardMetrics`] とは分離して持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CurrentTenpaiMetrics {
    /// 打牌後の既存フリテン判定。現在聴牌の評価対象外は `None`。
    pub permanent_furiten: Option<PermanentFuriten>,
    /// Σ(生きた和了牌 physical variant の残枚数 × 支払い合計)。
    /// 副露ダマ手の全生き待ちが役なしと確定した場合の比較値は 0。
    /// 確定しない場合と評価対象外は `None`。
    pub offense_weighted_total: Option<u64>,
    /// 残り自摸機会内にツモ和了する期待支払い
    /// [[`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`]]。
    /// 確定しない場合と評価対象外は `None`。
    pub expected_self_tsumo_value: Option<u64>,
    /// 残り自摸機会内にツモ和了できる確率
    /// [[`crate::self_tsumo::TSUMO_PROBABILITY_SCALE`]]。
    ///
    /// `expected_self_tsumo_value` と同じ terminal tenpai から求めた観測値で、候補比較には
    /// 一切使わない。確定しない場合と評価対象外は `None`。
    pub self_tsumo_hit_probability: Option<u64>,
    /// 恒常フリテン確定 cohort の候補について、上位層の Reach timing policy が選んだ側の
    /// self-tsumo expected payment [[`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`]]。
    ///
    /// `expected_self_tsumo_value` が「今の待ちのまま残り自摸機会を使い切る」値なのに対し、
    /// こちらは「今リーチする」と「1巡 defer して次のテンパイでリーチする」のうち timing
    /// policy が選んだ側の値。どちらを選ぶかも値そのものも上位層の既存 policy が決めるもので、
    /// この層は threshold も係数も持たない。上位層が評価しなかった候補と確定しない候補は
    /// `None`。
    pub continuation_self_tsumo_value: Option<u64>,
}

impl ForwardMetrics {
    /// 打点込みの集計値だけを持つ前方集計値。2手目の打牌候補の比較で使う。
    pub fn from_prospective_value(prospective_value: Option<u64>) -> Self {
        Self {
            tenpai_wait: None,
            next_acceptance: None,
            prospective_value,
            expected_self_tsumo_value: None,
        }
    }
}

/// 打牌選択1候補分の入力。1手評価と向聴数別の前方集計値を組にする。
///
/// `tenpai_wait` は前方評価を実際に計算した場合だけ `Some`。計算しなかった候補と
/// 「計算した結果すべての待ちが死んでいた」候補を区別するため、意味の無い 0 で埋めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscardSelectionCandidate<'a> {
    pub evaluation: &'a DiscardEvaluation,
    pub tenpai_wait: Option<TenpaiWaitMetric>,
    pub next_acceptance: Option<NextAcceptanceMetric>,
    /// 打点込みの前方集計値。
    ///
    /// 軸を使うかどうかは候補集合単位で決まるため、比較へ渡す前に
    /// [`resolve_prospective_value_axis`] を通した値であること。比較そのものは両側が `Some`
    /// の場合だけ決着させる。
    pub prospective_value: Option<u64>,
    /// self-tsumo continuation の期待支払い。
    ///
    /// 打点込みの前方集計値と同じく、軸の有無は候補集合単位で決める。
    pub expected_self_tsumo_value: Option<u64>,
    /// 現在打牌後が聴牌になる候補の確定 offense weighted total。
    ///
    /// 軸の有無は候補集合単位で解決済みであること。点数計算はこの層で行わない。
    pub current_tenpai_offense_weighted_total: Option<u64>,
    /// 現在打牌後が聴牌になる候補の self-tsumo-only expected payment。
    ///
    /// 軸の有無は候補集合単位で解決済みであること。Ron の値とは加算しない。
    pub current_tenpai_expected_self_tsumo_value: Option<u64>,
    /// 現在打牌後が聴牌になる候補の、Reach timing policy を織り込んだ self-tsumo expected
    /// payment。
    ///
    /// 軸の有無は候補集合単位で解決済みであること。Ron の値とは加算せず、
    /// `current_tenpai_expected_self_tsumo_value` と同時には使わない。
    pub current_tenpai_continuation_self_tsumo_value: Option<u64>,
}

impl<'a> DiscardSelectionCandidate<'a> {
    /// 前方評価を持たない候補。既存の1手比較と同じ結果になる。
    pub fn without_tenpai_wait(evaluation: &'a DiscardEvaluation) -> Self {
        Self {
            evaluation,
            tenpai_wait: None,
            next_acceptance: None,
            prospective_value: None,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: None,
            current_tenpai_expected_self_tsumo_value: None,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    // 比較本体へ渡すための借用 view。集計値はそのままで、1手評価だけ view になる。
    fn view(&self) -> DiscardSelectionCandidateView<'a> {
        DiscardSelectionCandidateView {
            evaluation: self.evaluation.view(),
            tenpai_wait: self.tenpai_wait,
            next_acceptance: self.next_acceptance,
            prospective_value: self.prospective_value,
            expected_self_tsumo_value: self.expected_self_tsumo_value,
            two_shanten_expected_self_tsumo_value: None,
            three_shanten_progress_self_tsumo_value: None,
            three_shanten_value_before_isolated_honor: false,
            current_tenpai_offense_weighted_total: self.current_tenpai_offense_weighted_total,
            current_tenpai_expected_self_tsumo_value: self.current_tenpai_expected_self_tsumo_value,
            current_tenpai_continuation_self_tsumo_value: self
                .current_tenpai_continuation_self_tsumo_value,
            until_ryukyoku_expected_self_tsumo_value: None,
        }
    }
}

/// 打牌選択1候補分の比較入力。1手評価を借用 view で持つ以外は
/// [`DiscardSelectionCandidate`] と同じ値。
///
/// 探索は base 打牌評価を複製せずに比較するためこちらを直接組み立て、public API 経由の呼び出し
/// は [`DiscardSelectionCandidate::view`] でこの型へ変換する。比較規則はどちらの経路も
/// [`compare_discard_selection_candidate_views`] だけを通り、2系統に複製しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiscardSelectionCandidateView<'a> {
    pub evaluation: DiscardEvaluationView<'a>,
    pub tenpai_wait: Option<TenpaiWaitMetric>,
    pub next_acceptance: Option<NextAcceptanceMetric>,
    pub prospective_value: Option<u64>,
    pub expected_self_tsumo_value: Option<u64>,
    pub two_shanten_expected_self_tsumo_value: Option<u64>,
    pub three_shanten_progress_self_tsumo_value: Option<u64>,
    // 孤立数牌・字牌を含む3向聴 ForwardTargets cohort 全体の値が確定した場合だけ true。
    // unknown があっても従来の IsolatedHonor による cohort の確定値は失わない。
    three_shanten_value_before_isolated_honor: bool,
    pub current_tenpai_offense_weighted_total: Option<u64>,
    pub current_tenpai_expected_self_tsumo_value: Option<u64>,
    pub current_tenpai_continuation_self_tsumo_value: Option<u64>,
    /// 1向聴 StableOrder fallback の UNTIL_RYUKYOKU ExpectedSelfTsumoValue。
    ///
    /// production comparator の winner と全既存軸で完全同値な cohort の全候補で確定した場合だけ
    /// その cohort に入る ([`select_with_iishanten_stable_order_fallback`])。それ以外の候補は `None`。
    pub until_ryukyoku_expected_self_tsumo_value: Option<u64>,
}

/// 前方集計値を含めて打牌候補を比較する。
///
/// 比較順は既存の1手比較へ1向聴限定の軸を差し込んだもので、既存の軸は再定義しない。
///
/// ```text
/// Shanten → IsolatedTile → IsolatedHonor
///   → [1向聴のみ] ExpectedSelfTsumoValue
///   → [2向聴のみ] TwoShantenExpectedSelfTsumoValue (同一尺度の1比較)
///   → [3向聴のみ] ThreeShantenProgressSelfTsumoValue
///   → WeightedProspectiveValue
///   → [1向聴のみ] WeightedTenpaiWaitRemaining → WeightedTenpaiWaitTypeCount
///   → [2向聴以上] WeightedNextAcceptanceRemaining → WeightedNextAcceptanceTypeCount
///   → [聴牌のみ] CurrentTenpaiContinuationSelfTsumoValue
///              / CurrentTenpaiExpectedSelfTsumoValue / CurrentTenpaiOffenseWeightedTotal
///   → AcceptanceRemaining → AcceptanceTypeCount → IishantenShape → ... → RedFive
///   → [1向聴 StableOrder fallback のみ] UntilRyukyokuExpectedSelfTsumoValue
///   → StableOrder
/// ```
///
/// ただし3向聴の ForwardTargets cohort 全候補で Progress 値が確定する場合、その値を
/// IsolatedHonor より先に比較する。同値・unknown 時は上記の既存順へ戻る。
///
/// 各軸は両候補の向聴数が等しく、対応する前方集計値が両方にある場合だけ決着させる。打点込みの
/// 軸だけは向聴数で限定せず、集計した経路 (1向聴の前方評価と2手目の打牌候補) でのみ値が入る。
pub fn compare_discard_selection_candidates(
    candidate: &DiscardSelectionCandidate,
    current_best: &DiscardSelectionCandidate,
) -> DiscardComparison {
    compare_discard_selection_candidate_views(&candidate.view(), &current_best.view())
}

/// 借用 view のまま [`compare_discard_selection_candidates`] を求める比較本体。
///
/// 比較順はここだけが持ち、public API 経路も探索経路もこの1本を通る。既存の全軸は
/// [`compare_discard_selection_candidate_views_before_stable_order`] が持ち、そこで決着しなかった
/// 組だけを1向聴 StableOrder fallback と StableOrder で決める。fallback の値は既存の全軸で完全
/// 同値な cohort にしか入らないため、既存軸の結論を上書きしない。
pub(crate) fn compare_discard_selection_candidate_views(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> DiscardComparison {
    compare_discard_selection_candidate_views_before_stable_order(candidate, current_best)
        .or_else(|| compare_until_ryukyoku_expected_self_tsumo_value(candidate, current_best))
        .unwrap_or(DiscardComparison::STABLE_ORDER)
}

/// StableOrder と1向聴 StableOrder fallback を除いた既存の全軸による比較。全軸で同値なら `None`。
///
/// 1向聴 StableOrder fallback の cohort はこの結果が `None` になる候補の集合で、比較順を別に
/// 再実装して推測しない。
pub(crate) fn compare_discard_selection_candidate_views_before_stable_order(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    let before_acceptance =
        compare_discard_before_acceptance(&candidate.evaluation, &current_best.evaluation);
    if before_acceptance
        .is_some_and(|comparison| comparison.reason == DiscardComparisonReason::IsolatedHonor)
        && candidate.three_shanten_value_before_isolated_honor
        && current_best.three_shanten_value_before_isolated_honor
    {
        return compare_three_shanten_progress_self_tsumo_value(candidate, current_best)
            .or(before_acceptance);
    }
    before_acceptance
        .or_else(|| compare_expected_self_tsumo_value(candidate, current_best))
        .or_else(|| compare_two_shanten_expected_self_tsumo_value(candidate, current_best))
        .or_else(|| compare_three_shanten_progress_self_tsumo_value(candidate, current_best))
        .or_else(|| compare_weighted_prospective_value(candidate, current_best))
        .or_else(|| compare_weighted_tenpai_wait(candidate, current_best))
        .or_else(|| compare_weighted_next_acceptance(candidate, current_best))
        .or_else(|| compare_current_tenpai_continuation_self_tsumo_value(candidate, current_best))
        .or_else(|| compare_current_tenpai_expected_self_tsumo_value(candidate, current_best))
        .or_else(|| compare_current_tenpai_offense_value(candidate, current_best))
        .or_else(|| {
            compare_discard_from_acceptance(&candidate.evaluation, &current_best.evaluation)
        })
}

/// 前方集計値を含む比較順で最善候補の index を返す。完全同値では先に現れた候補を維持する。
///
/// `tenpai_wait` は `evaluations` と同じ順序で、範囲外の index は前方評価なし (`None`) として
/// 扱う。空スライスを渡すと既存の1手比較だけで選ぶ。
pub fn best_discard_selection_index(
    evaluations: &[DiscardEvaluation],
    tenpai_wait: &[Option<TenpaiWaitMetric>],
) -> Option<usize> {
    let metrics: Vec<_> = tenpai_wait
        .iter()
        .map(|&tenpai_wait| ForwardMetrics {
            tenpai_wait,
            next_acceptance: None,
            prospective_value: tenpai_wait.and_then(|metric| metric.prospective_value),
            expected_self_tsumo_value: None,
        })
        .collect();
    best_discard_selection_index_with_forward_metrics(evaluations, &metrics)
}

/// 確定しない値を持ち得る軸を、候補集合単位で有効化した前方集計値を返す。
///
/// 対象は1向聴の self-tsumo continuation と打点込みの集計値で、同じ規則で解決する。これらの
/// 軸が使われるのは pre-acceptance 軸 (Shanten → IsolatedTile → IsolatedHonor) まで同順位になる
/// 候補同士の比較だけなので、その cohort 単位で軸の有無を揃える。cohort の全候補でその軸が確定
/// している場合だけ軸を残し、1件でも確定しない場合は cohort 全体でその軸を無効化する。
///
/// 比較ごとに軸の有無が変わると順序が循環し、候補の列挙順で選択結果が変わってしまう。cohort が
/// 違う候補同士は pre-acceptance 軸で先に決着するため、cohort をまたいで軸の有無が違っても
/// 順序は壊れない。2つの軸は互いに独立に解決するので、1つが無効でも他の軸は残る。
///
/// 戻り値は `evaluations` と同じ順序・同じ件数。`forward_metrics` の範囲外は前方評価なしとして
/// 扱う。この2軸以外の集計値は変更しない。
pub fn resolve_prospective_value_axis(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
) -> Vec<ForwardMetrics> {
    resolve_prospective_value_axis_for_views(&evaluation_views(evaluations), forward_metrics)
}

/// 借用 view のまま [`resolve_prospective_value_axis`] を求める。解決規則は共通。
pub(crate) fn resolve_prospective_value_axis_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    forward_metrics: &[ForwardMetrics],
) -> Vec<ForwardMetrics> {
    let metrics_at = |index: usize| forward_metrics.get(index).copied().unwrap_or_default();
    let cohort_is_known = |index: usize, axis: fn(ForwardMetrics) -> Option<u64>| {
        cohort_axis_is_known(evaluations, index, |other| {
            axis(metrics_at(other)).is_some()
        })
    };

    (0..evaluations.len())
        .map(|index| ForwardMetrics {
            expected_self_tsumo_value: metrics_at(index)
                .expected_self_tsumo_value
                .filter(|_| cohort_is_known(index, |metrics| metrics.expected_self_tsumo_value)),
            prospective_value: metrics_at(index)
                .prospective_value
                .filter(|_| cohort_is_known(index, |metrics| metrics.prospective_value)),
            ..metrics_at(index)
        })
        .collect()
}

/// 2向聴 ExpectedSelfTsumoValue を pre-acceptance cohort 単位で有効化する。
///
/// cohort の全候補で値が確定している場合だけ値を残す。1件でも `None` があれば、その cohort
/// 全体を `None` にする。cohort の定義と optional axis の解決規則は
/// [`resolve_prospective_value_axis`] と同じ共通 helper を使う。
pub fn resolve_two_shanten_expected_self_tsumo_value_axis(
    evaluations: &[DiscardEvaluation],
    metrics: &[TwoShantenMetrics],
) -> Vec<TwoShantenMetrics> {
    resolve_two_shanten_expected_self_tsumo_value_axis_for_views(
        &evaluation_views(evaluations),
        metrics,
    )
}

fn resolve_two_shanten_expected_self_tsumo_value_axis_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    metrics: &[TwoShantenMetrics],
) -> Vec<TwoShantenMetrics> {
    let metrics_at = |index: usize| metrics.get(index).copied().unwrap_or_default();
    (0..evaluations.len())
        .map(|index| TwoShantenMetrics {
            expected_self_tsumo_value: metrics_at(index).expected_self_tsumo_value.filter(|_| {
                cohort_axis_is_known(evaluations, index, |other| {
                    metrics_at(other).expected_self_tsumo_value.is_some()
                })
            }),
        })
        .collect()
}

/// 3向聴 Progress-only self-tsumo value を pre-acceptance cohort 単位で有効化する。
///
/// cohort の全候補で値が確定している場合だけ値を残す。1件でも `None` があれば、その cohort
/// 全体を `None` にする。cohort の定義と optional axis の解決規則は
/// [`resolve_prospective_value_axis`] と同じ共通 helper を使う。
pub fn resolve_three_shanten_progress_self_tsumo_value_axis(
    evaluations: &[DiscardEvaluation],
    metrics: &[ThreeShantenMetrics],
) -> Vec<ThreeShantenMetrics> {
    resolve_three_shanten_progress_self_tsumo_value_axis_for_views(
        &evaluation_views(evaluations),
        metrics,
    )
}

fn resolve_three_shanten_progress_self_tsumo_value_axis_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    metrics: &[ThreeShantenMetrics],
) -> Vec<ThreeShantenMetrics> {
    let metrics_at = |index: usize| metrics.get(index).copied().unwrap_or_default();
    (0..evaluations.len())
        .map(|index| ThreeShantenMetrics {
            progress_self_tsumo_value: metrics_at(index).progress_self_tsumo_value.filter(|_| {
                cohort_axis_is_known(evaluations, index, |other| {
                    metrics_at(other).progress_self_tsumo_value.is_some()
                })
            }),
        })
        .collect()
}

// pre-acceptance 軸まで同順位になる cohort の候補 index。
//
// prospective / self-tsumo / current tenpai の各軸と恒常フリテン分類が、同じ cohort 定義を
// 重複して持たないための共通 helper。pre-acceptance の同順位は同値関係なので、cohort の
// どの候補から見ても同じ集合になる。
fn cohort_members<'a>(
    evaluations: &'a [DiscardEvaluationView<'_>],
    index: usize,
) -> impl Iterator<Item = usize> + 'a {
    (0..evaluations.len()).filter(move |&other| {
        compare_discard_before_acceptance(&evaluations[index], &evaluations[other]).is_none()
    })
}

// pre-acceptance 軸まで同順位の cohort で optional axis が全件確定しているか。
fn cohort_axis_is_known(
    evaluations: &[DiscardEvaluationView<'_>],
    index: usize,
    is_known: impl Fn(usize) -> bool,
) -> bool {
    cohort_members(evaluations, index).all(is_known)
}

pub fn best_discard_selection_index_with_forward_metrics(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
) -> Option<usize> {
    best_discard_selection_index_with_metrics(evaluations, forward_metrics, &[])
}

/// 借用 view のまま [`best_discard_selection_index_with_forward_metrics`] を求める。
///
/// 比較順も軸の解決も [`DiscardEvaluation`] 経路と同じものを通る。base 打牌評価を node ごとに
/// 複製せずに選択するための入口で、選択規則をこの経路のために複製しない。
pub(crate) fn best_discard_selection_index_with_forward_metrics_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    forward_metrics: &[ForwardMetrics],
) -> Option<usize> {
    best_discard_selection_index_with_metrics_for_views(evaluations, forward_metrics, &[], &[], &[])
}

/// 前方集計値と現在聴牌の supplemental metric を含む比較順で最善候補の index を返す。
/// 完全同値では先に現れた候補を維持する。
pub fn best_discard_selection_index_with_metrics(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
) -> Option<usize> {
    best_discard_selection_index_with_metrics_for_views(
        &evaluation_views(evaluations),
        forward_metrics,
        current_tenpai_metrics,
        &[],
        &[],
    )
}

/// 前方集計値、現在聴牌、2向聴の supplemental metric を含む比較順で最善候補を返す。
pub fn best_discard_selection_index_with_two_shanten_metrics(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
) -> Option<usize> {
    best_discard_selection_index_with_three_shanten_metrics(
        evaluations,
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        &[],
    )
}

/// 前方集計値、現在聴牌、2向聴、3向聴の supplemental metric を含む比較順で最善候補を返す。
///
/// 向聴数ごとの supplemental metric は互いに別の尺度なので、それぞれ別の配列で受け取る。
/// 空スライスを渡した軸は使わず、比較順そのものは
/// [`compare_discard_selection_candidates`] と同じ1本を通る。
pub fn best_discard_selection_index_with_three_shanten_metrics(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
) -> Option<usize> {
    best_discard_selection_index_with_metrics_for_views(
        &evaluation_views(evaluations),
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
    )
}

/// 2向聴候補だけの比較で、後続のforward metricによらず勝者が確定する場合だけ返す。
/// cohortのunknown解決と各比較軸は通常のcomparatorと共有する。
pub(crate) fn two_shanten_winner_without_forward_metrics(
    evaluations: &[DiscardEvaluation],
    metrics: &[TwoShantenMetrics],
) -> Option<usize> {
    if evaluations
        .iter()
        .any(|evaluation| evaluation.min_shanten_after_discard() != 2)
    {
        return None;
    }
    let metrics = resolve_two_shanten_expected_self_tsumo_value_axis(evaluations, metrics);
    let selected =
        best_discard_selection_index_with_two_shanten_metrics(evaluations, &[], &[], &metrics)?;
    let candidate_at = |index: usize| {
        let mut candidate =
            DiscardSelectionCandidate::without_tenpai_wait(&evaluations[index]).view();
        candidate.two_shanten_expected_self_tsumo_value = metrics[index].expected_self_tsumo_value;
        candidate
    };
    let winner = candidate_at(selected);
    evaluations
        .iter()
        .enumerate()
        .all(|(index, _)| {
            if index == selected {
                return true;
            }
            let other = candidate_at(index);
            compare_discard_before_acceptance(&winner.evaluation, &other.evaluation)
                .or_else(|| compare_two_shanten_expected_self_tsumo_value(&winner, &other))
                .is_some_and(|comparison| comparison.candidate_is_better)
        })
        .then_some(selected)
}

/// 1向聴 StableOrder fallback を選択に渡す supplemental metric。
///
/// 値は [`crate::self_tsumo::SelfTsumoHorizon::UNTIL_RYUKYOKU`] で求めた1向聴 ExpectedSelfTsumoValue
/// [[`crate::self_tsumo::SELF_TSUMO_VALUE_SCALE`]] で、production horizon の
/// [`ForwardMetrics::expected_self_tsumo_value`] とは意味の違う値なので同じ field に混ぜない。
/// 使うのは [`iishanten_stable_order_fallback_cohort`] が返す cohort の候補だけで、それ以外の
/// index に値があっても比較へは渡さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IishantenStableOrderFallbackMetrics {
    pub until_ryukyoku_expected_self_tsumo_value: Option<u64>,
}

// 既存 comparator の winner と完全同値な1向聴 cohort を、同じ解決済み比較入力から返す。
pub(crate) fn best_discard_selection_with_iishanten_ties_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    forward_metrics: &[ForwardMetrics],
) -> Option<(usize, Vec<usize>)> {
    let candidates =
        resolved_selection_candidate_views(evaluations, forward_metrics, &[], &[], &[]);
    let winner = best_candidate_view_index(&candidates)?;
    let ties = iishanten_stable_order_cohort_of_views(&candidates, winner);
    Some((winner, ties))
}

/// 借用 view のまま [`best_discard_selection_index_with_metrics`] を求める。比較順は共通。
fn best_discard_selection_index_with_metrics_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
) -> Option<usize> {
    let candidates = resolved_selection_candidate_views(
        evaluations,
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
    );
    best_candidate_view_index(&candidates)
}

/// 軸を cohort 単位で解決した比較入力。`evaluations` と同じ順序・同じ件数。
///
/// 選択と診断はこの1本から比較入力を作り、軸の解決を2系統に複製しない。1向聴 StableOrder
/// fallback の値はまだ入らず、[`select_with_iishanten_stable_order_fallback`] が cohort にだけ
/// 入れる。
pub(crate) fn resolved_selection_candidate_views<'a>(
    evaluations: &[DiscardEvaluationView<'a>],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
) -> Vec<DiscardSelectionCandidateView<'a>> {
    let resolved = resolve_prospective_value_axis_for_views(evaluations, forward_metrics);
    let two_shanten_metrics = resolve_two_shanten_expected_self_tsumo_value_axis_for_views(
        evaluations,
        two_shanten_metrics,
    );
    let three_shanten_metrics = resolve_three_shanten_progress_self_tsumo_value_axis_for_views(
        evaluations,
        three_shanten_metrics,
    );
    let current_tenpai_metrics =
        resolve_current_tenpai_value_axis_for_views(evaluations, current_tenpai_metrics);
    (0..evaluations.len())
        .map(|index| {
            let forward = resolved.get(index).copied().unwrap_or_default();
            let current_tenpai = current_tenpai_metrics
                .get(index)
                .copied()
                .unwrap_or_default();
            DiscardSelectionCandidateView {
                evaluation: evaluations[index],
                tenpai_wait: forward.tenpai_wait,
                next_acceptance: forward.next_acceptance,
                prospective_value: forward.prospective_value,
                expected_self_tsumo_value: forward.expected_self_tsumo_value,
                two_shanten_expected_self_tsumo_value: two_shanten_metrics
                    .get(index)
                    .and_then(|metric| metric.expected_self_tsumo_value),
                three_shanten_progress_self_tsumo_value: three_shanten_metrics
                    .get(index)
                    .and_then(|metric| metric.progress_self_tsumo_value),
                three_shanten_value_before_isolated_honor: evaluations[index]
                    .min_shanten_after_discard()
                    == 3
                    && three_shanten_metrics[index]
                        .progress_self_tsumo_value
                        .is_some()
                    && evaluations
                        .iter()
                        .enumerate()
                        .filter(|(_, other)| {
                            compare_forward_targets(&evaluations[index], other).is_none()
                        })
                        .all(|(other, _)| {
                            three_shanten_metrics[other]
                                .progress_self_tsumo_value
                                .is_some()
                        }),
                current_tenpai_offense_weighted_total: current_tenpai.offense_weighted_total,
                current_tenpai_expected_self_tsumo_value: current_tenpai.expected_self_tsumo_value,
                current_tenpai_continuation_self_tsumo_value: current_tenpai
                    .continuation_self_tsumo_value,
                until_ryukyoku_expected_self_tsumo_value: None,
            }
        })
        .collect()
}

// 比較入力の最善 index。完全同値では先に現れた候補を維持する。
fn best_candidate_view_index(candidates: &[DiscardSelectionCandidateView]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for index in 0..candidates.len() {
        match best {
            Some(best_index)
                if !compare_discard_selection_candidate_views(
                    &candidates[index],
                    &candidates[best_index],
                )
                .candidate_is_better => {}
            _ => best = Some(index),
        }
    }
    best
}

// production comparator の winner と既存の全軸で完全同値な1向聴候補の index (列挙順)。
//
// winner が1向聴でない場合と、この比較が同値になる候補が winner だけの場合は空。
// ここは暫定 winner との比較であり、条件付きの比較軸があるため cohort 内の任意の2候補が同値とは限らない。
fn iishanten_stable_order_cohort_of_views(
    candidates: &[DiscardSelectionCandidateView],
    winner: usize,
) -> Vec<usize> {
    if candidates[winner].evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN {
        return Vec::new();
    }
    let cohort: Vec<usize> = (0..candidates.len())
        .filter(|&index| {
            compare_discard_selection_candidate_views_before_stable_order(
                &candidates[winner],
                &candidates[index],
            )
            .is_none()
        })
        .collect();
    if cohort.len() < 2 {
        return Vec::new();
    }
    cohort
}

/// production comparator で最善候補を選び、1向聴 StableOrder fallback を適用した最終 index を返す。
///
/// fallback の値を入れるのは winner と既存の全軸で完全同値な cohort だけで、cohort の全候補で
/// 値が確定した場合に限る。1件でも確定しない場合は cohort 全体で軸を無効にし、winner をそのまま
/// 返す。値を入れた場合も同じ comparator で選び直すだけなので、cohort 外の候補との順序は既存軸の
/// まま変わらない。`fallback` が空なら production comparator の winner そのもの。
pub(crate) fn select_with_iishanten_stable_order_fallback(
    candidates: &mut [DiscardSelectionCandidateView],
    fallback: &[IishantenStableOrderFallbackMetrics],
) -> Option<usize> {
    let winner = best_candidate_view_index(candidates)?;
    if fallback.is_empty() {
        return Some(winner);
    }
    let cohort = iishanten_stable_order_cohort_of_views(candidates, winner);
    let value_at = |index: usize| {
        fallback
            .get(index)
            .and_then(|metric| metric.until_ryukyoku_expected_self_tsumo_value)
    };
    if cohort.is_empty() || !cohort.iter().all(|&index| value_at(index).is_some()) {
        return Some(winner);
    }
    for &index in &cohort {
        candidates[index].until_ryukyoku_expected_self_tsumo_value = value_at(index);
    }
    best_candidate_view_index(candidates)
}

/// production comparator の winner と既存の全軸で完全同値な1向聴候補の index を列挙順で返す。
///
/// 入力と軸の解決は [`best_discard_selection_index_with_three_shanten_metrics`] と同じで、完全
/// 同値かどうかは StableOrder の手前までの既存比較が決着しないことそのもので判定する。winner が
/// 1向聴でない場合と、完全同値な候補が2件未満の場合は空で、上位層は fallback を評価しない。
pub fn iishanten_stable_order_fallback_cohort(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
) -> Vec<usize> {
    let candidates = resolved_selection_candidate_views(
        &evaluation_views(evaluations),
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
    );
    best_candidate_view_index(&candidates)
        .map(|winner| iishanten_stable_order_cohort_of_views(&candidates, winner))
        .unwrap_or_default()
}

/// [`best_discard_selection_index_with_three_shanten_metrics`] に1向聴 StableOrder fallback を
/// 加えた最善候補の index。
///
/// `fallback` は `evaluations` と同じ順序で、[`iishanten_stable_order_fallback_cohort`] の cohort
/// の値だけを使う。空スライスを渡すと fallback を使わない。
pub fn best_discard_selection_index_with_stable_order_fallback(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
    fallback: &[IishantenStableOrderFallbackMetrics],
) -> Option<usize> {
    stable_order_fallback_selection(
        evaluations,
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
        fallback,
    )
    .0
}

// 軸解決と h18 fallback 後の comparator 入力を共有する。index だけ必要な caller では同値候補を求めない。
fn stable_order_fallback_selection<'a>(
    evaluations: &'a [DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
    fallback: &[IishantenStableOrderFallbackMetrics],
) -> (Option<usize>, Vec<DiscardSelectionCandidateView<'a>>) {
    let mut candidates = resolved_selection_candidate_views(
        &evaluation_views(evaluations),
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
    );
    let selected = select_with_iishanten_stable_order_fallback(&mut candidates, fallback);
    (selected, candidates)
}

/// 最善 index と、h18 fallback 適用後もその最善候補と全攻撃軸で完全同値の候補 index (元の順序)。
/// h12 / h18 が確定・同値で、最終 winner と既存 comparator が StableOrder になる候補だけを返す。
/// h12 の暫定 winner と同値でも最終 winner との比較で決着する場合があるため、最終的な比較を使う。
pub fn best_discard_selection_with_stable_order_ties(
    evaluations: &[DiscardEvaluation],
    forward_metrics: &[ForwardMetrics],
    current_tenpai_metrics: &[CurrentTenpaiMetrics],
    two_shanten_metrics: &[TwoShantenMetrics],
    three_shanten_metrics: &[ThreeShantenMetrics],
    fallback: &[IishantenStableOrderFallbackMetrics],
) -> (Option<usize>, Vec<usize>) {
    let (selected, candidates) = stable_order_fallback_selection(
        evaluations,
        forward_metrics,
        current_tenpai_metrics,
        two_shanten_metrics,
        three_shanten_metrics,
        fallback,
    );
    let Some(winner) = selected else {
        return (selected, Vec::new());
    };
    let Some(h12) = forward_metrics
        .get(winner)
        .and_then(|metrics| metrics.expected_self_tsumo_value)
    else {
        return (selected, Vec::new());
    };
    let Some(h18) = candidates[winner].until_ryukyoku_expected_self_tsumo_value else {
        return (selected, Vec::new());
    };
    // h18 は全 cohort の値が確定して実際に fallback が適用された場合のみ view に入る。
    let tied: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            (forward_metrics
                .get(index)
                .and_then(|metrics| metrics.expected_self_tsumo_value)
                == Some(h12)
                && candidate.until_ryukyoku_expected_self_tsumo_value == Some(h18)
                && compare_discard_selection_candidate_views(candidate, &candidates[winner])
                    == DiscardComparison::STABLE_ORDER)
                .then_some(index)
        })
        .collect();
    (selected, if tied.len() < 2 { Vec::new() } else { tied })
}

/// 現在聴牌 cohort の恒常フリテン分類。
///
/// pre-acceptance 軸まで同順位になる cohort 単位の分類で、候補の組ごとに判定を変えない。
/// [`PermanentFuriten::Unknown`] と、恒常フリテンを評価していない候補 (`None`) は
/// `Yes` / `No` のどちらとも推測せず [`Self::Unknown`] にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentTenpaiFuritenCohort {
    /// cohort の全候補が `PermanentFuriten::No`。
    AllNonFuriten,
    /// cohort の全候補が `PermanentFuriten::Yes`。
    AllPermanentFuriten,
    /// cohort の全候補が `Yes` / `No` のどちらかに確定し、両方を含む。
    MixedKnown,
    /// cohort に恒常フリテンを確定できない候補が1件以上ある。
    Unknown,
}

/// 現在聴牌 cohort の恒常フリテン分類を返す。
///
/// cohort は既存の pre-acceptance 同順位 (Shanten → IsolatedTile → IsolatedHonor) そのもので、
/// 分類の材料も既存の [`CurrentTenpaiMetrics::permanent_furiten`] だけ。`metrics` の範囲外は
/// 恒常フリテンを評価していない候補として扱う。`index` が `evaluations` の範囲外なら
/// [`CurrentTenpaiFuritenCohort::Unknown`]。
pub fn classify_current_tenpai_furiten_cohort(
    evaluations: &[DiscardEvaluation],
    metrics: &[CurrentTenpaiMetrics],
    index: usize,
) -> CurrentTenpaiFuritenCohort {
    classify_current_tenpai_furiten_cohort_for_views(&evaluation_views(evaluations), metrics, index)
}

/// 借用 view のまま [`classify_current_tenpai_furiten_cohort`] を求める。cohort 定義は共通。
fn classify_current_tenpai_furiten_cohort_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    metrics: &[CurrentTenpaiMetrics],
    index: usize,
) -> CurrentTenpaiFuritenCohort {
    if index >= evaluations.len() {
        return CurrentTenpaiFuritenCohort::Unknown;
    }

    let mut includes_permanent_furiten = false;
    let mut includes_non_furiten = false;
    for other in cohort_members(evaluations, index) {
        match metrics
            .get(other)
            .copied()
            .unwrap_or_default()
            .permanent_furiten
        {
            Some(PermanentFuriten::Yes) => includes_permanent_furiten = true,
            Some(PermanentFuriten::No) => includes_non_furiten = true,
            Some(PermanentFuriten::Unknown) | None => {
                return CurrentTenpaiFuritenCohort::Unknown;
            }
        }
    }

    match (includes_permanent_furiten, includes_non_furiten) {
        (true, true) => CurrentTenpaiFuritenCohort::MixedKnown,
        (true, false) => CurrentTenpaiFuritenCohort::AllPermanentFuriten,
        (false, true) => CurrentTenpaiFuritenCohort::AllNonFuriten,
        (false, false) => CurrentTenpaiFuritenCohort::Unknown,
    }
}

/// 現在聴牌 cohort が使う値軸。cohort 単位で1つだけ選ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentTenpaiValueAxis {
    /// どの値軸も使わず、既存 Acceptance 以降の比較へ委ねる。
    None,
    /// 既存 Ron offense weighted total。
    OffenseWeightedTotal,
    /// 現在の待ちのままの self-tsumo expected payment。
    ExpectedSelfTsumoValue,
    /// Reach timing を織り込んだ self-tsumo expected payment。
    ContinuationSelfTsumoValue,
}

/// 現在聴牌の値軸を pre-acceptance 同順位の cohort 単位で有効化する。
///
/// 全候補が非フリテンなら既存 Ron offense weighted total を維持する。恒常フリテンを1件以上
/// 含み、全候補が `Yes` / `No` のどちらかに確定している場合は、全候補に共通する self-tsumo
/// expected payment だけを使う。恒常フリテン unknown、または選んだ軸の値が1件でも unknown
/// なら cohort 全体で両軸を外し、比較ごとに軸の有無が変わることを防ぐ。
///
/// 全候補が恒常フリテンで、かつ上位層が全候補の
/// [`CurrentTenpaiMetrics::continuation_self_tsumo_value`] を確定できた cohort だけは、その
/// timing 込みの値を使う。1件でも確定しない場合は現在の待ちのままの
/// [`CurrentTenpaiMetrics::expected_self_tsumo_value`] へ戻り、確定しない値を 0 点で補わない。
/// `MixedKnown` cohort は `Yes` 側にロン機会が無く `No` 側にはあるため、timing 込みの値を
/// 持っていても使わない。
///
/// cohort の恒常フリテン分類は [`classify_current_tenpai_furiten_cohort`] が source of truth で、
/// この軸解決のために判定し直さない。分類そのものは新しい比較軸を作らない。
pub fn resolve_current_tenpai_value_axis(
    evaluations: &[DiscardEvaluation],
    metrics: &[CurrentTenpaiMetrics],
) -> Vec<CurrentTenpaiMetrics> {
    resolve_current_tenpai_value_axis_for_views(&evaluation_views(evaluations), metrics)
}

/// 借用 view のまま [`resolve_current_tenpai_value_axis`] を求める。解決規則は共通。
fn resolve_current_tenpai_value_axis_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
    metrics: &[CurrentTenpaiMetrics],
) -> Vec<CurrentTenpaiMetrics> {
    let metric_at = |index: usize| metrics.get(index).copied().unwrap_or_default();
    let cohort_axis = |index: usize| {
        let cohort_is_known = |axis: fn(CurrentTenpaiMetrics) -> Option<u64>| {
            cohort_axis_is_known(evaluations, index, |other| axis(metric_at(other)).is_some())
        };

        match classify_current_tenpai_furiten_cohort_for_views(evaluations, metrics, index) {
            CurrentTenpaiFuritenCohort::AllNonFuriten
                if cohort_is_known(|metric| metric.offense_weighted_total) =>
            {
                CurrentTenpaiValueAxis::OffenseWeightedTotal
            }
            CurrentTenpaiFuritenCohort::AllPermanentFuriten
                if cohort_is_known(|metric| metric.continuation_self_tsumo_value) =>
            {
                CurrentTenpaiValueAxis::ContinuationSelfTsumoValue
            }
            CurrentTenpaiFuritenCohort::AllPermanentFuriten
            | CurrentTenpaiFuritenCohort::MixedKnown
                if cohort_is_known(|metric| metric.expected_self_tsumo_value) =>
            {
                CurrentTenpaiValueAxis::ExpectedSelfTsumoValue
            }
            _ => CurrentTenpaiValueAxis::None,
        }
    };

    (0..evaluations.len())
        .map(|index| {
            let axis = cohort_axis(index);
            let value_for =
                |axis_of_cohort, value: Option<u64>| value.filter(|_| axis == axis_of_cohort);
            CurrentTenpaiMetrics {
                permanent_furiten: metric_at(index).permanent_furiten,
                offense_weighted_total: value_for(
                    CurrentTenpaiValueAxis::OffenseWeightedTotal,
                    metric_at(index).offense_weighted_total,
                ),
                expected_self_tsumo_value: value_for(
                    CurrentTenpaiValueAxis::ExpectedSelfTsumoValue,
                    metric_at(index).expected_self_tsumo_value,
                ),
                continuation_self_tsumo_value: value_for(
                    CurrentTenpaiValueAxis::ContinuationSelfTsumoValue,
                    metric_at(index).continuation_self_tsumo_value,
                ),
                // 比較へ使わない観測値なので、cohort 単位の軸解決で落とさずそのまま通す。
                self_tsumo_hit_probability: metric_at(index).self_tsumo_hit_probability,
            }
        })
        .collect()
}

/// timing 込みの self-tsumo value を評価する現在聴牌候補の mask を返す。
///
/// 対象は「cohort が [`CurrentTenpaiFuritenCohort::AllPermanentFuriten`] で、かつ cohort の全
/// 候補で上位層の base policy がリーチを選んだ」cohort だけ。上位層はこの mask が `true` の候補
/// についてだけ継続評価を走らせ、対象外の cohort では継続評価そのものを構築しない。
///
/// `base_reach` は候補ごとの「上位層の既存 Reach / Damaten policy がリーチを選んだか」で、
/// `evaluations` と同じ順序。範囲外の index はリーチではない候補として扱う。リーチ・ダマの
/// 選択そのものは上位層の既存 policy が決めるもので、この層はその結論を受け取るだけ。cohort の
/// 定義も恒常フリテン分類も [`classify_current_tenpai_furiten_cohort`] と同じ source of truth を
/// 使う。
pub fn current_tenpai_continuation_targets(
    evaluations: &[DiscardEvaluation],
    metrics: &[CurrentTenpaiMetrics],
    base_reach: &[bool],
) -> Vec<bool> {
    let evaluations = evaluation_views(evaluations);
    (0..evaluations.len())
        .map(|index| {
            classify_current_tenpai_furiten_cohort_for_views(&evaluations, metrics, index)
                == CurrentTenpaiFuritenCohort::AllPermanentFuriten
                && cohort_members(&evaluations, index)
                    .all(|other| base_reach.get(other).copied().unwrap_or(false))
        })
        .collect()
}

// self-tsumo continuation による比較。決着しなければ `None` を返して既存比較へ委ねる。
//
// 対象は現在打牌後が1向聴の候補だけ。軸を使うかどうかは呼び出し前に候補集合単位で決まって
// いる ([`resolve_prospective_value_axis`]) ため、ここでの `None` は「この cohort では
// self-tsumo 軸を使わない」を意味する。
fn compare_expected_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.expected_self_tsumo_value?;
    let best_value = current_best.expected_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::ExpectedSelfTsumoValue,
    })
}

// 2向聴起点の self-tsumo continuation による比較。決着しなければ後続の既存比較へ委ねる。
//
// 対象は現在打牌後が2向聴の候補だけ。軸の有無は呼び出し前に pre-acceptance
// cohort 単位で解決済みなので、pairwise に unknown を飛ばして順序を循環させない。
fn compare_two_shanten_expected_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    const RYANSHANTEN_SHANTEN: i8 = 2;
    if candidate.evaluation.min_shanten_after_discard() != RYANSHANTEN_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != RYANSHANTEN_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.two_shanten_expected_self_tsumo_value?;
    let best_value = current_best.two_shanten_expected_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue,
    })
}

// 3向聴限定の Progress-only self-tsumo continuation による比較。決着しなければ `None` を返して
// 既存比較へ委ねる。
//
// 軸を使うかどうかは呼び出し前に候補集合単位で決まっている
// ([`resolve_three_shanten_progress_self_tsumo_value_axis`]) ため、ここでの `None` は
// 「この cohort ではこの軸を使わない」を意味する。確定しない値を 0 として順位付けしない。
fn compare_three_shanten_progress_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    const SANSHANTEN_SHANTEN: i8 = 3;
    if candidate.evaluation.min_shanten_after_discard() != SANSHANTEN_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != SANSHANTEN_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.three_shanten_progress_self_tsumo_value?;
    let best_value = current_best.three_shanten_progress_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::ThreeShantenProgressSelfTsumoValue,
    })
}

// 打点込みの前方集計値による比較。決着しなければ `None` を返して既存比較へ委ねる。
//
// 軸を使うかどうかは呼び出し前に候補集合単位で決まっている ([`resolve_prospective_value_axis`])
// ため、ここでの `None` は「この cohort では打点軸を使わない」を意味する。確定しない値を 0 点
// として順位付けしない。
fn compare_weighted_prospective_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    let candidate_value = candidate.prospective_value?;
    let best_value = current_best.prospective_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::WeightedProspectiveValue,
    })
}

// 1向聴限定の前方評価による比較。決着しなければ `None` を返して既存比較へ委ねる。
//
// 呼び出し時点で両候補の最小向聴数は等しいが、対象を1向聴に限定するため向聴数も明示的に確認
// する。前方集計値が片方しか無い状態では順位を付けず、比較の推移律を保つ。
fn compare_weighted_tenpai_wait(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
    {
        return None;
    }

    let candidate_wait = candidate.tenpai_wait?;
    let best_wait = current_best.tenpai_wait?;

    if candidate_wait.weighted_remaining != best_wait.weighted_remaining {
        return Some(DiscardComparison {
            candidate_is_better: candidate_wait.weighted_remaining > best_wait.weighted_remaining,
            reason: DiscardComparisonReason::WeightedTenpaiWaitRemaining,
        });
    }

    if candidate_wait.weighted_type_count != best_wait.weighted_type_count {
        return Some(DiscardComparison {
            candidate_is_better: candidate_wait.weighted_type_count > best_wait.weighted_type_count,
            reason: DiscardComparisonReason::WeightedTenpaiWaitTypeCount,
        });
    }

    None
}

fn compare_weighted_next_acceptance(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    let shanten = candidate.evaluation.min_shanten_after_discard();
    if shanten < 2 || current_best.evaluation.min_shanten_after_discard() != shanten {
        return None;
    }

    let candidate_metric = candidate.next_acceptance?;
    let best_metric = current_best.next_acceptance?;
    if candidate_metric.weighted_remaining != best_metric.weighted_remaining {
        return Some(DiscardComparison {
            candidate_is_better: candidate_metric.weighted_remaining
                > best_metric.weighted_remaining,
            reason: DiscardComparisonReason::WeightedNextAcceptanceRemaining,
        });
    }
    if candidate_metric.weighted_type_count != best_metric.weighted_type_count {
        return Some(DiscardComparison {
            candidate_is_better: candidate_metric.weighted_type_count
                > best_metric.weighted_type_count,
            reason: DiscardComparisonReason::WeightedNextAcceptanceTypeCount,
        });
    }
    None
}

// 現在打牌後が聴牌になる候補だけの offense weighted total 比較。平均打点ではなく、生きた
// 和了牌の残枚数を含む weighted total そのものを使う。軸の有無は呼び出し前に cohort 単位で
// 解決済みなので、ここでの `None` は後続の既存 Acceptance 比較へ委ねることを意味する。
fn compare_current_tenpai_offense_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.current_tenpai_offense_weighted_total?;
    let best_value = current_best.current_tenpai_offense_weighted_total?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal,
    })
}

// 現在打牌後が聴牌になる候補だけの、Reach timing を織り込んだ self-tsumo expected payment 比較。
// 恒常フリテンが全候補で確定し、上位層が全候補の timing を確定できた cohort でだけ値が残る。
// 同じ cohort で current wait の self-tsumo 軸と併用しないので、決着させるのはどちらか一方だけ。
fn compare_current_tenpai_continuation_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.current_tenpai_continuation_self_tsumo_value?;
    let best_value = current_best.current_tenpai_continuation_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::CurrentTenpaiContinuationSelfTsumoValue,
    })
}

// 現在打牌後が聴牌になる候補だけの self-tsumo expected payment 比較。恒常フリテンを含む
// known cohort でだけ値が残るため、Ron の生値とは混ぜず全候補に共通する尺度として使う。
fn compare_current_tenpai_expected_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != CURRENT_TENPAI_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.current_tenpai_expected_self_tsumo_value?;
    let best_value = current_best.current_tenpai_expected_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue,
    })
}

// 1向聴 StableOrder fallback の UNTIL_RYUKYOKU ExpectedSelfTsumoValue による比較。
//
// 値は既存の全軸で完全同値な cohort の全候補で確定した場合だけ入る
// ([`select_with_iishanten_stable_order_fallback`])。同値なら `None` で StableOrder へ委ねる。
fn compare_until_ryukyoku_expected_self_tsumo_value(
    candidate: &DiscardSelectionCandidateView,
    current_best: &DiscardSelectionCandidateView,
) -> Option<DiscardComparison> {
    if candidate.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
        || current_best.evaluation.min_shanten_after_discard() != TENPAI_WAIT_TARGET_SHANTEN
    {
        return None;
    }

    let candidate_value = candidate.until_ryukyoku_expected_self_tsumo_value?;
    let best_value = current_best.until_ryukyoku_expected_self_tsumo_value?;
    (candidate_value != best_value).then_some(DiscardComparison {
        candidate_is_better: candidate_value > best_value,
        reason: DiscardComparisonReason::UntilRyukyokuExpectedSelfTsumoValue,
    })
}

// 打牌候補評価一覧を借用 view へ揃える。比較・軸解決の規則は view 経路と共有する。
fn evaluation_views(evaluations: &[DiscardEvaluation]) -> Vec<DiscardEvaluationView<'_>> {
    evaluations.iter().map(DiscardEvaluation::view).collect()
}

/// 打牌候補集合が前方評価の対象かどうか。
///
/// 全合法候補の1手評価から求めた最善向聴数が1向聴で、かつ1向聴を維持する候補が複数ある場合
/// だけ `true`。候補が1件だけなら Shanten 比較で決着するため前方評価は不要で、最善向聴数が
/// 1向聴でなければ今回の評価軸は使わない。
pub(crate) fn requires_forward_metrics(evaluations: &[DiscardEvaluation]) -> bool {
    forward_target_mask(evaluations)
        .into_iter()
        .filter(|&target| target)
        .count()
        > 1
}

#[cfg(test)]
fn requires_tenpai_wait(evaluations: &[DiscardEvaluation]) -> bool {
    requires_forward_metrics(evaluations)
        && evaluations
            .iter()
            .map(DiscardEvaluation::min_shanten_after_discard)
            .min()
            == Some(1)
}

// 3向聴だけは Progress 値で比較するため、IsolatedHonor で先に絞り込まない。
fn compare_forward_targets(
    candidate: &DiscardEvaluationView<'_>,
    current_best: &DiscardEvaluationView<'_>,
) -> Option<DiscardComparison> {
    compare_discard_before_acceptance(candidate, current_best).filter(|comparison| {
        comparison.reason != DiscardComparisonReason::IsolatedHonor
            || candidate.min_shanten_after_discard() != 3
    })
}

/// この打牌候補が前方評価の対象かどうか。
///
/// pre-acceptance 軸まで最善候補と同順位の候補だけが `true` になる。3向聴では
/// Shanten / IsolatedTile、他の向聴数では従来の Shanten / IsolatedTile / IsolatedHonor
/// で絞る。打牌選択と観測で同じ条件を使う。
pub fn forward_target_mask(evaluations: &[DiscardEvaluation]) -> Vec<bool> {
    forward_target_mask_for_views(&evaluation_views(evaluations))
}

/// 2向聴 Progress の比較対象。鳴き後も3向聴など、3向聴 Progress 値を比較しない
/// 候補集合では IsolatedHonor までの従来の先行軸で絞る。
pub(crate) fn two_shanten_progress_forward_target_mask(
    evaluations: &[DiscardEvaluation],
) -> Vec<bool> {
    forward_target_mask_for_views_by(
        &evaluation_views(evaluations),
        compare_discard_before_acceptance,
    )
}

/// 借用 view のまま [`forward_target_mask`] を求める。絞り込み規則は共通。
pub(crate) fn forward_target_mask_for_views(
    evaluations: &[DiscardEvaluationView<'_>],
) -> Vec<bool> {
    forward_target_mask_for_views_by(evaluations, compare_forward_targets)
}

fn forward_target_mask_for_views_by(
    evaluations: &[DiscardEvaluationView<'_>],
    compare: impl Fn(
        &DiscardEvaluationView<'_>,
        &DiscardEvaluationView<'_>,
    ) -> Option<DiscardComparison>,
) -> Vec<bool> {
    let Some(mut best_index) = (!evaluations.is_empty()).then_some(0) else {
        return Vec::new();
    };
    for index in 1..evaluations.len() {
        if compare(&evaluations[index], &evaluations[best_index])
            .is_some_and(|comparison| comparison.candidate_is_better)
        {
            best_index = index;
        }
    }
    if evaluations[best_index].min_shanten_after_discard() < TENPAI_WAIT_TARGET_SHANTEN {
        return vec![false; evaluations.len()];
    }
    evaluations
        .iter()
        .map(|evaluation| compare(evaluation, &evaluations[best_index]).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acceptance::{Acceptance, AcceptanceTile, EffectiveAcceptance};
    use crate::discard::compare_discard_evaluations;
    use crate::iishanten::IishantenShape;
    use crate::self_tsumo::TSUMO_PROBABILITY_SCALE;
    use crate::shanten::{EffectiveShanten, Shanten};
    use crate::tile::TileType;

    fn tile(s: &str) -> TileType {
        TileType::from_mjai_type_str(s).unwrap()
    }

    fn shanten(value: i8) -> EffectiveShanten {
        EffectiveShanten::Concealed(Shanten {
            standard: value,
            chiitoitsu: value + 2,
            kokushi: value + 4,
        })
    }

    // 受け入れ枚数・種類数だけを指定した検証用の受け入れ。
    fn acceptance(current: i8, tiles: &[(&str, u8)]) -> EffectiveAcceptance {
        Acceptance {
            current: shanten(current),
            tiles: tiles
                .iter()
                .map(|(name, remaining)| AcceptanceTile {
                    tile: tile(name),
                    remaining: *remaining,
                    shanten_after_draw: shanten(current - 1),
                })
                .collect(),
        }
    }

    fn evaluation(
        discard: &str,
        shanten_after_discard: i8,
        acceptance_tiles: &[(&str, u8)],
    ) -> DiscardEvaluation {
        DiscardEvaluation {
            discard: tile(discard),
            count_before_discard: 1,
            shanten_after_discard: shanten(shanten_after_discard),
            acceptance_after_discard: acceptance(shanten_after_discard, acceptance_tiles),
            shape_penalty: 0,
            floating_tile_value: 0,
            discarded_dora_count: 0,
            discarded_value_honor: crate::ValueHonorKind::None,
            discards_red_five: false,
            discards_isolated_tile: false,
            standard_iishanten_shape_after_discard: IishantenShape::Unknown,
        }
    }

    fn metric(remaining: u32, type_count: u32) -> Option<TenpaiWaitMetric> {
        Some(TenpaiWaitMetric {
            weighted_remaining: remaining,
            weighted_type_count: type_count,
            prospective_value: None,
        })
    }

    fn candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        tenpai_wait: Option<TenpaiWaitMetric>,
    ) -> DiscardSelectionCandidate<'a> {
        DiscardSelectionCandidate {
            evaluation,
            tenpai_wait,
            next_acceptance: None,
            prospective_value: None,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: None,
            current_tenpai_expected_self_tsumo_value: None,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    fn value_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        tenpai_wait: Option<TenpaiWaitMetric>,
        prospective_value: Option<u64>,
    ) -> DiscardSelectionCandidate<'a> {
        DiscardSelectionCandidate {
            evaluation,
            tenpai_wait,
            next_acceptance: None,
            prospective_value,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: None,
            current_tenpai_expected_self_tsumo_value: None,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    fn next_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        next_acceptance: Option<NextAcceptanceMetric>,
    ) -> DiscardSelectionCandidate<'a> {
        DiscardSelectionCandidate {
            evaluation,
            tenpai_wait: None,
            next_acceptance,
            prospective_value: None,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: None,
            current_tenpai_expected_self_tsumo_value: None,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    fn current_tenpai_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        weighted_total: Option<u64>,
    ) -> DiscardSelectionCandidate<'a> {
        DiscardSelectionCandidate {
            evaluation,
            tenpai_wait: None,
            next_acceptance: None,
            prospective_value: None,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: weighted_total,
            current_tenpai_expected_self_tsumo_value: None,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    fn current_tenpai_self_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        expected_self_tsumo_value: Option<u64>,
    ) -> DiscardSelectionCandidate<'a> {
        DiscardSelectionCandidate {
            evaluation,
            tenpai_wait: None,
            next_acceptance: None,
            prospective_value: None,
            expected_self_tsumo_value: None,
            current_tenpai_offense_weighted_total: None,
            current_tenpai_expected_self_tsumo_value: expected_self_tsumo_value,
            current_tenpai_continuation_self_tsumo_value: None,
        }
    }

    fn current_metric(
        permanent_furiten: PermanentFuriten,
        offense_weighted_total: Option<u64>,
        expected_self_tsumo_value: Option<u64>,
    ) -> CurrentTenpaiMetrics {
        CurrentTenpaiMetrics {
            permanent_furiten: Some(permanent_furiten),
            offense_weighted_total,
            expected_self_tsumo_value,
            self_tsumo_hit_probability: None,
            continuation_self_tsumo_value: None,
        }
    }

    fn continuation_metric(
        expected_self_tsumo_value: Option<u64>,
        continuation_self_tsumo_value: Option<u64>,
    ) -> CurrentTenpaiMetrics {
        CurrentTenpaiMetrics {
            continuation_self_tsumo_value,
            ..current_metric(
                PermanentFuriten::Yes,
                Some(99_999),
                expected_self_tsumo_value,
            )
        }
    }

    // 枝を1つずつ加算した集計値。集計規則そのものを固定するために accumulator を直接使う。
    fn accumulated(
        branches: &[(u8, Option<&DiscardEvaluation>, Option<u64>)],
        required_next_shanten: i8,
    ) -> WeightedForwardMetric {
        let mut accumulator = ForwardMetricAccumulator::new();
        for &(remaining, next_discard, value) in branches {
            accumulator.accumulate(remaining, required_next_shanten, next_discard, value);
        }
        accumulator.finish()
    }

    #[test]
    fn accumulates_the_weighted_wait_of_a_tenpai_branch() {
        let tenpai = evaluation("E", 0, &[("3m", 4), ("6m", 4)]);

        let metric = accumulated(&[(4, Some(&tenpai), None)], 0);

        assert_eq!(metric.weighted_remaining, 4 * 8);
        assert_eq!(metric.weighted_type_count, 4 * 2);
    }

    #[test]
    fn skips_branches_without_a_next_discard() {
        assert_eq!(
            accumulated(&[(4, None, None)], 0),
            WeightedForwardMetric::default()
        );
    }

    #[test]
    fn skips_branches_that_do_not_reach_tenpai() {
        let iishanten = evaluation("E", 1, &[("3m", 4)]);

        assert_eq!(
            accumulated(&[(4, Some(&iishanten), None)], 0),
            WeightedForwardMetric::default()
        );
    }

    #[test]
    fn dead_wait_tenpai_contributes_zero() {
        // 待ちがすべて見えているテンパイへ進む枝は寄与 0。計算していない状態とは区別する。
        let dead = evaluation("E", 0, &[]);

        assert_eq!(
            accumulated(&[(4, Some(&dead), None)], 0),
            WeightedForwardMetric::default()
        );
    }

    #[test]
    fn accumulates_weighted_next_acceptance() {
        let first = evaluation(
            "E",
            2,
            &[("3m", 4), ("6m", 4), ("9m", 4), ("3p", 4), ("6p", 4)],
        );
        let second = evaluation("S", 2, &[("3s", 4), ("6s", 4), ("9s", 2)]);
        let metric = accumulated(&[(4, Some(&first), None), (2, Some(&second), None)], 2);
        assert_eq!(metric.weighted_remaining, 100);
        assert_eq!(metric.weighted_type_count, 26);
        assert_eq!(metric.prospective_value, None);
    }

    #[test]
    fn next_acceptance_skips_a_branch_that_loses_progress() {
        let back_to_three = evaluation("E", 3, &[("3m", 4)]);
        assert_eq!(
            accumulated(&[(4, Some(&back_to_three), None)], 2),
            WeightedForwardMetric::default()
        );
    }

    #[test]
    fn accumulates_the_prospective_value_by_the_first_draw_remaining() {
        let tenpai = evaluation("E", 0, &[("3m", 4)]);

        let metric = accumulated(
            &[
                (4, Some(&tenpai), Some(8000)),
                (2, Some(&tenpai), Some(2000)),
            ],
            0,
        );

        assert_eq!(metric.prospective_value, Some(4 * 8000 + 2 * 2000));
    }

    #[test]
    fn an_unknown_branch_value_makes_the_whole_candidate_unknown() {
        // 打点を確定できない枝がある候補は 0 点として集計せず、軸そのものを使わない。
        let tenpai = evaluation("E", 0, &[("3m", 4)]);

        assert_eq!(
            accumulated(
                &[(4, Some(&tenpai), Some(8000)), (2, Some(&tenpai), None)],
                0
            )
            .prospective_value,
            None,
        );
    }

    #[test]
    fn a_branch_that_does_not_reach_tenpai_contributes_no_prospective_value() {
        // テンパイへ進まない枝は将来打点そのものを持たない。確定しない枝とは区別する。
        let iishanten = evaluation("E", 1, &[("3m", 4)]);
        let tenpai = evaluation("S", 0, &[("3p", 4)]);

        assert_eq!(
            accumulated(
                &[(4, Some(&iishanten), None), (2, Some(&tenpai), Some(5200))],
                0
            )
            .prospective_value,
            Some(2 * 5200),
        );
    }

    #[test]
    fn a_candidate_without_any_accumulated_branch_has_no_prospective_value() {
        // 集計対象の枝が1つも無い候補は打点 0 ではなく値を持たない。集計結果が枝の値だけで
        // 決まるので、詳細診断から集計しても選択専用経路と同じ結論になる。
        let iishanten = evaluation("E", 1, &[("3m", 4)]);

        assert_eq!(accumulated(&[], 0).prospective_value, None);
        assert_eq!(
            accumulated(&[(4, Some(&iishanten), None)], 0).prospective_value,
            None,
        );
    }

    #[test]
    fn a_branch_without_an_evaluated_value_makes_the_candidate_unknown() {
        // 評価器を渡さなければテンパイ枝の打点も `None` なので、打点込みの軸は使わない。
        let tenpai = evaluation("E", 0, &[("3m", 4)]);

        assert_eq!(
            accumulated(&[(4, Some(&tenpai), None)], 0).prospective_value,
            None,
        );
    }

    #[test]
    fn prospective_value_outranks_the_weighted_wait() {
        // 8枚待ち 2000 点より 6枚待ち 8000 点を選ぶ。
        let wide_wait = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let high_value = evaluation("9p", 1, &[("3p", 4), ("6p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &value_candidate(&high_value, metric(6, 2), Some(6 * 8000)),
            &value_candidate(&wide_wait, metric(8, 2), Some(8 * 2000)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedProspectiveValue
        );
    }

    #[test]
    fn equal_prospective_value_falls_through_to_the_weighted_wait() {
        let wide = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 1, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &value_candidate(&wide, metric(64, 16), Some(48_000)),
            &value_candidate(&narrow, metric(24, 12), Some(48_000)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
    }

    #[test]
    fn an_unknown_prospective_value_falls_back_to_the_weighted_wait() {
        let wide = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 1, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &value_candidate(&wide, metric(64, 16), None),
            &value_candidate(&narrow, metric(24, 12), Some(999_999)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
    }

    #[test]
    fn shanten_still_outranks_the_prospective_value() {
        let tenpai = evaluation("1m", 0, &[("3m", 1)]);
        let iishanten = evaluation("9p", 1, &[("3p", 4), ("6p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &value_candidate(&iishanten, None, Some(999_999)),
            &value_candidate(&tenpai, None, Some(0)),
        );

        assert!(!comparison.candidate_is_better);
        assert_eq!(comparison.reason, DiscardComparisonReason::Shanten);
    }

    #[test]
    fn tenpai_candidates_compare_the_prospective_value() {
        // 2手目の打牌候補はテンパイ同士の比較になる。打点込みの軸は向聴数で限定しない。
        let wide = evaluation("1m", 0, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 0, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &value_candidate(&narrow, None, Some(8 * 8000)),
            &value_candidate(&wide, None, Some(8 * 2000)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedProspectiveValue
        );
        // 打点を持たない既存比較では受け入れの広い方が勝つ局面である。
        assert!(!compare_discard_evaluations(&narrow, &wide).candidate_is_better);
    }

    #[test]
    fn current_tenpai_offense_value_outranks_acceptance_remaining() {
        // 1枚待ち × 12,000点は、6枚待ち × 1,300点より weighted total が高い。
        let narrow_high = evaluation("1m", 0, &[("3m", 1)]);
        let wide_low = evaluation("9p", 0, &[("3p", 3), ("6p", 3)]);

        let comparison = compare_discard_selection_candidates(
            &current_tenpai_candidate(&narrow_high, Some(12_000)),
            &current_tenpai_candidate(&wide_low, Some(7_800)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        );
        assert!(!compare_discard_evaluations(&narrow_high, &wide_low).candidate_is_better);
    }

    #[test]
    fn equal_current_tenpai_offense_value_falls_through_to_acceptance() {
        let wide = evaluation("1m", 0, &[("3m", 3), ("6m", 3)]);
        let narrow = evaluation("9p", 0, &[("3p", 1)]);

        let comparison = compare_discard_selection_candidates(
            &current_tenpai_candidate(&wide, Some(12_000)),
            &current_tenpai_candidate(&narrow, Some(12_000)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn current_tenpai_self_tsumo_value_outranks_acceptance_remaining() {
        let narrow_high = evaluation("1m", 0, &[("3m", 1)]);
        let wide_low = evaluation("9p", 0, &[("3p", 3), ("6p", 3)]);

        let comparison = compare_discard_selection_candidates(
            &current_tenpai_self_candidate(&narrow_high, Some(12_000)),
            &current_tenpai_self_candidate(&wide_low, Some(7_800)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::CurrentTenpaiExpectedSelfTsumoValue
        );
    }

    #[test]
    fn the_current_tenpai_furiten_cohort_classifies_the_pre_acceptance_tie() {
        // pre-acceptance 軸まで同順位の2候補。分類の材料は恒常フリテンだけで、候補の組ごとに
        // 変わらない。
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        let cases = [
            (
                [PermanentFuriten::No, PermanentFuriten::No],
                CurrentTenpaiFuritenCohort::AllNonFuriten,
            ),
            (
                [PermanentFuriten::Yes, PermanentFuriten::Yes],
                CurrentTenpaiFuritenCohort::AllPermanentFuriten,
            ),
            (
                [PermanentFuriten::No, PermanentFuriten::Yes],
                CurrentTenpaiFuritenCohort::MixedKnown,
            ),
            (
                [PermanentFuriten::Yes, PermanentFuriten::Unknown],
                CurrentTenpaiFuritenCohort::Unknown,
            ),
        ];

        for (furiten, expected) in cases {
            let metrics = vec![
                current_metric(furiten[0], Some(1), Some(1)),
                current_metric(furiten[1], Some(1), Some(1)),
            ];
            for index in 0..evaluations.len() {
                assert_eq!(
                    classify_current_tenpai_furiten_cohort(&evaluations, &metrics, index),
                    expected,
                    "furiten={furiten:?} index={index}"
                );
            }
        }
    }

    #[test]
    fn the_current_tenpai_furiten_cohort_only_covers_the_pre_acceptance_tie() {
        // 向聴数が違う候補は pre-acceptance で先に決着するので同じ cohort に入らない。現在
        // 聴牌の評価対象外は恒常フリテンを持たず、その候補自身の cohort は unknown になる。
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 1, &[("3p", 3)]),
        ];
        let metrics = vec![
            current_metric(PermanentFuriten::Yes, Some(1), Some(1)),
            CurrentTenpaiMetrics::default(),
        ];

        assert_eq!(
            classify_current_tenpai_furiten_cohort(&evaluations, &metrics, 0),
            CurrentTenpaiFuritenCohort::AllPermanentFuriten
        );
        assert_eq!(
            classify_current_tenpai_furiten_cohort(&evaluations, &metrics, 1),
            CurrentTenpaiFuritenCohort::Unknown
        );
    }

    #[test]
    fn all_non_furiten_current_tenpai_cohort_keeps_the_ron_axis() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        let metrics = vec![
            current_metric(PermanentFuriten::No, Some(12_000), Some(1)),
            current_metric(PermanentFuriten::No, Some(7_800), Some(99_999)),
        ];

        let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
        assert_eq!(resolved[0].offense_weighted_total, Some(12_000));
        assert_eq!(resolved[1].offense_weighted_total, Some(7_800));
        assert!(
            resolved
                .iter()
                .all(|metric| metric.expected_self_tsumo_value.is_none())
        );
        assert_eq!(
            best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
            Some(0)
        );
    }

    #[test]
    fn current_tenpai_self_tsumo_hit_probability_is_observed_without_changing_the_selection() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        let metrics = vec![
            current_metric(PermanentFuriten::No, Some(12_000), Some(1)),
            current_metric(PermanentFuriten::No, Some(7_800), Some(99_999)),
        ];
        let selected = best_discard_selection_index_with_metrics(&evaluations, &[], &metrics);

        // 打点で負けている候補へ高い確率を与えても、選択も比較理由も変わらない。
        let with_probability: Vec<_> = metrics
            .iter()
            .zip([Some(1), Some(TSUMO_PROBABILITY_SCALE)])
            .map(|(metric, probability)| CurrentTenpaiMetrics {
                self_tsumo_hit_probability: probability,
                ..*metric
            })
            .collect();
        let resolved = resolve_current_tenpai_value_axis(&evaluations, &with_probability);

        assert_eq!(resolved[0].self_tsumo_hit_probability, Some(1));
        assert_eq!(
            resolved[1].self_tsumo_hit_probability,
            Some(TSUMO_PROBABILITY_SCALE)
        );
        assert_eq!(
            best_discard_selection_index_with_metrics(&evaluations, &[], &with_probability),
            selected
        );
        assert_eq!(
            compare_discard_selection_candidates(
                &current_tenpai_candidate(&evaluations[0], Some(12_000)),
                &current_tenpai_candidate(&evaluations[1], Some(7_800)),
            )
            .reason,
            DiscardComparisonReason::CurrentTenpaiOffenseWeightedTotal
        );
    }

    #[test]
    fn permanent_furiten_and_mixed_current_tenpai_cohorts_use_the_self_tsumo_axis() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];

        for furiten in [
            [PermanentFuriten::Yes, PermanentFuriten::Yes],
            [PermanentFuriten::No, PermanentFuriten::Yes],
        ] {
            // Ron の生値では第1候補が上だが、共通 self-tsumo 尺度では第2候補が上。
            let metrics = vec![
                current_metric(furiten[0], Some(99_999), Some(1)),
                current_metric(furiten[1], Some(1), Some(2)),
            ];
            let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
            assert!(
                resolved
                    .iter()
                    .all(|metric| metric.offense_weighted_total.is_none())
            );
            assert_eq!(resolved[0].expected_self_tsumo_value, Some(1));
            assert_eq!(resolved[1].expected_self_tsumo_value, Some(2));
            assert_eq!(
                best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
                Some(1),
                "furiten={furiten:?}"
            );
        }
    }

    #[test]
    fn an_all_permanent_furiten_cohort_uses_the_timing_aware_self_tsumo_axis() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        // 現在の待ちのままなら第2候補が上だが、timing 込みでは第1候補が上。
        let metrics = vec![
            continuation_metric(Some(1), Some(20)),
            continuation_metric(Some(2), Some(10)),
        ];

        let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
        assert_eq!(resolved[0].continuation_self_tsumo_value, Some(20));
        assert_eq!(resolved[1].continuation_self_tsumo_value, Some(10));
        assert!(resolved.iter().all(|metric| {
            metric.offense_weighted_total.is_none() && metric.expected_self_tsumo_value.is_none()
        }));
        assert_eq!(
            best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
            Some(0)
        );

        let candidate_at = |index: usize| DiscardSelectionCandidate {
            current_tenpai_continuation_self_tsumo_value: resolved[index]
                .continuation_self_tsumo_value,
            ..current_tenpai_self_candidate(&evaluations[index], None)
        };
        let comparison = compare_discard_selection_candidates(&candidate_at(0), &candidate_at(1));
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::CurrentTenpaiContinuationSelfTsumoValue
        );
    }

    #[test]
    fn an_unknown_timing_aware_value_falls_back_to_the_expected_self_tsumo_axis() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        // 1件でも timing 込みの値が確定しなければ、cohort 全体で現在の待ちの軸へ戻す。確定
        // しない値を 0 点で補わない。
        let metrics = vec![
            continuation_metric(Some(1), Some(20)),
            continuation_metric(Some(2), None),
        ];

        let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
        assert!(
            resolved
                .iter()
                .all(|metric| metric.continuation_self_tsumo_value.is_none())
        );
        assert_eq!(resolved[0].expected_self_tsumo_value, Some(1));
        assert_eq!(resolved[1].expected_self_tsumo_value, Some(2));
        assert_eq!(
            best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
            Some(1)
        );
    }

    #[test]
    fn a_mixed_known_cohort_keeps_the_expected_self_tsumo_axis() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        // `No` 側にだけロン機会がある cohort では、timing 込みの値を持っていても使わない。
        let metrics = vec![
            CurrentTenpaiMetrics {
                permanent_furiten: Some(PermanentFuriten::No),
                ..continuation_metric(Some(1), Some(20))
            },
            continuation_metric(Some(2), Some(10)),
        ];

        let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
        assert!(
            resolved
                .iter()
                .all(|metric| metric.continuation_self_tsumo_value.is_none())
        );
        assert_eq!(resolved[0].expected_self_tsumo_value, Some(1));
        assert_eq!(resolved[1].expected_self_tsumo_value, Some(2));
        assert_eq!(
            best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
            Some(1)
        );
    }

    #[test]
    fn the_timing_aware_axis_targets_only_all_base_reach_permanent_furiten_cohorts() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        let permanent_furiten = vec![
            continuation_metric(Some(1), None),
            continuation_metric(Some(2), None),
        ];
        let mixed_known = vec![
            CurrentTenpaiMetrics {
                permanent_furiten: Some(PermanentFuriten::No),
                ..continuation_metric(Some(1), None)
            },
            continuation_metric(Some(2), None),
        ];
        let non_furiten = vec![
            current_metric(PermanentFuriten::No, Some(1), Some(1)),
            current_metric(PermanentFuriten::No, Some(2), Some(2)),
        ];
        let cases = [
            (&permanent_furiten, [true, true], vec![true, true]),
            // 1件でもダマなら cohort 全体で対象外。リーチとダマの非対称な比較を作らない。
            (&permanent_furiten, [true, false], vec![false, false]),
            (&mixed_known, [true, true], vec![false, false]),
            (&non_furiten, [true, true], vec![false, false]),
        ];

        for (metrics, base_reach, expected) in cases {
            assert_eq!(
                current_tenpai_continuation_targets(&evaluations, metrics, &base_reach),
                expected,
                "base_reach={base_reach:?}"
            );
        }
    }

    #[test]
    fn current_tenpai_self_tsumo_axis_requires_known_furiten_and_values_for_the_whole_cohort() {
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
        ];
        let cases = [
            vec![
                current_metric(PermanentFuriten::Yes, Some(99_999), Some(1)),
                current_metric(PermanentFuriten::Unknown, Some(1), Some(2)),
            ],
            vec![
                current_metric(PermanentFuriten::Yes, Some(99_999), Some(1)),
                current_metric(PermanentFuriten::No, Some(1), None),
            ],
        ];

        for metrics in cases {
            let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
            assert!(resolved.iter().all(|metric| {
                metric.offense_weighted_total.is_none()
                    && metric.expected_self_tsumo_value.is_none()
            }));
            // With both current-tenpai value axes disabled, existing acceptance selects wide.
            assert_eq!(
                best_discard_selection_index_with_metrics(&evaluations, &[], &metrics),
                Some(1)
            );
        }
    }

    #[test]
    fn an_unknown_current_tenpai_value_disables_the_axis_for_the_whole_cohort() {
        // A > B (打点) だが、C が unknown なので cohort 全体で打点軸を外し、最も広い B が勝つ。
        let evaluations = vec![
            evaluation("1m", 0, &[("3m", 1)]),
            evaluation("9p", 0, &[("3p", 3), ("6p", 3)]),
            evaluation("E", 0, &[("E", 2)]),
        ];
        let metrics = vec![
            CurrentTenpaiMetrics {
                permanent_furiten: Some(PermanentFuriten::No),
                offense_weighted_total: Some(99_999),
                expected_self_tsumo_value: None,
                self_tsumo_hit_probability: None,
                continuation_self_tsumo_value: None,
            },
            CurrentTenpaiMetrics {
                permanent_furiten: Some(PermanentFuriten::No),
                offense_weighted_total: Some(1),
                expected_self_tsumo_value: None,
                self_tsumo_hit_probability: None,
                continuation_self_tsumo_value: None,
            },
            CurrentTenpaiMetrics {
                permanent_furiten: Some(PermanentFuriten::No),
                offense_weighted_total: None,
                expected_self_tsumo_value: None,
                self_tsumo_hit_probability: None,
                continuation_self_tsumo_value: None,
            },
        ];

        let resolved = resolve_current_tenpai_value_axis(&evaluations, &metrics);
        assert!(
            resolved
                .iter()
                .all(|metric| metric.offense_weighted_total.is_none())
        );
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let permuted: Vec<_> = order
                .iter()
                .map(|&index| evaluations[index].clone())
                .collect();
            let permuted_metrics: Vec<_> = order.iter().map(|&index| metrics[index]).collect();
            let best = best_discard_selection_index_with_metrics(&permuted, &[], &permuted_metrics)
                .expect("best candidate");
            assert_eq!(permuted[best].discard, tile("9p"), "order={order:?}");
        }
    }

    #[test]
    fn current_tenpai_value_does_not_change_iishanten_or_ryanshanten_comparison() {
        for shanten in [1, 2] {
            let wide = evaluation("1m", shanten, &[("3m", 3), ("6m", 3)]);
            let narrow = evaluation("9p", shanten, &[("3p", 1)]);
            let comparison = compare_discard_selection_candidates(
                &current_tenpai_candidate(&narrow, Some(999_999)),
                &current_tenpai_candidate(&wide, Some(1)),
            );

            assert!(!comparison.candidate_is_better, "shanten={shanten}");
            assert_eq!(
                comparison.reason,
                DiscardComparisonReason::AcceptanceRemaining,
                "shanten={shanten}"
            );
        }
    }

    #[test]
    fn weighted_next_acceptance_remaining_outranks_current_acceptance() {
        let wide = evaluation("1m", 2, &[("3m", 4), ("6m", 4), ("9m", 4)]);
        let narrow = evaluation("9p", 2, &[("3p", 4), ("6p", 4)]);
        let comparison = compare_discard_selection_candidates(
            &next_candidate(&narrow, metric(101, 20)),
            &next_candidate(&wide, metric(100, 30)),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );
    }

    #[test]
    fn weighted_next_acceptance_type_count_breaks_a_remaining_tie() {
        let first = evaluation("1m", 3, &[("3m", 4)]);
        let second = evaluation("9p", 3, &[("3p", 4)]);
        let comparison = compare_discard_selection_candidates(
            &next_candidate(&second, metric(100, 31)),
            &next_candidate(&first, metric(100, 30)),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedNextAcceptanceTypeCount
        );
    }

    #[test]
    fn equal_next_acceptance_falls_through_to_current_acceptance() {
        let wide = evaluation("1m", 2, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 2, &[("3p", 4)]);
        let comparison = compare_discard_selection_candidates(
            &next_candidate(&wide, metric(100, 20)),
            &next_candidate(&narrow, metric(100, 20)),
        );
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn shanten_outranks_weighted_next_acceptance() {
        let two = evaluation("1m", 2, &[("3m", 1)]);
        let three = evaluation("9p", 3, &[("3p", 4)]);
        let comparison = compare_discard_selection_candidates(
            &next_candidate(&three, metric(9999, 999)),
            &next_candidate(&two, metric(0, 0)),
        );
        assert!(!comparison.candidate_is_better);
        assert_eq!(comparison.reason, DiscardComparisonReason::Shanten);
    }

    #[test]
    fn weighted_remaining_outranks_current_acceptance() {
        // 受け入れは A が多いが、weighted wait remaining は B が多い。
        let wide_acceptance = evaluation("1m", 1, &[("3m", 4), ("6m", 4), ("9m", 4)]);
        let narrow_acceptance = evaluation("9p", 1, &[("3p", 4), ("6p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &candidate(&narrow_acceptance, metric(64, 16)),
            &candidate(&wide_acceptance, metric(24, 12)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedTenpaiWaitRemaining
        );
        // 既存の1手比較では受け入れの多い A が勝つ局面である。
        assert!(
            !compare_discard_evaluations(&narrow_acceptance, &wide_acceptance).candidate_is_better
        );
    }

    #[test]
    fn type_count_breaks_equal_weighted_remaining() {
        let first = evaluation("1m", 1, &[("3m", 4)]);
        let second = evaluation("9p", 1, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &candidate(&second, metric(64, 20)),
            &candidate(&first, metric(64, 16)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedTenpaiWaitTypeCount
        );
    }

    #[test]
    fn equal_weighted_wait_falls_through_to_acceptance() {
        let wide = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 1, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &candidate(&wide, metric(64, 16)),
            &candidate(&narrow, metric(64, 16)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn tenpai_candidates_ignore_the_weighted_wait() {
        let wide = evaluation("1m", 0, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 0, &[("3p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &candidate(&narrow, metric(999, 999)),
            &candidate(&wide, metric(1, 1)),
        );

        assert_eq!(
            comparison,
            compare_discard_evaluations(&narrow, &wide),
            "テンパイ同士では既存比較と一致する"
        );
    }

    #[test]
    fn multi_shanten_candidates_ignore_the_weighted_wait() {
        for shanten_value in [2, 3] {
            let wide = evaluation("1m", shanten_value, &[("3m", 4), ("6m", 4)]);
            let narrow = evaluation("9p", shanten_value, &[("3p", 4)]);

            let comparison = compare_discard_selection_candidates(
                &candidate(&narrow, metric(999, 999)),
                &candidate(&wide, metric(1, 1)),
            );

            assert_eq!(comparison, compare_discard_evaluations(&narrow, &wide));
        }
    }

    #[test]
    fn missing_metrics_fall_through_to_the_existing_comparison() {
        let wide = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 1, &[("3p", 4)]);

        assert_eq!(
            compare_discard_selection_candidates(
                &candidate(&narrow, metric(999, 999)),
                &candidate(&wide, None),
            ),
            compare_discard_evaluations(&narrow, &wide),
        );
    }

    #[test]
    fn without_metrics_matches_the_existing_comparison() {
        let wide = evaluation("1m", 1, &[("3m", 4), ("6m", 4)]);
        let narrow = evaluation("9p", 1, &[("3p", 4)]);

        assert_eq!(
            compare_discard_selection_candidates(
                &DiscardSelectionCandidate::without_tenpai_wait(&narrow),
                &DiscardSelectionCandidate::without_tenpai_wait(&wide),
            ),
            compare_discard_evaluations(&narrow, &wide),
        );
    }

    #[test]
    fn the_search_view_candidate_compares_like_the_public_candidate() {
        // 探索が組み立てる借用 view 候補と、public API の候補が同じ比較結果・同じ選択になる。
        // 比較規則は1本を共有しているが、両経路の組み立てがずれないことをここで固定する。
        let (evaluations, metrics) = cycle_case();
        let public_candidates = candidates_of(&evaluations, &metrics);
        let view_candidates: Vec<_> = evaluations
            .iter()
            .zip(&metrics)
            .map(|(evaluation, metric)| DiscardSelectionCandidateView {
                evaluation: evaluation.view(),
                tenpai_wait: metric.tenpai_wait,
                next_acceptance: metric.next_acceptance,
                prospective_value: metric.prospective_value,
                expected_self_tsumo_value: metric.expected_self_tsumo_value,
                two_shanten_expected_self_tsumo_value: None,
                three_shanten_progress_self_tsumo_value: None,
                three_shanten_value_before_isolated_honor: false,
                current_tenpai_offense_weighted_total: None,
                current_tenpai_expected_self_tsumo_value: None,
                current_tenpai_continuation_self_tsumo_value: None,
                until_ryukyoku_expected_self_tsumo_value: None,
            })
            .collect();

        for (left, left_view) in public_candidates.iter().zip(&view_candidates) {
            for (right, right_view) in public_candidates.iter().zip(&view_candidates) {
                assert_eq!(
                    compare_discard_selection_candidates(left, right),
                    compare_discard_selection_candidate_views(left_view, right_view),
                );
            }
        }

        let views: Vec<_> = evaluations.iter().map(DiscardEvaluation::view).collect();
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            best_discard_selection_index_with_forward_metrics_for_views(&views, &metrics),
        );
    }

    #[test]
    fn shanten_still_outranks_the_weighted_wait() {
        let tenpai = evaluation("1m", 0, &[("3m", 1)]);
        let iishanten = evaluation("9p", 1, &[("3p", 4), ("6p", 4)]);

        let comparison = compare_discard_selection_candidates(
            &candidate(&tenpai, None),
            &candidate(&iishanten, metric(999, 999)),
        );

        assert!(comparison.candidate_is_better);
        assert_eq!(comparison.reason, DiscardComparisonReason::Shanten);
    }

    #[test]
    fn best_index_uses_the_weighted_wait() {
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4), ("6m", 4), ("9m", 4)]),
            evaluation("9p", 1, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![metric(24, 12), metric(64, 16)];

        assert_eq!(
            best_discard_selection_index(&evaluations, &metrics),
            Some(1)
        );
        assert_eq!(best_discard_selection_index(&evaluations, &[]), Some(0));
    }

    #[test]
    fn comparison_is_antisymmetric_and_transitive_with_metrics() {
        let evaluations = [
            evaluation("1m", 1, &[("3m", 4), ("6m", 4), ("9m", 4)]),
            evaluation("9p", 1, &[("3p", 4), ("6p", 4)]),
            evaluation("1s", 1, &[("4s", 4)]),
        ];
        let metrics = [metric(64, 16), metric(64, 20), metric(24, 12)];

        let candidates: Vec<_> = evaluations
            .iter()
            .zip(metrics.iter())
            .map(|(evaluation, tenpai_wait)| candidate(evaluation, *tenpai_wait))
            .collect();

        for left in &candidates {
            for right in &candidates {
                let forward = compare_discard_selection_candidates(left, right);
                let backward = compare_discard_selection_candidates(right, left);
                if std::ptr::eq(left.evaluation, right.evaluation) {
                    assert!(!forward.candidate_is_better);
                    continue;
                }
                assert_ne!(
                    forward.candidate_is_better, backward.candidate_is_better,
                    "反対称性"
                );
                assert_eq!(forward.reason, backward.reason);
            }
        }

        // 推移律: index 1 > index 0 > index 2 の順に強い。
        assert!(
            compare_discard_selection_candidates(&candidates[1], &candidates[0])
                .candidate_is_better
        );
        assert!(
            compare_discard_selection_candidates(&candidates[0], &candidates[2])
                .candidate_is_better
        );
        assert!(
            compare_discard_selection_candidates(&candidates[1], &candidates[2])
                .candidate_is_better
        );
    }

    // 打点込みの軸を候補ごとに切り替えると循環する典型例。3候補とも同じ1向聴なので、
    // pre-acceptance 軸まで同順位の1つの cohort に入る。
    //
    // ```text
    // A: 打点 100 / 待ち 1
    // B: 打点  50 / 待ち 3
    // C: 打点 不明 / 待ち 2
    // ```
    fn cycle_case() -> (Vec<DiscardEvaluation>, Vec<ForwardMetrics>) {
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
            evaluation("1s", 1, &[("4s", 4)]),
        ];
        let metrics = vec![
            forward_metrics(metric(1, 1), Some(100)),
            forward_metrics(metric(3, 1), Some(50)),
            forward_metrics(metric(2, 1), None),
        ];
        (evaluations, metrics)
    }

    fn forward_metrics(
        tenpai_wait: Option<TenpaiWaitMetric>,
        prospective_value: Option<u64>,
    ) -> ForwardMetrics {
        ForwardMetrics {
            tenpai_wait,
            next_acceptance: None,
            prospective_value,
            expected_self_tsumo_value: None,
        }
    }

    fn candidates_of<'a>(
        evaluations: &'a [DiscardEvaluation],
        metrics: &'a [ForwardMetrics],
    ) -> Vec<DiscardSelectionCandidate<'a>> {
        evaluations
            .iter()
            .zip(metrics)
            .map(|(evaluation, metric)| DiscardSelectionCandidate {
                evaluation,
                tenpai_wait: metric.tenpai_wait,
                next_acceptance: metric.next_acceptance,
                prospective_value: metric.prospective_value,
                expected_self_tsumo_value: metric.expected_self_tsumo_value,
                current_tenpai_offense_weighted_total: None,
                current_tenpai_expected_self_tsumo_value: None,
                current_tenpai_continuation_self_tsumo_value: None,
            })
            .collect()
    }

    fn is_better(
        candidate: &DiscardSelectionCandidate,
        current_best: &DiscardSelectionCandidate,
    ) -> bool {
        compare_discard_selection_candidates(candidate, current_best).candidate_is_better
    }

    // 全ての順序対で反対称性を、全ての三つ組で推移律を確認する。
    fn assert_total_order(candidates: &[DiscardSelectionCandidate]) {
        for left in candidates {
            for right in candidates {
                let forward = compare_discard_selection_candidates(left, right);
                let backward = compare_discard_selection_candidates(right, left);
                if std::ptr::eq(left.evaluation, right.evaluation) {
                    assert!(!forward.candidate_is_better);
                    continue;
                }
                assert_ne!(
                    forward.candidate_is_better, backward.candidate_is_better,
                    "反対称性"
                );
                assert_eq!(forward.reason, backward.reason);
            }
        }

        for left in candidates {
            for middle in candidates {
                for right in candidates {
                    if is_better(left, middle) && is_better(middle, right) {
                        assert!(
                            is_better(left, right),
                            "推移律: {:?} > {:?} > {:?}",
                            left.evaluation.discard,
                            middle.evaluation.discard,
                            right.evaluation.discard,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_mixed_cohort_cycles_without_the_axis_resolution() {
        // 軸を候補ごとに切り替えると A > B (打点) > C (待ち) > A (待ち) で循環する。cohort 単位の
        // 解決が必要な理由そのものを固定する。
        let (evaluations, metrics) = cycle_case();
        let raw = candidates_of(&evaluations, &metrics);

        assert!(is_better(&raw[0], &raw[1]), "打点で A > B");
        assert!(is_better(&raw[1], &raw[2]), "待ちで B > C");
        assert!(is_better(&raw[2], &raw[0]), "待ちで C > A");
    }

    #[test]
    fn the_axis_resolution_removes_the_cycle_of_a_mixed_cohort() {
        // cohort に打点不明が1件でもあれば cohort 全体で軸を無効化するので循環しない。
        let (evaluations, metrics) = cycle_case();
        let resolved = resolve_prospective_value_axis(&evaluations, &metrics);

        assert!(
            resolved
                .iter()
                .all(|metric| metric.prospective_value.is_none()),
            "cohort 全体で打点軸を使わない"
        );
        assert_total_order(&candidates_of(&evaluations, &resolved));

        // 待ち枚数だけの順になる。
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(1)
        );
    }

    #[test]
    fn the_best_candidate_is_stable_under_permutation() {
        // 同じ候補集合なら列挙順を変えても同じ打牌を選ぶ。
        let (evaluations, metrics) = cycle_case();
        let mut winners = Vec::new();
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let permuted: Vec<_> = order.iter().map(|&i| evaluations[i].clone()).collect();
            let permuted_metrics: Vec<_> = order.iter().map(|&i| metrics[i]).collect();
            let best =
                best_discard_selection_index_with_forward_metrics(&permuted, &permuted_metrics)
                    .expect("最善候補がある");
            winners.push(permuted[best].discard);
        }

        assert!(
            winners.iter().all(|discard| *discard == winners[0]),
            "{winners:?}"
        );
        assert_eq!(winners[0], tile("9p"), "待ち枚数が最大の候補");
    }

    #[test]
    fn a_cohort_with_every_value_known_keeps_the_prospective_axis() {
        // cohort の全候補で打点が確定していれば、従来どおり打点が weighted wait より優先される。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
        ];
        let metrics = vec![
            forward_metrics(metric(1, 1), Some(100)),
            forward_metrics(metric(3, 1), Some(50)),
        ];
        let resolved = resolve_prospective_value_axis(&evaluations, &metrics);

        assert_eq!(resolved, metrics, "軸を落とさない");
        assert_total_order(&candidates_of(&evaluations, &resolved));
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(0),
            "待ちは狭くても打点が高い候補を選ぶ"
        );
    }

    #[test]
    fn another_cohort_does_not_disable_the_prospective_axis() {
        // cohort が違う候補同士は pre-acceptance 軸で先に決着するので、軸の有無を揃えない。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
            evaluation("1s", 2, &[("4s", 4)]),
        ];
        let metrics = vec![
            forward_metrics(metric(1, 1), Some(100)),
            forward_metrics(metric(3, 1), Some(50)),
            forward_metrics(None, None),
        ];
        let resolved = resolve_prospective_value_axis(&evaluations, &metrics);

        assert_eq!(resolved[0].prospective_value, Some(100));
        assert_eq!(resolved[1].prospective_value, Some(50));
        assert_total_order(&candidates_of(&evaluations, &resolved));
    }

    #[test]
    fn fully_equal_candidates_keep_the_first_one() {
        // 打点込みの値まで完全同値なら、先に現れた候補を維持する既存の安定性を保つ。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
        ];
        let metrics = vec![
            ForwardMetrics {
                tenpai_wait: metric(64, 16),
                next_acceptance: None,
                prospective_value: Some(48_000),
                expected_self_tsumo_value: Some(1_000),
            };
            2
        ];

        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(0)
        );
    }

    #[test]
    fn requires_tenpai_wait_only_for_multiple_iishanten_candidates() {
        let iishanten_a = evaluation("1m", 1, &[("3m", 4)]);
        let iishanten_b = evaluation("9p", 1, &[("3p", 4)]);
        let tenpai = evaluation("1s", 0, &[("4s", 4)]);
        let two_shanten = evaluation("2s", 2, &[("5s", 4)]);

        assert!(requires_tenpai_wait(&[
            iishanten_a.clone(),
            iishanten_b.clone()
        ]));
        assert!(!requires_tenpai_wait(std::slice::from_ref(&iishanten_a)));
        assert!(!requires_tenpai_wait(&[
            iishanten_a.clone(),
            two_shanten.clone()
        ]));
        assert!(!requires_tenpai_wait(&[
            tenpai.clone(),
            iishanten_a.clone(),
            iishanten_b.clone()
        ]));
        assert!(!requires_tenpai_wait(std::slice::from_ref(&two_shanten)));
        assert!(!requires_tenpai_wait(&[]));
    }

    #[test]
    fn forward_metrics_require_multiple_best_candidates_at_one_or_more_shanten() {
        let two_a = evaluation("1m", 2, &[]);
        let two_b = evaluation("2m", 2, &[]);
        let three = evaluation("3m", 3, &[]);
        let tenpai_a = evaluation("4m", 0, &[]);
        let tenpai_b = evaluation("5m", 0, &[]);

        assert!(requires_forward_metrics(&[two_a.clone(), two_b]));
        assert!(!requires_forward_metrics(&[two_a.clone(), three]));
        assert!(!requires_forward_metrics(std::slice::from_ref(&two_a)));
        assert!(!requires_forward_metrics(&[tenpai_a, tenpai_b]));
    }

    #[test]
    fn forward_target_is_only_iishanten() {
        assert_eq!(forward_target_mask(&[evaluation("1m", 1, &[])]), vec![true]);
        assert_eq!(
            forward_target_mask(&[evaluation("1m", 0, &[])]),
            vec![false]
        );
    }

    // ---- self-tsumo continuation の軸 ----

    fn self_tsumo_metrics(
        tenpai_wait: Option<TenpaiWaitMetric>,
        prospective_value: Option<u64>,
        expected_self_tsumo_value: Option<u64>,
    ) -> ForwardMetrics {
        ForwardMetrics {
            tenpai_wait,
            next_acceptance: None,
            prospective_value,
            expected_self_tsumo_value,
        }
    }

    #[test]
    fn the_self_tsumo_axis_is_compared_before_the_prospective_value() {
        // 打点だけを見れば 9p が勝つが、確率込みの期待支払いでは 1m が勝つ。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
        ];
        let metrics = vec![
            self_tsumo_metrics(metric(1, 1), Some(50), Some(200)),
            self_tsumo_metrics(metric(3, 1), Some(100), Some(100)),
        ];

        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(0)
        );
        assert_eq!(
            compare_discard_selection_candidates(
                &candidates_of(&evaluations, &metrics)[0],
                &candidates_of(&evaluations, &metrics)[1],
            )
            .reason,
            DiscardComparisonReason::ExpectedSelfTsumoValue
        );
    }

    #[test]
    fn a_cohort_with_an_unknown_self_tsumo_value_falls_back_to_the_existing_axes() {
        // cohort に1件でも確定しない候補があれば、cohort 全体で新しい軸を無効化する。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
            evaluation("1s", 1, &[("4s", 4)]),
        ];
        let metrics = vec![
            self_tsumo_metrics(metric(1, 1), Some(50), Some(200)),
            self_tsumo_metrics(metric(3, 1), Some(100), Some(100)),
            self_tsumo_metrics(metric(2, 1), Some(10), None),
        ];
        let resolved = resolve_prospective_value_axis(&evaluations, &metrics);

        assert!(
            resolved
                .iter()
                .all(|metric| metric.expected_self_tsumo_value.is_none()),
            "cohort 全体で self-tsumo 軸を使わない"
        );
        // 打点軸は確定しているので残り、そちらで決着する。
        assert_eq!(
            resolved
                .iter()
                .map(|metric| metric.prospective_value)
                .collect::<Vec<_>>(),
            vec![Some(50), Some(100), Some(10)]
        );
        assert_total_order(&candidates_of(&evaluations, &resolved));
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(1),
            "既存の打点軸へ委ねる"
        );
    }

    #[test]
    fn the_two_axes_are_resolved_independently() {
        // 打点が確定しない cohort でも、self-tsumo 軸が全員確定していればそちらは残る。
        let evaluations = vec![
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
        ];
        let metrics = vec![
            self_tsumo_metrics(metric(1, 1), None, Some(200)),
            self_tsumo_metrics(metric(3, 1), Some(100), Some(100)),
        ];
        let resolved = resolve_prospective_value_axis(&evaluations, &metrics);

        assert!(
            resolved
                .iter()
                .all(|metric| metric.prospective_value.is_none())
        );
        assert_eq!(
            resolved
                .iter()
                .map(|metric| metric.expected_self_tsumo_value)
                .collect::<Vec<_>>(),
            vec![Some(200), Some(100)]
        );
        assert_total_order(&candidates_of(&evaluations, &resolved));
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(0)
        );
    }

    #[test]
    fn the_self_tsumo_winner_is_stable_under_permutation() {
        // 候補の列挙順を変えても選ぶ打牌は変わらない。
        let evaluations = [
            evaluation("1m", 1, &[("3m", 4)]),
            evaluation("9p", 1, &[("3p", 4)]),
            evaluation("1s", 1, &[("4s", 4)]),
        ];
        let metrics = [
            self_tsumo_metrics(metric(1, 1), Some(50), Some(200)),
            self_tsumo_metrics(metric(3, 1), Some(100), Some(100)),
            self_tsumo_metrics(metric(2, 1), Some(10), None),
        ];

        let mut winners = Vec::new();
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let permuted: Vec<_> = order.iter().map(|&i| evaluations[i].clone()).collect();
            let permuted_metrics: Vec<_> = order.iter().map(|&i| metrics[i]).collect();
            let best =
                best_discard_selection_index_with_forward_metrics(&permuted, &permuted_metrics)
                    .expect("最善候補がある");
            winners.push(permuted[best].discard);
        }

        assert!(
            winners.iter().all(|discard| *discard == winners[0]),
            "{winners:?}"
        );
    }

    #[test]
    fn the_self_tsumo_axis_does_not_decide_a_two_shanten_comparison() {
        // 1向聴用の値は2向聴の軸へ混ぜず、既存の weighted next acceptance へ委ねる。
        let evaluations = vec![
            evaluation("1m", 2, &[("3m", 4)]),
            evaluation("9p", 2, &[("3p", 4)]),
        ];
        let metrics = vec![
            ForwardMetrics {
                tenpai_wait: None,
                next_acceptance: metric(1, 1),
                prospective_value: None,
                expected_self_tsumo_value: Some(200),
            },
            ForwardMetrics {
                tenpai_wait: None,
                next_acceptance: metric(3, 1),
                prospective_value: None,
                expected_self_tsumo_value: Some(100),
            },
        ];

        let comparison = compare_discard_selection_candidates(
            &candidates_of(&evaluations, &metrics)[0],
            &candidates_of(&evaluations, &metrics)[1],
        );
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::WeightedNextAcceptanceRemaining
        );
        assert_eq!(
            best_discard_selection_index_with_forward_metrics(&evaluations, &metrics),
            Some(1)
        );
    }

    fn two_shanten_metrics(value: Option<u64>) -> TwoShantenMetrics {
        TwoShantenMetrics {
            expected_self_tsumo_value: value,
        }
    }

    #[test]
    fn lazy_two_shanten_winner_matches_eager_for_known_tied_and_unknown_metrics() {
        let evaluations = vec![
            evaluation("1m", 2, &[("3m", 1)]),
            evaluation("9p", 2, &[("3p", 4)]),
            evaluation("9s", 2, &[("3s", 3)]),
        ];
        for first in [None, Some(0), Some(10), Some(20)] {
            for second in [None, Some(0), Some(10), Some(20)] {
                for third in [None, Some(0), Some(10), Some(20)] {
                    let values = [first, second, third];
                    let metrics = values.map(two_shanten_metrics);
                    let lazy = two_shanten_winner_without_forward_metrics(&evaluations, &metrics);
                    let unique_max = values.iter().all(Option::is_some)
                        && values
                            .iter()
                            .filter(|value| **value == *values.iter().max().unwrap())
                            .count()
                            == 1;
                    assert_eq!(lazy.is_some(), unique_max);
                    // 後続打点軸の既知/unknownと順位を変えても、確定勝者は変わらない。
                    for forward_values in
                        [[Some(900), Some(2), Some(1)], [None, Some(1), Some(900)]]
                    {
                        let forward = forward_values.map(ForwardMetrics::from_prospective_value);
                        let eager = best_discard_selection_index_with_two_shanten_metrics(
                            &evaluations,
                            &forward,
                            &[],
                            &metrics,
                        );
                        if let Some(selected) = lazy {
                            assert_eq!(Some(selected), eager);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn lazy_two_shanten_winner_keeps_categorical_priority_and_single_candidate() {
        let mut isolated = evaluation("1m", 2, &[("3m", 1)]);
        isolated.discards_isolated_tile = true;
        let connected = evaluation("9p", 2, &[("3p", 4)]);
        for loser in [None, Some(u64::MAX)] {
            let evaluations = [isolated.clone(), connected.clone()];
            assert_eq!(forward_target_mask(&evaluations), vec![true, false]);
            assert_eq!(
                two_shanten_winner_without_forward_metrics(
                    &evaluations,
                    &[two_shanten_metrics(None), two_shanten_metrics(loser)]
                ),
                Some(0)
            );
        }
        assert_eq!(
            two_shanten_winner_without_forward_metrics(&[connected], &[two_shanten_metrics(None)]),
            Some(0)
        );
        assert_eq!(two_shanten_winner_without_forward_metrics(&[], &[]), None);
    }

    fn two_shanten_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        value: Option<u64>,
    ) -> DiscardSelectionCandidateView<'a> {
        let mut candidate = DiscardSelectionCandidate::without_tenpai_wait(evaluation).view();
        candidate.two_shanten_expected_self_tsumo_value = value;
        candidate
    }

    #[test]
    fn a_known_two_shanten_cohort_uses_the_expected_self_tsumo_axis() {
        // 受け入れの狭い2向聴候補でも、cohort 全員の EV が確定していれば EV で決着する。
        let evaluations = vec![
            evaluation("1m", 2, &[("3m", 1)]),
            evaluation("9p", 2, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![
            two_shanten_metrics(Some(200)),
            two_shanten_metrics(Some(100)),
        ];

        assert_eq!(
            best_discard_selection_index_with_two_shanten_metrics(&evaluations, &[], &[], &metrics,),
            Some(0)
        );
        let resolved = resolve_two_shanten_expected_self_tsumo_value_axis(&evaluations, &metrics);
        let comparison = compare_discard_selection_candidate_views(
            &two_shanten_candidate(&evaluations[0], resolved[0].expected_self_tsumo_value),
            &two_shanten_candidate(&evaluations[1], resolved[1].expected_self_tsumo_value),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::TwoShantenExpectedSelfTsumoValue
        );
    }

    #[test]
    fn an_unknown_two_shanten_value_disables_the_axis_for_the_whole_cohort() {
        // 1件でも unknown なら既存 Acceptance へ戻り、高 EV が局所的にだけ勝つ順序を作らない。
        let evaluations = vec![
            evaluation("1m", 2, &[("3m", 1)]),
            evaluation("9p", 2, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![two_shanten_metrics(Some(200)), two_shanten_metrics(None)];
        let resolved = resolve_two_shanten_expected_self_tsumo_value_axis(&evaluations, &metrics);

        assert!(
            resolved
                .iter()
                .all(|metric| metric.expected_self_tsumo_value.is_none())
        );
        assert_eq!(
            best_discard_selection_index_with_two_shanten_metrics(&evaluations, &[], &[], &metrics,),
            Some(1)
        );
        assert_eq!(
            compare_discard_selection_candidate_views(
                &two_shanten_candidate(&evaluations[1], resolved[1].expected_self_tsumo_value),
                &two_shanten_candidate(&evaluations[0], resolved[0].expected_self_tsumo_value),
            )
            .reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn equal_two_shanten_values_fall_through_to_acceptance() {
        let evaluations = vec![
            evaluation("1m", 2, &[("3m", 1)]),
            evaluation("9p", 2, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![two_shanten_metrics(Some(100)); 2];
        let resolved = resolve_two_shanten_expected_self_tsumo_value_axis(&evaluations, &metrics);

        let comparison = compare_discard_selection_candidate_views(
            &two_shanten_candidate(&evaluations[1], resolved[1].expected_self_tsumo_value),
            &two_shanten_candidate(&evaluations[0], resolved[0].expected_self_tsumo_value),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn the_two_shanten_axis_does_not_apply_to_one_or_three_shanten() {
        for shanten in [1, 3] {
            let evaluations = vec![
                evaluation("1m", shanten, &[("3m", 1)]),
                evaluation("9p", shanten, &[("3p", 4), ("6p", 4)]),
            ];
            let metrics = vec![
                two_shanten_metrics(Some(200)),
                two_shanten_metrics(Some(100)),
            ];
            let resolved =
                resolve_two_shanten_expected_self_tsumo_value_axis(&evaluations, &metrics);
            let comparison = compare_discard_selection_candidate_views(
                &two_shanten_candidate(&evaluations[1], resolved[1].expected_self_tsumo_value),
                &two_shanten_candidate(&evaluations[0], resolved[0].expected_self_tsumo_value),
            );

            assert!(comparison.candidate_is_better, "shanten={shanten}");
            assert_eq!(
                comparison.reason,
                DiscardComparisonReason::AcceptanceRemaining,
                "shanten={shanten}"
            );
        }
    }

    fn three_shanten_metrics(value: Option<u64>) -> ThreeShantenMetrics {
        ThreeShantenMetrics {
            progress_self_tsumo_value: value,
        }
    }

    fn three_shanten_candidate<'a>(
        evaluation: &'a DiscardEvaluation,
        value: Option<u64>,
    ) -> DiscardSelectionCandidateView<'a> {
        let mut candidate = DiscardSelectionCandidate::without_tenpai_wait(evaluation).view();
        candidate.three_shanten_progress_self_tsumo_value = value;
        candidate
    }

    #[test]
    fn a_known_three_shanten_cohort_uses_the_progress_self_tsumo_axis() {
        // 受け入れの狭い3向聴候補でも、cohort 全員の Progress 値が確定していれば値で決着する。
        let evaluations = vec![
            evaluation("1m", 3, &[("3m", 1)]),
            evaluation("9p", 3, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![
            three_shanten_metrics(Some(200)),
            three_shanten_metrics(Some(100)),
        ];

        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &[],
                &[],
                &[],
                &metrics,
            ),
            Some(0)
        );
        let resolved = resolve_three_shanten_progress_self_tsumo_value_axis(&evaluations, &metrics);
        let comparison = compare_discard_selection_candidate_views(
            &three_shanten_candidate(&evaluations[0], resolved[0].progress_self_tsumo_value),
            &three_shanten_candidate(&evaluations[1], resolved[1].progress_self_tsumo_value),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::ThreeShantenProgressSelfTsumoValue
        );
    }

    #[test]
    fn equal_three_shanten_values_fall_through_to_the_existing_axes() {
        let evaluations = vec![
            evaluation("1m", 3, &[("3m", 1)]),
            evaluation("9p", 3, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![three_shanten_metrics(Some(100)); 2];
        let resolved = resolve_three_shanten_progress_self_tsumo_value_axis(&evaluations, &metrics);

        let comparison = compare_discard_selection_candidate_views(
            &three_shanten_candidate(&evaluations[1], resolved[1].progress_self_tsumo_value),
            &three_shanten_candidate(&evaluations[0], resolved[0].progress_self_tsumo_value),
        );
        assert!(comparison.candidate_is_better);
        assert_eq!(
            comparison.reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn an_unknown_three_shanten_value_disables_the_axis_for_the_whole_cohort() {
        // 1件でも unknown なら 0 として順位付けせず、cohort 全体で既存の後続軸へ戻る。
        let evaluations = vec![
            evaluation("1m", 3, &[("3m", 1)]),
            evaluation("9p", 3, &[("3p", 4), ("6p", 4)]),
        ];
        let metrics = vec![
            three_shanten_metrics(Some(200)),
            three_shanten_metrics(None),
        ];
        let resolved = resolve_three_shanten_progress_self_tsumo_value_axis(&evaluations, &metrics);

        assert!(
            resolved
                .iter()
                .all(|metric| metric.progress_self_tsumo_value.is_none())
        );
        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &[],
                &[],
                &[],
                &metrics,
            ),
            Some(1)
        );
        assert_eq!(
            compare_discard_selection_candidate_views(
                &three_shanten_candidate(&evaluations[1], resolved[1].progress_self_tsumo_value),
                &three_shanten_candidate(&evaluations[0], resolved[0].progress_self_tsumo_value),
            )
            .reason,
            DiscardComparisonReason::AcceptanceRemaining
        );
    }

    #[test]
    fn the_three_shanten_axis_does_not_apply_to_other_shanten() {
        for shanten in [0, 1, 2, 4] {
            let evaluations = vec![
                evaluation("1m", shanten, &[("3m", 1)]),
                evaluation("9p", shanten, &[("3p", 4), ("6p", 4)]),
            ];
            let metrics = vec![
                three_shanten_metrics(Some(200)),
                three_shanten_metrics(Some(100)),
            ];
            let resolved =
                resolve_three_shanten_progress_self_tsumo_value_axis(&evaluations, &metrics);
            let comparison = compare_discard_selection_candidate_views(
                &three_shanten_candidate(&evaluations[1], resolved[1].progress_self_tsumo_value),
                &three_shanten_candidate(&evaluations[0], resolved[0].progress_self_tsumo_value),
            );

            assert!(comparison.candidate_is_better, "shanten={shanten}");
            assert_eq!(
                comparison.reason,
                DiscardComparisonReason::AcceptanceRemaining,
                "shanten={shanten}"
            );
        }
    }

    #[test]
    fn three_shanten_progress_compares_isolated_honor_and_number_before_isolated_honor_priority() {
        let isolated = |name: &str, shanten| {
            let mut value = evaluation(name, shanten, &[("6p", 3)]);
            value.discards_isolated_tile = true;
            value
        };
        let evaluations = [isolated("C", 3), isolated("1m", 3), isolated("P", 3)];
        assert_eq!(forward_target_mask(&evaluations), vec![true; 3]);

        // 値が確定すれば孤立数牌切りを選べる。同値なら従来どおり字牌切り。
        // 数牌側が unknown でも、従来の字牌 cohort 内の確定値比較を失わない。
        for (values, expected, reversed_expected) in [
            ([Some(10), Some(30), Some(20)], 1, 1),
            ([Some(30), Some(30), Some(20)], 0, 2),
            ([Some(10), None, Some(20)], 2, 0),
            ([Some(10), Some(30), None], 0, 0),
        ] {
            let metrics = values.map(three_shanten_metrics);
            assert_eq!(
                best_discard_selection_index_with_three_shanten_metrics(
                    &evaluations,
                    &[],
                    &[],
                    &[],
                    &metrics,
                ),
                Some(expected),
            );
            // 同一の候補を逆順に渡しても既知/unknownの混在で順位が循環しない。
            let reversed = [
                evaluations[2].clone(),
                evaluations[1].clone(),
                evaluations[0].clone(),
            ];
            let reversed_metrics = [metrics[2], metrics[1], metrics[0]];
            // 最後のケースでは字牌同士が完全同値なので StableOrder に従う。
            assert_eq!(
                best_discard_selection_index_with_three_shanten_metrics(
                    &reversed,
                    &[],
                    &[],
                    &[],
                    &reversed_metrics,
                ),
                Some(reversed_expected),
            );
        }

        // 二・四向聴の先行軸・前方評価対象は変更しない。
        for shanten in [2, 4] {
            let evaluations = [isolated("C", shanten), isolated("1m", shanten)];
            assert_eq!(forward_target_mask(&evaluations), vec![true, false]);
            assert_eq!(
                best_discard_selection_index_with_two_shanten_metrics(
                    &evaluations,
                    &[],
                    &[],
                    &[two_shanten_metrics(Some(1)), two_shanten_metrics(Some(100))],
                ),
                Some(0),
            );
        }
    }

    #[test]
    fn the_three_shanten_axis_does_not_cross_pre_acceptance_cohorts() {
        // 孤立牌を切る候補は pre-acceptance で優先済み。別 cohort の高い値で逆転しない。
        let mut isolated = evaluation("1m", 3, &[("3m", 1)]);
        isolated.discards_isolated_tile = true;
        let connected = evaluation("9p", 3, &[("3p", 4), ("6p", 4)]);
        let evaluations = vec![isolated, connected];
        let metrics = vec![
            three_shanten_metrics(Some(1)),
            three_shanten_metrics(Some(999_999)),
        ];

        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &[],
                &[],
                &[],
                &metrics,
            ),
            Some(0)
        );
    }

    #[test]
    fn the_three_shanten_axis_comes_before_the_prospective_value_axis() {
        // 3向聴の Progress 値で決着する cohort では、打点込みの後続軸まで進まない。
        let evaluations = vec![
            evaluation("1m", 3, &[("3m", 4)]),
            evaluation("9p", 3, &[("3p", 4)]),
        ];
        let forward_metrics = vec![
            ForwardMetrics {
                tenpai_wait: None,
                next_acceptance: metric(1, 1),
                prospective_value: Some(100),
                expected_self_tsumo_value: None,
            },
            ForwardMetrics {
                tenpai_wait: None,
                next_acceptance: metric(3, 1),
                prospective_value: Some(900),
                expected_self_tsumo_value: None,
            },
        ];
        let metrics = vec![
            three_shanten_metrics(Some(200)),
            three_shanten_metrics(Some(100)),
        ];

        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &forward_metrics,
                &[],
                &[],
                &metrics,
            ),
            Some(0)
        );
        // 軸を渡さない場合は既存の後続軸だけで決まる。
        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &forward_metrics,
                &[],
                &[],
                &[],
            ),
            Some(1)
        );
    }

    #[test]
    fn the_two_shanten_axis_does_not_cross_pre_acceptance_cohorts() {
        // 孤立牌を切る候補は pre-acceptance で優先済み。別 cohort の高い EV で逆転しない。
        let mut isolated = evaluation("1m", 2, &[("3m", 1)]);
        isolated.discards_isolated_tile = true;
        let connected = evaluation("9p", 2, &[("3p", 4), ("6p", 4)]);
        let evaluations = vec![isolated, connected];
        let metrics = vec![
            two_shanten_metrics(Some(1)),
            two_shanten_metrics(Some(999_999)),
        ];

        assert_eq!(
            best_discard_selection_index_with_two_shanten_metrics(&evaluations, &[], &[], &metrics,),
            Some(0)
        );
        let resolved = resolve_two_shanten_expected_self_tsumo_value_axis(&evaluations, &metrics);
        assert_eq!(
            compare_discard_selection_candidate_views(
                &two_shanten_candidate(&evaluations[0], resolved[0].expected_self_tsumo_value),
                &two_shanten_candidate(&evaluations[1], resolved[1].expected_self_tsumo_value),
            )
            .reason,
            DiscardComparisonReason::IsolatedTile
        );
    }

    fn tied_iishanten_pair() -> (Vec<DiscardEvaluation>, Vec<ForwardMetrics>) {
        (
            vec![
                evaluation("4m", 1, &[("3p", 4), ("6p", 4)]),
                evaluation("6s", 1, &[("2s", 4), ("5s", 4)]),
            ],
            vec![self_tsumo_metrics(metric(46, 22), Some(300), Some(100)); 2],
        )
    }

    fn fallback_of(values: &[Option<u64>]) -> Vec<IishantenStableOrderFallbackMetrics> {
        values
            .iter()
            .map(|&value| IishantenStableOrderFallbackMetrics {
                until_ryukyoku_expected_self_tsumo_value: value,
            })
            .collect()
    }

    fn selected_with_fallback(
        evaluations: &[DiscardEvaluation],
        metrics: &[ForwardMetrics],
        fallback: &[IishantenStableOrderFallbackMetrics],
    ) -> Option<usize> {
        best_discard_selection_index_with_stable_order_fallback(
            evaluations,
            metrics,
            &[],
            &[],
            &[],
            fallback,
        )
    }

    fn cohort_of(evaluations: &[DiscardEvaluation], metrics: &[ForwardMetrics]) -> Vec<usize> {
        iishanten_stable_order_fallback_cohort(evaluations, metrics, &[], &[], &[])
    }

    // 選択と同じ比較入力で、選ばれた候補から見た各候補の比較理由。診断と同じ組み立て。
    fn reasons_with_fallback(
        evaluations: &[DiscardEvaluation],
        metrics: &[ForwardMetrics],
        fallback: &[IishantenStableOrderFallbackMetrics],
    ) -> Vec<DiscardComparisonReason> {
        let views = evaluation_views(evaluations);
        let mut candidates = resolved_selection_candidate_views(&views, metrics, &[], &[], &[]);
        let selected = select_with_iishanten_stable_order_fallback(&mut candidates, fallback)
            .expect("selected");
        (0..candidates.len())
            .map(|index| {
                compare_discard_selection_candidate_views(&candidates[selected], &candidates[index])
                    .reason
            })
            .collect()
    }

    #[test]
    fn the_comparator_falls_to_the_stable_order_only_through_a_full_tie() {
        let (evaluations, metrics) = tied_iishanten_pair();
        let views = evaluation_views(&evaluations);
        let candidates = resolved_selection_candidate_views(&views, &metrics, &[], &[], &[]);

        assert_eq!(
            compare_discard_selection_candidate_views_before_stable_order(
                &candidates[1],
                &candidates[0],
            ),
            None
        );
        assert_eq!(
            compare_discard_selection_candidate_views(&candidates[1], &candidates[0]),
            DiscardComparison::STABLE_ORDER
        );
        assert_eq!(
            compare_discard_selection_candidates(
                &candidates_of(&evaluations, &metrics)[1],
                &candidates_of(&evaluations, &metrics)[0],
            ),
            DiscardComparison::STABLE_ORDER
        );
    }

    #[test]
    fn final_stable_order_ties_are_not_inferred_from_the_provisional_h12_winner() {
        // 通常形以外の一向聴は IishantenShape 軸を適用しない。暫定 winner に対する同値が
        // 最終 winner に対する同値になるとは限らない。
        let mut a = evaluation("1m", 1, &[("3p", 3), ("6p", 3)]);
        a.shanten_after_discard = EffectiveShanten::Concealed(Shanten {
            standard: 2,
            chiitoitsu: 1,
            kokushi: 127,
        });
        a.acceptance_after_discard.current = a.shanten_after_discard;
        let mut b = evaluation("2m", 1, &[("3p", 3), ("6p", 3)]);
        b.standard_iishanten_shape_after_discard = IishantenShape::Complete;
        let mut c = evaluation("3m", 1, &[("3p", 3), ("6p", 3)]);
        c.standard_iishanten_shape_after_discard = IishantenShape::Weak;
        let mut d = b.clone();
        d.discard = tile("4m");
        let evaluations = [a, b, c, d];
        let mut metrics = [self_tsumo_metrics(metric(46, 22), Some(300), Some(100)); 4];
        let fallback = fallback_of(&[Some(10), Some(20), Some(20), Some(20)]);
        assert_eq!(cohort_of(&evaluations, &metrics), vec![0, 1, 2, 3]);
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback)[2],
            DiscardComparisonReason::IishantenShape
        );
        assert_eq!(
            best_discard_selection_with_stable_order_ties(
                &evaluations,
                &metrics,
                &[],
                &[],
                &[],
                &fallback
            ),
            (Some(1), vec![1, 3])
        );
        // h12 が未確定なら、既存の攻撃比較が同値でも safety tie-break は行わない。
        metrics[3].expected_self_tsumo_value = None;
        assert_eq!(
            best_discard_selection_with_stable_order_ties(
                &evaluations,
                &metrics,
                &[],
                &[],
                &[],
                &fallback
            )
            .1,
            Vec::<usize>::new()
        );
        metrics[3].expected_self_tsumo_value = Some(100);
        // cohort の h18 が1件でも未確定なら既存 fallback 自体が無効になる。
        let fallback = fallback_of(&[Some(10), Some(20), None, Some(20)]);
        assert_eq!(
            best_discard_selection_with_stable_order_ties(
                &evaluations,
                &metrics,
                &[],
                &[],
                &[],
                &fallback
            ),
            (Some(0), Vec::new())
        );
    }

    #[test]
    fn a_full_h12_tie_is_decided_by_the_until_ryukyoku_fallback() {
        let (evaluations, metrics) = tied_iishanten_pair();
        let fallback = fallback_of(&[Some(10), Some(20)]);

        assert_eq!(cohort_of(&evaluations, &metrics), vec![0, 1]);
        assert_eq!(selected_with_fallback(&evaluations, &metrics, &[]), Some(0));
        assert_eq!(
            best_discard_selection_index_with_three_shanten_metrics(
                &evaluations,
                &metrics,
                &[],
                &[],
                &[]
            ),
            Some(0)
        );
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(1)
        );
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback)[0],
            DiscardComparisonReason::UntilRyukyokuExpectedSelfTsumoValue
        );
    }

    #[test]
    fn a_decided_h12_axis_never_consults_the_fallback() {
        // h12 の既存軸のどれかで 4m が勝つ組では、6s に大きい fallback 値を渡しても cohort が
        // できず、winner も比較理由も変わらない。
        type Tweak = fn(&mut Vec<DiscardEvaluation>, &mut Vec<ForwardMetrics>);
        let cases: [(&str, Tweak, DiscardComparisonReason); 10] = [
            (
                "ExpectedSelfTsumoValue",
                |_, metrics| metrics[1].expected_self_tsumo_value = Some(99),
                DiscardComparisonReason::ExpectedSelfTsumoValue,
            ),
            (
                "WeightedProspectiveValue",
                |_, metrics| metrics[1].prospective_value = Some(299),
                DiscardComparisonReason::WeightedProspectiveValue,
            ),
            (
                "WeightedTenpaiWaitRemaining",
                |_, metrics| metrics[1].tenpai_wait = metric(45, 22),
                DiscardComparisonReason::WeightedTenpaiWaitRemaining,
            ),
            (
                "WeightedTenpaiWaitTypeCount",
                |_, metrics| metrics[1].tenpai_wait = metric(46, 21),
                DiscardComparisonReason::WeightedTenpaiWaitTypeCount,
            ),
            (
                "AcceptanceRemaining",
                |evaluations, _| {
                    evaluations[1] = evaluation("6s", 1, &[("2s", 4), ("5s", 3)]);
                },
                DiscardComparisonReason::AcceptanceRemaining,
            ),
            (
                "AcceptanceTypeCount",
                |evaluations, _| {
                    evaluations[1] = evaluation("6s", 1, &[("5s", 8)]);
                },
                DiscardComparisonReason::AcceptanceTypeCount,
            ),
            (
                "ShapePenalty",
                |evaluations, _| evaluations[1].shape_penalty = 1,
                DiscardComparisonReason::ShapePenalty,
            ),
            (
                "Dora",
                |evaluations, _| evaluations[1].discarded_dora_count = 1,
                DiscardComparisonReason::Dora,
            ),
            (
                "ValueHonor",
                |evaluations, _| {
                    evaluations[1].discarded_value_honor = crate::ValueHonorKind::Single
                },
                DiscardComparisonReason::ValueHonor,
            ),
            (
                "RedFive",
                |evaluations, _| evaluations[1].discards_red_five = true,
                DiscardComparisonReason::RedFive,
            ),
        ];

        for (name, tweak, reason) in cases {
            let (mut evaluations, mut metrics) = tied_iishanten_pair();
            tweak(&mut evaluations, &mut metrics);
            let fallback = fallback_of(&[Some(10), Some(u64::MAX)]);

            assert!(cohort_of(&evaluations, &metrics).is_empty(), "{name}");
            assert_eq!(
                selected_with_fallback(&evaluations, &metrics, &fallback),
                Some(0),
                "{name}"
            );
            assert_eq!(
                reasons_with_fallback(&evaluations, &metrics, &fallback)[1],
                reason,
                "{name}"
            );

            // 負ける候補を先に並べても h12 の winner のまま。
            evaluations.reverse();
            metrics.reverse();
            let reversed_fallback = fallback_of(&[Some(u64::MAX), Some(10)]);
            assert!(cohort_of(&evaluations, &metrics).is_empty(), "{name}");
            assert_eq!(
                selected_with_fallback(&evaluations, &metrics, &reversed_fallback),
                Some(1),
                "{name}"
            );
        }
    }

    #[test]
    fn a_winner_without_a_full_tie_partner_does_not_trigger_the_fallback() {
        // 6s と 9p は互いに完全同値だが、winner の 4m とは h12 EV で決着している。
        let (mut evaluations, mut metrics) = tied_iishanten_pair();
        evaluations.push(evaluation("9p", 1, &[("7p", 4), ("8p", 4)]));
        metrics[0].expected_self_tsumo_value = Some(101);
        metrics.push(metrics[1]);
        let fallback = fallback_of(&[Some(10), Some(20), Some(30)]);

        assert!(cohort_of(&evaluations, &metrics).is_empty());
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(0)
        );
    }

    #[test]
    fn the_fallback_does_not_apply_to_other_shanten() {
        for shanten in [0, 2, 3] {
            let evaluations = vec![
                evaluation("4m", shanten, &[("3p", 4), ("6p", 4)]),
                evaluation("6s", shanten, &[("2s", 4), ("5s", 4)]),
            ];
            let metrics = vec![ForwardMetrics::default(); 2];
            let fallback = fallback_of(&[Some(10), Some(20)]);

            assert!(cohort_of(&evaluations, &metrics).is_empty(), "{shanten}");
            assert_eq!(
                selected_with_fallback(&evaluations, &metrics, &fallback),
                Some(0),
                "{shanten}"
            );
            assert_eq!(
                reasons_with_fallback(&evaluations, &metrics, &fallback)[1],
                DiscardComparisonReason::StableOrder,
                "{shanten}"
            );
        }
    }

    #[test]
    fn an_until_ryukyoku_tie_keeps_the_stable_order() {
        let (evaluations, metrics) = tied_iishanten_pair();
        let fallback = fallback_of(&[Some(20), Some(20)]);
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(0)
        );
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback)[1],
            DiscardComparisonReason::StableOrder
        );

        // 最大値が複数なら、その中の先に現れた候補を StableOrder で選ぶ。
        let (mut evaluations, mut metrics) = tied_iishanten_pair();
        evaluations.push(evaluation("9p", 1, &[("7p", 4), ("8p", 4)]));
        metrics.push(metrics[0]);
        let fallback = fallback_of(&[Some(10), Some(20), Some(20)]);
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(1)
        );
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback),
            vec![
                DiscardComparisonReason::UntilRyukyokuExpectedSelfTsumoValue,
                DiscardComparisonReason::StableOrder,
                DiscardComparisonReason::StableOrder,
            ]
        );
    }

    #[test]
    fn an_unknown_until_ryukyoku_value_disables_the_fallback_for_the_whole_cohort() {
        let (mut evaluations, mut metrics) = tied_iishanten_pair();
        evaluations.push(evaluation("9p", 1, &[("7p", 4), ("8p", 4)]));
        metrics.push(metrics[0]);
        let fallback = fallback_of(&[Some(10), Some(30), None]);

        assert_eq!(cohort_of(&evaluations, &metrics), vec![0, 1, 2]);
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(0)
        );
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback),
            vec![DiscardComparisonReason::StableOrder; 3]
        );
    }

    #[test]
    fn a_fallback_value_outside_the_cohort_is_ignored() {
        // cohort 外の候補に値があっても比較へ渡さない。
        let (mut evaluations, mut metrics) = tied_iishanten_pair();
        evaluations.push(evaluation("9p", 1, &[("7p", 4), ("8p", 4)]));
        metrics.push(ForwardMetrics {
            expected_self_tsumo_value: Some(99),
            ..metrics[0]
        });
        let fallback = fallback_of(&[Some(10), Some(20), Some(u64::MAX)]);

        assert_eq!(cohort_of(&evaluations, &metrics), vec![0, 1]);
        assert_eq!(
            selected_with_fallback(&evaluations, &metrics, &fallback),
            Some(1)
        );
        assert_eq!(
            reasons_with_fallback(&evaluations, &metrics, &fallback)[2],
            DiscardComparisonReason::ExpectedSelfTsumoValue
        );
    }

    #[test]
    fn the_fallback_cohort_and_winner_are_stable_under_permutation() {
        let base_evaluations = [
            evaluation("4m", 1, &[("3p", 4), ("6p", 4)]),
            evaluation("6s", 1, &[("2s", 4), ("5s", 4)]),
            evaluation("9p", 1, &[("7p", 4), ("8p", 4)]),
            evaluation("1m", 1, &[("2m", 4), ("3m", 4)]),
        ];
        let tied = self_tsumo_metrics(metric(46, 22), Some(300), Some(100));
        let base_metrics = [
            tied,
            tied,
            tied,
            self_tsumo_metrics(metric(46, 22), Some(300), Some(99)),
        ];
        let base_fallback = fallback_of(&[Some(10), Some(30), Some(20), Some(u64::MAX)]);

        let mut order = [0, 1, 2, 3];
        let mut permutations = Vec::new();
        permute(&mut order, 0, &mut permutations);
        assert_eq!(permutations.len(), 24);
        for order in permutations {
            let evaluations: Vec<_> = order
                .iter()
                .map(|&index| base_evaluations[index].clone())
                .collect();
            let metrics: Vec<_> = order.iter().map(|&index| base_metrics[index]).collect();
            let fallback: Vec<_> = order.iter().map(|&index| base_fallback[index]).collect();

            let mut cohort: Vec<_> = cohort_of(&evaluations, &metrics)
                .into_iter()
                .map(|index| evaluations[index].discard)
                .collect();
            cohort.sort();
            let mut expected = vec![tile("4m"), tile("6s"), tile("9p")];
            expected.sort();
            assert_eq!(cohort, expected, "{order:?}");

            let selected =
                selected_with_fallback(&evaluations, &metrics, &fallback).expect("selected");
            assert_eq!(evaluations[selected].discard, tile("6s"), "{order:?}");
        }
    }

    fn permute(order: &mut [usize; 4], start: usize, out: &mut Vec<[usize; 4]>) {
        if start == order.len() {
            out.push(*order);
            return;
        }
        for index in start..order.len() {
            order.swap(start, index);
            permute(order, start + 1, out);
            order.swap(start, index);
        }
    }
}
