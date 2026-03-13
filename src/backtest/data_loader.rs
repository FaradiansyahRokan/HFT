/// data_loader.rs — Hybrid data fetcher: Binance for history, HL fee model for execution
///
/// Architecture:
///   DATA SOURCE  : Binance REST API (years of history, reliable, no auth needed)
///   FEE MODEL    : HyperLiquid (maker -0.01%, taker +0.05%) — applied in backtest engine
///   EXECUTION SIM: HyperLiquid (next-bar fill, maker/taker order types)
///
/// Why Binance for data?
///   - HyperLiquid only keeps ~17 days of 5m candle history
///   - Binance has years of history for all major perp pairs
///   - SOL/USDT price on Binance tracks HL SOL closely (same underlying)
///   - Price differences are <0.1% on average — negligible for strategy validation
///
/// Binance endpoint:
///   GET https://fapi.binance.com/fapi/v1/klines
///   ?symbol=SOLUSDT&interval=5m&startTime=ms&endTime=ms&limit=1500
///
/// Chunking:
///   CHUNK_SIZE = 1500 candles (Binance max per request)
///   5m: 1500 × 5m = 7500min = ~5.2 days/chunk  → 30 days = ~6 chunks
///   1m: 1500 × 1m = 1500min = ~1.0 days/chunk  → 30 days = ~30 chunks

use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::time::Duration;

use super::candle::Candle;

/// Binance Futures (USDT-M) klines endpoint — free, no auth, years of history
const BINANCE_API: &str = "https://fapi.binance.com/fapi/v1/klines";

/// Binance max candles per request
const CHUNK_SIZE: u64 = 1500;

/// Stop after N consecutive empty chunks (gap or pre-listing)
const MAX_EMPTY_CHUNKS: u32 = 3;

/// Map HyperLiquid coin name → Binance futures symbol
/// HL uses "SOL", Binance futures uses "SOLUSDT"
fn hl_coin_to_binance_symbol(coin: &str) -> String {
    match coin.to_uppercase().as_str() {
        // Common HL perps → Binance USDT-M futures
        "BTC"   => "BTCUSDT",
        "ETH"   => "ETHUSDT",
        "SOL"   => "SOLUSDT",
        "ARB"   => "ARBUSDT",
        "OP"    => "OPUSDT",
        "AVAX"  => "AVAXUSDT",
        "MATIC" => "MATICUSDT",
        "DOGE"  => "DOGEUSDT",
        "LINK"  => "LINKUSDT",
        "INJ"   => "INJUSDT",
        "SUI"   => "SUIUSDT",
        "APT"   => "APTUSDT",
        "WIF"   => "WIFUSDT",
        "PEPE"  => "PEPEUSDT",
        "BONK"  => "BONKUSDT",
        "TIA"   => "TIAUSDT",
        "JTO"   => "JTOUSDT",
        "PYTH"  => "PYTHUSDT",
        "JUP"   => "JUPUSDT",
        "WLD"   => "WLDUSDT",
        "HYPE"  => "HYPEUSDT",
        // Default: append USDT
        other   => return format!("{}USDT", other),
    }.to_string()
}

/// Map interval string to Binance format
fn interval_to_binance(interval: &str) -> &'static str {
    match interval {
        "1m"  => "1m",
        "3m"  => "3m",
        "5m"  => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h"  => "1h",
        "4h"  => "4h",
        "1d"  => "1d",
        _     => "5m",
    }
}

/// Binance kline response — array format (not object)
/// [openTime, open, high, low, close, volume, closeTime, ...]
#[derive(Debug, Deserialize)]
struct BinanceKline(
    u64,                  // 0: open time (ms)
    String,               // 1: open
    String,               // 2: high
    String,               // 3: low
    String,               // 4: close
    String,               // 5: volume
    #[allow(dead_code)] serde_json::Value, // 6: close time
    #[allow(dead_code)] serde_json::Value, // 7: quote asset volume
    u64,                  // 8: number of trades
    #[allow(dead_code)] serde_json::Value, // 9: taker buy base
    #[allow(dead_code)] serde_json::Value, // 10: taker buy quote
    #[allow(dead_code)] serde_json::Value  // 11: ignore
);

impl BinanceKline {
    fn to_candle(&self) -> Result<Candle> {
        Ok(Candle {
            timestamp_ms: self.0,
            open:         self.1.parse()?,
            high:         self.2.parse()?,
            low:          self.3.parse()?,
            close:        self.4.parse()?,
            volume:       self.5.parse()?,
            num_trades:   self.8,
        })
    }
}

pub struct DataLoader {
    client:          reqwest::Client,
    interval_str:    String,
    interval_ms:     u64,
    candles_per_day: f64,
}

impl DataLoader {
    /// interval: "1m" | "5m" | "15m" | "1h"
    pub fn new(interval: &str) -> Self {
        let (interval_ms, candles_per_day) = match interval {
            "1m"  => (60_000_u64,    1_440.0_f64),
            "3m"  => (180_000,         480.0),
            "5m"  => (300_000,         288.0),
            "15m" => (900_000,          96.0),
            "30m" => (1_800_000,        48.0),
            "1h"  => (3_600_000,        24.0),
            "4h"  => (14_400_000,        6.0),
            _     => (300_000,         288.0),
        };
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("HTTP client"),
            interval_str: interval.to_string(),
            interval_ms,
            candles_per_day,
        }
    }

    /// Fetch `days` worth of candles for a HyperLiquid coin name.
    /// Data sourced from Binance Futures — same underlying price, years of history.
    /// HyperLiquid fee model is applied separately in the backtest engine.
    pub async fn fetch_candles(&self, coin: &str, days: u32) -> Result<Vec<Candle>> {
        let symbol = hl_coin_to_binance_symbol(coin);
        let binance_interval = interval_to_binance(&self.interval_str);

        let now_ms   = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let end_ms   = now_ms;
        let start_ms = now_ms.saturating_sub(days as u64 * 24 * 3_600_000);
        let chunk_ms = CHUNK_SIZE * self.interval_ms;

        let expected = (days as f64 * self.candles_per_day) as u64;
        let n_chunks = ((days as f64 * self.candles_per_day) / CHUNK_SIZE as f64).ceil() as u32;

        tracing::info!(
            "📥 [Binance→HL] Fetching {} {} candles for {} ({} days, ~{} candles, ~{} chunks)...",
            symbol, binance_interval, coin, days, expected, n_chunks
        );

        let mut all_candles:  Vec<Candle> = Vec::with_capacity(expected as usize);
        let mut chunk_start:  u64 = start_ms;
        let mut chunk_num:    u32 = 0;
        let mut empty_streak: u32 = 0;

        while chunk_start < end_ms {
            chunk_num += 1;
            let chunk_end = (chunk_start + chunk_ms).min(end_ms);

            // Retry 3× with exponential backoff
            let mut klines: Vec<BinanceKline> = Vec::new();
            let mut fetch_ok = false;
            for attempt in 0..3_u8 {
                match self.fetch_chunk(&symbol, binance_interval, chunk_start, chunk_end).await {
                    Ok(k)  => { klines = k; fetch_ok = true; break; }
                    Err(e) => {
                        tracing::warn!(
                            "⚠️  [{} chunk {}] attempt {}: {}",
                            coin, chunk_num, attempt + 1, e
                        );
                        tokio::time::sleep(
                            Duration::from_millis(500 * 2_u64.pow(attempt as u32))
                        ).await;
                    }
                }
            }

            if !fetch_ok {
                tracing::warn!("⚠️  chunk {} all retries failed, skipping window", chunk_num);
                chunk_start = chunk_end;
                continue;
            }

            let received = klines.len();

            if received == 0 {
                empty_streak += 1;
                tracing::debug!(
                    "[chunk {}] empty (streak {}/{})", chunk_num, empty_streak, MAX_EMPTY_CHUNKS
                );
                if empty_streak >= MAX_EMPTY_CHUNKS {
                    tracing::warn!(
                        "⚠️  {} consecutive empty chunks — {} only has {:.1} days of Binance history",
                        MAX_EMPTY_CHUNKS, symbol,
                        all_candles.len() as f64 / self.candles_per_day
                    );
                    break;
                }
                chunk_start = chunk_end;
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }

            empty_streak = 0;

            for kl in klines {
                match kl.to_candle() {
                    Ok(c)  => all_candles.push(c),
                    Err(e) => tracing::debug!("candle parse skip: {}", e),
                }
            }

            // Advance from last received candle (handles partial chunks)
            chunk_start = all_candles.last()
                .map(|c| c.timestamp_ms + self.interval_ms)
                .unwrap_or(chunk_end);

            // Binance rate limit: 1200 req/min = 1 req/50ms, be conservative
            tokio::time::sleep(Duration::from_millis(80)).await;
        }

        all_candles.sort_unstable_by_key(|c| c.timestamp_ms);
        all_candles.dedup_by_key(|c| c.timestamp_ms);

        let days_actual = all_candles.len() as f64 / self.candles_per_day;
        tracing::info!(
            "✅ {} candles fetched for {} via Binance ({:.1} days, {} chunks)",
            all_candles.len(), coin, days_actual, chunk_num
        );

        if all_candles.is_empty() {
            return Err(anyhow!(
                "No candles returned for {} (Binance symbol: {}). \
                 Check coin name or try: BTC, ETH, SOL, ARB, AVAX.",
                coin, symbol
            ));
        }

        Ok(all_candles)
    }

    async fn fetch_chunk(
        &self,
        symbol:    &str,
        interval:  &str,
        start_ms:  u64,
        end_ms:    u64,
    ) -> Result<Vec<BinanceKline>> {
        let url = format!(
            "{}?symbol={}&interval={}&startTime={}&endTime={}&limit={}",
            BINANCE_API, symbol, interval, start_ms, end_ms, CHUNK_SIZE
        );

        let resp = self.client
            .get(&url)
            .send()
            .await
            .map_err(|e| anyhow!("HTTP: {}", e))?;

        if !resp.status().is_success() {
            let s = resp.status();
            let b = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Binance API {}: {}", s, b));
        }

        resp.json::<Vec<BinanceKline>>()
            .await
            .map_err(|e| anyhow!("JSON parse: {}", e))
    }
}