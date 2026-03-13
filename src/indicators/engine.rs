//! Indicator Engine — orchestrator semua indicators per coin
//!
//! Setiap coin punya 1 IndicatorEngine.
//! Setiap order book update → update semua indicators → hasilkan FeatureSnapshot.

use crate::indicators::{
    feature_snapshot::FeatureSnapshot,
    imbalance_momentum::{ImbalanceMomentumTracker, SpreadDynamicsTracker},
    price_velocity::PriceVelocityTracker,
    trade_intensity::TradeIntensityTracker,
    volume_delta::VolumeDeltaTracker,
};
use crate::orderbook::lob::LobState;
use crate::types::market_data::Trade;

pub struct IndicatorEngine {
    pub coin: String,
    vol_delta:   VolumeDeltaTracker,
    intensity:   TradeIntensityTracker,
    velocity:    PriceVelocityTracker,
    imbalance:   ImbalanceMomentumTracker,
    spread:      SpreadDynamicsTracker,
}

impl IndicatorEngine {
    pub fn new(coin: &str) -> Self {
        Self {
            coin: coin.to_string(),
            vol_delta:  VolumeDeltaTracker::new(),
            intensity:  TradeIntensityTracker::new(),
            velocity:   PriceVelocityTracker::new(),
            imbalance:  ImbalanceMomentumTracker::new(),
            spread:     SpreadDynamicsTracker::new(),
        }
    }

    /// Call ini setiap kali ada Trade event
    pub fn on_trade(&mut self, trade: &Trade) {
        self.vol_delta.update(trade);
        self.intensity.update(trade);
    }

    /// Call ini setiap kali ada OrderBook update → returns FeatureSnapshot
    pub fn on_orderbook(&mut self, lob: &LobState) -> FeatureSnapshot {
        let bid  = lob.best_bid.unwrap_or(0.0);
        let ask  = lob.best_ask.unwrap_or(0.0);
        let mid  = lob.mid_price.unwrap_or(0.0);
        let micro = lob.micro_price.unwrap_or(mid);
        let spread = lob.spread.unwrap_or(0.0);

        // Update semua trackers
        self.velocity.update(mid, micro);
        self.imbalance.update(lob.imbalance_l1, lob.imbalance_l5, lob.imbalance_l10);
        self.spread.update(spread);

        // Ambil semua states
        let imb_state     = self.imbalance.state();
        let spd_state     = self.spread.state(spread, mid);
        let vel_state     = self.velocity.state();
        let vdelta_state  = self.vol_delta.state();
        let int_state     = self.intensity.state();

        FeatureSnapshot::build(
            &self.coin,
            lob.exchange_ts_ms,
            bid, ask, spread, mid, micro,
            lob.bid_depth_5, lob.ask_depth_5,
            lob.bid_depth_10, lob.ask_depth_10,
            &imb_state,
            &spd_state,
            &vel_state,
            &vdelta_state,
            &int_state,
        )
    }
}