//! Imbalance Strategy — strategi berbasis order book imbalance

use crate::execution::order_types::*;
use crate::indicators::feature_snapshot::FeatureSnapshot;

#[derive(Debug, Clone)]
pub struct ImbalanceStrategyParams {
    pub imb_long_threshold:    f64,
    pub imb_short_threshold:   f64,
    pub min_zscore:            f64,
    pub order_size:            f64,
    pub profit_target_bps:     f64,
    pub stop_loss_bps:         f64,
    pub max_hold_ms:           u64,
    pub min_trade_interval_ms: u64,
}

impl Default for ImbalanceStrategyParams {
    fn default() -> Self {
        Self {
            imb_long_threshold:    0.72,
            imb_short_threshold:   0.28,
            min_zscore:            0.3,
            order_size:            0.001,
            profit_target_bps:     3.0,
            stop_loss_bps:         5.0,
            max_hold_ms:           30_000,
            // FIX: dikurangi dari 3000ms → 500ms supaya lebih banyak trade
            min_trade_interval_ms: 500,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CoinStrategyState {
    pub coin:           String,
    pub position:       f64,
    pub entry_price:    f64,
    pub entry_time_ms:  u64,
    pub last_trade_ms:  u64,
    pub signal_count:   u64,
}

#[derive(Debug, Clone)]
pub enum Signal {
    Enter { side: OrderSide, price: f64, size: f64, reason: String },
    Exit  { side: OrderSide, price: f64, size: f64, reason: String },
    Hold,
}

pub struct ImbalanceStrategy {
    pub params: ImbalanceStrategyParams,
}

impl ImbalanceStrategy {
    pub fn new(params: ImbalanceStrategyParams) -> Self {
        Self { params }
    }

    pub fn generate_signal(
        &self,
        features: &FeatureSnapshot,
        state: &CoinStrategyState,
        now_ms: u64,
    ) -> Signal {
        // Exit check selalu priority — tidak kena cooldown
        if state.position.abs() > 1e-10 {
            let exit = self.check_exit(features, state, now_ms);
            if !matches!(exit, Signal::Hold) {
                return exit;
            }
            // Ada posisi tapi belum waktunya exit → Hold, jangan entry lagi
            return Signal::Hold;
        }

        // Cooldown antar entry
        if now_ms.saturating_sub(state.last_trade_ms) < self.params.min_trade_interval_ms {
            return Signal::Hold;
        }

        self.check_entry(features)
    }

    fn check_entry(&self, f: &FeatureSnapshot) -> Signal {
        let p = &self.params;

        if f.spread_bps > 5.0 { return Signal::Hold; }

        // ── LONG entry ────────────────────────────────────────────────────────
        let long_signal =
            f.imb_l5 > p.imb_long_threshold &&
            f.vol_delta_5s > 0.0             &&
            f.velocity_5 >= 0.0;

        if long_signal {
            let confidence = if f.imb_l5_zscore > p.min_zscore { "STRONG" } else { "NORMAL" };
            return Signal::Enter {
                side:  OrderSide::Buy,
                price: f.best_ask,
                size:  p.order_size,
                reason: format!(
                    "[{}] imb={:.3} Δimb={:+.3} z={:+.2} vΔ5s={:+.3} vel={:+.4}",
                    confidence, f.imb_l5, f.imb_l5_delta, f.imb_l5_zscore,
                    f.vol_delta_5s, f.velocity_5
                ),
            };
        }

        // ── SHORT entry ───────────────────────────────────────────────────────
        let short_signal =
            f.imb_l5 < p.imb_short_threshold &&
            f.vol_delta_5s < 0.0              &&
            f.velocity_5 <= 0.0;

        if short_signal {
            let confidence = if f.imb_l5_zscore < -p.min_zscore { "STRONG" } else { "NORMAL" };
            return Signal::Enter {
                side:  OrderSide::Sell,
                price: f.best_bid,
                size:  p.order_size,
                reason: format!(
                    "[{}] imb={:.3} Δimb={:+.3} z={:+.2} vΔ5s={:+.3} vel={:+.4}",
                    confidence, f.imb_l5, f.imb_l5_delta, f.imb_l5_zscore,
                    f.vol_delta_5s, f.velocity_5
                ),
            };
        }

        Signal::Hold
    }

    fn check_exit(&self, f: &FeatureSnapshot, state: &CoinStrategyState, now_ms: u64) -> Signal {
        let p     = &self.params;
        let pos   = state.position;
        let entry = state.entry_price;
        if entry <= 0.0 { return Signal::Hold; }

        let current_price = if pos > 0.0 { f.best_bid } else { f.best_ask };
        let pnl_bps = ((current_price - entry) / entry * 10_000.0)
            * if pos > 0.0 { 1.0 } else { -1.0 };

        // Profit target
        if pnl_bps >= p.profit_target_bps {
            let (side, price) = if pos > 0.0 {
                (OrderSide::Sell, f.best_bid)
            } else {
                (OrderSide::Buy, f.best_ask)
            };
            return Signal::Exit {
                side, price, size: pos.abs(),
                reason: format!("✅ PROFIT TARGET {:.2}bps", pnl_bps),
            };
        }

        // Stop loss
        if pnl_bps <= -p.stop_loss_bps {
            let (side, price) = if pos > 0.0 {
                (OrderSide::Sell, f.best_bid)
            } else {
                (OrderSide::Buy, f.best_ask)
            };
            return Signal::Exit {
                side, price, size: pos.abs(),
                reason: format!("🛑 STOP LOSS {:.2}bps", pnl_bps),
            };
        }

        // Max hold time
        if now_ms.saturating_sub(state.entry_time_ms) > p.max_hold_ms {
            let (side, price) = if pos > 0.0 {
                (OrderSide::Sell, f.best_bid)
            } else {
                (OrderSide::Buy, f.best_ask)
            };
            return Signal::Exit {
                side, price, size: pos.abs(),
                reason: format!("⏰ MAX HOLD pnl={:.2}bps", pnl_bps),
            };
        }

        // Imbalance reversal
        if pos > 0.0 && f.imb_l5 < 0.30 && f.imb_l5_delta < -0.25 {
            return Signal::Exit {
                side:  OrderSide::Sell,
                price: f.best_bid,
                size:  pos.abs(),
                reason: format!("↩️  IMB FLIP imb={:.3} Δ={:+.3} pnl={:.2}bps",
                    f.imb_l5, f.imb_l5_delta, pnl_bps),
            };
        }
        if pos < 0.0 && f.imb_l5 > 0.70 && f.imb_l5_delta > 0.25 {
            return Signal::Exit {
                side:  OrderSide::Buy,
                price: f.best_ask,
                size:  pos.abs(),
                reason: format!("↩️  IMB FLIP imb={:.3} Δ={:+.3} pnl={:.2}bps",
                    f.imb_l5, f.imb_l5_delta, pnl_bps),
            };
        }

        Signal::Hold
    }
}