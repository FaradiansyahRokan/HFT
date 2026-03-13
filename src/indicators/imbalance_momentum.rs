//! Imbalance Momentum & Spread Dynamics
//!
//! Imbalance momentum = apakah imbalance sedang naik atau turun?
//! Spread dynamics    = apakah spread melebar/menyempit?
//!
//! Ini penting karena imbalance yang *bergerak* lebih predictive
//! daripada imbalance yang statis.

use crate::indicators::rolling_window::RollingWindow;

const IMB_HISTORY: usize = 50;

// ─── Imbalance Momentum ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct ImbalanceMomentumState {
    /// Imbalance L1 sekarang
    pub imb_l1: f64,
    /// Imbalance L5 sekarang
    pub imb_l5: f64,
    /// Imbalance L10 sekarang
    pub imb_l10: f64,
    /// Perubahan imbalance L1 dari 5 update lalu
    pub imb_l1_delta: f64,
    /// Perubahan imbalance L5 dari 5 update lalu
    pub imb_l5_delta: f64,
    /// Moving average imbalance L5 (10 update)
    pub imb_l5_ma: f64,
    /// Z-score imbalance L5 dibanding history
    pub imb_l5_zscore: f64,
    /// Apakah imbalance sedang diverge (L1 vs L10 beda arah)?
    pub imb_divergence: f64,
}

pub struct ImbalanceMomentumTracker {
    imb_l1_hist: RollingWindow<f64>,
    imb_l5_hist: RollingWindow<f64>,
    imb_l10_hist: RollingWindow<f64>,
}

impl ImbalanceMomentumTracker {
    pub fn new() -> Self {
        Self {
            imb_l1_hist:  RollingWindow::new(IMB_HISTORY),
            imb_l5_hist:  RollingWindow::new(IMB_HISTORY),
            imb_l10_hist: RollingWindow::new(IMB_HISTORY),
        }
    }

    pub fn update(&mut self, imb_l1: f64, imb_l5: f64, imb_l10: f64) {
        self.imb_l1_hist.push(imb_l1);
        self.imb_l5_hist.push(imb_l5);
        self.imb_l10_hist.push(imb_l10);
    }

    pub fn state(&self) -> ImbalanceMomentumState {
        let n1  = self.imb_l1_hist.len();
        let n5  = self.imb_l5_hist.len();
        let n10 = self.imb_l10_hist.len();

        let cur_l1  = self.imb_l1_hist.latest().unwrap_or(0.5);
        let cur_l5  = self.imb_l5_hist.latest().unwrap_or(0.5);
        let cur_l10 = self.imb_l10_hist.latest().unwrap_or(0.5);

        // Delta = sekarang - 5 update lalu
        let l1_vec: Vec<f64> = self.imb_l1_hist.iter().cloned().collect();
        let l5_vec: Vec<f64> = self.imb_l5_hist.iter().cloned().collect();

        let delta_l1 = if n1 > 5 { cur_l1 - l1_vec[n1 - 6] } else { 0.0 };
        let delta_l5 = if n5 > 5 { cur_l5 - l5_vec[n5 - 6] } else { 0.0 };

        // MA
        let ma_l5 = self.imb_l5_hist.mean().unwrap_or(0.5);

        // Z-score
        let z_l5 = self.imb_l5_hist.z_score().unwrap_or(0.0);

        // Divergence: L1 naik tapi L10 turun (atau sebaliknya)
        let divergence = if n1 > 5 && n10 > 5 {
            let l10_vec: Vec<f64> = self.imb_l10_hist.iter().cloned().collect();
            let delta_l10 = cur_l10 - l10_vec[n10 - 6];
            // Diverge kalau tanda berbeda
            if delta_l1.signum() != delta_l10.signum() {
                (delta_l1 - delta_l10).abs()
            } else {
                0.0
            }
        } else {
            0.0
        };

        ImbalanceMomentumState {
            imb_l1: cur_l1,
            imb_l5: cur_l5,
            imb_l10: cur_l10,
            imb_l1_delta: delta_l1,
            imb_l5_delta: delta_l5,
            imb_l5_ma: ma_l5,
            imb_l5_zscore: z_l5,
            imb_divergence: divergence,
        }
    }
}

impl Default for ImbalanceMomentumTracker { fn default() -> Self { Self::new() } }

// ─── Spread Dynamics ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct SpreadDynamicsState {
    /// Spread sekarang
    pub spread: f64,
    /// Spread normalized: spread / mid_price (basis points)
    pub spread_bps: f64,
    /// Spread vs MA: positif = melebar, negatif = menyempit
    pub spread_vs_ma: f64,
    /// Apakah spread sedang melebar? (+1) atau menyempit? (-1)
    pub spread_direction: f64,
    /// Std dev spread (ukuran volatility spread itu sendiri)
    pub spread_volatility: f64,
    /// Bid-ask bounce probability (spread > 2x normal)
    pub wide_spread_flag: f64,
}

pub struct SpreadDynamicsTracker {
    spread_hist: RollingWindow<f64>,
}

impl SpreadDynamicsTracker {
    pub fn new() -> Self {
        Self {
            spread_hist: RollingWindow::new(100),
        }
    }

    pub fn update(&mut self, spread: f64) {
        self.spread_hist.push(spread);
    }

    pub fn state(&self, spread: f64, mid_price: f64) -> SpreadDynamicsState {
        let spread_bps = if mid_price > 0.0 {
            (spread / mid_price) * 10_000.0
        } else {
            0.0
        };

        let ma = self.spread_hist.mean().unwrap_or(spread);
        let std = self.spread_hist.std_dev().unwrap_or(0.0);
        let vs_ma = spread - ma;

        let n = self.spread_hist.len();
        let direction = if n >= 2 {
            let spreads: Vec<f64> = self.spread_hist.iter().cloned().collect();
            (spreads[n - 1] - spreads[n - 2]).signum()
        } else {
            0.0
        };

        let wide_flag = if ma > 0.0 && spread > ma + 2.0 * std { 1.0 } else { 0.0 };

        SpreadDynamicsState {
            spread,
            spread_bps,
            spread_vs_ma: vs_ma,
            spread_direction: direction,
            spread_volatility: std,
            wide_spread_flag: wide_flag,
        }
    }
}

impl Default for SpreadDynamicsTracker { fn default() -> Self { Self::new() } }