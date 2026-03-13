/// hft/performance.rs

use super::paper_engine::ClosedTrade;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::info;

pub struct PerfTracker {
    pub initial_equity: f64,
    pub trades:         Vec<ClosedTrade>,
    peak_equity:        f64,
    max_drawdown:       f64,
    start_ts:           u64,
}

impl PerfTracker {
    pub fn new(initial_equity: f64) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)
            .unwrap_or_default().as_millis() as u64;
        Self { initial_equity, trades: Vec::new(), peak_equity: initial_equity, max_drawdown: 0.0, start_ts: now }
    }

    pub fn record_trade(&mut self, trade: &ClosedTrade, equity: f64) {
        self.trades.push(trade.clone());
        if equity > self.peak_equity { self.peak_equity = equity; }
        let dd = self.peak_equity - equity;
        if dd > self.max_drawdown { self.max_drawdown = dd; }
    }

    pub fn print_summary(&self, coin: &str, equity: f64) {
        let n = self.trades.len();
        if n == 0 { info!("[{}] No trades yet", coin); return; }

        let wins         = self.trades.iter().filter(|t| t.is_win).count();
        let win_rate     = wins as f64 / n as f64 * 100.0;
        let gross_p: f64 = self.trades.iter().filter(|t| t.net_pnl > 0.0).map(|t| t.net_pnl).sum();
        let gross_l: f64 = self.trades.iter().filter(|t| t.net_pnl < 0.0).map(|t| t.net_pnl.abs()).sum();
        let pf           = if gross_l > 1e-10 { gross_p / gross_l } else { f64::INFINITY };
        let avg_hold: f64 = self.trades.iter().map(|t| t.hold_ms as f64).sum::<f64>() / n as f64;
        let avg_bps: f64  = self.trades.iter().map(|t| t.pnl_bps).sum::<f64>() / n as f64;
        let ret_pct       = (equity - self.initial_equity) / self.initial_equity.max(1.0) * 100.0;
        let dd_pct        = self.max_drawdown / self.initial_equity.max(1.0) * 100.0;

        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let elapsed_hrs   = (now - self.start_ts) as f64 / 3_600_000.0;
        let trades_per_hr = if elapsed_hrs > 0.1 { n as f64 / elapsed_hrs } else { 0.0 };

        let tp_n  = self.trades.iter().filter(|t| t.exit_reason.trim() == "TP").count();
        let sl_n  = self.trades.iter().filter(|t| t.exit_reason.trim() == "SL").count();
        let mh_n  = self.trades.iter().filter(|t| t.exit_reason.trim() == "MAXHLD").count();

        info!("╔══════════════════════════════════════════════════════════════╗");
        info!("║  {} HFT PAPER STATUS", coin);
        info!("║  Equity: ${:.2}  ({:+.4}%)  MaxDD: {:.4}%", equity, ret_pct, dd_pct);
        info!("║  Trades: {}  WR: {:.1}%  PF: {:.3}  AvgEV: {:.3}bps", n, win_rate, pf, avg_bps);
        info!("║  AvgHold: {:.0}ms  Rate: {:.1}/hr  Running: {:.2}h", avg_hold, trades_per_hr, elapsed_hrs);
        info!("║  Exits → TP: {}  SL: {}  MaxHold: {}", tp_n, sl_n, mh_n);
        info!("╚══════════════════════════════════════════════════════════════╝");
    }
}