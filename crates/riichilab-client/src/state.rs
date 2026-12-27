use bot_core::{DoubleRiichiFacts, GameContext, RiichiSituationFacts};
use bot_logic::{HistoryFuritenFacts, TileType};

use crate::protocol::MjaiEvent;

const PLAYER_COUNT: usize = 4;

/// 第一巡の履歴。ダブル立直が成立し得る区間そのもの。
///
/// MJAI の `reach` event には通常立直とダブル立直の区別が無いので、宣言が第一巡の自分の第一打
/// だったかを event 履歴から判定する。この enum がその唯一の source of truth で、他の層で
/// 第一巡を判定し直さない。
///
/// `start_kyoku` を観測して初めて追跡を開始する。観測していない履歴では「第一巡ではない」とも
/// 推測せず [`FirstTurn::Unknown`] のままにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FirstTurn {
    /// 局の開始を観測していないため、第一巡かどうかを判別できない。
    #[default]
    Unknown,
    /// 第一巡の途中。`discarded` は各 player が第一打を終えたか。
    Active { discarded: [bool; PLAYER_COUNT] },
    /// 第一巡は終了した。以降のリーチはダブル立直にならない。
    Ended,
}

impl FirstTurn {
    /// 指定 player が今この時点でリーチを宣言した場合、ダブル立直になるか。
    ///
    /// 第一巡の途中で、その player がまだ第一打を切っていない場合だけ `Some(true)`。履歴が
    /// 不足している場合は `false` と推測せず `None`。
    fn declares_double_riichi(self, player: usize) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::Ended => Some(false),
            Self::Active { discarded } => Some(!discarded.get(player).copied().unwrap_or(true)),
        }
    }

    /// 打牌を1つ反映する。4人全員の第一打が終わった時点で第一巡は終了する。
    fn on_dahai(&mut self, actor: u8) {
        let Self::Active { discarded } = self else {
            return;
        };
        if let Some(done) = discarded.get_mut(usize::from(actor)) {
            *done = true;
        }
        if discarded.iter().all(|done| *done) {
            *self = Self::Ended;
        }
    }

    /// 鳴き・槓を反映する。第一巡中かどうかを判別できない履歴でも、鳴き・槓を観測した以上は
    /// 以降ダブル立直にならないと確定できる。
    fn on_call(&mut self) {
        *self = Self::Ended;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationState {
    seat_id: Option<u8>,
    last_tsumo: Option<String>,
    pending_reach: [bool; PLAYER_COUNT],
    active_reach: [bool; PLAYER_COUNT],
    // 宣言済みリーチがダブル立直だったか。未リーチと判別不能はどちらも None。
    declared_double_riichi: [Option<bool>; PLAYER_COUNT],
    // 今この打牌でロンされた場合に一発が成立するか。判別不能は None。
    ippatsu: [Option<bool>; PLAYER_COUNT],
    first_turn: FirstTurn,
    post_reach_passed_tiles: [Vec<TileType>; PLAYER_COUNT],
    temporary_passed_tiles: Option<[Vec<TileType>; PLAYER_COUNT]>,
    same_hand_passed_tiles: Option<[Vec<TileType>; PLAYER_COUNT]>,
    pending_passed_tile: Option<(u8, TileType)>,
    history_furiten: HistoryFuritenFacts,
    own_tsumo_pending_discard: bool,
}

impl ValidationState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seat_id(&self) -> Option<u8> {
        self.seat_id
    }

    pub fn last_tsumo(&self) -> Option<&str> {
        self.last_tsumo.as_deref()
    }

    pub fn is_reach_pending(&self, player: usize) -> bool {
        self.pending_reach.get(player).copied().unwrap_or(false)
    }

    pub fn is_reach_active(&self, player: usize) -> bool {
        self.active_reach.get(player).copied().unwrap_or(false)
    }

    /// 指定 player が今この時点でリーチを宣言した場合、ダブル立直になるか。
    ///
    /// 第一巡の履歴が不足していて判別できない場合は `false` と推測せず `None`。
    pub fn double_riichi_eligible(&self, player: usize) -> Option<bool> {
        self.first_turn.declares_double_riichi(player)
    }

    /// 指定 player の宣言済みリーチがダブル立直だったか。
    ///
    /// 宣言時点の第一巡状態から確定させた値をそのまま保持するので、第一巡が終わっても失われ
    /// ない。まだリーチしていない場合と、宣言を観測できず判別できない場合はどちらも `None`。
    pub fn declared_double_riichi(&self, player: usize) -> Option<bool> {
        self.declared_double_riichi.get(player).copied().flatten()
    }

    /// 指定 player が今この打牌でロンした場合、一発が成立するか。
    ///
    /// リーチ宣言打を観測した時点で `Some(true)` になり、鳴き・槓か本人の次のツモで
    /// `Some(false)` へ落ちる。宣言を観測していない履歴では `false` と推測せず `None`。
    pub fn ippatsu(&self, player: usize) -> Option<bool> {
        self.ippatsu.get(player).copied().flatten()
    }

    /// 各 player のリーチ状況依存役に関する観測事実。
    ///
    /// ダブル立直と一発はどちらも MJAI の `reach` event だけでは分からないので、この event
    /// 履歴を唯一の source of truth にする。
    pub fn riichi_situation_facts(&self) -> RiichiSituationFacts {
        RiichiSituationFacts {
            declared_double_riichi: self.declared_double_riichi,
            ippatsu: self.ippatsu,
        }
    }

    /// 自分のダブル立直に関する観測事実。
    ///
    /// 自席を特定できない場合は player 0 などを推測せず、どちらの事実も unknown にする。
    /// observation の `reached` にはダブル立直かどうかの情報が無いので、この event 履歴だけを
    /// source of truth にする。
    pub fn own_double_riichi_facts(&self) -> DoubleRiichiFacts {
        let Some(player) = self.seat_id.map(usize::from) else {
            return DoubleRiichiFacts::default();
        };
        DoubleRiichiFacts {
            eligible: self.double_riichi_eligible(player),
            declared: self.declared_double_riichi(player),
        }
    }

    pub fn post_reach_passed_tiles(&self) -> &[Vec<TileType>; PLAYER_COUNT] {
        &self.post_reach_passed_tiles
    }

    pub fn temporary_passed_tiles(&self) -> Option<&[Vec<TileType>; PLAYER_COUNT]> {
        self.temporary_passed_tiles.as_ref()
    }

    pub fn same_hand_passed_tiles(&self) -> Option<&[Vec<TileType>; PLAYER_COUNT]> {
        self.same_hand_passed_tiles.as_ref()
    }

    pub fn history_furiten(&self) -> HistoryFuritenFacts {
        self.history_furiten
    }

    /// 局面の observation にイベント履歴を重ねる。live client と capture replay で共有する。
    pub fn context_with_history(&self, context: GameContext) -> GameContext {
        context
            .with_post_reach_passed_tiles(self.post_reach_passed_tiles().clone())
            .with_reaction_source_player(self.reaction_source_player())
            .with_temporary_passed_tiles(self.temporary_passed_tiles().cloned())
            .with_same_hand_passed_tiles(self.same_hand_passed_tiles().cloned())
            .with_history_furiten_facts(self.history_furiten())
            .with_double_riichi_facts(self.own_double_riichi_facts())
            .with_riichi_situation_facts(self.riichi_situation_facts())
    }

    /// 現在 response を待っている直前の打牌者。
    ///
    /// `pending_passed_tile` が無い局面では reaction 元を推測せず `None` を返す。
    pub fn reaction_source_player(&self) -> Option<u8> {
        self.pending_passed_tile.map(|(actor, _)| actor)
    }

    /// 解釈できない server event を跨いで直前の reaction source が有効だと推測しない。
    pub fn invalidate_reaction_source_player(&mut self) {
        self.pending_passed_tile = None;
    }

    /// server event を live client と replay で共通の validation state へ反映する。
    pub fn on_event(&mut self, event: &MjaiEvent) {
        match event {
            MjaiEvent::StartGame { id, .. } => self.on_start_game(*id),
            MjaiEvent::StartKyoku { .. } => self.on_start_kyoku(),
            MjaiEvent::Tsumo { actor, pai } => self.on_tsumo(*actor, pai.clone()),
            MjaiEvent::Dahai {
                actor,
                pai,
                tsumogiri,
            } => self.on_dahai_with_tsumogiri(*actor, pai, *tsumogiri),
            MjaiEvent::Chi { actor, .. }
            | MjaiEvent::Pon { actor, .. }
            | MjaiEvent::Daiminkan { actor, .. }
            | MjaiEvent::Ankan { actor, .. } => self.on_call(*actor),
            MjaiEvent::Kakan { actor, pai, .. } => self.on_kakan(*actor, pai),
            MjaiEvent::Reach { actor } => self.on_reach(*actor),
            MjaiEvent::Hora { .. } => self.on_hora(),
            MjaiEvent::Ryukyoku { .. }
            | MjaiEvent::EndKyoku { .. }
            | MjaiEvent::RequestAction { .. }
            | MjaiEvent::ActionAck { .. }
            | MjaiEvent::EndGame { .. }
            | MjaiEvent::ValidationResult { .. } => {}
        }
    }

    pub fn on_start_game(&mut self, id: u8) {
        self.seat_id = Some(id);
        self.last_tsumo = None;
        self.reset_reach_tracking();
        // 局の開始はまだ観測していないので、第一巡かどうかは判別できない。
        self.first_turn = FirstTurn::Unknown;
        self.history_furiten = HistoryFuritenFacts::default();
        self.own_tsumo_pending_discard = false;
    }

    pub fn on_start_kyoku(&mut self) {
        self.reset_reach_tracking();
        self.start_passed_tracking();
        self.first_turn = FirstTurn::Active {
            discarded: [false; PLAYER_COUNT],
        };
        // 局の開始を観測できたので、まだ誰もリーチしていない事実から一発なしが確定する。
        self.ippatsu = [Some(false); PLAYER_COUNT];
        self.last_tsumo = None;
        self.history_furiten = HistoryFuritenFacts {
            same_turn: Some(false),
            riichi_missed_win: Some(false),
        };
        self.own_tsumo_pending_discard = false;
    }

    pub fn on_tsumo(&mut self, actor: u8, pai: String) {
        self.confirm_pending_passed_tile();
        self.clear_temporary_passed_tiles(actor);
        // 本人の次のツモで一発の区間は終わる。未リーチの player も同じく一発にならない。
        if let Some(ippatsu) = self.ippatsu.get_mut(usize::from(actor)) {
            *ippatsu = Some(false);
        }
        if Some(actor) == self.seat_id {
            self.own_tsumo_pending_discard = true;
            if pai != "?" {
                self.last_tsumo = Some(pai);
            }
        }
    }

    pub fn on_reach(&mut self, actor: u8) {
        if let Some(pending) = self.pending_reach.get_mut(usize::from(actor)) {
            *pending = true;
        }
    }

    pub fn on_dahai(&mut self, actor: u8, pai: &str) {
        self.on_dahai_with_tsumogiri(actor, pai, None);
    }

    pub fn on_dahai_with_tsumogiri(&mut self, actor: u8, pai: &str, tsumogiri: Option<bool>) {
        if usize::from(actor) >= PLAYER_COUNT {
            return;
        }
        if Some(actor) == self.seat_id {
            if self.own_tsumo_pending_discard {
                self.history_furiten.same_turn = Some(false);
            }
            self.own_tsumo_pending_discard = false;
            self.last_tsumo = None;
        }
        self.confirm_pending_passed_tile();
        if tsumogiri != Some(true) {
            self.clear_same_hand_passed_tiles(actor);
        }
        self.record_post_reach_passed_tile(actor, pai);
        // 宣言牌を切る前の第一巡状態でダブル立直かを確定させてから、この打牌を第一巡へ反映する。
        self.establish_pending_reach(actor);
        self.first_turn.on_dahai(actor);
        self.set_pending_passed_tile(actor, pai);
    }

    /// 鳴き・槓を反映する。手牌変化に加えて第一巡を終了させる。
    ///
    /// 暗槓も第一巡を終了させるので、加槓・大明槓・チー・ポンと同じ扱いにする。
    pub fn on_call(&mut self, actor: u8) {
        self.on_hand_change(actor);
        self.first_turn.on_call();
        // 鳴き・槓が入れば、誰の一発も成立しなくなる。観測できた以上は unknown ではなく
        // 「一発なし」が確定する。
        self.ippatsu = [Some(false); PLAYER_COUNT];
    }

    /// 鳴き・槓による手牌変化。直前のロン機会は見逃されて局が継続したと確定してから、
    /// actor の旧手牌に対する一時安全情報を消す。
    ///
    /// 第一巡の終了も伴うので、入口は [`Self::on_call`] / [`Self::on_kakan`] だけにする。
    fn on_hand_change(&mut self, actor: u8) {
        self.confirm_pending_passed_tile();
        self.clear_temporary_passed_tiles(actor);
        self.clear_same_hand_passed_tiles(actor);
    }

    /// 加槓による手牌変化を反映し、加槓牌を新しいロン機会として pending にする。
    pub fn on_kakan(&mut self, actor: u8, pai: &str) {
        if usize::from(actor) >= PLAYER_COUNT {
            return;
        }
        self.on_call(actor);
        self.set_pending_passed_tile(actor, pai);
    }

    /// 和了イベントでは直前のロン機会が「通った」とは言えないため pending を破棄する。
    pub fn on_hora(&mut self) {
        self.pending_passed_tile = None;
    }

    /// legal Hora を選ばなかった claim decision を履歴依存フリテンとして記録する。
    ///
    /// 自摸直後の Hora はツモ和了なので対象外。過去の履歴が unknown でも、今回観測した
    /// 見逃しで同巡内フリテンは確定する。リーチ成立を観測できた場合だけリーチ後見逃しも確定する。
    pub fn on_action_response(&mut self, ron_legal: bool, chose_hora: bool) {
        if !ron_legal || chose_hora || self.own_tsumo_pending_discard {
            return;
        }
        let Some(player) = self.seat_id.map(usize::from) else {
            return;
        };
        self.history_furiten.same_turn = Some(true);
        if self.is_reach_active(player) {
            self.history_furiten.riichi_missed_win = Some(true);
        }
    }

    /// Hora が合法だった request の応答が capture に無い場合、見逃しの有無を断定できない。
    /// 自摸和了の機会は対象外。すでに確定したフリテンは維持する。
    pub fn on_unobserved_hora_response(&mut self) {
        if self.own_tsumo_pending_discard {
            return;
        }
        if self.history_furiten.same_turn != Some(true) {
            self.history_furiten.same_turn = None;
        }
        if self
            .seat_id
            .is_none_or(|seat| self.is_reach_active(usize::from(seat)))
            && self.history_furiten.riichi_missed_win != Some(true)
        {
            self.history_furiten.riichi_missed_win = None;
        }
    }

    pub fn actor_or_default(&self) -> u8 {
        self.seat_id.unwrap_or(0)
    }

    fn reset_reach_tracking(&mut self) {
        self.pending_reach = [false; PLAYER_COUNT];
        self.active_reach = [false; PLAYER_COUNT];
        self.declared_double_riichi = [None; PLAYER_COUNT];
        self.ippatsu = [None; PLAYER_COUNT];
        self.post_reach_passed_tiles = Default::default();
        self.temporary_passed_tiles = None;
        self.same_hand_passed_tiles = None;
        self.pending_passed_tile = None;
    }

    fn start_passed_tracking(&mut self) {
        self.temporary_passed_tiles = Some(Default::default());
        self.same_hand_passed_tiles = Some(Default::default());
        self.pending_passed_tile = None;
    }

    fn confirm_pending_passed_tile(&mut self) {
        let Some((actor, tile)) = self.pending_passed_tile.take() else {
            return;
        };
        for passed in [
            self.temporary_passed_tiles.as_mut(),
            self.same_hand_passed_tiles.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            for (player, tiles) in passed.iter_mut().enumerate() {
                if player != usize::from(actor) && !tiles.contains(&tile) {
                    tiles.push(tile);
                }
            }
        }
    }

    fn set_pending_passed_tile(&mut self, actor: u8, pai: &str) {
        self.pending_passed_tile = TileType::from_mjai_type_str(pai)
            .ok()
            .map(|tile| (actor, tile));
    }

    fn clear_temporary_passed_tiles(&mut self, actor: u8) {
        if let Some(tiles) = self
            .temporary_passed_tiles
            .as_mut()
            .and_then(|passed| passed.get_mut(usize::from(actor)))
        {
            tiles.clear();
        }
    }

    fn clear_same_hand_passed_tiles(&mut self, actor: u8) {
        if let Some(tiles) = self
            .same_hand_passed_tiles
            .as_mut()
            .and_then(|passed| passed.get_mut(usize::from(actor)))
        {
            tiles.clear();
        }
    }

    fn record_post_reach_passed_tile(&mut self, actor: u8, pai: &str) {
        let Ok(tile) = TileType::from_mjai_type_str(pai) else {
            return;
        };
        for player in 0..PLAYER_COUNT {
            if player == usize::from(actor) || !self.active_reach[player] {
                continue;
            }
            if !self.post_reach_passed_tiles[player].contains(&tile) {
                self.post_reach_passed_tiles[player].push(tile);
            }
        }
    }

    /// 宣言牌の打牌でリーチを成立させ、そのリーチがダブル立直だったかも同時に確定させる。
    ///
    /// 判定に使うのは宣言牌を切る前の第一巡状態で、`reach` event と宣言牌 `dahai` の時系列
    /// だけを見る。確定させた結論は第一巡が終わっても保持する。
    fn establish_pending_reach(&mut self, actor: u8) {
        let player = usize::from(actor);
        if self.is_reach_pending(player) {
            self.pending_reach[player] = false;
            self.active_reach[player] = true;
            self.declared_double_riichi[player] = self.first_turn.declares_double_riichi(player);
            // 宣言打を観測したので、ここから本人の次のツモまでは一発の区間になる。
            self.ippatsu[player] = Some(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_has_no_seat_and_no_tsumo() {
        let state = ValidationState::new();
        assert_eq!(state.seat_id(), None);
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn on_start_game_sets_seat_id() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        assert_eq!(state.seat_id(), Some(0));
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn on_start_game_clears_last_tsumo() {
        let mut state = ValidationState::new();
        state.on_start_game(1);
        state.on_tsumo(1, "6p".to_string());
        assert_eq!(state.last_tsumo(), Some("6p"));
        state.on_start_game(2);
        assert_eq!(state.seat_id(), Some(2));
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn own_tsumo_is_recorded() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "6p".to_string());
        assert_eq!(state.last_tsumo(), Some("6p"));
    }

    #[test]
    fn other_players_tsumo_is_ignored() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(1, "6p".to_string());
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn tsumo_before_start_game_is_ignored() {
        let mut state = ValidationState::new();
        state.on_tsumo(0, "6p".to_string());
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn hidden_tsumo_pai_is_ignored() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "?".to_string());
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn own_dahai_clears_last_tsumo() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "6p".to_string());
        state.on_dahai(0, "6p");
        assert_eq!(state.last_tsumo(), None);
    }

    #[test]
    fn other_players_dahai_does_not_clear_last_tsumo() {
        let mut state = ValidationState::new();
        state.on_start_game(0);
        state.on_tsumo(0, "6p".to_string());
        state.on_dahai(1, "6p");
        assert_eq!(state.last_tsumo(), Some("6p"));
    }

    #[test]
    fn actor_or_default_falls_back_to_zero() {
        let mut state = ValidationState::new();
        assert_eq!(state.actor_or_default(), 0);
        state.on_start_game(3);
        assert_eq!(state.actor_or_default(), 3);
    }

    mod history_furiten {
        use super::*;

        fn started() -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            state.on_start_kyoku();
            state
        }

        #[test]
        fn is_unknown_until_a_kyoku_start_is_observed() {
            let state = ValidationState::new();
            assert_eq!(state.history_furiten(), HistoryFuritenFacts::default());
        }

        #[test]
        fn non_riichi_legal_ron_pass_sets_same_turn_only() {
            let mut state = started();
            state.on_action_response(true, false);
            assert_eq!(
                state.history_furiten(),
                HistoryFuritenFacts {
                    same_turn: Some(true),
                    riichi_missed_win: Some(false),
                }
            );
        }

        #[test]
        fn observed_ron_pass_with_unknown_history_keeps_only_unobserved_fact_unknown() {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            state.on_dahai(3, "4p");
            state.on_action_response(true, false);
            assert_eq!(
                state.history_furiten(),
                HistoryFuritenFacts {
                    same_turn: Some(true),
                    riichi_missed_win: None,
                }
            );
        }

        #[test]
        fn no_legal_ron_or_choosing_ron_does_not_set_furiten() {
            for (ron_legal, chose_hora) in [(false, false), (true, true)] {
                let mut state = started();
                state.on_action_response(ron_legal, chose_hora);
                assert_eq!(
                    state.history_furiten(),
                    HistoryFuritenFacts {
                        same_turn: Some(false),
                        riichi_missed_win: Some(false),
                    }
                );
            }
        }

        #[test]
        fn own_tsumo_then_dahai_clears_same_turn() {
            let mut state = started();
            state.on_action_response(true, false);
            state.on_tsumo(0, "?".to_string());
            assert_eq!(state.history_furiten().same_turn, Some(true));
            state.on_dahai(0, "1m");
            assert_eq!(state.history_furiten().same_turn, Some(false));
        }

        #[test]
        fn own_dahai_without_own_tsumo_does_not_clear_same_turn() {
            let mut state = started();
            state.on_action_response(true, false);
            state.on_dahai(0, "1m");
            assert_eq!(state.history_furiten().same_turn, Some(true));
        }

        #[test]
        fn passing_tsumo_hora_does_not_set_missed_ron() {
            let mut state = started();
            state.on_tsumo(0, "1m".to_string());
            state.on_action_response(true, false);
            assert_eq!(
                state.history_furiten(),
                HistoryFuritenFacts {
                    same_turn: Some(false),
                    riichi_missed_win: Some(false),
                }
            );
        }

        #[test]
        fn riichi_legal_ron_pass_sets_persistent_state() {
            let mut state = started();
            state.on_reach(0);
            state.on_dahai(0, "1m");
            state.on_action_response(true, false);
            assert_eq!(state.history_furiten().same_turn, Some(true));
            assert_eq!(state.history_furiten().riichi_missed_win, Some(true));

            state.on_tsumo(0, "2m".to_string());
            state.on_dahai(0, "2m");
            assert_eq!(state.history_furiten().same_turn, Some(false));
            assert_eq!(state.history_furiten().riichi_missed_win, Some(true));
        }

        #[test]
        fn start_kyoku_resets_both_to_known_false() {
            let mut state = started();
            state.on_action_response(true, false);
            state.on_reach(0);
            state.on_dahai(0, "1m");
            state.on_action_response(true, false);
            state.on_start_kyoku();
            assert_eq!(
                state.history_furiten(),
                HistoryFuritenFacts {
                    same_turn: Some(false),
                    riichi_missed_win: Some(false),
                }
            );
        }
    }

    mod reach_tracking {
        use super::*;

        fn tile(mjai: &str) -> TileType {
            TileType::from_mjai_type_str(mjai).unwrap()
        }

        fn passed(state: &ValidationState, player: usize) -> Vec<String> {
            state.post_reach_passed_tiles()[player]
                .iter()
                .map(|tile| tile.to_mjai_string())
                .collect()
        }

        fn started() -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            state.on_start_kyoku();
            state
        }

        #[test]
        fn initial_state_has_no_reach_and_no_passed_tiles() {
            let state = ValidationState::new();
            for player in 0..4 {
                assert!(!state.is_reach_pending(player));
                assert!(!state.is_reach_active(player));
                assert!(passed(&state, player).is_empty());
            }
        }

        #[test]
        fn reach_alone_is_pending_and_not_active() {
            let mut state = started();
            state.on_reach(1);
            assert!(state.is_reach_pending(1));
            assert!(!state.is_reach_active(1));
        }

        #[test]
        fn declaration_dahai_makes_the_reach_active() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            assert!(!state.is_reach_pending(1));
            assert!(state.is_reach_active(1));
        }

        #[test]
        fn declaration_tile_is_not_recorded_as_passed_for_the_declarer() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            assert!(passed(&state, 1).is_empty());
        }

        #[test]
        fn tile_discarded_after_a_single_reach_is_recorded() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "4s");
            assert_eq!(passed(&state, 1), ["4s"]);
        }

        #[test]
        fn tile_discarded_before_the_reach_is_not_recorded() {
            let mut state = started();
            state.on_dahai(2, "4s");
            state.on_reach(1);
            state.on_dahai(1, "3p");
            assert!(passed(&state, 1).is_empty());
        }

        #[test]
        fn declaration_tile_of_a_later_reach_is_recorded_for_the_earlier_reacher() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_reach(2);
            state.on_dahai(2, "4s");
            assert_eq!(passed(&state, 1), ["4s"]);
            assert!(passed(&state, 2).is_empty());
            assert!(state.is_reach_active(1));
            assert!(state.is_reach_active(2));
        }

        #[test]
        fn each_reacher_only_collects_tiles_passed_after_its_own_reach() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(3, "7s");
            state.on_reach(2);
            state.on_dahai(2, "6p");
            state.on_dahai(3, "1m");
            assert_eq!(passed(&state, 1), ["7s", "6p", "1m"]);
            assert_eq!(passed(&state, 2), ["1m"]);
        }

        #[test]
        fn three_reachers_share_a_tile_passed_after_all_of_them() {
            let mut state = started();
            for (actor, declaration) in [(1, "3p"), (2, "6p"), (3, "9m")] {
                state.on_reach(actor);
                state.on_dahai(actor, declaration);
            }
            state.on_dahai(0, "4s");
            for player in [1, 2, 3] {
                assert!(passed(&state, player).contains(&"4s".to_string()));
            }
        }

        #[test]
        fn red_five_is_recorded_as_the_same_tile_type_as_the_black_five() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "5sr");
            assert_eq!(state.post_reach_passed_tiles()[1], [tile("5s")]);
        }

        #[test]
        fn the_same_tile_type_is_recorded_once() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "5s");
            state.on_dahai(3, "5sr");
            assert_eq!(passed(&state, 1), ["5s"]);
        }

        #[test]
        fn hidden_dahai_pai_is_ignored() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "?");
            assert!(passed(&state, 1).is_empty());
        }

        #[test]
        fn start_kyoku_clears_reach_tracking() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "4s");

            state.on_start_kyoku();

            assert!(!state.is_reach_active(1));
            assert!(!state.is_reach_pending(1));
            for player in 0..4 {
                assert!(passed(&state, player).is_empty());
            }
        }

        #[test]
        fn start_kyoku_clears_a_pending_reach_too() {
            let mut state = started();
            state.on_reach(1);
            state.on_start_kyoku();
            assert!(!state.is_reach_pending(1));
        }

        #[test]
        fn start_kyoku_keeps_the_seat_id() {
            let mut state = started();
            state.on_start_kyoku();
            assert_eq!(state.seat_id(), Some(0));
        }

        #[test]
        fn start_game_clears_reach_tracking() {
            let mut state = started();
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_dahai(2, "4s");

            state.on_start_game(1);

            assert!(!state.is_reach_active(1));
            for player in 0..4 {
                assert!(passed(&state, player).is_empty());
            }
        }

        #[test]
        fn out_of_range_actor_is_ignored() {
            let mut state = started();
            state.on_reach(4);
            state.on_dahai(4, "4s");
            for player in 0..4 {
                assert!(!state.is_reach_pending(player));
                assert!(!state.is_reach_active(player));
                assert!(passed(&state, player).is_empty());
            }
        }

        #[test]
        fn out_of_range_actor_dahai_is_not_recorded_for_active_reachers() {
            let mut state = started();
            state.on_tsumo(0, "6p".to_string());
            state.on_reach(1);
            state.on_dahai(1, "3p");
            state.on_reach(2);
            assert!(state.is_reach_active(1));
            assert!(passed(&state, 1).is_empty());

            let before = state.clone();
            state.on_dahai(4, "4s");

            assert!(passed(&state, 1).is_empty());
            assert!(state.is_reach_active(1));
            assert!(state.is_reach_pending(2));
            assert!(!state.is_reach_active(2));
            assert_eq!(state.last_tsumo(), Some("6p"));
            assert_eq!(state, before);
        }

        #[test]
        fn own_reach_is_tracked_like_any_other_seat() {
            let mut state = started();
            state.on_reach(0);
            state.on_dahai(0, "3p");
            state.on_dahai(1, "4s");
            assert_eq!(passed(&state, 0), ["4s"]);
        }
    }

    mod temporary_passed_tracking {
        use super::*;

        fn tile(mjai: &str) -> TileType {
            TileType::from_mjai_type_str(mjai).unwrap()
        }

        fn started() -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(1);
            state.on_start_kyoku();
            state
        }

        fn is_passed(state: &ValidationState, player: usize, mjai: &str) -> bool {
            state
                .temporary_passed_tiles()
                .is_some_and(|passed| passed[player].contains(&tile(mjai)))
        }

        #[test]
        fn dahai_is_not_safe_until_a_continuation_event_confirms_it_passed() {
            let mut state = started();
            state.on_dahai(0, "9m");
            assert!((0..4).all(|player| !is_passed(&state, player, "9m")));

            state.on_tsumo(1, "8s".to_string());
            assert!(!is_passed(&state, 0, "9m"));
            assert!(!is_passed(&state, 1, "9m"));
            assert!(is_passed(&state, 2, "9m"));
            assert!(is_passed(&state, 3, "9m"));
        }

        #[test]
        fn kakan_is_confirmed_for_other_players_when_the_hand_continues() {
            let mut state = started();
            state.on_kakan(0, "5m");
            assert!((0..4).all(|player| !is_passed(&state, player, "5m")));

            state.on_tsumo(0, "?".to_string());
            assert!(!is_passed(&state, 0, "5m"));
            assert!((1..4).all(|player| is_passed(&state, player, "5m")));
        }

        #[test]
        fn hora_does_not_confirm_the_kakan_tile_as_passed() {
            let mut state = started();
            state.on_kakan(0, "5m");
            state.on_hora();
            state.on_tsumo(0, "?".to_string());

            assert!((0..4).all(|player| !is_passed(&state, player, "5m")));
        }

        #[test]
        fn target_draw_clears_a_confirmed_kakan_tile() {
            let mut state = started();
            state.on_kakan(0, "5m");
            state.on_tsumo(0, "?".to_string());
            assert!(is_passed(&state, 2, "5m"));

            state.on_tsumo(2, "?".to_string());
            assert!(!is_passed(&state, 2, "5m"));
        }

        #[test]
        fn next_tsumo_clears_only_the_drawing_players_previous_safety() {
            let mut state = started();
            state.on_dahai(0, "9m");
            state.on_tsumo(2, "?".to_string());
            assert!(!is_passed(&state, 2, "9m"));
            assert!(is_passed(&state, 3, "9m"));
        }

        #[test]
        fn next_tsumo_clears_temporary_safety_but_keeps_post_reach_safety() {
            let mut state = started();
            state.on_reach(0);
            state.on_dahai(0, "3p");
            state.on_dahai(1, "9m");
            state.on_tsumo(3, "?".to_string());

            assert!(state.post_reach_passed_tiles()[0].contains(&tile("9m")));
            assert!(!is_passed(&state, 3, "9m"));
            assert!(is_passed(&state, 2, "9m"));
        }

        #[test]
        fn every_meld_kind_clears_the_callers_previous_safety() {
            for actor in 0..4 {
                let mut state = started();
                state.on_dahai((actor + 1) % 4, "9m");
                state.on_call(actor);
                assert!(!is_passed(&state, usize::from(actor), "9m"));
            }
        }

        #[test]
        fn red_and_black_five_are_the_same_temporary_tile_type() {
            let mut state = started();
            state.on_dahai(0, "5sr");
            state.on_tsumo(1, "?".to_string());
            assert!(is_passed(&state, 3, "5s"));
        }

        #[test]
        fn hora_does_not_confirm_the_winning_discard_as_passed() {
            let mut state = started();
            state.on_dahai(0, "9m");
            state.on_hora();
            state.on_tsumo(1, "?".to_string());
            assert!((0..4).all(|player| !is_passed(&state, player, "9m")));
        }

        #[test]
        fn new_round_resets_known_temporary_safety_to_empty() {
            let mut state = started();
            state.on_dahai(0, "9m");
            state.on_tsumo(1, "?".to_string());
            assert!(is_passed(&state, 3, "9m"));

            state.on_start_kyoku();
            let passed = state.temporary_passed_tiles().unwrap();
            assert!(passed.iter().all(Vec::is_empty));
        }

        #[test]
        fn tracking_is_unknown_until_start_kyoku_is_observed() {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            assert_eq!(state.temporary_passed_tiles(), None);
        }
    }

    mod same_hand_passed_tracking {
        use super::*;

        fn tile(mjai: &str) -> TileType {
            TileType::from_mjai_type_str(mjai).unwrap()
        }

        fn started() -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            state.on_start_kyoku();
            state
        }

        fn is_temporary_passed(state: &ValidationState, player: usize, mjai: &str) -> bool {
            state
                .temporary_passed_tiles()
                .is_some_and(|passed| passed[player].contains(&tile(mjai)))
        }

        fn is_same_hand_passed(state: &ValidationState, player: usize, mjai: &str) -> bool {
            state
                .same_hand_passed_tiles()
                .is_some_and(|passed| passed[player].contains(&tile(mjai)))
        }

        fn confirm_nine_man_against(state: &mut ValidationState, player: u8) {
            state.on_dahai_with_tsumogiri((player + 1) % 4, "9m", Some(false));
            state.on_tsumo(player, "?".to_string());
        }

        #[test]
        fn confirmed_tile_enters_temporary_and_same_hand_history() {
            let mut state = started();
            state.on_dahai_with_tsumogiri(0, "9m", Some(false));
            state.on_tsumo(1, "?".to_string());

            assert!(is_temporary_passed(&state, 2, "9m"));
            assert!(is_same_hand_passed(&state, 2, "9m"));
        }

        #[test]
        fn confirmed_kakan_enters_same_hand_history_for_other_players() {
            let mut state = started();
            state.on_kakan(0, "5m");
            state.on_tsumo(0, "?".to_string());

            assert!(!is_same_hand_passed(&state, 0, "5m"));
            assert!((1..4).all(|player| is_same_hand_passed(&state, player, "5m")));
        }

        #[test]
        fn draw_clears_only_temporary_history_for_the_drawing_player() {
            let mut state = started();
            confirm_nine_man_against(&mut state, 2);

            assert!(!is_temporary_passed(&state, 2, "9m"));
            assert!(is_same_hand_passed(&state, 2, "9m"));
        }

        #[test]
        fn consecutive_tsumogiri_keeps_same_hand_history() {
            let mut state = started();
            confirm_nine_man_against(&mut state, 2);

            for pai in ["1p", "2p"] {
                state.on_dahai_with_tsumogiri(2, pai, Some(true));
                for actor in [3, 0, 1] {
                    state.on_tsumo(actor, "?".to_string());
                    state.on_dahai_with_tsumogiri(actor, "1m", Some(true));
                }
                state.on_tsumo(2, "?".to_string());
            }

            assert!(is_same_hand_passed(&state, 2, "9m"));
        }

        #[test]
        fn tedashi_and_unknown_tsumogiri_clear_same_hand_history() {
            for tsumogiri in [Some(false), None] {
                let mut state = started();
                confirm_nine_man_against(&mut state, 2);

                state.on_dahai_with_tsumogiri(2, "1p", tsumogiri);

                assert!(!is_same_hand_passed(&state, 2, "9m"));
            }
        }

        #[test]
        fn calls_and_kans_clear_same_hand_history() {
            for actor in 0..4 {
                let mut state = started();
                confirm_nine_man_against(&mut state, actor);

                state.on_call(actor);

                assert!(!is_same_hand_passed(&state, usize::from(actor), "9m"));
            }
        }

        #[test]
        fn another_players_hand_change_keeps_same_hand_history() {
            let mut state = started();
            confirm_nine_man_against(&mut state, 2);

            state.on_call(3);
            state.on_dahai_with_tsumogiri(3, "1p", Some(false));

            assert!(is_same_hand_passed(&state, 2, "9m"));
        }

        #[test]
        fn tracking_is_unknown_until_start_kyoku_is_observed() {
            let mut state = ValidationState::new();
            state.on_start_game(0);
            assert_eq!(state.same_hand_passed_tiles(), None);
        }
    }

    mod double_riichi {
        use super::*;

        fn started(seat: u8) -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(seat);
            state.on_start_kyoku();
            state
        }

        // 親から順に第一打を切る。宣言者の手前までを進める helper。
        fn first_discards(state: &mut ValidationState, actors: &[u8]) {
            for &actor in actors {
                state.on_tsumo(actor, "?".to_string());
                state.on_dahai(actor, "1m");
            }
        }

        #[test]
        fn is_unknown_until_a_kyoku_start_is_observed() {
            let mut state = ValidationState::new();
            state.on_start_game(0);

            assert_eq!(state.double_riichi_eligible(0), None);
            assert_eq!(
                state.own_double_riichi_facts(),
                DoubleRiichiFacts {
                    eligible: None,
                    declared: None,
                }
            );
        }

        #[test]
        fn the_seat_is_not_guessed_without_a_start_game() {
            let mut state = ValidationState::new();
            state.on_start_kyoku();

            assert_eq!(state.double_riichi_eligible(0), Some(true));
            assert_eq!(
                state.own_double_riichi_facts(),
                DoubleRiichiFacts::default()
            );
        }

        #[test]
        fn the_first_discard_of_the_last_player_still_declares_a_double_riichi() {
            // 他家3人の第一打が終わっていても、自分の第一打はまだ第一巡。
            let mut state = started(3);
            first_discards(&mut state, &[0, 1, 2]);

            assert_eq!(state.double_riichi_eligible(3), Some(true));
            assert_eq!(
                state.own_double_riichi_facts(),
                DoubleRiichiFacts {
                    eligible: Some(true),
                    declared: None,
                }
            );

            state.on_tsumo(3, "?".to_string());
            state.on_reach(3);
            state.on_dahai(3, "1m");

            assert!(state.is_reach_active(3));
            assert_eq!(state.declared_double_riichi(3), Some(true));
        }

        #[test]
        fn a_declared_double_riichi_survives_the_end_of_the_first_turn() {
            let mut state = started(0);
            state.on_tsumo(0, "?".to_string());
            state.on_reach(0);
            state.on_dahai(0, "1m");
            first_discards(&mut state, &[1, 2, 3]);

            // 第一巡は終わっているので新しい宣言はダブル立直にならないが、成立済みの結論は残る。
            assert_eq!(state.double_riichi_eligible(0), Some(false));
            assert_eq!(
                state.own_double_riichi_facts(),
                DoubleRiichiFacts {
                    eligible: Some(false),
                    declared: Some(true),
                }
            );
        }

        #[test]
        fn a_reach_after_the_first_turn_is_not_a_double_riichi() {
            let mut state = started(0);
            first_discards(&mut state, &[0, 1, 2, 3]);

            assert_eq!(state.double_riichi_eligible(0), Some(false));

            state.on_tsumo(0, "?".to_string());
            state.on_reach(0);
            state.on_dahai(0, "2m");

            assert_eq!(state.declared_double_riichi(0), Some(false));
        }

        #[test]
        fn own_first_discard_ends_the_own_eligibility_before_the_others() {
            let mut state = started(0);
            state.on_tsumo(0, "?".to_string());
            state.on_dahai(0, "1m");

            assert_eq!(state.double_riichi_eligible(0), Some(false));
            assert_eq!(state.double_riichi_eligible(1), Some(true));
        }

        #[test]
        fn a_call_before_the_declaration_ends_the_first_turn() {
            // チー・ポン・大明槓・暗槓・加槓のどれでも第一巡は終わる。暗槓も同じ扱い。
            for call in [
                MjaiEvent::Chi {
                    actor: 1,
                    target: 0,
                    pai: "1m".to_string(),
                    consumed: vec!["2m".to_string(), "3m".to_string()],
                },
                MjaiEvent::Pon {
                    actor: 1,
                    target: 0,
                    pai: "1m".to_string(),
                    consumed: vec!["1m".to_string(), "1m".to_string()],
                },
                MjaiEvent::Daiminkan {
                    actor: 1,
                    target: 0,
                    pai: "1m".to_string(),
                    consumed: vec!["1m".to_string(), "1m".to_string(), "1m".to_string()],
                },
                MjaiEvent::Ankan {
                    actor: 1,
                    consumed: vec![
                        "9s".to_string(),
                        "9s".to_string(),
                        "9s".to_string(),
                        "9s".to_string(),
                    ],
                },
                MjaiEvent::Kakan {
                    actor: 1,
                    pai: "1m".to_string(),
                    consumed: vec!["1m".to_string(), "1m".to_string(), "1m".to_string()],
                },
            ] {
                let mut state = started(2);
                first_discards(&mut state, &[0]);
                state.on_event(&call);

                assert_eq!(state.double_riichi_eligible(2), Some(false), "{call:?}");

                state.on_tsumo(2, "?".to_string());
                state.on_reach(2);
                state.on_dahai(2, "1m");

                assert_eq!(state.declared_double_riichi(2), Some(false), "{call:?}");
            }
        }

        #[test]
        fn a_new_kyoku_resets_the_declared_double_riichi() {
            let mut state = started(0);
            state.on_tsumo(0, "?".to_string());
            state.on_reach(0);
            state.on_dahai(0, "1m");
            assert_eq!(state.declared_double_riichi(0), Some(true));

            state.on_start_kyoku();

            assert_eq!(state.declared_double_riichi(0), None);
            assert_eq!(state.double_riichi_eligible(0), Some(true));
        }
    }

    mod ippatsu {
        use super::*;

        fn started(seat: u8) -> ValidationState {
            let mut state = ValidationState::new();
            state.on_start_game(seat);
            state.on_start_kyoku();
            state
        }

        #[test]
        fn is_unknown_until_a_kyoku_start_is_observed() {
            let mut state = ValidationState::new();
            state.on_start_game(0);

            for player in 0..4 {
                assert_eq!(state.ippatsu(player), None);
            }
        }

        #[test]
        fn a_fresh_kyoku_has_no_ippatsu() {
            let state = started(0);

            for player in 0..4 {
                assert_eq!(state.ippatsu(player), Some(false));
            }
        }

        #[test]
        fn the_reach_declaration_discard_opens_the_ippatsu_window() {
            let mut state = started(0);
            state.on_tsumo(1, "?".to_string());
            state.on_reach(1);

            // 宣言牌を切るまでは一発の区間に入らない。
            assert_eq!(state.ippatsu(1), Some(false));

            state.on_dahai(1, "1m");

            assert_eq!(state.ippatsu(1), Some(true));
            assert_eq!(state.ippatsu(0), Some(false));
        }

        #[test]
        fn another_players_discard_keeps_the_ippatsu_window() {
            let mut state = started(0);
            state.on_tsumo(1, "?".to_string());
            state.on_reach(1);
            state.on_dahai(1, "1m");
            state.on_tsumo(2, "?".to_string());
            state.on_dahai(2, "9p");

            assert_eq!(state.ippatsu(1), Some(true));
        }

        #[test]
        fn the_next_own_draw_closes_the_ippatsu_window() {
            let mut state = started(0);
            state.on_tsumo(1, "?".to_string());
            state.on_reach(1);
            state.on_dahai(1, "1m");
            state.on_tsumo(1, "?".to_string());

            assert_eq!(state.ippatsu(1), Some(false));
        }

        #[test]
        fn any_call_closes_every_ippatsu_window() {
            for call in [
                MjaiEvent::Chi {
                    actor: 2,
                    target: 1,
                    pai: "1m".to_string(),
                    consumed: vec!["2m".to_string(), "3m".to_string()],
                },
                MjaiEvent::Pon {
                    actor: 2,
                    target: 1,
                    pai: "1m".to_string(),
                    consumed: vec!["1m".to_string(), "1m".to_string()],
                },
                MjaiEvent::Ankan {
                    actor: 2,
                    consumed: vec![
                        "9s".to_string(),
                        "9s".to_string(),
                        "9s".to_string(),
                        "9s".to_string(),
                    ],
                },
                MjaiEvent::Kakan {
                    actor: 2,
                    pai: "9p".to_string(),
                    consumed: vec!["9p".to_string(), "9p".to_string(), "9p".to_string()],
                },
            ] {
                let mut state = started(0);
                state.on_tsumo(1, "?".to_string());
                state.on_reach(1);
                state.on_dahai(1, "1m");
                assert_eq!(state.ippatsu(1), Some(true), "{call:?}");

                state.on_event(&call);

                assert_eq!(state.ippatsu(1), Some(false), "{call:?}");
            }
        }

        #[test]
        fn a_new_kyoku_makes_the_ippatsu_unknown_again_until_it_is_observed() {
            let mut state = started(0);
            state.on_tsumo(1, "?".to_string());
            state.on_reach(1);
            state.on_dahai(1, "1m");
            assert_eq!(state.ippatsu(1), Some(true));

            state.on_start_kyoku();

            assert_eq!(state.ippatsu(1), Some(false));
        }

        #[test]
        fn the_riichi_situation_facts_carry_both_seat_facts() {
            let mut state = started(0);
            state.on_tsumo(1, "?".to_string());
            state.on_reach(1);
            state.on_dahai(1, "1m");

            let facts = state.riichi_situation_facts();

            assert_eq!(facts.declared_double_riichi[1], Some(true));
            assert_eq!(facts.ippatsu[1], Some(true));
            assert_eq!(facts.declared_double_riichi[0], None);
            assert_eq!(facts.ippatsu[0], Some(false));
        }
    }
}
