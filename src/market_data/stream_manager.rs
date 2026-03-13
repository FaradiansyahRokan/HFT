use crate::indicators::engine::IndicatorEngine;
use crate::indicators::feature_snapshot::FeatureSnapshot;
use crate::market_data::websocket_client::{HyperLiquidWsClient, Subscription};
use crate::orderbook::registry::LobRegistry;
use crate::types::market_data::*;
use dashmap::DashMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, info};

pub struct StreamManager {
    pub lob: Arc<LobRegistry>,
    /// Per-coin indicator engines (mutable, wrapped in DashMap)
    indicators: Arc<DashMap<String, IndicatorEngine>>,
    /// Latest feature snapshot per coin
    pub latest_features: Arc<DashMap<String, FeatureSnapshot>>,
    pub last_trades: Arc<DashMap<String, Trade>>,
    pub event_tx: mpsc::Sender<MarketEvent>,
}

impl StreamManager {
    pub fn new(event_tx: mpsc::Sender<MarketEvent>) -> Self {
        Self {
            lob:              Arc::new(LobRegistry::new()),
            indicators:       Arc::new(DashMap::new()),
            latest_features:  Arc::new(DashMap::new()),
            last_trades:      Arc::new(DashMap::new()),
            event_tx,
        }
    }

    pub async fn process_event(&self, event: MarketEvent) {
        match &event {
            MarketEvent::OrderBook(snapshot) => {
                let (lob_state, _changes) = self.lob.process_snapshot(snapshot);

                // Compute all microstructure features
                let mut engine = self.indicators
                    .entry(snapshot.coin.clone())
                    .or_insert_with(|| {
                        info!("IndicatorEngine created for {}", snapshot.coin);
                        IndicatorEngine::new(&snapshot.coin)
                    });

                let features = engine.on_orderbook(&lob_state);

                debug!(
                    "[FEAT {}] imb_l5={:.3} vel5={:.5} delta_5s={:.3} tps={:.2}",
                    features.coin,
                    features.imb_l5,
                    features.velocity_5,
                    features.vol_delta_5s,
                    features.trades_per_second_5s,
                );

                self.latest_features.insert(snapshot.coin.clone(), features);
            }

            MarketEvent::Trade(t) => {
                // Feed trade into indicator engine for this coin
                if let Some(mut engine) = self.indicators.get_mut(&t.coin) {
                    engine.on_trade(t);
                }
                self.last_trades.insert(t.coin.clone(), t.clone());
            }

            MarketEvent::AllMids(_) | MarketEvent::Heartbeat => {}
            _ => {}
        }

        let _ = self.event_tx.try_send(event);
    }

    pub fn get_features(&self, coin: &str) -> Option<FeatureSnapshot> {
        self.latest_features.get(coin).map(|f| f.clone())
    }

    pub fn get_lob_state(&self, coin: &str) -> Option<crate::orderbook::lob::LobState> {
        self.lob.get_state(coin)
    }

    pub fn print_summary(&self) {
        let mut coins: Vec<String> = self.latest_features
            .iter().map(|e| e.key().clone()).collect();
        if coins.is_empty() {
            info!("  [Warming up...]");
            return;
        }
        coins.sort();

        info!("═══════════════════════════════════════════════════════════════════");
        info!("  FEATURE SUMMARY — {} coins", coins.len());
        info!("───────────────────────────────────────────────────────────────────");
        for coin in &coins {
            if let Some(f) = self.latest_features.get(coin) {
                info!(
                    "  {:>6} | bid={:>12.4} ask={:>12.4} spread={:>7.4}bps | \
                     imb_l5={:.3} Δ={:+.3} z={:+.2} | \
                     vel5={:+.4} accel={:+.5} | \
                     Δvol5s={:+.3} buy%={:.2} tps={:.1}",
                    coin,
                    f.best_bid, f.best_ask, f.spread_bps,
                    f.imb_l5, f.imb_l5_delta, f.imb_l5_zscore,
                    f.velocity_5, f.acceleration,
                    f.vol_delta_5s, f.buy_ratio_5s, f.trades_per_second_5s,
                );
            }
        }
        info!("═══════════════════════════════════════════════════════════════════");
    }

    pub fn print_full_features(&self, coin: &str) {
        if let Some(f) = self.latest_features.get(coin) {
            f.print_summary();
        }
    }

    pub fn print_lob_detail(&self) {
        self.lob.print_detailed_state();
    }
}

pub fn build_subscriptions(coins: &[&str], include_all_mids: bool) -> Vec<Subscription> {
    let mut subs = Vec::new();
    for &coin in coins {
        subs.push(Subscription::L2Book { coin: coin.to_string() });
        subs.push(Subscription::Trades { coin: coin.to_string() });
    }
    if include_all_mids {
        subs.push(Subscription::AllMids);
    }
    info!("Subscriptions: {} channels for {} coins", subs.len(), coins.len());
    subs
}

pub fn spawn_data_pipeline(
    coins: &[&str],
) -> (Arc<StreamManager>, mpsc::Receiver<MarketEvent>) {
    let (out_tx, out_rx) = mpsc::channel::<MarketEvent>(65_536);
    let manager = Arc::new(StreamManager::new(out_tx));
    let subs = build_subscriptions(coins, true);
    let (ws_client, mut ws_rx) = HyperLiquidWsClient::new(subs);

    tokio::spawn(async move { ws_client.run().await; });

    let mgr_clone = Arc::clone(&manager);
    tokio::spawn(async move {
        while let Some(event) = ws_rx.recv().await {
            mgr_clone.process_event(event).await;
        }
    });

    (manager, out_rx)
}