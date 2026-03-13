//! Price Velocity & Acceleration
//!
//! velocity    = (price_now - price_N_ago) / N  → rate of change
//! acceleration = velocity_now - velocity_prev   → is momentum increasing?
//! micro_trend  = direction dari mid_price dalam window pendek
//!
//! Ini adalah fitur paling penting untuk prediksi short-term price movement.

use crate::indicators::rolling_window::RollingWindow;

const PRICE_HISTORY: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct PriceVelocityState {
    /// (price_now - price_5_updates_ago) / 5
    pub velocity_5: f64,
    /// (price_now - price_20_updates_ago) / 20
    pub velocity_20: f64,
    /// velocity sekarang - velocity 5 update lalu (apakah momentum naik?)
    pub acceleration: f64,
    /// Short-term volatility (std dev of recent price changes)
    pub short_volatility: f64,
    /// Apakah harga trending up (+1), down (-1), atau flat (0)
    pub micro_trend: f64,
    /// Range: max - min dalam 20 update terakhir
    pub price_range_20: f64,
    /// Normalized price position dalam range: (price - min) / (max - min)
    pub price_position: f64,
    /// Berapa persen price berubah dari 20 update lalu
    pub return_20: f64,
}

pub struct PriceVelocityTracker {
    mid_prices: RollingWindow<f64>,
    micro_prices: RollingWindow<f64>,
    /// Track velocity history untuk acceleration
    velocity_history: RollingWindow<f64>,
}

impl PriceVelocityTracker {
    pub fn new() -> Self {
        Self {
            mid_prices:       RollingWindow::new(PRICE_HISTORY),
            micro_prices:     RollingWindow::new(PRICE_HISTORY),
            velocity_history: RollingWindow::new(50),
        }
    }

    /// Call ini setiap order book update
    pub fn update(&mut self, mid_price: f64, micro_price: f64) {
        self.mid_prices.push(mid_price);
        self.micro_prices.push(micro_price);

        // Hitung velocity sekarang dan simpan ke history
        let vel = self.compute_velocity(5);
        self.velocity_history.push(vel);
    }

    fn compute_velocity(&self, lookback: usize) -> f64 {
        let n = self.mid_prices.len();
        if n <= lookback { return 0.0; }
        let prices: Vec<f64> = self.mid_prices.iter().cloned().collect();
        let current = prices[n - 1];
        let past    = prices[n - 1 - lookback];
        (current - past) / lookback as f64
    }

    pub fn state(&self) -> PriceVelocityState {
        let n = self.mid_prices.len();
        if n < 2 {
            return PriceVelocityState::default();
        }

        let prices: Vec<f64> = self.mid_prices.iter().cloned().collect();
        let current = *prices.last().unwrap();

        // Velocity
        let vel_5  = if n > 5  { (current - prices[n - 6])  / 5.0  } else { 0.0 };
        let vel_20 = if n > 20 { (current - prices[n - 21]) / 20.0 } else { 0.0 };

        // Acceleration: vel sekarang - vel 5 step lalu
        let vel_history: Vec<f64> = self.velocity_history.iter().cloned().collect();
        let accel = if vel_history.len() > 5 {
            let vn = vel_history.len();
            vel_history[vn - 1] - vel_history[vn - 6]
        } else {
            0.0
        };

        // Short volatility: std dev of price changes (returns)
        let window = n.min(20);
        let returns: Vec<f64> = prices[n - window..].windows(2)
            .map(|w| w[1] - w[0])
            .collect();
        let mean_ret = if returns.is_empty() { 0.0 }
            else { returns.iter().sum::<f64>() / returns.len() as f64 };
        let volatility = if returns.len() > 1 {
            let var = returns.iter().map(|r| (r - mean_ret).powi(2)).sum::<f64>()
                / (returns.len() - 1) as f64;
            var.sqrt()
        } else {
            0.0
        };

        // Micro trend: slope dari linear regression singkat (5 points)
        let trend_window = n.min(10);
        let trend_prices = &prices[n - trend_window..];
        let micro_trend = Self::linear_slope(trend_prices);

        // Price range dan position
        let range_window = n.min(20);
        let range_prices = &prices[n - range_window..];
        let p_min = range_prices.iter().cloned().fold(f64::INFINITY, f64::min);
        let p_max = range_prices.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let range = p_max - p_min;
        let position = if range > 1e-10 { (current - p_min) / range } else { 0.5 };

        // Return pct
        let return_20 = if n > 20 {
            (current - prices[n - 21]) / prices[n - 21].max(1e-10)
        } else { 0.0 };

        PriceVelocityState {
            velocity_5: vel_5,
            velocity_20: vel_20,
            acceleration: accel,
            short_volatility: volatility,
            micro_trend: micro_trend.signum(),
            price_range_20: range,
            price_position: position,
            return_20,
        }
    }

    /// Simple linear regression slope: y = a + b*x, return b
    fn linear_slope(prices: &[f64]) -> f64 {
        let n = prices.len();
        if n < 2 { return 0.0; }
        let n_f = n as f64;
        let x_mean = (n_f - 1.0) / 2.0;
        let y_mean = prices.iter().sum::<f64>() / n_f;
        let numerator: f64 = prices.iter().enumerate()
            .map(|(i, &y)| (i as f64 - x_mean) * (y - y_mean))
            .sum();
        let denominator: f64 = (0..n).map(|i| (i as f64 - x_mean).powi(2)).sum();
        if denominator.abs() < 1e-10 { 0.0 } else { numerator / denominator }
    }
}

impl Default for PriceVelocityTracker { fn default() -> Self { Self::new() } }