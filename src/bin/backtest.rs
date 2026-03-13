/// src/bin/backtest.rs — HFT HyperLiquid Backtesting Engine V2
///
/// Usage:
///   cargo run --bin backtest
///   cargo run --bin backtest -- --days 90 --coins SOL,BTC,ETH
///   cargo run --bin backtest -- --days 90 --coins SOL,BTC,ETH --capital 1000
///   cargo run --bin backtest -- --days 90 --coins SOL --interval 1m
///
/// V2 Strategy Improvements:
///   [FIX] Tighter SL:    -12bps → -8bps (per coin, even tighter for BTC/ETH)
///   [FIX] Hard cap:      -25bps absolute max (eliminates -214bps outlier)
///   [NEW] Breakeven stop: after +5bps profit, move SL to entry (lock in 0)
///   [NEW] Trailing stop:  after +10bps, trail with 6bps cushion
///   [NEW] Wick filter:    require rejection wick ≥ 12% on signal candle
///   [NEW] Regime filter:  skip if |trend_strength| > 20bps (trending = bad)
///   [NEW] Spread spike guard: skip if PREVIOUS candle spread > 40bps
///   [FIX] ATR filter:    60bps → 40bps (tighter volatility gate)
///   [FIX] imb threshold: 0.75 → 0.78 (require stronger extreme)
///   [NEW] Per-coin params: SOL/BTC/ETH each have tuned TP/SL
///   [NEW] Concurrent cap: max 2 positions at once

use hft_hyperliquid::backtest::{
    BacktestConfig, BacktestEngine, CoinParams,
    metrics::{compute_metrics, print_equity_curve, print_report, OrderType},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("hft_hyperliquid=info".parse().unwrap())
                .add_directive("backtest=info".parse().unwrap()),
        )
        .init();

    // ── CLI args ─────────────────────────────────────────────────────────────
    let args: Vec<String> = std::env::args().collect();
    let mut days     = 30_u32;
    let mut coins    = vec!["SOL".to_string()];
    let mut capital  = 1_000.0_f64;
    let mut interval = "5m".to_string();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--days"     => { if let Some(d) = args.get(i+1) { days    = d.parse().unwrap_or(30);     i += 1; } }
            "--coins"    => { if let Some(c) = args.get(i+1) { coins   = c.split(',').map(|s| s.trim().to_uppercase()).collect(); i += 1; } }
            "--capital"  => { if let Some(c) = args.get(i+1) { capital = c.parse().unwrap_or(1000.0); i += 1; } }
            "--interval" => { if let Some(v) = args.get(i+1) { interval = v.clone();                   i += 1; } }
            _ => {}
        }
        i += 1;
    }

    let interval_min: u64 = match interval.as_str() {
        "1m" => 1, "5m" => 5, "15m" => 15, "1h" => 60, _ => 5,
    };

    let config = BacktestConfig {
        coins: coins.clone(),
        days,
        initial_capital: capital,
        interval: interval.clone(),
        ..BacktestConfig::default()
    };

    // ── Header ───────────────────────────────────────────────────────────────
    println!();
    println!("╔═══════════════════════════════════════════════════════════════════╗");
    println!("║   HFT HyperLiquid — BACKTESTING ENGINE V2 (MEAN REVERSION)       ║");
    println!("║   Strategy: Imbalance Exhaustion + Wick Rejection + Trailing SL  ║");
    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   Coins:      {:?}", coins);
    println!("║   Period:     {} days  |  Interval: {} candles", days, interval);
    println!("║   Capital:    ${:.2}  |  Max concurrent: {} coins", capital, config.max_concurrent);
    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   FEE MODEL                                                       ║");
    println!("║   Maker entry/TP: -0.01%  (EARN rebate)                          ║");
    println!("║   Taker SL/MaxHold/Trail: +0.05%  (PAY fee)                      ║");
    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   PER-COIN PARAMETERS                                             ║");

    for coin in &coins {
        let p = CoinParams::for_coin(coin);
        let breakeven_wr = (p.sl_bps + 5.0) / (p.tp_bps + p.sl_bps + 10.0) * 100.0;
        println!("║   {:4}: TP={:.0}bps SL={:.0}bps HardCap={:.0}bps MaxHold={}c  WR_BE={:.0}%",
            coin, p.tp_bps, p.sl_bps, p.hard_cap_bps, p.max_hold, breakeven_wr);
    }

    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   SIGNAL CONDITIONS (per coin, showing SOL as example)            ║");
    let sol = CoinParams::sol();
    println!("║   SHORT (fade overbought):                                        ║");
    println!("║     1. imb > {:.2}          (close near HIGH)                    ║", sol.imb_thresh);
    println!("║     2. imb_zscore > {:.1}   (statistically unusual)             ║", sol.imb_zscore_min);
    println!("║     3. vol_ratio > {:.2}    (volume confirmation)               ║", sol.vol_ratio_min);
    println!("║     4. ATR < {:.0}bps        (not a spike candle)                ║", sol.max_atr_bps);
    println!("║     5. momentum > {:.0}bps   (price ran UP hard)                 ║", sol.momentum_min_bps);
    println!("║     6. upper_wick > {:.2}   [NEW] rejection at high             ║", sol.min_wick_ratio);
    println!("║     7. |trend| < {:.0}bps    [NEW] regime filter: not trending   ║", sol.max_trend_bps);
    println!("║     8. spread < {:.0}bps     (normal candle)                     ║", sol.max_spread_bps);
    println!("║     9. prev_spread < {:.0}bps [NEW] no prior spike               ║", sol.max_prev_spread);
    println!("║   LONG (fade oversold): mirror conditions                         ║");
    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   EXIT LOGIC (SOL example)                                        ║");
    println!("║   TP at +{:.0}bps (maker)                                         ║", sol.tp_bps);
    println!("║   SL at -{:.0}bps (taker)                                          ║", sol.sl_bps);
    println!("║   Hard cap at -{:.0}bps (gap protection, taker)                   ║", sol.hard_cap_bps);
    println!("║   Breakeven: after +{:.0}bps → SL moves to entry [NEW]            ║", sol.breakeven_trigger);
    println!("║   Trailing:  after +{:.0}bps → trail with {:.0}bps cushion [NEW]  ║", sol.trail_trigger, sol.trail_distance);
    println!("║   Max hold:  {}×{}m = {}m                                         ║",
        sol.max_hold, interval_min, sol.max_hold as u64 * interval_min);
    let tp_net = sol.tp_bps + 1.0 + 1.0;
    let sl_net = sol.sl_bps + 0.1 + 5.0;
    println!("║   R:R (SOL) = {:.2}  |  Breakeven WR = {:.1}%                    ║",
        tp_net / sl_net, sl_net / (tp_net + sl_net) * 100.0);
    println!("╠═══════════════════════════════════════════════════════════════════╣");
    println!("║   V2 KEY IMPROVEMENTS vs V1                                       ║");
    println!("║   ✅ Wick rejection filter   → fewer false entries               ║");
    println!("║   ✅ Tighter SL (-8bps)      → smaller average losses            ║");
    println!("║   ✅ Hard cap (-25bps)        → eliminates -214bps outliers       ║");
    println!("║   ✅ Breakeven stop           → locks in profit on winners        ║");
    println!("║   ✅ Trailing stop            → captures extended moves           ║");
    println!("║   ✅ Regime filter            → no mean reversion in trends       ║");
    println!("║   ✅ Per-coin tuning          → BTC/ETH/SOL each optimized        ║");
    println!("╚═══════════════════════════════════════════════════════════════════╝");
    println!();

    // ── Run ──────────────────────────────────────────────────────────────────
    let engine = BacktestEngine::new(config.clone());
    let result = engine.run().await?;

    if result.trades.is_empty() {
        println!("⚠️  No trades generated. Signal conditions may be too strict.");
        println!("   Try relaxing: --interval 1m, or check coin name.");
        return Ok(());
    }

    // ── Per-coin stats ────────────────────────────────────────────────────────
    let mut coin_results: Vec<(String, usize, f64, f64)> = Vec::new();
    for coin in &coins {
        let ct: Vec<_> = result.trades.iter().filter(|t| &t.coin == coin).collect();
        let net: f64   = ct.iter().map(|t| t.net_pnl).sum();
        let wins       = ct.iter().filter(|t| t.net_pnl > 0.0).count();
        let win_rate   = if ct.is_empty() { 0.0 } else { wins as f64 / ct.len() as f64 * 100.0 };
        coin_results.push((coin.clone(), ct.len(), net, win_rate));
    }

    // ── Exit reason breakdown ─────────────────────────────────────────────────
    let tp_count      = result.trades.iter().filter(|t| t.exit_reason == hft_hyperliquid::backtest::metrics::ExitReason::ProfitTarget).count();
    let sl_count      = result.trades.iter().filter(|t| t.exit_reason == hft_hyperliquid::backtest::metrics::ExitReason::StopLoss).count();
    let trail_count   = result.trades.iter().filter(|t| t.exit_reason == hft_hyperliquid::backtest::metrics::ExitReason::TrailingStop).count();
    let flip_count    = result.trades.iter().filter(|t| t.exit_reason == hft_hyperliquid::backtest::metrics::ExitReason::ImbFlip).count();
    let maxhold_count = result.trades.iter().filter(|t| t.exit_reason == hft_hyperliquid::backtest::metrics::ExitReason::MaxHold).count();

    // ── Metrics & report ─────────────────────────────────────────────────────
    let metrics = compute_metrics(&result);
    print_report(&metrics, &coin_results);
    print_equity_curve(&result.equity_curve, config.initial_capital);

    // ── Exit reason table ─────────────────────────────────────────────────────
    println!();
    println!("  📊 EXIT REASON BREAKDOWN");
    println!("  ─────────────────────────────────────────────────────");
    println!("  TP (maker):        {:>4} trades  ({:.1}%)",
        tp_count, tp_count as f64 / result.trades.len() as f64 * 100.0);
    println!("  Trailing SL:       {:>4} trades  ({:.1}%)",
        trail_count, trail_count as f64 / result.trades.len() as f64 * 100.0);
    println!("  Stop Loss (taker): {:>4} trades  ({:.1}%)",
        sl_count, sl_count as f64 / result.trades.len() as f64 * 100.0);
    println!("  Imb Flip (maker):  {:>4} trades  ({:.1}%)",
        flip_count, flip_count as f64 / result.trades.len() as f64 * 100.0);
    println!("  Max Hold (taker):  {:>4} trades  ({:.1}%)",
        maxhold_count, maxhold_count as f64 / result.trades.len() as f64 * 100.0);

    // ── Last 25 trades ────────────────────────────────────────────────────────
    println!();
    println!("  LAST 25 TRADES");
    println!("  {:─<84}", "");
    println!("  {:4} {:5} {:>4} {:>12} {:>12} {:>9} {:>9} {:>6} {:3} {:3} {:6}",
        "COIN", "SIDE", "HOLD", "ENTRY", "EXIT", "PnL($)", "FEE($)", "BPS", "ENT", "EXT", "EXIT");
    println!("  {:─<84}", "");

    let start = result.trades.len().saturating_sub(25);
    for (i, t) in result.trades[start..].iter().enumerate() {
        let global_idx = start + i;
        let pnl_bps = if t.notional > 1e-10 { t.net_pnl / t.notional * 10_000.0 } else { 0.0 };
        let sign     = if t.net_pnl >= 0.0 { "+" } else { "" };
        let fee_sign = if t.fee_usd < 0.0 { "+" } else { "-" };
        let outlier_mark = if metrics.outliers.iter().any(|o| o.index == global_idx) { "*" } else { " " };
        println!("{} {:4} {:5} {:>4}c  {:>12.2} {:>12.2} {}{:>8.4} {}{:>8.4} {:>+6.1} {:3} {:3} {}",
            outlier_mark,
            t.coin, t.side, t.hold_candles,
            t.entry_price, t.exit_price,
            sign, t.net_pnl,
            fee_sign, t.fee_usd.abs(),
            pnl_bps,
            t.entry_type, t.exit_type,
            t.exit_reason,
        );
    }
    println!("  {:─<84}", "");

    // ── Fee breakdown ─────────────────────────────────────────────────────────
    println!();
    let maker_exits = result.trades.iter().filter(|t| t.exit_type == OrderType::Maker).count();
    let taker_exits = result.trades.len() - maker_exits;
    let total_rebate: f64 = result.trades.iter()
        .map(|t| if t.fee_usd < 0.0 { t.fee_usd.abs() } else { 0.0 }).sum();
    let total_fees_paid: f64 = result.trades.iter()
        .map(|t| if t.fee_usd > 0.0 { t.fee_usd } else { 0.0 }).sum();

    println!("  📊 FEE BREAKDOWN");
    println!("     Maker exits (TP/Trail/Flip): {} trades → +${:.4} rebate earned", maker_exits, total_rebate);
    println!("     Taker exits (SL/MaxHold):    {} trades → -${:.4} fees paid",    taker_exits, total_fees_paid);
    let net_fee = total_rebate - total_fees_paid;
    println!("     Net fee impact:              {:+.4}", net_fee);

    // ── Statistical summary ───────────────────────────────────────────────────
    println!();
    println!("  📈 STATISTICAL SUMMARY");
    println!("     Trades: {}  |  Valid stats (≥30): {}",
        metrics.total_trades,
        if metrics.statistically_valid { "✅ YES" } else { "❌ NO" });
    println!("     95% CI avg PnL:   [${:.4}, ${:.4}]", metrics.ci95_avg_pnl_low, metrics.ci95_avg_pnl_high);
    println!("     95% CI win rate:  [{:.1}%, {:.1}%]", metrics.ci95_wr_low, metrics.ci95_wr_high);
    if metrics.ci95_avg_pnl_low > 0.0 {
        println!("     Edge confirmed:   ✅ 95% CI lower > $0 — PROFITABLE at confidence");
    } else {
        println!("     Edge confirmed:   ❌ CI includes $0 — need more trades");
    }

    // ── Save CSVs ─────────────────────────────────────────────────────────────
    save_trades_csv(&result.trades)?;
    save_equity_csv(&result.equity_curve)?;

    println!();
    println!("📁 Results saved: backtest_trades.csv  |  backtest_equity.csv");
    println!();

    Ok(())
}

fn save_trades_csv(trades: &[hft_hyperliquid::backtest::metrics::TradeRecord]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create("backtest_trades.csv")?;
    writeln!(f, "timestamp_ms,coin,side,entry_price,exit_price,size,notional,pnl_usd,fee_usd,net_pnl,hold_candles,exit_reason,entry_type,exit_type")?;
    for t in trades {
        writeln!(f, "{},{},{},{:.4},{:.4},{:.8},{:.4},{:.6},{:.6},{:.6},{},{},{},{}",
            t.entry_timestamp_ms, t.coin, t.side,
            t.entry_price, t.exit_price, t.size, t.notional,
            t.pnl_usd, t.fee_usd, t.net_pnl,
            t.hold_candles, t.exit_reason,
            t.entry_type, t.exit_type,
        )?;
    }
    Ok(())
}

fn save_equity_csv(equity: &[hft_hyperliquid::backtest::metrics::EquityPoint]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create("backtest_equity.csv")?;
    writeln!(f, "timestamp_ms,equity")?;
    let step = (equity.len() / 10_000).max(1);
    for pt in equity.iter().step_by(step) {
        writeln!(f, "{},{:.4}", pt.timestamp_ms, pt.equity)?;
    }
    Ok(())
}