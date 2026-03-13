//! Risk Engine — semua order harus lewat sini sebelum dikirim ke exchange
//!
//! Flow:
//!   OrderRequest → RiskEngine::check() → Ok(()) atau Err(RiskViolation)
//!
//! Jika check gagal → order TIDAK dikirim, log warning

use crate::execution::order_manager::OrderManager;
use crate::execution::order_types::*;
use crate::execution::position_tracker::PositionTracker;
use crate::indicators::feature_snapshot::FeatureSnapshot;
use crate::risk::limits::RiskLimits;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

// ─── Risk Violation ───────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum RiskViolation {
    TradingHalted(String),
    OrderTooLarge { size: f64, max: f64 },
    OrderTooSmall { size: f64, min: f64 },
    PositionLimitExceeded { current: f64, max: f64 },
    NotionalLimitExceeded { current: f64, max: f64 },
    DailyLossLimitExceeded { loss: f64, max: f64 },
    TooManyOpenOrders { current: u32, max: u32 },
    OrderRateExceeded { rate: f64, max: u32 },
    PriceSanityFailed { price: f64, mid: f64, slippage: f64 },
    SpreadTooWide { spread_bps: f64, max: f64 },
    VolatilityTooHigh { vol: f64, max: f64 },
}

impl std::fmt::Display for RiskViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            RiskViolation::TradingHalted(r) => write!(f, "TRADING HALTED: {}", r),
            RiskViolation::OrderTooLarge{size,max} => write!(f, "Order size {:.4} > max {:.4}", size, max),
            RiskViolation::OrderTooSmall{size,min} => write!(f, "Order size {:.4} < min {:.4}", size, min),
            RiskViolation::PositionLimitExceeded{current,max} => write!(f, "Position {:.4} > max {:.4}", current, max),
            RiskViolation::NotionalLimitExceeded{current,max} => write!(f, "Notional ${:.0} > max ${:.0}", current, max),
            RiskViolation::DailyLossLimitExceeded{loss,max} => write!(f, "Daily loss ${:.2} > max ${:.2}", loss, max),
            RiskViolation::TooManyOpenOrders{current,max} => write!(f, "Open orders {} > max {}", current, max),
            RiskViolation::OrderRateExceeded{rate,max} => write!(f, "Order rate {:.1}/s > max {}/s", rate, max),
            RiskViolation::PriceSanityFailed{price,mid,slippage} => write!(f, "Price sanity: px={:.4} mid={:.4} slippage={:.4}%", price, mid, slippage*100.0),
            RiskViolation::SpreadTooWide{spread_bps,max} => write!(f, "Spread {:.2}bps > max {:.2}bps", spread_bps, max),
            RiskViolation::VolatilityTooHigh{vol,max} => write!(f, "Volatility {:.4} > max {:.4}", vol, max),
        }
    }
}

// ─── Risk Engine ─────────────────────────────────────────────────────────────

pub struct RiskEngine {
    pub limits: RiskLimits,
    /// Global trading halt flag
    halted: AtomicBool,
    halt_reason: parking_lot::Mutex<String>,
    /// Daily PnL tracker (in cents to use atomic)
    daily_pnl_cents: AtomicI64,
    daily_start_ms: AtomicU64,
    /// Order rate tracking
    order_timestamps: parking_lot::Mutex<std::collections::VecDeque<u64>>,
    /// Peak equity untuk drawdown calculation
    peak_equity_cents: AtomicI64,
}

impl RiskEngine {
    pub fn new(limits: RiskLimits) -> Self {
        Self {
            limits,
            halted: AtomicBool::new(false),
            halt_reason: parking_lot::Mutex::new(String::new()),
            daily_pnl_cents: AtomicI64::new(0),
            daily_start_ms: AtomicU64::new(now_ms()),
            order_timestamps: parking_lot::Mutex::new(std::collections::VecDeque::new()),
            peak_equity_cents: AtomicI64::new(0),
        }
    }

    // ─── Main Check Function ─────────────────────────────────────────────────

    /// Cek apakah order boleh dikirim.
    /// Panggil ini SEBELUM setiap order placement.
    pub fn check_order(
        &self,
        req: &OrderRequest,
        order_manager: &OrderManager,
        position_tracker: &PositionTracker,
        features: Option<&FeatureSnapshot>,
    ) -> Result<(), RiskViolation> {
        // 1. Global halt check
        if self.halted.load(Ordering::Relaxed) {
            let reason = self.halt_reason.lock().clone();
            return Err(RiskViolation::TradingHalted(reason));
        }

        // 2. Order size
        if req.size < self.limits.min_order_size {
            return Err(RiskViolation::OrderTooSmall {
                size: req.size, min: self.limits.min_order_size
            });
        }
        if req.size > self.limits.max_order_size {
            return Err(RiskViolation::OrderTooLarge {
                size: req.size, max: self.limits.max_order_size
            });
        }

        // 3. Position limit check
        let current_pos = position_tracker.get_size(&req.coin);
        let new_pos = match req.side {
            OrderSide::Buy  =>  current_pos + req.size,
            OrderSide::Sell => current_pos - req.size,
        };
        if new_pos.abs() > self.limits.max_position_size {
            return Err(RiskViolation::PositionLimitExceeded {
                current: new_pos.abs(),
                max: self.limits.max_position_size,
            });
        }

        // 4. Total notional
        let total_notional = position_tracker.total_notional()
            + req.size * req.price;
        if total_notional > self.limits.max_total_notional_usd {
            return Err(RiskViolation::NotionalLimitExceeded {
                current: total_notional,
                max: self.limits.max_total_notional_usd,
            });
        }

        // 5. Daily loss limit
        let daily_pnl = self.daily_pnl_cents.load(Ordering::Relaxed) as f64 / 100.0;
        if daily_pnl < -self.limits.max_daily_loss_usd {
            self.halt(&format!("Daily loss limit: ${:.2}", daily_pnl.abs()));
            return Err(RiskViolation::DailyLossLimitExceeded {
                loss: daily_pnl.abs(),
                max: self.limits.max_daily_loss_usd,
            });
        }

        // 6. Open orders limit
        let open_orders = order_manager.active_orders_for_coin(&req.coin).len() as u32;
        if open_orders >= self.limits.max_open_orders_per_coin {
            return Err(RiskViolation::TooManyOpenOrders {
                current: open_orders,
                max: self.limits.max_open_orders_per_coin,
            });
        }

        let total_open = order_manager.active_orders().len() as u32;
        if total_open >= self.limits.max_total_open_orders {
            return Err(RiskViolation::TooManyOpenOrders {
                current: total_open,
                max: self.limits.max_total_open_orders,
            });
        }

        // 7. Order rate
        let rate = self.current_order_rate();
        if rate > self.limits.max_orders_per_second as f64 {
            return Err(RiskViolation::OrderRateExceeded {
                rate,
                max: self.limits.max_orders_per_second,
            });
        }

        // 8. Market condition checks (dari features)
        if let Some(feat) = features {
            // Spread too wide
            if feat.spread_bps > self.limits.max_spread_bps {
                return Err(RiskViolation::SpreadTooWide {
                    spread_bps: feat.spread_bps,
                    max: self.limits.max_spread_bps,
                });
            }
            // Volatility too high
            if feat.short_volatility > self.limits.max_volatility_threshold {
                return Err(RiskViolation::VolatilityTooHigh {
                    vol: feat.short_volatility,
                    max: self.limits.max_volatility_threshold,
                });
            }
            // Price sanity: order price tidak boleh terlalu jauh dari mid
            let mid = feat.mid_price;
            if mid > 0.0 {
                let slippage = (req.price - mid).abs() / mid;
                if slippage > self.limits.max_price_slippage {
                    return Err(RiskViolation::PriceSanityFailed {
                        price: req.price, mid, slippage,
                    });
                }
            }
        }

        // All checks passed — record order timestamp
        self.record_order_timestamp();
        Ok(())
    }

    // ─── PnL Updates ─────────────────────────────────────────────────────────

    pub fn on_realized_pnl(&self, pnl_usd: f64, equity: f64) {
        let cents = (pnl_usd * 100.0) as i64;
        self.daily_pnl_cents.fetch_add(cents, Ordering::Relaxed);

        // Update peak equity
        let equity_cents = (equity * 100.0) as i64;
        let current_peak = self.peak_equity_cents.load(Ordering::Relaxed);
        if equity_cents > current_peak {
            self.peak_equity_cents.store(equity_cents, Ordering::Relaxed);
        }

        // Check drawdown
        let peak = current_peak as f64 / 100.0;
        if peak > 0.0 {
            let drawdown = (peak - equity) / peak;
            if drawdown > self.limits.max_drawdown_fraction {
                self.halt(&format!("Drawdown {:.2}% exceeded limit {:.2}%",
                    drawdown * 100.0, self.limits.max_drawdown_fraction * 100.0));
            }
        }
    }

    // ─── Circuit Breakers ─────────────────────────────────────────────────────

    /// Halt semua trading
    pub fn halt(&self, reason: &str) {
        self.halted.store(true, Ordering::SeqCst);
        *self.halt_reason.lock() = reason.to_string();
        warn!("🚨 TRADING HALTED: {}", reason);
    }

    /// Resume trading (manual override)
    pub fn resume(&self) {
        self.halted.store(false, Ordering::SeqCst);
        *self.halt_reason.lock() = String::new();
        info!("✅ Trading RESUMED");
    }

    pub fn is_halted(&self) -> bool {
        self.halted.load(Ordering::Relaxed)
    }

    pub fn halt_reason(&self) -> String {
        self.halt_reason.lock().clone()
    }

    // ─── Daily Reset ─────────────────────────────────────────────────────────

    pub fn reset_daily(&self) {
        self.daily_pnl_cents.store(0, Ordering::SeqCst);
        self.daily_start_ms.store(now_ms(), Ordering::SeqCst);
        info!("Daily risk counters reset");
    }

    // ─── Order Rate ───────────────────────────────────────────────────────────

    fn record_order_timestamp(&self) {
        let now = now_ms();
        let mut ts = self.order_timestamps.lock();
        ts.push_back(now);
        // Keep only last 5 seconds
        let cutoff = now.saturating_sub(5_000);
        while ts.front().map(|&t| t < cutoff).unwrap_or(false) {
            ts.pop_front();
        }
    }

    fn current_order_rate(&self) -> f64 {
        let now = now_ms();
        let mut ts = self.order_timestamps.lock();
        let cutoff = now.saturating_sub(1_000); // last 1 second
        while ts.front().map(|&t| t < cutoff).unwrap_or(false) {
            ts.pop_front();
        }
        ts.len() as f64
    }

    pub fn print_status(&self) {
        let daily_pnl = self.daily_pnl_cents.load(Ordering::Relaxed) as f64 / 100.0;
        info!("┌── Risk Engine Status ────────────────────────────────────┐");
        info!("│ Halted:       {}", if self.is_halted() { "🚨 YES" } else { "✅ NO" });
        if self.is_halted() {
            info!("│ Halt reason:  {}", self.halt_reason());
        }
        info!("│ Daily PnL:    ${:.2}", daily_pnl);
        info!("│ Order rate:   {:.1}/s", self.current_order_rate());
        info!("│ Max limits:   pos={} notional=${} loss/day=${}",
            self.limits.max_position_size,
            self.limits.max_total_notional_usd,
            self.limits.max_daily_loss_usd,
        );
        info!("└──────────────────────────────────────────────────────────┘");
    }
}