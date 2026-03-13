pub mod account;
pub mod matching_engine;
pub mod strategy;

pub use account::PaperAccount;
pub use matching_engine::{PaperFill, PaperMatchingEngine};
pub use strategy::{CoinStrategyState, ImbalanceStrategy, ImbalanceStrategyParams, Signal};

use crate::execution::order_types::*;
use crate::execution::order_manager::OrderManager;
use crate::risk::{RiskEngine, RiskViolation};
use crate::indicators::feature_snapshot::FeatureSnapshot;
use crate::orderbook::lob::LobState;
use dashmap::DashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .unwrap_or_default().as_millis() as u64
}

pub struct PaperTrader {
    pub account:        Arc<PaperAccount>,
    pub order_manager:  Arc<OrderManager>,
    pub risk_engine:    Arc<RiskEngine>,
    pub strategy:       ImbalanceStrategy,
    coin_states:        DashMap<String, CoinStrategyState>,
    pending_orders:     DashMap<String, Order>,
}

impl PaperTrader {
    pub fn new(
        initial_capital: f64,
        risk_engine: Arc<RiskEngine>,
        params: ImbalanceStrategyParams,
    ) -> Self {
        Self {
            account:        Arc::new(PaperAccount::new(initial_capital)),
            order_manager:  Arc::new(OrderManager::new()),
            risk_engine,
            strategy:       ImbalanceStrategy::new(params),
            coin_states:    DashMap::new(),
            pending_orders: DashMap::new(),
        }
    }

    pub fn on_market_update(&self, coin: &str, features: &FeatureSnapshot, lob: &LobState) {
        let mid = (features.best_bid + features.best_ask) / 2.0;
        self.account.update_mark_price(coin, mid);

        self.try_fill_pending(coin, lob);

        let state = {
            let mut entry = self.coin_states
                .entry(coin.to_string())
                .or_insert_with(|| CoinStrategyState {
                    coin: coin.to_string(),
                    ..Default::default()
                });
            entry.position = self.account.positions
                .get(coin).map(|p| p.size).unwrap_or(0.0);
            entry.clone()
        };

        let signal = self.strategy.generate_signal(features, &state, now_ms());

        match signal {
            Signal::Enter { side, price, size, reason } => {
                self.place_entry_order(coin, side, price, size, &reason, features, lob);
            }
            Signal::Exit { side, price, size, reason } => {
                // FIX: Exit pakai market order supaya SELALU fill
                // Bug lama: IOC exit dengan price=best_bid → kalau market bergerak 1 tick,
                // best_bid < order.price → IOC cancelled → posisi tidak pernah tertutup
                self.place_exit_order(coin, side, size, &reason, lob);
            }
            Signal::Hold => {}
        }
    }

    /// Entry order — IOC limit di best ask/bid
    fn place_entry_order(
        &self,
        coin: &str,
        side: OrderSide,
        price: f64,
        size: f64,
        reason: &str,
        features: &FeatureSnapshot,
        lob: &LobState,
    ) {
        let req = OrderRequest {
            client_id:     format!("paper_{}_{}", coin, now_ms()),
            coin:          coin.to_string(),
            side,
            order_type:    OrderType::Limit(Tif::Ioc),
            price,
            size,
            reduce_only:   false,
            created_at_ms: now_ms(),
        };

        let pt = crate::execution::PositionTracker::new();
        match self.risk_engine.check_order(&req, &self.order_manager, &pt, Some(features)) {
            Ok(()) => {}
            Err(RiskViolation::TradingHalted(r)) => {
                warn!("🚨 [PAPER] HALTED: {}", r);
                return;
            }
            Err(v) => {
                warn!("⚠️  [PAPER] Risk blocked {} {}: {}", coin, side, v);
                return;
            }
        }

        let order = self.order_manager.register(&req);
        info!("📝 [PAPER] ORDER {} {} @ {:.4} sz={:.4} | {}", coin, side, price, size, reason);

        match PaperMatchingEngine::try_fill(&order, lob) {
            Some(fill) => {
                self.process_fill(&fill, &order);
            }
            None => {
                self.order_manager.on_cancelled(&order.client_id);
                info!("🚫 [PAPER] IOC no fill {} {} @ {:.4}", coin, side, price);
            }
        }
    }

    /// Exit order — MARKET order, selalu fill di best bid/ask
    fn place_exit_order(
        &self,
        coin: &str,
        side: OrderSide,
        size: f64,
        reason: &str,
        lob: &LobState,
    ) {
        // FIX Bug #2: Pakai harga actual best_bid/ask sebagai order price.
        // Bug lama: price=0 (sell) atau price=MAX/2 (buy)
        // → slippage = fill_price - order.price = fill_price - 0 = 71577 (tampilan rusak)
        // Fix: price = best_bid (sell) atau best_ask (buy) → slippage ≈ 0
        let price = match side {
            OrderSide::Sell => lob.best_bid.unwrap_or(0.01),
            OrderSide::Buy  => lob.best_ask.unwrap_or(999_999.0),
        };

        let req = OrderRequest {
            client_id:     format!("paper_exit_{}_{}", coin, now_ms()),
            coin:          coin.to_string(),
            side,
            order_type:    OrderType::Market,
            price,
            size,
            reduce_only:   true,
            created_at_ms: now_ms(),
        };

        let order = self.order_manager.register(&req);
        info!("🚪 [PAPER] EXIT  {} {} sz={:.4} | {}", coin, side, size, reason);

        match PaperMatchingEngine::try_fill(&order, lob) {
            Some(fill) => {
                self.process_fill(&fill, &order);
            }
            None => {
                self.order_manager.on_cancelled(&order.client_id);
                warn!("⚠️  [PAPER] Exit market no fill {} {} (no liquidity?)", coin, side);
            }
        }
    }

    fn try_fill_pending(&self, coin: &str, lob: &LobState) {
        let ids: Vec<String> = self.pending_orders.iter()
            .filter(|e| e.value().coin == coin)
            .map(|e| e.key().clone())
            .collect();

        for id in ids {
            if let Some((_, order)) = self.pending_orders.remove(&id) {
                if let Some(fill) = PaperMatchingEngine::try_fill(&order, lob) {
                    self.process_fill(&fill, &order);
                } else {
                    self.pending_orders.insert(id, order);
                }
            }
        }
    }

    fn process_fill(&self, fill: &PaperFill, order: &Order) {
        let marker = if fill.is_maker { "MAKER" } else { "TAKER" };
        info!("✅ [PAPER] FILL  {} {} @ {:.4} sz={:.4} fee=${:.4} [{}]",
            fill.coin, fill.side, fill.fill_price, fill.fill_size,
            fill.fee_usd, marker);

        self.order_manager.on_submitted(&order.client_id);
        self.order_manager.on_fill(&order.client_id, fill.fill_size, fill.fill_price);
        self.account.process_fill(fill);

        if let Some(mut state) = self.coin_states.get_mut(&fill.coin) {
            // Re-read position AFTER account.process_fill (lock sudah dilepas oleh account)
            state.position = self.account.positions
                .get(&fill.coin).map(|p| p.size).unwrap_or(0.0);
            state.last_trade_ms = now_ms();

            if state.position.abs() > 1e-10 {
                state.entry_price = self.account.positions
                    .get(&fill.coin).map(|p| p.entry_price).unwrap_or(0.0);
                state.entry_time_ms = now_ms();
                info!("[STATE] {} OPENED pos={:.4} entry={:.4}",
                    fill.coin, state.position, state.entry_price);
            } else {
                info!("[STATE] {} CLOSED (flat)", fill.coin);
                state.entry_price   = 0.0;
                state.entry_time_ms = 0;
            }
        }
    }

    pub fn print_status(&self) {
        self.account.print_status();
    }
}