//! Order Manager — tracks semua orders dalam state machine
//!
//! Pending → Submitted → Open → Filled/Cancelled/Rejected
//!
//! Thread-safe via tokio::sync::Mutex

use crate::execution::order_types::*;
use dashmap::DashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

// ─── Order Manager ────────────────────────────────────────────────────────────

pub struct OrderManager {
    /// client_id → Order
    orders: Arc<DashMap<String, Order>>,
    /// exchange_id → client_id (untuk lookup dari exchange ack)
    exchange_to_client: Arc<DashMap<u64, String>>,
    /// Stats
    total_submitted: AtomicU64,
    total_filled:    AtomicU64,
    total_cancelled: AtomicU64,
    total_rejected:  AtomicU64,
}

impl OrderManager {
    pub fn new() -> Self {
        Self {
            orders:             Arc::new(DashMap::new()),
            exchange_to_client: Arc::new(DashMap::new()),
            total_submitted:    AtomicU64::new(0),
            total_filled:       AtomicU64::new(0),
            total_cancelled:    AtomicU64::new(0),
            total_rejected:     AtomicU64::new(0),
        }
    }

    // ─── Lifecycle ───────────────────────────────────────────────────────────

    /// Register order baru (sebelum dikirim)
    pub fn register(&self, req: &OrderRequest) -> Order {
        let order = Order::from_request(req);
        info!("[OM] REGISTER {} {} {} @ {} sz={}",
            order.client_id, order.coin, order.side, order.price, order.size);
        self.orders.insert(order.client_id.clone(), order.clone());
        order
    }

    /// Order berhasil dikirim ke exchange
    pub fn on_submitted(&self, client_id: &str) {
        if let Some(mut order) = self.orders.get_mut(client_id) {
            order.status = OrderStatus::Submitted;
            order.submitted_at_ms = Some(now_ms());
            self.total_submitted.fetch_add(1, Ordering::Relaxed);
            info!("[OM] SUBMITTED {}", client_id);
        }
    }

    /// Exchange confirm order aktif (resting)
    pub fn on_acknowledged(&self, client_id: &str, exchange_id: u64) {
        if let Some(mut order) = self.orders.get_mut(client_id) {
            order.status = OrderStatus::Open;
            order.exchange_id = Some(exchange_id);
            self.exchange_to_client.insert(exchange_id, client_id.to_string());
            info!("[OM] OPEN {} → exchange_id={}", client_id, exchange_id);
        }
    }

    /// Order terisi (full atau partial)
    pub fn on_fill(&self, client_id: &str, filled_size: f64, fill_price: f64) {
        if let Some(mut order) = self.orders.get_mut(client_id) {
            // Update average fill price (weighted)
            let prev_filled = order.filled_size;
            let new_total = prev_filled + filled_size;
            if new_total > 0.0 {
                order.avg_fill_price = (order.avg_fill_price * prev_filled
                    + fill_price * filled_size) / new_total;
            }
            order.filled_size = new_total;

            if (order.filled_size - order.size).abs() < 1e-8 {
                order.status = OrderStatus::Filled;
                order.filled_at_ms = Some(now_ms());
                self.total_filled.fetch_add(1, Ordering::Relaxed);
                info!("[OM] FILLED {} avg_px={:.4} slippage={:.4}",
                    client_id,
                    order.avg_fill_price,
                    order.avg_fill_price - order.price,
                );
            } else {
                order.status = OrderStatus::PartiallyFilled;
                info!("[OM] PARTIAL {} filled={:.4}/{:.4}", client_id, order.filled_size, order.size);
            }
        }
    }

    /// Order dibatalkan
    pub fn on_cancelled(&self, client_id: &str) {
        if let Some(mut order) = self.orders.get_mut(client_id) {
            order.status = OrderStatus::Cancelled;
            self.total_cancelled.fetch_add(1, Ordering::Relaxed);
            info!("[OM] CANCELLED {}", client_id);
        }
    }

    /// Order ditolak
    pub fn on_rejected(&self, client_id: &str, reason: &str) {
        if let Some(mut order) = self.orders.get_mut(client_id) {
            order.status = OrderStatus::Rejected;
            order.reject_reason = Some(reason.to_string());
            self.total_rejected.fetch_add(1, Ordering::Relaxed);
            warn!("[OM] REJECTED {} reason={}", client_id, reason);
        }
    }

    // ─── Queries ─────────────────────────────────────────────────────────────

    pub fn get_order(&self, client_id: &str) -> Option<Order> {
        self.orders.get(client_id).map(|o| o.clone())
    }

    pub fn get_by_exchange_id(&self, exchange_id: u64) -> Option<Order> {
        let client_id = self.exchange_to_client.get(&exchange_id)?.clone();
        self.orders.get(&*client_id).map(|o| o.clone())
    }

    /// Semua order yang masih aktif (Open atau PartiallyFilled)
    pub fn active_orders(&self) -> Vec<Order> {
        self.orders.iter()
            .filter(|e| e.value().status.is_active())
            .map(|e| e.value().clone())
            .collect()
    }

    /// Active orders untuk coin tertentu
    pub fn active_orders_for_coin(&self, coin: &str) -> Vec<Order> {
        self.orders.iter()
            .filter(|e| e.value().coin == coin && e.value().status.is_active())
            .map(|e| e.value().clone())
            .collect()
    }

    /// Total open buy size untuk sebuah coin
    pub fn open_buy_size(&self, coin: &str) -> f64 {
        self.active_orders_for_coin(coin).iter()
            .filter(|o| o.side == OrderSide::Buy)
            .map(|o| o.remaining_size())
            .sum()
    }

    /// Total open sell size untuk sebuah coin
    pub fn open_sell_size(&self, coin: &str) -> f64 {
        self.active_orders_for_coin(coin).iter()
            .filter(|o| o.side == OrderSide::Sell)
            .map(|o| o.remaining_size())
            .sum()
    }

    // ─── Stats ────────────────────────────────────────────────────────────────

    pub fn print_stats(&self) {
        let active = self.active_orders().len();
        info!("┌── Order Manager Stats ──────────────────────┐");
        info!("│ Active:    {:>6}", active);
        info!("│ Submitted: {:>6}", self.total_submitted.load(Ordering::Relaxed));
        info!("│ Filled:    {:>6}", self.total_filled.load(Ordering::Relaxed));
        info!("│ Cancelled: {:>6}", self.total_cancelled.load(Ordering::Relaxed));
        info!("│ Rejected:  {:>6}", self.total_rejected.load(Ordering::Relaxed));
        info!("└─────────────────────────────────────────────┘");
    }

    /// Cleanup terminal orders yang sudah lama (> 1 jam)
    pub fn cleanup_old_orders(&self) {
        let cutoff = now_ms().saturating_sub(3_600_000); // 1 jam
        let to_remove: Vec<String> = self.orders.iter()
            .filter(|e| e.value().status.is_terminal()
                && e.value().created_at_ms < cutoff)
            .map(|e| e.key().clone())
            .collect();
        for id in to_remove {
            self.orders.remove(&id);
        }
    }
}

impl Default for OrderManager {
    fn default() -> Self { Self::new() }
}