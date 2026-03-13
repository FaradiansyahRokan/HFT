/// hft/signal.rs — v5
///
/// PERUBAHAN UTAMA:
///
/// 1. maxhold_ms: 45000 → 3000 (3 detik)
///    Signal 100ms punya predictive horizon ~200-500ms.
///    Hold 45 detik = 450 ticks setelah signal expired.
///    Hold 3 detik = 30 ticks. Masih lebih dari horizon tapi tidak terlalu jauh.
///
/// 2. TP disesuaikan: 3.5bps → 1.0bps
///    Di 3 detik, ekspektasi move lebih kecil.
///    Fee math: TP gross $100×0.0001=$0.01, rebate $0.01×2=$0.02 → net $0.03
///    SL gross $100×0.0001=$0.01, taker $0.05 → net -$0.04
///    Breakeven WR = 0.04/(0.03+0.04) = 57% → butuh edge yang lebih kuat
///
/// 3. ofi_thresh disesuaikan untuk ofi_normalized (bukan raw qty)
///    Before: 0.25 (arbitrary raw qty)
///    After: 0.15 (15% dari avg L1 qty → meaningful threshold)
///
/// 4. Tambah DIAGNOSTIC MODE: log fitur sebelum setiap entry
///    Setelah 50 trade, kita bisa analisis: apakah signal benar-benar predict?

use super::features::{MicroFeatures, SignalParams};
use tracing::info;

#[derive(Debug, Clone, PartialEq)]
pub enum HftSignal {
    Buy  { price: f64, reason: String },
    Sell { price: f64, reason: String },
    Hold,
}

#[derive(Debug, Clone)]
pub struct HftCoinParams {
    pub coin:                    String,
    pub enabled:                 bool,
    pub signal:                  SignalParams,
    pub tp_bps:                  f64,
    pub sl_bps:                  f64,
    pub hard_cap_bps:            f64,
    pub max_hold_ms:             u64,
    pub cooldown_ms:             u64,
    pub notional_usd:            f64,
    pub max_spread_vs_ema:       f64,
    pub max_micro_momentum_bps:  f64,
    pub min_pressure_score:      f64,
}

impl HftCoinParams {
    pub fn sol() -> Self {
        // FIX: SOL over-filtering fixed.
        // SOL perpetual Binance: funding biased short → depth_ratio sering < 1.0
        // Turunkan beberapa threshold supaya lebih banyak signal lolos
        Self {
            coin: "SOL".to_string(),
            enabled: true,
            signal: SignalParams {
                imb_thresh:     0.60,    // TURUN dari 0.63 → lebih banyak entry
                imb_zscore_min: 1.1,     // TURUN dari 1.3 → SOL imb noisier
                ofi_thresh:     0.12,    // TURUN dari 0.15 → SOL L1 qty lebih kecil
                trade_imb_min:  0.54,    // TURUN dari 0.56
            },
            tp_bps:                  2.0,
            sl_bps:                  1.5,    // NAIK dari 1.0 → SOL volatile, butuh ruang
            hard_cap_bps:            4.0,    // NAIK dari 3.0
            max_hold_ms:             5_000,
            cooldown_ms:             400,    // TURUN dari 500 → lebih responsive
            notional_usd:            80.0,
            max_spread_vs_ema:       2.5,    // NAIK dari 2.0 → SOL spread wider
            max_micro_momentum_bps:  5.0,    // NAIK dari 3.0 → SOL lebih volatile
            min_pressure_score:      0.18,   // TURUN dari 0.25 → main fix
        }
    }

    pub fn btc() -> Self {
        // FIX: BTC re-enabled. Binance BTCUSDT perp spread ~0.1-0.5bps, masih tradeable.
        // Threshold lebih ketat dari ETH karena BTC lebih efisien (lebih banyak arbitrageur).
        // TP=1.5bps (cukup di atas fee), SL=1.0bps (R:R=1.5), hold=2s
        Self {
            coin: "BTC".to_string(),
            enabled: true,
            signal: SignalParams {
                imb_thresh:     0.65,    // lebih longgar dari sebelumnya (0.67 terlalu ketat)
                imb_zscore_min: 1.5,     // turun dari 1.8 → masih selective tapi lebih hit
                ofi_thresh:     0.18,    // 18% avg L1 qty (sebelumnya 0.20)
                trade_imb_min:  0.57,    // 57% buy vol minimum
            },
            tp_bps:                  1.5,    // BTC: lebih besar karena spread ~0.5bps
            sl_bps:                  1.0,    // R:R = 1.5x
            hard_cap_bps:            3.0,
            max_hold_ms:             2_500,  // 2.5s — BTC moves fast
            cooldown_ms:             250,    // 250ms cooldown
            notional_usd:            80.0,
            max_spread_vs_ema:       2.0,    // naik dari 1.5 → lebih toleran
            max_micro_momentum_bps:  2.5,    // naik dari 1.5 → BTC lebih volatile
            min_pressure_score:      0.28,   // turun dari 0.35 → lebih accessible
        }
    }

    pub fn eth() -> Self {
        Self {
            coin: "ETH".to_string(),
            enabled: true,
            signal: SignalParams {
                imb_thresh:     0.62,
                imb_zscore_min: 1.15,
                ofi_thresh:     0.15,  // FIX: normalized
                trade_imb_min:  0.54,
            },
            tp_bps:                  1.2,   // FIX: realistic for 3s hold
            sl_bps:                  0.8,
            hard_cap_bps:            2.5,
            max_hold_ms:             3_000, // FIX: 3s matches signal horizon
            cooldown_ms:             300,
            notional_usd:            100.0,
            max_spread_vs_ema:       2.0,
            max_micro_momentum_bps:  4.0,
            min_pressure_score:      0.20,
        }
    }

    pub fn for_coin(coin: &str) -> Self {
        match coin.to_uppercase().as_str() {
            "BTC" => Self::btc(),
            "ETH" => Self::eth(),
            _     => Self::sol(),
        }
    }
}

pub struct SignalGenerator {
    params:          HftCoinParams,
    last_signal_ms:  u64,
    signal_count:    u64,
    filtered_count:  u64,
    /// For diagnostics: log every N-th signal detail
    diag_counter:    u64,
}

impl SignalGenerator {
    pub fn new(params: HftCoinParams) -> Self {
        Self {
            params,
            last_signal_ms:  0,
            signal_count:    0,
            filtered_count:  0,
            diag_counter:    0,
        }
    }

    pub fn generate(&mut self, f: &MicroFeatures) -> HftSignal {
        let p = &self.params;

        if !p.enabled { return HftSignal::Hold; }
        if f.timestamp_ms.saturating_sub(self.last_signal_ms) < p.cooldown_ms {
            return HftSignal::Hold;
        }
        if !f.is_tradeable() { return HftSignal::Hold; }
        if f.spread_vs_ema > p.max_spread_vs_ema { return HftSignal::Hold; }
        if f.micro_momentum_bps.abs() > p.max_micro_momentum_bps {
            self.filtered_count += 1;
            return HftSignal::Hold;
        }
        if f.pressure_score.abs() < p.min_pressure_score {
            self.filtered_count += 1;
            return HftSignal::Hold;
        }

        // Diagnostic: every 200 ticks, log current feature values
        // (even when no signal fires — helps validate whether features make sense)
        self.diag_counter += 1;
        if self.diag_counter % 200 == 0 {
            info!("  [DIAG] {} │ imb={:.3} z={:.2} ofi_raw={:.3} ofi_norm={:.3} trd={:.3} score={:.3} mom={:+.2}bps",
                p.coin, f.imb_l5, f.imb_zscore, f.ofi_cumulative, f.ofi_normalized,
                f.trade_imb_5s, f.pressure_score, f.micro_momentum_bps);
        }

        if f.is_strong_sell(&p.signal) {
            self.last_signal_ms = f.timestamp_ms;
            self.signal_count  += 1;
            return HftSignal::Sell {
                price: f.best_bid,
                reason: format!(
                    "SELL imb={:.3} z={:.2} ofi_n={:.3} trd={:.3} score={:.3}",
                    f.imb_l5, f.imb_zscore, f.ofi_normalized, f.trade_imb_5s, f.pressure_score
                ),
            };
        }

        if f.is_strong_buy(&p.signal) {
            self.last_signal_ms = f.timestamp_ms;
            self.signal_count  += 1;
            return HftSignal::Buy {
                price: f.best_ask,
                reason: format!(
                    "BUY  imb={:.3} z={:.2} ofi_n={:.3} trd={:.3} score={:.3}",
                    f.imb_l5, f.imb_zscore, f.ofi_normalized, f.trade_imb_5s, f.pressure_score
                ),
            };
        }

        HftSignal::Hold
    }

    pub fn stats(&self) -> (u64, u64) { (self.signal_count, self.filtered_count) }
}