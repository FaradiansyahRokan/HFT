//! Paper Trading Matching Engine
//!
//! Mensimulasikan fill order menggunakan real market data.
//!
//! Rules:
//! - Limit BUY  terisi jika best_ask <= order.price
//! - Limit SELL terisi jika best_bid >= order.price
//! - Market order langsung terisi di best_bid/ask
//! - Fill price = best_ask (buy) atau best_bid (sell) — bukan order.price
//! - Partial fill jika available depth < order size

use crate::execution::order_types::*;
use crate::orderbook::lob::LobState;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .unwrap_or_default().as_millis() as u64
}

// ─── Fill Result ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct PaperFill {
    pub client_id: String,
    pub coin: String,
    pub side: OrderSide,
    pub fill_price: f64,
    pub fill_size: f64,
    pub is_full_fill: bool,
    pub timestamp_ms: u64,
    /// Slippage dari order price (negatif = lebih baik dari expected)
    pub slippage: f64,
    /// Fee estimate (0.02% maker, 0.05% taker)
    pub fee_usd: f64,
    pub is_maker: bool,
}

impl PaperFill {
    pub fn pnl_impact(&self) -> f64 {
        // Negatif = cost, Positif = credit
        match self.side {
            OrderSide::Buy  => -(self.fill_price * self.fill_size) - self.fee_usd,
            OrderSide::Sell =>  (self.fill_price * self.fill_size) - self.fee_usd,
        }
    }
}

// ─── Matching Engine ──────────────────────────────────────────────────────────

pub struct PaperMatchingEngine;

impl PaperMatchingEngine {
    /// Coba fill sebuah order berdasarkan LOB state saat ini
    /// Returns Some(PaperFill) jika terisi, None jika belum
    pub fn try_fill(order: &Order, lob: &LobState) -> Option<PaperFill> {
        match order.order_type {
            OrderType::Market => Self::fill_market(order, lob),
            OrderType::Limit(tif) => match tif {
                Tif::Ioc => Self::fill_ioc(order, lob),
                Tif::Gtc | Tif::Alo => Self::fill_limit(order, lob),
            },
        }
    }

    /// Market order — langsung fill di best price yang tersedia
    fn fill_market(order: &Order, lob: &LobState) -> Option<PaperFill> {
        let (fill_price, available_depth) = match order.side {
            OrderSide::Buy  => (lob.best_ask?, lob.ask_depth_5),
            OrderSide::Sell => (lob.best_bid?, lob.bid_depth_5),
        };

        let fill_size = order.remaining_size().min(available_depth);
        if fill_size < 1e-10 { return None; }

        let is_full = (fill_size - order.remaining_size()).abs() < 1e-8;
        let fee_usd = fill_price * fill_size * 0.0005; // 0.05% taker fee
        // Market order: slippage = 0 (kita ekspektasi fill di best price)
        let slippage = 0.0;

        Some(PaperFill {
            client_id: order.client_id.clone(),
            coin: order.coin.clone(),
            side: order.side,
            fill_price,
            fill_size,
            is_full_fill: is_full,
            timestamp_ms: now_ms(),
            slippage,
            fee_usd,
            is_maker: false,
        })
    }

    /// IOC — fill sekarang atau cancel, tidak masuk queue
    fn fill_ioc(order: &Order, lob: &LobState) -> Option<PaperFill> {
        match order.side {
            OrderSide::Buy => {
                let best_ask = lob.best_ask?;
                if best_ask > order.price { return None; } // tidak bisa fill
                let fill_price = best_ask;
                let fill_size = order.remaining_size().min(lob.ask_depth_5);
                if fill_size < 1e-10 { return None; }
                let fee_usd = fill_price * fill_size * 0.0005;
                Some(PaperFill {
                    client_id: order.client_id.clone(),
                    coin: order.coin.clone(),
                    side: order.side,
                    fill_price,
                    fill_size,
                    is_full_fill: (fill_size - order.remaining_size()).abs() < 1e-8,
                    timestamp_ms: now_ms(),
                    slippage: fill_price - order.price,
                    fee_usd,
                    is_maker: false,
                })
            }
            OrderSide::Sell => {
                let best_bid = lob.best_bid?;
                if best_bid < order.price { return None; }
                let fill_price = best_bid;
                let fill_size = order.remaining_size().min(lob.bid_depth_5);
                if fill_size < 1e-10 { return None; }
                let fee_usd = fill_price * fill_size * 0.0005;
                Some(PaperFill {
                    client_id: order.client_id.clone(),
                    coin: order.coin.clone(),
                    side: order.side,
                    fill_price,
                    fill_size,
                    is_full_fill: (fill_size - order.remaining_size()).abs() < 1e-8,
                    timestamp_ms: now_ms(),
                    slippage: order.price - fill_price,
                    fee_usd,
                    is_maker: false,
                })
            }
        }
    }

    /// GTC Limit — masuk queue, fill jika market menyentuh price
    fn fill_limit(order: &Order, lob: &LobState) -> Option<PaperFill> {
        match order.side {
            // Buy limit terisi jika ask price turun ke/bawah order price
            OrderSide::Buy => {
                let best_ask = lob.best_ask?;
                if best_ask > order.price { return None; } // belum saatnya
                // Fill di order price (kita post-only maker di limit)
                let fill_price = order.price;
                let fill_size = order.remaining_size().min(lob.ask_depth_5);
                if fill_size < 1e-10 { return None; }
                let fee_usd = fill_price * fill_size * 0.0002; // 0.02% maker fee
                Some(PaperFill {
                    client_id: order.client_id.clone(),
                    coin: order.coin.clone(),
                    side: order.side,
                    fill_price,
                    fill_size,
                    is_full_fill: (fill_size - order.remaining_size()).abs() < 1e-8,
                    timestamp_ms: now_ms(),
                    slippage: 0.0, // limit order = no slippage
                    fee_usd,
                    is_maker: true,
                })
            }
            // Sell limit terisi jika bid price naik ke/atas order price
            OrderSide::Sell => {
                let best_bid = lob.best_bid?;
                if best_bid < order.price { return None; }
                let fill_price = order.price;
                let fill_size = order.remaining_size().min(lob.bid_depth_5);
                if fill_size < 1e-10 { return None; }
                let fee_usd = fill_price * fill_size * 0.0002;
                Some(PaperFill {
                    client_id: order.client_id.clone(),
                    coin: order.coin.clone(),
                    side: order.side,
                    fill_price,
                    fill_size,
                    is_full_fill: (fill_size - order.remaining_size()).abs() < 1e-8,
                    timestamp_ms: now_ms(),
                    slippage: 0.0,
                    fee_usd,
                    is_maker: true,
                })
            }
        }
    }
}