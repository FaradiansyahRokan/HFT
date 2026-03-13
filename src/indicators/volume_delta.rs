//! Volume Delta — mengukur tekanan beli vs jual
//!
//! volume_delta = buy_volume - sell_volume
//! Positif = dominan buyer, Negatif = dominan seller
//!
//! Computed di beberapa timeframe: 1s, 5s, 30s, 60s

use crate::indicators::rolling_window::TimedWindow;
use crate::types::market_data::{Side, Trade};

// ─── Config ───────────────────────────────────────────────────────────────────

const WINDOW_1S_MS:  u64 = 1_000;
const WINDOW_5S_MS:  u64 = 5_000;
const WINDOW_30S_MS: u64 = 30_000;
const WINDOW_60S_MS: u64 = 60_000;
const MAX_TRADES:    usize = 2_000;

// ─── Volume Delta Output ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct VolumeDeltaState {
    /// buy_vol - sell_vol dalam 1 detik terakhir
    pub delta_1s: f64,
    /// buy_vol - sell_vol dalam 5 detik terakhir
    pub delta_5s: f64,
    /// buy_vol - sell_vol dalam 30 detik terakhir
    pub delta_30s: f64,
    /// buy_vol - sell_vol dalam 60 detik terakhir
    pub delta_60s: f64,
    /// Ratio: buy_vol / (buy_vol + sell_vol) dalam 5s. [0,1]
    pub buy_ratio_5s: f64,
    /// Total buy volume dalam 5s
    pub buy_vol_5s: f64,
    /// Total sell volume dalam 5s
    pub sell_vol_5s: f64,
    /// Cumulative delta sejak start (tidak di-reset)
    pub cumulative_delta: f64,
    /// Jumlah trades dalam 5s
    pub trade_count_5s: usize,
}

// ─── Volume Delta Tracker ─────────────────────────────────────────────────────

pub struct VolumeDeltaTracker {
    buy_1s:  TimedWindow,
    buy_5s:  TimedWindow,
    buy_30s: TimedWindow,
    buy_60s: TimedWindow,

    sell_1s:  TimedWindow,
    sell_5s:  TimedWindow,
    sell_30s: TimedWindow,
    sell_60s: TimedWindow,

    trade_count_5s: TimedWindow,
    cumulative_delta: f64,
}

impl VolumeDeltaTracker {
    pub fn new() -> Self {
        Self {
            buy_1s:  TimedWindow::new(MAX_TRADES, WINDOW_1S_MS),
            buy_5s:  TimedWindow::new(MAX_TRADES, WINDOW_5S_MS),
            buy_30s: TimedWindow::new(MAX_TRADES, WINDOW_30S_MS),
            buy_60s: TimedWindow::new(MAX_TRADES, WINDOW_60S_MS),

            sell_1s:  TimedWindow::new(MAX_TRADES, WINDOW_1S_MS),
            sell_5s:  TimedWindow::new(MAX_TRADES, WINDOW_5S_MS),
            sell_30s: TimedWindow::new(MAX_TRADES, WINDOW_30S_MS),
            sell_60s: TimedWindow::new(MAX_TRADES, WINDOW_60S_MS),

            trade_count_5s: TimedWindow::new(MAX_TRADES, WINDOW_5S_MS),
            cumulative_delta: 0.0,
        }
    }

    pub fn update(&mut self, trade: &Trade) {
        let ts = trade.timestamp_ms;
        let size = trade.size;

        match trade.side {
            Side::Buy => {
                self.buy_1s.push(size, ts);
                self.buy_5s.push(size, ts);
                self.buy_30s.push(size, ts);
                self.buy_60s.push(size, ts);
                self.cumulative_delta += size;
            }
            Side::Sell => {
                self.sell_1s.push(size, ts);
                self.sell_5s.push(size, ts);
                self.sell_30s.push(size, ts);
                self.sell_60s.push(size, ts);
                self.cumulative_delta -= size;
            }
        }
        self.trade_count_5s.push(1.0, ts);
    }

    pub fn state(&self) -> VolumeDeltaState {
        let buy_5s  = self.buy_5s.sum();
        let sell_5s = self.sell_5s.sum();
        let total_5s = buy_5s + sell_5s;

        VolumeDeltaState {
            delta_1s:  self.buy_1s.sum()  - self.sell_1s.sum(),
            delta_5s:  buy_5s             - sell_5s,
            delta_30s: self.buy_30s.sum() - self.sell_30s.sum(),
            delta_60s: self.buy_60s.sum() - self.sell_60s.sum(),
            buy_ratio_5s: if total_5s > 0.0 { buy_5s / total_5s } else { 0.5 },
            buy_vol_5s: buy_5s,
            sell_vol_5s: sell_5s,
            cumulative_delta: self.cumulative_delta,
            trade_count_5s: self.trade_count_5s.len(),
        }
    }
}

impl Default for VolumeDeltaTracker {
    fn default() -> Self { Self::new() }
}