/// src/bin/hft_live.rs — TRUE HFT v4
///
/// PERUBAHAN UTAMA:
///   - Multiple concurrent positions per coin
///   - Status update tiap 30 detik (bukan 5 menit)
///   - Tampilkan open positions real-time
///   - Signal stats (berapa yang di-filter vs diterima)

use hft_hyperliquid::hft::{
    BinanceFeed, FeedEvent,
    features::{compute_features, FeatureState},
    signal::{HftCoinParams, SignalGenerator},
    paper_engine::HftPaperEngine,
};
use std::collections::HashMap;
use tracing::info;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("hft_hyperliquid=info".parse().unwrap())
                .add_directive("hft_live=info".parse().unwrap()),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let mut coins   = vec!["ETH".to_string()];
    let mut capital = 1_000.0_f64;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--coins"   => { if let Some(c) = args.get(i+1) { coins = c.split(',').map(|s| s.trim().to_uppercase()).collect(); i+=1; } }
            "--capital" => { if let Some(c) = args.get(i+1) { capital = c.parse().unwrap_or(1000.0); i+=1; } }
            _ => {}
        }
        i += 1;
    }

    let capital_per_coin = capital / coins.len() as f64;

    println!();
    println!("╔══════════════════════════════════════════════════════════════════╗");
    println!("║   TRUE HFT ENGINE v4 — CONCURRENT MULTI-POSITION               ║");
    println!("╠══════════════════════════════════════════════════════════════════╣");
    println!("║   Coins: {:?}", coins);
    println!("║   Capital: ${:.2}  ({:.2}/coin)", capital, capital_per_coin);
    println!("╠══════════════════════════════════════════════════════════════════╣");
    println!("║   HFT MODE:                                                      ║");
    println!("║   ✅ Concurrent positions: up to 5 per coin                     ║");
    println!("║   ✅ Entry cooldown: 200-300ms (was 2000-5000ms)                ║");
    println!("║   ✅ No wait for close before new entry                         ║");
    println!("║   ✅ Max 3 same-side, max 5 total per coin                      ║");
    println!("║   ✅ Pressure score filter: only strong signals                 ║");
    println!("╠══════════════════════════════════════════════════════════════════╣");
    println!("║   EXPECTED: 20-100+ trades/hour (vs 1 trade/3 day before)       ║");
    println!("╚══════════════════════════════════════════════════════════════════╝");
    println!();

    let mut feature_states:    HashMap<String, FeatureState>    = HashMap::new();
    let mut signal_generators: HashMap<String, SignalGenerator> = HashMap::new();
    let mut paper_engines:     HashMap<String, HftPaperEngine>  = HashMap::new();
    let mut book_update_count: HashMap<String, u64>             = HashMap::new();
    let mut last_status_ms:    u64 = 0;

    for coin in &coins {
        feature_states.insert(coin.clone(), FeatureState::new());
        signal_generators.insert(coin.clone(), SignalGenerator::new(HftCoinParams::for_coin(coin)));
        paper_engines.insert(coin.clone(), HftPaperEngine::new(coin, capital_per_coin));
        book_update_count.insert(coin.clone(), 0);
    }

    let feed   = BinanceFeed::new(coins.clone(), 10);
    let mut rx = feed.start().await?;

    info!("📡 TRUE HFT Feed started — concurrent multi-position mode");

    let mut total_book: u64 = 0;
    let mut total_agg:  u64 = 0;

    while let Some(event) = rx.recv().await {
        match event {
            FeedEvent::Trade(trade) => {
                total_agg += 1;
                if let Some(state) = feature_states.get_mut(&trade.symbol) {
                    state.update_trade(&trade);
                }
            }

            FeedEvent::Book(book) => {
                let coin = book.symbol.clone();
                total_book += 1;

                let cnt = book_update_count.entry(coin.clone()).or_insert(0);
                *cnt += 1;
                if *cnt < 25 { continue; } // warmup

                let state = match feature_states.get_mut(&coin) { Some(s) => s, None => continue };
                let features = compute_features(&book, state);

                let signal = match signal_generators.get_mut(&coin) {
                    Some(gen) => gen.generate(&features),
                    None => continue,
                };

                if let Some(engine) = paper_engines.get_mut(&coin) {
                    engine.on_book_update(&features, signal);
                }

                // ── Status every 30 seconds ──────────────────────────────────
                let now_ms = book.timestamp_ms;
                if now_ms.saturating_sub(last_status_ms) >= 30_000 {
                    last_status_ms = now_ms;

                    let total_trades: usize = paper_engines.values().map(|e| e.perf.trades.len()).sum();
                    let total_open:   usize = paper_engines.values().map(|e| e.open_count()).sum();
                    let total_eq:     f64   = paper_engines.values().map(|e| {
                        e.perf.initial_equity + e.perf.trades.iter().map(|t| t.net_pnl).sum::<f64>()
                    }).sum();

                    info!("");
                    info!("══ 30s STATUS ═══════════════════════════════════════════");
                    info!("  Book: {}  AggTrades: {}  Paper trades: {}  Open: {}",
                        total_book, total_agg, total_trades, total_open);

                    for coin in &coins {
                        if let Some(engine) = paper_engines.get(coin) {
                            let gen_stats = signal_generators.get(coin)
                                .map(|g| g.stats()).unwrap_or((0,0));
                            let eq = engine.perf.initial_equity
                                   + engine.perf.trades.iter().map(|t| t.net_pnl).sum::<f64>();
                            let n = engine.perf.trades.len();
                            let wins = engine.perf.trades.iter().filter(|t| t.is_win).count();
                            let wr = if n > 0 { wins as f64 / n as f64 * 100.0 } else { 0.0 };
                            let pnl = eq - engine.perf.initial_equity;
                            info!("  {} │ eq=${:.2} ({:+.2}) │ trades={} wr={:.0}% │ open={} │ signals={} filtered={}  skip_max={}",
                                coin, eq, pnl, n, wr,
                                engine.open_count(),
                                gen_stats.0, gen_stats.1,
                                engine.skipped_max_pos);
                        }
                    }
                    info!("  TOTAL equity: ${:.2}  (started: ${:.2}  P&L: {:+.2})",
                        total_eq, capital, total_eq - capital);
                    info!("══════════════════════════════════════════════════════════");
                    info!("");
                }
            }
        }
    }

    // Final summary
    println!("\n  📊 FINAL SUMMARY");
    for coin in &coins {
        if let Some(engine) = paper_engines.get(coin) {
            let eq = engine.perf.initial_equity
                   + engine.perf.trades.iter().map(|t| t.net_pnl).sum::<f64>();
            engine.perf.print_summary(coin, eq);
        }
    }

    Ok(())
}