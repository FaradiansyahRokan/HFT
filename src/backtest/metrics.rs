/// metrics.rs — Performance metrics untuk backtest results
///
/// Changes dari versi sebelumnya:
///   [FIX]  Sharpe/Sortino dihitung dari TRADE returns, bukan equity curve
///   [FIX]  Statistical validity guard: warning jika trades < 30
///   [NEW]  Outlier detection: trades > 3σ dari mean flagged dan dipisah
///   [NEW]  Confidence interval: 95% CI untuk avg PnL dan win rate
///   [NEW]  Metrics ex-outlier: angka tanpa trade anomali untuk honest view
///   [NEW]  Calmar ratio = annualized_return / max_drawdown
///   [NEW]  avg_win_usd / avg_loss_usd breakdown
///   [NEW]  expected_value (EV per trade in bps)
///   [NEW]  Fee breakdown: rebate earned vs taker fees paid
///   [NEW]  Consecutive win/loss streak tracking

use std::fmt;

/// Satu trade yang sudah closed
#[derive(Debug, Clone)]
pub struct TradeRecord {
    pub coin:               String,
    pub side:               TradeSide,
    pub entry_price:        f64,
    pub exit_price:         f64,
    pub size:               f64,
    pub notional:           f64,   // position notional in USD
    pub pnl_usd:            f64,   // raw PnL before fees
    pub fee_usd:            f64,   // total fees (negative = net rebate received)
    pub net_pnl:            f64,   // pnl_usd - fee_usd (after fees)
    pub hold_candles:       u32,
    pub exit_reason:        ExitReason,
    pub entry_timestamp_ms: u64,
    pub entry_type:         OrderType,  // maker or taker
    pub exit_type:          OrderType,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OrderType {
    Maker,  // limit order → rebate earned
    Taker,  // market order → fee paid
}

impl fmt::Display for OrderType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self { Self::Maker => write!(f, "MKR"), Self::Taker => write!(f, "TKR") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TradeSide {
    Long,
    Short,
}

impl fmt::Display for TradeSide {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self { Self::Long => write!(f, "LONG "), Self::Short => write!(f, "SHORT") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExitReason {
    ProfitTarget,
    TrailingStop,
    StopLoss,
    MaxHold,
    ImbFlip,
    EndOfData,
}

impl fmt::Display for ExitReason {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::ProfitTarget => write!(f, "TP    "),
            Self::TrailingStop => write!(f, "TRAIL "),
            Self::StopLoss     => write!(f, "STOP  "),
            Self::MaxHold      => write!(f, "MAXHLD"),
            Self::ImbFlip      => write!(f, "FLIP  "),
            Self::EndOfData    => write!(f, "EOD   "),
        }
    }
}

/// Equity curve point
#[derive(Debug, Clone)]
pub struct EquityPoint {
    pub timestamp_ms: u64,
    pub equity:       f64,
}

/// Full backtest result
pub struct BacktestResult {
    pub trades:          Vec<TradeRecord>,
    pub equity_curve:    Vec<EquityPoint>,
    pub initial_capital: f64,
}

/// Outlier trade info
#[derive(Debug, Clone)]
pub struct OutlierTrade {
    pub index:    usize,
    pub coin:     String,
    pub side:     TradeSide,
    pub net_pnl:  f64,
    pub pnl_bps:  f64,
    pub sigma:    f64,  // how many std devs from mean
}

/// Computed performance metrics
pub struct Metrics {
    pub initial_capital:       f64,
    pub final_equity:          f64,
    pub total_return_pct:      f64,
    pub annualized_return_pct: f64,
    pub sharpe_ratio:          f64,
    pub sortino_ratio:         f64,
    pub calmar_ratio:          f64,
    pub max_drawdown_pct:      f64,
    pub max_drawdown_usd:      f64,
    pub win_rate_pct:          f64,
    pub profit_factor:         f64,
    pub expected_value_bps:    f64,
    pub total_trades:          usize,
    pub winning_trades:        usize,
    pub losing_trades:         usize,
    pub avg_pnl_usd:           f64,
    pub avg_win_usd:           f64,
    pub avg_loss_usd:          f64,
    pub avg_hold_candles:      f64,
    pub total_fees_usd:        f64,
    pub total_rebate_usd:      f64,
    pub gross_profit:          f64,
    pub gross_loss:            f64,
    pub days_tested:           f64,
    pub trades_per_day:        f64,
    pub maker_trades:          usize,
    pub taker_trades:          usize,

    // ── Statistical validity ─────────────────────────────────────────────────
    pub statistically_valid:   bool,   // true if trades >= 30
    pub ci95_avg_pnl_low:      f64,    // 95% CI lower bound for avg PnL
    pub ci95_avg_pnl_high:     f64,    // 95% CI upper bound for avg PnL
    pub ci95_wr_low:           f64,    // 95% CI lower bound for win rate
    pub ci95_wr_high:          f64,    // 95% CI upper bound for win rate
    pub pnl_std:               f64,    // std dev of trade PnLs

    // ── Outlier analysis ─────────────────────────────────────────────────────
    pub outliers:              Vec<OutlierTrade>,
    pub outlier_pct_of_profit: f64,    // % of total profit from outliers
    // Metrics excluding outlier trades
    pub ex_outlier_win_rate:   f64,
    pub ex_outlier_profit_factor: f64,
    pub ex_outlier_ev_bps:     f64,
    pub ex_outlier_total_pnl:  f64,

    // ── Streak tracking ──────────────────────────────────────────────────────
    pub max_win_streak:        usize,
    pub max_loss_streak:       usize,
    pub current_streak:        i32,   // positive = wins, negative = losses
}

pub fn compute_metrics(result: &BacktestResult) -> Metrics {
    let trades       = &result.trades;
    let equity_curve = &result.equity_curve;

    let total_trades  = trades.len();
    let initial       = result.initial_capital;
    let final_equity  = equity_curve.last().map(|p| p.equity).unwrap_or(initial);
    let total_return_pct = (final_equity - initial) / initial * 100.0;

    // ── Days tested ──────────────────────────────────────────────────────────
    let days_tested = if equity_curve.len() >= 2 {
        let ms = equity_curve.last().unwrap().timestamp_ms
               - equity_curve.first().unwrap().timestamp_ms;
        ms as f64 / (24.0 * 3_600_000.0)
    } else { 1.0 };
    let years = days_tested / 365.0;

    let annualized_return_pct = if years > 0.0 {
        ((1.0 + total_return_pct / 100.0).powf(1.0 / years) - 1.0) * 100.0
    } else { 0.0 };

    // ── Win/loss stats ───────────────────────────────────────────────────────
    let winning: Vec<&TradeRecord> = trades.iter().filter(|t| t.net_pnl > 0.0).collect();
    let losing:  Vec<&TradeRecord> = trades.iter().filter(|t| t.net_pnl <= 0.0).collect();

    let winning_trades = winning.len();
    let losing_trades  = losing.len();
    let win_rate_pct   = if total_trades > 0 {
        winning_trades as f64 / total_trades as f64 * 100.0
    } else { 0.0 };

    let gross_profit: f64 = winning.iter().map(|t| t.net_pnl).sum();
    let gross_loss:   f64 = losing.iter().map(|t| t.net_pnl.abs()).sum();
    let profit_factor = if gross_loss > 1e-10 { gross_profit / gross_loss } else { f64::INFINITY };

    let all_pnls: Vec<f64> = trades.iter().map(|t| t.net_pnl).collect();
    let avg_pnl_usd = if total_trades > 0 {
        all_pnls.iter().sum::<f64>() / total_trades as f64
    } else { 0.0 };

    // PnL standard deviation
    let pnl_std = if total_trades > 1 {
        let var = all_pnls.iter().map(|p| (p - avg_pnl_usd).powi(2)).sum::<f64>()
                  / (total_trades - 1) as f64; // sample variance (Bessel's correction)
        var.sqrt()
    } else { 0.0 };

    let avg_win_usd = if !winning.is_empty() {
        winning.iter().map(|t| t.net_pnl).sum::<f64>() / winning.len() as f64
    } else { 0.0 };

    let avg_loss_usd = if !losing.is_empty() {
        losing.iter().map(|t| t.net_pnl).sum::<f64>() / losing.len() as f64
    } else { 0.0 };

    let avg_hold_candles = if total_trades > 0 {
        trades.iter().map(|t| t.hold_candles as f64).sum::<f64>() / total_trades as f64
    } else { 0.0 };

    // Fees breakdown: taker fees paid vs maker rebates earned
    let total_fees_usd: f64 = trades.iter()
        .map(|t| t.fee_usd)
        .filter(|&f| f > 0.0)
        .sum();
    let total_rebate_usd: f64 = trades.iter()
        .filter(|t| t.fee_usd < 0.0)
        .map(|t| t.fee_usd.abs())
        .sum();

    let trades_per_day = if days_tested > 0.0 {
        total_trades as f64 / days_tested
    } else { 0.0 };

    // ── Expected value per trade in bps ──────────────────────────────────────
    let avg_notional: f64 = if total_trades > 0 {
        trades.iter().map(|t| t.notional).sum::<f64>() / total_trades as f64
    } else { 1.0 };
    let expected_value_bps = if avg_notional > 1e-10 {
        avg_pnl_usd / avg_notional * 10_000.0
    } else { 0.0 };

    // ── Maker vs Taker breakdown ─────────────────────────────────────────────
    let maker_trades = trades.iter().filter(|t| t.entry_type == OrderType::Maker).count();
    let taker_trades = total_trades - maker_trades;

    // ── Max Drawdown ─────────────────────────────────────────────────────────
    let mut peak   = initial;
    let mut max_dd = 0.0_f64;
    for pt in equity_curve {
        if pt.equity > peak { peak = pt.equity; }
        let dd = peak - pt.equity;
        if dd > max_dd { max_dd = dd; }
    }
    let max_drawdown_pct = if peak > 0.0 { max_dd / peak * 100.0 } else { 0.0 };

    // ── Calmar ───────────────────────────────────────────────────────────────
    let calmar_ratio = if max_drawdown_pct > 1e-10 {
        annualized_return_pct / max_drawdown_pct
    } else if annualized_return_pct > 0.0 { f64::INFINITY } else { 0.0 };

    // ── Sharpe / Sortino — computed from TRADE returns (not equity curve) ────
    let trade_returns: Vec<f64> = trades.iter()
        .filter(|t| t.notional > 1e-10)
        .map(|t| t.net_pnl / t.notional)
        .collect();
    let (sharpe_ratio, sortino_ratio) = compute_risk_ratios(&trade_returns, days_tested);

    // ── Statistical validity + Confidence Intervals ──────────────────────────
    let statistically_valid = total_trades >= 30;

    // 95% CI for avg PnL: x̄ ± 1.96 * (s / sqrt(n))
    let (ci95_avg_pnl_low, ci95_avg_pnl_high) = if total_trades > 1 {
        let sem = pnl_std / (total_trades as f64).sqrt();
        (avg_pnl_usd - 1.96 * sem, avg_pnl_usd + 1.96 * sem)
    } else { (avg_pnl_usd, avg_pnl_usd) };

    // 95% CI for win rate (Wilson score interval)
    let (ci95_wr_low, ci95_wr_high) = if total_trades > 0 {
        let p  = win_rate_pct / 100.0;
        let n  = total_trades as f64;
        let z  = 1.96_f64;
        let z2 = z * z;
        let center = (p + z2 / (2.0 * n)) / (1.0 + z2 / n);
        let margin = z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / (1.0 + z2 / n);
        ((center - margin) * 100.0, (center + margin) * 100.0)
    } else { (0.0, 100.0) };

    // ── Outlier detection: trades > 3σ from mean ─────────────────────────────
    let outliers: Vec<OutlierTrade> = if pnl_std > 1e-10 {
        trades.iter().enumerate()
            .filter(|(_, t)| (t.net_pnl - avg_pnl_usd).abs() > 3.0 * pnl_std)
            .map(|(i, t)| {
                let pnl_bps = if t.notional > 1e-10 { t.net_pnl / t.notional * 10_000.0 } else { 0.0 };
                OutlierTrade {
                    index:   i,
                    coin:    t.coin.clone(),
                    side:    t.side,
                    net_pnl: t.net_pnl,
                    pnl_bps,
                    sigma:   (t.net_pnl - avg_pnl_usd) / pnl_std,
                }
            })
            .collect()
    } else { vec![] };

    let outlier_indices: std::collections::HashSet<usize> = outliers.iter().map(|o| o.index).collect();
    let outlier_total_pnl: f64 = outliers.iter().map(|o| o.net_pnl).sum();
    let total_pnl: f64 = all_pnls.iter().sum();
    let outlier_pct_of_profit = if total_pnl.abs() > 1e-10 {
        outlier_total_pnl / total_pnl * 100.0
    } else { 0.0 };

    // Metrics excluding outliers
    let ex_trades: Vec<&TradeRecord> = trades.iter().enumerate()
        .filter(|(i, _)| !outlier_indices.contains(i))
        .map(|(_, t)| t)
        .collect();
    let ex_n = ex_trades.len();
    let ex_wins = ex_trades.iter().filter(|t| t.net_pnl > 0.0).count();
    let ex_gross_profit: f64 = ex_trades.iter().filter(|t| t.net_pnl > 0.0).map(|t| t.net_pnl).sum();
    let ex_gross_loss: f64   = ex_trades.iter().filter(|t| t.net_pnl <= 0.0).map(|t| t.net_pnl.abs()).sum();
    let ex_total_pnl: f64    = ex_trades.iter().map(|t| t.net_pnl).sum();
    let ex_avg_notional: f64 = if ex_n > 0 {
        ex_trades.iter().map(|t| t.notional).sum::<f64>() / ex_n as f64
    } else { 1.0 };

    let ex_outlier_win_rate       = if ex_n > 0 { ex_wins as f64 / ex_n as f64 * 100.0 } else { 0.0 };
    let ex_outlier_profit_factor  = if ex_gross_loss > 1e-10 { ex_gross_profit / ex_gross_loss } else { 0.0 };
    let ex_outlier_ev_bps         = if ex_n > 0 && ex_avg_notional > 1e-10 {
        (ex_total_pnl / ex_n as f64) / ex_avg_notional * 10_000.0
    } else { 0.0 };

    // ── Streak tracking ──────────────────────────────────────────────────────
    let (max_win_streak, max_loss_streak, current_streak) = compute_streaks(trades);

    Metrics {
        initial_capital: initial,
        final_equity,
        total_return_pct,
        annualized_return_pct,
        sharpe_ratio,
        sortino_ratio,
        calmar_ratio,
        max_drawdown_pct,
        max_drawdown_usd: max_dd,
        win_rate_pct,
        profit_factor,
        expected_value_bps,
        total_trades,
        winning_trades,
        losing_trades,
        avg_pnl_usd,
        avg_win_usd,
        avg_loss_usd,
        avg_hold_candles,
        total_fees_usd,
        total_rebate_usd,
        gross_profit,
        gross_loss,
        days_tested,
        trades_per_day,
        maker_trades,
        taker_trades,
        statistically_valid,
        ci95_avg_pnl_low,
        ci95_avg_pnl_high,
        ci95_wr_low,
        ci95_wr_high,
        pnl_std,
        outliers,
        outlier_pct_of_profit,
        ex_outlier_win_rate,
        ex_outlier_profit_factor,
        ex_outlier_ev_bps,
        ex_outlier_total_pnl: ex_total_pnl,
        max_win_streak,
        max_loss_streak,
        current_streak,
    }
}

fn compute_streaks(trades: &[TradeRecord]) -> (usize, usize, i32) {
    let mut max_win  = 0_usize;
    let mut max_loss = 0_usize;
    let mut cur_win  = 0_usize;
    let mut cur_loss = 0_usize;

    for t in trades {
        if t.net_pnl > 0.0 {
            cur_win  += 1;
            cur_loss  = 0;
            max_win   = max_win.max(cur_win);
        } else {
            cur_loss += 1;
            cur_win   = 0;
            max_loss  = max_loss.max(cur_loss);
        }
    }

    let current_streak = if cur_win > 0 { cur_win as i32 } else { -(cur_loss as i32) };
    (max_win, max_loss, current_streak)
}

/// Sharpe & Sortino dari trade-level returns, annualized
fn compute_risk_ratios(returns: &[f64], days: f64) -> (f64, f64) {
    if returns.len() < 5 { return (0.0, 0.0); }
    let n    = returns.len() as f64;
    let mean = returns.iter().sum::<f64>() / n;
    let var  = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n;
    let std  = var.sqrt();

    // Annualize based on trades per year
    let trades_per_year = if days > 0.0 { (n / days) * 365.0 } else { n * 52.0 };

    let sharpe = if std > 1e-10 {
        (mean / std) * trades_per_year.sqrt()
    } else { 0.0 };

    let downside: Vec<f64> = returns.iter().filter(|&&r| r < 0.0).cloned().collect();
    let sortino = if downside.len() > 2 {
        let dn    = downside.len() as f64;
        let d_var = downside.iter().map(|r| r.powi(2)).sum::<f64>() / dn;
        let d_std = d_var.sqrt();
        if d_std > 1e-10 { (mean / d_std) * trades_per_year.sqrt() } else { 0.0 }
    } else { 0.0 };

    (sharpe, sortino)
}

// ── Report printing ──────────────────────────────────────────────────────────

pub fn print_report(metrics: &Metrics, coin_results: &[(String, usize, f64, f64)]) {
    println!();
    println!("╔══════════════════════════════════════════════════════════════╗");
    println!("║       BACKTEST RESULTS — MAKER IMBALANCE MEAN REVERSION     ║");
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  Period tested:   {:.1} days", metrics.days_tested);
    println!("║  Trades/day:      {:.1}  (maker={} taker={})",
        metrics.trades_per_day, metrics.maker_trades, metrics.taker_trades);

    // Statistical validity warning
    if !metrics.statistically_valid {
        println!("╠══════════════════════════════════════════════════════════════╣");
        println!("║  ⚠️  STATISTICAL WARNING                                      ║");
        println!("║  Only {}/{} trades minimum for valid statistics.             ",
            metrics.total_trades, 30);
        println!("║  Sharpe/Sortino/PF are NOT reliable at this sample size.    ║");
        println!("║  Run with --days 30 for meaningful results.                 ║");
    }

    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  RETURNS                                                     ║");
    println!("║  Initial capital: ${:.2}", metrics.initial_capital);
    println!("║  Final equity:    ${:.2}", metrics.final_equity);
    let sign = if metrics.total_return_pct >= 0.0 { "+" } else { "" };
    println!("║  Total return:    {}{:.4}%", sign, metrics.total_return_pct);
    let asign = if metrics.annualized_return_pct >= 0.0 { "+" } else { "" };
    println!("║  Annual return:   {}{:.2}%", asign, metrics.annualized_return_pct);
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  RISK METRICS                                                ║");
    println!("║  Sharpe ratio:    {:.3}  (from trade returns){}",
        metrics.sharpe_ratio,
        if !metrics.statistically_valid { " ⚠️" } else { "" });
    println!("║  Sortino ratio:   {:.3}", metrics.sortino_ratio);
    println!("║  Calmar ratio:    {:.3}", metrics.calmar_ratio);
    println!("║  Max drawdown:    -{:.4}%  (${:.4})", metrics.max_drawdown_pct, metrics.max_drawdown_usd);
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  TRADE STATISTICS                                            ║");
    println!("║  Total trades:    {}", metrics.total_trades);
    println!("║  Winning:         {} ({:.1}%)", metrics.winning_trades, metrics.win_rate_pct);
    println!("║  Losing:          {}", metrics.losing_trades);
    println!("║  Profit factor:   {:.3}", metrics.profit_factor);
    println!("║  Expected value:  {:.2} bps/trade", metrics.expected_value_bps);
    println!("║  Avg win:         ${:.4}", metrics.avg_win_usd);
    println!("║  Avg loss:        ${:.4}", metrics.avg_loss_usd);
    println!("║  Win/Loss ratio:  {:.3}",
        if metrics.avg_loss_usd.abs() > 1e-10 { metrics.avg_win_usd / metrics.avg_loss_usd.abs() } else { 0.0 });
    println!("║  Gross profit:    ${:.4}", metrics.gross_profit);
    println!("║  Gross loss:      ${:.4}", metrics.gross_loss);
    println!("║  Avg PnL/trade:   ${:.4}", metrics.avg_pnl_usd);
    println!("║  PnL std dev:     ${:.4}", metrics.pnl_std);
    println!("║  Avg hold:        {:.1} candles", metrics.avg_hold_candles);
    println!("║  Max win streak:  {}", metrics.max_win_streak);
    println!("║  Max loss streak: {}", metrics.max_loss_streak);
    println!("║  Taker fees paid: ${:.4}", metrics.total_fees_usd);
    println!("║  Maker rebates:   +${:.4}", metrics.total_rebate_usd);

    // ── Confidence intervals ─────────────────────────────────────────────────
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  CONFIDENCE INTERVALS (95%)                                  ║");
    println!("║  Avg PnL:   [${:.4}, ${:.4}]",
        metrics.ci95_avg_pnl_low, metrics.ci95_avg_pnl_high);
    println!("║  Win rate:  [{:.1}%, {:.1}%]",
        metrics.ci95_wr_low, metrics.ci95_wr_high);
    let edge_confirmed = metrics.ci95_avg_pnl_low > 0.0;
    println!("║  Edge confirmed (CI lower > 0): {}",
        if edge_confirmed { "✅ YES" } else { "❌ NO — need more trades" });

    // ── Outlier analysis ─────────────────────────────────────────────────────
    if !metrics.outliers.is_empty() {
        println!("╠══════════════════════════════════════════════════════════════╣");
        println!("║  OUTLIER ANALYSIS (trades > 3σ from mean)                    ║");
        for o in &metrics.outliers {
            println!("║  #{:<3} {} {:5}  ${:.4}  ({:.1}bps)  [{:.1}σ]",
                o.index + 1, o.coin, o.side, o.net_pnl, o.pnl_bps, o.sigma);
        }
        println!("║  Outliers = {:.1}% of total profit                           ",
            metrics.outlier_pct_of_profit);
        println!("╠══════════════════════════════════════════════════════════════╣");
        println!("║  METRICS EX-OUTLIER (honest view without anomalies)          ║");
        println!("║  Win rate ex-outlier:    {:.1}%", metrics.ex_outlier_win_rate);
        println!("║  Profit factor ex-outlier: {:.3}", metrics.ex_outlier_profit_factor);
        println!("║  EV ex-outlier:          {:.2} bps/trade", metrics.ex_outlier_ev_bps);
        let ex_sign = if metrics.ex_outlier_total_pnl >= 0.0 { "+" } else { "" };
        println!("║  Net PnL ex-outlier:     {}{:.4}", ex_sign, metrics.ex_outlier_total_pnl);
        let breakeven_wr = 44.0_f64; // theoretical breakeven for this R:R
        if metrics.ex_outlier_win_rate >= breakeven_wr {
            println!("║  Strategy ex-outlier:    ✅ Above breakeven ({:.0}% WR)", breakeven_wr);
        } else {
            println!("║  Strategy ex-outlier:    ⚠️  Below breakeven ({:.0}% WR needed)", breakeven_wr);
        }
    }

    // ── Per coin ─────────────────────────────────────────────────────────────
    println!("╠══════════════════════════════════════════════════════════════╣");
    println!("║  PER COIN                                                    ║");
    for (coin, trades, pnl, win_rate) in coin_results {
        let psign = if *pnl >= 0.0 { "+" } else { "" };
        println!("║  {:4}  trades={:4}  net={}{:.4}  win={:.0}%",
            coin, trades, psign, pnl, win_rate);
    }
    println!("╚══════════════════════════════════════════════════════════════╝");

    println!();
    println!("  EQUITY CURVE (ASCII)");
    println!("  {}", "─".repeat(62));
}

pub fn print_equity_curve(equity_curve: &[EquityPoint], initial: f64) {
    if equity_curve.len() < 2 { return; }

    let width  = 60_usize;
    let height = 12_usize;

    let step = (equity_curve.len() as f64 / width as f64).max(1.0) as usize;
    let sampled: Vec<f64> = equity_curve.iter().step_by(step).map(|p| p.equity).collect();

    let min_eq = sampled.iter().cloned().fold(f64::INFINITY, f64::min);
    let max_eq = sampled.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let range  = (max_eq - min_eq).max(0.01);

    let mut grid = vec![vec![' '; width]; height];
    for (x, &eq) in sampled.iter().enumerate() {
        if x >= width { break; }
        let y = ((eq - min_eq) / range * (height - 1) as f64) as usize;
        grid[height - 1 - y.min(height - 1)][x] = '█';
    }

    println!("  ${:.2} ┐", max_eq);
    for row in &grid {
        println!("          │{}", row.iter().collect::<String>());
    }
    println!("  ${:.2} └{}", min_eq, "─".repeat(width));
    println!("          initial=${:.2}  final=${:.2}  {:+.4}%",
        initial,
        sampled.last().copied().unwrap_or(initial),
        (sampled.last().copied().unwrap_or(initial) - initial) / initial * 100.0
    );
}