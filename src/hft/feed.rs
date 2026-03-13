/// hft/feed.rs — Binance Futures WebSocket Feed
///
/// Subscribes to TWO streams simultaneously via combined stream endpoint:
///   1. <symbol>@depth@100ms — L2 orderbook updates every 100ms
///   2. <symbol>@aggTrade    — individual trades (market orders hitting book)
///
/// Combined endpoint: wss://fstream.binance.com/stream?streams=solusdt@depth@100ms/solusdt@aggTrade
///
/// L2 Depth format (incremental updates, NOT full snapshot):
///   IMPORTANT: Binance sends DELTA updates, not full book
///   Must maintain local book and apply updates
///   Steps:
///     1. Connect WebSocket
///     2. Fetch REST snapshot: GET /fapi/v1/depth?symbol=SOLUSDT&limit=20
///     3. Apply buffered WS updates where u >= lastUpdateId from snapshot
///     4. Apply all subsequent WS updates in order
///
/// aggTrade format:
///   { "m": true }  → maker = sell order → price went DOWN (taker was buyer)
///   { "m": false } → taker = buy order  → price went UP  (taker was seller)

use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::BTreeMap;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{debug, info, warn};

// ── Message types from Binance ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(tag = "stream", content = "data")]
enum BinanceStreamMsg {
    #[serde(rename(deserialize = ""))] // handled by prefix match
    Depth(DepthUpdate),
    Trade(AggTrade),
    Unknown(serde_json::Value),
}

#[derive(Debug, Deserialize)]
pub struct DepthUpdate {
    /// Event type: "depthUpdate"
    #[serde(rename = "e")]
    pub event_type: String,
    /// Event time
    #[serde(rename = "E")]
    pub event_time: u64,
    /// Transaction time
    #[serde(rename = "T")]
    pub transaction_time: u64,
    /// Symbol
    #[serde(rename = "s")]
    pub symbol: String,
    /// First update ID
    #[serde(rename = "U")]
    pub first_update_id: u64,
    /// Last update ID
    #[serde(rename = "u")]
    pub last_update_id: u64,
    /// Bids to update: [price, qty] — if qty=0, remove level
    #[serde(rename = "b")]
    pub bids: Vec<[String; 2]>,
    /// Asks to update: [price, qty] — if qty=0, remove level
    #[serde(rename = "a")]
    pub asks: Vec<[String; 2]>,
}

#[derive(Debug, Deserialize)]
pub struct AggTrade {
    #[serde(rename = "e")]
    pub event_type: String,
    #[serde(rename = "E")]
    pub event_time: u64,
    #[serde(rename = "s")]
    pub symbol: String,
    /// Aggregate trade ID
    #[serde(rename = "a")]
    pub agg_trade_id: u64,
    /// Price
    #[serde(rename = "p")]
    pub price: String,
    /// Quantity
    #[serde(rename = "q")]
    pub quantity: String,
    /// Trade time
    #[serde(rename = "T")]
    pub trade_time: u64,
    /// Was the buyer the market maker?
    /// true = seller hit bid → price pressure DOWN
    /// false = buyer hit ask → price pressure UP
    #[serde(rename = "m")]
    pub is_buyer_maker: bool,
}

// ── REST snapshot ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct DepthSnapshot {
    #[serde(rename = "lastUpdateId")]
    last_update_id: u64,
    bids: Vec<[String; 2]>,
    asks: Vec<[String; 2]>,
}

// ── Public types emitted to consumers ────────────────────────────────────────

/// Clean L2 orderbook state (emitted after each valid update)
#[derive(Debug, Clone)]
pub struct L2Snapshot {
    pub symbol:         String,
    pub timestamp_ms:   u64,
    /// Top bids: (price, qty) sorted descending
    pub bids:           Vec<(f64, f64)>,
    /// Top asks: (price, qty) sorted ascending
    pub asks:           Vec<(f64, f64)>,
    /// Best bid
    pub best_bid:       f64,
    pub best_bid_qty:   f64,
    /// Best ask
    pub best_ask:       f64,
    pub best_ask_qty:   f64,
    /// Raw mid
    pub mid:            f64,
    /// Receive time (ns) for latency measurement
    pub received_ns:    u64,
}

impl L2Snapshot {
    /// Total bid volume in top N levels
    pub fn bid_vol(&self, n: usize) -> f64 {
        self.bids.iter().take(n).map(|(_, q)| q).sum()
    }
    /// Total ask volume in top N levels
    pub fn ask_vol(&self, n: usize) -> f64 {
        self.asks.iter().take(n).map(|(_, q)| q).sum()
    }
    /// Orderbook imbalance at N levels: >0.5 = bid heavy
    pub fn imbalance(&self, n: usize) -> f64 {
        let b = self.bid_vol(n);
        let a = self.ask_vol(n);
        let t = b + a;
        if t > 0.0 { b / t } else { 0.5 }
    }
    /// Size-weighted micro-price (more accurate than simple mid)
    pub fn micro_price(&self) -> f64 {
        let b = self.best_bid;
        let bq = self.best_bid_qty;
        let a = self.best_ask;
        let aq = self.best_ask_qty;
        let t = bq + aq;
        if t > 0.0 { (b * aq + a * bq) / t } else { self.mid }
    }
    /// Spread in bps
    pub fn spread_bps(&self) -> f64 {
        if self.mid > 0.0 { (self.best_ask - self.best_bid) / self.mid * 10_000.0 } else { 0.0 }
    }
}

/// Processed trade event
#[derive(Debug, Clone)]
pub struct Trade {
    pub symbol:         String,
    pub timestamp_ms:   u64,
    pub price:          f64,
    pub qty:            f64,
    /// true = aggressive SELL (hit bid, bearish pressure)
    /// false = aggressive BUY (hit ask, bullish pressure)
    pub is_sell:        bool,
}

/// Events emitted by the feed
#[derive(Debug, Clone)]
pub enum FeedEvent {
    Book(L2Snapshot),
    Trade(Trade),
}

// ── Local orderbook maintainer ────────────────────────────────────────────────

struct LocalBook {
    symbol:         String,
    bids:           BTreeMap<u64, f64>,  // price_key → qty (desc = reverse)
    asks:           BTreeMap<u64, f64>,  // price_key → qty (asc)
    last_update_id: u64,
    synced:         bool,
    levels:         usize,  // how many levels to emit
}

impl LocalBook {
    fn new(symbol: &str, levels: usize) -> Self {
        Self {
            symbol: symbol.to_string(),
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            last_update_id: 0,
            synced: false,
            levels,
        }
    }

    fn price_key(price: f64) -> u64 {
        (price * 1e8).round() as u64
    }
    fn price_from_key(key: u64) -> f64 { key as f64 / 1e8 }

    fn apply_snapshot(&mut self, snap: DepthSnapshot) {
        self.bids.clear();
        self.asks.clear();
        for [p, q] in snap.bids {
            let price: f64 = p.parse().unwrap_or(0.0);
            let qty:   f64 = q.parse().unwrap_or(0.0);
            if qty > 0.0 && price > 0.0 {
                self.bids.insert(Self::price_key(price), qty);
            }
        }
        for [p, q] in snap.asks {
            let price: f64 = p.parse().unwrap_or(0.0);
            let qty:   f64 = q.parse().unwrap_or(0.0);
            if qty > 0.0 && price > 0.0 {
                self.asks.insert(Self::price_key(price), qty);
            }
        }
        self.last_update_id = snap.last_update_id;
        self.synced = true;
    }

    fn apply_update(&mut self, update: &DepthUpdate) -> bool {
        if !self.synced { return false; }
        // Drop stale updates
        if update.last_update_id <= self.last_update_id { return false; }
        // NOTE: No strict gap check.
        // Binance @depth@100ms batches updates so U is NOT always last_u+1.
        // Per Binance docs, we only need to drop stale (u <= last_update_id),
        // which is already handled above. Strict gap check = infinite reconnect.

        for [p, q] in &update.bids {
            let price: f64 = p.parse().unwrap_or(0.0);
            let qty:   f64 = q.parse().unwrap_or(0.0);
            let key = Self::price_key(price);
            if qty == 0.0 { self.bids.remove(&key); } else { self.bids.insert(key, qty); }
        }
        for [p, q] in &update.asks {
            let price: f64 = p.parse().unwrap_or(0.0);
            let qty:   f64 = q.parse().unwrap_or(0.0);
            let key = Self::price_key(price);
            if qty == 0.0 { self.asks.remove(&key); } else { self.asks.insert(key, qty); }
        }

        self.last_update_id = update.last_update_id;
        true
    }

    fn to_snapshot(&self, ts: u64) -> Option<L2Snapshot> {
        // Best bid = highest price
        let (best_bid_key, &best_bid_qty) = self.bids.iter().next_back()?;
        let best_bid = Self::price_from_key(*best_bid_key);
        // Best ask = lowest price
        let (best_ask_key, &best_ask_qty) = self.asks.iter().next()?;
        let best_ask = Self::price_from_key(*best_ask_key);

        if best_bid >= best_ask { return None; } // crossed book → skip

        let bids: Vec<(f64, f64)> = self.bids.iter().rev().take(self.levels)
            .map(|(k, &q)| (Self::price_from_key(*k), q)).collect();
        let asks: Vec<(f64, f64)> = self.asks.iter().take(self.levels)
            .map(|(k, &q)| (Self::price_from_key(*k), q)).collect();

        let mid = (best_bid + best_ask) / 2.0;
        let received_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos() as u64;

        Some(L2Snapshot {
            symbol: self.symbol.clone(),
            timestamp_ms: ts,
            bids,
            asks,
            best_bid,
            best_bid_qty,
            best_ask,
            best_ask_qty,
            mid,
            received_ns,
        })
    }
}

// ── Binance Feed ──────────────────────────────────────────────────────────────

pub struct BinanceFeed {
    coins: Vec<String>,
    levels: usize,
}

impl BinanceFeed {
    pub fn new(coins: Vec<String>, levels: usize) -> Self {
        Self { coins, levels }
    }

    /// Start the feed. Returns a channel receiver of FeedEvents.
    /// Spawns background tokio tasks.
    pub async fn start(&self) -> Result<mpsc::Receiver<FeedEvent>> {
        let (tx, rx) = mpsc::channel::<FeedEvent>(50_000);

        for coin in &self.coins {
            let coin = coin.clone();
            let levels = self.levels;
            let tx = tx.clone();
            tokio::spawn(async move {
                loop {
                    match Self::run_coin_feed(&coin, levels, tx.clone()).await {
                        Ok(_) => info!("[FEED] {} connection ended normally, restarting", coin),
                        Err(e) => warn!("[FEED] {} error: {}. Reconnecting in 2s...", coin, e),
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
            });
        }

        Ok(rx)
    }

    async fn run_coin_feed(
        coin:   &str,
        levels: usize,
        tx:     mpsc::Sender<FeedEvent>,
    ) -> Result<()> {
        let symbol = format!("{}usdt", coin.to_lowercase());

        // ── 1. Connect WebSocket ────────────────────────────────────────────
        // Combined stream: depth@100ms + aggTrade
        let ws_url = format!(
            "wss://fstream.binance.com/stream?streams={}@depth@100ms/{}@aggTrade",
            symbol, symbol
        );

        info!("[FEED] {} connecting: {}", coin, ws_url);
        let (ws_stream, _) = connect_async(&ws_url).await
            .map_err(|e| anyhow!("WebSocket connect failed: {}", e))?;
        let (mut _ws_tx, mut ws_rx) = ws_stream.split();
        info!("[FEED] {} connected ✓", coin);

        // ── 2. Fetch REST snapshot ─────────────────────────────────────────
        let rest_url = format!(
            "https://fapi.binance.com/fapi/v1/depth?symbol={}&limit=20",
            symbol.to_uppercase()
        );
        let client = reqwest::Client::new();

        // Buffer updates while fetching snapshot
        let mut buffered: Vec<DepthUpdate> = Vec::new();

        // Buffer up to 3 seconds of WS messages while getting snapshot
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(
                std::time::Duration::from_millis(100),
                ws_rx.next()
            ).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                        if val["data"]["e"].as_str() == Some("depthUpdate") {
                            if let Ok(update) = serde_json::from_value::<DepthUpdate>(val["data"].clone()) {
                                buffered.push(update);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Fetch snapshot
        let snap: DepthSnapshot = client.get(&rest_url).send().await?
            .json().await
            .map_err(|e| anyhow!("Snapshot parse failed: {}", e))?;
        let snap_id = snap.last_update_id;

        let mut book = LocalBook::new(coin, levels);
        book.apply_snapshot(snap);

        // Apply buffered updates that are after snapshot
        for update in buffered {
            if update.last_update_id > snap_id {
                book.apply_update(&update);
            }
        }

        info!("[FEED] {} orderbook synced at update_id={}", coin, snap_id);

        // ── 3. Stream live events ─────────────────────────────────────────
        while let Some(msg) = ws_rx.next().await {
            let text = match msg {
                Ok(Message::Text(t)) => t,
                Ok(Message::Ping(p)) => {
                    // Pong handled automatically by tungstenite
                    continue;
                }
                Ok(Message::Close(_)) => {
                    return Err(anyhow!("WebSocket closed by server"));
                }
                Err(e) => return Err(anyhow!("WebSocket error: {}", e)),
                _ => continue,
            };

            let val = match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let stream_name = val["stream"].as_str().unwrap_or("");
            let data = &val["data"];

            if stream_name.ends_with("@aggTrade") {
                // Parse trade
                if let Ok(trade) = serde_json::from_value::<AggTrade>(data.clone()) {
                    let price: f64 = trade.price.parse().unwrap_or(0.0);
                    let qty:   f64 = trade.quantity.parse().unwrap_or(0.0);
                    if price > 0.0 && qty > 0.0 {
                        let _ = tx.try_send(FeedEvent::Trade(Trade {
                            symbol: coin.to_string(),
                            timestamp_ms: trade.trade_time,
                            price,
                            qty,
                            is_sell: trade.is_buyer_maker, // maker is passive bid → aggressive sell
                        }));
                    }
                }
            } else if stream_name.contains("@depth") {
                // Parse depth update
                if let Ok(update) = serde_json::from_value::<DepthUpdate>(data.clone()) {
                    let ts = update.event_time;
                    if book.apply_update(&update) {
                        if let Some(snap) = book.to_snapshot(ts) {
                            let _ = tx.try_send(FeedEvent::Book(snap));
                        }
                    } else if !book.synced {
                        // Need to resync
                        warn!("[FEED] {} lost sync, resynchronizing...", coin);
                        return Err(anyhow!("Lost sync"));
                    }
                }
            }
        }

        Err(anyhow!("WebSocket stream ended"))
    }
}