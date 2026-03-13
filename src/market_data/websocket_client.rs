use crate::market_data::parser::HyperLiquidParser;
use crate::types::market_data::MarketEvent;
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::{self, Duration, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{debug, error, info, warn};
use url::Url;

// ─── Constants ────────────────────────────────────────────────────────────────

const HL_WS_URL: &str = "wss://api.hyperliquid.xyz/ws";
const PING_INTERVAL_SECS: u64 = 20;
const RECONNECT_BASE_MS: u64 = 500;
const RECONNECT_MAX_MS: u64 = 30_000;
const CHANNEL_BUFFER: usize = 65_536;

// ─── Subscription Config ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum Subscription {
    L2Book { coin: String },
    Trades { coin: String },
    AllMids,
}

impl Subscription {
    pub fn to_ws_message(&self) -> serde_json::Value {
        match self {
            Subscription::L2Book { coin } => json!({
                "method": "subscribe",
                "subscription": { "type": "l2Book", "coin": coin }
            }),
            Subscription::Trades { coin } => json!({
                "method": "subscribe",
                "subscription": { "type": "trades", "coin": coin }
            }),
            Subscription::AllMids => json!({
                "method": "subscribe",
                "subscription": { "type": "allMids" }
            }),
        }
    }
}

// ─── WebSocket Client ─────────────────────────────────────────────────────────

pub struct HyperLiquidWsClient {
    subscriptions: Vec<Subscription>,
    event_tx: mpsc::Sender<MarketEvent>,
}

impl HyperLiquidWsClient {
    /// Create client. Returns (client, event_receiver)
    pub fn new(subscriptions: Vec<Subscription>) -> (Self, mpsc::Receiver<MarketEvent>) {
        let (tx, rx) = mpsc::channel(CHANNEL_BUFFER);
        (Self { subscriptions, event_tx: tx }, rx)
    }

    /// Start the client — this runs forever with auto-reconnect
    pub async fn run(self) {
        let mut backoff_ms = RECONNECT_BASE_MS;
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            info!("WS connect attempt #{attempt}");

            match self.connect_and_run().await {
                Ok(_) => {
                    info!("WS disconnected cleanly, reconnecting...");
                    backoff_ms = RECONNECT_BASE_MS;
                }
                Err(e) => {
                    error!("WS error: {e:#}");
                    warn!("Reconnecting in {backoff_ms}ms...");
                    time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(RECONNECT_MAX_MS);
                }
            }
        }
    }

    async fn connect_and_run(&self) -> Result<()> {
        let url = Url::parse(HL_WS_URL)?;
        let (ws_stream, _) = connect_async(url).await?;
        info!("✅ Connected to HyperLiquid WebSocket");

        let (mut write, mut read) = ws_stream.split();

        // Subscribe to all channels
        for sub in &self.subscriptions {
            let msg = sub.to_ws_message().to_string();
            debug!("Subscribing: {msg}");
            write.send(Message::Text(msg)).await?;
        }

        let mut ping_interval = time::interval(Duration::from_secs(PING_INTERVAL_SECS));
        let mut last_msg_at = Instant::now();
        let stale_timeout = Duration::from_secs(60);

        loop {
            tokio::select! {
                // Incoming message from exchange
                msg = read.next() => {
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            last_msg_at = Instant::now();
                            self.handle_message(&text).await;
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            write.send(Message::Pong(payload)).await?;
                        }
                        Some(Ok(Message::Close(frame))) => {
                            warn!("WS closed by server: {frame:?}");
                            return Ok(());
                        }
                        Some(Err(e)) => {
                            return Err(e.into());
                        }
                        None => {
                            warn!("WS stream ended");
                            return Ok(());
                        }
                        _ => {}
                    }
                }

                // Send ping to keep connection alive
                _ = ping_interval.tick() => {
                    // Check for stale connection
                    if last_msg_at.elapsed() > stale_timeout {
                        warn!("Connection stale (no data for {}s), reconnecting", stale_timeout.as_secs());
                        return Ok(());
                    }

                    let ping = json!({"method": "ping"}).to_string();
                    if write.send(Message::Text(ping)).await.is_err() {
                        return Ok(());
                    }
                    debug!("Ping sent");
                }
            }
        }
    }

    async fn handle_message(&self, raw: &str) {
        match HyperLiquidParser::parse(raw) {
            Ok(events) => {
                for event in events {
                    if let Err(e) = self.event_tx.try_send(event) {
                        warn!("Event channel full, dropping: {e}");
                    }
                }
            }
            Err(e) => {
                warn!("Parse error: {e} | raw: {}", &raw[..raw.len().min(200)]);
            }
        }
    }
}