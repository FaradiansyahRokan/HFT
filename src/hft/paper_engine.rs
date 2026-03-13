/// hft/paper_engine.rs — TRUE HFT v5
///
/// FIX dari analisis run v4:
///
/// Bug 1 FIXED: "Min price distance" filter
///   Tidak boleh entry baru jika ada posisi yang entry price-nya dalam X bps
///   dari harga saat ini. Mencegah "same trade twice".
///   Rule: new entry harus beda minimal tp_bps/2 dari entry posisi yang ada.
///
/// Bug 2 FIXED: "No hedging" rule
///   Jika ada posisi LONG open → TIDAK BOLEH entry SHORT (dan vice versa).
///   HFT sejati tidak hedge diri sendiri — mereka NET directional.
///   Boleh concurrent hanya SAME SIDE.
///
/// Bug 3 FIXED: Max concurrent dikurangi 5→3, dan hanya same-side
///   3 long concurrent = averaging, valid jika harga turun dari entry
///   Long + Short = guaranteed loss (fee 2x, profit cancel)
///
/// HASIL YANG DIHARAPKAN:
///   - Hanya 1 "direction" per coin per waktu (semua long ATAU semua short)
///   - Entry baru hanya jika harga sudah bergerak dari last entry
///   - Concurrent yang valid: scaling in saat market bergerak arah kita

use super::features::MicroFeatures;
use super::signal::{HftCoinParams, HftSignal};
use super::performance::PerfTracker;
use tracing::info;

const MAKER_REBATE: f64 = -0.0001;
const TAKER_FEE:    f64 =  0.0005;

#[derive(Debug, Clone, PartialEq)]
pub enum PositionSide { Long, Short }

impl PositionSide {
    pub fn is_long(&self)  -> bool { matches!(self, PositionSide::Long) }
    pub fn is_short(&self) -> bool { matches!(self, PositionSide::Short) }
}

#[derive(Debug, Clone)]
pub struct ClosedTrade {
    pub coin:        String,
    pub side:        PositionSide,
    pub entry_price: f64,
    pub exit_price:  f64,
    pub size:        f64,
    pub notional:    f64,
    pub pnl_usd:     f64,
    pub fee_usd:     f64,
    pub net_pnl:     f64,
    pub pnl_bps:     f64,
    pub hold_ms:     u64,
    pub exit_reason: &'static str,
    pub is_win:      bool,
    pub trade_id:    u64,
}

#[derive(Debug, Clone)]
struct OpenTrade {
    trade_id:    u64,
    side:        PositionSide,
    entry_price: f64,
    size:        f64,
    notional:    f64,
    entry_ts_ms: u64,
    tp_price:    f64,
    sl_price:    f64,
    hard_cap:    f64,
}

impl OpenTrade {
    fn tp_hit(&self, f: &MicroFeatures) -> bool {
        match self.side {
            PositionSide::Long  => f.mid > self.tp_price,
            PositionSide::Short => f.mid < self.tp_price,
        }
    }
    fn sl_hit(&self, f: &MicroFeatures) -> bool {
        match self.side {
            PositionSide::Long  => f.mid < self.sl_price || f.mid < self.hard_cap,
            PositionSide::Short => f.mid > self.sl_price || f.mid > self.hard_cap,
        }
    }
    fn max_hold_expired(&self, now_ms: u64, max_hold_ms: u64) -> bool {
        now_ms.saturating_sub(self.entry_ts_ms) >= max_hold_ms
    }
}

pub struct HftPaperEngine {
    coin:            String,
    params:          HftCoinParams,
    equity:          f64,
    positions:       Vec<OpenTrade>,
    /// Max concurrent SAME-SIDE positions
    max_concurrent:  usize,
    next_trade_id:   u64,
    pub perf:        PerfTracker,
    pub total_entries:   u64,
    pub skipped_max_pos: u64,
    pub skipped_hedge:   u64,
    pub skipped_price:   u64,
}

impl HftPaperEngine {
    pub fn new(coin: &str, initial_equity: f64) -> Self {
        Self {
            coin:             coin.to_string(),
            params:           HftCoinParams::for_coin(coin),
            equity:           initial_equity,
            positions:        Vec::with_capacity(6),
            max_concurrent:   3,  // Max 3 same-side (was 5)
            next_trade_id:    1,
            perf:             PerfTracker::new(initial_equity),
            total_entries:    0,
            skipped_max_pos:  0,
            skipped_hedge:    0,
            skipped_price:    0,
        }
    }

    pub fn on_book_update(&mut self, f: &MicroFeatures, signal: HftSignal) {
        // ── STEP 1: Check exits for ALL open positions ───────────────────────
        let mut to_close: Vec<usize> = Vec::new();
        for (i, pos) in self.positions.iter().enumerate() {
            if pos.tp_hit(f) || pos.sl_hit(f)
                || pos.max_hold_expired(f.timestamp_ms, self.params.max_hold_ms) {
                to_close.push(i);
            }
        }
        for i in to_close.into_iter().rev() {
            let pos = self.positions.remove(i);
            if let Some(closed) = self.execute_exit(&pos, f) {
                self.equity += closed.net_pnl;
                self.perf.record_trade(&closed, self.equity);
                self.log_exit(&closed);
            }
        }

        // ── STEP 2: Entry checks ─────────────────────────────────────────────
        let (side, entry_price) = match signal {
            HftSignal::Buy  { price, .. } => (PositionSide::Long,  price),
            HftSignal::Sell { price, .. } => (PositionSide::Short, price),
            HftSignal::Hold => return,
        };

        if !f.is_tradeable() { return; }

        // GUARD 1: No hedging — if ANY opposite-side position exists, skip
        // Long + Short = fee × 2 + zero expected profit. Never do this.
        let has_opposite = self.positions.iter().any(|p| {
            (side.is_long() && p.side.is_short()) ||
            (side.is_short() && p.side.is_long())
        });
        if has_opposite {
            self.skipped_hedge += 1;
            return;
        }

        // GUARD 2: Max concurrent same-side
        let same_side_count = self.positions.iter().filter(|p| p.side == side).count();
        if same_side_count >= self.max_concurrent {
            self.skipped_max_pos += 1;
            return;
        }

        // GUARD 3: Smart price distance
        // v4 bug: min_distance = tp_bps/2 terlalu ketat saat trending
        // v5 fix: bedakan "averaging down" (bad) vs "scaling in trend" (ok)
        //
        // Rule:
        //   - LONG positions: boleh entry baru HANYA jika harga > last_long_entry (scaling in UP)
        //     atau jika harga < last_long_entry - tp_bps (averaging down HANYA jika gap cukup besar)
        //   - SHORT positions: symmetric
        //   - Minimal distance = tp_bps (bukan tp_bps/2) untuk averaging-down case
        let min_avg_down_bps = self.params.tp_bps; // full TP distance untuk avg-down
        let too_close = self.positions.iter().any(|p| {
            if p.side != side {
                return false; // already handled by no-hedge guard
            }
            let dist_bps = (entry_price - p.entry_price) / p.entry_price * 10_000.0;
            match side {
                PositionSide::Long => {
                    // Scaling in higher (trend following) → always OK
                    // Averaging down (lower price) → need min_avg_down_bps gap
                    if dist_bps >= 0.0 {
                        // entry_price >= last_entry → scaling in trend, allow if > 0.3bps apart
                        dist_bps.abs() < 0.3
                    } else {
                        // entry_price < last_entry → averaging down, require full tp_bps gap
                        dist_bps.abs() < min_avg_down_bps
                    }
                }
                PositionSide::Short => {
                    // Scaling in lower (short trend) → always OK
                    // Averaging up (higher price) → need min_avg_down_bps gap
                    if dist_bps <= 0.0 {
                        // entry_price <= last_entry → scaling in trend, allow if > 0.3bps apart
                        dist_bps.abs() < 0.3
                    } else {
                        // entry_price > last_entry → averaging up, require full tp_bps gap
                        dist_bps.abs() < min_avg_down_bps
                    }
                }
            }
        });
        if too_close {
            self.skipped_price += 1;
            return;
        }

        // ── EXECUTE ENTRY ────────────────────────────────────────────────────
        let notional = self.params.notional_usd;
        let size     = notional / entry_price;
        self.equity += notional * MAKER_REBATE;

        let (tp_price, sl_price, hard_cap) = match side {
            PositionSide::Long => (
                entry_price * (1.0 + self.params.tp_bps       / 10_000.0),
                entry_price * (1.0 - self.params.sl_bps       / 10_000.0),
                entry_price * (1.0 - self.params.hard_cap_bps / 10_000.0),
            ),
            PositionSide::Short => (
                entry_price * (1.0 - self.params.tp_bps       / 10_000.0),
                entry_price * (1.0 + self.params.sl_bps       / 10_000.0),
                entry_price * (1.0 + self.params.hard_cap_bps / 10_000.0),
            ),
        };

        let trade_id = self.next_trade_id;
        self.next_trade_id += 1;
        self.total_entries += 1;

        let side_str = match side { PositionSide::Long => "LONG ", PositionSide::Short => "SHORT" };
        info!("  ➜ #{} ENTRY {} {} @ {:.4}  TP={:.4}  SL={:.4}  n=${:.0}  open={}  eq=${:.2}",
            trade_id, self.coin, side_str, entry_price,
            tp_price, sl_price, notional,
            self.positions.len() + 1, self.equity);

        self.positions.push(OpenTrade {
            trade_id, side, entry_price, size, notional,
            entry_ts_ms: f.timestamp_ms,
            tp_price, sl_price, hard_cap,
        });
    }

    fn execute_exit(&self, pos: &OpenTrade, f: &MicroFeatures) -> Option<ClosedTrade> {
        let now = f.timestamp_ms;
        let (exit_price, exit_reason, is_maker): (f64, &'static str, bool);

        if pos.tp_hit(f) {
            exit_price  = pos.tp_price;
            exit_reason = "TP    ";
            is_maker    = true;
        } else if pos.sl_hit(f) {
            exit_price = match pos.side {
                PositionSide::Long  => f.mid.min(pos.sl_price),
                PositionSide::Short => f.mid.max(pos.sl_price),
            };
            exit_reason = "SL    ";
            is_maker    = false;
        } else if pos.max_hold_expired(now, self.params.max_hold_ms) {
            exit_price  = f.mid;
            exit_reason = "MAXHLD";
            is_maker    = true;
        } else {
            return None;
        }

        let pnl_usd       = match pos.side {
            PositionSide::Long  => (exit_price - pos.entry_price) * pos.size,
            PositionSide::Short => (pos.entry_price - exit_price) * pos.size,
        };
        let exit_fee_cost = if is_maker { pos.notional * MAKER_REBATE } else { pos.notional * TAKER_FEE };
        let net_pnl       = pnl_usd - exit_fee_cost;
        let pnl_bps       = pnl_usd / pos.notional * 10_000.0;

        Some(ClosedTrade {
            coin: self.coin.clone(),
            side: pos.side.clone(),
            entry_price: pos.entry_price,
            exit_price,
            size: pos.size,
            notional: pos.notional,
            pnl_usd,
            fee_usd: exit_fee_cost,
            net_pnl,
            pnl_bps,
            hold_ms: now.saturating_sub(pos.entry_ts_ms),
            exit_reason,
            is_win: net_pnl > 0.0,
            trade_id: pos.trade_id,
        })
    }

    fn log_exit(&self, t: &ClosedTrade) {
        let sign   = if t.net_pnl >= 0.0 { "✅" } else { "❌" };
        let side   = match t.side { PositionSide::Long => "LONG ", PositionSide::Short => "SHORT" };
        info!("  {} #{} EXIT {} {} @ {:.4}→{:.4}  {:+.2}bps  net=${:+.4}  {}ms  [{}]  open={}  eq=${:.2}",
            sign, t.trade_id, self.coin, side,
            t.entry_price, t.exit_price,
            t.pnl_bps, t.net_pnl, t.hold_ms, t.exit_reason,
            self.positions.len(), self.equity);
    }

    pub fn open_count(&self)    -> usize { self.positions.len() }
    pub fn open_notional(&self) -> f64   { self.positions.iter().map(|p| p.notional).sum() }
}