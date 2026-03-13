//! Position Tracker — real-time net position per coin
//!
//! Update dari 2 sumber:
//! 1. REST query ke exchange (ground truth, setiap N detik)
//! 2. Local fills (immediate, sebelum REST confirm)

use crate::execution::order_types::*;
use dashmap::DashMap;
use std::sync::Arc;
use tracing::{info, warn};

pub struct PositionTracker {
    /// coin → Position
    positions: Arc<DashMap<String, Position>>,
    /// Total realized PnL
    total_realized_pnl: Arc<std::sync::atomic::AtomicI64>,
}

impl PositionTracker {
    pub fn new() -> Self {
        Self {
            positions: Arc::new(DashMap::new()),
            total_realized_pnl: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        }
    }

    /// Update dari REST (ground truth dari exchange)
    pub fn sync_from_exchange(&self, positions: Vec<Position>) {
        // Clear semua positions
        self.positions.clear();
        for pos in positions {
            if !pos.is_flat() {
                info!("[POS] SYNC {} size={:.4} entry={:.4} upnl={:.4}",
                    pos.coin, pos.size, pos.entry_price, pos.unrealized_pnl);
                self.positions.insert(pos.coin.clone(), pos);
            }
        }
    }

    /// Update optimistic dari fill (sebelum REST confirm)
    pub fn on_fill(&self, fill: &Fill) {
        let mut entry = self.positions
            .entry(fill.coin.clone())
            .or_insert_with(|| Position {
                coin: fill.coin.clone(),
                ..Default::default()
            });

        let fill_signed = match fill.side {
            OrderSide::Buy  =>  fill.size,
            OrderSide::Sell => -fill.size,
        };

        let prev_size = entry.size;
        let new_size = prev_size + fill_signed;

        // Realized PnL kalau closing / flipping
        if prev_size.abs() > 1e-10 && prev_size.signum() != fill_signed.signum() {
            let closed = fill.size.min(prev_size.abs());
            let rpnl = closed * (fill.price - entry.entry_price)
                * if prev_size > 0.0 { 1.0 } else { -1.0 };
            entry.realized_pnl += rpnl;
            info!("[POS] REALIZED PnL {} = {:.4}", fill.coin, rpnl);
        }

        // Update entry price
        if new_size.abs() > 1e-10 {
            if prev_size.signum() == fill_signed.signum() {
                // Adding to position → new weighted avg
                let total = prev_size.abs() + fill.size;
                entry.entry_price = (entry.entry_price * prev_size.abs()
                    + fill.price * fill.size) / total;
            } else if new_size.signum() == fill_signed.signum() {
                // Flipped position
                entry.entry_price = fill.price;
            }
        }

        entry.size = new_size;

        if entry.is_flat() {
            info!("[POS] FLAT {}", fill.coin);
            self.positions.remove(&fill.coin);
        } else {
            info!("[POS] UPDATE {} size={:.4} entry={:.4}",
                fill.coin, entry.size, entry.entry_price);
        }
    }

    /// Update unrealized PnL dengan mark price terbaru
    pub fn update_mark_price(&self, coin: &str, mark_price: f64) {
        if let Some(mut pos) = self.positions.get_mut(coin) {
            pos.update_pnl(mark_price);
        }
    }

    // ─── Queries ─────────────────────────────────────────────────────────────

    pub fn get_position(&self, coin: &str) -> Option<Position> {
        self.positions.get(coin).map(|p| p.clone())
    }

    pub fn get_size(&self, coin: &str) -> f64 {
        self.positions.get(coin).map(|p| p.size).unwrap_or(0.0)
    }

    pub fn is_flat(&self, coin: &str) -> bool {
        self.get_size(coin).abs() < 1e-10
    }

    pub fn is_long(&self, coin: &str) -> bool {
        self.get_size(coin) > 1e-10
    }

    pub fn is_short(&self, coin: &str) -> bool {
        self.get_size(coin) < -1e-10
    }

    /// Total notional exposure semua coins
    pub fn total_notional(&self) -> f64 {
        self.positions.iter().map(|p| p.notional()).sum()
    }

    /// Total unrealized PnL semua coins
    pub fn total_unrealized_pnl(&self) -> f64 {
        self.positions.iter().map(|p| p.unrealized_pnl).sum()
    }

    pub fn all_positions(&self) -> Vec<Position> {
        self.positions.iter().map(|p| p.clone()).collect()
    }

    pub fn print_positions(&self) {
        let positions = self.all_positions();
        if positions.is_empty() {
            info!("  [No open positions]");
            return;
        }
        info!("┌── Positions ─────────────────────────────────────────────┐");
        for p in &positions {
            let side = if p.size > 0.0 { "LONG " } else { "SHORT" };
            info!("│  {:>6} {} size={:>10.4} entry={:>10.4} upnl={:>+8.4} lev={:.1}x",
                p.coin, side, p.size.abs(), p.entry_price, p.unrealized_pnl, p.leverage);
        }
        info!("│  Total notional: {:.2}  Total uPnL: {:.4}",
            self.total_notional(), self.total_unrealized_pnl());
        info!("└──────────────────────────────────────────────────────────┘");
    }
}

impl Default for PositionTracker {
    fn default() -> Self { Self::new() }
}