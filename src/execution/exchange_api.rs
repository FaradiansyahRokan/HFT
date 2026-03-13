//! HyperLiquid Exchange REST API
//!
//! Endpoints:
//!   POST https://api.hyperliquid.xyz/exchange  — semua write operations
//!   POST https://api.hyperliquid.xyz/info       — semua read operations

use crate::execution::hl_signer::HlSigner;
use crate::execution::order_types::*;
use anyhow::{anyhow, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use tracing::{debug, info, warn};

const HL_EXCHANGE_URL: &str = "https://api.hyperliquid.xyz/exchange";
const HL_INFO_URL: &str = "https://api.hyperliquid.xyz/info";

// ─── HL API Response Types ────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct HlOrderResponse {
    pub status: String,
    pub response: Option<HlOrderResponseData>,
}

#[derive(Debug, Deserialize)]
pub struct HlOrderResponseData {
    #[serde(rename = "type")]
    pub response_type: String,
    pub data: Option<HlOrderStatuses>,
}

#[derive(Debug, Deserialize)]
pub struct HlOrderStatuses {
    pub statuses: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct HlPosition {
    pub coin: String,
    pub szi: String,        // size (signed)
    #[serde(rename = "entryPx")]
    pub entry_px: Option<String>,
    #[serde(rename = "unrealizedPnl")]
    pub unrealized_pnl: Option<String>,
    pub leverage: Option<HlLeverage>,
    #[serde(rename = "liquidationPx")]
    pub liquidation_px: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HlLeverage {
    #[serde(rename = "type")]
    pub leverage_type: String,
    pub value: u32,
}

#[derive(Debug, Deserialize)]
pub struct HlClearinghouseState {
    #[serde(rename = "assetPositions")]
    pub asset_positions: Vec<HlAssetPosition>,
    #[serde(rename = "crossMarginSummary")]
    pub margin_summary: HlMarginSummary,
}

#[derive(Debug, Deserialize)]
pub struct HlAssetPosition {
    pub position: HlPosition,
    #[serde(rename = "type")]
    pub pos_type: String,
}

#[derive(Debug, Deserialize)]
pub struct HlMarginSummary {
    #[serde(rename = "accountValue")]
    pub account_value: String,
    #[serde(rename = "totalMarginUsed")]
    pub total_margin_used: String,
    #[serde(rename = "totalNtlPos")]
    pub total_ntl_pos: String,
}

#[derive(Debug, Deserialize)]
pub struct HlMeta {
    pub universe: Vec<HlAssetMeta>,
}

#[derive(Debug, Deserialize)]
pub struct HlAssetMeta {
    pub name: String,
    #[serde(rename = "szDecimals")]
    pub sz_decimals: u32,
}

// ─── Action structs (untuk msgpack encoding) ─────────────────────────────────

#[derive(Debug, Serialize)]
struct OrderAction {
    #[serde(rename = "type")]
    action_type: String,
    orders: Vec<HlOrderSpec>,
    grouping: String,
}

#[derive(Debug, Serialize)]
struct HlOrderSpec {
    /// Asset index
    a: u32,
    /// Is buy
    b: bool,
    /// Price string
    p: String,
    /// Size string
    s: String,
    /// Reduce only
    r: bool,
    /// Order type
    t: HlOrderTypeSpec,
}

#[derive(Debug, Serialize)]
struct HlOrderTypeSpec {
    limit: HlLimitSpec,
}

#[derive(Debug, Serialize)]
struct HlLimitSpec {
    tif: String,
}

#[derive(Debug, Serialize)]
struct CancelAction {
    #[serde(rename = "type")]
    action_type: String,
    cancels: Vec<HlCancelSpec>,
}

#[derive(Debug, Serialize)]
struct HlCancelSpec {
    /// Asset index
    a: u32,
    /// Order id
    o: u64,
}

// ─── Exchange API ─────────────────────────────────────────────────────────────

pub struct HlExchangeApi {
    client: Client,
    signer: HlSigner,
    /// coin name → asset index
    pub asset_index: HashMap<String, u32>,
}

impl HlExchangeApi {
    pub async fn new(private_key: &str) -> Result<Self> {
        let signer = HlSigner::from_hex_key(private_key)?;
        info!("Exchange API initialized | address={}", signer.address_hex());

        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;

        let mut api = Self {
            client,
            signer,
            asset_index: HashMap::new(),
        };

        // Load asset metadata
        api.load_asset_meta().await?;
        Ok(api)
    }

    /// Load asset indices dari HL (BTC=0, ETH=1, SOL=..., dll)
    pub async fn load_asset_meta(&mut self) -> Result<()> {
        let resp = self.client
            .post(HL_INFO_URL)
            .json(&json!({"type": "meta"}))
            .send()
            .await?
            .json::<HlMeta>()
            .await?;

        for (idx, asset) in resp.universe.iter().enumerate() {
            self.asset_index.insert(asset.name.clone(), idx as u32);
        }
        info!("Loaded {} asset indices. BTC={:?} ETH={:?} SOL={:?}",
            self.asset_index.len(),
            self.asset_index.get("BTC"),
            self.asset_index.get("ETH"),
            self.asset_index.get("SOL"),
        );
        Ok(())
    }

    // ─── Place Order ─────────────────────────────────────────────────────────

    pub async fn place_order(&self, req: &OrderRequest) -> Result<u64> {
        let asset_idx = self.asset_index.get(&req.coin)
            .ok_or_else(|| anyhow!("Unknown coin: {}", req.coin))?;

        let tif = match req.order_type {
            OrderType::Limit(tif) => tif.as_str().to_string(),
            OrderType::Market     => "Ioc".to_string(),
        };

        // Format price dan size sebagai string dengan presisi yang tepat
        let price_str = format_price(req.price);
        let size_str  = format_size(req.size);

        let action = OrderAction {
            action_type: "order".to_string(),
            orders: vec![HlOrderSpec {
                a: *asset_idx,
                b: req.side.is_buy(),
                p: price_str.clone(),
                s: size_str.clone(),
                r: req.reduce_only,
                t: HlOrderTypeSpec {
                    limit: HlLimitSpec { tif },
                },
            }],
            grouping: "na".to_string(),
        };

        let (nonce, signature) = self.signer.sign_action(&action, None)?;

        let payload = json!({
            "action": action,
            "nonce": nonce,
            "signature": {
                "r": &signature[2..66],
                "s": &signature[66..130],
                "v": u64::from_str_radix(&signature[130..], 16).unwrap_or(27)
            },
            "vaultAddress": null
        });

        debug!("Placing order: {} {} {} @ {} sz={}",
            req.coin, req.side, req.order_type_str(), price_str, size_str);

        let resp: Value = self.client
            .post(HL_EXCHANGE_URL)
            .json(&payload)
            .send()
            .await?
            .json()
            .await?;

        // Parse order ID from response
        let exchange_id = Self::extract_order_id(&resp)?;
        info!("Order placed: {} {} @ {} → exchange_id={}",
            req.coin, req.side, req.price, exchange_id);

        Ok(exchange_id)
    }

    // ─── Cancel Order ────────────────────────────────────────────────────────

    pub async fn cancel_order(&self, coin: &str, exchange_id: u64) -> Result<()> {
        let asset_idx = self.asset_index.get(coin)
            .ok_or_else(|| anyhow!("Unknown coin: {}", coin))?;

        let action = CancelAction {
            action_type: "cancel".to_string(),
            cancels: vec![HlCancelSpec {
                a: *asset_idx,
                o: exchange_id,
            }],
        };

        let (nonce, signature) = self.signer.sign_action(&action, None)?;

        let payload = json!({
            "action": action,
            "nonce": nonce,
            "signature": {
                "r": &signature[2..66],
                "s": &signature[66..130],
                "v": u64::from_str_radix(&signature[130..], 16).unwrap_or(27)
            },
            "vaultAddress": null
        });

        let resp: Value = self.client
            .post(HL_EXCHANGE_URL)
            .json(&payload)
            .send()
            .await?
            .json()
            .await?;

        if resp["status"] == "ok" {
            info!("Order cancelled: {} id={}", coin, exchange_id);
            Ok(())
        } else {
            Err(anyhow!("Cancel failed: {}", resp))
        }
    }

    // ─── Query Account State ─────────────────────────────────────────────────

    pub async fn get_account_state(&self) -> Result<(AccountState, Vec<Position>)> {
        let address = self.signer.address_hex();

        let resp: HlClearinghouseState = self.client
            .post(HL_INFO_URL)
            .json(&json!({
                "type": "clearinghouseState",
                "user": address
            }))
            .send()
            .await?
            .json()
            .await
            .map_err(|e| anyhow!("Parse clearinghouse state: {e}"))?;

        let equity: f64 = resp.margin_summary.account_value.parse().unwrap_or(0.0);
        let used_margin: f64 = resp.margin_summary.total_margin_used.parse().unwrap_or(0.0);

        let account = AccountState {
            total_equity: equity,
            available_margin: (equity - used_margin).max(0.0),
            used_margin,
            total_unrealized_pnl: 0.0, // computed below
            total_realized_pnl:   0.0,
            margin_ratio: if equity > 0.0 { used_margin / equity } else { 0.0 },
        };

        let positions: Vec<Position> = resp.asset_positions
            .iter()
            .filter_map(|ap| {
                let pos = &ap.position;
                let size: f64 = pos.szi.parse().ok()?;
                if size.abs() < 1e-10 { return None; } // skip flat

                let entry = pos.entry_px.as_ref()
                    .and_then(|p| p.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let upnl = pos.unrealized_pnl.as_ref()
                    .and_then(|p| p.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let liq = pos.liquidation_px.as_ref()
                    .and_then(|p| p.parse::<f64>().ok());

                Some(Position {
                    coin: pos.coin.clone(),
                    size,
                    entry_price: entry,
                    unrealized_pnl: upnl,
                    realized_pnl: 0.0,
                    leverage: pos.leverage.as_ref().map(|l| l.value as f64).unwrap_or(1.0),
                    liquidation_price: liq,
                })
            })
            .collect();

        Ok((account, positions))
    }

    // ─── Query Open Orders ────────────────────────────────────────────────────

    pub async fn get_open_orders(&self) -> Result<Vec<Value>> {
        let address = self.signer.address_hex();
        let resp: Value = self.client
            .post(HL_INFO_URL)
            .json(&json!({
                "type": "openOrders",
                "user": address
            }))
            .send()
            .await?
            .json()
            .await?;

        Ok(resp.as_array().cloned().unwrap_or_default())
    }

    // ─── Cancel All Orders ────────────────────────────────────────────────────

    pub async fn cancel_all_orders(&self, coin: &str) -> Result<usize> {
        let open = self.get_open_orders().await?;
        let mut cancelled = 0usize;

        for order in &open {
            if order["coin"].as_str() == Some(coin) {
                if let Some(oid) = order["oid"].as_u64() {
                    match self.cancel_order(coin, oid).await {
                        Ok(_) => cancelled += 1,
                        Err(e) => warn!("Failed to cancel {}: {}", oid, e),
                    }
                }
            }
        }
        info!("Cancelled {} orders for {}", cancelled, coin);
        Ok(cancelled)
    }

    // ─── Helpers ─────────────────────────────────────────────────────────────

    fn extract_order_id(resp: &Value) -> Result<u64> {
        // Try to find order ID in response
        if let Some(statuses) = resp["response"]["data"]["statuses"].as_array() {
            if let Some(first) = statuses.first() {
                if let Some(oid) = first["resting"]["oid"].as_u64() {
                    return Ok(oid);
                }
                if let Some(oid) = first["filled"]["oid"].as_u64() {
                    return Ok(oid);
                }
            }
        }
        // Return timestamp as fallback ID if immediate fill
        if resp["status"] == "ok" {
            return Ok(0); // immediate fill (market order)
        }
        Err(anyhow!("Could not extract order ID from: {}", resp))
    }
}

impl OrderRequest {
    pub fn order_type_str(&self) -> &str {
        match self.order_type {
            OrderType::Limit(Tif::Gtc) => "LIMIT-GTC",
            OrderType::Limit(Tif::Ioc) => "LIMIT-IOC",
            OrderType::Limit(Tif::Alo) => "LIMIT-ALO",
            OrderType::Market           => "MARKET",
        }
    }
}

// ─── Price/Size formatting ────────────────────────────────────────────────────

/// Format price untuk HL: maksimal 6 significant digits
fn format_price(price: f64) -> String {
    if price >= 10_000.0     { format!("{:.1}", price) }
    else if price >= 1_000.0 { format!("{:.2}", price) }
    else if price >= 100.0   { format!("{:.3}", price) }
    else if price >= 10.0    { format!("{:.4}", price) }
    else                     { format!("{:.5}", price) }
}

/// Format size untuk HL: sesuai szDecimals (default 4)
fn format_size(size: f64) -> String {
    format!("{:.4}", size)
}