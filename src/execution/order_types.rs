//! Core order and position types untuk HyperLiquid

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

// ─── Enums ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    pub fn is_buy(&self) -> bool { matches!(self, OrderSide::Buy) }
    pub fn opposite(&self) -> Self {
        match self { OrderSide::Buy => OrderSide::Sell, OrderSide::Sell => OrderSide::Buy }
    }
}

impl std::fmt::Display for OrderSide {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self { OrderSide::Buy => write!(f, "BUY"), OrderSide::Sell => write!(f, "SELL") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderType {
    /// Limit order with Time-in-Force
    Limit(Tif),
    /// Market order (IOC limit at slippage price)
    Market,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tif {
    /// Good Till Cancel
    Gtc,
    /// Immediate Or Cancel
    Ioc,
    /// Add Liquidity Only (post-only)
    Alo,
}

impl Tif {
    pub fn as_str(&self) -> &'static str {
        match self { Tif::Gtc => "Gtc", Tif::Ioc => "Ioc", Tif::Alo => "Alo" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderStatus {
    /// Order baru dibuat, belum dikirim
    Pending,
    /// Sudah dikirim ke exchange, menunggu konfirmasi
    Submitted,
    /// Exchange confirm order aktif
    Open,
    /// Terisi sebagian
    PartiallyFilled,
    /// Terisi penuh
    Filled,
    /// Dibatalkan
    Cancelled,
    /// Rejected oleh exchange atau risk engine
    Rejected,
    /// Error saat submit
    Error,
}

impl OrderStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(self, OrderStatus::Filled | OrderStatus::Cancelled
            | OrderStatus::Rejected | OrderStatus::Error)
    }
    pub fn is_active(&self) -> bool {
        matches!(self, OrderStatus::Open | OrderStatus::PartiallyFilled)
    }
}

// ─── Order Request (input dari strategy) ─────────────────────────────────────

#[derive(Debug, Clone)]
pub struct OrderRequest {
    /// Internal ID (kita generate)
    pub client_id: String,
    pub coin: String,
    pub side: OrderSide,
    pub order_type: OrderType,
    pub price: f64,
    /// Ukuran dalam base asset (e.g. BTC)
    pub size: f64,
    pub reduce_only: bool,
    /// Timestamp kita buat order (ms)
    pub created_at_ms: u64,
}

impl OrderRequest {
    pub fn limit_buy(coin: &str, price: f64, size: f64, tif: Tif) -> Self {
        Self::new(coin, OrderSide::Buy, OrderType::Limit(tif), price, size, false)
    }

    pub fn limit_sell(coin: &str, price: f64, size: f64, tif: Tif) -> Self {
        Self::new(coin, OrderSide::Sell, OrderType::Limit(tif), price, size, false)
    }

    pub fn market_buy(coin: &str, size: f64, worst_price: f64) -> Self {
        Self::new(coin, OrderSide::Buy, OrderType::Market, worst_price, size, false)
    }

    pub fn market_sell(coin: &str, size: f64, worst_price: f64) -> Self {
        Self::new(coin, OrderSide::Sell, OrderType::Market, worst_price, size, false)
    }

    pub fn close_position(coin: &str, side: OrderSide, size: f64, price: f64) -> Self {
        Self::new(coin, side, OrderType::Limit(Tif::Ioc), price, size, true)
    }

    fn new(coin: &str, side: OrderSide, order_type: OrderType,
           price: f64, size: f64, reduce_only: bool) -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        Self {
            client_id: format!("hft_{}", now_ms),
            coin: coin.to_string(),
            side,
            order_type,
            price,
            size,
            reduce_only,
            created_at_ms: now_ms,
        }
    }
}

// ─── Order (live state) ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Order {
    pub client_id: String,
    /// Order ID dari exchange (setelah berhasil submit)
    pub exchange_id: Option<u64>,
    pub coin: String,
    pub side: OrderSide,
    pub order_type: OrderType,
    pub price: f64,
    pub size: f64,
    pub filled_size: f64,
    pub avg_fill_price: f64,
    pub reduce_only: bool,
    pub status: OrderStatus,
    pub created_at_ms: u64,
    pub submitted_at_ms: Option<u64>,
    pub filled_at_ms: Option<u64>,
    pub reject_reason: Option<String>,
}

impl Order {
    pub fn from_request(req: &OrderRequest) -> Self {
        Self {
            client_id:       req.client_id.clone(),
            exchange_id:     None,
            coin:            req.coin.clone(),
            side:            req.side,
            order_type:      req.order_type,
            price:           req.price,
            size:            req.size,
            filled_size:     0.0,
            avg_fill_price:  0.0,
            reduce_only:     req.reduce_only,
            status:          OrderStatus::Pending,
            created_at_ms:   req.created_at_ms,
            submitted_at_ms: None,
            filled_at_ms:    None,
            reject_reason:   None,
        }
    }

    pub fn remaining_size(&self) -> f64 {
        (self.size - self.filled_size).max(0.0)
    }

    pub fn fill_ratio(&self) -> f64 {
        if self.size > 0.0 { self.filled_size / self.size } else { 0.0 }
    }

    /// Notional value (USD)
    pub fn notional(&self) -> f64 {
        self.size * self.price
    }
}

// ─── Fill ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Fill {
    pub exchange_id: u64,
    pub coin: String,
    pub side: OrderSide,
    pub price: f64,
    pub size: f64,
    pub fee: f64,
    pub timestamp_ms: u64,
    pub is_maker: bool,
}

// ─── Position ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Position {
    pub coin: String,
    /// Positif = long, negatif = short
    pub size: f64,
    /// Average entry price
    pub entry_price: f64,
    /// Unrealized PnL berdasarkan mark price
    pub unrealized_pnl: f64,
    /// Realized PnL sejak start
    pub realized_pnl: f64,
    pub leverage: f64,
    pub liquidation_price: Option<f64>,
}

impl Position {
    pub fn side(&self) -> Option<OrderSide> {
        if self.size > 1e-10 { Some(OrderSide::Buy) }
        else if self.size < -1e-10 { Some(OrderSide::Sell) }
        else { None }
    }

    pub fn is_flat(&self) -> bool { self.size.abs() < 1e-10 }

    pub fn notional(&self) -> f64 { self.size.abs() * self.entry_price }

    pub fn update_pnl(&mut self, mark_price: f64) {
        if self.entry_price > 0.0 && !self.is_flat() {
            self.unrealized_pnl = self.size * (mark_price - self.entry_price);
        }
    }
}

// ─── Account State ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct AccountState {
    pub total_equity: f64,
    pub available_margin: f64,
    pub used_margin: f64,
    pub total_unrealized_pnl: f64,
    pub total_realized_pnl: f64,
    pub margin_ratio: f64,
}