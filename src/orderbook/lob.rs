//! Internal Limit Order Book (LOB)
//!
//! Menggunakan BTreeMap agar price levels selalu tersorted.
//! Bids: sorted descending (best bid = highest price)
//! Asks: sorted ascending  (best ask = lowest price)
//!
//! Setiap kali dapat snapshot dari WebSocket → apply_snapshot()
//! Data lama dibuang, diganti data baru dari exchange.

use crate::types::market_data::{OrderBookSnapshot, PriceLevel};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

// ─── Price sebagai ordered key ────────────────────────────────────────────────
// BTreeMap butuh Ord. f64 tidak implement Ord karena NaN.
// Kita wrap sebagai integer (price * 1e8) agar bisa di-sort.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PriceKey(pub i64);

impl PriceKey {
    /// Konversi f64 price → integer key (presisi 8 desimal)
    pub fn from_f64(price: f64) -> Self {
        PriceKey((price * 1e8).round() as i64)
    }

    /// Konversi balik ke f64
    pub fn to_f64(self) -> f64 {
        self.0 as f64 / 1e8
    }
}

// ─── Level Data ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct LobLevel {
    pub size: f64,
    pub num_orders: u32,
}

// ─── LOB Change (untuk tracking delta) ───────────────────────────────────────

#[derive(Debug, Clone)]
pub enum LobChange {
    /// Level baru muncul
    Added { price: f64, size: f64 },
    /// Level yang ada berubah size-nya
    Updated { price: f64, old_size: f64, new_size: f64 },
    /// Level dihapus (size jadi 0 atau hilang)
    Removed { price: f64, old_size: f64 },
}

// ─── LOB Snapshot (untuk consumer downstream) ────────────────────────────────

#[derive(Debug, Clone)]
pub struct LobState {
    pub coin: String,
    /// Best bid price
    pub best_bid: Option<f64>,
    /// Best ask price  
    pub best_ask: Option<f64>,
    pub spread: Option<f64>,
    pub mid_price: Option<f64>,
    pub micro_price: Option<f64>,
    /// Imbalance level 1: [0,1], >0.5 = bid pressure
    pub imbalance_l1: f64,
    /// Imbalance level 5
    pub imbalance_l5: f64,
    /// Imbalance level 10
    pub imbalance_l10: f64,
    /// Total bid volume top 5 levels
    pub bid_depth_5: f64,
    /// Total ask volume top 5 levels
    pub ask_depth_5: f64,
    /// Total bid volume top 10 levels
    pub bid_depth_10: f64,
    /// Total ask volume top 10 levels
    pub ask_depth_10: f64,
    /// Jumlah price levels di bid side
    pub bid_levels: usize,
    /// Jumlah price levels di ask side
    pub ask_levels: usize,
    /// Timestamp exchange (ms)
    pub exchange_ts_ms: u64,
    /// Timestamp kita terima (ns) — untuk latency tracking
    pub received_at_ns: u64,
    /// Timestamp kita proses (ns)
    pub processed_at_ns: u64,
}

impl LobState {
    /// Latency dari exchange kirim sampai kita proses (microseconds)
    pub fn processing_latency_us(&self) -> f64 {
        let exchange_ns = self.exchange_ts_ms * 1_000_000;
        if self.processed_at_ns > exchange_ns {
            (self.processed_at_ns - exchange_ns) as f64 / 1000.0
        } else {
            0.0
        }
    }
}

// ─── Limit Order Book ─────────────────────────────────────────────────────────

pub struct LimitOrderBook {
    pub coin: String,
    /// Bids: key = price (ascending BTreeMap, kita ambil dari belakang untuk best bid)
    bids: BTreeMap<PriceKey, LobLevel>,
    /// Asks: key = price (ascending BTreeMap, kita ambil dari depan untuk best ask)
    asks: BTreeMap<PriceKey, LobLevel>,
    /// Timestamp terakhir update dari exchange
    pub last_exchange_ts_ms: u64,
    /// Timestamp terakhir kita terima data
    pub last_received_at_ns: u64,
    /// Berapa kali book ini diupdate
    pub update_count: u64,
}

impl LimitOrderBook {
    pub fn new(coin: &str) -> Self {
        Self {
            coin: coin.to_string(),
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            last_exchange_ts_ms: 0,
            last_received_at_ns: 0,
            update_count: 0,
        }
    }

    // ─── Apply full snapshot dari WebSocket ──────────────────────────────────
    // HyperLiquid mengirim full snapshot setiap update (bukan delta)
    // Jadi kita replace seluruh book setiap kali

    pub fn apply_snapshot(&mut self, snapshot: &OrderBookSnapshot) -> Vec<LobChange> {
        let mut changes = Vec::new();

        // Build new bids map
        let new_bids: BTreeMap<PriceKey, LobLevel> = snapshot
            .bids
            .iter()
            .map(|l| {
                (
                    PriceKey::from_f64(l.price),
                    LobLevel { size: l.size, num_orders: l.num_orders },
                )
            })
            .collect();

        // Build new asks map
        let new_asks: BTreeMap<PriceKey, LobLevel> = snapshot
            .asks
            .iter()
            .map(|l| {
                (
                    PriceKey::from_f64(l.price),
                    LobLevel { size: l.size, num_orders: l.num_orders },
                )
            })
            .collect();

        // Compute bid changes
        Self::compute_changes(&self.bids, &new_bids, &mut changes);
        // Compute ask changes
        Self::compute_changes(&self.asks, &new_asks, &mut changes);

        // Replace
        self.bids = new_bids;
        self.asks = new_asks;
        self.last_exchange_ts_ms = snapshot.timestamp_ms;
        self.last_received_at_ns = snapshot.received_at_ns;
        self.update_count += 1;

        changes
    }

    fn compute_changes(
        old: &BTreeMap<PriceKey, LobLevel>,
        new: &BTreeMap<PriceKey, LobLevel>,
        changes: &mut Vec<LobChange>,
    ) {
        // Levels yang hilang → Removed
        for (key, old_level) in old {
            if !new.contains_key(key) {
                changes.push(LobChange::Removed {
                    price: key.to_f64(),
                    old_size: old_level.size,
                });
            }
        }

        // Levels baru atau berubah
        for (key, new_level) in new {
            match old.get(key) {
                None => changes.push(LobChange::Added {
                    price: key.to_f64(),
                    size: new_level.size,
                }),
                Some(old_level) => {
                    if (old_level.size - new_level.size).abs() > 1e-10 {
                        changes.push(LobChange::Updated {
                            price: key.to_f64(),
                            old_size: old_level.size,
                            new_size: new_level.size,
                        });
                    }
                }
            }
        }
    }

    // ─── Queries ─────────────────────────────────────────────────────────────

    pub fn best_bid(&self) -> Option<(f64, f64)> {
        self.bids.iter().next_back().map(|(k, v)| (k.to_f64(), v.size))
    }

    pub fn best_ask(&self) -> Option<(f64, f64)> {
        self.asks.iter().next().map(|(k, v)| (k.to_f64(), v.size))
    }

    pub fn spread(&self) -> Option<f64> {
        match (self.best_bid(), self.best_ask()) {
            (Some((bid, _)), Some((ask, _))) => Some(ask - bid),
            _ => None,
        }
    }

    pub fn mid_price(&self) -> Option<f64> {
        match (self.best_bid(), self.best_ask()) {
            (Some((bid, _)), Some((ask, _))) => Some((bid + ask) / 2.0),
            _ => None,
        }
    }

    /// Weighted mid price: lebih akurat dari mid_price biasa
    /// micro_price = (ask_size * bid + bid_size * ask) / (bid_size + ask_size)
    pub fn micro_price(&self) -> Option<f64> {
        let (bid_px, bid_sz) = self.best_bid()?;
        let (ask_px, ask_sz) = self.best_ask()?;
        let total = bid_sz + ask_sz;
        if total == 0.0 {
            return None;
        }
        Some((ask_sz * bid_px + bid_sz * ask_px) / total)
    }

    /// Imbalance di top N levels
    /// Return [0, 1]. 0.5 = netral, >0.5 = bid lebih besar
    pub fn imbalance(&self, levels: usize) -> f64 {
        let bid_vol: f64 = self.bids.iter().rev().take(levels).map(|(_, v)| v.size).sum();
        let ask_vol: f64 = self.asks.iter().take(levels).map(|(_, v)| v.size).sum();
        let total = bid_vol + ask_vol;
        if total == 0.0 { 0.5 } else { bid_vol / total }
    }

    /// Total volume di bid side sampai N levels
    pub fn bid_depth(&self, levels: usize) -> f64 {
        self.bids.iter().rev().take(levels).map(|(_, v)| v.size).sum()
    }

    /// Total volume di ask side sampai N levels
    pub fn ask_depth(&self, levels: usize) -> f64 {
        self.asks.iter().take(levels).map(|(_, v)| v.size).sum()
    }

    /// Top N bid levels sebagai Vec<PriceLevel>
    pub fn top_bids(&self, n: usize) -> Vec<PriceLevel> {
        self.bids
            .iter()
            .rev()
            .take(n)
            .map(|(k, v)| PriceLevel::new(k.to_f64(), v.size, v.num_orders))
            .collect()
    }

    /// Top N ask levels sebagai Vec<PriceLevel>
    pub fn top_asks(&self, n: usize) -> Vec<PriceLevel> {
        self.asks
            .iter()
            .take(n)
            .map(|(k, v)| PriceLevel::new(k.to_f64(), v.size, v.num_orders))
            .collect()
    }

    /// Ambil semua computed metrics sekaligus → LobState
    pub fn state(&self) -> LobState {
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let best_bid = self.best_bid().map(|(p, _)| p);
        let best_ask = self.best_ask().map(|(p, _)| p);

        LobState {
            coin: self.coin.clone(),
            best_bid,
            best_ask,
            spread: self.spread(),
            mid_price: self.mid_price(),
            micro_price: self.micro_price(),
            imbalance_l1: self.imbalance(1),
            imbalance_l5: self.imbalance(5),
            imbalance_l10: self.imbalance(10),
            bid_depth_5: self.bid_depth(5),
            ask_depth_5: self.ask_depth(5),
            bid_depth_10: self.bid_depth(10),
            ask_depth_10: self.ask_depth(10),
            bid_levels: self.bids.len(),
            ask_levels: self.asks.len(),
            exchange_ts_ms: self.last_exchange_ts_ms,
            received_at_ns: self.last_received_at_ns,
            processed_at_ns: now_ns,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.bids.is_empty() && self.asks.is_empty()
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::market_data::{OrderBookSnapshot, PriceLevel};

    fn make_snapshot(bids: Vec<(f64, f64)>, asks: Vec<(f64, f64)>) -> OrderBookSnapshot {
        OrderBookSnapshot {
            coin: "BTC".to_string(),
            bids: bids.into_iter().map(|(p, s)| PriceLevel::new(p, s, 1)).collect(),
            asks: asks.into_iter().map(|(p, s)| PriceLevel::new(p, s, 1)).collect(),
            timestamp_ms: 1700000000000,
            received_at_ns: 0,
        }
    }

    #[test]
    fn test_basic_lob() {
        let mut lob = LimitOrderBook::new("BTC");

        let snap = make_snapshot(
            vec![(50000.0, 2.0), (49999.0, 5.0), (49998.0, 3.0)],
            vec![(50001.0, 1.5), (50002.0, 4.0), (50003.0, 2.5)],
        );
        lob.apply_snapshot(&snap);

        assert_eq!(lob.best_bid(), Some((50000.0, 2.0)));
        assert_eq!(lob.best_ask(), Some((50001.0, 1.5)));
        assert_eq!(lob.spread(), Some(1.0));
        assert!((lob.mid_price().unwrap() - 50000.5).abs() < 0.001);

        // micro_price: bid=50000 sz=2, ask=50001 sz=1.5
        // = (1.5*50000 + 2.0*50001) / 3.5 = (75000 + 100002) / 3.5 = 50000.571...
        let micro = lob.micro_price().unwrap();
        assert!(micro > 50000.0 && micro < 50001.0);

        // imbalance: bid=2.0, ask=1.5 → 2/(2+1.5) = 0.571
        let imb = lob.imbalance(1);
        assert!((imb - 0.571).abs() < 0.01);
    }

    #[test]
    fn test_depth_calculation() {
        let mut lob = LimitOrderBook::new("BTC");

        let snap = make_snapshot(
            vec![(100.0, 1.0), (99.0, 2.0), (98.0, 3.0), (97.0, 4.0), (96.0, 5.0)],
            vec![(101.0, 1.0), (102.0, 2.0), (103.0, 3.0)],
        );
        lob.apply_snapshot(&snap);

        // bid_depth(3) = 1+2+3 = 6
        assert!((lob.bid_depth(3) - 6.0).abs() < 1e-9);
        // bid_depth(5) = 1+2+3+4+5 = 15
        assert!((lob.bid_depth(5) - 15.0).abs() < 1e-9);
        // ask_depth(2) = 1+2 = 3
        assert!((lob.ask_depth(2) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn test_delta_detection() {
        let mut lob = LimitOrderBook::new("BTC");

        // Snapshot 1
        let snap1 = make_snapshot(
            vec![(100.0, 1.0), (99.0, 2.0)],
            vec![(101.0, 1.0)],
        );
        lob.apply_snapshot(&snap1);

        // Snapshot 2: level 99 berubah size, level 98 baru, level 99 masih ada
        let snap2 = make_snapshot(
            vec![(100.0, 1.0), (99.0, 5.0), (98.0, 3.0)],
            vec![(101.0, 1.0), (102.0, 2.0)],
        );
        let changes = lob.apply_snapshot(&snap2);

        // Expect: 99.0 Updated (2→5), 98.0 Added, 102.0 Added
        let updated: Vec<_> = changes.iter()
            .filter(|c| matches!(c, LobChange::Updated { .. }))
            .collect();
        let added: Vec<_> = changes.iter()
            .filter(|c| matches!(c, LobChange::Added { .. }))
            .collect();

        assert_eq!(updated.len(), 1);
        assert_eq!(added.len(), 2);
    }

    #[test]
    fn test_price_key_ordering() {
        let k1 = PriceKey::from_f64(50000.0);
        let k2 = PriceKey::from_f64(50001.0);
        let k3 = PriceKey::from_f64(49999.5);
        assert!(k1 < k2);
        assert!(k3 < k1);

        // Round-trip precision
        let k = PriceKey::from_f64(12345.678901);
        assert!((k.to_f64() - 12345.678901).abs() < 1e-6);
    }
}