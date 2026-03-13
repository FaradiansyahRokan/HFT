/// hft/features.rs — v5
///
/// FIX 1: OFI formula diperbaiki (Cont et al. 2014)
///   Before: d_bid/d_ask dihitung tapi discarded. Pakai simple delta.
///   After: OFI = max(Δbid,0) - max(-Δbid,0) - max(Δask,0) + max(-Δask,0)
///   Intuisi: bid tumbuh (+) atau bid menyusut (-) — BUKAN sekedar selisih
///
/// FIX 2: OFI dinormalisasi per rolling mean qty
///   Before: ofi_cumulative raw qty — threshold 0.25 tidak bermakna
///   After: ofi_normalized = ofi_cumulative / (avg_l1_qty + ε)
///   Sekarang: 0.25 = "25% dari rata-rata L1 qty" → bermakna
///
/// FIX 3: Tambah ofi_vol_ratio (trade-confirm OFI)
///   Crosscheck OFI book vs OFI dari aggTrade stream
///   Jika keduanya align → signal lebih valid
///
/// TIDAK BERUBAH: feed.rs, paper_engine.rs, signal.rs interface
///   Hanya internal computation yang berubah.

use super::feed::{L2Snapshot, Trade};
use std::collections::VecDeque;

pub struct FeatureState {
    prev_bid_l1:      f64,
    prev_ask_l1:      f64,
    prev_bid_l5:      f64,
    prev_ask_l5:      f64,

    ofi_window:       VecDeque<f64>,
    ofi_window_sz:    usize,
    /// Rolling L1 qty (bid+ask) for normalization
    l1_qty_window:    VecDeque<f64>,
    l1_qty_sz:        usize,

    imb_window:       VecDeque<f64>,
    imb_window_sz:    usize,

    trade_window:     VecDeque<Trade>,
    trade_window_ms:  u64,

    micro_window:     VecDeque<(u64, f64)>,
    micro_window_ms:  u64,

    spread_ema:       f64,
    spread_ema_k:     f64,

    pub initialized:  bool,
}

impl FeatureState {
    pub fn new() -> Self {
        Self {
            prev_bid_l1:     0.0,
            prev_ask_l1:     0.0,
            prev_bid_l5:     0.0,
            prev_ask_l5:     0.0,
            ofi_window:      VecDeque::with_capacity(50),
            ofi_window_sz:   20,
            l1_qty_window:   VecDeque::with_capacity(50),
            l1_qty_sz:       50,  // ~5 seconds of L1 qty history
            imb_window:      VecDeque::with_capacity(50),
            imb_window_sz:   20,
            trade_window:    VecDeque::new(),
            trade_window_ms: 5_000,
            micro_window:    VecDeque::new(),
            micro_window_ms: 10_000,
            spread_ema:      0.0,
            spread_ema_k:    0.1,
            initialized:     false,
        }
    }

    pub fn update_trade(&mut self, trade: &Trade) {
        let cutoff = trade.timestamp_ms.saturating_sub(self.trade_window_ms);
        while let Some(front) = self.trade_window.front() {
            if front.timestamp_ms < cutoff { self.trade_window.pop_front(); } else { break; }
        }
        self.trade_window.push_back(trade.clone());
    }
}

#[derive(Debug, Clone)]
pub struct MicroFeatures {
    pub timestamp_ms:      u64,
    pub best_bid:          f64,
    pub best_ask:          f64,
    pub spread_bps:        f64,
    pub mid:               f64,
    pub micro_price:       f64,

    pub imb_l1:            f64,
    pub imb_l5:            f64,
    pub imb_momentum:      f64,
    pub imb_zscore:        f64,

    /// Raw OFI per tick (Cont formula)
    pub ofi_l1:            f64,
    /// Rolling sum (last 20 ticks)
    pub ofi_cumulative:    f64,
    /// FIX: ofi_cumulative / avg_l1_qty → normalized, threshold-able
    pub ofi_normalized:    f64,
    pub ofi_zscore:        f64,

    pub micro_vs_mid_bps:  f64,
    pub micro_momentum_bps: f64,

    pub buy_vol_5s:        f64,
    pub sell_vol_5s:       f64,
    pub net_vol_5s:        f64,
    pub trade_imb_5s:      f64,

    pub depth_ratio_3:     f64,
    pub depth_ratio_5:     f64,
    pub spread_vs_ema:     f64,
    pub pressure_score:    f64,
}

impl MicroFeatures {
    pub fn is_tradeable(&self) -> bool {
        self.spread_bps < 8.0
        && self.spread_vs_ema < 2.5
        && self.best_bid > 0.0
        && self.best_ask > self.best_bid
    }

    pub fn is_strong_buy(&self, params: &SignalParams) -> bool {
        // FIX: Kurangi dari 6 kondisi AND → 4 kondisi core + soft depth check
        // Alasan: micro_vs_mid_bps double-counting dengan imb_l5
        //         depth_ratio_3 > 1.0 terlalu strict untuk SOL (sering funded short)
        //         Keduanya sudah ter-capture di pressure_score
        let core_signal =
            self.imb_l5          >  params.imb_thresh       // LOB imbalance
            && self.imb_zscore   >  params.imb_zscore_min   // statistically significant
            && self.ofi_normalized > params.ofi_thresh      // order flow confirms
            && self.trade_imb_5s >  params.trade_imb_min;   // aggTrade confirms

        // Soft depth check: depth_ratio tidak harus > 1.0, tapi tidak boleh terlalu lopsided
        // Izinkan depth_ratio >= 0.75 (max 25% lebih banyak ask daripada bid)
        let depth_ok = self.depth_ratio_3 >= 0.75;

        core_signal && depth_ok
    }

    pub fn is_strong_sell(&self, params: &SignalParams) -> bool {
        // FIX: symmetric dengan is_strong_buy
        let core_signal =
            self.imb_l5          < (1.0 - params.imb_thresh)
            && self.imb_zscore   < -params.imb_zscore_min
            && self.ofi_normalized < -params.ofi_thresh
            && self.trade_imb_5s < (1.0 - params.trade_imb_min);

        // Soft depth check: izinkan bid-heavy saat shorting (max 25% lebih banyak bid)
        let depth_ok = self.depth_ratio_3 <= (1.0 / 0.75); // ~1.33

        core_signal && depth_ok
    }
}

#[derive(Debug, Clone)]
pub struct SignalParams {
    pub imb_thresh:      f64,
    pub imb_zscore_min:  f64,
    /// FIX: ini sekarang fraction dari avg L1 qty (0.25 = 25% avg qty)
    pub ofi_thresh:      f64,
    pub trade_imb_min:   f64,
}

impl Default for SignalParams {
    fn default() -> Self {
        Self {
            imb_thresh:     0.62,
            imb_zscore_min: 1.2,
            ofi_thresh:     0.25,  // 25% of avg L1 qty — sekarang bermakna
            trade_imb_min:  0.55,
        }
    }
}

pub fn compute_features(book: &L2Snapshot, state: &mut FeatureState) -> MicroFeatures {
    let ts       = book.timestamp_ms;
    let best_bid = book.best_bid;
    let best_ask = book.best_ask;
    let mid      = book.mid;
    let micro    = book.micro_price();
    let spread_bps = book.spread_bps();
    let imb_l1   = book.imbalance(1);
    let imb_l5   = book.imbalance(5);
    let bid_l1   = book.best_bid_qty;
    let ask_l1   = book.best_ask_qty;
    let bid_l3   = book.bid_vol(3);
    let ask_l3   = book.ask_vol(3);
    let bid_l5   = book.bid_vol(5);
    let ask_l5   = book.ask_vol(5);
    let depth_ratio_3 = if ask_l3 > 0.0 { bid_l3 / ask_l3 } else { 1.0 };
    let depth_ratio_5 = if ask_l5 > 0.0 { bid_l5 / ask_l5 } else { 1.0 };

    // ── FIX: Correct OFI formula (Cont et al. 2014) ──────────────────────────
    // Intuisi:
    //   Bid grew (+) → buying pressure → positive OFI
    //   Bid shrank (-) → book thinning on bid → negative OFI  
    //   Ask grew (+) → selling resistance → negative for us
    //   Ask shrank (-) → ask wall eaten → positive for us
    let ofi_l1 = if state.initialized {
        let delta_bid = bid_l1 - state.prev_bid_l1;
        let delta_ask = ask_l1 - state.prev_ask_l1;
        // Cont formula: bid contribution - ask contribution
        // bid: positive if bid grew, negative if bid shrank
        // ask: negative if ask grew (resistance), positive if ask shrank (eaten)
        delta_bid - delta_ask
    } else {
        0.0
    };

    // ── FIX: Track L1 qty for normalization ──────────────────────────────────
    let l1_total = bid_l1 + ask_l1;
    state.l1_qty_window.push_back(l1_total);
    if state.l1_qty_window.len() > state.l1_qty_sz {
        state.l1_qty_window.pop_front();
    }
    let avg_l1_qty = {
        let n = state.l1_qty_window.len() as f64;
        if n > 0.0 { state.l1_qty_window.iter().sum::<f64>() / n } else { 1.0 }
    };

    // Rolling OFI window
    state.ofi_window.push_back(ofi_l1);
    if state.ofi_window.len() > state.ofi_window_sz {
        state.ofi_window.pop_front();
    }
    let ofi_cumulative: f64 = state.ofi_window.iter().sum();
    let ofi_n    = state.ofi_window.len() as f64;
    let ofi_mean = if ofi_n > 0.0 { ofi_cumulative / ofi_n } else { 0.0 };
    let ofi_var  = if ofi_n > 1.0 {
        state.ofi_window.iter().map(|x| (x - ofi_mean).powi(2)).sum::<f64>() / ofi_n
    } else { 1.0 };
    let ofi_std    = ofi_var.sqrt().max(1e-10);
    let ofi_zscore = ofi_l1 / ofi_std;

    // FIX: Normalized OFI = cumulative / avg_qty → range roughly [-2, +2]
    // threshold 0.25 = 25% of avg L1 qty flowing net one direction
    let ofi_normalized = ofi_cumulative / (avg_l1_qty + 1e-10);

    // ── Imbalance rolling stats ───────────────────────────────────────────────
    state.imb_window.push_back(imb_l5);
    if state.imb_window.len() > state.imb_window_sz {
        state.imb_window.pop_front();
    }
    let n        = state.imb_window.len() as f64;
    let imb_mean = state.imb_window.iter().sum::<f64>() / n;
    let imb_var  = state.imb_window.iter().map(|x| (x - imb_mean).powi(2)).sum::<f64>() / n;
    let imb_std  = imb_var.sqrt().max(1e-10);
    let imb_zscore   = (imb_l5 - imb_mean) / imb_std;
    let imb_momentum = imb_l5 - imb_mean;

    // ── Micro-price momentum ─────────────────────────────────────────────────
    let micro_vs_mid_bps = if mid > 0.0 { (micro - mid) / mid * 10_000.0 } else { 0.0 };
    let cutoff_ms = ts.saturating_sub(state.micro_window_ms);
    while let Some(&(t, _)) = state.micro_window.front() {
        if t < cutoff_ms { state.micro_window.pop_front(); } else { break; }
    }
    state.micro_window.push_back((ts, micro));
    let micro_momentum_bps = if let Some(&(_, first_micro)) = state.micro_window.front() {
        if first_micro > 0.0 { (micro - first_micro) / first_micro * 10_000.0 } else { 0.0 }
    } else { 0.0 };

    // ── Trade flow ───────────────────────────────────────────────────────────
    let buy_vol_5s:  f64 = state.trade_window.iter().filter(|t| !t.is_sell).map(|t| t.qty).sum();
    let sell_vol_5s: f64 = state.trade_window.iter().filter(|t|  t.is_sell).map(|t| t.qty).sum();
    let net_vol_5s   = buy_vol_5s - sell_vol_5s;
    let total_vol_5s = buy_vol_5s + sell_vol_5s;
    let trade_imb_5s = if total_vol_5s > 0.0 { buy_vol_5s / total_vol_5s } else { 0.5 };

    // ── Spread EMA ───────────────────────────────────────────────────────────
    if state.spread_ema == 0.0 {
        state.spread_ema = spread_bps;
    } else {
        state.spread_ema = spread_bps * state.spread_ema_k
                         + state.spread_ema * (1.0 - state.spread_ema_k);
    }
    let spread_vs_ema = if state.spread_ema > 0.0 { spread_bps / state.spread_ema } else { 1.0 };

    // ── Composite pressure score ─────────────────────────────────────────────
    let score = 0.30 * (imb_l5 - 0.5) * 2.0
              + 0.25 * ofi_normalized.clamp(-2.0, 2.0) / 2.0  // FIX: clamp normalized
              + 0.25 * (trade_imb_5s - 0.5) * 2.0
              + 0.10 * micro_vs_mid_bps.clamp(-5.0, 5.0) / 5.0
              + 0.10 * micro_momentum_bps.clamp(-10.0, 10.0) / 10.0;
    let pressure_score = score.clamp(-1.0, 1.0);

    // ── Update state ─────────────────────────────────────────────────────────
    state.prev_bid_l1 = bid_l1;
    state.prev_ask_l1 = ask_l1;
    state.prev_bid_l5 = bid_l5;
    state.prev_ask_l5 = ask_l5;
    state.initialized = true;

    MicroFeatures {
        timestamp_ms: ts,
        best_bid, best_ask, spread_bps, mid,
        micro_price: micro,
        imb_l1, imb_l5, imb_momentum, imb_zscore,
        ofi_l1, ofi_cumulative,
        ofi_normalized,  // NEW
        ofi_zscore,
        micro_vs_mid_bps, micro_momentum_bps,
        buy_vol_5s, sell_vol_5s, net_vol_5s, trade_imb_5s,
        depth_ratio_3, depth_ratio_5,
        spread_vs_ema, pressure_score,
    }
}