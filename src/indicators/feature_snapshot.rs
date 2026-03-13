//! Feature Snapshot — gabungan semua indicators dalam satu struct
//!
//! Ini adalah output akhir dari Step 3.
//! Setiap kali ada order book update, kita hasilkan 1 FeatureSnapshot.
//!
//! Total: ~45 features, siap untuk:
//! - LightGBM / XGBoost
//! - Neural Network input
//! - RL state vector

use crate::indicators::imbalance_momentum::{ImbalanceMomentumState, SpreadDynamicsState};
use crate::indicators::price_velocity::PriceVelocityState;
use crate::indicators::trade_intensity::TradeIntensityState;
use crate::indicators::volume_delta::VolumeDeltaState;

// ─── Feature Snapshot ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct FeatureSnapshot {
    pub coin: String,
    pub timestamp_ms: u64,

    // ── Order Book Structure (6 features) ────────────────────────────────────
    pub best_bid: f64,
    pub best_ask: f64,
    pub spread: f64,
    pub mid_price: f64,
    pub micro_price: f64,
    /// micro_price - mid_price: positif = ask pressure, negatif = bid pressure
    pub micro_mid_diff: f64,

    // ── Depth (4 features) ────────────────────────────────────────────────────
    pub bid_depth_5: f64,
    pub ask_depth_5: f64,
    pub bid_depth_10: f64,
    pub ask_depth_10: f64,

    // ── Imbalance (7 features) ────────────────────────────────────────────────
    pub imb_l1: f64,
    pub imb_l5: f64,
    pub imb_l10: f64,
    pub imb_l1_delta: f64,
    pub imb_l5_delta: f64,
    pub imb_l5_zscore: f64,
    pub imb_divergence: f64,

    // ── Spread Dynamics (4 features) ─────────────────────────────────────────
    pub spread_bps: f64,
    pub spread_vs_ma: f64,
    pub spread_direction: f64,
    pub wide_spread_flag: f64,

    // ── Price Velocity (7 features) ───────────────────────────────────────────
    pub velocity_5: f64,
    pub velocity_20: f64,
    pub acceleration: f64,
    pub short_volatility: f64,
    pub micro_trend: f64,
    pub price_position: f64,
    pub return_20: f64,

    // ── Volume Delta (8 features) ─────────────────────────────────────────────
    pub vol_delta_1s: f64,
    pub vol_delta_5s: f64,
    pub vol_delta_30s: f64,
    pub buy_ratio_5s: f64,
    pub buy_vol_5s: f64,
    pub sell_vol_5s: f64,
    pub cumulative_delta: f64,
    pub trade_count_5s: f64,

    // ── Trade Intensity (6 features) ─────────────────────────────────────────
    pub trades_per_second_5s: f64,
    pub trades_per_second_30s: f64,
    pub avg_trade_size: f64,
    pub volume_per_second: f64,
    pub large_trade_ratio: f64,
    pub trade_size_std: f64,
}

impl FeatureSnapshot {
    pub fn build(
        coin: &str,
        timestamp_ms: u64,
        // LOB state
        best_bid: f64,
        best_ask: f64,
        spread: f64,
        mid_price: f64,
        micro_price: f64,
        bid_depth_5: f64,
        ask_depth_5: f64,
        bid_depth_10: f64,
        ask_depth_10: f64,
        // Indicators
        imb: &ImbalanceMomentumState,
        spd: &SpreadDynamicsState,
        vel: &PriceVelocityState,
        vdelta: &VolumeDeltaState,
        intensity: &TradeIntensityState,
    ) -> Self {
        Self {
            coin: coin.to_string(),
            timestamp_ms,
            // Book structure
            best_bid,
            best_ask,
            spread,
            mid_price,
            micro_price,
            micro_mid_diff: micro_price - mid_price,
            // Depth
            bid_depth_5,
            ask_depth_5,
            bid_depth_10,
            ask_depth_10,
            // Imbalance
            imb_l1: imb.imb_l1,
            imb_l5: imb.imb_l5,
            imb_l10: imb.imb_l10,
            imb_l1_delta: imb.imb_l1_delta,
            imb_l5_delta: imb.imb_l5_delta,
            imb_l5_zscore: imb.imb_l5_zscore,
            imb_divergence: imb.imb_divergence,
            // Spread
            spread_bps: spd.spread_bps,
            spread_vs_ma: spd.spread_vs_ma,
            spread_direction: spd.spread_direction,
            wide_spread_flag: spd.wide_spread_flag,
            // Velocity
            velocity_5: vel.velocity_5,
            velocity_20: vel.velocity_20,
            acceleration: vel.acceleration,
            short_volatility: vel.short_volatility,
            micro_trend: vel.micro_trend,
            price_position: vel.price_position,
            return_20: vel.return_20,
            // Volume delta
            vol_delta_1s: vdelta.delta_1s,
            vol_delta_5s: vdelta.delta_5s,
            vol_delta_30s: vdelta.delta_30s,
            buy_ratio_5s: vdelta.buy_ratio_5s,
            buy_vol_5s: vdelta.buy_vol_5s,
            sell_vol_5s: vdelta.sell_vol_5s,
            cumulative_delta: vdelta.cumulative_delta,
            trade_count_5s: vdelta.trade_count_5s as f64,
            // Intensity
            trades_per_second_5s: intensity.trades_per_second_5s,
            trades_per_second_30s: intensity.trades_per_second_30s,
            avg_trade_size: intensity.avg_trade_size_5s,
            volume_per_second: intensity.volume_per_second_5s,
            large_trade_ratio: intensity.large_trade_ratio,
            trade_size_std: intensity.trade_size_std,
        }
    }

    /// Export sebagai flat Vec<f64> untuk ML model input
    /// Order harus KONSISTEN — jangan diubah tanpa update model!
    pub fn to_feature_vector(&self) -> Vec<f64> {
        vec![
            // Book structure
            self.spread,
            self.micro_mid_diff,
            // Depth
            self.bid_depth_5,
            self.ask_depth_5,
            self.bid_depth_10,
            self.ask_depth_10,
            // Imbalance
            self.imb_l1,
            self.imb_l5,
            self.imb_l10,
            self.imb_l1_delta,
            self.imb_l5_delta,
            self.imb_l5_zscore,
            self.imb_divergence,
            // Spread dynamics
            self.spread_bps,
            self.spread_vs_ma,
            self.spread_direction,
            self.wide_spread_flag,
            // Velocity
            self.velocity_5,
            self.velocity_20,
            self.acceleration,
            self.short_volatility,
            self.micro_trend,
            self.price_position,
            self.return_20,
            // Volume delta
            self.vol_delta_1s,
            self.vol_delta_5s,
            self.vol_delta_30s,
            self.buy_ratio_5s,
            self.trade_count_5s,
            // Intensity
            self.trades_per_second_5s,
            self.avg_trade_size,
            self.large_trade_ratio,
            self.trade_size_std,
        ]
    }

    /// Nama features — harus match urutan to_feature_vector()
    pub fn feature_names() -> Vec<&'static str> {
        vec![
            "spread", "micro_mid_diff",
            "bid_depth_5", "ask_depth_5", "bid_depth_10", "ask_depth_10",
            "imb_l1", "imb_l5", "imb_l10",
            "imb_l1_delta", "imb_l5_delta", "imb_l5_zscore", "imb_divergence",
            "spread_bps", "spread_vs_ma", "spread_direction", "wide_spread_flag",
            "velocity_5", "velocity_20", "acceleration",
            "short_volatility", "micro_trend", "price_position", "return_20",
            "vol_delta_1s", "vol_delta_5s", "vol_delta_30s",
            "buy_ratio_5s", "trade_count_5s",
            "trades_per_second_5s", "avg_trade_size",
            "large_trade_ratio", "trade_size_std",
        ]
    }

    pub fn feature_count() -> usize {
        Self::feature_names().len()
    }

    /// Pretty print untuk debugging
    pub fn print_summary(&self) {
        println!("╔══ Feature Snapshot: {} @ {} ══", self.coin, self.timestamp_ms);
        println!("║ Price    bid={:.4} ask={:.4} spread={:.4} ({:.2}bps) micro_diff={:.5}",
            self.best_bid, self.best_ask, self.spread, self.spread_bps, self.micro_mid_diff);
        println!("║ Depth    bid5={:.2} ask5={:.2} bid10={:.2} ask10={:.2}",
            self.bid_depth_5, self.ask_depth_5, self.bid_depth_10, self.ask_depth_10);
        println!("║ Imbal    L1={:.3} L5={:.3} L10={:.3} | delta_l5={:.4} z={:.2} div={:.3}",
            self.imb_l1, self.imb_l5, self.imb_l10,
            self.imb_l5_delta, self.imb_l5_zscore, self.imb_divergence);
        println!("║ Velocity vel5={:.5} vel20={:.5} accel={:.6} vol={:.5} trend={:.0} pos={:.2}",
            self.velocity_5, self.velocity_20, self.acceleration,
            self.short_volatility, self.micro_trend, self.price_position);
        println!("║ VolDelta 1s={:.3} 5s={:.3} 30s={:.3} buy_ratio={:.2} count={}",
            self.vol_delta_1s, self.vol_delta_5s, self.vol_delta_30s,
            self.buy_ratio_5s, self.trade_count_5s);
        println!("║ Intensity tps5={:.2} tps30={:.2} avg_sz={:.4} large={:.2}",
            self.trades_per_second_5s, self.trades_per_second_30s,
            self.avg_trade_size, self.large_trade_ratio);
        println!("╚══ {} features total ══", Self::feature_count());
    }
}