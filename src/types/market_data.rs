use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ─── Price Level (single row in order book) ──────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct PriceLevel {
    /// Price as f64 (parsed from string)
    pub price: f64,
    /// Size/quantity at this level
    pub size: f64,
    /// Number of orders resting at this level
    pub num_orders: u32,
}

impl PriceLevel {
    pub fn new(price: f64, size: f64, num_orders: u32) -> Self {
        Self { price, size, num_orders }
    }
}

// ─── Trade Direction ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn from_hl(s: &str) -> Self {
        match s {
            "B" | "buy" | "Buy" => Side::Buy,
            _ => Side::Sell,
        }
    }
}

// ─── Order Book Snapshot ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct OrderBookSnapshot {
    pub coin: String,
    /// Sorted descending by price (best bid first)
    pub bids: Vec<PriceLevel>,
    /// Sorted ascending by price (best ask first)
    pub asks: Vec<PriceLevel>,
    pub timestamp_ms: u64,
    pub received_at_ns: u64,
}

impl OrderBookSnapshot {
    pub fn best_bid(&self) -> Option<f64> {
        self.bids.first().map(|l| l.price)
    }

    pub fn best_ask(&self) -> Option<f64> {
        self.asks.first().map(|l| l.price)
    }

    pub fn spread(&self) -> Option<f64> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => Some(ask - bid),
            _ => None,
        }
    }

    pub fn mid_price(&self) -> Option<f64> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
            _ => None,
        }
    }

    /// Weighted mid price using top-of-book sizes
    /// micro_price = (ask_size * bid + bid_size * ask) / (bid_size + ask_size)
    pub fn micro_price(&self) -> Option<f64> {
        let bid = self.bids.first()?;
        let ask = self.asks.first()?;
        let total = bid.size + ask.size;
        if total == 0.0 {
            return None;
        }
        Some((ask.size * bid.price + bid.size * ask.price) / total)
    }

    /// Imbalance = bid_vol / (bid_vol + ask_vol) at top N levels
    /// Returns value in [0, 1]. >0.5 = more bid pressure
    pub fn imbalance(&self, levels: usize) -> f64 {
        let bid_vol: f64 = self.bids.iter().take(levels).map(|l| l.size).sum();
        let ask_vol: f64 = self.asks.iter().take(levels).map(|l| l.size).sum();
        let total = bid_vol + ask_vol;
        if total == 0.0 { 0.5 } else { bid_vol / total }
    }

    /// Total bid depth up to N levels
    pub fn bid_depth(&self, levels: usize) -> f64 {
        self.bids.iter().take(levels).map(|l| l.size).sum()
    }

    /// Total ask depth up to N levels
    pub fn ask_depth(&self, levels: usize) -> f64 {
        self.asks.iter().take(levels).map(|l| l.size).sum()
    }
}

// ─── Trade ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Trade {
    pub coin: String,
    pub side: Side,
    pub price: f64,
    pub size: f64,
    pub timestamp_ms: u64,
    pub hash: String,
}

// ─── AllMids (all mid prices snapshot) ───────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AllMids {
    /// coin → mid price string
    pub mids: HashMap<String, f64>,
    pub timestamp_ms: u64,
}

// ─── Market Event (unified event type) ───────────────────────────────────────

#[derive(Debug, Clone)]
pub enum MarketEvent {
    OrderBook(OrderBookSnapshot),
    Trade(Trade),
    AllMids(AllMids),
    /// Exchange heartbeat / pong
    Heartbeat,
    /// Connection status changes
    Connected { coin: String },
    Disconnected { coin: String, reason: String },
}

impl MarketEvent {
    pub fn coin(&self) -> Option<&str> {
        match self {
            MarketEvent::OrderBook(ob) => Some(&ob.coin),
            MarketEvent::Trade(t) => Some(&t.coin),
            MarketEvent::Connected { coin } => Some(coin),
            MarketEvent::Disconnected { coin, .. } => Some(coin),
            _ => None,
        }
    }
}

// ─── HyperLiquid Raw JSON Types (for parsing) ────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct HlWsMessage {
    pub channel: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct HlPriceLevel {
    pub px: String,
    pub sz: String,
    pub n: u32,
}

#[derive(Debug, Deserialize)]
pub struct HlL2BookData {
    pub coin: String,
    pub levels: Vec<Vec<HlPriceLevel>>,
    pub time: u64,
}

#[derive(Debug, Deserialize)]
pub struct HlTradeData {
    pub coin: String,
    pub side: String,
    pub px: String,
    pub sz: String,
    pub time: u64,
    pub hash: String,
}