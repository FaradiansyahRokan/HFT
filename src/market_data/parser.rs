use crate::types::market_data::*;
use anyhow::{anyhow, Result};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

// ─── Parser ───────────────────────────────────────────────────────────────────

pub struct HyperLiquidParser;

impl HyperLiquidParser {
    /// Parse raw WebSocket text message → zero or more MarketEvents
    /// Returns Vec because a single "trades" message can contain multiple trades.
    pub fn parse(raw: &str) -> Result<Vec<MarketEvent>> {
        // Handle heartbeat/pong
        if raw.trim() == r#"{"channel":"pong"}"# || raw.contains("\"pong\"") {
            return Ok(vec![MarketEvent::Heartbeat]);
        }

        let msg: HlWsMessage = serde_json::from_str(raw)
            .map_err(|e| anyhow!("JSON parse error: {e} | raw: {raw:.100}"))?;

        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        match msg.channel.as_str() {
            "l2Book" => {
                let book = Self::parse_l2book(msg.data, now_ns)?;
                Ok(vec![MarketEvent::OrderBook(book)])
            }
            "trades" => {
                // trades channel sends array — emit ALL of them, not just the last.
                // VolumeDeltaTracker and TradeIntensityTracker need every trade.
                let trades = Self::parse_trades(msg.data)?;
                Ok(trades.into_iter().map(MarketEvent::Trade).collect())
            }
            "allMids" => {
                let mids = Self::parse_all_mids(msg.data)?;
                Ok(vec![MarketEvent::AllMids(mids)])
            }
            "subscriptionResponse" | "error" => {
                warn!("WS meta message: {}", raw.chars().take(200).collect::<String>());
                Ok(vec![])
            }
            other => {
                warn!("Unknown channel: {other}");
                Ok(vec![])
            }
        }
    }

    // ─── L2 Order Book ────────────────────────────────────────────────────────

    fn parse_l2book(data: serde_json::Value, now_ns: u64) -> Result<OrderBookSnapshot> {
        let book_data: HlL2BookData = serde_json::from_value(data)
            .map_err(|e| anyhow!("L2Book parse: {e}"))?;

        if book_data.levels.len() < 2 {
            return Err(anyhow!("L2Book: expected 2 level arrays, got {}", book_data.levels.len()));
        }

        let bids = Self::parse_levels(&book_data.levels[0]);
        let asks = Self::parse_levels(&book_data.levels[1]);

        Ok(OrderBookSnapshot {
            coin: book_data.coin,
            bids,
            asks,
            timestamp_ms: book_data.time,
            received_at_ns: now_ns,
        })
    }

    fn parse_levels(raw_levels: &[HlPriceLevel]) -> Vec<PriceLevel> {
        raw_levels
            .iter()
            .filter_map(|l| {
                let price = l.px.parse::<f64>().ok()?;
                let size = l.sz.parse::<f64>().ok()?;
                Some(PriceLevel::new(price, size, l.n))
            })
            .collect()
    }

    // ─── Trades ───────────────────────────────────────────────────────────────

    fn parse_trades(data: serde_json::Value) -> Result<Vec<Trade>> {
        let raw_trades: Vec<HlTradeData> = serde_json::from_value(data)
            .map_err(|e| anyhow!("Trades parse: {e}"))?;

        let trades = raw_trades
            .into_iter()
            .filter_map(|t| {
                let price = t.px.parse::<f64>().ok()?;
                let size = t.sz.parse::<f64>().ok()?;
                Some(Trade {
                    coin: t.coin,
                    side: Side::from_hl(&t.side),
                    price,
                    size,
                    timestamp_ms: t.time,
                    hash: t.hash,
                })
            })
            .collect();

        Ok(trades)
    }

    // ─── All Mids ─────────────────────────────────────────────────────────────

    fn parse_all_mids(data: serde_json::Value) -> Result<AllMids> {
        // allMids data format: { "mids": { "BTC": "50000.5", "ETH": "3000.0", ... } }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let raw_map = data
            .get("mids")
            .and_then(|m| m.as_object())
            .ok_or_else(|| anyhow!("allMids: missing 'mids' object"))?;

        let mids = raw_map
            .iter()
            .filter_map(|(coin, val)| {
                let price = val.as_str()?.parse::<f64>().ok()?;
                Some((coin.clone(), price))
            })
            .collect();

        Ok(AllMids { mids, timestamp_ms: now_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_l2book() {
        let raw = r#"{
            "channel": "l2Book",
            "data": {
                "coin": "BTC",
                "levels": [
                    [{"px":"50000.0","sz":"0.5","n":3},{"px":"49999.0","sz":"1.2","n":5}],
                    [{"px":"50001.0","sz":"0.3","n":2},{"px":"50002.0","sz":"0.8","n":4}]
                ],
                "time": 1700000000000
            }
        }"#;

        let mut events = HyperLiquidParser::parse(raw).unwrap();
        assert_eq!(events.len(), 1);
        if let MarketEvent::OrderBook(ob) = events.remove(0) {
            assert_eq!(ob.coin, "BTC");
            assert_eq!(ob.bids.len(), 2);
            assert_eq!(ob.asks.len(), 2);
            assert_eq!(ob.best_bid(), Some(50000.0));
            assert_eq!(ob.best_ask(), Some(50001.0));
            assert_eq!(ob.spread(), Some(1.0));
            let mid = ob.mid_price().unwrap();
            assert!((mid - 50000.5).abs() < 0.001);
        } else {
            panic!("Expected OrderBook event");
        }
    }

    #[test]
    fn test_parse_trade() {
        let raw = r#"{
            "channel": "trades",
            "data": [
                {"coin":"ETH","side":"B","px":"3000.5","sz":"2.0","time":1700000000001,"hash":"0xabc"}
            ]
        }"#;

        let mut events = HyperLiquidParser::parse(raw).unwrap();
        assert_eq!(events.len(), 1);
        if let MarketEvent::Trade(t) = events.remove(0) {
            assert_eq!(t.coin, "ETH");
            assert_eq!(t.side, Side::Buy);
            assert_eq!(t.price, 3000.5);
        } else {
            panic!("Expected Trade event");
        }
    }

    #[test]
    fn test_parse_trade_batch() {
        // Multiple trades in one message — all should be emitted
        let raw = r#"{
            "channel": "trades",
            "data": [
                {"coin":"BTC","side":"B","px":"50000.0","sz":"0.1","time":1700000000001,"hash":"0x1"},
                {"coin":"BTC","side":"A","px":"50001.0","sz":"0.2","time":1700000000002,"hash":"0x2"},
                {"coin":"BTC","side":"B","px":"50000.5","sz":"0.3","time":1700000000003,"hash":"0x3"}
            ]
        }"#;

        let events = HyperLiquidParser::parse(raw).unwrap();
        assert_eq!(events.len(), 3, "All 3 trades must be emitted");
        assert!(events.iter().all(|e| matches!(e, MarketEvent::Trade(_))));
    }

    #[test]
    fn test_heartbeat() {
        let raw = r#"{"channel":"pong"}"#;
        let events = HyperLiquidParser::parse(raw).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], MarketEvent::Heartbeat));
    }

    #[test]
    fn test_imbalance() {
        let ob = OrderBookSnapshot {
            coin: "BTC".to_string(),
            bids: vec![PriceLevel::new(50000.0, 3.0, 1)],
            asks: vec![PriceLevel::new(50001.0, 1.0, 1)],
            timestamp_ms: 0,
            received_at_ns: 0,
        };
        // bids=3, asks=1, imbalance = 3/4 = 0.75 (strong buy pressure)
        let imb = ob.imbalance(1);
        assert!((imb - 0.75).abs() < 0.001);
    }
}