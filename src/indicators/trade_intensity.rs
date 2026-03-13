//! Trade Intensity — seberapa aktif market saat ini
//!
//! Metrics:
//! - trades_per_second: frekuensi trade
//! - avg_trade_size: ukuran rata-rata per trade
//! - large_trade_ratio: % trade yang ukurannya > threshold
//! - aggressor_imbalance: buy-initiated vs sell-initiated

use crate::indicators::rolling_window::{RollingWindow, TimedWindow};
use crate::types::market_data::{Side, Trade};

const WINDOW_5S_MS:  u64 = 5_000;
const WINDOW_30S_MS: u64 = 30_000;
const MAX_TRADES: usize = 2_000;

#[derive(Debug, Clone, Default)]
pub struct TradeIntensityState {
    /// Trades per second (5s window)
    pub trades_per_second_5s: f64,
    /// Trades per second (30s window)
    pub trades_per_second_30s: f64,
    /// Average trade size (5s window)
    pub avg_trade_size_5s: f64,
    /// Volume per second (5s window)
    pub volume_per_second_5s: f64,
    /// Ratio of large trades (size > mean*2) dalam 5s
    pub large_trade_ratio: f64,
    /// Std dev trade sizes — ukuran variasi (spike detector)
    pub trade_size_std: f64,
    /// Largest single trade dalam 5s
    pub max_trade_size_5s: f64,
}

pub struct TradeIntensityTracker {
    /// Count per second
    count_5s:  TimedWindow,
    count_30s: TimedWindow,
    /// Volume per second
    vol_5s: TimedWindow,
    /// Trade sizes (untuk std dev dan large ratio)
    sizes_5s: RollingWindow<f64>,
}

impl TradeIntensityTracker {
    pub fn new() -> Self {
        Self {
            count_5s:  TimedWindow::new(MAX_TRADES, WINDOW_5S_MS),
            count_30s: TimedWindow::new(MAX_TRADES, WINDOW_30S_MS),
            vol_5s:    TimedWindow::new(MAX_TRADES, WINDOW_5S_MS),
            sizes_5s:  RollingWindow::new(200),
        }
    }

    pub fn update(&mut self, trade: &Trade) {
        let ts = trade.timestamp_ms;
        self.count_5s.push(1.0, ts);
        self.count_30s.push(1.0, ts);
        self.vol_5s.push(trade.size, ts);
        self.sizes_5s.push(trade.size);
    }

    pub fn state(&self) -> TradeIntensityState {
        let avg_size = self.sizes_5s.mean().unwrap_or(0.0);
        let std_size = self.sizes_5s.std_dev().unwrap_or(0.0);
        let max_size = self.sizes_5s.max().unwrap_or(0.0);

        // Large trade = size > mean + 1 std
        let large_threshold = avg_size + std_size;
        let large_count = self.sizes_5s.iter()
            .filter(|&&s| s > large_threshold)
            .count();
        let total = self.sizes_5s.len();
        let large_ratio = if total > 0 {
            large_count as f64 / total as f64
        } else {
            0.0
        };

        TradeIntensityState {
            trades_per_second_5s:  self.count_5s.count_per_second(),
            trades_per_second_30s: self.count_30s.count_per_second(),
            avg_trade_size_5s:     avg_size,
            volume_per_second_5s:  self.vol_5s.rate_per_second(),
            large_trade_ratio:     large_ratio,
            trade_size_std:        std_size,
            max_trade_size_5s:     max_size,
        }
    }
}

impl Default for TradeIntensityTracker { fn default() -> Self { Self::new() } }