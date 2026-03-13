mod config;
mod execution;
mod indicators;
mod market_data;
mod orderbook;
mod paper_trading;
mod risk;
mod types;

use config::{DEFAULT_COINS, SUMMARY_INTERVAL_SECS};
use market_data::stream_manager::{spawn_data_pipeline, StreamManager};
use paper_trading::{ImbalanceStrategyParams, PaperTrader};
use risk::{RiskEngine, RiskLimits};
use types::market_data::{MarketEvent, Side};
use std::sync::Arc;
use tokio::sync::mpsc::Receiver;
use tokio::time::{self, Duration};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info"))
        )
        .with_target(false)
        .compact()
        .init();

    info!("╔═══════════════════════════════════════════════════════╗");
    info!("║   HFT HyperLiquid — PAPER TRADING                    ║");
    info!("║   Strategy: Imbalance Momentum                        ║");
    info!("║   Capital:  $1,000 (virtual)                          ║");
    info!("╚═══════════════════════════════════════════════════════╝");

    // ── Risk engine ────────────────────────────────────────────────────────────
    let mut risk_limits = RiskLimits::conservative();
    risk_limits.max_order_size    = 0.005;
    risk_limits.max_position_size = 0.02;
    risk_limits.max_spread_bps    = 10.0;
    let risk_engine = Arc::new(RiskEngine::new(risk_limits));

    // ── Strategy params ────────────────────────────────────────────────────────
    let strategy_params = ImbalanceStrategyParams {
        order_size:              0.001,
        profit_target_bps:       3.0,
        stop_loss_bps:           5.0,
        max_hold_ms:             30_000,
        min_trade_interval_ms:   3_000,
        ..Default::default()
    };

    // ── Paper trader ───────────────────────────────────────────────────────────
    let trader = Arc::new(PaperTrader::new(1_000.0, Arc::clone(&risk_engine), strategy_params));

    // ── Market data ────────────────────────────────────────────────────────────
    let (manager, mut event_rx): (Arc<StreamManager>, Receiver<MarketEvent>) =
        spawn_data_pipeline(DEFAULT_COINS);

    // Market summary tiap 5 detik
    let mgr_clone = Arc::clone(&manager);
    tokio::spawn(async move {
        let mut interval = time::interval(Duration::from_secs(SUMMARY_INTERVAL_SECS));
        loop {
            interval.tick().await;
            mgr_clone.print_summary();
        }
    });

    info!("📡 Connecting to HyperLiquid...");
    info!("📊 Coins: {:?}", DEFAULT_COINS);
    info!("⏳ Warming up indicators (10s)...");

    let warmup_until    = std::time::Instant::now() + Duration::from_secs(10);
    let mut strategy_active  = false;
    let mut last_status = std::time::Instant::now();
    let mut trade_count = 0u64;

    while let Some(event) = event_rx.recv().await {
        match &event {

            MarketEvent::OrderBook(snap) => {
                // Warmup selesai?
                if !strategy_active && std::time::Instant::now() >= warmup_until {
                    strategy_active = true;
                    info!("🔥 Warmup done! Strategy ACTIVE — tracking {:?}", DEFAULT_COINS);
                }

                if strategy_active {
                    let coin = &snap.coin;
                    if let (Some(features), Some(lob)) = (
                        manager.get_features(coin),
                        manager.get_lob_state(coin),
                    ) {
                        trader.on_market_update(coin, &features, &lob);
                    }
                }

                // Account status tiap 15 detik — di main loop supaya tidak interleave
                if last_status.elapsed() >= Duration::from_secs(15) {
                    last_status = std::time::Instant::now();
                    info!("─────────────────────────────────────────────────────");
                    trader.print_status();
                    info!("─────────────────────────────────────────────────────");
                }
            }

            MarketEvent::Trade(t) => {
                trade_count += 1;
                trader.account.update_mark_price(&t.coin, t.price);
                if trade_count % 100 == 0 {
                    let side = match t.side { Side::Buy => "BUY", Side::Sell => "SELL" };
                    info!("[TR #{trade_count}] {} {} @ {:.4} sz={:.4}",
                        t.coin, side, t.price, t.size);
                }
            }

            MarketEvent::AllMids(_) => {}
            MarketEvent::Heartbeat  => {}
            MarketEvent::Connected { coin }            => info!("✅ Connected: {}", coin),
            MarketEvent::Disconnected { coin, reason } => warn!("❌ Disconnected: {} — {}", coin, reason),
        }
    }

    Ok(())
}