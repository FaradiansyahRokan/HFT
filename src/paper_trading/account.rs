//! Paper Trading Account — virtual balance dan PnL tracking

use crate::execution::order_types::{OrderSide, Position};
use crate::paper_trading::matching_engine::PaperFill;
use dashmap::DashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tracing::info;

// ─── Trade Record (untuk history) ────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct TradeRecord {
    pub coin: String,
    pub side: OrderSide,
    pub entry_price: f64,
    pub exit_price: f64,
    pub size: f64,
    pub pnl: f64,
    pub fee: f64,
    pub is_maker: bool,
    pub timestamp_ms: u64,
    pub hold_time_ms: u64,
}

// ─── Paper Account ────────────────────────────────────────────────────────────

pub struct PaperAccount {
    pub initial_capital: f64,
    cash_cents: AtomicI64,
    realized_pnl_cents: AtomicI64,
    total_fees_cents: AtomicI64,
    total_trades: AtomicI64,
    winning_trades: AtomicI64,
    pub positions: Arc<DashMap<String, Position>>,
    trade_history: parking_lot::Mutex<Vec<TradeRecord>>,
    peak_equity_cents: AtomicI64,
    max_drawdown_cents: AtomicI64,
}

impl PaperAccount {
    pub fn new(initial_capital: f64) -> Self {
        let cents = (initial_capital * 100.0) as i64;
        info!("📄 Paper account created: ${:.2}", initial_capital);
        Self {
            initial_capital,
            cash_cents:          AtomicI64::new(cents),
            realized_pnl_cents:  AtomicI64::new(0),
            total_fees_cents:    AtomicI64::new(0),
            total_trades:        AtomicI64::new(0),
            winning_trades:      AtomicI64::new(0),
            positions:           Arc::new(DashMap::new()),
            trade_history:       parking_lot::Mutex::new(Vec::with_capacity(1000)),
            peak_equity_cents:   AtomicI64::new(cents),
            max_drawdown_cents:  AtomicI64::new(0),
        }
    }

    /// Process sebuah fill — update positions + PnL
    ///
    /// FIX: Tidak hold DashMap entry lock selama seluruh fungsi.
    /// Bug lama: `entry` (RefMut/lock) masih hidup saat `positions.remove()` dipanggil
    /// → DashMap shard deadlock permanen (parking_lot RwLock tidak reentrant).
    pub fn process_fill(&self, fill: &PaperFill) {
        let fee_cents = (fill.fee_usd * 100.0) as i64;
        self.total_fees_cents.fetch_add(fee_cents, Ordering::Relaxed);

        let fill_signed = match fill.side {
            OrderSide::Buy  =>  fill.fill_size,
            OrderSide::Sell => -fill.fill_size,
        };

        // ── Step 1: Read existing position WITHOUT holding lock ───────────────
        // KRITIS: Ambil data yang kita butuhkan dulu, lalu lepas lock sebelum
        // kita lakukan operasi lain ke DashMap (terutama remove).
        let (prev_size, prev_entry) = self.positions
            .get(&fill.coin)
            .map(|p| (p.size, p.entry_price))
            .unwrap_or((0.0, 0.0));
        // Lock sudah dilepas di sini (get() returns temporary RefMulti yang di-drop)

        let new_size = prev_size + fill_signed;

        // ── Step 2: Hitung realized PnL jika closing/flipping ─────────────────
        if prev_size.abs() > 1e-10 && prev_size.signum() != fill_signed.signum() {
            let closed = fill.fill_size.min(prev_size.abs());
            let realized_pnl = closed * (fill.fill_price - prev_entry)
                * if prev_size > 0.0 { 1.0 } else { -1.0 };

            self.realized_pnl_cents.fetch_add(
                (realized_pnl * 100.0) as i64, Ordering::Relaxed
            );

            let proceeds_cents = match fill.side {
                OrderSide::Sell =>  ((fill.fill_price * closed - fill.fee_usd) * 100.0) as i64,
                OrderSide::Buy  => -((fill.fill_price * closed + fill.fee_usd) * 100.0) as i64,
            };
            self.cash_cents.fetch_add(proceeds_cents, Ordering::Relaxed);

            self.total_trades.fetch_add(1, Ordering::Relaxed);
            if realized_pnl > 0.0 {
                self.winning_trades.fetch_add(1, Ordering::Relaxed);
            }

            info!("📊 PAPER TRADE CLOSED: {} {} size={:.4} entry={:.4} exit={:.4} PnL={:+.4} fee={:.4}",
                fill.coin,
                if prev_size > 0.0 { "LONG→FLAT" } else { "SHORT→FLAT" },
                closed, prev_entry, fill.fill_price,
                realized_pnl, fill.fee_usd
            );

            let mut history = self.trade_history.lock();
            if history.len() >= 1000 { history.remove(0); }
            history.push(TradeRecord {
                coin: fill.coin.clone(),
                side: fill.side,
                entry_price: prev_entry,
                exit_price: fill.fill_price,
                size: closed,
                pnl: realized_pnl,
                fee: fill.fee_usd,
                is_maker: fill.is_maker,
                timestamp_ms: fill.timestamp_ms,
                hold_time_ms: 0,
            });
        } else {
            // Opening/adding to position → deduct/add cash
            let cash_delta = match fill.side {
                OrderSide::Buy  => -((fill.fill_price * fill.fill_size + fill.fee_usd) * 100.0) as i64,
                OrderSide::Sell =>  ((fill.fill_price * fill.fill_size - fill.fee_usd) * 100.0) as i64,
            };
            self.cash_cents.fetch_add(cash_delta, Ordering::Relaxed);
        }

        // ── Step 3: Update position — lock hanya dipegang sesaat ──────────────
        if new_size.abs() > 1e-10 {
            // Hitung entry price baru sebelum acquire lock
            let new_entry_price =
                if prev_size.signum() == fill_signed.signum() || prev_size == 0.0 {
                    // Menambah posisi → weighted average
                    let total = prev_size.abs() + fill.fill_size;
                    (prev_entry * prev_size.abs() + fill.fill_price * fill.fill_size) / total
                } else {
                    // Flip arah → entry baru
                    fill.fill_price
                };

            // Acquire lock hanya untuk update, lalu langsung lepas
            let mut entry = self.positions
                .entry(fill.coin.clone())
                .or_insert_with(|| Position { coin: fill.coin.clone(), ..Default::default() });
            entry.entry_price = new_entry_price;
            entry.size = new_size;
            // entry di-drop di sini → lock dilepas

        } else {
            // Posisi flat → hapus.
            // KRITIS: entry (lock) sudah dilepas di Step 1, jadi aman untuk remove.
            self.positions.remove(&fill.coin);
        }

        // ── Step 4: Update drawdown ───────────────────────────────────────────
        let equity = self.total_equity_approx();
        let equity_cents = (equity * 100.0) as i64;
        let peak = self.peak_equity_cents.load(Ordering::Relaxed);
        if equity_cents > peak {
            self.peak_equity_cents.store(equity_cents, Ordering::Relaxed);
        } else {
            let dd = peak - equity_cents;
            let current_max = self.max_drawdown_cents.load(Ordering::Relaxed);
            if dd > current_max {
                self.max_drawdown_cents.store(dd, Ordering::Relaxed);
            }
        }
    }

    pub fn update_mark_price(&self, coin: &str, price: f64) {
        if let Some(mut pos) = self.positions.get_mut(coin) {
            pos.update_pnl(price);
        }
    }

    pub fn cash(&self) -> f64 {
        self.cash_cents.load(Ordering::Relaxed) as f64 / 100.0
    }

    pub fn realized_pnl(&self) -> f64 {
        self.realized_pnl_cents.load(Ordering::Relaxed) as f64 / 100.0
    }

    pub fn unrealized_pnl(&self) -> f64 {
        self.positions.iter().map(|p| p.unrealized_pnl).sum()
    }

    pub fn total_fees(&self) -> f64 {
        self.total_fees_cents.load(Ordering::Relaxed) as f64 / 100.0
    }

    /// Total equity = cash + nilai semua posisi
    ///
    /// FIX Bug #1: Formula lama `cash + unrealized_pnl` salah!
    /// Waktu buka posisi, cash berkurang sebesar fill_price*size (dipindah ke posisi).
    /// Jadi equity harus = cash + position_value, bukan cash + p&l saja.
    ///
    /// position_value = entry_price * abs(size) + unrealized_pnl
    ///                = entry_price * abs(size) + (mark - entry) * size
    ///                = mark_price * abs(size)  (untuk long)
    ///
    /// Verifikasi: buka long BTC 0.001 @ $71552
    ///   cash = 1000 - 71.552 - fee = 928.41
    ///   position_value = 71552 * 0.001 + 0 = 71.552
    ///   equity = 928.41 + 71.552 = 999.96 ≈ 1000 - fee ✓
    pub fn total_equity_approx(&self) -> f64 {
        let position_value: f64 = self.positions.iter()
            .map(|p| p.entry_price * p.size + p.unrealized_pnl)
            .sum();
        self.cash() + position_value
    }

    pub fn total_pnl(&self) -> f64 {
        self.realized_pnl() + self.unrealized_pnl()
    }

    pub fn pnl_percent(&self) -> f64 {
        (self.total_pnl() / self.initial_capital) * 100.0
    }

    pub fn win_rate(&self) -> f64 {
        let total = self.total_trades.load(Ordering::Relaxed);
        if total == 0 { return 0.0; }
        self.winning_trades.load(Ordering::Relaxed) as f64 / total as f64
    }

    pub fn max_drawdown(&self) -> f64 {
        self.max_drawdown_cents.load(Ordering::Relaxed) as f64 / 100.0
    }

    pub fn max_drawdown_pct(&self) -> f64 {
        let peak = self.peak_equity_cents.load(Ordering::Relaxed) as f64 / 100.0;
        if peak <= 0.0 { return 0.0; }
        (self.max_drawdown() / peak) * 100.0
    }

    pub fn recent_trades(&self, n: usize) -> Vec<TradeRecord> {
        let history = self.trade_history.lock();
        history.iter().rev().take(n).cloned().collect()
    }

    pub fn print_status(&self) {
        let total_trades = self.total_trades.load(Ordering::Relaxed);
        info!("╔══ PAPER ACCOUNT STATUS ═══════════════════════════════════════╗");
        info!("║ Capital:      ${:>12.2}  →  ${:>12.2}  ({:+.2}%)",
            self.initial_capital, self.total_equity_approx(), self.pnl_percent());
        info!("║ Cash:         ${:>12.2}  │  uPnL: ${:>+10.4}",
            self.cash(), self.unrealized_pnl());
        info!("║ Realized PnL: ${:>+11.4}  │  Fees: ${:>10.4}",
            self.realized_pnl(), self.total_fees());
        info!("║ Trades: {}  │  Win rate: {:.1}%  │  Max DD: ${:.2} ({:.2}%)",
            total_trades, self.win_rate() * 100.0,
            self.max_drawdown(), self.max_drawdown_pct());
        info!("╠═══════════════════════════════════════════════════════════════╣");

        let positions: Vec<_> = self.positions.iter().map(|p| p.clone()).collect();
        if positions.is_empty() {
            info!("║ Positions: [FLAT]");
        } else {
            for p in &positions {
                let side = if p.size > 0.0 { "LONG " } else { "SHORT" };
                info!("║  {:>6} {} sz={:.4} entry={:.4} uPnL={:+.4}",
                    p.coin, side, p.size.abs(), p.entry_price, p.unrealized_pnl);
            }
        }

        let recent = self.recent_trades(3);
        if !recent.is_empty() {
            info!("╠── Recent Trades ───────────────────────────────────────────────╣");
            for t in &recent {
                info!("║  {:>6} {:>5} entry={:.4} exit={:.4} pnl={:+.4} fee={:.4}",
                    t.coin,
                    if t.side == OrderSide::Buy { "LONG" } else { "SHORT" },
                    t.entry_price, t.exit_price, t.pnl, t.fee);
            }
        }
        info!("╚═══════════════════════════════════════════════════════════════╝");
    }
}