use crate::action::{LegalAction, preferred_dahai_action_for_type};
use crate::combined_defense::{is_safe_against_all_threats, threat_defense_targets};
use crate::context::GameContext;
use crate::defense::{RonRiskEvidence, suji_safety_rank_for, wall_rank};
use crate::discard_selection::{
    LegalDiscardEvaluations, concealed_tiles_after_discard,
    push_pull_iishanten_expected_self_tsumo_value, select_best_normal_discard_evaluation,
    selected_discard_tenpai_wait_availability, selected_iishanten_forward_metrics_from_context,
};
use crate::iishanten_reach_ron_risk::IishantenReachRonRisk;
use crate::offense_value::{TenpaiOffenseValue, evaluate_tenpai_offense_value};
use crate::open_hand_threat::{
    OpenHandThreatAssessment, classify_open_hand_threats, has_actionable_open_hand_threat,
    has_only_caution_open_hand_threats,
};
use crate::threat::{
    PlayerThreatFacts, fixed_meld_value_facts, has_reached_dealer,
    player_threat_facts_from_context, reached_opponent_count,
};
use bot_logic::{
    DiscardEvaluation, ForwardMetrics, IishantenShape, PermanentFuriten, SELF_TSUMO_VALUE_SCALE,
    TenpaiWaitAvailability, TileCounts, TileType, count_dora,
};

const LOG_TARGET: &str = "bot_core::push_pull";

/// 押し引きの判断結果を表すモード。
///
/// `NodocchiAgent` は `Hora` / `Ryukyoku` を確認したあと、このモードに応じて
/// action の優先順位を切り替える。
///
/// - `Push`: Reach → 通常打牌 → 防御 fallback
/// - `Neutral`: 通常打牌 → 防御 fallback(Reach は抑制)
/// - `Fold`: 防御 fallback → 通常打牌(Reach は抑制)
///
/// 現在の暫定 policy ([`decide_push_pull`]) は `Neutral` を返さない。明確な threat が無ければ
/// `Push`、明確な threat があれば強いテンパイと攻撃価値を確認できた一向聴だけ `Push` で、
/// それ以外は `Fold` になる。一向聴では Reach できず `Push` と `Neutral` の action 順序に
/// 実質的な違いが無いため、一向聴の判定も `Push` / `Fold` の二値にしている。`Neutral` は
/// `NodocchiAgent` の action 順序としては残してあり、攻撃価値と safety を同時に比較する本当の
/// 中間モードを実装するときに使う。
///
/// これは暫定 heuristic であり、以下はまだ考慮していない。
///
/// - 待ち形(両面・カンチャン・単騎など)
/// - 相手ごとの放銃率
/// - 点棒状況
/// - 局・順位条件
///
/// 正確な打点は [`PushPullOffenseState::tenpai_offense_value_after_discard`] として持ち、
/// threat ありの非フリテンテンパイでだけ判定へ反映する。一向聴では
/// [`PushPullOffenseState::iishanten_push_pull_expected_self_tsumo_value`] だけを判定へ反映する。
/// 打牌後の受け入れ・一向聴形・簡易打点 proxy は `PushPullInputs` とログに保持するが、
/// 現在の判定には使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushPullMode {
    Push,
    Neutral,
    Fold,
}

/// 攻撃を継続した場合の最善候補の評価値。
///
/// 現在の手牌から既存の通常打牌選択を行った場合の、最善候補の評価値を保持する。
/// 新しい向聴数計算や受け入れ計算・一向聴形分類は行わず、既存の `DiscardEvaluation` から取得する。
///
/// 打点関連フィールドは、打牌後の自分の手牌全体 (concealed hand + 確認できている fixed meld) から
/// 求める簡易 proxy であり、正確な翻数・打点ではない。fixed meld は Ankan を含む全 fixed meld が
/// 対象で、`player_id` が不明で自分の fixed meld を特定できない場合は推測せず数えない。一般役・
/// 符・点数計算はまだ含めない。向聴数・受け入れは fixed meld を考慮した `DiscardEvaluation` の値を
/// そのまま受け取る。
///
/// `decide_push_pull()` が現在参照するのは `min_shanten_after_discard` /
/// `tenpai_wait_after_discard` / `tenpai_offense_value_after_discard` と、1向聴の
/// `iishanten_push_pull_expected_self_tsumo_value` だけで、受け入れ・一向聴形・簡易打点
/// proxy と通常打牌選択の前方集計値は診断・ログ用に保持する。簡易打点 proxy は exact 打点とは別物で、
/// 解析材料として残している。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushPullOffenseState {
    pub min_shanten_after_discard: i8,
    pub acceptance_total_remaining: u8,
    pub acceptance_type_count: usize,
    pub standard_iishanten_shape_after_discard: IishantenShape,

    /// 打牌後にテンパイになる場合の待ちと恒常フリテンの事実。テンパイにならない打牌や、
    /// 待ちを構築できない場合は `None`。
    pub tenpai_wait_after_discard: Option<PushPullTenpaiWaitFacts>,

    /// 打牌後テンパイを攻撃継続した場合の攻撃モードと確定打点。
    ///
    /// 評価するのは「打牌後がテンパイで、恒常フリテンでない」場合だけで、それ以外は `None` に
    /// なる。exact 打点を使う policy がその条件に限られるため、使わない局面では点数計算その
    /// ものを行わない。相手の threat には依存しない。
    ///
    /// 評価した結果として打点を確定できなかった場合は `Some` のまま
    /// [`OffenseValue::Unknown`](crate::offense_value::OffenseValue::Unknown) になる。
    /// 「評価していない」と「評価したが確定しない」は区別する。
    pub tenpai_offense_value_after_discard: Option<TenpaiOffenseValue>,

    /// 打牌後の自分の手牌全体 (concealed hand + 確認できている fixed meld) のドラの総数。
    /// 表示牌ドラと赤ドラを含む。同じ牌を示す表示牌が複数あれば重複分も数え、赤5が表示牌ドラでも
    /// あれば両方数える。Kan は物理牌4枚をそのまま数える。
    pub dora_count_after_discard: u8,
    /// 打牌後の自分の手牌全体 (concealed hand + 確認できている fixed meld) の赤ドラ(赤5)の枚数。
    /// `dora_count_after_discard` の内数であり、合計 proxy へ別途加算しない。
    pub red_dora_count_after_discard: u8,
    /// 打牌後の自分の手牌全体で確認できる役牌の翻 proxy。concealed hand の役牌刻子・槓子候補と、
    /// 自分の fixed meld の確定役牌翻の合計。
    /// 三元牌は1、場風・自風は各1、連風牌(場風かつ自風)は2。concealed hand 側は同じ牌が4枚あっても
    /// 刻子・槓子候補1組として一度だけ数える。Chi は字牌を含まないため役牌翻を持たない。
    /// 場風・自風が不明な風牌は数えない(三元牌は風情報が無くても数える)。
    pub value_honor_han_proxy_after_discard: u8,

    /// 打牌後が1向聴の場合に、通常打牌選択が使った前方集計値。1向聴でなければ `None`。
    ///
    /// 通常打牌選択が持っている値をそのまま転記するだけで、押し引き側で2手先探索も打点集計も
    /// 行わない。値は configured horizon ([`GameContext::self_tsumo_horizon`]) の尺度で、押し引き
    /// の判定には使わない診断・ログ用の観測値。判定が使うのは
    /// [`Self::iishanten_push_pull_expected_self_tsumo_value`]。
    ///
    /// [`ForwardMetrics::tenpai_wait`] は将来テンパイの待ちを1手目の残枚数で重み付けした
    /// 合計、[`ForwardMetrics::prospective_value`] はその枝を確定打点で重み付けした合計。
    /// 打点を確定できない枝がある場合と、集計対象の枝が1つも無い場合は打点込みの値が `None`
    /// になる。確定しない打点を 0 点として扱わない。
    pub iishanten_forward_metrics: Option<ForwardMetrics>,

    /// 1向聴 Push/Fold の固定 threshold と比較する ExpectedSelfTsumoValue
    /// [[`SELF_TSUMO_VALUE_SCALE`]]。
    ///
    /// 選んだ打牌は configured horizon の通常打牌選択で決まるが、その打牌を固定 threshold と
    /// 比較する値は [`bot_logic::SelfTsumoHorizon::UNTIL_RYUKYOKU`] で選択候補1件だけ評価し直した
    /// もの ([`push_pull_iishanten_expected_self_tsumo_value`])。configured horizon を変えても同じ
    /// 候補なら同じ値になる。
    ///
    /// 評価するのは打牌後が1向聴で他家リーチ1人だけまたは actionable OpenHandThreat 単独の threat が
    /// ある (Push/Fold がこの値を使う) 局面だけで、それ以外と値を確定できない場合は `None`。
    /// Combined threat と他家リーチ2人以上の一向聴は攻撃価値によらず降りるので評価しない。
    pub iishanten_push_pull_expected_self_tsumo_value: Option<u64>,
}

impl PushPullOffenseState {
    /// 簡易打点 proxy。ドラ総数と役牌翻 proxy の合計で、正確な翻数・打点ではない。
    /// 赤ドラ数は `dora_count_after_discard` に既に含まれるため別途加算しない。
    pub fn simple_value_proxy_after_discard(&self) -> u8 {
        self.dora_count_after_discard
            .saturating_add(self.value_honor_han_proxy_after_discard)
    }

    /// 攻撃継続時の確定打点の残枚数加重合計 [点]。
    ///
    /// 打点を評価していない場合と、評価しても確定しなかった場合はどちらも `None`。既存
    /// [`OffenseValue::Known`](crate::offense_value::OffenseValue::Known) の値をそのまま読み、
    /// 押し引き側で集計し直さない。
    pub fn tenpai_offense_weighted_total(&self) -> Option<u64> {
        self.tenpai_offense_value_after_discard?
            .value
            .weighted_total()
    }

    /// 通常打牌選択が使った1向聴の ExpectedSelfTsumoValue [[`SELF_TSUMO_VALUE_SCALE`]]。
    ///
    /// configured horizon の尺度の観測値で、押し引きの threshold とは比較しない。
    pub fn iishanten_selection_expected_self_tsumo_value(&self) -> Option<u64> {
        self.iishanten_forward_metrics?.expected_self_tsumo_value
    }

    /// 1向聴 Push/Fold の threshold と比較する `UNTIL_RYUKYOKU` の ExpectedSelfTsumoValue
    /// [[`SELF_TSUMO_VALUE_SCALE`]]。
    pub fn iishanten_push_pull_expected_self_tsumo_value(&self) -> Option<u64> {
        self.iishanten_push_pull_expected_self_tsumo_value
    }

    /// 明確な threat に対して押すために要求する打牌後テンパイの条件。
    ///
    /// 打牌後がテンパイにならない場合と、恒常フリテンを判定できない場合は `None` になり、
    /// 強いテンパイと推測しない。
    ///
    /// - 非フリテン + 攻撃打点を確定できた: [`StrongTenpaiRequirement::WeightedTotal`]。
    ///   要求する残枚数加重合計は [`tenpai_push_weighted_total_min`] が決める。
    /// - 非フリテン + 攻撃打点を確定できない: 従来どおり [`STRONG_TENPAI_MIN_REMAINING`] 枚
    /// - 恒常フリテン: ロンできずツモ依存になるため [`FURITEN_STRONG_TENPAI_MIN_REMAINING`] 枚
    ///
    /// 親リーチ判定は [`PushPullInputs::dealer_reacher`] が source of truth で、ここでは
    /// 受け取った値をそのまま使う。
    pub fn strong_tenpai_requirement(
        &self,
        dealer_reacher: bool,
    ) -> Option<StrongTenpaiRequirement> {
        match self.tenpai_wait_after_discard?.permanent_furiten {
            PermanentFuriten::No => Some(match self.tenpai_offense_weighted_total() {
                Some(_) => StrongTenpaiRequirement::WeightedTotal(tenpai_push_weighted_total_min(
                    dealer_reacher,
                )),
                None => StrongTenpaiRequirement::LiveWait(STRONG_TENPAI_MIN_REMAINING),
            }),
            PermanentFuriten::Yes => Some(StrongTenpaiRequirement::LiveWait(
                FURITEN_STRONG_TENPAI_MIN_REMAINING,
            )),
            PermanentFuriten::Unknown => None,
        }
    }
}

/// 明確な threat に対して押せる「強いテンパイ」に要求する条件。
///
/// 非フリテンで攻撃打点を確定できたかどうかで、要求する量そのものが変わる。どちらも inclusive。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrongTenpaiRequirement {
    /// 攻撃打点の残枚数加重合計 [点] の下限。待ち枚数と打点の両方を含む1つの値で判定する。
    WeightedTotal(u64),
    /// 待ち枚数の下限。攻撃打点を使えない場合の fallback。
    LiveWait(u8),
}

/// 明確な threat に対して exact 打点で押すために要求する残枚数加重合計 [点]。inclusive。
///
/// 他家リーチ者に親が含まれるかだけで決まる。自分が親かどうかでは変えない。`dealer_reacher` は
/// [`PushPullInputs::dealer_reacher`] が source of truth で、ここで親リーチを判定し直さない。
fn tenpai_push_weighted_total_min(dealer_reacher: bool) -> u64 {
    if dealer_reacher {
        DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN
    } else {
        TENPAI_PUSH_WEIGHTED_TOTAL_MIN
    }
}

/// 明確な threat に対して一向聴から押すために要求する ExpectedSelfTsumoValue
/// [[`SELF_TSUMO_VALUE_SCALE`]]。inclusive。
///
/// テンパイの [`tenpai_push_weighted_total_min`] とは別の数値系なので、残枚数加重合計とは
/// 比較しない。他家リーチ者に親が含まれれば親リーチの threshold、他家リーチがなく actionable
/// target がすべて `Caution` なら Caution-only の threshold、それ以外は基本 threshold になる。
/// `dealer_reacher` は [`PushPullInputs::dealer_reacher`]、Caution 判定は
/// [`PushPullInputs::has_only_caution_open_hand_threats`] が source of truth で、ここで判定し直さない。
///
/// 明確な threat がない場合と、[`iishanten_uses_expected_self_tsumo_value`] が `false` の局面
/// (Combined threat と他家リーチ2人以上) では `None`。これらの一向聴は攻撃価値によらず降りるので、
/// ExpectedSelfTsumoValue と比較する threshold を持たない。
///
/// 押し引き判定と debug log はどちらもこの関数だけで threshold を得る。
fn iishanten_push_expected_self_tsumo_min(inputs: &PushPullInputs) -> Option<u64> {
    let threat = threat_kind(inputs)?;
    if !iishanten_uses_expected_self_tsumo_value(threat, inputs.opponent_reach_count) {
        None
    } else if inputs.dealer_reacher {
        Some(DEALER_REACH_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN)
    } else if threat == ThreatKind::ActionableOpenHand
        && inputs.has_only_caution_open_hand_threats()
    {
        Some(CAUTION_ONLY_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN)
    } else {
        Some(IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN)
    }
}

/// 打牌後テンパイの待ちと恒常フリテンの scalar facts。
///
/// 既存の [`TenpaiWaitAvailability`] から転記するだけで、待ち・残枚数・恒常フリテンを押し引き
/// 側で計算し直さない。`PushPullInputs` の `Copy` を保つため、牌種の Vec は持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushPullTenpaiWaitFacts {
    /// ツモ和了できる牌の残枚数。既存受け入れそのもので、見え牌を反映済み。
    pub tsumo_remaining: u8,
    /// 実際に残っているツモ可能牌の種類数。
    pub tsumo_type_count: usize,
    /// 自分の河による恒常フリテンの状態。河を特定できなければ
    /// [`PermanentFuriten::Unknown`]。
    pub permanent_furiten: PermanentFuriten,
    /// 恒常フリテンの観点でロンできるか。判断できない場合は `None`。
    pub can_ron: Option<bool>,
}

impl PushPullTenpaiWaitFacts {
    /// 既存の待ち診断から押し引きが使う scalar facts だけを転記する。
    fn from_availability(availability: &TenpaiWaitAvailability) -> Self {
        Self {
            tsumo_remaining: availability.tsumo_remaining,
            tsumo_type_count: availability.tsumo_type_count,
            permanent_furiten: availability.permanent_furiten(),
            can_ron: availability.can_ron(),
        }
    }
}

/// 打牌後の自分の手牌全体の簡易打点 proxy の内訳。`PushPullOffenseState` の各フィールドへ転記する前段の計算値。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct OffenseValueProxyBreakdown {
    dora_count: u8,
    red_dora_count: u8,
    value_honor_han_proxy: u8,
}

impl OffenseValueProxyBreakdown {
    /// concealed hand 側と fixed meld 側の寄与を一度ずつだけ合計する。
    fn combined_with(self, other: Self) -> Self {
        Self {
            dora_count: self.dora_count.saturating_add(other.dora_count),
            red_dora_count: self.red_dora_count.saturating_add(other.red_dora_count),
            value_honor_han_proxy: self
                .value_honor_han_proxy
                .saturating_add(other.value_honor_han_proxy),
        }
    }
}

/// 打牌後の concealed hand 内で確認できる役牌刻子・槓子候補の翻 proxy。
///
/// 三元牌は常に1。風牌は `round_wind` / `seat_wind` と一致した分だけ数え、連風牌は2。
/// 風情報が不明な風牌は数えない。fixed meld 側の役牌翻はここでは扱わず、既存の
/// [`fixed_meld_value_facts`] から求める。
fn value_honor_triplet_han(
    tile: TileType,
    round_wind: Option<TileType>,
    seat_wind: Option<TileType>,
) -> u8 {
    let mut han = u8::from(tile.is_dragon());
    if tile.is_wind() {
        han += u8::from(round_wind == Some(tile));
        han += u8::from(seat_wind == Some(tile));
    }
    han
}

/// 補正済み評価と `GameContext` から、打牌後の自分の手牌全体の簡易打点 proxy の内訳を一度だけ計算する。
///
/// 打牌後の concealed hand の寄与と、自分の fixed meld の寄与を一度ずつだけ合計する。fixed meld は
/// `concealed_tiles_after_discard` の牌集合に含まれないため、`visible_tiles` などから数え直して
/// 二重計上しない。
fn offense_value_proxy_after_discard(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
) -> OffenseValueProxyBreakdown {
    concealed_value_proxy_after_discard(context, evaluation)
        .combined_with(own_fixed_meld_value_proxy(context))
}

/// 自分の fixed meld の簡易打点 proxy の内訳。
///
/// ドラ・赤ドラ・役牌の判定は既存 [`fixed_meld_value_facts`] に一本化し、押し引き側で `MeldKind` や
/// 場風・自風を判定し直さない。Ankan は公開副露ではないが自分の手牌価値の一部なので、相手の
/// OpenHandThreat の `fixed_meld_visible_han_proxy` と同じく全 fixed meld を対象にする。
///
/// `player_id` が不明で自分の fixed meld を特定できない場合は、player 0 を自分と仮定するような補完を
/// せず、確認できない fixed meld の打点を加算しない。
fn own_fixed_meld_value_proxy(context: &GameContext) -> OffenseValueProxyBreakdown {
    let Some(melds) = context.own_melds() else {
        return OffenseValueProxyBreakdown::default();
    };

    let facts = fixed_meld_value_facts(
        melds,
        context.dora_indicators(),
        context.round_wind(),
        context.seat_wind(),
    );

    OffenseValueProxyBreakdown {
        dora_count: facts.dora_count,
        red_dora_count: facts.red_dora_count,
        value_honor_han_proxy: u8::try_from(facts.value_honor_melds.confirmed_han())
            .unwrap_or(u8::MAX),
    }
}

/// 補正済み評価と `GameContext` から、打牌後の concealed hand の簡易打点 proxy の内訳を計算する。
///
/// 実際に切られる物理牌カテゴリ(赤5・通常5)と一致するよう、`concealed_tiles_after_discard` で
/// 物理牌を1枚除いた打牌後の concealed hand へ処理を一元化する。ドラ総数・赤ドラ数・役牌翻 proxy を同じ牌集合から求める。
///
/// 通常の `NodocchiAgent` 経路では補正済み評価と合法 action の物理牌情報が一致する不変条件があるため、
/// 一致する物理牌は必ず見つかる。それでも見つからない場合は panic せず、契約違反を `debug_assert` で
/// 検出しつつ release ではデフォルト値(計算不能)を返す。
fn concealed_value_proxy_after_discard(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
) -> OffenseValueProxyBreakdown {
    let Some(tiles) = concealed_tiles_after_discard(context, evaluation) else {
        debug_assert!(
            false,
            "打牌後の concealed hand を構築できない: 補正済み評価と一致する物理牌が手牌・ツモ牌に存在しない"
        );
        return OffenseValueProxyBreakdown::default();
    };

    let dora_indicators = context.dora_indicators();
    let mut dora_count = 0u8;
    let mut red_dora_count = 0u8;
    for &tile in &tiles {
        dora_count = dora_count.saturating_add(count_dora(tile, dora_indicators));
        if tile.is_red() {
            red_dora_count = red_dora_count.saturating_add(1);
        }
    }

    let counts = TileCounts::from_tiles(tiles.iter().copied());
    let round_wind = context.round_wind();
    let seat_wind = context.seat_wind();
    let mut value_honor_han_proxy = 0u8;
    for tile in TileType::all() {
        if counts.count(tile) >= 3 {
            value_honor_han_proxy = value_honor_han_proxy
                .saturating_add(value_honor_triplet_han(tile, round_wind, seat_wind));
        }
    }

    OffenseValueProxyBreakdown {
        dora_count,
        red_dora_count,
        value_honor_han_proxy,
    }
}

/// 押し引き判定に使用する入力データ。
///
/// - `opponent_reach_count`: 自分を除くリーチ者数。
/// - `dealer_reacher`: 他家リーチ者に親が含まれるか。親情報がない場合は false。
/// - `self_dealer`: 自分が親か。`player_id` または `oya` が不明なら false。
/// - `offense`: 攻撃評価を構築できない場合と、通常打牌選択より前に Fold が確定して攻撃評価を
///   構築しなかった場合は `None`。
/// - `player_threats`: 全4席分の軽量な脅威 facts。
/// - `open_hand_threats`: `player_threats` から導出した全4席分の OpenHandThreat classification。
/// - `selected_normal_discard_hard_safe_for_all_threat_targets`: 通常打牌として選択した牌そのものが、
///   現在の全 threat target に対して hard-safe か。
///
/// `opponent_reach_count` / `dealer_reacher` は `player_threats` から導出する。
///
/// 現在の暫定 policy は `opponent_reach_count` を threat の有無にだけ使い、`dealer_reacher` は
/// テンパイと一向聴の threshold にだけ使う ([`tenpai_push_weighted_total_min`] /
/// [`iishanten_push_expected_self_tsumo_min`])。複数リーチでも
/// 親が1人でも含まれていれば親リーチ扱いで、リーチ者数そのものでは境界を変えない。`self_dealer`
/// は判定に使わず、診断・ログ用の事実として保持する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushPullInputs {
    pub opponent_reach_count: u8,
    pub dealer_reacher: bool,
    pub self_dealer: bool,
    pub offense: Option<PushPullOffenseState>,
    /// 全4席分の軽量な脅威 facts。副露・リーチ・親・自風・ドラ・役牌副露の観測事実を持つ。
    ///
    /// リーチ情報の source of truth であり、副露由来の危険度は `open_hand_threats` が持つ
    /// classification が source of truth。
    pub player_threats: [PlayerThreatFacts; 4],
    /// 全4席分の非リーチ相手の classification。`player_threats` から
    /// [`classify_open_hand_threats`] で一度だけ導出する。
    ///
    /// 押し引きと OpenHand 防御はこの同じ classification を参照し、Caution / Danger 条件をそれぞれで
    /// 書き直さない。自分の席・リーチ済みの席・`player_id` 不明の席は level を持たない
    /// [`OpenHandThreatAssessment::NotApplicable`] になる。
    pub open_hand_threats: [OpenHandThreatAssessment; 4],
    /// 通常打牌として選択した牌そのものが、現在の全 threat target に対して hard-safe か。
    ///
    /// target 集合と target ごとの hard-safe 判定は Combined 防御の source of truth
    /// ([`threat_defense_targets`] / [`is_safe_against_all_threats`]) を共有する。したがって
    /// リーチ者はそのリーチ者への現物、`Caution` / `Danger` の非リーチ相手は OpenHand 防御と同じ hard-safe で
    /// 判定し、threat の種類ごとに safety rule を書き直さない。
    ///
    /// 手牌内の別の safe tile はこの fact に含めない。threat target がいない場合や通常打牌評価が
    /// ない場合は `false`。
    pub selected_normal_discard_hard_safe_for_all_threat_targets: bool,
    /// 副露脅威単独の1向聴で、通常打牌に対する全 actionable target の exact R/T が0か。
    /// 未評価・model unavailable は None。hard-safe とは別の根拠。
    pub selected_normal_discard_open_hand_exact_zero_risk: Option<bool>,
    /// 他家リーチ者がちょうど1人 (Combined threat ではない) で通常打牌後がちょうど1向聴の局面の、
    /// 1向聴候補の exact ron-risk summary。対象外の局面では `None`。
    ///
    /// 通常打牌の観測値と完全同値 cohort の安全度 tie-break 用の値で、[`decide_push_pull`] は読まない。値を
    /// 埋めるのは `NodocchiAgent` の通常打牌選択後の経路だけで、鳴き後の押し引きなど他の入口では
    /// 常に `None`。
    pub iishanten_reach_ron_risk: Option<IishantenReachRonRisk>,
}

impl PushPullInputs {
    /// actionable OpenHandThreat の相手が1人以上いるか。
    ///
    /// 判定は [`has_actionable_open_hand_threat`] と共有し、押し引き側で Caution / Danger 条件を書き直さない。
    pub fn has_actionable_open_hand_threat(&self) -> bool {
        has_actionable_open_hand_threat(&self.open_hand_threats)
    }

    /// リーチ者と actionable OpenHandThreat の相手が同時にいる複合 threat の局面か。
    ///
    /// 条件は `opponent_reach_count >= 1` かつ [`Self::has_actionable_open_hand_threat`]。
    /// [`OpenHandThreatLevel::Present`](crate::open_hand_threat::OpenHandThreatLevel::Present) の
    /// 相手は複合 threat に含めない。Caution / Danger 条件は PR の classification が source of truth で、
    /// ここで書き直さない。
    pub fn has_combined_threat(&self) -> bool {
        self.opponent_reach_count >= 1 && self.has_actionable_open_hand_threat()
    }

    /// actionable OpenHandThreat の相手が1人以上いて、その全員が `Caution` か。
    ///
    /// 判定は [`has_only_caution_open_hand_threats`] と共有し、`OpenHandThreatLevel::Caution` を
    /// source of truth にする。diagnostic reason や面子数・河枚数から Caution を再構成しない。
    /// `Danger` が1人でもいれば `false`。`Present` / `None` の相手は判定に影響しない。
    pub fn has_only_caution_open_hand_threats(&self) -> bool {
        has_only_caution_open_hand_threats(&self.open_hand_threats)
    }

    /// 他家リーチ者がちょうど1人で、actionable OpenHandThreat が同時にいない Riichi threat か。
    ///
    /// threat の分類は [`threat_kind`] と共有し、Combined threat と複数リーチは含まない。
    pub fn is_single_reach_threat(&self) -> bool {
        threat_kind(self) == Some(ThreatKind::Reach) && self.opponent_reach_count == 1
    }
}

/// 押し引き判定がどの条件で下されたかを表す理由。
///
/// 自分の状態 (攻撃評価なし / 強いテンパイ / 弱いテンパイ / 攻撃価値のある一向聴 / 一向聴 /
/// 二向聴以上) と、相手の
/// threat の種類 (`*AgainstReach` / `*AgainstHighOpenHand` / `*AgainstCombinedThreat`) の組で
/// できている。threat の種類が混ざることはない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushPullReason {
    /// 他家リーチも actionable OpenHandThreat もいない。
    NoThreat,
    MissingOffenseAgainstReach,
    StrongTenpaiAgainstReach,
    /// 通常打牌として選択したテンパイ打牌が全リーチ者への現物なので押す。
    SafeTenpaiAgainstReach,
    WeakTenpaiAgainstReach,
    /// ExpectedSelfTsumoValue が threshold 以上なので一向聴から押す。
    ValuableIishantenAgainstReach,
    /// 通常打牌として選択した一向聴打牌が単独リーチ者への現物なので押す。
    SafeIishantenAgainstReach,
    IishantenAgainstReach,
    TwoOrMoreShantenAgainstReach,
    MissingOffenseAgainstHighOpenHand,
    StrongTenpaiAgainstHighOpenHand,
    /// 通常打牌として選択したテンパイ打牌が全 actionable OpenHand target に hard-safe なので押す。
    SafeTenpaiAgainstHighOpenHand,
    /// 他家リーチがなく actionable target がすべて `Caution` の局面で、通常打牌後がテンパイなので押す。
    /// strong-tenpai と選択打牌 hard-safe のどちらでも押せなかった場合に使う。
    TenpaiAgainstCautionOpenHand,
    WeakTenpaiAgainstHighOpenHand,
    /// ExpectedSelfTsumoValue が threshold 以上なので一向聴から押す。
    ValuableIishantenAgainstHighOpenHand,
    /// ExpectedSelfTsumoValue は threshold 未満だが、通常打牌として選択した一向聴打牌が
    /// 全 actionable OpenHand target に hard-safe なので押す。actionable OpenHandThreat 単独に限る。
    SafeIishantenAgainstHighOpenHand,
    /// 通常打牌の全 actionable OpenHand target への exact R/T が0なので一向聴から押す。
    ZeroRonRiskIishantenAgainstHighOpenHand,
    IishantenAgainstHighOpenHand,
    /// 通常打牌として選択した打牌後ちょうど二向聴の打牌が全 actionable OpenHand target に hard-safe
    /// なので押す。actionable OpenHandThreat 単独に限る。
    SafeTwoShantenAgainstHighOpenHand,
    TwoOrMoreShantenAgainstHighOpenHand,
    MissingOffenseAgainstCombinedThreat,
    StrongTenpaiAgainstCombinedThreat,
    /// 通常打牌として選択したテンパイ打牌が全リーチ者と全 actionable OpenHand target の双方に
    /// hard-safe なので押す。
    SafeTenpaiAgainstCombinedThreat,
    WeakTenpaiAgainstCombinedThreat,
    /// Combined threat の一向聴は攻撃価値によらず降りるので、現在の policy では使わない。
    ValuableIishantenAgainstCombinedThreat,
    IishantenAgainstCombinedThreat,
    TwoOrMoreShantenAgainstCombinedThreat,
}

/// 押し引き判定の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushPullDecision {
    pub mode: PushPullMode,
    pub reason: PushPullReason,
}

// テンパイ相当とみなす打牌後の向聴数。和了形 (-1) も含めるため以下で比較する。
const TENPAI_SHANTEN: i8 = 0;

// 明確な threat に対して、テンパイと一向聴の押し例外をどちらも適用せず、二向聴以上の段で
// 判断する打牌後の向聴数。
const TWO_OR_MORE_SHANTEN: i8 = 2;

// actionable OpenHandThreat 単独に対して、二向聴以上で選択打牌の hard-safe 例外を適用する唯一の
// 打牌後向聴数。三向聴以上には hard-safe でも押す例外を広げない。
const SAFE_TWO_SHANTEN: i8 = 2;

// 明確な threat に対して押せる「強いテンパイ」の暫定 threshold。実戦の regression test に基づき
// 将来調整する。リーチするかどうかを決める REACH_MIN_REMAINING とは別物で、こちらは threat に
// 対して押すかどうかの threshold。攻撃打点を確定できない場合の fallback として使う。
const STRONG_TENPAI_MIN_REMAINING: u8 = 6;

// 恒常フリテンのテンパイはロンできずツモ依存になるため、非フリテンより2枚多く要求する。
const FURITEN_STRONG_TENPAI_MIN_REMAINING: u8 = 8;

// 攻撃打点を確定できた非フリテンのテンパイで要求する残枚数加重合計 [点]。inclusive。
// 加重合計は待ち枚数と打点の両方を含むので、平均打点と待ち枚数を段階的に見る必要は無い。
// 旧 policy の代表的な境界 (3900 × 4枚 / 5200 × 3枚) をそのまま連続的な threshold へ置き換えた値。
const TENPAI_PUSH_WEIGHTED_TOTAL_MIN: u64 = 15_600;

// 他家リーチ者に親が含まれる場合に要求する残枚数加重合計 [点]。inclusive。
// 放銃時の失点が大きいので基本 threshold の 1.5 倍を要求する。リーチ者が複数いても、親が1人でも
// 含まれていればこちらを使う。自分が親かどうかでは変えない。
const DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN: u64 = 23_400;

// 他家リーチ1人だけまたは actionable OpenHandThreat 単独に対して一向聴から押すために要求する
// ExpectedSelfTsumoValue [SELF_TSUMO_VALUE_SCALE]。inclusive。一向聴から押すのはリスクが高いので、十分な攻撃価値を
// 確認できた場合だけ押す保守的な threshold にする。テンパイの残枚数加重合計とは別の数値系。
const IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN: u64 = 1_000 * SELF_TSUMO_VALUE_SCALE;

// 他家リーチ者1人が親の場合に一向聴から押すために要求する ExpectedSelfTsumoValue
// [SELF_TSUMO_VALUE_SCALE]。inclusive。テンパイと同じく基本 threshold の 1.5 倍を要求する。
// 他家リーチ2人以上と Combined threat の一向聴には使わない。
const DEALER_REACH_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN: u64 = 1_500 * SELF_TSUMO_VALUE_SCALE;

// 他家リーチがなく actionable OpenHandThreat がすべて `Caution` の場合に一向聴から押すために要求する
// ExpectedSelfTsumoValue [SELF_TSUMO_VALUE_SCALE]。inclusive。`Caution` は `Danger` より放銃時の
// 失点・危険度が低いので、基本 threshold より緩める。
const CAUTION_ONLY_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN: u64 = 750 * SELF_TSUMO_VALUE_SCALE;

// 一向聴から攻撃価値によらず降りる他家リーチ者数。inclusive。
const MULTIPLE_REACH_IISHANTEN_FOLD_MIN_REACH_COUNT: u8 = 2;

/// `GameContext` から押し引き判定の入力を構築する。
///
/// リーチ情報は `GameContext` から構築した脅威 facts
/// ([`player_threat_facts_from_context`]) を source of truth にする。`player_id == None` の
/// 場合は `GameContext::reached_opponents()` と同じ仕様で、リーチフラグが立っている全席を
/// 対象にする。
///
/// 攻撃評価は既存の通常打牌 best 評価 ([`select_best_normal_discard_evaluation`]) を再利用する。
/// 比較 semantics は `NodocchiAgent` の通常打牌選択と同じで、1向聴限定の weighted tenpai wait と
/// 現在聴牌の offense weighted total を含む。打牌候補の絞り込みには `legal_actions` を使わない
/// ので、対象は手牌から切れる全打牌候補になる。手牌とツモ牌が空なら `offense == None`。
///
/// `legal_actions` は通常打牌の現在聴牌比較、選択後の攻撃打点を求めるときの合法 Reach 判定、
/// 選択打牌の hard-safe fact が実際に合法 Dahai かの確認に使う。Reach 可否を別経路で推測し直さ
/// ないため、合法 action を持たない呼び出し元は空スライスを渡し、その場合は「リーチできず、
/// hard-safe な選択打牌も確認できない局面」として扱う。
pub fn push_pull_inputs_from_context(
    context: &GameContext,
    legal_actions: &[LegalAction],
) -> PushPullInputs {
    let tiles: Vec<_> = context
        .hand_tiles()
        .iter()
        .copied()
        .chain(context.drawn_tile())
        .collect();

    let evaluation = if tiles.is_empty() {
        None
    } else {
        select_best_normal_discard_evaluation(context, &tiles, legal_actions)
    };

    push_pull_inputs_from_context_with_evaluation(context, evaluation.as_ref(), legal_actions)
}

/// すでに計算済みの `DiscardEvaluation` を利用して押し引き入力を構築する crate-private helper。
///
/// 脅威 facts をまだ構築していない入口用。すでに構築済みなら
/// [`push_pull_inputs_from_threat_facts`] へ渡して二重構築を避ける。
///
/// この入口は通常打牌選択の結果を保持しないため、1向聴の前方集計値は選んだ1候補についてだけ
/// 既存の前方評価基盤から求め直す ([`selected_iishanten_forward_metrics_from_context`])。通常の
/// `act()` 経路は選択が計算済みの値をそのまま渡すので、こちらは通らない。
pub(crate) fn push_pull_inputs_from_context_with_evaluation(
    context: &GameContext,
    evaluation: Option<&DiscardEvaluation>,
    legal_actions: &[LegalAction],
) -> PushPullInputs {
    let iishanten_forward_metrics = evaluation.and_then(|evaluation| {
        selected_iishanten_forward_metrics_from_context(context, evaluation)
    });

    push_pull_inputs_from_threat_facts(
        context,
        player_threat_facts_from_context(context),
        evaluation,
        iishanten_forward_metrics,
        None,
        None,
        legal_actions,
    )
}

/// 仮想局面で選択済みのテンパイ打牌と待ちを利用して押し引き入力を構築する。
///
/// Chi / Pon 後の候補評価のように、通常打牌 selection の結果を既存 Push/Pull policy へ接続する
/// 入口。向聴・受け入れは `evaluation`、待ちとフリテンは `selected_tenpai_wait`、通常打牌選択が
/// 計算済みなら攻撃打点は `selected_tenpai_offense_value` をそのまま使う。threat classification と
/// 選択打牌の safety は通常の入力構築と同じ経路へ委ねる。
pub(crate) fn push_pull_inputs_from_selected_tenpai(
    context: &GameContext,
    evaluation: &DiscardEvaluation,
    selected_tenpai_wait: &TenpaiWaitAvailability,
    selected_tenpai_offense_value: Option<TenpaiOffenseValue>,
    legal_actions: &[LegalAction],
) -> PushPullInputs {
    push_pull_inputs_from_threat_facts(
        context,
        player_threat_facts_from_context(context),
        Some(evaluation),
        None,
        Some(selected_tenpai_wait),
        selected_tenpai_offense_value,
        legal_actions,
    )
}

/// 構築済みの脅威 facts と `DiscardEvaluation` から押し引き入力を構築する crate-private helper。
///
/// リーチ者数と親リーチ判定は `player_threats` だけを source of truth にする
/// ([`reached_opponent_count`] / [`has_reached_dealer`])。`GameContext` のリーチ情報を別経路で
/// 数え直さない。`player_id` が不明な場合の扱いも `GameContext::reached_opponents()` と同じで、
/// リーチフラグが立っている全席を他家リーチとして数える。
///
/// 非リーチ相手の classification は既存 [`classify_open_hand_threats`] を同じ facts から
/// 一度だけ導出する。押し引き側で Caution / Danger 条件を分類し直さない。
///
/// offense は渡された evaluation から構築し、新しい向聴数・受け入れ計算は行わない。
/// evaluation が `None` なら offense も `None`。
/// 選択打牌の hard-safe fact は evaluation の牌種に一致する合法 Dahai がある場合だけ構築し、
/// 非合法な global best を safety の根拠にしない。
///
/// 打牌後テンパイの待ちと恒常フリテンも、選択済み打牌の既存経路
/// ([`selected_discard_tenpai_wait_availability`]) から scalar facts だけを転記する。
/// テンパイにならない打牌では `None` になる。
///
/// 攻撃継続時の確定打点は、その打点を使う policy が成立する局面
/// ([`should_evaluate_tenpai_offense_value`]) でだけ評価する。合法 Reach の有無は
/// `legal_actions` を source of truth にし、Reach 可否を別経路で推測し直さない。
///
/// `iishanten_forward_metrics` は通常打牌選択が同じ `evaluation` について観測した1向聴の前方
/// 集計値で、押し引き側では転記するだけ。1向聴でない打牌では `None` を渡す。
///
/// 1向聴 Push/Fold の threshold と比較する値は、打牌後が1向聴で
/// [`iishanten_uses_expected_self_tsumo_value`] が `true` の場合だけ選択候補1件について
/// `UNTIL_RYUKYOKU` で求める
/// ([`push_pull_iishanten_expected_self_tsumo_value`])。探索は discard-selection の既存前方評価
/// 基盤が行い、押し引き側では持たない。
///
/// `selected_tenpai_wait` / `selected_tenpai_offense_value` は、複数の現在聴牌候補を通常打牌選択が
/// 比較した場合の計算済み結果。渡された場合は押し引き用に待ち・hand valueを再評価せず転記する。
/// ただし既存 [`should_evaluate_tenpai_offense_value`] の入口条件は維持し、恒常フリテン等で従来
/// exact打点を使わない局面へキャッシュ値を持ち込まない。
pub(crate) fn push_pull_inputs_from_threat_facts(
    context: &GameContext,
    player_threats: [PlayerThreatFacts; 4],
    evaluation: Option<&DiscardEvaluation>,
    iishanten_forward_metrics: Option<ForwardMetrics>,
    selected_tenpai_wait: Option<&TenpaiWaitAvailability>,
    selected_tenpai_offense_value: Option<TenpaiOffenseValue>,
    legal_actions: &[LegalAction],
) -> PushPullInputs {
    let opponent_reach_count = reached_opponent_count(&player_threats);
    let dealer_reacher = has_reached_dealer(&player_threats);
    let self_dealer = match (context.player_id(), context.oya()) {
        (Some(player_id), Some(oya)) => player_id == oya,
        _ => false,
    };

    let open_hand_threats = classify_open_hand_threats(&player_threats);
    let iishanten_push_pull_value_needed = threat_kind_of(
        opponent_reach_count,
        has_actionable_open_hand_threat(&open_hand_threats),
    )
    .is_some_and(|threat| iishanten_uses_expected_self_tsumo_value(threat, opponent_reach_count));
    let selected_normal_discard_hard_safe_for_all_threat_targets =
        selected_normal_discard_hard_safe_for_all_threat_targets(
            context,
            &player_threats,
            &open_hand_threats,
            evaluation.map(|evaluation| evaluation.discard),
            legal_actions,
        );

    let offense = evaluation.map(|evaluation| {
        let value_proxy = offense_value_proxy_after_discard(context, evaluation);
        let tenpai_wait = selected_tenpai_wait
            .cloned()
            .or_else(|| selected_discard_tenpai_wait_availability(context, evaluation));
        let tenpai_wait_facts = tenpai_wait
            .as_ref()
            .map(PushPullTenpaiWaitFacts::from_availability);
        let should_evaluate = should_evaluate_tenpai_offense_value(
            evaluation.min_shanten_after_discard(),
            tenpai_wait_facts,
        );
        let tenpai_offense_value = if should_evaluate {
            selected_tenpai_offense_value.or_else(|| {
                tenpai_wait.as_ref().map(|tenpai_wait| {
                    evaluate_tenpai_offense_value(context, evaluation, tenpai_wait, legal_actions)
                })
            })
        } else {
            None
        };

        PushPullOffenseState {
            min_shanten_after_discard: evaluation.min_shanten_after_discard(),
            acceptance_total_remaining: evaluation.acceptance_total_remaining(),
            acceptance_type_count: evaluation.acceptance_type_count(),
            standard_iishanten_shape_after_discard: evaluation
                .standard_iishanten_shape_after_discard,
            tenpai_wait_after_discard: tenpai_wait_facts,
            tenpai_offense_value_after_discard: tenpai_offense_value,
            dora_count_after_discard: value_proxy.dora_count,
            red_dora_count_after_discard: value_proxy.red_dora_count,
            value_honor_han_proxy_after_discard: value_proxy.value_honor_han_proxy,
            iishanten_forward_metrics,
            iishanten_push_pull_expected_self_tsumo_value: if iishanten_push_pull_value_needed {
                push_pull_iishanten_expected_self_tsumo_value(
                    context,
                    evaluation,
                    iishanten_forward_metrics,
                )
            } else {
                None
            },
        }
    });

    PushPullInputs {
        opponent_reach_count,
        dealer_reacher,
        self_dealer,
        offense,
        player_threats,
        open_hand_threats,
        selected_normal_discard_hard_safe_for_all_threat_targets,
        selected_normal_discard_open_hand_exact_zero_risk: None,
        iishanten_reach_ron_risk: None,
    }
}

/// 通常打牌として選択した牌そのものが、現在の全 threat target に hard-safe か。
///
/// target 抽出も target ごとの hard-safe 判定も Combined 防御の helper
/// ([`threat_defense_targets`] / [`is_safe_against_all_threats`]) を共有し、threat の種類ごとに
/// safety rule を書き直さない。リーチ者はそのリーチ者への現物 (本人の河と
/// `post_reach_passed_tiles`)、`Caution` / `Danger` の非リーチ相手は OpenHand 防御と同じ hard-safe (本人の河と
/// 現在有効な一時通過牌) が根拠になる。`Caution` / `Danger` の target は classification が source of truth
/// なので、公開副露がある相手に限らず暗槓だけで `Caution` / `Danger` になった相手も含む。
///
/// 選択打牌がない場合とその牌種に一致する合法 Dahai がない場合、threat target がいない場合は
/// `false`。public [`push_pull_inputs_from_context`] が全手牌候補から global best を渡す場合でも、
/// 非合法な候補を safety の根拠にはしない。
fn selected_normal_discard_hard_safe_for_all_threat_targets(
    context: &GameContext,
    player_threats: &[PlayerThreatFacts; 4],
    open_hand_threats: &[OpenHandThreatAssessment; 4],
    selected_normal_discard: Option<TileType>,
    legal_actions: &[LegalAction],
) -> bool {
    let Some(discard) = selected_normal_discard else {
        return false;
    };
    if preferred_dahai_action_for_type(legal_actions, discard).is_none() {
        return false;
    }
    let targets = threat_defense_targets(player_threats, open_hand_threats);
    is_safe_against_all_threats(discard, &targets, context)
}

/// 攻撃継続時の確定打点を評価する局面か。
///
/// exact 打点を使う policy が「打牌後がテンパイで、恒常フリテンでない」場合だけなので、それ以外
/// では点数計算そのものを行わない。恒常フリテンのテンパイの挙動は今回変えないため、その打点は
/// 求めても使い道が無い。
///
/// 判定材料は自分の手牌から求めた事実だけで、相手の threat には依存しない。offense は threat の
/// 有無で変わらないという既存の性質を保つ。
fn should_evaluate_tenpai_offense_value(
    min_shanten_after_discard: i8,
    wait: Option<PushPullTenpaiWaitFacts>,
) -> bool {
    min_shanten_after_discard <= TENPAI_SHANTEN
        && wait.is_some_and(|wait| wait.permanent_furiten == PermanentFuriten::No)
}

/// 明確な threat の種類。reason の系列を選ぶために使う。
///
/// 判定境界は原則3種類とも同じ。例外は actionable OpenHandThreat 単独かつ target がすべて
/// `Caution` の場合のテンパイ例外と一向聴 threshold だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreatKind {
    /// 他家リーチだけがいる。
    Reach,
    /// 他家リーチが0人で、actionable OpenHandThreat の相手がいる。
    ActionableOpenHand,
    /// 他家リーチと actionable OpenHandThreat の相手が同時にいる。
    Combined,
}

/// threat の種類ごとの reason 一覧。自分の状態と threat の種類の組を1か所にまとめる。
struct ThreatReasons {
    missing_offense: PushPullReason,
    strong_tenpai: PushPullReason,
    /// 選択した通常打牌が全 threat target に hard-safe だったときの reason。
    safe_tenpai: PushPullReason,
    weak_tenpai: PushPullReason,
    valuable_iishanten: PushPullReason,
    /// 選択した通常打牌が全 threat target に hard-safe な一向聴で押すときの reason。
    /// Reach / actionable OpenHandThreat 単独が持つ。複数リーチ・Combined は一向聴の早期 Fold で除外する。
    safe_iishanten: Option<PushPullReason>,
    iishanten: PushPullReason,
    /// 選択した通常打牌が全 threat target に hard-safe な、打牌後ちょうど二向聴で押すときの
    /// reason。actionable OpenHandThreat 単独だけが持ち、Reach / Combined は `None` でこの例外を使わない。
    safe_two_shanten: Option<PushPullReason>,
    two_or_more_shanten: PushPullReason,
}

impl ThreatKind {
    fn reasons(self) -> ThreatReasons {
        match self {
            ThreatKind::Reach => ThreatReasons {
                missing_offense: PushPullReason::MissingOffenseAgainstReach,
                strong_tenpai: PushPullReason::StrongTenpaiAgainstReach,
                safe_tenpai: PushPullReason::SafeTenpaiAgainstReach,
                weak_tenpai: PushPullReason::WeakTenpaiAgainstReach,
                valuable_iishanten: PushPullReason::ValuableIishantenAgainstReach,
                safe_iishanten: Some(PushPullReason::SafeIishantenAgainstReach),
                iishanten: PushPullReason::IishantenAgainstReach,
                safe_two_shanten: None,
                two_or_more_shanten: PushPullReason::TwoOrMoreShantenAgainstReach,
            },
            ThreatKind::ActionableOpenHand => ThreatReasons {
                missing_offense: PushPullReason::MissingOffenseAgainstHighOpenHand,
                strong_tenpai: PushPullReason::StrongTenpaiAgainstHighOpenHand,
                safe_tenpai: PushPullReason::SafeTenpaiAgainstHighOpenHand,
                weak_tenpai: PushPullReason::WeakTenpaiAgainstHighOpenHand,
                valuable_iishanten: PushPullReason::ValuableIishantenAgainstHighOpenHand,
                safe_iishanten: Some(PushPullReason::SafeIishantenAgainstHighOpenHand),
                iishanten: PushPullReason::IishantenAgainstHighOpenHand,
                safe_two_shanten: Some(PushPullReason::SafeTwoShantenAgainstHighOpenHand),
                two_or_more_shanten: PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            },
            ThreatKind::Combined => ThreatReasons {
                missing_offense: PushPullReason::MissingOffenseAgainstCombinedThreat,
                strong_tenpai: PushPullReason::StrongTenpaiAgainstCombinedThreat,
                safe_tenpai: PushPullReason::SafeTenpaiAgainstCombinedThreat,
                weak_tenpai: PushPullReason::WeakTenpaiAgainstCombinedThreat,
                valuable_iishanten: PushPullReason::ValuableIishantenAgainstCombinedThreat,
                safe_iishanten: None,
                iishanten: PushPullReason::IishantenAgainstCombinedThreat,
                safe_two_shanten: None,
                two_or_more_shanten: PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
            },
        }
    }
}

/// 明確な threat の有無と種類。`Present` の相手は threat に数えない。
///
/// リーチ情報も Caution / Danger 条件も既存の source of truth をそのまま使い、ここで分類し直さない。
fn threat_kind(inputs: &PushPullInputs) -> Option<ThreatKind> {
    threat_kind_of(
        inputs.opponent_reach_count,
        inputs.has_actionable_open_hand_threat(),
    )
}

fn threat_kind_of(
    opponent_reach_count: u8,
    has_actionable_open_hand_threat: bool,
) -> Option<ThreatKind> {
    match (opponent_reach_count >= 1, has_actionable_open_hand_threat) {
        (true, true) => Some(ThreatKind::Combined),
        (true, false) => Some(ThreatKind::Reach),
        (false, true) => Some(ThreatKind::ActionableOpenHand),
        (false, false) => None,
    }
}

/// 打牌後一向聴の Push/Fold で ExpectedSelfTsumoValue を使う threat か。
///
/// Combined threat と他家リーチ2人以上の一向聴は攻撃価値によらず降りるので `false`。押し引き判定、
/// Push/Fold 用 ExpectedSelfTsumoValue の評価要否、debug log の threshold はすべてこの関数で
/// 判定し、リーチ者数の条件を別の場所で書き直さない。
fn iishanten_uses_expected_self_tsumo_value(threat: ThreatKind, opponent_reach_count: u8) -> bool {
    match threat {
        ThreatKind::Reach => opponent_reach_count < MULTIPLE_REACH_IISHANTEN_FOLD_MIN_REACH_COUNT,
        ThreatKind::ActionableOpenHand => true,
        ThreatKind::Combined => false,
    }
}

/// 明確な threat がいる局面か。
///
/// 分類は [`threat_kind`] と共有し、Reach / actionable OpenHandThreat / Combined の条件を押し引きの
/// 外側で書き直さないための入口。攻撃評価を持たない入力でも判定できる。
pub(crate) fn has_clear_threat(inputs: &PushPullInputs) -> bool {
    threat_kind(inputs).is_some()
}

/// 明確な threat に対して打牌後が二向聴以上のときの判断。
///
/// 向聴数・threat の種類・選択打牌の hard-safe fact だけで決まり、2向聴 ExpectedSelfTsumoValue も
/// 受け入れも相手の打点も見ない。actionable OpenHandThreat 単独で打牌後がちょうど二向聴なら、選択打牌が
/// 全 actionable target に hard-safe なときだけ `SafeTwoShantenAgainstHighOpenHand` で押す。それ以外は
/// `TwoOrMoreShantenAgainst*` で降りる。この対応はここが唯一の source of truth。
///
/// 選択打牌が hard-safe かどうかで判断が変わるかは [`safe_two_shanten_reason`] と共有する。
fn two_or_more_shanten_decision(
    threat: ThreatKind,
    shanten_after_discard: i8,
    selected_normal_discard_hard_safe: bool,
) -> PushPullDecision {
    match safe_two_shanten_reason(threat, shanten_after_discard)
        .filter(|_| selected_normal_discard_hard_safe)
    {
        Some(reason) => PushPullDecision {
            mode: PushPullMode::Push,
            reason,
        },
        None => PushPullDecision {
            mode: PushPullMode::Fold,
            reason: threat.reasons().two_or_more_shanten,
        },
    }
}

/// 打牌後の向聴数が二向聴以上のとき、選択打牌の hard-safe fact で押せる局面ならその reason。
///
/// actionable OpenHandThreat 単独かつちょうど二向聴だけが `Some`。Reach / Combined と三向聴以上は
/// `None` で、選択打牌が hard-safe でも判断は変わらない。`Some` は「選択打牌を見るまで判断
/// できない」可能性があるというだけで、押す根拠ではない。
fn safe_two_shanten_reason(
    threat: ThreatKind,
    shanten_after_discard: i8,
) -> Option<PushPullReason> {
    threat
        .reasons()
        .safe_two_shanten
        .filter(|_| shanten_after_discard == SAFE_TWO_SHANTEN)
}

/// 通常打牌選択より前に、明確な threat と合法打牌候補の shallow な1手評価だけで確定できる
/// Fold 判断。
///
/// [`decide_push_pull`] の二向聴以上の段と同じ policy・同じ threat 分類・同じ reason を
/// [`two_or_more_shanten_decision`] で共有する。押し引き policy を呼び出し側へ写さない
/// ための入口で、ここでも threat の分類はやり直さない。
///
/// `legal` は通常打牌選択と共有する合法打牌候補の1手評価。最善向聴と、最善向聴 cohort の各候補が
/// 選ばれた場合の hard-safe fact だけを見て、前方評価・2向聴 ExpectedSelfTsumoValue・打点計算は
/// 行わない。hard-safe fact は通常打牌選択後と同じ
/// [`selected_normal_discard_hard_safe_for_all_threat_targets`] で求め、safety rule を
/// 書き直さない。判断の分岐は [`early_two_or_more_shanten_fold`] を参照。
pub(crate) fn two_or_more_shanten_fold(
    context: &GameContext,
    inputs: &PushPullInputs,
    legal: &LegalDiscardEvaluations,
    legal_actions: &[LegalAction],
) -> Option<PushPullDecision> {
    early_two_or_more_shanten_fold(inputs, legal.best_shanten_after_discard()?, || {
        legal.best_shanten_cohort_discards().any(|discard| {
            selected_normal_discard_hard_safe_for_all_threat_targets(
                context,
                &inputs.player_threats,
                &inputs.open_hand_threats,
                Some(discard),
                legal_actions,
            )
        })
    })
}

/// [`two_or_more_shanten_fold`] の pure な本体。
///
/// `best_shanten_after_discard` は合法打牌候補の `min_shanten_after_discard` の最小値。
/// production comparator は向聴数を最初に比較するので、選ばれる打牌の向聴数はこの値に等しく、
/// 選ばれる打牌は最善向聴 cohort のどれかになる。
///
/// - 明確な threat がいない、または一向聴以下の候補がある: `None`。通常打牌選択後に
///   [`decide_push_pull`] が判断する。
/// - 選択打牌の hard-safe fact で判断が変わらない局面 ([`safe_two_shanten_reason`] が `None`):
///   選択結果によらず同じ Fold に確定する。
/// - 選択打牌の hard-safe fact で判断が変わり得る局面 (actionable OpenHandThreat 単独でちょうど二向聴):
///   `best_shanten_cohort_has_hard_safe_discard` で最善向聴 cohort に hard-safe な候補があるかを
///   確かめる。1件もなければ選ばれる打牌も必ず hard-safe ではないので、その fact を `false` と
///   して同じ Fold に確定する。1件以上あれば、実際に選ばれる打牌を見るまで判断できないので
///   `None`。候補の存在は押す根拠にならず、押すかどうかは通常打牌選択後に選択打牌そのものの
///   fact で決まる。
///
/// cohort の確認は判断が変わり得る局面でだけ呼ぶ。
fn early_two_or_more_shanten_fold(
    inputs: &PushPullInputs,
    best_shanten_after_discard: i8,
    best_shanten_cohort_has_hard_safe_discard: impl FnOnce() -> bool,
) -> Option<PushPullDecision> {
    if best_shanten_after_discard < TWO_OR_MORE_SHANTEN {
        return None;
    }
    let threat = threat_kind(inputs)?;
    if safe_two_shanten_reason(threat, best_shanten_after_discard).is_some()
        && best_shanten_cohort_has_hard_safe_discard()
    {
        return None;
    }
    Some(two_or_more_shanten_decision(
        threat,
        best_shanten_after_discard,
        false,
    ))
}

/// 明確な threat に対して押せる「強いテンパイ」の条件。
///
/// 待ち枚数と恒常フリテンは、選択済み打牌の既存 [`TenpaiWaitAvailability`] から転記した事実を
/// そのまま使う。攻撃打点の残枚数加重合計も既存 [`OffenseValue`](crate::offense_value::OffenseValue)
/// の値をそのまま読む。押し引き側で待ち・残枚数・打点を数え直さない。要求する条件は
/// [`PushPullOffenseState::strong_tenpai_requirement`] が1か所で決める。
fn is_strong_tenpai(offense: &PushPullOffenseState, dealer_reacher: bool) -> bool {
    let Some(wait) = offense.tenpai_wait_after_discard else {
        return false;
    };

    match offense.strong_tenpai_requirement(dealer_reacher) {
        Some(StrongTenpaiRequirement::WeightedTotal(min_total)) => offense
            .tenpai_offense_weighted_total()
            .is_some_and(|total| total >= min_total),
        Some(StrongTenpaiRequirement::LiveWait(min_remaining)) => {
            wait.tsumo_remaining >= min_remaining
        }
        None => false,
    }
}

/// 他家リーチ1人だけまたは actionable OpenHandThreat 単独に対して一向聴から押せる攻撃価値があるか。
///
/// 選択候補を `UNTIL_RYUKYOKU` で評価した
/// [`PushPullOffenseState::iishanten_push_pull_expected_self_tsumo_value`] を scalar 比較する
/// だけで、configured horizon の選択値とは比較しない。要求する値は
/// [`iishanten_push_expected_self_tsumo_min`] が1か所で決める。
///
/// 値や threshold を確認できない場合は保守的に押さない。受け入れ・一向聴形・weighted tenpai wait・
/// weighted prospective value・簡易打点 proxy へ fallback しない。Combined threat と他家リーチ2人以上は
/// threshold を持たないので常に `false`。
fn is_valuable_iishanten(offense: &PushPullOffenseState, inputs: &PushPullInputs) -> bool {
    offense
        .iishanten_push_pull_expected_self_tsumo_value()
        .zip(iishanten_push_expected_self_tsumo_min(inputs))
        .is_some_and(|(value, min)| value >= min)
}

/// 押し引きを判定する pure な暫定 helper。
///
/// 明確な threat が無ければ従来どおり通常の攻撃判断 (`Push`) を続ける。明確な threat がある
/// 場合は、打牌後が強いテンパイのときと、他家リーチ1人だけまたは actionable OpenHandThreat 単独に
/// 対する一向聴で十分な攻撃価値を確認できたときだけ押し、それ以外は降りる。ただし通常打牌として選んだテンパイ打牌そのものが現在の全 threat target に
/// hard-safe な場合、または他家リーチがなく actionable target がすべて `Caution` なら、
/// テンパイの強さを問わず押す。また単独リーチ / actionable OpenHandThreat 単独では、通常打牌として
/// 選んだ一向聴打牌そのものが全 threat target に hard-safe なら、ExpectedSelfTsumoValue が threshold 未満でも
/// 押す。actionable OpenHandThreat 単独では、打牌後がちょうど二向聴でも選択打牌が全 target に hard-safe なら押す。
///
/// | 自分の状態 | mode |
/// | --- | --- |
/// | 攻撃評価を作れない | `Fold` |
/// | 強いテンパイ | `Push` |
/// | 強いと確認できないテンパイ | `Fold` (選択打牌が全 threat target に hard-safe、または actionable target が `Caution` だけなら `Push`) |
/// | Combined threat に対する一向聴 | `Fold` (攻撃価値によらない) |
/// | 他家リーチ2人以上 (Combined でない) に対する一向聴 | `Fold` (攻撃価値によらない) |
/// | 他家リーチ1人だけ / actionable OpenHandThreat 単独で ExpectedSelfTsumoValue が threshold 以上の一向聴 | `Push` |
/// | 単独リーチ / actionable OpenHandThreat 単独で、選択打牌が全 threat target に hard-safe な一向聴 | `Push` |
/// | actionable OpenHandThreat 単独で、選択打牌の全 target への exact R/T が0の一向聴 | `Push` |
/// | それ以外の一向聴 | `Fold` |
/// | actionable OpenHandThreat 単独で、選択打牌が全 actionable target に hard-safe なちょうど二向聴 | `Push` |
/// | それ以外の二向聴以上 | `Fold` |
///
/// 明確な threat は「他家リーチが1人以上」「actionable OpenHandThreat が1人以上」「その複合」の3種類。
/// 選択打牌の hard-safe 例外は3種類すべてに適用し、reason は threat の種類ごとに
/// `SafeTenpaiAgainst*` で分かれる。target ごとの hard-safe 判定は Combined 防御の既存 helper を
/// 入力構築時に共有するので、リーチ者にはそのリーチ者への現物、`Caution` / `Danger` の非リーチ相手には OpenHand
/// 防御と同じ hard-safe が根拠になり、複合ではその両方を全 target について要求する。スジ・
/// ワンチャンス・model risk の低さは根拠にせず、手牌内の別候補も見ない。Caution-only の例外は
/// actionable OpenHandThreat 単独に限り、`Danger` が1人でもいれば適用しない。`Present` の相手は
/// threat に数えない。
///
/// 一向聴の選択打牌 hard-safe 例外は単独リーチ / actionable OpenHandThreat 単独に適用し、reason は
/// `SafeIishantenAgainstReach` / `SafeIishantenAgainstHighOpenHand` になる。ExpectedSelfTsumoValue の条件を
/// 先に評価するので、両方を満たす場合は対応する `ValuableIishantenAgainst*` のまま。
/// さらに actionable OpenHandThreat 単独の通常打牌経路でのみ、選択打牌が全 target への exact R/T=0
/// と確認された場合は `ZeroRonRiskIishantenAgainstHighOpenHand` で押す。Combined threat の一向聴は
/// ExpectedSelfTsumoValue も hard-safe fact も見ず、常に `IishantenAgainstCombinedThreat` で降りる。
/// 他家リーチ2人以上の一向聴も同様に、常に `IishantenAgainstReach` で降りる。テンパイではリーチ者数で
/// policy を変えない。
///
/// 二向聴でも同じ hard-safe fact だけを根拠に、actionable OpenHandThreat 単独かつ打牌後がちょうど
/// 二向聴なら `SafeTwoShantenAgainstHighOpenHand` で押す。相手の親子・visible han proxy・副露数・
/// 河枚数は条件にせず、2向聴の攻撃価値 threshold も加えない。Reach / Combined の二向聴、
/// hard-safe でない二向聴、三向聴以上は従来どおり降りる。
///
/// 情報不足 (攻撃評価なし / テンパイなのに待ちを構築できない / 恒常フリテンが判定不能) の場合は
/// 原則として攻撃継続を推測せず `Fold` にする。ただし `Caution` だけを相手にしたテンパイの
/// 例外では、`min_shanten_after_discard <= 0` を根拠に押すため、待ち情報や恒常フリテンから強い
/// テンパイと確認できなくても `Push` になり得る。原則の局面で `Neutral` にすると通常打牌が防御
/// fallback より優先され、実質的に押してしまうため。
///
/// 強いテンパイの境界は打牌後テンパイの恒常フリテンと攻撃打点で決まる
/// ([`PushPullOffenseState::strong_tenpai_requirement`])。非フリテンで攻撃継続時の打点を
/// 確定できる場合は、待ち枚数と打点の両方を含む残枚数加重合計だけで判定し、確定できない場合と
/// 恒常フリテンでは従来の待ち枚数だけの policy を維持する。
///
/// 一向聴の攻撃価値の境界は通常打牌選択が既に求めた ExpectedSelfTsumoValue だけで決まる
/// ([`iishanten_push_expected_self_tsumo_min`])。他家リーチがなく actionable target がすべて
/// `Caution` の場合だけ基本 threshold より緩い値を使う。値を確認できない一向聴は攻撃価値では押さず、
/// 受け入れや一向聴形などへ fallback しない。Combined threat・他家リーチ2人以上の一向聴と二向聴以上では
/// この値を使わない。
///
/// これは説明可能な暫定 policy であり、以下はまだ考慮していない。
///
/// - 一向聴でのロン和了・放銃率まで含めた局収支
/// - 恒常フリテンのテンパイでの正確な打点
/// - 待ち形(両面・カンチャン・単騎など)
/// - 相手ごとの放銃率
/// - 点棒状況・局・順位条件
///
/// 暫定 threshold は実戦の regression test に基づいて将来調整する。この判定結果は
/// `NodocchiAgent` の action 選択に反映される。
///
/// - `Push`: Reach → 通常打牌 → 防御 fallback
/// - `Fold`: 防御 fallback → 通常打牌(Reach は抑制)
///
/// 二向聴以上の段は [`two_or_more_shanten_fold`] と同じ helper を通る。`NodocchiAgent` は
/// 通常打牌選択より前にその helper だけで Fold を確定できる局面を判定するが、判定に使う
/// threat 分類も reason もこの module が source of truth のまま変わらない。
pub fn decide_push_pull(inputs: &PushPullInputs) -> PushPullDecision {
    // 1. 明確な threat が無ければ従来どおり押す。
    let Some(threat) = threat_kind(inputs) else {
        return PushPullDecision {
            mode: PushPullMode::Push,
            reason: PushPullReason::NoThreat,
        };
    };
    let reasons = threat.reasons();

    // 2. 攻撃評価が無ければ、強いテンパイと確認できないので降りる。
    let Some(offense) = inputs.offense else {
        return PushPullDecision {
            mode: PushPullMode::Fold,
            reason: reasons.missing_offense,
        };
    };

    // 3. テンパイ相当(向聴 <= 0)。強いテンパイ、選択打牌が全 threat target に hard-safe、
    // または actionable OpenHandThreat 単独で target が Caution だけなら押す。
    if offense.min_shanten_after_discard <= TENPAI_SHANTEN {
        let (mode, reason) = if is_strong_tenpai(&offense, inputs.dealer_reacher) {
            (PushPullMode::Push, reasons.strong_tenpai)
        } else if inputs.selected_normal_discard_hard_safe_for_all_threat_targets {
            (PushPullMode::Push, reasons.safe_tenpai)
        } else if threat == ThreatKind::ActionableOpenHand
            && inputs.has_only_caution_open_hand_threats()
        {
            (
                PushPullMode::Push,
                PushPullReason::TenpaiAgainstCautionOpenHand,
            )
        } else {
            (PushPullMode::Fold, reasons.weak_tenpai)
        };
        return PushPullDecision { mode, reason };
    }

    // 4. 一向聴。Combined threat と他家リーチ2人以上には攻撃価値によらず降りる。他家リーチ1人だけ /
    // actionable OpenHandThreat 単独では、攻撃価値を確認できた場合と、選択打牌が全 threat target に
    // hard-safe な場合に押す。
    if offense.min_shanten_after_discard == 1 {
        let (mode, reason) =
            if !iishanten_uses_expected_self_tsumo_value(threat, inputs.opponent_reach_count) {
                (PushPullMode::Fold, reasons.iishanten)
            } else if is_valuable_iishanten(&offense, inputs) {
                (PushPullMode::Push, reasons.valuable_iishanten)
            } else if let Some(safe_iishanten) = reasons
                .safe_iishanten
                .filter(|_| inputs.selected_normal_discard_hard_safe_for_all_threat_targets)
            {
                (PushPullMode::Push, safe_iishanten)
            } else if threat == ThreatKind::ActionableOpenHand
                && inputs.selected_normal_discard_open_hand_exact_zero_risk == Some(true)
            {
                (
                    PushPullMode::Push,
                    PushPullReason::ZeroRonRiskIishantenAgainstHighOpenHand,
                )
            } else {
                (PushPullMode::Fold, reasons.iishanten)
            };
        return PushPullDecision { mode, reason };
    }

    // 5. 二向聴以上。通常打牌選択より前の early 判定と同じ helper で決める。
    two_or_more_shanten_decision(
        threat,
        offense.min_shanten_after_discard,
        inputs.selected_normal_discard_hard_safe_for_all_threat_targets,
    )
}

/// 押し引き判断1回につき DEBUG イベントを1件出す opt-in ログ。
///
/// `RUST_LOG=bot_core::push_pull=debug` で有効化する。debug が無効な通常時は
/// ログ用の文字列変換などを一切行わない。全打牌候補は
/// `bot_core::discard_selection=trace` に任せ、ここでは重複出力しない。
///
/// `early_fold_best_shanten_after_discard` は、通常打牌選択より前に
/// [`two_or_more_shanten_fold`] で Fold を確定した場合にその根拠として使った合法打牌候補の
/// 最善向聴。通常経路では `None` で、その局面では `offense` 側が向聴数を持つ。判断が実際に
/// 使った値だけを記録し、ログのために攻撃評価を追加で構築しない。
///
/// `iishanten_reach_ron_risk_*` は単独リーチ × 1向聴の局面で production が求めた exact `R/T`
/// の観測値 ([`PushPullInputs::iishanten_reach_ron_risk`]) で、対象外の局面では `None`。整数の
/// `R` / `T` が source of truth で、`*_percent` は表示専用。選択打牌の `SujiSafetyRank` /
/// `WallRank` は集計用にログのときだけ求め、判断にも exact 値の補完にも使わない。
pub(crate) fn log_push_pull_decision(
    decision: &PushPullDecision,
    inputs: &PushPullInputs,
    context: &GameContext,
    normal_discard: Option<&LegalAction>,
    early_fold_best_shanten_after_discard: Option<i8>,
) {
    if !tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }

    let normal_discard = normal_discard.map(|action| match action {
        LegalAction::Dahai { tile } => tile.to_mjai_string(),
        other => format!("{other:?}"),
    });
    let ron_risk = inputs.iishanten_reach_ron_risk;
    let ron_risk_exact = ron_risk.and_then(|ron_risk| ron_risk.exact);

    tracing::debug!(
        target: LOG_TARGET,
        mode = ?decision.mode,
        reason = ?decision.reason,
        opponent_reach_count = inputs.opponent_reach_count,
        dealer_reacher = inputs.dealer_reacher,
        self_dealer = inputs.self_dealer,
        high_open_hand_threat = inputs.has_actionable_open_hand_threat(),
        only_caution_open_hand_threat = inputs.has_only_caution_open_hand_threats(),
        combined_threat = inputs.has_combined_threat(),
        selected_normal_discard_hard_safe_for_all_threat_targets = inputs.selected_normal_discard_hard_safe_for_all_threat_targets,
        selected_normal_discard_open_hand_exact_zero_risk = ?inputs.selected_normal_discard_open_hand_exact_zero_risk,
        offense_min_shanten_after_discard = ?inputs.offense.map(|offense| offense.min_shanten_after_discard),
        offense_acceptance_total_remaining = ?inputs.offense.map(|offense| offense.acceptance_total_remaining),
        offense_acceptance_type_count = ?inputs.offense.map(|offense| offense.acceptance_type_count),
        offense_iishanten_shape_after_discard = ?inputs.offense.map(|offense| offense.standard_iishanten_shape_after_discard),
        offense_tenpai_tsumo_remaining = ?inputs.offense.and_then(|offense| offense.tenpai_wait_after_discard).map(|wait| wait.tsumo_remaining),
        offense_tenpai_tsumo_type_count = ?inputs.offense.and_then(|offense| offense.tenpai_wait_after_discard).map(|wait| wait.tsumo_type_count),
        offense_tenpai_permanent_furiten = ?inputs.offense.and_then(|offense| offense.tenpai_wait_after_discard).map(|wait| wait.permanent_furiten),
        offense_tenpai_can_ron = ?inputs.offense.and_then(|offense| offense.tenpai_wait_after_discard).and_then(|wait| wait.can_ron),
        offense_tenpai_mode = ?inputs.offense.and_then(|offense| offense.tenpai_offense_value_after_discard).map(|value| value.mode),
        offense_tenpai_value_known = ?inputs.offense.and_then(|offense| offense.tenpai_offense_value_after_discard).map(|value| value.value.is_known()),
        offense_tenpai_average_value = ?inputs.offense.and_then(|offense| offense.tenpai_offense_value_after_discard).and_then(|value| value.value.average_total()),
        offense_tenpai_weighted_total = ?inputs.offense.and_then(|offense| offense.tenpai_offense_weighted_total()),
        offense_strong_tenpai_requirement = ?inputs.offense.and_then(|offense| offense.strong_tenpai_requirement(inputs.dealer_reacher)),
        offense_dora_count_after_discard = ?inputs.offense.map(|offense| offense.dora_count_after_discard),
        offense_red_dora_count_after_discard = ?inputs.offense.map(|offense| offense.red_dora_count_after_discard),
        offense_value_honor_han_proxy_after_discard = ?inputs.offense.map(|offense| offense.value_honor_han_proxy_after_discard),
        offense_simple_value_proxy_after_discard = ?inputs.offense.map(|offense| offense.simple_value_proxy_after_discard()),
        offense_iishanten_prospective_value = ?inputs.offense.and_then(|offense| offense.iishanten_forward_metrics).and_then(|metrics| metrics.prospective_value),
        offense_iishanten_weighted_tenpai_wait_remaining = ?inputs.offense.and_then(|offense| offense.iishanten_forward_metrics).and_then(|metrics| metrics.tenpai_wait).map(|wait| wait.weighted_remaining),
        offense_iishanten_weighted_tenpai_wait_type_count = ?inputs.offense.and_then(|offense| offense.iishanten_forward_metrics).and_then(|metrics| metrics.tenpai_wait).map(|wait| wait.weighted_type_count),
        offense_iishanten_selection_expected_self_tsumo_value = ?inputs.offense.and_then(|offense| offense.iishanten_selection_expected_self_tsumo_value()),
        offense_iishanten_push_pull_expected_self_tsumo_value_until_ryukyoku = ?inputs.offense.and_then(|offense| offense.iishanten_push_pull_expected_self_tsumo_value()),
        offense_iishanten_push_expected_self_tsumo_min = ?iishanten_push_expected_self_tsumo_min(inputs),
        early_fold_best_shanten_after_discard = ?early_fold_best_shanten_after_discard,
        normal_discard = ?normal_discard,
        iishanten_reach_ron_risk_reacher = ?ron_risk.map(|ron_risk| ron_risk.reacher),
        iishanten_reach_ron_risk_exact_available = ?ron_risk.map(|ron_risk| ron_risk.is_exact_available()),
        iishanten_reach_ron_risk_selected_ron_capable_weight = ?ron_risk_exact.map(|exact| exact.selected.ron_capable_weight),
        iishanten_reach_ron_risk_selected_tenpai_weight = ?ron_risk_exact.map(|exact| exact.selected.tenpai_weight),
        iishanten_reach_ron_risk_selected_percent = ?ron_risk_exact.map(|exact| ron_risk_percent(exact.selected)),
        iishanten_reach_ron_risk_minimum_ron_capable_weight = ?ron_risk_exact.map(|exact| exact.minimum.ron_capable_weight),
        iishanten_reach_ron_risk_minimum_tenpai_weight = ?ron_risk_exact.map(|exact| exact.minimum.tenpai_weight),
        iishanten_reach_ron_risk_minimum_percent = ?ron_risk_exact.map(|exact| ron_risk_percent(exact.minimum)),
        iishanten_reach_ron_risk_selected_rank = ?ron_risk_exact.map(|exact| exact.selected_rank),
        iishanten_reach_ron_risk_candidate_count = ?ron_risk_exact.map(|exact| exact.candidate_count),
        iishanten_reach_ron_risk_selected_is_minimum = ?ron_risk_exact.map(|exact| exact.selected_is_minimum),
        iishanten_reach_ron_risk_safer_tied_discard = ?ron_risk_exact.and_then(|exact| exact.safer_tied_discard).map(|(tile, _)| tile.to_mjai_string()),
        iishanten_reach_ron_risk_safer_tied_ron_capable_weight = ?ron_risk_exact.and_then(|exact| exact.safer_tied_discard).map(|(_, evidence)| evidence.ron_capable_weight),
        iishanten_reach_ron_risk_safer_tied_tenpai_weight = ?ron_risk_exact.and_then(|exact| exact.safer_tied_discard).map(|(_, evidence)| evidence.tenpai_weight),
        iishanten_reach_ron_risk_selected_suji_safety_rank = ?ron_risk.and_then(|ron_risk| suji_safety_rank_for(ron_risk.selected_discard, ron_risk.reacher, context)),
        iishanten_reach_ron_risk_selected_wall_rank = ?ron_risk.map(|ron_risk| wall_rank(ron_risk.selected_discard, context)),
        "push-pull decision",
    );
}

// 表示専用の百分率。比較・集計には整数の R / T を使う。
fn ron_risk_percent(evidence: RonRiskEvidence) -> String {
    format!(
        "{:.4}%",
        evidence.ron_capable_weight as f64 * 100.0 / evidence.tenpai_weight as f64
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meld::{Meld, MeldKind};
    use crate::offense_value::{OffenseValue, TenpaiOffenseMode};
    use crate::open_hand_threat::{
        OpenHandThreatDecision, OpenHandThreatLevel, OpenHandThreatReason,
        classify_open_hand_threat,
    };
    use bot_logic::{TenpaiWaitMetric, TileId, TileType};

    fn tile(value: u8) -> TileId {
        TileId::new(value).unwrap()
    }

    // テンパイにならない打牌後の攻撃評価。テンパイ判定に使う待ち facts は持たない。
    fn offense(shanten: i8, remaining: u8, types: usize) -> PushPullOffenseState {
        offense_with_shape(shanten, remaining, types, IishantenShape::Unknown)
    }

    // 打牌後テンパイの攻撃評価。待ち枚数と恒常フリテンだけを指定する。
    fn tenpai_offense(tsumo_remaining: u8, furiten: PermanentFuriten) -> PushPullOffenseState {
        PushPullOffenseState {
            tenpai_wait_after_discard: Some(PushPullTenpaiWaitFacts {
                tsumo_remaining,
                tsumo_type_count: 1,
                permanent_furiten: furiten,
                can_ron: match furiten {
                    PermanentFuriten::No => Some(true),
                    PermanentFuriten::Yes => Some(false),
                    PermanentFuriten::Unknown => None,
                },
            }),
            ..offense(0, tsumo_remaining, 1)
        }
    }

    // 非フリテンの強いテンパイ / 弱いテンパイの境界。
    fn strong_tenpai_offense() -> PushPullOffenseState {
        tenpai_offense(STRONG_TENPAI_MIN_REMAINING, PermanentFuriten::No)
    }

    fn weak_tenpai_offense() -> PushPullOffenseState {
        tenpai_offense(STRONG_TENPAI_MIN_REMAINING - 1, PermanentFuriten::No)
    }

    // 攻撃打点を確定した非フリテンの打牌後テンパイ。全 variant が同じ支払い合計になる待ちとして
    // 加重合計を組み立てる。
    fn valued_tenpai_offense(tsumo_remaining: u8, total: u32) -> PushPullOffenseState {
        PushPullOffenseState {
            tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                mode: TenpaiOffenseMode::Reach,
                value: OffenseValue::Known {
                    weighted_total: u64::from(total) * u64::from(tsumo_remaining),
                    total_remaining: u32::from(tsumo_remaining),
                },
            }),
            ..tenpai_offense(tsumo_remaining, PermanentFuriten::No)
        }
    }

    // 残枚数加重合計だけを指定した非フリテンの打牌後テンパイ。待ち枚数の内訳は判定に使わないので、
    // 加重合計の境界だけを固定したいときに使う。
    fn weighted_total_tenpai_offense(weighted_total: u64) -> PushPullOffenseState {
        PushPullOffenseState {
            tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                mode: TenpaiOffenseMode::Reach,
                value: OffenseValue::Known {
                    weighted_total,
                    total_remaining: 4,
                },
            }),
            ..tenpai_offense(4, PermanentFuriten::No)
        }
    }

    // 攻撃打点を評価したが確定しなかった打牌後テンパイ。
    fn unknown_value_tenpai_offense(
        tsumo_remaining: u8,
        furiten: PermanentFuriten,
    ) -> PushPullOffenseState {
        PushPullOffenseState {
            tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                mode: TenpaiOffenseMode::Reach,
                value: OffenseValue::Unknown,
            }),
            ..tenpai_offense(tsumo_remaining, furiten)
        }
    }

    // 点単位で指定した ExpectedSelfTsumoValue。押し引き側で scale を定義し直さない。
    fn self_tsumo_points(points: u64) -> u64 {
        points * SELF_TSUMO_VALUE_SCALE
    }

    // Push/Fold 用の `UNTIL_RYUKYOKU` ExpectedSelfTsumoValue だけを指定した一向聴の攻撃評価。
    //
    // 判定に使わない前方集計値 (weighted tenpai wait / weighted prospective value と、configured
    // horizon の選択用 ExpectedSelfTsumoValue) はあえて高い値で埋め、Push/Fold 用の値だけで
    // 境界が決まることを固定する。
    fn iishanten_offense_with_expected_self_tsumo_value(
        expected_self_tsumo_value: Option<u64>,
    ) -> PushPullOffenseState {
        PushPullOffenseState {
            iishanten_forward_metrics: Some(ForwardMetrics {
                tenpai_wait: Some(TenpaiWaitMetric {
                    weighted_remaining: u32::MAX,
                    weighted_type_count: u32::MAX,
                    prospective_value: Some(u64::MAX),
                }),
                next_acceptance: None,
                prospective_value: Some(u64::MAX),
                expected_self_tsumo_value: Some(u64::MAX),
            }),
            iishanten_push_pull_expected_self_tsumo_value: expected_self_tsumo_value,
            ..offense_with_shape(1, 16, 5, IishantenShape::Complete)
        }
    }

    fn offense_with_shape(
        shanten: i8,
        remaining: u8,
        types: usize,
        shape: IishantenShape,
    ) -> PushPullOffenseState {
        offense_with_shape_and_proxy(shanten, remaining, types, shape, 0, 0, 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn offense_with_shape_and_proxy(
        shanten: i8,
        remaining: u8,
        types: usize,
        shape: IishantenShape,
        dora: u8,
        red_dora: u8,
        value_honor_han: u8,
    ) -> PushPullOffenseState {
        PushPullOffenseState {
            min_shanten_after_discard: shanten,
            acceptance_total_remaining: remaining,
            acceptance_type_count: types,
            standard_iishanten_shape_after_discard: shape,
            tenpai_wait_after_discard: None,
            tenpai_offense_value_after_discard: None,
            dora_count_after_discard: dora,
            red_dora_count_after_discard: red_dora,
            value_honor_han_proxy_after_discard: value_honor_han,
            iishanten_forward_metrics: None,
            iishanten_push_pull_expected_self_tsumo_value: None,
        }
    }

    fn inputs(
        opponent_reach_count: u8,
        dealer_reacher: bool,
        offense: Option<PushPullOffenseState>,
    ) -> PushPullInputs {
        inputs_with_dealer(opponent_reach_count, dealer_reacher, false, offense)
    }

    fn inputs_with_dealer(
        opponent_reach_count: u8,
        dealer_reacher: bool,
        self_dealer: bool,
        offense: Option<PushPullOffenseState>,
    ) -> PushPullInputs {
        inputs_with_threats(
            opponent_reach_count,
            dealer_reacher,
            self_dealer,
            offense,
            no_threat_facts(),
        )
    }

    fn inputs_with_threats(
        opponent_reach_count: u8,
        dealer_reacher: bool,
        self_dealer: bool,
        offense: Option<PushPullOffenseState>,
        player_threats: [PlayerThreatFacts; 4],
    ) -> PushPullInputs {
        PushPullInputs {
            opponent_reach_count,
            dealer_reacher,
            self_dealer,
            offense,
            player_threats,
            open_hand_threats: classify_open_hand_threats(&player_threats),
            selected_normal_discard_hard_safe_for_all_threat_targets: false,
            selected_normal_discard_open_hand_exact_zero_risk: None,
            iishanten_reach_ron_risk: None,
        }
    }

    // 副露もリーチも無い4席分の facts。
    fn no_threat_facts() -> [PlayerThreatFacts; 4] {
        player_threat_facts_from_context(&GameContext::default())
    }

    // ---- 明確な threat に対する押し引き ----

    fn assert_decision(inputs: &PushPullInputs, mode: PushPullMode, reason: PushPullReason) {
        let decision = decide_push_pull(inputs);
        assert_eq!(decision.mode, mode, "{:?}", inputs.offense);
        assert_eq!(decision.reason, reason, "{:?}", inputs.offense);
    }

    #[test]
    fn no_threat_pushes_without_offense() {
        assert_decision(
            &inputs(0, false, None),
            PushPullMode::Push,
            PushPullReason::NoThreat,
        );
    }

    #[test]
    fn no_threat_pushes_with_any_offense() {
        // threat が無ければ従来どおり通常の攻撃判断を続ける。テンパイの強さも見ない。
        for offense in [
            offense(3, 30, 6),
            offense(2, 20, 4),
            offense(1, 12, 4),
            weak_tenpai_offense(),
            tenpai_offense(2, PermanentFuriten::Yes),
            offense(0, 4, 1),
        ] {
            assert_decision(
                &inputs(0, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::NoThreat,
            );
        }
    }

    #[test]
    fn missing_offense_against_a_reach_folds() {
        // 情報不足で強いテンパイと確認できないため、攻撃継続を推測しない。
        assert_decision(
            &inputs(1, false, None),
            PushPullMode::Fold,
            PushPullReason::MissingOffenseAgainstReach,
        );
    }

    #[test]
    fn strong_tenpai_against_a_reach_pushes() {
        for shanten in [0, -1] {
            let offense = PushPullOffenseState {
                min_shanten_after_discard: shanten,
                ..strong_tenpai_offense()
            };
            assert_decision(
                &inputs(1, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn weak_tenpai_against_a_reach_folds() {
        assert_decision(
            &inputs(1, false, Some(weak_tenpai_offense())),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn the_strong_tenpai_boundary_is_six_live_waits() {
        // 非フリテンは残枚数 6 枚が境界。
        assert!(is_strong_tenpai(
            &tenpai_offense(6, PermanentFuriten::No),
            false
        ));
        assert!(!is_strong_tenpai(
            &tenpai_offense(5, PermanentFuriten::No),
            false
        ));

        assert_decision(
            &inputs(1, false, Some(tenpai_offense(6, PermanentFuriten::No))),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
        assert_decision(
            &inputs(1, false, Some(tenpai_offense(5, PermanentFuriten::No))),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    // ---- 攻撃打点を確定できたテンパイの押し引き ----

    #[test]
    fn the_tenpai_push_boundary_is_the_weighted_total() {
        // 非フリテンで打点を確定できたテンパイは、待ち枚数と打点の両方を含む残枚数加重合計だけで
        // 判定する。旧 policy の代表的な境界 (3900 × 4枚 / 5200 × 3枚) がそのまま境界になる。
        let cases = [
            (2000, 8, PushPullMode::Push),
            (3900, 4, PushPullMode::Push),
            (5200, 3, PushPullMode::Push),
            (7700, 2, PushPullMode::Fold),
            (8000, 2, PushPullMode::Push),
            (12000, 1, PushPullMode::Fold),
            (16000, 1, PushPullMode::Push),
        ];

        for (total, tsumo_remaining, mode) in cases {
            let offense = valued_tenpai_offense(tsumo_remaining, total);
            assert_eq!(
                offense.tenpai_offense_weighted_total(),
                Some(u64::from(total) * u64::from(tsumo_remaining)),
                "{total} x {tsumo_remaining}"
            );
            assert_eq!(
                offense.strong_tenpai_requirement(false),
                Some(StrongTenpaiRequirement::WeightedTotal(
                    TENPAI_PUSH_WEIGHTED_TOTAL_MIN
                )),
                "{total} x {tsumo_remaining}"
            );

            let reason = match mode {
                PushPullMode::Push => PushPullReason::StrongTenpaiAgainstReach,
                _ => PushPullReason::WeakTenpaiAgainstReach,
            };
            assert_decision(&inputs(1, false, Some(offense)), mode, reason);
        }
    }

    #[test]
    fn the_tenpai_push_weighted_total_threshold_is_inclusive() {
        // 15,600 ちょうどは押し側。加重合計は平均へ割り算せずそのまま threshold と比較する。
        let exact = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN);
        let below = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1);

        assert!(is_strong_tenpai(&exact, false));
        assert!(!is_strong_tenpai(&below, false));

        assert_decision(
            &inputs(1, false, Some(exact)),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
        assert_decision(
            &inputs(1, false, Some(below)),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn the_live_wait_count_alone_does_not_decide_a_valued_tenpai() {
        // 待ち枚数が多くても打点が足りなければ押さず、待ちが1枚でも打点が足りれば押す。
        // 旧 policy の 3枚 / 4枚 threshold は使わない。
        let many_waits = valued_tenpai_offense(8, 1000);
        assert_eq!(many_waits.tenpai_offense_weighted_total(), Some(8000));
        assert!(!is_strong_tenpai(&many_waits, false));

        let single_wait = valued_tenpai_offense(1, 16000);
        assert!(is_strong_tenpai(&single_wait, false));
    }

    #[test]
    fn a_dealer_reach_requires_one_and_a_half_times_the_weighted_total() {
        // 他家リーチ者に親が含まれる場合だけ 1.5 倍の threshold を使う。
        let cases = [
            (DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1, false),
            (DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN, true),
        ];

        for (weighted_total, pushes) in cases {
            let offense = weighted_total_tenpai_offense(weighted_total);
            assert_eq!(
                offense.strong_tenpai_requirement(true),
                Some(StrongTenpaiRequirement::WeightedTotal(
                    DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN
                ))
            );
            assert_eq!(is_strong_tenpai(&offense, true), pushes, "{weighted_total}");

            let (mode, reason) = if pushes {
                (PushPullMode::Push, PushPullReason::StrongTenpaiAgainstReach)
            } else {
                (PushPullMode::Fold, PushPullReason::WeakTenpaiAgainstReach)
            };
            assert_decision(&inputs(1, true, Some(offense)), mode, reason);
        }
    }

    #[test]
    fn a_dealer_reach_folds_what_a_non_dealer_reach_pushes() {
        // 同じ手でも親リーチかどうかで結論が変わる代表例。
        let cases = [
            (8000, 2, PushPullMode::Fold),
            (12000, 2, PushPullMode::Push),
            (16000, 1, PushPullMode::Fold),
            (16000, 2, PushPullMode::Push),
            (32000, 1, PushPullMode::Push),
        ];

        for (total, tsumo_remaining, mode) in cases {
            let offense = valued_tenpai_offense(tsumo_remaining, total);
            let reason = match mode {
                PushPullMode::Push => PushPullReason::StrongTenpaiAgainstReach,
                _ => PushPullReason::WeakTenpaiAgainstReach,
            };
            assert_decision(&inputs(1, true, Some(offense)), mode, reason);
        }
    }

    #[test]
    fn a_non_dealer_reach_keeps_the_base_weighted_total_threshold() {
        // 子リーチだけなら 15,600。リーチ者数では threshold を変えない。
        let offense = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN);

        for reach_count in [1, 2, 3] {
            assert_decision(
                &inputs(reach_count, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn multiple_reaches_use_the_dealer_threshold_when_a_dealer_is_among_them() {
        // 複数リーチでも親が1人でも含まれていれば 23,400 を要求する。
        let offense =
            weighted_total_tenpai_offense(DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1);

        for reach_count in [2, 3] {
            assert_decision(
                &inputs(reach_count, true, Some(offense)),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstReach,
            );
            assert_decision(
                &inputs(reach_count, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn a_self_dealer_does_not_change_the_weighted_total_threshold() {
        // 1.5 倍にするのは相手に親リーチ者がいる場合だけで、自分が親かどうかでは変えない。
        let offense = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN);

        for self_dealer in [false, true] {
            assert_decision(
                &inputs_with_dealer(1, false, self_dealer, Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn an_unconfirmed_offense_value_keeps_the_six_live_wait_boundary() {
        // 打点を評価していない場合と、評価しても確定しない場合はどちらも既存 policy のまま。
        // 親リーチでも 6枚 fallback は 1.5 倍しない。
        for offense in [
            tenpai_offense(STRONG_TENPAI_MIN_REMAINING, PermanentFuriten::No),
            unknown_value_tenpai_offense(STRONG_TENPAI_MIN_REMAINING, PermanentFuriten::No),
        ] {
            assert_eq!(offense.tenpai_offense_weighted_total(), None);
            for dealer_reacher in [false, true] {
                assert_eq!(
                    offense.strong_tenpai_requirement(dealer_reacher),
                    Some(StrongTenpaiRequirement::LiveWait(
                        STRONG_TENPAI_MIN_REMAINING
                    ))
                );
                assert!(is_strong_tenpai(&offense, dealer_reacher));
            }
        }

        for offense in [
            tenpai_offense(STRONG_TENPAI_MIN_REMAINING - 1, PermanentFuriten::No),
            unknown_value_tenpai_offense(STRONG_TENPAI_MIN_REMAINING - 1, PermanentFuriten::No),
        ] {
            for dealer_reacher in [false, true] {
                assert!(!is_strong_tenpai(&offense, dealer_reacher));
                assert_decision(
                    &inputs(1, dealer_reacher, Some(offense)),
                    PushPullMode::Fold,
                    PushPullReason::WeakTenpaiAgainstReach,
                );
            }
        }
    }

    #[test]
    fn a_permanent_furiten_tenpai_ignores_the_offense_value() {
        // 恒常フリテンには残枚数加重合計 policy を適用せず、現行の8枚 policy を維持する。
        // 加重合計が threshold を大きく超える手でも、待ちが足りなければ押さない。
        for total in [8000u32, 5200, 1000] {
            let strong = PushPullOffenseState {
                tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                    mode: TenpaiOffenseMode::Reach,
                    value: OffenseValue::Known {
                        weighted_total: u64::from(total) * 8,
                        total_remaining: 8,
                    },
                }),
                ..tenpai_offense(FURITEN_STRONG_TENPAI_MIN_REMAINING, PermanentFuriten::Yes)
            };
            let weak = PushPullOffenseState {
                tenpai_wait_after_discard: tenpai_offense(
                    FURITEN_STRONG_TENPAI_MIN_REMAINING - 1,
                    PermanentFuriten::Yes,
                )
                .tenpai_wait_after_discard,
                ..strong
            };

            for dealer_reacher in [false, true] {
                assert_eq!(
                    strong.strong_tenpai_requirement(dealer_reacher),
                    Some(StrongTenpaiRequirement::LiveWait(
                        FURITEN_STRONG_TENPAI_MIN_REMAINING
                    ))
                );
                assert!(is_strong_tenpai(&strong, dealer_reacher));
                assert!(!is_strong_tenpai(&weak, dealer_reacher));
            }
        }
    }

    #[test]
    fn a_permanent_furiten_tenpai_is_never_pushed_by_the_weighted_total_alone() {
        // 加重合計だけを見れば押せる値でも、恒常フリテンなら7枚待ちでは押さない。
        let offense = PushPullOffenseState {
            tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                mode: TenpaiOffenseMode::Reach,
                value: OffenseValue::Known {
                    weighted_total: DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN * 10,
                    total_remaining: 7,
                },
            }),
            ..tenpai_offense(
                FURITEN_STRONG_TENPAI_MIN_REMAINING - 1,
                PermanentFuriten::Yes,
            )
        };

        assert!(!is_strong_tenpai(&offense, false));
        assert_decision(
            &inputs(1, false, Some(offense)),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn an_unknown_furiten_tenpai_stays_weak_with_any_offense_value() {
        // フリテンを判定できない場合は、打点が確定しても強いテンパイと推測しない。
        let offense = PushPullOffenseState {
            tenpai_offense_value_after_discard: Some(TenpaiOffenseValue {
                mode: TenpaiOffenseMode::Reach,
                value: OffenseValue::Known {
                    weighted_total: 8000 * 20,
                    total_remaining: 20,
                },
            }),
            ..tenpai_offense(20, PermanentFuriten::Unknown)
        };

        for dealer_reacher in [false, true] {
            assert_eq!(offense.strong_tenpai_requirement(dealer_reacher), None);
            assert!(!is_strong_tenpai(&offense, dealer_reacher));
            assert_decision(
                &inputs(1, dealer_reacher, Some(offense)),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn no_threat_pushes_regardless_of_the_offense_value() {
        // threat が無ければ従来どおり押す。打点も待ち枚数も見ない。
        for offense in [
            valued_tenpai_offense(1, 1000),
            valued_tenpai_offense(3, 8000),
            unknown_value_tenpai_offense(1, PermanentFuriten::Yes),
        ] {
            assert_decision(
                &inputs(0, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::NoThreat,
            );
        }
    }

    #[test]
    fn the_furiten_strong_tenpai_boundary_is_eight_live_waits() {
        // 恒常フリテンはロンできずツモ依存になるため、非フリテンより2枚多く要求する。
        assert!(is_strong_tenpai(
            &tenpai_offense(8, PermanentFuriten::Yes),
            false
        ));
        assert!(!is_strong_tenpai(
            &tenpai_offense(7, PermanentFuriten::Yes),
            false
        ));

        assert_decision(
            &inputs(1, false, Some(tenpai_offense(8, PermanentFuriten::Yes))),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
        assert_decision(
            &inputs(1, false, Some(tenpai_offense(7, PermanentFuriten::Yes))),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn an_unknown_furiten_tenpai_is_never_strong() {
        // フリテンを判定できない場合は待ち枚数が十分でも強いテンパイと推測しない。
        for remaining in [6, 8, 20] {
            let offense = tenpai_offense(remaining, PermanentFuriten::Unknown);
            assert!(!is_strong_tenpai(&offense, false));
            assert_decision(
                &inputs(1, false, Some(offense)),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn a_tenpai_without_wait_facts_is_never_strong() {
        // テンパイなのに待ちを構築できない場合も強いテンパイと確認できない。
        let offense = offense(0, 20, 5);
        assert_eq!(offense.tenpai_wait_after_discard, None);
        assert!(!is_strong_tenpai(&offense, false));

        assert_decision(
            &inputs(1, false, Some(offense)),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn the_strong_tenpai_boundary_uses_the_wait_after_discard() {
        // 14枚状態の受け入れではなく、実際に選択された打牌後の待ちで判定する。
        let offense = PushPullOffenseState {
            acceptance_total_remaining: 20,
            acceptance_type_count: 6,
            ..tenpai_offense(3, PermanentFuriten::No)
        };
        assert!(!is_strong_tenpai(&offense, false));

        assert_decision(
            &inputs(1, false, Some(offense)),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_dealer_reach_keeps_the_same_boundary() {
        // 親リーチでも強いテンパイなら押し、弱いテンパイなら降りる。
        assert_decision(
            &inputs(1, true, Some(strong_tenpai_offense())),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
        assert_decision(
            &inputs(1, true, Some(weak_tenpai_offense())),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn multiple_reaches_keep_the_same_boundary() {
        for (reach_count, dealer_reacher) in [(2, false), (2, true), (3, false)] {
            assert_decision(
                &inputs(reach_count, dealer_reacher, Some(strong_tenpai_offense())),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstReach,
            );
            assert_decision(
                &inputs(reach_count, dealer_reacher, Some(weak_tenpai_offense())),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn a_self_dealer_keeps_the_same_boundary() {
        // 自分が親でも境界は変えない。
        assert_decision(
            &inputs_with_dealer(1, false, true, Some(strong_tenpai_offense())),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
        assert_decision(
            &inputs_with_dealer(1, false, true, Some(weak_tenpai_offense())),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn iishanten_without_an_expected_self_tsumo_value_against_a_reach_folds() {
        // 攻撃価値を確認できない一向聴は押さない。旧 strong / complete / dealer / high-value の
        // 一向聴補正へ fallback しない。
        let cases = [
            offense_with_shape(1, 12, 4, IishantenShape::Weak),
            offense_with_shape(1, 8, 2, IishantenShape::Weak),
            offense_with_shape(1, 7, 2, IishantenShape::Weak),
            offense_with_shape(1, 6, 2, IishantenShape::Complete),
            offense_with_shape(1, 8, 2, IishantenShape::Complete),
            offense_with_shape_and_proxy(1, 7, 2, IishantenShape::Weak, 4, 1, 0),
            offense_with_shape_and_proxy(1, 6, 2, IishantenShape::Weak, 6, 1, 2),
        ];

        for offense in cases {
            for self_dealer in [false, true] {
                for (reach_count, dealer_reacher) in [(1, false), (1, true), (2, false)] {
                    assert_decision(
                        &inputs_with_dealer(
                            reach_count,
                            dealer_reacher,
                            self_dealer,
                            Some(offense),
                        ),
                        PushPullMode::Fold,
                        PushPullReason::IishantenAgainstReach,
                    );
                }
            }
        }
    }

    #[test]
    fn the_iishanten_thresholds_stay_on_the_until_ryukyoku_scale() {
        // horizon ごとの threshold は持たない。固定値は UNTIL_RYUKYOKU の尺度のまま。
        assert_eq!(
            IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            self_tsumo_points(1_000)
        );
        assert_eq!(
            DEALER_REACH_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            self_tsumo_points(1_500)
        );
        assert_eq!(
            CAUTION_ONLY_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            self_tsumo_points(750)
        );
    }

    #[test]
    fn the_selection_expected_self_tsumo_value_is_not_compared_with_the_threshold() {
        // threshold と比較するのは UNTIL_RYUKYOKU の Push/Fold 用の値だけで、configured horizon の
        // 選択用の値がどれだけ高くても低くても判定は変わらない。
        let offense = |selection: Option<u64>, push_pull: Option<u64>| PushPullOffenseState {
            iishanten_forward_metrics: Some(ForwardMetrics {
                expected_self_tsumo_value: selection,
                ..ForwardMetrics::default()
            }),
            iishanten_push_pull_expected_self_tsumo_value: push_pull,
            ..offense_with_shape(1, 8, 2, IishantenShape::Complete)
        };
        let threshold = IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN;
        for selection in [None, Some(0), Some(u64::MAX)] {
            let high = offense(selection, Some(threshold));
            assert_eq!(
                high.iishanten_selection_expected_self_tsumo_value(),
                selection
            );
            assert_decision(
                &inputs(1, false, Some(high)),
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstReach,
            );
            for push_pull in [None, Some(threshold - 1)] {
                assert_decision(
                    &inputs(1, false, Some(offense(selection, push_pull))),
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstReach,
                );
            }
        }
    }

    #[test]
    fn the_iishanten_forward_metrics_other_than_the_expected_self_tsumo_value_do_not_decide() {
        // 一向聴の判定に使うのは ExpectedSelfTsumoValue だけ。weighted tenpai wait と
        // weighted prospective value がどれだけ高くても、それだけでは押す根拠にしない。
        let metrics = |prospective_value: Option<u64>| {
            Some(ForwardMetrics {
                tenpai_wait: Some(TenpaiWaitMetric {
                    weighted_remaining: u32::MAX,
                    weighted_type_count: u32::MAX,
                    prospective_value,
                }),
                next_acceptance: None,
                prospective_value,
                expected_self_tsumo_value: None,
            })
        };

        for forward in [metrics(Some(u64::MAX)), metrics(None), None] {
            let offense = PushPullOffenseState {
                iishanten_forward_metrics: forward,
                ..offense_with_shape(1, 8, 2, IishantenShape::Complete)
            };

            for self_dealer in [false, true] {
                for (reach_count, dealer_reacher) in [(1, false), (1, true), (2, false)] {
                    assert_decision(
                        &inputs_with_dealer(
                            reach_count,
                            dealer_reacher,
                            self_dealer,
                            Some(offense),
                        ),
                        PushPullMode::Fold,
                        PushPullReason::IishantenAgainstReach,
                    );
                }
            }

            // threat が無ければ従来どおり Push。集計値で Neutral へ振り分けたりしない。
            assert_decision(
                &inputs(0, false, Some(offense)),
                PushPullMode::Push,
                PushPullReason::NoThreat,
            );
        }
    }

    #[test]
    fn iishanten_against_a_reach_pushes_only_at_or_above_the_expected_self_tsumo_threshold() {
        // 子リーチ1人だけなら threshold は 1000 点で inclusive。
        for (points, mode, reason) in [
            (
                999,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstReach,
            ),
            (
                1_000,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstReach,
            ),
            (
                1_001,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstReach,
            ),
        ] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));

            for self_dealer in [false, true] {
                assert_decision(
                    &inputs_with_dealer(1, false, self_dealer, Some(offense)),
                    mode,
                    reason,
                );
            }
        }
    }

    #[test]
    fn iishanten_against_multiple_reaches_folds_even_with_a_very_high_expected_self_tsumo_value() {
        // リーチ者が2人以上なら、親リーチの有無・自分が親かどうかによらず一向聴から押さない。
        for points in [999, 1_000, 1_500, 100_000] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));
            for (reach_count, dealer_reacher) in [(2, false), (2, true), (3, false), (3, true)] {
                for self_dealer in [false, true] {
                    let inputs =
                        inputs_with_dealer(reach_count, dealer_reacher, self_dealer, Some(offense));
                    assert_decision(
                        &inputs,
                        PushPullMode::Fold,
                        PushPullReason::IishantenAgainstReach,
                    );
                    // 選択打牌が hard-safe でも複数リーチの一向聴に押し例外はない。
                    assert_decision(
                        &with_selected_normal_discard_hard_safe(inputs),
                        PushPullMode::Fold,
                        PushPullReason::IishantenAgainstReach,
                    );
                }
            }
        }
        assert_decision(
            &inputs(
                2,
                false,
                Some(iishanten_offense_with_expected_self_tsumo_value(Some(
                    u64::MAX,
                ))),
            ),
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstReach,
        );
    }

    #[test]
    fn multiple_reaches_have_no_iishanten_expected_self_tsumo_threshold() {
        // 複数リーチの一向聴は threshold を持たず、ログにも Push 基準を出さない。
        for (reach_count, dealer_reacher) in [(2, false), (2, true), (3, false)] {
            let inputs = inputs(reach_count, dealer_reacher, None);
            assert_eq!(iishanten_push_expected_self_tsumo_min(&inputs), None);
        }
        assert_eq!(
            iishanten_push_expected_self_tsumo_min(&inputs(1, false, None)),
            Some(IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN)
        );
        assert_eq!(
            iishanten_push_expected_self_tsumo_min(&inputs(1, true, None)),
            Some(DEALER_REACH_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN)
        );
    }

    #[test]
    fn iishanten_against_a_dealer_reach_requires_one_and_a_half_times_the_threshold() {
        // 親リーチを含む threat では 1500 点を要求する。こちらも inclusive。
        for (points, mode, reason) in [
            (
                1_000,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstReach,
            ),
            (
                1_499,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstReach,
            ),
            (
                1_500,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstReach,
            ),
            (
                1_501,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstReach,
            ),
        ] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));

            for self_dealer in [false, true] {
                assert_decision(
                    &inputs_with_dealer(1, true, self_dealer, Some(offense)),
                    mode,
                    reason,
                );
            }
        }
    }

    #[test]
    fn an_unknown_expected_self_tsumo_value_folds_the_iishanten() {
        // 受け入れも一向聴形も打点 proxy も揃っていても、攻撃価値を確認できなければ押さない。
        let offense = iishanten_offense_with_expected_self_tsumo_value(None);
        let rich_offense = PushPullOffenseState {
            dora_count_after_discard: 6,
            red_dora_count_after_discard: 1,
            value_honor_han_proxy_after_discard: 2,
            ..offense
        };

        for offense in [offense, rich_offense] {
            for self_dealer in [false, true] {
                for (reach_count, dealer_reacher) in [(1, false), (1, true), (2, false)] {
                    assert_decision(
                        &inputs_with_dealer(
                            reach_count,
                            dealer_reacher,
                            self_dealer,
                            Some(offense),
                        ),
                        PushPullMode::Fold,
                        PushPullReason::IishantenAgainstReach,
                    );
                }
            }
        }
    }

    #[test]
    fn no_threat_pushes_the_iishanten_regardless_of_the_expected_self_tsumo_value() {
        // threat が無い局面まで新しい threshold で降ろさない。
        for expected_self_tsumo_value in [None, Some(0), Some(self_tsumo_points(999))] {
            assert_decision(
                &inputs(
                    0,
                    false,
                    Some(iishanten_offense_with_expected_self_tsumo_value(
                        expected_self_tsumo_value,
                    )),
                ),
                PushPullMode::Push,
                PushPullReason::NoThreat,
            );
        }
    }

    #[test]
    fn two_or_more_shanten_does_not_use_the_expected_self_tsumo_value() {
        // 二向聴以上へは接続しない。値が threshold を超えていても従来どおり降りる。
        let offense = PushPullOffenseState {
            min_shanten_after_discard: 2,
            ..iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(12_000)))
        };

        for (reach_count, dealer_reacher) in [(1, false), (1, true)] {
            assert_decision(
                &inputs(reach_count, dealer_reacher, Some(offense)),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstReach,
            );
        }
    }

    #[test]
    fn the_iishanten_policy_never_returns_neutral() {
        // 一向聴の押し引きは Push / Fold の二値で、中間モードを返さない。
        for expected_self_tsumo_value in [
            None,
            Some(0),
            Some(self_tsumo_points(999)),
            Some(self_tsumo_points(1_000)),
            Some(self_tsumo_points(1_499)),
            Some(self_tsumo_points(1_500)),
            Some(u64::MAX),
        ] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(expected_self_tsumo_value);

            for dealer_reacher in [false, true] {
                for reach_count in [0, 1, 2] {
                    let decision =
                        decide_push_pull(&inputs(reach_count, dealer_reacher, Some(offense)));
                    assert_ne!(decision.mode, PushPullMode::Neutral, "{decision:?}");
                }
            }

            let actionable_open_hand = decide_push_pull(&danger_open_hand_inputs(Some(offense)));
            assert_ne!(
                actionable_open_hand.mode,
                PushPullMode::Neutral,
                "{actionable_open_hand:?}"
            );

            let combined = decide_push_pull(&inputs_with_threats(
                1,
                false,
                false,
                Some(offense),
                combined_threat_facts(),
            ));
            assert_ne!(combined.mode, PushPullMode::Neutral, "{combined:?}");
        }
    }

    #[test]
    fn two_or_more_shanten_against_a_reach_folds() {
        for shanten in [2, 3] {
            assert_decision(
                &inputs(1, false, Some(offense(shanten, 30, 6))),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstReach,
            );
        }
    }

    #[test]
    fn the_iishanten_shape_does_not_change_any_branch() {
        // 一向聴形は診断用に保持するだけで、押し引きには影響しない。
        for shape in [
            IishantenShape::Complete,
            IishantenShape::Weak,
            IishantenShape::Headless,
            IishantenShape::Kuttsuki,
            IishantenShape::Unknown,
        ] {
            assert_decision(
                &inputs(1, false, Some(offense_with_shape(1, 8, 2, shape))),
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstReach,
            );
            assert_decision(
                &inputs(1, false, Some(offense_with_shape(2, 20, 4, shape))),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstReach,
            );
            assert_decision(
                &inputs(0, false, Some(offense_with_shape(1, 8, 2, shape))),
                PushPullMode::Push,
                PushPullReason::NoThreat,
            );
        }
    }

    fn table_state_context(
        drawn_tile: Option<TileId>,
        hand_tiles: Vec<TileId>,
        player_id: Option<u8>,
        oya: Option<u8>,
        reached: [bool; 4],
    ) -> GameContext {
        GameContext::from_parts_with_table_state(
            drawn_tile,
            hand_tiles,
            vec![],
            None,
            None,
            Vec::new(),
            player_id,
            oya,
            Default::default(),
            reached,
        )
    }

    #[test]
    fn opponent_reach_count_excludes_self() {
        let context = table_state_context(None, vec![], Some(0), None, [true, true, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert_eq!(inputs.opponent_reach_count, 1);
    }

    #[test]
    fn opponent_reach_count_without_player_id_counts_all() {
        let context = table_state_context(None, vec![], None, None, [true, false, true, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert_eq!(inputs.opponent_reach_count, 2);
    }

    #[test]
    fn dealer_reacher_true_when_oya_is_opponent_reacher() {
        let context =
            table_state_context(None, vec![], Some(0), Some(1), [false, true, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(inputs.dealer_reacher);
    }

    #[test]
    fn dealer_reacher_false_when_self_is_oya() {
        let context =
            table_state_context(None, vec![], Some(0), Some(0), [true, true, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(!inputs.dealer_reacher);
    }

    #[test]
    fn dealer_reacher_false_without_oya() {
        let context = table_state_context(None, vec![], Some(0), None, [false, true, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(!inputs.dealer_reacher);
    }

    #[test]
    fn offense_is_none_without_tiles() {
        let context = table_state_context(None, vec![], Some(0), None, [false, true, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert_eq!(inputs.offense, None);
    }

    #[test]
    fn offense_matches_context_selector() {
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_context(
            Some(tile(116)),
            hand,
            vec![tile(12)],
            Some(TileType::new(27).unwrap()),
            Some(TileType::new(28).unwrap()),
        );

        let inputs = push_pull_inputs_from_context(&context, &[]);
        let offense = inputs.offense.expect("offense should be present");

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let expected = bot_logic::select_best_discard_from_tiles_with_context(
            &tiles,
            context.dora_indicators(),
            context.round_wind(),
            context.seat_wind(),
        )
        .unwrap();

        assert_eq!(
            offense.min_shanten_after_discard,
            expected.min_shanten_after_discard()
        );
        assert_eq!(
            offense.acceptance_total_remaining,
            expected.acceptance_total_remaining()
        );
        assert_eq!(
            offense.acceptance_type_count,
            expected.acceptance_type_count()
        );
    }

    #[test]
    fn offense_matches_visible_tiles_selector() {
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 48, 53, 56, 36]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let mut visible = hand.clone();
        visible.extend([68u8, 69, 70, 71].iter().map(|&value| tile(value)));
        let context = GameContext::from_parts_with_visible_tiles(
            Some(tile(68)),
            hand,
            vec![],
            None,
            None,
            visible,
        );

        let inputs = push_pull_inputs_from_context(&context, &[]);
        let offense = inputs.offense.expect("offense should be present");

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let expected = bot_logic::select_best_discard_from_tiles_with_visible_tiles(
            &tiles,
            context.dora_indicators(),
            context.round_wind(),
            context.seat_wind(),
            context.visible_tiles(),
        )
        .unwrap();

        assert_eq!(
            offense.min_shanten_after_discard,
            expected.min_shanten_after_discard()
        );
        assert_eq!(
            offense.acceptance_total_remaining,
            expected.acceptance_total_remaining()
        );
        assert_eq!(
            offense.acceptance_type_count,
            expected.acceptance_type_count()
        );
    }

    #[test]
    fn with_evaluation_matches_public_inputs() {
        use crate::discard_selection::select_best_normal_discard_evaluation;

        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(tile(116)),
            hand,
            vec![tile(12)],
            Some(TileType::new(27).unwrap()),
            Some(TileType::new(28).unwrap()),
            Vec::new(),
            Some(0),
            Some(1),
            Default::default(),
            [false, true, false, false],
        );

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[]);

        let shared =
            push_pull_inputs_from_context_with_evaluation(&context, evaluation.as_ref(), &[]);
        let public = push_pull_inputs_from_context(&context, &[]);
        assert_eq!(shared, public);
        assert!(shared.offense.is_some());
    }

    #[test]
    fn public_inputs_use_the_normal_discard_selection() {
        // 単独入口の offense も、1向聴限定の weighted tenpai wait を含む通常打牌 selection から
        // 構築する。1手比較だけの best 評価とは別の候補になる局面で固定する。
        use crate::discard_selection::select_best_normal_discard_evaluation;
        use crate::discard_selection::tests::{
            iishanten_wait_context, iishanten_wait_tiles, one_step_best_evaluation,
        };

        let context = iishanten_wait_context();
        let tiles = iishanten_wait_tiles();

        let normal = select_best_normal_discard_evaluation(&context, &tiles, &[]);
        let one_step = one_step_best_evaluation(&context, &tiles);
        assert!(normal.is_some());
        assert_ne!(normal, one_step, "両者が分かれる局面である必要がある");

        let public = push_pull_inputs_from_context(&context, &[]);
        assert_eq!(
            public,
            push_pull_inputs_from_context_with_evaluation(&context, normal.as_ref(), &[]),
        );
        assert_ne!(
            public,
            push_pull_inputs_from_context_with_evaluation(&context, one_step.as_ref(), &[]),
        );
        assert!(public.offense.is_some());
    }

    #[test]
    fn with_evaluation_transcribes_iishanten_shape() {
        use crate::discard_selection::select_best_normal_discard_evaluation;

        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(tile(116)),
            hand,
            vec![tile(12)],
            Some(TileType::new(27).unwrap()),
            Some(TileType::new(28).unwrap()),
            Vec::new(),
            Some(0),
            Some(1),
            Default::default(),
            [false, true, false, false],
        );

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let mut evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[])
            .expect("evaluation should exist");

        for shape in [IishantenShape::Complete, IishantenShape::Unknown] {
            evaluation.standard_iishanten_shape_after_discard = shape;
            let inputs =
                push_pull_inputs_from_context_with_evaluation(&context, Some(&evaluation), &[]);
            let offense = inputs.offense.expect("offense should be present");
            assert_eq!(offense.standard_iishanten_shape_after_discard, shape);
        }
    }

    #[test]
    fn with_evaluation_none_yields_no_offense() {
        let context = table_state_context(None, vec![], Some(0), None, [false, true, false, false]);
        let inputs = push_pull_inputs_from_context_with_evaluation(&context, None, &[]);
        assert_eq!(inputs.offense, None);
        assert_eq!(inputs.opponent_reach_count, 1);
    }

    #[test]
    fn with_evaluation_keeps_reach_count_and_dealer_judgment() {
        use crate::discard_selection::select_best_normal_discard_evaluation;

        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(tile(116)),
            hand,
            vec![],
            None,
            None,
            Vec::new(),
            Some(0),
            Some(1),
            Default::default(),
            [false, true, true, false],
        );
        let before = context.clone();

        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[]);
        let evaluation_before = evaluation.clone();

        let inputs =
            push_pull_inputs_from_context_with_evaluation(&context, evaluation.as_ref(), &[]);

        assert_eq!(inputs.opponent_reach_count, 2);
        assert!(inputs.dealer_reacher);
        // GameContext と evaluation を変更しない。
        assert_eq!(context, before);
        assert_eq!(evaluation, evaluation_before);
    }

    #[test]
    fn does_not_mutate_context() {
        let hand: Vec<_> = [0u8, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 89]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(tile(116)),
            hand,
            vec![tile(12)],
            Some(TileType::new(27).unwrap()),
            Some(TileType::new(28).unwrap()),
            Vec::new(),
            Some(0),
            Some(1),
            Default::default(),
            [false, true, false, false],
        );
        let before = context.clone();

        let _ = push_pull_inputs_from_context(&context, &[]);

        assert_eq!(context, before);
    }

    #[test]
    fn self_dealer_true_when_player_is_oya() {
        let context =
            table_state_context(None, vec![], Some(1), Some(1), [false, false, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(inputs.self_dealer);
    }

    #[test]
    fn self_dealer_false_when_player_is_not_oya() {
        let context =
            table_state_context(None, vec![], Some(1), Some(2), [false, false, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(!inputs.self_dealer);
    }

    #[test]
    fn self_dealer_false_without_player_id() {
        let context =
            table_state_context(None, vec![], None, Some(1), [false, false, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(!inputs.self_dealer);
    }

    #[test]
    fn self_dealer_false_without_oya() {
        let context =
            table_state_context(None, vec![], Some(1), None, [false, false, false, false]);
        let inputs = push_pull_inputs_from_context(&context, &[]);
        assert!(!inputs.self_dealer);
    }

    #[test]
    fn self_dealer_and_dealer_reacher_are_distinct() {
        // 自分が親で子1人がリーチ。
        let dealer_self =
            table_state_context(None, vec![], Some(0), Some(0), [false, true, false, false]);
        let inputs = push_pull_inputs_from_context(&dealer_self, &[]);
        assert!(inputs.self_dealer);
        assert!(!inputs.dealer_reacher);
        assert_eq!(inputs.opponent_reach_count, 1);

        // 自分が子で親がリーチ。
        let dealer_reach =
            table_state_context(None, vec![], Some(0), Some(1), [false, true, false, false]);
        let inputs = push_pull_inputs_from_context(&dealer_reach, &[]);
        assert!(!inputs.self_dealer);
        assert!(inputs.dealer_reacher);
        assert_eq!(inputs.opponent_reach_count, 1);
    }

    #[test]
    fn the_value_proxy_does_not_change_any_branch() {
        // 簡易打点 proxy は診断用に保持するだけで、押し引きには影響しない。
        let cases = [
            (1, PushPullReason::IishantenAgainstReach),
            (2, PushPullReason::TwoOrMoreShantenAgainstReach),
        ];

        for (shanten, reason) in cases {
            for (dora, red, honor) in [(0, 0, 0), (4, 1, 0), (6, 1, 2)] {
                for self_dealer in [false, true] {
                    let offense = offense_with_shape_and_proxy(
                        shanten,
                        8,
                        2,
                        IishantenShape::Weak,
                        dora,
                        red,
                        honor,
                    );
                    assert_decision(
                        &inputs_with_dealer(1, false, self_dealer, Some(offense)),
                        PushPullMode::Fold,
                        reason,
                    );
                }
            }
        }
    }

    // ---- 実局面の攻撃打点が押し引き入力へ届くこと ----

    struct ExactValueTileSource {
        used: [bool; TileId::COUNT],
    }

    impl ExactValueTileSource {
        fn new() -> Self {
            Self {
                used: [false; TileId::COUNT],
            }
        }

        fn tiles(&mut self, strings: &[&str]) -> Vec<TileId> {
            strings.iter().map(|s| self.tile(s)).collect()
        }

        fn tile(&mut self, s: &str) -> TileId {
            let tile_type = TileType::from_mjai_type_str(s.trim_end_matches('r')).unwrap();
            let red = s.ends_with('r');
            let id = TileId::copies(tile_type)
                .find(|id| id.is_red() == red && !self.used[id.index()])
                .expect("同じ物理牌を使い回していない");
            self.used[id.index()] = true;
            id
        }
    }

    // 攻撃打点を確定できる局面で、単独の子リーチを受けた押し引き入力を組み立てる。場風・自風・
    // 履歴依存フリテンを既知にして、ダマでロンできる非フリテンのテンパイにする。
    // 攻撃打点の評価条件のうち、局面ごとに変えたい部分。既定は「未リーチで Reach が合法、
    // 履歴依存フリテンなし」。
    #[derive(Clone, Copy)]
    struct ExactValueSetup {
        reach_legal: bool,
        self_reached: bool,
        /// 親の席。既定はリーチしている player 1 ではない席で、子リーチの局面になる。
        oya: u8,
        history_furiten: bot_logic::HistoryFuritenFacts,
    }

    impl Default for ExactValueSetup {
        fn default() -> Self {
            Self {
                reach_legal: true,
                self_reached: false,
                oya: 3,
                history_furiten: bot_logic::HistoryFuritenFacts {
                    same_turn: Some(false),
                    riichi_missed_win: Some(false),
                },
            }
        }
    }

    fn exact_value_inputs(
        hand: &[&str],
        drawn: &str,
        dora_indicators: &[&str],
        extra_visible: &[&str],
    ) -> PushPullInputs {
        exact_value_inputs_with(
            hand,
            drawn,
            dora_indicators,
            extra_visible,
            ExactValueSetup::default(),
        )
    }

    fn exact_value_inputs_with(
        hand: &[&str],
        drawn: &str,
        dora_indicators: &[&str],
        extra_visible: &[&str],
        setup: ExactValueSetup,
    ) -> PushPullInputs {
        let mut source = ExactValueTileSource::new();
        let hand_tiles = source.tiles(hand);
        let drawn_tile = source.tile(drawn);
        let dora_indicators = source.tiles(dora_indicators);
        let extra_visible = source.tiles(extra_visible);

        let visible: Vec<TileId> = hand_tiles
            .iter()
            .chain([&drawn_tile])
            .chain(dora_indicators.iter())
            .chain(extra_visible.iter())
            .copied()
            .collect();
        let actions: Vec<LegalAction> = hand_tiles
            .iter()
            .chain([&drawn_tile])
            .map(|&tile| LegalAction::Dahai { tile })
            .chain(setup.reach_legal.then_some(LegalAction::Reach))
            .collect();

        let context = GameContext::from_parts_with_table_state(
            Some(drawn_tile),
            hand_tiles,
            dora_indicators,
            TileType::from_mjai_type_str("E").ok(),
            crate::context::seat_wind_for_player(0, setup.oya),
            visible,
            Some(0),
            Some(setup.oya),
            Default::default(),
            [setup.self_reached, true, false, false],
        )
        .with_history_furiten_facts(setup.history_furiten);

        push_pull_inputs_from_context(&context, &actions)
    }

    // 平和 + 断幺 + ドラ2 の 6s 待ち。ダマ 7700 なのでダマのまま押す高打点テンパイ。
    const HIGH_VALUE_HAND: [&str; 13] = [
        "2m", "3m", "4m", "6m", "7m", "8m", "2p", "2p", "3s", "4s", "5s", "4s", "5s",
    ];

    // 3p 嵌張の役なしテンパイ。リーチのみ 1300 点の低打点テンパイになる。
    const LOW_VALUE_HAND: [&str; 13] = [
        "2m", "3m", "4m", "4m", "5m", "6m", "6m", "7m", "8m", "2p", "4p", "9s", "9s",
    ];

    #[test]
    fn a_high_value_tenpai_pushes_with_three_live_waits_in_a_real_hand() {
        // ダマ 7700 の 6s 待ちを3枚まで減らした局面。待ち枚数だけの6枚には届かないが、
        // 加重合計 7700 × 3 = 23,100 が 15,600 以上なので押す。
        let inputs = exact_value_inputs(&HIGH_VALUE_HAND, "N", &["1p"], &["3s", "3s", "3s", "6s"]);
        let offense = inputs.offense.expect("攻撃評価がある");
        let wait = offense
            .tenpai_wait_after_discard
            .expect("テンパイの待ち facts がある");

        assert_eq!(wait.tsumo_remaining, 3);
        assert_eq!(wait.permanent_furiten, PermanentFuriten::No);
        assert_eq!(wait.can_ron, Some(true));
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");
        assert_eq!(value.mode, TenpaiOffenseMode::Damaten);
        assert_eq!(value.value.average_total(), Some(7700));
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(23_100));
        assert!(!inputs.dealer_reacher);
        assert_eq!(
            offense.strong_tenpai_requirement(inputs.dealer_reacher),
            Some(StrongTenpaiRequirement::WeightedTotal(
                TENPAI_PUSH_WEIGHTED_TOTAL_MIN
            ))
        );

        assert_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_high_value_tenpai_folds_with_two_live_waits_in_a_real_hand() {
        // 同じ高打点でも残り2枚なら 7700 × 2 = 15,400 で 15,600 に届かず押さない。
        let inputs = exact_value_inputs(
            &HIGH_VALUE_HAND,
            "N",
            &["1p"],
            &["3s", "3s", "3s", "6s", "6s"],
        );
        let offense = inputs.offense.expect("攻撃評価がある");

        assert_eq!(
            offense
                .tenpai_wait_after_discard
                .expect("テンパイの待ち facts がある")
                .tsumo_remaining,
            2
        );
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(15_400));

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_dealer_reach_folds_the_same_high_value_three_wait_tenpai() {
        // 同じ 7700 × 3 = 23,100 のテンパイでも、親リーチなら 23,400 に届かず押さない。
        // 親リーチ判定は threat facts から入力へ届いた `dealer_reacher` をそのまま使う。
        let inputs = exact_value_inputs_with(
            &HIGH_VALUE_HAND,
            "N",
            &["1p"],
            &["3s", "3s", "3s", "6s"],
            ExactValueSetup {
                oya: 1,
                ..Default::default()
            },
        );
        let offense = inputs.offense.expect("攻撃評価がある");

        assert!(inputs.dealer_reacher);
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(23_100));
        assert_eq!(
            offense.strong_tenpai_requirement(inputs.dealer_reacher),
            Some(StrongTenpaiRequirement::WeightedTotal(
                DEALER_REACH_TENPAI_PUSH_WEIGHTED_TOTAL_MIN
            ))
        );

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_low_value_tenpai_folds_with_four_live_waits_in_a_real_hand() {
        // ダマでは役が無いのでリーチ込みで評価する。リーチのみ 1300 点は4枚待ちでも
        // 1300 × 4 = 5200 にしかならず、旧 policy の4枚 threshold と違って押さない。
        let inputs = exact_value_inputs(&LOW_VALUE_HAND, "N", &[], &[]);
        let offense = inputs.offense.expect("攻撃評価がある");
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");

        assert_eq!(
            offense
                .tenpai_wait_after_discard
                .expect("テンパイの待ち facts がある")
                .tsumo_remaining,
            4
        );
        assert_eq!(value.mode, TenpaiOffenseMode::Reach);
        assert_eq!(value.value.average_total(), Some(1300));
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(5_200));

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_low_value_tenpai_folds_with_three_live_waits_in_a_real_hand() {
        // 同じ低打点で残り3枚ならさらに届かない。
        let inputs = exact_value_inputs(&LOW_VALUE_HAND, "N", &[], &["3p"]);
        let offense = inputs.offense.expect("攻撃評価がある");

        assert_eq!(
            offense
                .tenpai_wait_after_discard
                .expect("テンパイの待ち facts がある")
                .tsumo_remaining,
            3
        );
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(3_900));

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    // 平和 + 断幺 + ドラ1 の 6s 待ち。ダマ 3900 だがリーチ込みなら 7700 で、リーチ1翻の有無で
    // 5200 の境界をまたぐ。
    const REACH_CROSSES_THRESHOLD_HAND: [&str; 13] = [
        "2m", "3m", "4m", "6m", "7m", "8m", "2p", "2p", "3s", "4s", "5s", "4s", "5s",
    ];

    #[test]
    fn an_already_reached_tenpai_is_valued_with_the_reach_han() {
        // 既にリーチしている手には Reach action が出ないが、それはダマ手だからではない。
        // ダマ換算の 3900 ではなくリーチ込みの 7700 で評価し、3枚待ちから押す。
        let inputs = exact_value_inputs_with(
            &REACH_CROSSES_THRESHOLD_HAND,
            "N",
            &["1m"],
            &["3s", "3s", "3s", "6s"],
            ExactValueSetup {
                reach_legal: false,
                self_reached: true,
                ..Default::default()
            },
        );
        let offense = inputs.offense.expect("攻撃評価がある");
        let wait = offense
            .tenpai_wait_after_discard
            .expect("テンパイの待ち facts がある");
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");

        assert_eq!(wait.tsumo_remaining, 3);
        assert_eq!(wait.permanent_furiten, PermanentFuriten::No);

        assert_eq!(value.mode, TenpaiOffenseMode::Reach);
        assert_eq!(value.value.average_total(), Some(7700));
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(23_100));

        assert_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstReach,
        );
    }

    #[test]
    fn an_illegal_reach_before_declaring_stays_damaten() {
        // 同じ手でもまだリーチしていなければダマ手なので、ダマ 3900 のまま評価する。
        // 5200 未満なので3枚待ちでは押さない。
        let inputs = exact_value_inputs_with(
            &REACH_CROSSES_THRESHOLD_HAND,
            "N",
            &["1m"],
            &["3s", "3s", "3s", "6s"],
            ExactValueSetup {
                reach_legal: false,
                ..Default::default()
            },
        );
        let offense = inputs.offense.expect("攻撃評価がある");
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");

        assert_eq!(value.mode, TenpaiOffenseMode::Damaten);
        assert_eq!(value.value.average_total(), Some(3900));
        assert_eq!(offense.tenpai_offense_weighted_total(), Some(11_700));

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_damaten_tenpai_that_cannot_ron_falls_back_to_the_six_live_wait_boundary() {
        // 恒常フリテンではないが、リーチ後の見逃しでロンできないテンパイ。ダマ打点はロン和了を
        // 前提にした値なので、7700 と確定できる手でも攻撃打点としては使わず既存 policy へ落ちる。
        for extra_visible in [
            // 6s 待ち4枚。
            vec!["3s", "3s", "3s"],
            // 6s 待ち3枚。
            vec!["3s", "3s", "3s", "6s"],
        ] {
            let inputs = exact_value_inputs_with(
                &HIGH_VALUE_HAND,
                "N",
                &["1p"],
                &extra_visible,
                ExactValueSetup {
                    reach_legal: false,
                    history_furiten: bot_logic::HistoryFuritenFacts {
                        same_turn: Some(false),
                        riichi_missed_win: Some(true),
                    },
                    ..Default::default()
                },
            );
            let offense = inputs.offense.expect("攻撃評価がある");
            let wait = offense
                .tenpai_wait_after_discard
                .expect("テンパイの待ち facts がある");
            let value = offense
                .tenpai_offense_value_after_discard
                .expect("攻撃打点を評価している");

            assert_eq!(wait.permanent_furiten, PermanentFuriten::No);
            assert_eq!(wait.can_ron, Some(false));
            assert!((3..=4).contains(&wait.tsumo_remaining));

            assert_eq!(value.mode, TenpaiOffenseMode::Damaten);
            assert_eq!(value.value, OffenseValue::Unknown);
            assert_eq!(offense.tenpai_offense_weighted_total(), None);
            assert_eq!(
                offense.strong_tenpai_requirement(inputs.dealer_reacher),
                Some(StrongTenpaiRequirement::LiveWait(
                    STRONG_TENPAI_MIN_REMAINING
                ))
            );

            assert_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstReach,
            );
        }
    }

    #[test]
    fn a_damaten_tenpai_with_unknown_ron_falls_back_to_the_six_live_wait_boundary() {
        // ロン可否が unknown な局面でも、ロンできると推測してダマ打点を使わない。
        let inputs = exact_value_inputs_with(
            &HIGH_VALUE_HAND,
            "N",
            &["1p"],
            &["3s", "3s", "3s"],
            ExactValueSetup {
                reach_legal: false,
                history_furiten: bot_logic::HistoryFuritenFacts {
                    same_turn: None,
                    riichi_missed_win: None,
                },
                ..Default::default()
            },
        );
        let offense = inputs.offense.expect("攻撃評価がある");
        let wait = offense
            .tenpai_wait_after_discard
            .expect("テンパイの待ち facts がある");

        assert_eq!(wait.permanent_furiten, PermanentFuriten::No);
        assert_eq!(wait.can_ron, None);
        assert_eq!(
            offense
                .tenpai_offense_value_after_discard
                .expect("攻撃打点を評価している")
                .value,
            OffenseValue::Unknown
        );
        assert_eq!(
            offense.strong_tenpai_requirement(inputs.dealer_reacher),
            Some(StrongTenpaiRequirement::LiveWait(
                STRONG_TENPAI_MIN_REMAINING
            ))
        );

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_tenpai_without_a_scoring_context_falls_back_to_the_six_live_wait_boundary() {
        // 場風・自風が不明で打点を確定できない局面は、従来どおり6枚が境界になる。
        let mut source = ExactValueTileSource::new();
        let hand_tiles = source.tiles(&LOW_VALUE_HAND);
        let drawn_tile = source.tile("N");
        let actions: Vec<LegalAction> = hand_tiles
            .iter()
            .chain([&drawn_tile])
            .map(|&tile| LegalAction::Dahai { tile })
            .chain([LegalAction::Reach])
            .collect();
        let context = GameContext::from_parts_with_table_state(
            Some(drawn_tile),
            hand_tiles,
            vec![],
            None,
            None,
            Vec::new(),
            Some(0),
            Some(3),
            Default::default(),
            [false, true, false, false],
        )
        .with_history_furiten_facts(bot_logic::HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        });

        let inputs = push_pull_inputs_from_context(&context, &actions);
        let offense = inputs.offense.expect("攻撃評価がある");
        let value = offense
            .tenpai_offense_value_after_discard
            .expect("攻撃打点を評価している");

        assert_eq!(value.value, OffenseValue::Unknown);
        assert_eq!(offense.tenpai_offense_weighted_total(), None);
        assert_eq!(
            offense.strong_tenpai_requirement(inputs.dealer_reacher),
            Some(StrongTenpaiRequirement::LiveWait(
                STRONG_TENPAI_MIN_REMAINING
            ))
        );

        // 待ちは4枚。打点が確定していれば押せる枚数だが、確定しないので降りる。
        assert_eq!(
            offense
                .tenpai_wait_after_discard
                .expect("テンパイの待ち facts がある")
                .tsumo_remaining,
            4
        );
        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    // ---- 副露済み手牌の通常打牌評価が押し引き入力へ届くこと ----

    // 白ポン1組 + 123456m 78p 55s + ツモ N。N を切ると副露込みの通常形テンパイ。
    fn one_meld_context(own_melds: Vec<crate::meld::Meld>) -> GameContext {
        let hand = [0u8, 4, 8, 12, 17, 20, 60, 64, 89, 90]
            .iter()
            .map(|&value| tile(value))
            .collect();
        let mut melds: [Vec<crate::meld::Meld>; 4] = Default::default();
        melds[0] = own_melds;

        GameContext::from_parts_with_melds(
            Some(tile(120)),
            hand,
            vec![],
            None,
            None,
            Vec::new(),
            Some(0),
            Some(3),
            Default::default(),
            [false, true, false, false],
            melds,
        )
    }

    fn one_meld_pon() -> crate::meld::Meld {
        crate::meld::Meld::new(
            crate::meld::MeldKind::Pon,
            vec![tile(124), tile(125), tile(126)],
            Some(tile(124)),
        )
    }

    fn offense_state_from_normal_discard(context: &GameContext) -> PushPullOffenseState {
        offense_state_from_normal_discard_with_actions(context, &[])
    }

    fn offense_state_from_normal_discard_with_actions(
        context: &GameContext,
        legal_actions: &[LegalAction],
    ) -> PushPullOffenseState {
        let tiles: Vec<TileId> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation =
            select_best_normal_discard_evaluation(context, &tiles, legal_actions).unwrap();
        push_pull_inputs_from_context_with_evaluation(context, Some(&evaluation), legal_actions)
            .offense
            .unwrap()
    }

    #[test]
    fn fixed_meld_aware_evaluation_reaches_the_offense_state() {
        let context = one_meld_context(vec![one_meld_pon()]);
        let offense = offense_state_from_normal_discard(&context);

        // 通常打牌評価と同じ副露込みの向聴・受け入れがそのまま届く。
        assert_eq!(offense.min_shanten_after_discard, 0);
        assert_eq!(offense.acceptance_total_remaining, 8);
        assert_eq!(offense.acceptance_type_count, 2);

        // 待ち facts も同じ評価から届く。非フリテンで残枚数 8 枚なので強いテンパイ。
        let wait = offense
            .tenpai_wait_after_discard
            .expect("テンパイの待ち facts がある");
        assert_eq!(wait.tsumo_remaining, 8);
        assert_eq!(wait.tsumo_type_count, 2);
        assert_eq!(wait.permanent_furiten, PermanentFuriten::No);
        // 履歴依存フリテンが unknown な context なので、総合ロン可否も unknown のまま。
        assert_eq!(wait.can_ron, None);

        let inputs = inputs_with_dealer(1, false, false, Some(offense));
        let decision = decide_push_pull(&inputs);
        assert_eq!(decision.mode, PushPullMode::Push);
        assert_eq!(decision.reason, PushPullReason::StrongTenpaiAgainstReach);
    }

    #[test]
    fn own_fixed_meld_value_reaches_the_offense_state() {
        // 白ポン1組。副露の役牌翻が offense state の打点 proxy へ届き、押し引きの判断は変わらない。
        let with_meld = offense_state_from_normal_discard(&one_meld_context(vec![one_meld_pon()]));
        assert_eq!(with_meld.value_honor_han_proxy_after_discard, 1);
        assert_eq!(with_meld.dora_count_after_discard, 0);
        assert_eq!(with_meld.red_dora_count_after_discard, 0);
        assert_eq!(with_meld.simple_value_proxy_after_discard(), 1);

        let decision = decide_push_pull(&inputs_with_dealer(1, false, false, Some(with_meld)));
        assert_eq!(decision.mode, PushPullMode::Push);
        assert_eq!(decision.reason, PushPullReason::StrongTenpaiAgainstReach);
    }

    #[test]
    fn concealed_hand_offense_state_is_unchanged() {
        // 同じ手牌でも副露が無ければ従来どおり二向聴のまま押し引きへ渡る。
        let offense = offense_state_from_normal_discard(&one_meld_context(vec![]));
        assert_eq!(offense.min_shanten_after_discard, 2);

        assert_eq!(offense.tenpai_wait_after_discard, None);

        let decision = decide_push_pull(&inputs_with_dealer(1, false, false, Some(offense)));
        assert_eq!(decision.mode, PushPullMode::Fold);
        assert_eq!(
            decision.reason,
            PushPullReason::TwoOrMoreShantenAgainstReach
        );
    }

    // ここから打牌後の concealed hand の簡易打点 proxy のテスト。
    use bot_logic::{Acceptance, EffectiveShanten, Shanten};

    fn ids(values: &[u8]) -> Vec<TileId> {
        values.iter().map(|&value| tile(value)).collect()
    }

    fn wind(value: u8) -> TileType {
        TileType::new(value).unwrap()
    }

    // 打牌後 proxy 計算で読むのは discard 牌種と discards_red_five だけ。他フィールドはダミー。
    fn proxy_evaluation(discard: TileType, discards_red_five: bool) -> DiscardEvaluation {
        let shanten = EffectiveShanten::Concealed(Shanten {
            standard: 1,
            chiitoitsu: 6,
            kokushi: 13,
        });
        DiscardEvaluation {
            discard,
            count_before_discard: 1,
            shanten_after_discard: shanten,
            acceptance_after_discard: Acceptance {
                current: shanten,
                tiles: Vec::new(),
            },
            shape_penalty: 0,
            floating_tile_value: 0,
            discarded_dora_count: 0,
            discarded_value_honor: bot_logic::ValueHonorKind::None,
            discards_red_five,
            discards_isolated_tile: false,
            standard_iishanten_shape_after_discard: IishantenShape::Unknown,
        }
    }

    fn proxy_context(
        hand: Vec<TileId>,
        dora: Vec<TileId>,
        round_wind: Option<TileType>,
        seat_wind: Option<TileType>,
    ) -> GameContext {
        GameContext::from_parts_with_context(None, hand, dora, round_wind, seat_wind)
    }

    // 5m=type4, 5p=type13, P(白)=type31, E(東)=type27
    fn five_m() -> TileType {
        tile(16).tile_type()
    }
    fn five_p() -> TileType {
        tile(52).tile_type()
    }
    fn haku() -> TileType {
        tile(124).tile_type()
    }
    fn nine_s() -> TileType {
        tile(104).tile_type()
    }

    #[test]
    fn proxy_no_dora_no_red_no_value_honor() {
        // ドラ表示牌なし・赤なし・役牌刻子なし。
        let mut hand = ids(&[0, 4, 8, 12, 20, 24, 28, 32, 36, 40, 44, 48, 56]);
        hand.push(tile(104)); // 捨てる 9s
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 0);
        assert_eq!(proxy.red_dora_count, 0);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    #[test]
    fn proxy_keeps_indicator_dora() {
        // ドラ表示牌 4p、打牌後に通常 5p が残る。
        let mut hand = ids(&[0, 4, 8, 12, 20, 24, 28, 32, 36, 40, 44, 53, 56]);
        hand.push(tile(104));
        let context = proxy_context(hand, ids(&[48]), None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 1);
        assert_eq!(proxy.red_dora_count, 0);
    }

    #[test]
    fn proxy_excludes_discarded_indicator_dora() {
        // ドラ表示牌 4p、実際に通常 5p を捨てるので打牌後には含めない。
        let hand = ids(&[0, 4, 8, 12, 20, 24, 28, 32, 36, 40, 44, 56, 60, 53]);
        let context = proxy_context(hand, ids(&[48]), None, None);
        let evaluation = proxy_evaluation(five_p(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 0);
    }

    #[test]
    fn proxy_keeps_red_five() {
        // 打牌後に赤 5m が残り、他にドラがない。
        let mut hand = ids(&[16, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 48, 56]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 1);
        assert_eq!(proxy.red_dora_count, 1);
    }

    #[test]
    fn proxy_discards_red_five_keeps_black_five() {
        // 通常 5m と赤 5m の両方があり、赤 5m を捨てる。
        let hand = ids(&[16, 17, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 48, 56]);
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(five_m(), true);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.red_dora_count, 0);
    }

    #[test]
    fn proxy_discards_black_five_keeps_red_five() {
        // 通常 5m と赤 5m の両方があり、通常 5m を捨てる。
        let hand = ids(&[16, 17, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 48, 56]);
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(five_m(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.red_dora_count, 1);
    }

    #[test]
    fn proxy_red_five_is_also_indicator_dora() {
        // 打牌後に赤 5p が残り、ドラ表示牌 4p でもある。赤ドラ分を重複加算しない。
        let mut hand = ids(&[52, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 56, 60]);
        hand.push(tile(104));
        let context = proxy_context(hand, ids(&[48]), None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 2);
        assert_eq!(proxy.red_dora_count, 1);
        // simple proxy には 2 だけ加算(赤ドラの重複加算はしない)。
        assert_eq!(
            proxy.dora_count.saturating_add(proxy.value_honor_han_proxy),
            2
        );
    }

    #[test]
    fn proxy_multiple_same_indicator_dora() {
        // ドラ表示牌 4p が2枚、打牌後に通常 5p が残る。
        let mut hand = ids(&[53, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 56, 60]);
        hand.push(tile(104));
        let context = proxy_context(hand, ids(&[48, 49]), None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 2);
    }

    #[test]
    fn proxy_dragon_triplet_without_winds() {
        // 白白白。三元牌は風情報が無くても1として数える。
        let mut hand = ids(&[124, 125, 126, 0, 4, 8, 20, 24, 28, 32, 36, 40]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 1);
    }

    #[test]
    fn proxy_round_wind_triplet() {
        // 東東東、場風=東・自風=南。
        let mut hand = ids(&[108, 109, 110, 0, 4, 8, 20, 24, 28, 32, 36, 40]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], Some(wind(27)), Some(wind(28)));
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 1);
    }

    #[test]
    fn proxy_seat_wind_triplet() {
        // 西西西、場風=南・自風=西。
        let mut hand = ids(&[116, 117, 118, 0, 4, 8, 20, 24, 28, 32, 36, 40]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], Some(wind(28)), Some(wind(29)));
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 1);
    }

    #[test]
    fn proxy_double_wind_triplet() {
        // 東東東、場風=東・自風=東。連風牌は2。
        let mut hand = ids(&[108, 109, 110, 0, 4, 8, 20, 24, 28, 32, 36, 40]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], Some(wind(27)), Some(wind(27)));
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 2);
    }

    #[test]
    fn proxy_pair_is_not_counted() {
        // 白白(対子)は数えない。
        let mut hand = ids(&[124, 125, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    #[test]
    fn proxy_four_copies_counted_once() {
        // 白白白白でも刻子・槓子候補1組として一度だけ。
        let mut hand = ids(&[124, 125, 126, 127, 0, 4, 8, 20, 24, 28, 32]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 1);
    }

    #[test]
    fn proxy_four_copies_discard_one_keeps_triplet() {
        // 打牌前 白白白白、白を1枚切ると打牌後は白白白。
        let hand = ids(&[124, 125, 126, 127, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44]);
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(haku(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 1);
    }

    #[test]
    fn proxy_triplet_discard_one_becomes_pair() {
        // 打牌前 白白白、白を1枚切ると打牌後は白白。
        let hand = ids(&[124, 125, 126, 0, 4, 8, 20, 24, 28, 32, 36, 40, 44, 48]);
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(haku(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    #[test]
    fn proxy_wind_triplet_with_unknown_winds_is_zero() {
        // 東東東、場風・自風とも不明。推測せず数えない。
        let mut hand = ids(&[108, 109, 110, 0, 4, 8, 20, 24, 28, 32, 36, 40]);
        hand.push(tile(104));
        let context = proxy_context(hand, vec![], None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    #[test]
    fn proxy_composite() {
        // 打牌後: 表示牌ドラ2枚分(赤5p+通常5p, 表示牌 4p)、赤ドラ1枚、白刻子。
        let mut hand = ids(&[52, 53, 124, 125, 126, 0, 4, 8, 20, 24, 28, 32]);
        hand.push(tile(104));
        let context = proxy_context(hand, ids(&[48]), None, None);
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 3);
        assert_eq!(proxy.red_dora_count, 1);
        assert_eq!(proxy.value_honor_han_proxy, 1);
        assert_eq!(
            proxy.dora_count.saturating_add(proxy.value_honor_han_proxy),
            4
        );
    }

    // ---- 自分の fixed meld が簡易打点 proxy へ反映されること ----

    fn meld(kind: MeldKind, tiles: &[u8]) -> Meld {
        let tiles = ids(tiles);
        let called_tile = kind.is_open().then(|| tiles[0]);
        Meld::new(kind, tiles, called_tile)
    }

    fn melds_at(player: usize, melds: Vec<Meld>) -> [Vec<Meld>; 4] {
        let mut all: [Vec<Meld>; 4] = Default::default();
        all[player] = melds;
        all
    }

    // 打牌する 9s と、ドラ・役牌にならない filler だけの concealed hand。`extra` で打点要素を足す。
    fn plain_hand_with(extra: &[u8]) -> Vec<TileId> {
        let mut hand = ids(extra);
        hand.extend(ids(&[0, 4, 20, 24, 36, 40, 44, 56, 60, 64]));
        hand.push(tile(104));
        hand
    }

    // fixed meld を持つ proxy 用 context。fixed meld の物理牌は実局面と同じく visible tiles にも入れ、
    // そこから二重に数えないことを同時に固定する。
    fn proxy_meld_context(
        hand: Vec<TileId>,
        dora: Vec<TileId>,
        round_wind: Option<TileType>,
        seat_wind: Option<TileType>,
        player_id: Option<u8>,
        melds: [Vec<Meld>; 4],
    ) -> GameContext {
        let visible_tiles: Vec<TileId> = melds
            .iter()
            .flatten()
            .flat_map(|meld| meld.tiles().to_vec())
            .collect();

        GameContext::from_parts_with_melds(
            None,
            hand,
            dora,
            round_wind,
            seat_wind,
            visible_tiles,
            player_id,
            None,
            Default::default(),
            [false; 4],
            melds,
        )
    }

    #[test]
    fn proxy_without_fixed_melds_counts_the_concealed_hand_only() {
        // ドラ表示牌 3m、concealed に 4m 1枚・赤5p・白刻子。fixed meld が無ければ従来どおり。
        let hand = plain_hand_with(&[12, 52, 124, 125, 126]);
        let context = proxy_meld_context(hand, ids(&[8]), None, None, Some(0), Default::default());
        let evaluation = proxy_evaluation(nine_s(), false);

        let concealed = concealed_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(concealed.dora_count, 2);
        assert_eq!(concealed.red_dora_count, 1);
        assert_eq!(concealed.value_honor_han_proxy, 1);
        assert_eq!(
            offense_value_proxy_after_discard(&context, &evaluation),
            concealed
        );
    }

    #[test]
    fn proxy_counts_indicator_dora_in_a_fixed_meld() {
        // ドラ表示牌 3m。concealed の 4m 1枚に、自分の 4m ポン3枚が加算される。
        let context = proxy_meld_context(
            plain_hand_with(&[15]),
            ids(&[8]),
            None,
            None,
            Some(0),
            melds_at(0, vec![meld(MeldKind::Pon, &[12, 13, 14])]),
        );
        let evaluation = proxy_evaluation(nine_s(), false);

        let concealed = concealed_value_proxy_after_discard(&context, &evaluation);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(concealed.dora_count, 1);
        assert_eq!(proxy.dora_count, 4);
        assert_eq!(proxy.red_dora_count, 0);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    #[test]
    fn proxy_counts_red_dora_in_a_fixed_meld_without_double_counting() {
        // 赤5m を含むチー。ドラ総数へ1、赤ドラへ1で、簡易 proxy では赤ドラを再加算しない。
        let context = proxy_meld_context(
            plain_hand_with(&[]),
            vec![],
            None,
            None,
            Some(0),
            melds_at(0, vec![meld(MeldKind::Chi, &[12, 16, 21])]),
        );
        let evaluation = proxy_evaluation(nine_s(), false);
        let proxy = offense_value_proxy_after_discard(&context, &evaluation);

        assert_eq!(proxy.dora_count, 1);
        assert_eq!(proxy.red_dora_count, 1);
        assert_eq!(proxy.value_honor_han_proxy, 0);

        let offense =
            push_pull_inputs_from_context_with_evaluation(&context, Some(&evaluation), &[])
                .offense
                .expect("offense should be present");
        assert_eq!(offense.dora_count_after_discard, 1);
        assert_eq!(offense.red_dora_count_after_discard, 1);
        assert_eq!(offense.simple_value_proxy_after_discard(), 1);
    }

    #[test]
    fn proxy_counts_a_dragon_pon_as_one_han() {
        let context = proxy_meld_context(
            plain_hand_with(&[]),
            vec![],
            None,
            None,
            Some(0),
            melds_at(0, vec![meld(MeldKind::Pon, &[124, 125, 126])]),
        );
        let proxy = offense_value_proxy_after_discard(&context, &proxy_evaluation(nine_s(), false));

        assert_eq!(proxy.value_honor_han_proxy, 1);
        assert_eq!(proxy.dora_count, 0);
    }

    #[test]
    fn proxy_counts_a_double_wind_pon_as_two_han() {
        // 東場・東家の東ポン。自風は `oya` からではなく既知の `GameContext::seat_wind()` から取る。
        let context = proxy_meld_context(
            plain_hand_with(&[]),
            vec![],
            Some(wind(27)),
            Some(wind(27)),
            Some(0),
            melds_at(0, vec![meld(MeldKind::Pon, &[108, 109, 110])]),
        );
        let proxy = offense_value_proxy_after_discard(&context, &proxy_evaluation(nine_s(), false));

        assert_eq!(proxy.value_honor_han_proxy, 2);
        assert_eq!(
            player_threat_facts_from_context(&context)[0].seat_wind,
            None
        );
    }

    #[test]
    fn proxy_counts_every_tile_of_an_ankan_and_keeps_it_out_of_open_meld_facts() {
        // ドラ表示牌 3m の 4m 暗槓。物理牌4枚ぶん数え、相手向けの open meld facts は変えない。
        let context = proxy_meld_context(
            plain_hand_with(&[]),
            ids(&[8]),
            None,
            None,
            Some(0),
            melds_at(0, vec![meld(MeldKind::Ankan, &[12, 13, 14, 15])]),
        );
        let proxy = offense_value_proxy_after_discard(&context, &proxy_evaluation(nine_s(), false));
        assert_eq!(proxy.dora_count, 4);

        let facts = player_threat_facts_from_context(&context)[0];
        assert_eq!(facts.meld_dora_count, 4);
        assert_eq!(facts.open_meld_dora_count, 0);
        assert_eq!(facts.open_visible_han_proxy(), 0);
    }

    #[test]
    fn proxy_counts_an_ankan_value_honor_but_open_facts_do_not() {
        let context = proxy_meld_context(
            plain_hand_with(&[]),
            vec![],
            None,
            None,
            Some(0),
            melds_at(0, vec![meld(MeldKind::Ankan, &[124, 125, 126, 127])]),
        );
        let proxy = offense_value_proxy_after_discard(&context, &proxy_evaluation(nine_s(), false));
        assert_eq!(proxy.value_honor_han_proxy, 1);

        let facts = player_threat_facts_from_context(&context)[0];
        assert_eq!(facts.value_honor_melds.confirmed_han(), 1);
        assert_eq!(facts.open_value_honor_melds.confirmed_han(), 0);
    }

    #[test]
    fn proxy_adds_concealed_and_fixed_meld_contributions_once() {
        // concealed: 4m 1枚 + 赤5p + 白刻子。fixed meld: 4m ポン + 赤5m を含むチー + 東ポン。
        // 場風 E・自風 S なので東ポンは1翻。
        let context = proxy_meld_context(
            plain_hand_with(&[15, 52, 124, 125, 126]),
            ids(&[8]),
            Some(wind(27)),
            Some(wind(28)),
            Some(0),
            melds_at(
                0,
                vec![
                    meld(MeldKind::Pon, &[12, 13, 14]),
                    meld(MeldKind::Chi, &[16, 21, 25]),
                    meld(MeldKind::Pon, &[108, 109, 110]),
                ],
            ),
        );
        let evaluation = proxy_evaluation(nine_s(), false);

        let concealed = concealed_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(concealed.dora_count, 2);
        assert_eq!(concealed.red_dora_count, 1);
        assert_eq!(concealed.value_honor_han_proxy, 1);

        let proxy = offense_value_proxy_after_discard(&context, &evaluation);
        assert_eq!(proxy.dora_count, 2 + 3 + 1);
        assert_eq!(proxy.red_dora_count, 1 + 1);
        assert_eq!(proxy.value_honor_han_proxy, 1 + 1);
    }

    #[test]
    fn proxy_does_not_guess_an_unknown_wind_of_a_fixed_meld() {
        // 東ポン。場風・自風とも不明なら数えず、場風だけ確定していればその1翻だけ数える。
        let melds = || melds_at(0, vec![meld(MeldKind::Pon, &[108, 109, 110])]);
        let evaluation = proxy_evaluation(nine_s(), false);

        let unknown =
            proxy_meld_context(plain_hand_with(&[]), vec![], None, None, Some(0), melds());
        assert_eq!(
            offense_value_proxy_after_discard(&unknown, &evaluation).value_honor_han_proxy,
            0
        );

        let round_wind_only = proxy_meld_context(
            plain_hand_with(&[]),
            vec![],
            Some(wind(27)),
            None,
            Some(0),
            melds(),
        );
        assert_eq!(
            offense_value_proxy_after_discard(&round_wind_only, &evaluation).value_honor_han_proxy,
            1
        );
    }

    #[test]
    fn proxy_ignores_melds_when_the_own_seat_is_unknown() {
        // `player_id` が不明なら player 0 を自分と仮定せず、確認できない fixed meld を数えない。
        let evaluation = proxy_evaluation(nine_s(), false);
        let unknown_seat = proxy_meld_context(
            plain_hand_with(&[]),
            ids(&[8]),
            None,
            None,
            None,
            melds_at(
                0,
                vec![
                    meld(MeldKind::Pon, &[12, 13, 14]),
                    meld(MeldKind::Pon, &[124, 125, 126]),
                ],
            ),
        );
        let proxy = offense_value_proxy_after_discard(&unknown_seat, &evaluation);
        assert_eq!(proxy.dora_count, 0);
        assert_eq!(proxy.value_honor_han_proxy, 0);

        // 自分の席が分かっていても、他家の fixed meld は自分の打点にならない。
        let opponent_meld = proxy_meld_context(
            plain_hand_with(&[]),
            ids(&[8]),
            None,
            None,
            Some(0),
            melds_at(
                1,
                vec![
                    meld(MeldKind::Pon, &[12, 13, 14]),
                    meld(MeldKind::Pon, &[124, 125, 126]),
                ],
            ),
        );
        let proxy = offense_value_proxy_after_discard(&opponent_meld, &evaluation);
        assert_eq!(proxy.dora_count, 0);
        assert_eq!(proxy.value_honor_han_proxy, 0);
    }

    // 実戦寄りの14枚 context。ドラ・場風を持たせて proxy が非ゼロになり得る。
    fn proxy_realistic_context() -> GameContext {
        let hand: Vec<_> = ids(&[0, 4, 8, 12, 17, 20, 24, 28, 32, 36, 40, 44, 108]);
        GameContext::from_parts_with_table_state(
            Some(tile(109)),
            hand,
            ids(&[12]),
            Some(wind(27)),
            Some(wind(27)),
            Vec::new(),
            Some(0),
            Some(1),
            Default::default(),
            [false, true, false, false],
        )
    }

    #[test]
    fn with_evaluation_transcribes_value_proxy() {
        let context = proxy_realistic_context();
        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[])
            .expect("evaluation should exist");
        let expected = offense_value_proxy_after_discard(&context, &evaluation);

        let inputs =
            push_pull_inputs_from_context_with_evaluation(&context, Some(&evaluation), &[]);
        let offense = inputs.offense.expect("offense should be present");

        assert_eq!(offense.dora_count_after_discard, expected.dora_count);
        assert_eq!(
            offense.red_dora_count_after_discard,
            expected.red_dora_count
        );
        assert_eq!(
            offense.value_honor_han_proxy_after_discard,
            expected.value_honor_han_proxy
        );
        assert_eq!(
            offense.simple_value_proxy_after_discard(),
            expected
                .dora_count
                .saturating_add(expected.value_honor_han_proxy)
        );
    }

    #[test]
    fn public_helper_matches_with_evaluation_value_proxy() {
        let context = proxy_realistic_context();
        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[]);

        let public = push_pull_inputs_from_context(&context, &[]);
        let shared =
            push_pull_inputs_from_context_with_evaluation(&context, evaluation.as_ref(), &[]);
        assert_eq!(public, shared);

        let public_offense = public.offense.expect("offense should be present");
        let shared_offense = shared.offense.expect("offense should be present");
        assert_eq!(
            public_offense.dora_count_after_discard,
            shared_offense.dora_count_after_discard
        );
        assert_eq!(
            public_offense.red_dora_count_after_discard,
            shared_offense.red_dora_count_after_discard
        );
        assert_eq!(
            public_offense.value_honor_han_proxy_after_discard,
            shared_offense.value_honor_han_proxy_after_discard
        );
        assert_eq!(
            public_offense.simple_value_proxy_after_discard(),
            shared_offense.simple_value_proxy_after_discard()
        );
    }

    #[test]
    fn the_value_proxy_never_changes_a_decision() {
        // 同じ向聴数・受け入れ・一向聴形・親情報で proxy だけを変えても判定は変わらない。
        let cases = [
            // (opponent_reach, dealer_reacher, self_dealer, shanten, remaining, types, shape)
            (0u8, false, false, 1i8, 7u8, 2usize, IishantenShape::Weak), // threat なし
            (1, false, false, 0, 4, 1, IishantenShape::Unknown),         // テンパイ(単独子リーチ)
            (1, true, false, 0, 4, 1, IishantenShape::Unknown),          // テンパイ(親リーチ)
            (2, false, false, 0, 4, 1, IishantenShape::Unknown),         // テンパイ(複数リーチ)
            (1, false, false, 1, 8, 2, IishantenShape::Weak),            // 受け入れの広い一向聴
            (1, false, false, 1, 6, 2, IishantenShape::Complete),        // 完全一向聴
            (1, false, true, 1, 7, 2, IishantenShape::Weak),             // 自分が親の一向聴
            (1, true, false, 1, 7, 2, IishantenShape::Weak),             // 親リーチへの一向聴
            (2, false, false, 1, 7, 2, IishantenShape::Weak),            // 複数リーチへの一向聴
            (1, false, false, 2, 20, 4, IishantenShape::Unknown),        // 二向聴以上
        ];

        for (reach, dealer_reacher, self_dealer, shanten, remaining, types, shape) in cases {
            let low = offense_with_shape_and_proxy(shanten, remaining, types, shape, 0, 0, 0);
            let high = offense_with_shape_and_proxy(shanten, remaining, types, shape, 6, 1, 2);
            let a = inputs_with_dealer(reach, dealer_reacher, self_dealer, Some(low));
            let b = inputs_with_dealer(reach, dealer_reacher, self_dealer, Some(high));
            assert_eq!(
                decide_push_pull(&a),
                decide_push_pull(&b),
                "{reach} {dealer_reacher} {self_dealer} {shanten} {remaining} {types} {shape:?}"
            );
        }
    }

    #[test]
    fn value_proxy_does_not_mutate_context_or_evaluation() {
        let context = proxy_realistic_context();
        let context_before = context.clone();
        let tiles: Vec<_> = context
            .hand_tiles()
            .iter()
            .copied()
            .chain(context.drawn_tile())
            .collect();
        let evaluation = select_best_normal_discard_evaluation(&context, &tiles, &[])
            .expect("evaluation should exist");
        let evaluation_before = evaluation.clone();

        let _ = offense_value_proxy_after_discard(&context, &evaluation);
        let _ = push_pull_inputs_from_context_with_evaluation(&context, Some(&evaluation), &[]);

        assert_eq!(context, context_before);
        assert_eq!(evaluation, evaluation_before);
    }

    // ---- 軽量 threat facts を押し引き入力へ渡す ----

    // player 1 が白ポンだけを持ち、リーチ者がいない4席分の facts。
    fn opponent_meld_facts() -> [PlayerThreatFacts; 4] {
        player_threat_facts_from_context(&opponent_meld_context([false; 4]))
    }

    fn opponent_meld_context(reached: [bool; 4]) -> GameContext {
        let mut melds: [Vec<crate::meld::Meld>; 4] = Default::default();
        melds[1] = vec![one_meld_pon()];

        GameContext::from_parts_with_melds(
            None,
            vec![],
            vec![],
            None,
            None,
            Vec::new(),
            Some(0),
            Some(0),
            Default::default(),
            reached,
            melds,
        )
    }

    #[test]
    fn threat_facts_reach_the_push_pull_inputs() {
        let context = opponent_meld_context([false, false, false, true]);
        let inputs = push_pull_inputs_from_context(&context, &[]);

        assert_eq!(
            inputs.player_threats,
            player_threat_facts_from_context(&context)
        );
        assert_eq!(inputs.player_threats[1].open_meld_count, 1);
        assert_eq!(inputs.player_threats[1].value_honor_melds.confirmed, 1);
        assert!(inputs.player_threats[3].reached);
    }

    #[test]
    fn threat_facts_entry_point_matches_the_context_entry_point() {
        let context = opponent_meld_context([false, false, false, true]);
        let facts = player_threat_facts_from_context(&context);

        assert_eq!(
            push_pull_inputs_from_threat_facts(&context, facts, None, None, None, None, &[]),
            push_pull_inputs_from_context_with_evaluation(&context, None, &[])
        );
    }

    #[test]
    fn reach_inputs_are_derived_from_the_threat_facts() {
        // player_id / oya / reached のあらゆる組み合わせで、既存のリーチ情報と一致する。
        let reach_patterns = [
            [false, false, false, false],
            [true, false, false, false],
            [false, true, false, false],
            [true, true, false, false],
            [false, true, true, false],
            [true, true, true, true],
        ];

        for player_id in [None, Some(0), Some(2)] {
            for oya in [None, Some(0), Some(1)] {
                for reached in reach_patterns {
                    let context = table_state_context(None, vec![], player_id, oya, reached);
                    let inputs = push_pull_inputs_from_context(&context, &[]);
                    let reached_opponents = context.reached_opponents();

                    assert_eq!(
                        inputs.opponent_reach_count,
                        reached_opponents.len() as u8,
                        "{player_id:?} {oya:?} {reached:?}"
                    );
                    assert_eq!(
                        inputs.dealer_reacher,
                        oya.is_some_and(|oya| reached_opponents.contains(&usize::from(oya))),
                        "{player_id:?} {oya:?} {reached:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn threat_facts_do_not_change_any_decision() {
        // 副露 facts の有無だけを変えても、mode / reason は既存のまま。
        let facts = opponent_meld_facts();
        assert_eq!(facts[1].open_meld_count, 1);
        assert_eq!(facts[1].value_honor_melds.confirmed, 1);
        assert_eq!(reached_opponent_count(&facts), 0);
        assert_ne!(facts, no_threat_facts());

        let offenses = [
            None,
            Some(offense(0, 4, 1)),
            Some(offense_with_shape(1, 8, 2, IishantenShape::Weak)),
            Some(offense_with_shape(1, 6, 2, IishantenShape::Complete)),
            Some(offense_with_shape(1, 5, 1, IishantenShape::Weak)),
            Some(offense(2, 20, 4)),
        ];
        // (opponent_reach_count, dealer_reacher, self_dealer)
        let seats = [
            (0u8, false, false),
            (1, false, false),
            (1, true, false),
            (1, false, true),
            (2, false, false),
            (2, true, false),
        ];

        for offense in offenses {
            for (reach, dealer_reacher, self_dealer) in seats {
                let plain = inputs_with_dealer(reach, dealer_reacher, self_dealer, offense);
                let melded =
                    inputs_with_threats(reach, dealer_reacher, self_dealer, offense, facts);
                assert_eq!(
                    decide_push_pull(&plain),
                    decide_push_pull(&melded),
                    "{reach} {dealer_reacher} {self_dealer} {offense:?}"
                );
            }
        }
    }

    #[test]
    fn present_open_hands_still_push() {
        // Present に留まる副露相手は threat に数えない。従来どおり NoThreat → Push。
        let facts = opponent_meld_facts();
        assert!(!has_actionable_open_hand_threat(
            &classify_open_hand_threats(&facts)
        ));

        for offense in [None, Some(offense(2, 20, 4)), Some(weak_tenpai_offense())] {
            let decision = decide_push_pull(&inputs_with_threats(0, false, false, offense, facts));
            assert_eq!(decision.mode, PushPullMode::Push);
            assert_eq!(decision.reason, PushPullReason::NoThreat);
        }
    }

    // ---- actionable OpenHandThreat に対する押し引き ----

    // ドラも役牌も含まない Chi。
    fn chi_meld() -> crate::meld::Meld {
        crate::meld::Meld::new(
            crate::meld::MeldKind::Chi,
            vec![tile(0), tile(4), tile(8)],
            Some(tile(0)),
        )
    }

    // ドラも役牌も含まない暗槓。
    fn ankan_meld() -> crate::meld::Meld {
        crate::meld::Meld::new(
            crate::meld::MeldKind::Ankan,
            vec![tile(12), tile(13), tile(14), tile(15)],
            None,
        )
    }

    // 指定席が Chi を `count` 個持つ4席分の facts。自分は player 0 で親も player 0。
    fn open_meld_facts_of(
        player: usize,
        count: usize,
        reached: [bool; 4],
        player_id: Option<u8>,
    ) -> [PlayerThreatFacts; 4] {
        meld_facts_of(
            player,
            (0..count).map(|_| chi_meld()).collect(),
            reached,
            player_id,
        )
    }

    // 指定席が `player_melds` を持つ4席分の facts。自分は player 0 で親も player 0。
    fn meld_facts_of(
        player: usize,
        player_melds: Vec<crate::meld::Meld>,
        reached: [bool; 4],
        player_id: Option<u8>,
    ) -> [PlayerThreatFacts; 4] {
        let mut melds: [Vec<crate::meld::Meld>; 4] = Default::default();
        melds[player] = player_melds;

        let context = GameContext::from_parts_with_melds(
            None,
            vec![],
            vec![],
            None,
            None,
            Vec::new(),
            player_id,
            Some(0),
            Default::default(),
            reached,
            melds,
        );
        player_threat_facts_from_context(&context)
    }

    // player 1 が3副露で Danger になる facts。リーチ者はいない。
    fn danger_open_hand_facts() -> [PlayerThreatFacts; 4] {
        open_meld_facts_of(1, 3, [false; 4], Some(0))
    }

    // player 1 が公開副露1つかつ河12枚で Caution になる facts。
    fn late_one_meld_caution_facts() -> [PlayerThreatFacts; 4] {
        let mut facts = open_meld_facts_of(1, 1, [false; 4], Some(0));
        facts[1].discard_count = 12;
        facts
    }

    fn late_one_meld_caution_inputs(offense: Option<PushPullOffenseState>) -> PushPullInputs {
        inputs_with_threats(0, false, false, offense, late_one_meld_caution_facts())
    }

    // player 1 が暗槓1つかつ河12枚で Caution になる facts。公開副露は持たない。
    fn late_single_ankan_caution_facts() -> [PlayerThreatFacts; 4] {
        let mut facts = meld_facts_of(1, vec![ankan_meld()], [false; 4], Some(0));
        facts[1].discard_count = 12;
        facts
    }

    // Danger の副露相手だけがいる局面の押し引き入力。
    fn danger_open_hand_inputs(offense: Option<PushPullOffenseState>) -> PushPullInputs {
        danger_open_hand_inputs_with_dealer(false, offense)
    }

    fn with_selected_normal_discard_hard_safe(mut inputs: PushPullInputs) -> PushPullInputs {
        inputs.selected_normal_discard_hard_safe_for_all_threat_targets = true;
        inputs
    }

    fn danger_open_hand_inputs_with_dealer(
        self_dealer: bool,
        offense: Option<PushPullOffenseState>,
    ) -> PushPullInputs {
        inputs_with_threats(0, false, self_dealer, offense, danger_open_hand_facts())
    }

    fn assert_actionable_open_hand_decision(
        inputs: &PushPullInputs,
        mode: PushPullMode,
        reason: PushPullReason,
    ) {
        assert!(inputs.has_actionable_open_hand_threat());
        let decision = decide_push_pull(inputs);
        assert_eq!(decision.mode, mode, "{:?}", inputs.offense);
        assert_eq!(decision.reason, reason, "{:?}", inputs.offense);
    }

    #[test]
    fn no_actionable_open_hand_threat_keeps_pushing() {
        // 副露相手がいない、または Present しかいない局面は threat 扱いしない。
        for facts in [
            no_threat_facts(),
            opponent_meld_facts(),
            open_meld_facts_of(1, 1, [false; 4], Some(0)),
        ] {
            let inputs = inputs_with_threats(0, false, false, Some(offense(2, 20, 4)), facts);
            assert!(!inputs.has_actionable_open_hand_threat());

            let decision = decide_push_pull(&inputs);
            assert_eq!(decision.mode, PushPullMode::Push);
            assert_eq!(decision.reason, PushPullReason::NoThreat);
        }
    }

    #[test]
    fn missing_offense_against_an_actionable_open_hand_folds() {
        // 情報不足で強いテンパイと確認できないため降りる。
        assert_actionable_open_hand_decision(
            &danger_open_hand_inputs(None),
            PushPullMode::Fold,
            PushPullReason::MissingOffenseAgainstHighOpenHand,
        );
    }

    #[test]
    fn strong_tenpai_against_an_actionable_open_hand_pushes() {
        for shanten in [0, -1] {
            let offense = PushPullOffenseState {
                min_shanten_after_discard: shanten,
                ..strong_tenpai_offense()
            };
            assert_actionable_open_hand_decision(
                &danger_open_hand_inputs(Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn weak_tenpai_with_a_hard_safe_selected_discard_against_actionable_open_hand_pushes() {
        let inputs = with_selected_normal_discard_hard_safe(danger_open_hand_inputs(Some(
            weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1),
        )));
        let offense = inputs.offense.expect("offense is present");
        assert!(!is_strong_tenpai(&offense, inputs.dealer_reacher));

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_tile_elsewhere_in_the_hand_does_not_push_a_weak_tenpai() {
        // この fact は「選択された通常打牌」だけを表す。手牌内の別候補が hard-safe でも、
        // 選択打牌が safe でなければ false のままで従来 policy に従う。
        let inputs = danger_open_hand_inputs(Some(weighted_total_tenpai_offense(
            TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
        )));
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn weak_tenpai_with_a_hard_safe_selected_discard_against_a_reach_pushes() {
        let inputs = with_selected_normal_discard_hard_safe(inputs(
            1,
            false,
            Some(weighted_total_tenpai_offense(
                TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
            )),
        ));
        let offense = inputs.offense.expect("offense is present");
        assert!(!is_strong_tenpai(&offense, inputs.dealer_reacher));

        assert_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstReach,
        );
    }

    #[test]
    fn a_weak_tenpai_without_a_hard_safe_selected_discard_against_a_reach_folds() {
        // スジ・ワンチャンス・model risk の低さはこの fact に入らないので、従来どおり降りる。
        let inputs = inputs(
            1,
            false,
            Some(weighted_total_tenpai_offense(
                TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
            )),
        );
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);

        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn weak_tenpai_with_a_hard_safe_selected_discard_against_combined_threats_pushes() {
        let mut facts = danger_open_hand_facts();
        facts[2].reached = true;
        let inputs = with_selected_normal_discard_hard_safe(inputs_with_threats(
            1,
            false,
            false,
            Some(weighted_total_tenpai_offense(
                TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
            )),
            facts,
        ));

        assert!(inputs.has_combined_threat());
        assert_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstCombinedThreat,
        );
    }

    #[test]
    fn a_combined_threat_weak_tenpai_folds_when_one_target_is_not_hard_safe() {
        // 入力構築時の all-target hard-safe helper は1 target でも unsafe なら false にする。
        let mut facts = danger_open_hand_facts();
        facts[2].reached = true;
        let inputs = inputs_with_threats(
            1,
            false,
            false,
            Some(weighted_total_tenpai_offense(
                TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
            )),
            facts,
        );

        assert!(inputs.has_combined_threat());
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);
        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstCombinedThreat,
        );
    }

    #[test]
    fn hard_safe_selected_discard_still_folds_at_two_or_more_shanten_against_a_reach() {
        // リーチ者に対しては hard-safe でも打牌後が二向聴以上なら押さない。
        for shanten in [2, 3] {
            assert_decision(
                &with_selected_normal_discard_hard_safe(inputs(
                    1,
                    false,
                    Some(offense(shanten, 20, 5)),
                )),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstReach,
            );
        }
    }

    #[test]
    fn a_hard_safe_selected_two_shanten_discard_against_an_actionable_open_hand_pushes() {
        for self_dealer in [false, true] {
            assert_actionable_open_hand_decision(
                &with_selected_normal_discard_hard_safe(danger_open_hand_inputs_with_dealer(
                    self_dealer,
                    Some(offense(2, 20, 5)),
                )),
                PushPullMode::Push,
                PushPullReason::SafeTwoShantenAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn a_non_hard_safe_selected_two_shanten_discard_against_an_actionable_open_hand_folds() {
        let inputs = danger_open_hand_inputs(Some(offense(2, 20, 5)));
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_selected_two_shanten_discard_against_a_dealer_actionable_open_hand_pushes() {
        // 相手の親子は条件にしない。親の2副露で Danger になった target でも押す。
        let mut facts = open_meld_facts_of(1, 2, [false; 4], Some(0));
        facts[1].is_dealer = Some(true);
        let inputs = with_selected_normal_discard_hard_safe(inputs_with_threats(
            0,
            false,
            false,
            Some(offense(2, 20, 5)),
            facts,
        ));
        assert_eq!(
            inputs.open_hand_threats[1].reason(),
            Some(OpenHandThreatReason::DealerWithTwoOrMoreOpenMelds)
        );

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTwoShantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_selected_two_shanten_discard_against_a_high_visible_han_target_pushes() {
        // visible han proxy は条件にしない。副露ドラで打点が高く見える target でも押す。
        let mut facts = danger_open_hand_facts();
        facts[1].meld_dora_count = 6;
        assert!(facts[1].fixed_meld_visible_han_proxy() >= 6);
        let inputs = with_selected_normal_discard_hard_safe(inputs_with_threats(
            0,
            false,
            false,
            Some(offense(2, 20, 5)),
            facts,
        ));

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTwoShantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_selected_two_shanten_discard_must_be_safe_for_every_actionable_open_hand_target()
    {
        let mut facts = danger_open_hand_facts();
        let second = open_meld_facts_of(2, 3, [false; 4], Some(0));
        facts[2] = second[2];

        let all_safe = with_selected_normal_discard_hard_safe(inputs_with_threats(
            0,
            false,
            false,
            Some(offense(2, 20, 5)),
            facts,
        ));
        assert!(all_safe.open_hand_threats[1].is_actionable());
        assert!(all_safe.open_hand_threats[2].is_actionable());
        assert_actionable_open_hand_decision(
            &all_safe,
            PushPullMode::Push,
            PushPullReason::SafeTwoShantenAgainstHighOpenHand,
        );

        let one_unsafe = PushPullInputs {
            selected_normal_discard_hard_safe_for_all_threat_targets: false,
            ..all_safe
        };
        assert_actionable_open_hand_decision(
            &one_unsafe,
            PushPullMode::Fold,
            PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_selected_discard_against_an_actionable_open_hand_at_three_or_more_shanten_folds()
    {
        for shanten in [3, 4] {
            let inputs = with_selected_normal_discard_hard_safe(danger_open_hand_inputs(Some(
                offense(shanten, 20, 5),
            )));
            assert_actionable_open_hand_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn a_hard_safe_selected_two_shanten_discard_against_combined_threats_does_not_push() {
        // リーチ者と actionable target の全員に hard-safe でも、Combined の二向聴は緩和しない。
        let mut facts = danger_open_hand_facts();
        facts[2].reached = true;
        let inputs = with_selected_normal_discard_hard_safe(inputs_with_threats(
            1,
            false,
            false,
            Some(offense(2, 20, 5)),
            facts,
        ));

        assert!(inputs.has_combined_threat());
        assert_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
        );
    }

    // 最善向聴 cohort の hard-safe 候補有無を見たかどうかも返す。
    fn early_fold_with_cohort(
        inputs: &PushPullInputs,
        best_shanten_after_discard: i8,
        best_shanten_cohort_has_hard_safe_discard: bool,
    ) -> (Option<PushPullDecision>, bool) {
        let mut checked = false;
        let decision = early_two_or_more_shanten_fold(inputs, best_shanten_after_discard, || {
            checked = true;
            best_shanten_cohort_has_hard_safe_discard
        });
        (decision, checked)
    }

    #[test]
    fn the_early_fold_waits_for_the_selected_discard_with_a_hard_safe_two_shanten_candidate() {
        // actionable OpenHandThreat 単独の二向聴で、最善向聴 cohort に hard-safe な候補がある場合だけ
        // 選択打牌を見るまで確定しない。
        for inputs in [
            danger_open_hand_inputs(None),
            with_selected_normal_discard_hard_safe(danger_open_hand_inputs(None)),
        ] {
            assert_eq!(early_fold_with_cohort(&inputs, 2, true), (None, true));
        }
    }

    #[test]
    fn the_early_fold_is_kept_without_a_hard_safe_two_shanten_candidate() {
        // 最善向聴 cohort に hard-safe な候補が1件もなければ、選ばれる打牌も hard-safe ではないので
        // 通常打牌選択より前に Fold を確定する。
        for inputs in [
            danger_open_hand_inputs(None),
            with_selected_normal_discard_hard_safe(danger_open_hand_inputs(None)),
        ] {
            assert_eq!(
                early_fold_with_cohort(&inputs, 2, false),
                (
                    Some(PushPullDecision {
                        mode: PushPullMode::Fold,
                        reason: PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
                    }),
                    true
                )
            );
        }
    }

    #[test]
    fn the_early_fold_is_kept_at_three_or_more_shanten_against_an_actionable_open_hand() {
        // 三向聴以上は選択打牌の hard-safe fact で判断が変わらないので、cohort も見ない。
        for shanten in [3, 4] {
            for cohort_has_hard_safe in [false, true] {
                assert_eq!(
                    early_fold_with_cohort(
                        &danger_open_hand_inputs(None),
                        shanten,
                        cohort_has_hard_safe
                    ),
                    (
                        Some(PushPullDecision {
                            mode: PushPullMode::Fold,
                            reason: PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
                        }),
                        false
                    )
                );
            }
        }
    }

    #[test]
    fn the_early_fold_is_kept_at_two_or_more_shanten_against_a_reach_or_combined_threat() {
        let mut combined_facts = danger_open_hand_facts();
        combined_facts[2].reached = true;

        for (inputs, reason) in [
            (
                inputs(1, false, None),
                PushPullReason::TwoOrMoreShantenAgainstReach,
            ),
            (
                inputs_with_threats(1, false, false, None, combined_facts),
                PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
            ),
        ] {
            for shanten in [2, 3] {
                for cohort_has_hard_safe in [false, true] {
                    assert_eq!(
                        early_fold_with_cohort(&inputs, shanten, cohort_has_hard_safe),
                        (
                            Some(PushPullDecision {
                                mode: PushPullMode::Fold,
                                reason,
                            }),
                            false
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn the_early_fold_does_not_apply_below_two_shanten() {
        for shanten in [-1, 0, 1] {
            for cohort_has_hard_safe in [false, true] {
                assert_eq!(
                    early_fold_with_cohort(
                        &danger_open_hand_inputs(None),
                        shanten,
                        cohort_has_hard_safe
                    ),
                    (None, false)
                );
            }
        }
    }

    #[test]
    fn the_early_fold_and_the_final_decision_share_the_two_or_more_shanten_policy() {
        // early Fold が確定する局面では、通常打牌選択後の判断も同じ Fold になる。cohort に
        // hard-safe 候補がない actionable OpenHandThreat 単独の二向聴では、選ばれる打牌も hard-safe
        // ではない。
        let mut combined_facts = danger_open_hand_facts();
        combined_facts[2].reached = true;

        for (base, shanten, cohort_has_hard_safe, selected_hard_safe) in [
            (inputs(1, false, None), 2, true, vec![false, true]),
            (inputs(1, false, None), 3, true, vec![false, true]),
            (
                inputs_with_threats(1, false, false, None, combined_facts),
                2,
                true,
                vec![false, true],
            ),
            (danger_open_hand_inputs(None), 3, true, vec![false, true]),
            (danger_open_hand_inputs(None), 2, false, vec![false]),
        ] {
            let early = early_fold_with_cohort(&base, shanten, cohort_has_hard_safe)
                .0
                .expect("early Fold が確定する");
            for hard_safe in selected_hard_safe {
                let inputs = PushPullInputs {
                    offense: Some(offense(shanten, 20, 5)),
                    selected_normal_discard_hard_safe_for_all_threat_targets: hard_safe,
                    ..base
                };
                assert_eq!(decide_push_pull(&inputs), early);
            }
        }
    }

    // ---- Caution と Danger はテンパイ以外で同じ actionable OpenHandThreat の policy を共有する ----

    // 局進行だけで Caution になる facts と、面子数・確定打点・親で Danger になる facts。
    fn caution_and_danger_facts() -> Vec<(OpenHandThreatLevel, [PlayerThreatFacts; 4])> {
        let mut two_melds_nine_discards = open_meld_facts_of(1, 2, [false; 4], Some(0));
        two_melds_nine_discards[1].discard_count = 9;
        let mut visible_han = open_meld_facts_of(1, 2, [false; 4], Some(0));
        visible_han[1].meld_dora_count = 2;
        visible_han[1].open_meld_dora_count = 2;
        let mut dealer = open_meld_facts_of(1, 2, [false; 4], Some(0));
        dealer[1].is_dealer = Some(true);

        vec![
            (OpenHandThreatLevel::Caution, two_melds_nine_discards),
            (OpenHandThreatLevel::Caution, late_one_meld_caution_facts()),
            (
                OpenHandThreatLevel::Caution,
                late_single_ankan_caution_facts(),
            ),
            (OpenHandThreatLevel::Danger, danger_open_hand_facts()),
            (OpenHandThreatLevel::Danger, visible_han),
            (OpenHandThreatLevel::Danger, dealer),
        ]
    }

    #[test]
    fn open_hand_iishanten_exact_zero_risk_requires_a_valid_selected_discard_fact() {
        for (_, facts) in caution_and_danger_facts() {
            let mut inputs = inputs_with_threats(0, false, false, Some(offense(1, 5, 2)), facts);
            for fact in [None, Some(false)] {
                inputs.selected_normal_discard_open_hand_exact_zero_risk = fact;
                assert_decision(
                    &inputs,
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstHighOpenHand,
                );
            }
            inputs.selected_normal_discard_open_hand_exact_zero_risk = Some(true);
            assert_decision(
                &inputs,
                PushPullMode::Push,
                PushPullReason::ZeroRonRiskIishantenAgainstHighOpenHand,
            );
            inputs.selected_normal_discard_hard_safe_for_all_threat_targets = true;
            assert_decision(
                &inputs,
                PushPullMode::Push,
                PushPullReason::SafeIishantenAgainstHighOpenHand,
            );
            inputs.selected_normal_discard_hard_safe_for_all_threat_targets = false;
            inputs.offense = Some(offense(2, 5, 2));
            assert_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            );
            inputs.offense = Some(offense(1, 5, 2));
            inputs.opponent_reach_count = 1;
            assert_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstCombinedThreat,
            );
        }
        let mut reach =
            inputs_with_threats(1, false, false, Some(offense(1, 5, 2)), no_threat_facts());
        reach.selected_normal_discard_open_hand_exact_zero_risk = Some(true);
        assert_decision(
            &reach,
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstReach,
        );
        reach.opponent_reach_count = 2;
        assert_decision(
            &reach,
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstReach,
        );
    }

    #[test]
    fn caution_and_danger_share_the_actionable_open_hand_policy() {
        let not_valuable_iishanten =
            iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(749)));
        let cases = [
            (
                None,
                false,
                PushPullMode::Fold,
                PushPullReason::MissingOffenseAgainstHighOpenHand,
            ),
            (
                Some(strong_tenpai_offense()),
                false,
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstHighOpenHand,
            ),
            (
                Some(not_valuable_iishanten),
                true,
                PushPullMode::Push,
                PushPullReason::SafeIishantenAgainstHighOpenHand,
            ),
            (
                Some(not_valuable_iishanten),
                false,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                Some(offense(2, 20, 5)),
                true,
                PushPullMode::Push,
                PushPullReason::SafeTwoShantenAgainstHighOpenHand,
            ),
            (
                Some(offense(2, 20, 5)),
                false,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            ),
            (
                Some(offense(3, 20, 5)),
                true,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            ),
        ];

        for (level, facts) in caution_and_danger_facts() {
            let base = inputs_with_threats(0, false, false, None, facts);
            assert_eq!(base.open_hand_threats[1].level(), Some(level), "{facts:?}");
            assert!(!base.has_combined_threat(), "{facts:?}");

            for (offense, hard_safe, mode, reason) in cases {
                let inputs = PushPullInputs {
                    offense,
                    selected_normal_discard_hard_safe_for_all_threat_targets: hard_safe,
                    ..base
                };
                assert_actionable_open_hand_decision(&inputs, mode, reason);
            }
        }
    }

    #[test]
    fn caution_and_danger_share_the_two_shanten_early_fold() {
        for (level, facts) in caution_and_danger_facts() {
            let inputs = inputs_with_threats(0, false, false, None, facts);
            assert_eq!(
                inputs.open_hand_threats[1].level(),
                Some(level),
                "{facts:?}"
            );

            assert_eq!(
                early_fold_with_cohort(&inputs, 2, true),
                (None, true),
                "{facts:?}"
            );
            assert_eq!(
                early_fold_with_cohort(&inputs, 2, false),
                (
                    Some(PushPullDecision {
                        mode: PushPullMode::Fold,
                        reason: PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
                    }),
                    true
                ),
                "{facts:?}"
            );
            assert_eq!(
                early_fold_with_cohort(&inputs, 3, true),
                (
                    Some(PushPullDecision {
                        mode: PushPullMode::Fold,
                        reason: PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
                    }),
                    false
                ),
                "{facts:?}"
            );
        }
    }

    #[test]
    fn a_riichi_with_a_caution_or_danger_open_hand_is_a_combined_threat() {
        for (level, mut facts) in caution_and_danger_facts() {
            facts[2].reached = true;
            let inputs = inputs_with_threats(1, false, false, Some(offense(2, 20, 5)), facts);
            assert_eq!(
                inputs.open_hand_threats[1].level(),
                Some(level),
                "{facts:?}"
            );

            assert_combined_threat_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
            );
            assert_combined_threat_decision(
                &with_selected_normal_discard_hard_safe(PushPullInputs {
                    offense: Some(weighted_total_tenpai_offense(
                        TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1,
                    )),
                    ..inputs
                }),
                PushPullMode::Push,
                PushPullReason::SafeTenpaiAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn the_selected_discard_must_be_hard_safe_for_every_actionable_open_hand_target() {
        let mut facts = danger_open_hand_facts();
        let second = open_meld_facts_of(2, 3, [false; 4], Some(0));
        facts[2] = second[2];

        let weak = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1);
        let all_safe = with_selected_normal_discard_hard_safe(inputs_with_threats(
            0,
            false,
            false,
            Some(weak),
            facts,
        ));
        assert_eq!(
            all_safe
                .open_hand_threats
                .iter()
                .filter(|assessment| assessment.is_actionable())
                .count(),
            2
        );
        assert_actionable_open_hand_decision(
            &all_safe,
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstHighOpenHand,
        );

        // 入力構築時の既存 all-target hard-safe helper は1 target でも unsafe なら false にする。
        let one_unsafe = PushPullInputs {
            selected_normal_discard_hard_safe_for_all_threat_targets: false,
            ..all_safe
        };
        assert_actionable_open_hand_decision(
            &one_unsafe,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn selected_discard_hard_safe_fact_uses_every_classified_actionable_target() {
        let mut facts = danger_open_hand_facts();
        let second = open_meld_facts_of(2, 3, [false; 4], Some(0));
        facts[2] = second[2];
        let assessments = classify_open_hand_threats(&facts);
        let five_man = TileType::new(4).unwrap();

        let context = |second_target_discards_five_man: bool| {
            let mut discards: [Vec<TileId>; 4] = Default::default();
            discards[1].push(tile(16));
            if second_target_discards_five_man {
                discards[2].push(tile(17));
            }
            GameContext::from_parts_with_table_state(
                None,
                vec![],
                vec![],
                None,
                None,
                vec![],
                Some(0),
                Some(3),
                discards,
                [false; 4],
            )
        };

        assert!(selected_normal_discard_hard_safe_for_all_threat_targets(
            &context(true),
            &facts,
            &assessments,
            Some(five_man),
            &[LegalAction::Dahai { tile: tile(16) }],
        ));
        assert!(!selected_normal_discard_hard_safe_for_all_threat_targets(
            &context(false),
            &facts,
            &assessments,
            Some(five_man),
            &[LegalAction::Dahai { tile: tile(16) }],
        ));
        assert!(!selected_normal_discard_hard_safe_for_all_threat_targets(
            &context(true),
            &facts,
            &assessments,
            None,
            &[LegalAction::Dahai { tile: tile(16) }],
        ));
    }

    // player 0 が自分の局面。リーチ・河・副露の観測 facts だけを持つ軽量な context。
    fn threat_target_context(
        reached: [bool; 4],
        discards: [Vec<TileId>; 4],
        melds: [Vec<crate::meld::Meld>; 4],
    ) -> GameContext {
        GameContext::from_parts_with_melds(
            None,
            vec![],
            vec![],
            None,
            None,
            Vec::new(),
            Some(0),
            Some(0),
            discards,
            reached,
            melds,
        )
    }

    // 選択打牌が現在の全 threat target に hard-safe かを、入力構築と同じ helper で確かめる。
    fn hard_safe_fact(context: &GameContext, discard: TileType, discard_tile: TileId) -> bool {
        let facts = player_threat_facts_from_context(context);
        let assessments = classify_open_hand_threats(&facts);
        selected_normal_discard_hard_safe_for_all_threat_targets(
            context,
            &facts,
            &assessments,
            Some(discard),
            &[LegalAction::Dahai { tile: discard_tile }],
        )
    }

    // player 2 が3副露で Danger になる4席分の副露。
    fn danger_open_hand_melds() -> [Vec<crate::meld::Meld>; 4] {
        let mut melds: [Vec<crate::meld::Meld>; 4] = Default::default();
        melds[2] = vec![chi_meld(), chi_meld(), chi_meld()];
        melds
    }

    #[test]
    fn a_reach_target_is_hard_safe_only_for_its_own_genbutsu() {
        let five_man = TileType::new(4).unwrap();
        let nine_man = TileType::new(8).unwrap();
        let context = threat_target_context(
            [false, true, false, false],
            [vec![tile(32)], vec![tile(16)], vec![], vec![]],
            Default::default(),
        );

        assert!(hard_safe_fact(&context, five_man, tile(17)));

        // 手牌内の別の牌が現物でも、選択打牌そのものが現物でなければ hard-safe ではない。
        assert!(!hard_safe_fact(&context, nine_man, tile(33)));
    }

    #[test]
    fn a_reach_target_hard_safe_fact_keeps_post_reach_passed_semantics() {
        // リーチ成立後に他家から切られて通った牌は、既存の現物判定がそのまま hard-safe にする。
        let five_man = TileType::new(4).unwrap();
        let context = threat_target_context(
            [false, true, false, false],
            Default::default(),
            Default::default(),
        )
        .with_post_reach_passed_tiles([vec![], vec![five_man], vec![], vec![]]);

        assert!(hard_safe_fact(&context, five_man, tile(17)));
    }

    #[test]
    fn multiple_reach_targets_need_a_genbutsu_for_every_reacher() {
        let five_man = TileType::new(4).unwrap();

        let partial = threat_target_context(
            [false, true, true, false],
            [vec![], vec![tile(16)], vec![], vec![]],
            Default::default(),
        );
        assert!(!hard_safe_fact(&partial, five_man, tile(17)));

        let all_reachers = threat_target_context(
            [false, true, true, false],
            [vec![], vec![tile(16)], vec![tile(17)], vec![]],
            Default::default(),
        );
        assert!(hard_safe_fact(&all_reachers, five_man, tile(18)));
    }

    #[test]
    fn combined_threat_targets_need_hard_safe_for_reach_and_actionable_open_hand() {
        let five_man = TileType::new(4).unwrap();

        // リーチ者にだけ現物。Caution / Danger の非リーチ相手には通っていない。
        let reach_only = threat_target_context(
            [false, true, false, false],
            [vec![], vec![tile(16)], vec![], vec![]],
            danger_open_hand_melds(),
        );
        assert!(!hard_safe_fact(&reach_only, five_man, tile(17)));

        // Caution / Danger の非リーチ相手にだけ hard-safe。リーチ者には通っていない。
        let open_hand_only = threat_target_context(
            [false, true, false, false],
            [vec![], vec![], vec![tile(16)], vec![]],
            danger_open_hand_melds(),
        );
        assert!(!hard_safe_fact(&open_hand_only, five_man, tile(17)));

        // 全 target に hard-safe なら true。
        let every_target = threat_target_context(
            [false, true, false, false],
            [vec![], vec![tile(16)], vec![tile(17)], vec![]],
            danger_open_hand_melds(),
        );
        assert!(hard_safe_fact(&every_target, five_man, tile(18)));
    }

    #[test]
    fn the_hard_safe_fact_is_false_without_any_threat_target() {
        let five_man = TileType::new(4).unwrap();
        let context = threat_target_context(
            [false; 4],
            [vec![], vec![tile(16)], vec![], vec![]],
            Default::default(),
        );

        assert!(!hard_safe_fact(&context, five_man, tile(17)));
    }

    #[test]
    fn weak_tenpai_against_a_late_one_meld_caution_pushes() {
        let weak = late_one_meld_caution_inputs(Some(tenpai_offense(3, PermanentFuriten::No)));
        assert_eq!(
            weak.open_hand_threats[1].level(),
            Some(OpenHandThreatLevel::Caution)
        );
        assert!(weak.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &weak,
            PushPullMode::Push,
            PushPullReason::TenpaiAgainstCautionOpenHand,
        );

        // strong tenpai は専用例外ではなく既存 reason のまま押す。
        assert_actionable_open_hand_decision(
            &late_one_meld_caution_inputs(Some(strong_tenpai_offense())),
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn weak_tenpai_against_a_two_meld_nine_discard_caution_pushes() {
        let mut facts = open_meld_facts_of(1, 2, [false; 4], Some(0));
        facts[1].discard_count = 9;
        let inputs = inputs_with_threats(0, false, false, Some(weak_tenpai_offense()), facts);

        assert_eq!(
            inputs.open_hand_threats[1].level(),
            Some(OpenHandThreatLevel::Caution)
        );
        assert!(inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::TenpaiAgainstCautionOpenHand,
        );
    }

    #[test]
    fn tenpai_against_a_late_single_ankan_caution_pushes() {
        // 公開副露が無く暗槓1つだけでも、Caution に分類された相手は Caution-only の例外の対象になる。
        let facts = late_single_ankan_caution_facts();

        assert_eq!(facts[1].meld_count, 1);
        assert_eq!(facts[1].open_meld_count, 0);
        assert_eq!(facts[1].discard_count, 12);
        assert_eq!(
            classify_open_hand_threat(facts[1]),
            OpenHandThreatAssessment::Classified(OpenHandThreatDecision {
                level: OpenHandThreatLevel::Caution,
                reason: OpenHandThreatReason::FixedMeldFromTwelveDiscards,
            })
        );

        let inputs = inputs_with_threats(
            0,
            false,
            false,
            Some(tenpai_offense(3, PermanentFuriten::No)),
            facts,
        );

        assert!(inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::TenpaiAgainstCautionOpenHand,
        );
    }

    #[test]
    fn the_caution_only_exception_does_not_depend_on_the_offense_value() {
        // 打点・待ち枚数・恒常フリテンから強いテンパイと確認できなくても、Caution だけならテンパイで押す。
        for offense in [
            weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1),
            unknown_value_tenpai_offense(2, PermanentFuriten::No),
            tenpai_offense(
                FURITEN_STRONG_TENPAI_MIN_REMAINING - 1,
                PermanentFuriten::Yes,
            ),
            tenpai_offense(20, PermanentFuriten::Unknown),
            offense(0, 20, 5),
            PushPullOffenseState {
                min_shanten_after_discard: -1,
                ..weak_tenpai_offense()
            },
        ] {
            let inputs = late_one_meld_caution_inputs(Some(offense));
            assert!(!is_strong_tenpai(&offense, false));
            assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);
            assert_actionable_open_hand_decision(
                &inputs,
                PushPullMode::Push,
                PushPullReason::TenpaiAgainstCautionOpenHand,
            );
        }
    }

    #[test]
    fn a_hard_safe_selected_discard_keeps_its_reason_against_only_caution() {
        let inputs = with_selected_normal_discard_hard_safe(late_one_meld_caution_inputs(Some(
            weak_tenpai_offense(),
        )));

        assert!(inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn non_tenpai_against_only_caution_keeps_the_current_policy() {
        let not_valuable_iishanten =
            iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(749)));
        for (offense, hard_safe, mode, reason) in [
            (
                not_valuable_iishanten,
                false,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                offense(1, 8, 3),
                false,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                not_valuable_iishanten,
                true,
                PushPullMode::Push,
                PushPullReason::SafeIishantenAgainstHighOpenHand,
            ),
            (
                offense(2, 20, 4),
                true,
                PushPullMode::Push,
                PushPullReason::SafeTwoShantenAgainstHighOpenHand,
            ),
            (
                offense(2, 20, 4),
                false,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            ),
            (
                offense(3, 20, 4),
                true,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            ),
            (
                offense(4, 20, 4),
                false,
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            ),
        ] {
            let inputs = PushPullInputs {
                selected_normal_discard_hard_safe_for_all_threat_targets: hard_safe,
                ..late_one_meld_caution_inputs(Some(offense))
            };
            assert!(inputs.has_only_caution_open_hand_threats());
            assert_actionable_open_hand_decision(&inputs, mode, reason);
        }
    }

    fn iishanten_with_points(points: u64) -> PushPullOffenseState {
        iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)))
    }

    #[test]
    fn iishanten_against_only_caution_uses_the_lower_expected_self_tsumo_threshold() {
        for (points, hard_safe, mode, reason) in [
            (
                749,
                false,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                749,
                true,
                PushPullMode::Push,
                PushPullReason::SafeIishantenAgainstHighOpenHand,
            ),
            (
                750,
                false,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
            (
                750,
                true,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
            (
                999,
                false,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
            (
                1_000,
                false,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
        ] {
            for (level, facts) in caution_and_danger_facts() {
                if level != OpenHandThreatLevel::Caution {
                    continue;
                }
                let inputs = PushPullInputs {
                    selected_normal_discard_hard_safe_for_all_threat_targets: hard_safe,
                    ..inputs_with_threats(
                        0,
                        false,
                        false,
                        Some(iishanten_with_points(points)),
                        facts,
                    )
                };
                assert!(inputs.has_only_caution_open_hand_threats(), "{facts:?}");
                assert_actionable_open_hand_decision(&inputs, mode, reason);
            }
        }
    }

    #[test]
    fn iishanten_against_a_danger_open_hand_keeps_the_base_expected_self_tsumo_threshold() {
        let mut caution_and_danger = late_one_meld_caution_facts();
        caution_and_danger[2] = open_meld_facts_of(2, 3, [false; 4], Some(0))[2];
        let mut danger_facts: Vec<_> = caution_and_danger_facts()
            .into_iter()
            .filter(|(level, _)| *level == OpenHandThreatLevel::Danger)
            .map(|(_, facts)| facts)
            .collect();
        danger_facts.push(caution_and_danger);

        for (points, mode, reason) in [
            (
                750,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                999,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                1_000,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
        ] {
            for facts in danger_facts.iter().copied() {
                let inputs = inputs_with_threats(
                    0,
                    false,
                    false,
                    Some(iishanten_with_points(points)),
                    facts,
                );
                assert!(!inputs.has_only_caution_open_hand_threats(), "{facts:?}");
                assert_actionable_open_hand_decision(&inputs, mode, reason);
            }
        }
    }

    #[test]
    fn iishanten_against_a_reach_and_a_caution_folds_regardless_of_the_value() {
        for (level, mut facts) in caution_and_danger_facts() {
            if level != OpenHandThreatLevel::Caution {
                continue;
            }
            facts[2].reached = true;
            for points in [750, 999, 1_000, 1_500, 100_000] {
                let inputs = inputs_with_threats(
                    1,
                    false,
                    false,
                    Some(iishanten_with_points(points)),
                    facts,
                );
                assert!(inputs.has_only_caution_open_hand_threats(), "{facts:?}");
                assert_combined_threat_decision(
                    &inputs,
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstCombinedThreat,
                );

                // hard-safe でも Combined の一向聴には safe_iishanten の例外がない。
                assert_combined_threat_decision(
                    &with_selected_normal_discard_hard_safe(inputs),
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstCombinedThreat,
                );
            }
        }
    }

    #[test]
    fn iishanten_against_a_dealer_reach_and_a_caution_folds_regardless_of_the_value() {
        let mut facts = late_one_meld_caution_facts();
        facts[2].reached = true;
        facts[2].is_dealer = Some(true);
        for points in [1_499, 1_500, 100_000] {
            let inputs =
                inputs_with_threats(1, true, false, Some(iishanten_with_points(points)), facts);
            assert!(inputs.has_only_caution_open_hand_threats());
            assert_combined_threat_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn the_logged_iishanten_threshold_matches_the_decision_boundary() {
        let mut reach_and_caution = late_one_meld_caution_facts();
        reach_and_caution[2].reached = true;
        let mut dealer_reach_and_caution = reach_and_caution;
        dealer_reach_and_caution[2].is_dealer = Some(true);
        let mut dealer_reach = no_threat_facts();
        dealer_reach[2].reached = true;
        dealer_reach[2].is_dealer = Some(true);
        let mut reach = no_threat_facts();
        reach[2].reached = true;

        for (base, expected_min) in [
            (
                late_one_meld_caution_inputs(None),
                CAUTION_ONLY_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            ),
            (
                danger_open_hand_inputs(None),
                IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            ),
            (
                inputs_with_threats(1, false, false, None, reach),
                IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            ),
            (
                inputs_with_threats(1, true, false, None, dealer_reach),
                DEALER_REACH_IISHANTEN_PUSH_EXPECTED_SELF_TSUMO_MIN,
            ),
        ] {
            let logged_min = iishanten_push_expected_self_tsumo_min(&base)
                .expect("単独 threat は threshold を持つ");
            assert_eq!(logged_min, expected_min, "{:?}", base.open_hand_threats);

            let below = decide_push_pull(&PushPullInputs {
                offense: Some(iishanten_offense_with_expected_self_tsumo_value(Some(
                    logged_min - 1,
                ))),
                ..base
            });
            let at = decide_push_pull(&PushPullInputs {
                offense: Some(iishanten_offense_with_expected_self_tsumo_value(Some(
                    logged_min,
                ))),
                ..base
            });
            assert_eq!(below.mode, PushPullMode::Fold, "{below:?}");
            assert_eq!(at.mode, PushPullMode::Push, "{at:?}");
        }

        // Combined threat の一向聴は threshold を持たず、ログにも Push 基準を出さない。
        for (dealer_reacher, facts) in
            [(false, reach_and_caution), (true, dealer_reach_and_caution)]
        {
            let base = inputs_with_threats(1, dealer_reacher, false, None, facts);
            assert!(base.has_combined_threat());
            assert_eq!(iishanten_push_expected_self_tsumo_min(&base), None);
        }
        assert_eq!(
            iishanten_push_expected_self_tsumo_min(&inputs(0, false, None)),
            None
        );
    }

    #[test]
    fn every_actionable_target_must_be_caution() {
        // Caution + Caution (1面子かつ河13枚 / 2面子かつ河9枚) は Caution-only。
        let mut all_caution = late_one_meld_caution_facts();
        let mut second_caution = open_meld_facts_of(2, 2, [false; 4], Some(0));
        second_caution[2].discard_count = 9;
        all_caution[2] = second_caution[2];
        let mut third_caution = open_meld_facts_of(3, 1, [false; 4], Some(0));
        third_caution[3].discard_count = 13;
        all_caution[3] = third_caution[3];
        let all_caution_inputs =
            inputs_with_threats(0, false, false, Some(weak_tenpai_offense()), all_caution);
        assert_eq!(
            all_caution_inputs
                .open_hand_threats
                .iter()
                .filter(|assessment| assessment.level() == Some(OpenHandThreatLevel::Caution))
                .count(),
            3
        );
        assert!(all_caution_inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &all_caution_inputs,
            PushPullMode::Push,
            PushPullReason::TenpaiAgainstCautionOpenHand,
        );

        // Present の相手は actionable ではないので Caution-only の判定に影響しない。
        let mut with_present = late_one_meld_caution_facts();
        with_present[2] = open_meld_facts_of(2, 1, [false; 4], Some(0))[2];
        let with_present_inputs =
            inputs_with_threats(0, false, false, Some(weak_tenpai_offense()), with_present);
        assert_eq!(
            with_present_inputs.open_hand_threats[2].level(),
            Some(OpenHandThreatLevel::Present)
        );
        assert!(with_present_inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &with_present_inputs,
            PushPullMode::Push,
            PushPullReason::TenpaiAgainstCautionOpenHand,
        );

        // Caution + Danger は Caution-only ではなく、従来どおり弱いテンパイでは降りる。
        let mut mixed = late_one_meld_caution_facts();
        mixed[2] = open_meld_facts_of(2, 3, [false; 4], Some(0))[2];
        let mixed_inputs = inputs_with_threats(0, false, false, Some(weak_tenpai_offense()), mixed);
        assert_eq!(
            mixed_inputs.open_hand_threats[2].level(),
            Some(OpenHandThreatLevel::Danger)
        );
        assert!(!mixed_inputs.has_only_caution_open_hand_threats());
        assert_actionable_open_hand_decision(
            &mixed_inputs,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstHighOpenHand,
        );

        // Caution + Danger でも選択打牌が hard-safe なら既存の例外で押す。
        assert_actionable_open_hand_decision(
            &with_selected_normal_discard_hard_safe(mixed_inputs),
            PushPullMode::Push,
            PushPullReason::SafeTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn weak_tenpai_splits_caution_and_danger() {
        for (level, facts) in caution_and_danger_facts() {
            let inputs = inputs_with_threats(0, false, false, Some(weak_tenpai_offense()), facts);
            assert_eq!(
                inputs.open_hand_threats[1].level(),
                Some(level),
                "{facts:?}"
            );

            let (mode, reason) = match level {
                OpenHandThreatLevel::Caution => (
                    PushPullMode::Push,
                    PushPullReason::TenpaiAgainstCautionOpenHand,
                ),
                _ => (
                    PushPullMode::Fold,
                    PushPullReason::WeakTenpaiAgainstHighOpenHand,
                ),
            };
            assert_eq!(
                inputs.has_only_caution_open_hand_threats(),
                level == OpenHandThreatLevel::Caution,
                "{facts:?}"
            );
            assert_actionable_open_hand_decision(&inputs, mode, reason);

            // strong tenpai と選択打牌 hard-safe は level に関係なく既存 reason を優先する。
            assert_actionable_open_hand_decision(
                &PushPullInputs {
                    offense: Some(strong_tenpai_offense()),
                    ..inputs
                },
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstHighOpenHand,
            );
            assert_actionable_open_hand_decision(
                &with_selected_normal_discard_hard_safe(inputs),
                PushPullMode::Push,
                PushPullReason::SafeTenpaiAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn a_reach_keeps_the_strong_tenpai_threshold_with_only_caution() {
        let mut facts = late_one_meld_caution_facts();
        facts[2].reached = true;
        let combined = inputs_with_threats(1, false, false, Some(weak_tenpai_offense()), facts);

        assert!(combined.has_combined_threat());
        assert!(combined.has_only_caution_open_hand_threats());
        assert_decision(
            &combined,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstCombinedThreat,
        );

        let mut danger_facts = danger_open_hand_facts();
        danger_facts[2].reached = true;
        assert_decision(
            &inputs_with_threats(1, false, false, Some(weak_tenpai_offense()), danger_facts),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstCombinedThreat,
        );

        // Reach だけの局面も Caution-only の例外を使わない。
        let reach_only = inputs(1, false, Some(weak_tenpai_offense()));
        assert!(!reach_only.has_only_caution_open_hand_threats());
        assert_decision(
            &reach_only,
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstReach,
        );
    }

    #[test]
    fn weak_tenpai_against_an_actionable_open_hand_folds() {
        // 待ち枚数不足・恒常フリテン・フリテン判定不能はどれも強いテンパイにしない。
        for offense in [
            weak_tenpai_offense(),
            tenpai_offense(7, PermanentFuriten::Yes),
            tenpai_offense(20, PermanentFuriten::Unknown),
            offense(0, 20, 5),
        ] {
            assert_actionable_open_hand_decision(
                &danger_open_hand_inputs(Some(offense)),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn the_actionable_open_hand_tenpai_boundary_matches_the_reach_boundary() {
        for (remaining, furiten, mode) in [
            (6, PermanentFuriten::No, PushPullMode::Push),
            (5, PermanentFuriten::No, PushPullMode::Fold),
            (8, PermanentFuriten::Yes, PushPullMode::Push),
            (7, PermanentFuriten::Yes, PushPullMode::Fold),
        ] {
            let offense = tenpai_offense(remaining, furiten);
            let reason = if mode == PushPullMode::Push {
                PushPullReason::StrongTenpaiAgainstHighOpenHand
            } else {
                PushPullReason::WeakTenpaiAgainstHighOpenHand
            };
            assert_actionable_open_hand_decision(
                &danger_open_hand_inputs(Some(offense)),
                mode,
                reason,
            );
        }
    }

    #[test]
    fn an_actionable_open_hand_threat_alone_uses_the_base_weighted_total_threshold() {
        // actionable OpenHandThreat 単独はリーチ者がいないので、親リーチの 1.5 倍は適用しない。
        let exact = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN);
        let below = weighted_total_tenpai_offense(TENPAI_PUSH_WEIGHTED_TOTAL_MIN - 1);

        let inputs = danger_open_hand_inputs(Some(exact));
        assert_eq!(inputs.opponent_reach_count, 0);
        assert!(!inputs.dealer_reacher);
        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Push,
            PushPullReason::StrongTenpaiAgainstHighOpenHand,
        );
        assert_actionable_open_hand_decision(
            &danger_open_hand_inputs(Some(below)),
            PushPullMode::Fold,
            PushPullReason::WeakTenpaiAgainstHighOpenHand,
        );
    }

    #[test]
    fn iishanten_without_an_expected_self_tsumo_value_against_an_actionable_open_hand_folds() {
        // 攻撃価値を確認できない一向聴は押さない。旧 strong / complete / dealer / high-value の
        // 一向聴補正は復活させない。
        let cases = [
            offense(1, 16, 4),
            offense_with_shape(1, 8, 2, IishantenShape::Weak),
            offense_with_shape(1, 7, 2, IishantenShape::Weak),
            offense_with_shape(1, 6, 2, IishantenShape::Complete),
            // 実戦で Neutral になっていた局面と同じ受け入れ8枚 / 3種類の完全一向聴。
            offense_with_shape(1, 8, 3, IishantenShape::Complete),
            offense_with_shape_and_proxy(1, 7, 2, IishantenShape::Weak, 4, 1, 0),
            offense_with_shape_and_proxy(1, 6, 2, IishantenShape::Weak, 6, 1, 2),
        ];

        for offense in cases {
            for self_dealer in [false, true] {
                assert_actionable_open_hand_decision(
                    &danger_open_hand_inputs_with_dealer(self_dealer, Some(offense)),
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstHighOpenHand,
                );
            }
        }
    }

    #[test]
    fn iishanten_against_an_actionable_open_hand_uses_the_base_expected_self_tsumo_threshold() {
        // 他家リーチがいないので親リーチ threshold は使わない。
        for (points, mode, reason) in [
            (
                999,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstHighOpenHand,
            ),
            (
                1_000,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            ),
        ] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));

            for self_dealer in [false, true] {
                assert_actionable_open_hand_decision(
                    &danger_open_hand_inputs_with_dealer(self_dealer, Some(offense)),
                    mode,
                    reason,
                );
            }
        }
    }

    #[test]
    fn a_hard_safe_selected_iishanten_discard_against_an_actionable_open_hand_pushes() {
        // ExpectedSelfTsumoValue が threshold 未満、または確認できなくても、選択打牌そのものが
        // 全 actionable target に hard-safe なら一向聴を維持して押す。
        for expected_self_tsumo_value in [Some(self_tsumo_points(999)), None] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(expected_self_tsumo_value);
            assert!(!is_valuable_iishanten(
                &offense,
                &danger_open_hand_inputs(None)
            ));

            for self_dealer in [false, true] {
                assert_actionable_open_hand_decision(
                    &with_selected_normal_discard_hard_safe(danger_open_hand_inputs_with_dealer(
                        self_dealer,
                        Some(offense),
                    )),
                    PushPullMode::Push,
                    PushPullReason::SafeIishantenAgainstHighOpenHand,
                );
            }
        }
    }

    #[test]
    fn a_non_hard_safe_selected_iishanten_discard_against_an_actionable_open_hand_folds() {
        let offense =
            iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(999)));
        let inputs = danger_open_hand_inputs(Some(offense));
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_valuable_iishanten_keeps_its_reason_with_a_hard_safe_selected_discard() {
        // ExpectedSelfTsumoValue の条件を先に評価するので、safe reason には変えない。
        let offense =
            iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(1_000)));

        for inputs in [
            danger_open_hand_inputs(Some(offense)),
            with_selected_normal_discard_hard_safe(danger_open_hand_inputs(Some(offense))),
        ] {
            assert_actionable_open_hand_decision(
                &inputs,
                PushPullMode::Push,
                PushPullReason::ValuableIishantenAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn a_hard_safe_selected_iishanten_discard_must_be_safe_for_every_actionable_open_hand_target() {
        let mut facts = danger_open_hand_facts();
        let second = open_meld_facts_of(2, 3, [false; 4], Some(0));
        facts[2] = second[2];
        let offense =
            iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(999)));

        let all_safe = with_selected_normal_discard_hard_safe(inputs_with_threats(
            0,
            false,
            false,
            Some(offense),
            facts,
        ));
        assert_actionable_open_hand_decision(
            &all_safe,
            PushPullMode::Push,
            PushPullReason::SafeIishantenAgainstHighOpenHand,
        );

        let one_unsafe = PushPullInputs {
            selected_normal_discard_hard_safe_for_all_threat_targets: false,
            ..all_safe
        };
        assert_actionable_open_hand_decision(
            &one_unsafe,
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_tile_elsewhere_in_the_hand_does_not_push_an_iishanten() {
        // actionable target の河にある 5m が手牌内にあっても、選択打牌の 9m が hard-safe でなければ
        // fact は false で、一向聴の safe-discard 例外は使わない。
        let context = threat_target_context(
            [false; 4],
            [vec![], vec![], vec![tile(16)], vec![]],
            danger_open_hand_melds(),
        );
        let facts = player_threat_facts_from_context(&context);
        assert!(hard_safe_fact(
            &context,
            TileType::new(4).unwrap(),
            tile(17)
        ));

        let mut inputs = inputs_with_threats(
            0,
            false,
            false,
            Some(iishanten_offense_with_expected_self_tsumo_value(Some(
                self_tsumo_points(999),
            ))),
            facts,
        );
        inputs.selected_normal_discard_hard_safe_for_all_threat_targets =
            hard_safe_fact(&context, TileType::new(8).unwrap(), tile(33));
        assert!(!inputs.selected_normal_discard_hard_safe_for_all_threat_targets);

        assert_actionable_open_hand_decision(
            &inputs,
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstHighOpenHand,
        );
    }

    #[test]
    fn a_hard_safe_selected_iishanten_discard_against_a_single_reach_pushes() {
        // 親子によらず、攻撃価値が閾値未満または unknown でも選択打牌が現物なら押す。
        // 閾値を満たしているときは従来どおり攻撃価値による reason を優先する。
        for (dealer_reacher, threshold) in [(false, 1_000), (true, 1_500)] {
            for self_dealer in [false, true] {
                for (value, mode, reason) in [
                    (
                        None,
                        PushPullMode::Push,
                        PushPullReason::SafeIishantenAgainstReach,
                    ),
                    (
                        Some(self_tsumo_points(0)),
                        PushPullMode::Push,
                        PushPullReason::SafeIishantenAgainstReach,
                    ),
                    (
                        Some(self_tsumo_points(threshold - 1)),
                        PushPullMode::Push,
                        PushPullReason::SafeIishantenAgainstReach,
                    ),
                    (
                        Some(self_tsumo_points(threshold)),
                        PushPullMode::Push,
                        PushPullReason::ValuableIishantenAgainstReach,
                    ),
                ] {
                    let offense = iishanten_offense_with_expected_self_tsumo_value(value);
                    assert_decision(
                        &with_selected_normal_discard_hard_safe(inputs_with_dealer(
                            1,
                            dealer_reacher,
                            self_dealer,
                            Some(offense),
                        )),
                        mode,
                        reason,
                    );
                }
            }
        }
    }

    #[test]
    fn a_hard_safe_selected_iishanten_discard_against_combined_threats_does_not_push() {
        // リーチ者と actionable target の全員に hard-safe でも、Combined の一向聴は緩和しない。
        let mut facts = danger_open_hand_facts();
        facts[2].reached = true;

        for points in [999, 1_000, 100_000] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));
            let inputs = with_selected_normal_discard_hard_safe(inputs_with_threats(
                1,
                false,
                false,
                Some(offense),
                facts,
            ));

            assert!(inputs.has_combined_threat());
            assert_decision(
                &inputs,
                PushPullMode::Fold,
                PushPullReason::IishantenAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn two_or_more_shanten_against_an_actionable_open_hand_folds() {
        for shanten in [2, 3] {
            assert_actionable_open_hand_decision(
                &danger_open_hand_inputs(Some(offense(shanten, 30, 6))),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstHighOpenHand,
            );
        }
    }

    #[test]
    fn a_reached_opponent_with_an_actionable_open_hand_uses_the_combined_policy() {
        // player 1 がリーチ、player 2 が3副露の Danger。押し引きは複合 threat policy になる。
        let facts = open_meld_facts_of(2, 3, [false, true, false, false], Some(0));
        assert!(facts[1].reached);
        assert_eq!(facts[2].open_meld_count, 3);

        let cases = [
            (None, PushPullReason::MissingOffenseAgainstCombinedThreat),
            (
                Some(strong_tenpai_offense()),
                PushPullReason::StrongTenpaiAgainstCombinedThreat,
            ),
            (
                Some(weak_tenpai_offense()),
                PushPullReason::WeakTenpaiAgainstCombinedThreat,
            ),
            (
                Some(offense_with_shape(1, 8, 2, IishantenShape::Weak)),
                PushPullReason::IishantenAgainstCombinedThreat,
            ),
            (
                Some(offense_with_shape(1, 6, 2, IishantenShape::Complete)),
                PushPullReason::IishantenAgainstCombinedThreat,
            ),
            (
                Some(offense(2, 20, 4)),
                PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
            ),
        ];

        for (offense, reason) in cases {
            for self_dealer in [false, true] {
                let melded = inputs_with_threats(1, false, self_dealer, offense, facts);
                assert!(melded.has_combined_threat());
                assert_eq!(
                    decide_push_pull(&melded).reason,
                    reason,
                    "{offense:?} self_dealer={self_dealer}"
                );
            }
        }
    }

    #[test]
    fn a_reached_player_is_not_an_actionable_open_hand_threat() {
        // 副露しているリーチ者は OpenHandThreat の対象外。リーチ由来の危険度と二重適用しない。
        let facts = open_meld_facts_of(1, 3, [false, true, false, false], Some(0));
        assert!(facts[1].reached);
        assert_eq!(facts[1].open_meld_count, 3);

        let inputs = inputs_with_threats(0, false, false, Some(offense(2, 20, 4)), facts);
        assert!(!inputs.has_actionable_open_hand_threat());

        let decision = decide_push_pull(&inputs);
        assert_eq!(decision.mode, PushPullMode::Push);
        assert_eq!(decision.reason, PushPullReason::NoThreat);
    }

    #[test]
    fn an_unknown_player_id_is_not_guessed_as_an_actionable_open_hand_threat() {
        let facts = open_meld_facts_of(1, 3, [false; 4], None);
        assert_eq!(facts[1].open_meld_count, 3);
        assert_eq!(facts[1].is_self, None);

        let inputs = inputs_with_threats(0, false, false, Some(offense(2, 20, 4)), facts);
        assert!(!inputs.has_actionable_open_hand_threat());

        let decision = decide_push_pull(&inputs);
        assert_eq!(decision.mode, PushPullMode::Push);
        assert_eq!(decision.reason, PushPullReason::NoThreat);
    }

    #[test]
    fn the_open_hand_classification_is_derived_from_the_same_facts() {
        // 押し引き入力の classification は facts から一度だけ導出する。押し引き側で分類し直さない。
        let context = opponent_meld_context([false, false, false, true]);
        let inputs = push_pull_inputs_from_context(&context, &[]);

        assert_eq!(
            inputs.open_hand_threats,
            classify_open_hand_threats(&inputs.player_threats)
        );
    }

    // ---- RiichiThreat + actionable OpenHandThreat の複合 threat に対する押し引き ----

    // player 1 がリーチ、player 2 が3副露で Danger になる facts。
    fn combined_threat_facts() -> [PlayerThreatFacts; 4] {
        open_meld_facts_of(2, 3, [false, true, false, false], Some(0))
    }

    // player 1 と player 3 がリーチ、player 2 が3副露で Danger になる facts。
    fn multiple_reach_combined_threat_facts() -> [PlayerThreatFacts; 4] {
        open_meld_facts_of(2, 3, [false, true, false, true], Some(0))
    }

    // 子リーチ1人 + Caution / Danger の副露相手1人。
    fn combined_threat_inputs(offense: Option<PushPullOffenseState>) -> PushPullInputs {
        inputs_with_threats(1, false, false, offense, combined_threat_facts())
    }

    fn assert_combined_threat_decision(
        inputs: &PushPullInputs,
        mode: PushPullMode,
        reason: PushPullReason,
    ) {
        assert!(inputs.has_combined_threat());
        let decision = decide_push_pull(inputs);
        assert_eq!(decision.mode, mode, "{:?}", inputs.offense);
        assert_eq!(decision.reason, reason, "{:?}", inputs.offense);
    }

    #[test]
    fn a_riichi_with_an_actionable_open_hand_is_a_combined_threat() {
        // リーチ者と Caution / Danger の副露相手が同時にいる場合だけ複合 threat。
        let facts = combined_threat_facts();
        assert_eq!(reached_opponent_count(&facts), 1);

        let combined = inputs_with_threats(1, false, false, Some(strong_tenpai_offense()), facts);
        assert!(combined.has_combined_threat());

        // リーチ者だけ、Caution / Danger の副露相手だけの局面は複合 threat にしない。
        let riichi_only = inputs(1, false, Some(strong_tenpai_offense()));
        assert!(!riichi_only.has_combined_threat());
        let open_hand_only = danger_open_hand_inputs(Some(strong_tenpai_offense()));
        assert!(!open_hand_only.has_combined_threat());
    }

    #[test]
    fn a_present_open_hand_with_a_riichi_is_not_a_combined_threat() {
        // Present の副露相手は複合 threat に含めない。リーチだけの reason になる。
        let facts = open_meld_facts_of(2, 1, [false, true, false, false], Some(0));
        let inputs = inputs_with_threats(1, false, false, Some(strong_tenpai_offense()), facts);

        assert!(!inputs.has_actionable_open_hand_threat());
        assert!(!inputs.has_combined_threat());

        let decision = decide_push_pull(&inputs);
        assert_eq!(decision.mode, PushPullMode::Push);
        assert_eq!(decision.reason, PushPullReason::StrongTenpaiAgainstReach);
    }

    #[test]
    fn missing_offense_against_a_combined_threat_folds() {
        // 情報不足で強いテンパイと確認できないため降りる。
        assert_combined_threat_decision(
            &combined_threat_inputs(None),
            PushPullMode::Fold,
            PushPullReason::MissingOffenseAgainstCombinedThreat,
        );
    }

    #[test]
    fn strong_tenpai_against_a_combined_threat_pushes() {
        // 複合 threat でも強いテンパイなら押す。
        for shanten in [0, -1] {
            let offense = PushPullOffenseState {
                min_shanten_after_discard: shanten,
                ..strong_tenpai_offense()
            };
            assert_combined_threat_decision(
                &combined_threat_inputs(Some(offense)),
                PushPullMode::Push,
                PushPullReason::StrongTenpaiAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn weak_tenpai_against_a_combined_threat_folds() {
        for offense in [
            weak_tenpai_offense(),
            tenpai_offense(7, PermanentFuriten::Yes),
            tenpai_offense(20, PermanentFuriten::Unknown),
            offense(0, 20, 5),
        ] {
            assert_combined_threat_decision(
                &combined_threat_inputs(Some(offense)),
                PushPullMode::Fold,
                PushPullReason::WeakTenpaiAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn the_combined_threat_tenpai_boundary_matches_the_reach_boundary() {
        // 親リーチ・複数リーチとの複合でも境界は同じ。
        let cases = [
            (6, PermanentFuriten::No, PushPullMode::Push),
            (5, PermanentFuriten::No, PushPullMode::Fold),
            (8, PermanentFuriten::Yes, PushPullMode::Push),
            (7, PermanentFuriten::Yes, PushPullMode::Fold),
        ];
        let multiple = multiple_reach_combined_threat_facts();
        assert_eq!(reached_opponent_count(&multiple), 2);

        for (remaining, furiten, mode) in cases {
            let offense = Some(tenpai_offense(remaining, furiten));
            let reason = if mode == PushPullMode::Push {
                PushPullReason::StrongTenpaiAgainstCombinedThreat
            } else {
                PushPullReason::WeakTenpaiAgainstCombinedThreat
            };

            assert_combined_threat_decision(&combined_threat_inputs(offense), mode, reason);
            assert_combined_threat_decision(
                &inputs_with_threats(1, true, false, offense, combined_threat_facts()),
                mode,
                reason,
            );
            assert_combined_threat_decision(
                &inputs_with_threats(2, false, false, offense, multiple),
                mode,
                reason,
            );
        }
    }

    #[test]
    fn iishanten_without_an_expected_self_tsumo_value_against_a_combined_threat_folds() {
        let cases = [
            offense(1, 8, 2),
            offense_with_shape(1, 6, 2, IishantenShape::Complete),
            offense_with_shape_and_proxy(1, 4, 1, IishantenShape::Unknown, 6, 1, 2),
            offense(1, 4, 1),
        ];

        for offense in cases {
            for self_dealer in [false, true] {
                assert_combined_threat_decision(
                    &inputs_with_threats(
                        1,
                        false,
                        self_dealer,
                        Some(offense),
                        combined_threat_facts(),
                    ),
                    PushPullMode::Fold,
                    PushPullReason::IishantenAgainstCombinedThreat,
                );
            }
        }
    }

    #[test]
    fn iishanten_against_a_combined_threat_folds_even_with_a_very_high_expected_self_tsumo_value() {
        // 親リーチの有無・リーチ者数・自分が親かどうかによらず、Combined の一向聴は降りる。
        for points in [1_000, 1_500, 100_000] {
            let offense =
                iishanten_offense_with_expected_self_tsumo_value(Some(self_tsumo_points(points)));
            for facts in [
                combined_threat_facts(),
                multiple_reach_combined_threat_facts(),
            ] {
                for dealer_reacher in [false, true] {
                    for self_dealer in [false, true] {
                        assert_combined_threat_decision(
                            &inputs_with_threats(
                                1,
                                dealer_reacher,
                                self_dealer,
                                Some(offense),
                                facts,
                            ),
                            PushPullMode::Fold,
                            PushPullReason::IishantenAgainstCombinedThreat,
                        );
                    }
                }
            }
        }
        assert_combined_threat_decision(
            &inputs_with_threats(
                1,
                true,
                false,
                Some(iishanten_offense_with_expected_self_tsumo_value(Some(
                    u64::MAX,
                ))),
                combined_threat_facts(),
            ),
            PushPullMode::Fold,
            PushPullReason::IishantenAgainstCombinedThreat,
        );
    }

    #[test]
    fn two_or_more_shanten_against_a_combined_threat_folds() {
        for shanten in [2, 3] {
            assert_combined_threat_decision(
                &combined_threat_inputs(Some(offense(shanten, 30, 6))),
                PushPullMode::Fold,
                PushPullReason::TwoOrMoreShantenAgainstCombinedThreat,
            );
        }
    }

    #[test]
    fn the_current_policy_never_returns_neutral() {
        // Neutral は NodocchiAgent の action 順序としては残しているが、現在の policy は返さない。
        let offenses = [
            None,
            Some(strong_tenpai_offense()),
            Some(weak_tenpai_offense()),
            Some(tenpai_offense(8, PermanentFuriten::Yes)),
            Some(tenpai_offense(20, PermanentFuriten::Unknown)),
            Some(offense(0, 20, 5)),
            Some(offense(1, 16, 4)),
            Some(offense(2, 20, 4)),
        ];

        for offense in offenses {
            for inputs in [
                inputs(0, false, offense),
                inputs(1, false, offense),
                inputs(1, true, offense),
                inputs(2, false, offense),
                danger_open_hand_inputs(offense),
                combined_threat_inputs(offense),
            ] {
                assert_ne!(
                    decide_push_pull(&inputs).mode,
                    PushPullMode::Neutral,
                    "{offense:?}"
                );
            }
        }
    }

    #[test]
    fn every_threat_kind_shares_the_same_boundary() {
        // リーチだけ / actionable OpenHand だけ / 複合 のどれでも、mode の境界は同じで reason だけが変わる。
        let cases = [
            (None, PushPullMode::Fold),
            (Some(strong_tenpai_offense()), PushPullMode::Push),
            (Some(weak_tenpai_offense()), PushPullMode::Fold),
            (Some(offense(1, 16, 4)), PushPullMode::Fold),
            (Some(offense(2, 20, 4)), PushPullMode::Fold),
        ];

        for (offense, mode) in cases {
            assert_eq!(
                decide_push_pull(&inputs(1, false, offense)).mode,
                mode,
                "riichi {offense:?}"
            );
            assert_eq!(
                decide_push_pull(&danger_open_hand_inputs(offense)).mode,
                mode,
                "open hand {offense:?}"
            );
            assert_eq!(
                decide_push_pull(&combined_threat_inputs(offense)).mode,
                mode,
                "combined {offense:?}"
            );
        }
    }

    #[test]
    fn the_combined_threat_is_derived_from_the_shared_classification() {
        // 複合 threat の判定は既存のリーチ情報と classification をそのまま使う。
        let inputs = combined_threat_inputs(Some(offense(1, 8, 2)));

        assert_eq!(
            inputs.has_combined_threat(),
            inputs.opponent_reach_count >= 1
                && has_actionable_open_hand_threat(&inputs.open_hand_threats)
        );
    }
}
