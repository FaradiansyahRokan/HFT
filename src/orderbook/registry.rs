//! LOB Registry — manages one LimitOrderBook per coin
//!
//! Ini yang dipanggil oleh StreamManager setiap kali ada OrderBook update.
//! Thread-safe karena pakai DashMap.

use crate::orderbook::lob::{LimitOrderBook, LobChange, LobState};
use crate::types::market_data::OrderBookSnapshot;
use dashmap::DashMap;
use std::sync::Arc;
use tracing::{debug, info};

pub struct LobRegistry {
    /// coin → LOB
    books: Arc<DashMap<String, LimitOrderBook>>,
}

impl LobRegistry {
    pub fn new() -> Self {
        Self {
            books: Arc::new(DashMap::new()),
        }
    }

    /// Process incoming snapshot → update LOB → return new LobState
    pub fn process_snapshot(&self, snapshot: &OrderBookSnapshot) -> (LobState, Vec<LobChange>) {
        let mut entry = self
            .books
            .entry(snapshot.coin.clone())
            .or_insert_with(|| {
                info!("LOB created for {}", snapshot.coin);
                LimitOrderBook::new(&snapshot.coin)
            });

        let changes = entry.apply_snapshot(snapshot);
        let state = entry.state();

        // Log significant book changes
        let big_changes: usize = changes.iter()
            .filter(|c| match c {
                LobChange::Updated { old_size, new_size, .. } => {
                    (new_size - old_size).abs() / old_size.max(1e-9) > 0.5
                }
                LobChange::Removed { old_size, .. } => *old_size > 1.0,
                LobChange::Added { size, .. } => *size > 5.0,
            })
            .count();

        if big_changes > 0 {
            debug!(
                "[{}] {} significant changes | bid={:.2} ask={:.2} imb_l5={:.3}",
                snapshot.coin,
                big_changes,
                state.best_bid.unwrap_or(0.0),
                state.best_ask.unwrap_or(0.0),
                state.imbalance_l5,
            );
        }

        (state, changes)
    }

    /// Get current LobState for a coin (read-only)
    pub fn get_state(&self, coin: &str) -> Option<LobState> {
        self.books.get(coin).map(|b| b.state())
    }

    /// List all coins being tracked
    pub fn coins(&self) -> Vec<String> {
        self.books.iter().map(|e| e.key().clone()).collect()
    }

    pub fn book_count(&self) -> usize {
        self.books.len()
    }

    /// Print detailed state for all coins
    pub fn print_detailed_state(&self) {
        info!("╔═══════════════════════════════════════════════════════════════════╗");
        info!("║                    LOB DETAILED STATE                            ║");
        info!("╠═══════════════════════════════════════════════════════════════════╣");

        let mut coins: Vec<String> = self.books.iter().map(|e| e.key().clone()).collect();
        coins.sort();

        for coin in &coins {
            if let Some(book) = self.books.get(coin) {
                let s = book.state();
                let latency = s.processing_latency_us();

                info!("║  {:<6}", coin);
                info!(
                    "║    Price  │ bid={:>12.4}  ask={:>12.4}  spread={:>8.4}",
                    s.best_bid.unwrap_or(0.0),
                    s.best_ask.unwrap_or(0.0),
                    s.spread.unwrap_or(0.0),
                );
                info!(
                    "║    Mid    │ mid={:>12.4}  micro={:>11.4}",
                    s.mid_price.unwrap_or(0.0),
                    s.micro_price.unwrap_or(0.0),
                );
                info!(
                    "║    Imbal  │ L1={:.4}  L5={:.4}  L10={:.4}",
                    s.imbalance_l1, s.imbalance_l5, s.imbalance_l10,
                );
                info!(
                    "║    Depth  │ bid5={:>8.2}  ask5={:>8.2}  bid10={:>8.2}  ask10={:>8.2}",
                    s.bid_depth_5, s.ask_depth_5, s.bid_depth_10, s.ask_depth_10,
                );
                info!(
                    "║    Meta   │ levels bid={} ask={}  updates={}  latency={:.0}µs",
                    s.bid_levels,
                    s.ask_levels,
                    book.update_count,
                    latency,
                );

                // Show top 3 bids and asks
                let top_bids = book.top_bids(3);
                let top_asks = book.top_asks(3);
                info!("║    Top asks (sell wall):");
                for ask in top_asks.iter().rev() {
                    info!("║      ASK  {:>12.4} │ {:>10.4}", ask.price, ask.size);
                }
                info!("║      ─── SPREAD ───");
                for bid in &top_bids {
                    info!("║      BID  {:>12.4} │ {:>10.4}", bid.price, bid.size);
                }
                info!("║");
            }
        }
        info!("╚═══════════════════════════════════════════════════════════════════╝");
    }
}

impl Default for LobRegistry {
    fn default() -> Self {
        Self::new()
    }
}