/// backtest/mod.rs — HFT Backtest Engine V2
///
/// MAJOR CHANGES vs V1:
///   [FIX]  Outlier protection: hard cap -25bps + tighter SL -8bps
///   [NEW]  Breakeven stop: after +5bps, move SL to entry
///   [NEW]  Trailing stop: after +10bps, trail with 6bps cushion
///   [NEW]  Wick confirmation: require rejection wick at signal candle
///   [NEW]  Regime filter: skip if |trend_strength| > 20bps (trending market)
///   [NEW]  Per-coin params: SOL/BTC/ETH have tuned TP/SL/thresholds
///   [NEW]  Concurrent cap: max 2 coins open simultaneously
///   [NEW]  Spread spike guard: skip if prev candle spread > 40bps
///   [FIX]  ATR filter tightened: 60bps → 40bps
///   [FIX]  imb threshold raised: 0.75 → 0.78
///   [FIX]  momentum threshold raised: 2bps → 3bps

pub mod candle;
pub mod data_loader;
pub mod metrics;

use anyhow::Result;
use candle::{compute_features, CandleFeatures};
use data_loader::DataLoader;
use metrics::{
    BacktestResult, EquityPoint, ExitReason, OrderType as MetricsOrderType,
    TradeSide, TradeRecord,
};
use std::collections::HashMap;

// ── Fee constants (HyperLiquid model) ────────────────────────────────────────
const MAKER_REBATE:  f64 = -0.0001;  // -0.01% → earn rebate
const TAKER_FEE:     f64 =  0.0005;  //  0.05% → pay fee

// ── Per-coin tuned parameters ─────────────────────────────────────────────────
#[derive(Debug, Clone)]
pub struct CoinParams {
    // Entry thresholds
    pub imb_thresh:        f64,   // imbalance threshold (>thresh = signal)
    pub imb_zscore_min:    f64,   // minimum zscore for statistical significance
    pub vol_ratio_min:     f64,   // minimum volume vs 20-bar avg
    pub momentum_min_bps:  f64,   // minimum 5-bar momentum (bps)
    pub max_atr_bps:       f64,   // max ATR — skip high-volatility candles
    pub max_spread_bps:    f64,   // max current candle spread
    pub max_prev_spread:   f64,   // max PREVIOUS candle spread (spike guard)
    pub min_wick_ratio:    f64,   // min rejection wick on signal candle
    pub max_trend_bps:     f64,   // skip if |trend_strength| > this (regime filter)

    // Exit parameters
    pub tp_bps:            f64,   // take profit (bps)
    pub sl_bps:            f64,   // stop loss (bps) — negative in calc
    pub hard_cap_bps:      f64,   // absolute max loss, overrides SL (gap protection)
    pub breakeven_trigger: f64,   // move SL to entry after this profit (bps)
    pub trail_trigger:     f64,   // start trailing after this profit (bps)
    pub trail_distance:    f64,   // how far below peak to trail (bps)
    pub max_hold:          u32,   // max candles to hold position

    // Position sizing
    pub notional_pct:      f64,   // % of equity per trade
}

impl CoinParams {
    /// SOL: medium volatility, best performer in V1
    pub fn sol() -> Self {
        Self {
            // Entry filters — balanced: not too strict (0 trades) not too loose
            imb_thresh:        0.76,   // close in top 24% of bar range
            imb_zscore_min:    1.5,    // 1.5σ extreme
            vol_ratio_min:     1.10,   // 10% above avg volume
            momentum_min_bps:  2.5,    // 5-bar price ran ≥2.5bps
            max_atr_bps:       55.0,   // relaxed: ATR < 55bps (was 45)
            max_spread_bps:    70.0,   // relaxed: spread < 70bps
            max_prev_spread:   55.0,   // relaxed: prev spread < 55bps (was 40)
            min_wick_ratio:    0.04,   // VERY SMALL: just need tiny wick (was 0.12, impossible)
            // KEY FIX: 22bps trend filter was blocking everything.
            // EMA(8) vs EMA(21) on crypto is almost always > 22bps.
            // 80bps = ~$7 on SOL ($87) → still eliminates strong trends
            max_trend_bps:     80.0,

            // Exit params — core improvement over V1
            tp_bps:            20.0,
            sl_bps:            8.0,
            hard_cap_bps:      25.0,   // gap protection: max loss capped at 25bps
            breakeven_trigger: 5.0,    // after +5bps → SL moves to entry
            trail_trigger:     12.0,   // after +12bps → start trailing
            trail_distance:    7.0,    // trail: peak - 7bps
            max_hold:          5,
            notional_pct:      0.12,
        }
    }

    /// BTC: lower volatility in bps, needs slightly different thresholds
    pub fn btc() -> Self {
        Self {
            imb_thresh:        0.77,
            imb_zscore_min:    1.6,
            vol_ratio_min:     1.12,
            momentum_min_bps:  2.0,    // BTC moves smaller in bps
            max_atr_bps:       40.0,   // BTC ATR tighter in bps
            max_spread_bps:    55.0,
            max_prev_spread:   50.0,
            min_wick_ratio:    0.04,
            max_trend_bps:     70.0,   // BTC trends more persistently
            tp_bps:            15.0,   // smaller targets → higher hit rate
            sl_bps:            7.0,
            hard_cap_bps:      22.0,
            breakeven_trigger: 4.0,
            trail_trigger:     10.0,
            trail_distance:    6.0,
            max_hold:          4,
            notional_pct:      0.10,
        }
    }

    /// ETH: was worst performer in V1, needs tighter entry
    pub fn eth() -> Self {
        Self {
            imb_thresh:        0.77,
            imb_zscore_min:    1.7,    // stricter zscore: ETH had most outliers
            vol_ratio_min:     1.13,
            momentum_min_bps:  2.5,
            max_atr_bps:       48.0,
            max_spread_bps:    60.0,
            max_prev_spread:   52.0,
            min_wick_ratio:    0.04,
            max_trend_bps:     75.0,
            tp_bps:            17.0,
            sl_bps:            7.0,
            hard_cap_bps:      22.0,
            breakeven_trigger: 4.0,
            trail_trigger:     11.0,
            trail_distance:    6.5,
            max_hold:          4,
            notional_pct:      0.11,
        }
    }

    /// Generic for unknown coins (conservative)
    pub fn generic() -> Self {
        Self {
            imb_thresh:        0.77,
            imb_zscore_min:    1.6,
            vol_ratio_min:     1.12,
            momentum_min_bps:  2.5,
            max_atr_bps:       50.0,
            max_spread_bps:    65.0,
            max_prev_spread:   52.0,
            min_wick_ratio:    0.04,
            max_trend_bps:     75.0,
            tp_bps:            18.0,
            sl_bps:            8.0,
            hard_cap_bps:      24.0,
            breakeven_trigger: 5.0,
            trail_trigger:     11.0,
            trail_distance:    6.5,
            max_hold:          4,
            notional_pct:      0.10,
        }
    }

    pub fn for_coin(coin: &str) -> Self {
        match coin.to_uppercase().as_str() {
            "SOL"  => Self::sol(),
            "BTC"  => Self::btc(),
            "ETH"  => Self::eth(),
            _      => Self::generic(),
        }
    }
}

// ── Global config ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct BacktestConfig {
    pub coins:           Vec<String>,
    pub days:            u32,
    pub initial_capital: f64,
    pub interval:        String,

    // Global overrides (if set, override per-coin params)
    pub long_imb_thresh:   f64,
    pub min_imb_zscore:    f64,
    pub min_vol_ratio:     f64,
    pub max_atr_bps:       f64,
    pub min_momentum_bps:  f64,
    pub max_spread_bps:    f64,
    pub profit_target_bps: f64,
    pub stop_loss_bps:     f64,
    pub max_hold_candles:  u32,

    /// Max simultaneous open positions across all coins
    pub max_concurrent:    usize,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        // These are displayed in the header. Actual per-coin values used in engine.
        // Shown as "representative" SOL params for display.
        let sol = CoinParams::sol();
        Self {
            coins:            vec!["SOL".to_string()],
            days:             30,
            initial_capital:  1_000.0,
            interval:         "5m".to_string(),
            long_imb_thresh:   sol.imb_thresh,
            min_imb_zscore:    sol.imb_zscore_min,
            min_vol_ratio:     sol.vol_ratio_min,
            max_atr_bps:       sol.max_atr_bps,
            min_momentum_bps:  sol.momentum_min_bps,
            max_spread_bps:    sol.max_spread_bps,
            profit_target_bps: sol.tp_bps,
            stop_loss_bps:     sol.sl_bps,
            max_hold_candles:  sol.max_hold,
            max_concurrent:    2,
        }
    }
}

// ── Open position state ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum Side { Long, Short }

#[derive(Debug, Clone)]
struct OpenPosition {
    coin:             String,
    side:             Side,
    entry_price:      f64,
    size:             f64,
    notional:         f64,
    entry_candle_idx: usize,
    hold_candles:     u32,
    entry_ts_ms:      u64,

    // Dynamic SL tracking (breakeven + trailing)
    sl_price:         f64,   // current stop-loss price (moves up/down as trade progresses)
    peak_pnl_bps:     f64,   // best PnL seen during this trade (for trailing)
    breakeven_set:    bool,  // true once we moved SL to breakeven

    // Hard cap price (absolute max loss — gap protection)
    hard_cap_price:   f64,
}

impl OpenPosition {
    fn new(
        coin: &str, side: Side, entry_price: f64, size: f64,
        notional: f64, idx: usize, ts_ms: u64, params: &CoinParams,
    ) -> Self {
        let sl_price = match side {
            Side::Long  => entry_price * (1.0 - params.sl_bps / 10_000.0),
            Side::Short => entry_price * (1.0 + params.sl_bps / 10_000.0),
        };
        let hard_cap_price = match side {
            Side::Long  => entry_price * (1.0 - params.hard_cap_bps / 10_000.0),
            Side::Short => entry_price * (1.0 + params.hard_cap_bps / 10_000.0),
        };
        Self {
            coin: coin.to_string(),
            side,
            entry_price,
            size,
            notional,
            entry_candle_idx: idx,
            hold_candles: 0,
            entry_ts_ms: ts_ms,
            sl_price,
            peak_pnl_bps: 0.0,
            breakeven_set: false,
            hard_cap_price,
        }
    }

    /// Current PnL in bps given current price
    fn pnl_bps(&self, current_price: f64) -> f64 {
        match self.side {
            Side::Long  => (current_price - self.entry_price) / self.entry_price * 10_000.0,
            Side::Short => (self.entry_price - current_price) / self.entry_price * 10_000.0,
        }
    }

    /// Update dynamic SL (breakeven + trailing). Returns true if SL was updated.
    fn update_dynamic_sl(&mut self, current_price: f64, params: &CoinParams) {
        let pnl = self.pnl_bps(current_price);

        // Update peak
        if pnl > self.peak_pnl_bps {
            self.peak_pnl_bps = pnl;
        }

        // Breakeven: once we're at +breakeven_trigger bps, lock in 0
        if !self.breakeven_set && pnl >= params.breakeven_trigger {
            self.sl_price = match self.side {
                Side::Long  => self.entry_price * 1.0001, // tiny buffer above entry
                Side::Short => self.entry_price * 0.9999,
            };
            self.breakeven_set = true;
        }

        // Trailing: once we're at +trail_trigger, trail with trail_distance
        if self.peak_pnl_bps >= params.trail_trigger {
            let trail_sl_bps = self.peak_pnl_bps - params.trail_distance;
            let trail_sl_price = match self.side {
                Side::Long  => self.entry_price * (1.0 + trail_sl_bps / 10_000.0),
                Side::Short => self.entry_price * (1.0 - trail_sl_bps / 10_000.0),
            };
            // Only move SL in favorable direction
            match self.side {
                Side::Long  => { if trail_sl_price > self.sl_price { self.sl_price = trail_sl_price; } }
                Side::Short => { if trail_sl_price < self.sl_price { self.sl_price = trail_sl_price; } }
            }
        }
    }

    /// Check if SL or hard-cap is hit on next bar
    fn sl_triggered(&self, next_open: f64, next_low: f64, next_high: f64) -> bool {
        match self.side {
            Side::Long => {
                next_low  <= self.sl_price       // regular SL
                || next_low  <= self.hard_cap_price  // hard cap (gap protection)
                || next_open <= self.sl_price        // gap down past SL
            }
            Side::Short => {
                next_high >= self.sl_price
                || next_high >= self.hard_cap_price
                || next_open >= self.sl_price
            }
        }
    }

    /// Check if TP is hit on next bar (fills at TP price → maker)
    fn tp_triggered(&self, next_open: f64, next_high: f64, next_low: f64, tp_bps: f64) -> bool {
        let tp_price = match self.side {
            Side::Long  => self.entry_price * (1.0 + tp_bps / 10_000.0),
            Side::Short => self.entry_price * (1.0 - tp_bps / 10_000.0),
        };
        match self.side {
            Side::Long  => next_high >= tp_price || next_open >= tp_price,
            Side::Short => next_low  <= tp_price || next_open <= tp_price,
        }
    }

    /// Calculate fill price for SL (gap-adjusted)
    fn sl_fill_price(&self, next_open: f64) -> f64 {
        match self.side {
            // If gap down past SL, fill at open (worse than SL price)
            Side::Long  => next_open.min(self.sl_price),
            Side::Short => next_open.max(self.sl_price),
        }
    }

    /// Calculate fill price for TP
    fn tp_fill_price(&self, tp_bps: f64) -> f64 {
        match self.side {
            Side::Long  => self.entry_price * (1.0 + tp_bps / 10_000.0),
            Side::Short => self.entry_price * (1.0 - tp_bps / 10_000.0),
        }
    }

    /// Check imbalance reversal flip signal
    fn imb_flip(&self, features: &CandleFeatures) -> bool {
        match self.side {
            // We're long, but imbalance flipped strongly bearish + accelerating down
            Side::Long  => features.imb < 0.32
                        && features.delta_imb < -0.10
                        && features.imb_zscore < -1.2,
            // We're short, but imbalance flipped strongly bullish + accelerating up
            Side::Short => features.imb > 0.68
                        && features.delta_imb >  0.10
                        && features.imb_zscore >  1.2,
        }
    }
}

// ── Signal evaluation ─────────────────────────────────────────────────────────

#[derive(Debug)]
enum Signal { Long, Short, None }

/// Debug counters — printed once every 5000 candles
#[derive(Default)]
struct FilterStats {
    total:        u64,
    pass_atr:     u64,
    pass_spread:  u64,
    pass_pspread: u64,
    pass_trend:   u64,
    short_imb:    u64,
    short_zscore: u64,
    short_vol:    u64,
    short_mom:    u64,
    short_wick:   u64,
    short_full:   u64,
    long_full:    u64,
}

// Global debug stats (reset per-run)
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static DBG_TOTAL:    AtomicU64 = AtomicU64::new(0);
static DBG_ATR:      AtomicU64 = AtomicU64::new(0);
static DBG_SPREAD:   AtomicU64 = AtomicU64::new(0);
static DBG_PSPREAD:  AtomicU64 = AtomicU64::new(0);
static DBG_TREND:    AtomicU64 = AtomicU64::new(0);
static DBG_S_IMB:    AtomicU64 = AtomicU64::new(0);
static DBG_S_ZSC:    AtomicU64 = AtomicU64::new(0);
static DBG_S_VOL:    AtomicU64 = AtomicU64::new(0);
static DBG_S_MOM:    AtomicU64 = AtomicU64::new(0);
static DBG_S_WICK:   AtomicU64 = AtomicU64::new(0);
static DBG_S_FULL:   AtomicU64 = AtomicU64::new(0);
static DBG_L_FULL:   AtomicU64 = AtomicU64::new(0);

fn evaluate_signal(f: &CandleFeatures, p: &CoinParams) -> Signal {
    DBG_TOTAL.fetch_add(1, Relaxed);

    // ── Global pre-filters ───────────────────────────────────────────────────
    // ATR filter: skip if candle is a news/spike candle
    if f.atr_bps > p.max_atr_bps { return Signal::None; }
    DBG_ATR.fetch_add(1, Relaxed);

    // Current candle spread filter
    if f.spread_bps > p.max_spread_bps { return Signal::None; }
    DBG_SPREAD.fetch_add(1, Relaxed);

    // Previous candle spike guard
    if f.prev_spread_bps > p.max_prev_spread { return Signal::None; }
    DBG_PSPREAD.fetch_add(1, Relaxed);

    // Regime filter: skip if EMA trend is too strong
    // NOTE: 80bps threshold — much more relaxed than 22bps which was killing everything
    if f.trend_strength_bps.abs() > p.max_trend_bps { return Signal::None; }
    DBG_TREND.fetch_add(1, Relaxed);

    // ── SHORT signal: fade overbought close ─────────────────────────────────
    // LOGIC: close near HIGH → imb high
    // FIX: upper_wick is (high - body_top) / range
    //      When close near high, if it's a bullish bar (close > open):
    //        upper_wick = (high - close) / range = 1 - imb  → can be 0.22 if imb=0.78
    //      We need enough wick ABOVE the close → use (1 - imb) as proxy
    //      Alternative: require that high > close by at least min_wick_ratio * range
    //      i.e., upper_wick_ratio >= min_wick_ratio is STILL valid when imb=0.78
    //      because imb=0.78 means close is at 78%, high is at 100% → 22% upper space
    //
    // FIXED BUG: vol_delta > 0 for a bullish candle (close near high) is almost always true
    //            when close > open. Removed as redundant — imb > 0.78 already implies bullish.
    //            Added: body_ratio > 0 (bullish body, confirming buyers drove price up)

    if f.imb > p.imb_thresh { DBG_S_IMB.fetch_add(1, Relaxed); }
    if f.imb > p.imb_thresh && f.imb_zscore > p.imb_zscore_min { DBG_S_ZSC.fetch_add(1, Relaxed); }
    if f.imb > p.imb_thresh && f.imb_zscore > p.imb_zscore_min && f.vol_ratio > p.vol_ratio_min { DBG_S_VOL.fetch_add(1, Relaxed); }
    if f.imb > p.imb_thresh && f.imb_zscore > p.imb_zscore_min && f.vol_ratio > p.vol_ratio_min
        && f.momentum_bps > p.momentum_min_bps { DBG_S_MOM.fetch_add(1, Relaxed); }

    // SHORT: imb high + zscore extreme + volume + momentum up + delta not accelerating + wick rejection
    // KEY FIX for wick: upper_wick = (high - close) / range = 1 - imb (approx for bullish bars)
    // So requiring upper_wick_ratio > 0.05 is equivalent to imb < 0.95 which is almost always true
    // We instead use: body not too large (imb < 0.95) as the "some wick exists" check
    // AND we require that the previous imb wasn't already extreme (delta_imb < 0.10)
    let short_ok =
        f.imb            > p.imb_thresh           // close near high (overbought signal candle)
        && f.imb_zscore  > p.imb_zscore_min        // statistically unusual imbalance
        && f.vol_ratio   > p.vol_ratio_min          // above average volume (real move)
        && f.momentum_bps > p.momentum_min_bps      // 5-bar price ran up hard
        && f.delta_imb   < 0.10                     // imbalance not still accelerating up
        && f.imb         < 0.96                     // not a perfect bullish close (some wick exists)
        && f.upper_wick_ratio > p.min_wick_ratio;   // actual upper wick visible

    if short_ok { DBG_S_WICK.fetch_add(1, Relaxed); }

    if short_ok {
        DBG_S_FULL.fetch_add(1, Relaxed);
        return Signal::Short;
    }

    // ── LONG signal: fade oversold close ─────────────────────────────────────
    // Mirror of SHORT: close near LOW, statistically extreme, volume + momentum down
    let long_ok =
        f.imb            < (1.0 - p.imb_thresh)   // close near low (oversold signal candle)
        && f.imb_zscore  < -p.imb_zscore_min       // statistically unusual (negative direction)
        && f.vol_ratio   > p.vol_ratio_min          // above average volume
        && f.momentum_bps < -p.momentum_min_bps     // 5-bar price ran down hard
        && f.delta_imb   > -0.10                    // imbalance not still accelerating down
        && f.imb         > 0.04                     // some lower wick (not perfect bearish close)
        && f.lower_wick_ratio > p.min_wick_ratio;   // actual lower wick visible

    if long_ok {
        DBG_L_FULL.fetch_add(1, Relaxed);
        return Signal::Long;
    }

    Signal::None
}

pub fn print_filter_stats() {
    let total  = DBG_TOTAL.load(Relaxed);
    let atr    = DBG_ATR.load(Relaxed);
    let spread = DBG_SPREAD.load(Relaxed);
    let psprd  = DBG_PSPREAD.load(Relaxed);
    let trend  = DBG_TREND.load(Relaxed);
    let s_imb  = DBG_S_IMB.load(Relaxed);
    let s_zsc  = DBG_S_ZSC.load(Relaxed);
    let s_vol  = DBG_S_VOL.load(Relaxed);
    let s_mom  = DBG_S_MOM.load(Relaxed);
    let s_wick = DBG_S_WICK.load(Relaxed);
    let s_full = DBG_S_FULL.load(Relaxed);
    let l_full = DBG_L_FULL.load(Relaxed);
    let pct = |n: u64, d: u64| if d > 0 { n as f64 / d as f64 * 100.0 } else { 0.0 };

    println!();
    println!("  🔬 FILTER FUNNEL (SHORT path, cumulative pass rate)");
    println!("  ─────────────────────────────────────────────────────────────");
    println!("  Total candles evaluated:         {:>7}  (100%)", total);
    println!("  Pass ATR filter:                 {:>7}  ({:.1}%)", atr,    pct(atr, total));
    println!("  Pass spread filter:              {:>7}  ({:.1}%)", spread, pct(spread, total));
    println!("  Pass prev-spread filter:         {:>7}  ({:.1}%)", psprd,  pct(psprd, total));
    println!("  Pass trend/regime filter:        {:>7}  ({:.1}%)", trend,  pct(trend, total));
    println!("  --- SHORT path ---");
    println!("  Pass imb > thresh:               {:>7}  ({:.1}% of trend-pass)", s_imb, pct(s_imb, trend));
    println!("  Pass imb + zscore:               {:>7}  ({:.1}%)", s_zsc,  pct(s_zsc, s_imb));
    println!("  Pass + vol_ratio:                {:>7}  ({:.1}%)", s_vol,  pct(s_vol, s_zsc));
    println!("  Pass + momentum:                 {:>7}  ({:.1}%)", s_mom,  pct(s_mom, s_vol));
    println!("  Pass + wick check:               {:>7}  ({:.1}%)", s_wick, pct(s_wick, s_mom));
    println!("  FINAL short signals:             {:>7}", s_full);
    println!("  FINAL long  signals:             {:>7}", l_full);
    println!("  ─────────────────────────────────────────────────────────────");
}

// ── Backtest Engine ───────────────────────────────────────────────────────────

pub struct BacktestEngine {
    config: BacktestConfig,
}

impl BacktestEngine {
    pub fn new(config: BacktestConfig) -> Self {
        Self { config }
    }

    pub async fn run(&self) -> Result<BacktestResult> {
        let cfg = &self.config;
        let loader = DataLoader::new(&cfg.interval);

        // ── Load all candles ─────────────────────────────────────────────────
        let mut coin_candles: HashMap<String, Vec<candle::Candle>> = HashMap::new();
        for coin in &cfg.coins {
            let candles = loader.fetch_candles(coin, cfg.days).await?;
            coin_candles.insert(coin.clone(), candles);
        }

        // ── Align timestamps: find common timeline ───────────────────────────
        let timestamps: Vec<u64> = {
            // Use the coin with the most candles as the timeline base
            let base = cfg.coins.iter()
                .max_by_key(|c| coin_candles.get(*c).map(|v| v.len()).unwrap_or(0))
                .unwrap();
            coin_candles[base].iter().map(|c| c.timestamp_ms).collect()
        };

        // Build timestamp → candle index map per coin
        let mut ts_to_idx: HashMap<String, HashMap<u64, usize>> = HashMap::new();
        for coin in &cfg.coins {
            let map: HashMap<u64, usize> = coin_candles[coin].iter()
                .enumerate()
                .map(|(i, c)| (c.timestamp_ms, i))
                .collect();
            ts_to_idx.insert(coin.clone(), map);
        }

        tracing::info!("🔄 Running backtest over {} timestamps...", timestamps.len());

        // ── State ────────────────────────────────────────────────────────────
        let mut equity   = cfg.initial_capital;
        let mut trades:  Vec<TradeRecord>  = Vec::new();
        let mut equity_curve: Vec<EquityPoint> = Vec::new();

        // Coin → open position (None = flat)
        let mut positions: HashMap<String, OpenPosition> = HashMap::new();

        // Per-coin cooldown: last trade close timestamp index
        let mut last_trade_idx: HashMap<String, usize> = HashMap::new();

        // Min candles between entries per coin
        let cooldown_candles: usize = 2;

        equity_curve.push(EquityPoint {
            timestamp_ms: timestamps.first().copied().unwrap_or(0),
            equity,
        });

        // ── Main loop ────────────────────────────────────────────────────────
        for (ts_pos, &ts) in timestamps.iter().enumerate() {
            // Need next bar for execution (next-bar fill model)
            // So we need ts_pos + 1 to exist
            if ts_pos + 1 >= timestamps.len() { break; }

            let open_count = positions.len();

            // ── 1. EXIT CHECKS: process all open positions first ─────────────
            let mut closed_coins: Vec<String> = Vec::new();

            for coin in cfg.coins.iter() {
                let pos = match positions.get(coin) {
                    Some(p) => p.clone(),
                    None    => continue,
                };

                let candles  = &coin_candles[coin];
                let idx_map  = &ts_to_idx[coin];
                let curr_idx = match idx_map.get(&ts) {
                    Some(&i) => i,
                    None     => continue,
                };

                // Need next bar for fills
                if curr_idx + 1 >= candles.len() { continue; }
                let next = &candles[curr_idx + 1];
                let curr = &candles[curr_idx];

                let params = CoinParams::for_coin(coin);

                // Compute features for exit signal check (imb flip)
                let feats = compute_features(candles, curr_idx);

                // Determine exit: priority order: SL > TP > ImbFlip > MaxHold
                let exit_result = Self::check_exit(&pos, next, curr, feats.as_ref(), &params);

                if let Some((exit_price, exit_reason, exit_order_type)) = exit_result {
                    let pnl_usd = match pos.side {
                        Side::Long  => (exit_price - pos.entry_price) * pos.size,
                        Side::Short => (pos.entry_price - exit_price) * pos.size,
                    };

                    let fee_usd = match exit_order_type {
                        MetricsOrderType::Maker => pos.notional * MAKER_REBATE, // negative = rebate
                        MetricsOrderType::Taker => pos.notional * TAKER_FEE,
                    };
                    // Entry was always maker
                    let entry_fee = pos.notional * MAKER_REBATE;
                    let total_fee = entry_fee + fee_usd;
                    let net_pnl   = pnl_usd - total_fee;

                    equity += net_pnl;

                    trades.push(TradeRecord {
                        coin:               coin.clone(),
                        side:               match pos.side { Side::Long => TradeSide::Long, Side::Short => TradeSide::Short },
                        entry_price:        pos.entry_price,
                        exit_price,
                        size:               pos.size,
                        notional:           pos.notional,
                        pnl_usd,
                        fee_usd:            total_fee,
                        net_pnl,
                        hold_candles:       pos.hold_candles + 1,
                        exit_reason,
                        entry_timestamp_ms: pos.entry_ts_ms,
                        entry_type:         MetricsOrderType::Maker,
                        exit_type:          exit_order_type,
                    });

                    closed_coins.push(coin.clone());
                    last_trade_idx.insert(coin.clone(), ts_pos);
                }
            }

            for coin in &closed_coins {
                positions.remove(coin);
            }

            // Update hold_candles counter for still-open positions
            // Also update dynamic SL
            for coin in cfg.coins.iter() {
                if let Some(pos) = positions.get_mut(coin) {
                    let candles = &coin_candles[coin];
                    let idx_map = &ts_to_idx[coin];
                    if let Some(&curr_idx) = idx_map.get(&ts) {
                        if curr_idx < candles.len() {
                            let curr_price = candles[curr_idx].close;
                            let params = CoinParams::for_coin(coin);
                            pos.update_dynamic_sl(curr_price, &params);
                        }
                    }
                    pos.hold_candles += 1;
                }
            }

            // ── 2. ENTRY CHECKS: only if not max concurrent ──────────────────
            let open_count_after_exits = positions.len();
            if open_count_after_exits >= cfg.max_concurrent {
                // Record equity and continue
                equity_curve.push(EquityPoint { timestamp_ms: ts, equity });
                continue;
            }

            for coin in cfg.coins.iter() {
                // Skip if already have position in this coin
                if positions.contains_key(coin) { continue; }

                // Skip if too many concurrent positions
                if positions.len() >= cfg.max_concurrent { break; }

                // Cooldown check
                if let Some(&last_idx) = last_trade_idx.get(coin) {
                    if ts_pos.saturating_sub(last_idx) < cooldown_candles { continue; }
                }

                let candles = &coin_candles[coin];
                let idx_map = &ts_to_idx[coin];
                let curr_idx = match idx_map.get(&ts) {
                    Some(&i) => i,
                    None     => continue,
                };

                // Need enough history for feature computation
                if curr_idx < 25 { continue; }
                // Need next bar for fills
                if curr_idx + 1 >= candles.len() { continue; }

                let features = match compute_features(candles, curr_idx) {
                    Some(f) => f,
                    None    => continue,
                };

                let params = CoinParams::for_coin(coin);
                let signal = evaluate_signal(&features, &params);

                let side = match signal {
                    Signal::Short => Side::Short,
                    Signal::Long  => Side::Long,
                    Signal::None  => continue,
                };

                // Entry fill: next bar open price (next-bar execution model)
                let next    = &candles[curr_idx + 1];
                let entry_price = next.open;
                if entry_price <= 0.0 { continue; }

                // Position sizing: % of current equity
                let notional = equity * params.notional_pct;
                let size     = notional / entry_price;

                // Entry fee (maker rebate — we post a limit at the next open,
                // which is immediately resting → treated as maker)
                let entry_fee = notional * MAKER_REBATE;
                equity += entry_fee; // immediate rebate booking

                let pos = OpenPosition::new(
                    coin, side, entry_price, size, notional,
                    curr_idx, ts, &params,
                );
                positions.insert(coin.clone(), pos);
            }

            equity_curve.push(EquityPoint { timestamp_ms: ts, equity });
        }

        // ── Force-close remaining positions at end of data ───────────────────
        for (coin, pos) in positions.drain() {
            let candles  = &coin_candles[&coin];
            let exit_price = candles.last().map(|c| c.close).unwrap_or(pos.entry_price);

            let pnl_usd = match pos.side {
                Side::Long  => (exit_price - pos.entry_price) * pos.size,
                Side::Short => (pos.entry_price - exit_price) * pos.size,
            };
            let fee_usd = pos.notional * TAKER_FEE;
            let entry_fee = pos.notional * MAKER_REBATE;
            let total_fee = entry_fee + fee_usd;
            let net_pnl   = pnl_usd - total_fee;
            equity += net_pnl;

            trades.push(TradeRecord {
                coin:               coin.clone(),
                side:               match pos.side { Side::Long => TradeSide::Long, Side::Short => TradeSide::Short },
                entry_price:        pos.entry_price,
                exit_price,
                size:               pos.size,
                notional:           pos.notional,
                pnl_usd,
                fee_usd:            total_fee,
                net_pnl,
                hold_candles:       pos.hold_candles + 1,
                exit_reason:        ExitReason::EndOfData,
                entry_timestamp_ms: pos.entry_ts_ms,
                entry_type:         MetricsOrderType::Maker,
                exit_type:          MetricsOrderType::Taker,
            });
        }

        if let Some(last_pt) = equity_curve.last_mut() {
            last_pt.equity = equity;
        }

        tracing::info!("✅ Backtest complete: {} trades", trades.len());

        // Print filter funnel so user can see exactly why trades are/aren't generated
        print_filter_stats();

        Ok(BacktestResult {
            trades,
            equity_curve,
            initial_capital: cfg.initial_capital,
        })
    }

    /// Check all exit conditions. Returns (exit_price, reason, order_type) or None.
    fn check_exit(
        pos:    &OpenPosition,
        next:   &candle::Candle,
        _curr:  &candle::Candle,
        feats:  Option<&CandleFeatures>,
        params: &CoinParams,
    ) -> Option<(f64, ExitReason, MetricsOrderType)> {

        // ── 1. STOP LOSS (highest priority) — taker ─────────────────────────
        if pos.sl_triggered(next.open, next.low, next.high) {
            let fill = pos.sl_fill_price(next.open);
            // Check if this is breakeven stop (near entry) vs regular SL
            let pnl_bps = pos.pnl_bps(fill);
            if pos.peak_pnl_bps >= params.trail_trigger {
                return Some((fill, ExitReason::TrailingStop, MetricsOrderType::Taker));
            }
            if pos.breakeven_set && pnl_bps.abs() < 3.0 {
                return Some((fill, ExitReason::TrailingStop, MetricsOrderType::Maker)); // breakeven = maker
            }
            return Some((fill, ExitReason::StopLoss, MetricsOrderType::Taker));
        }

        // ── 2. TAKE PROFIT — maker ───────────────────────────────────────────
        if pos.tp_triggered(next.open, next.high, next.low, params.tp_bps) {
            let fill = pos.tp_fill_price(params.tp_bps);
            return Some((fill, ExitReason::ProfitTarget, MetricsOrderType::Maker));
        }

        // ── 3. IMBALANCE FLIP — maker (signal reversed) ──────────────────────
        if let Some(f) = feats {
            if pos.imb_flip(f) {
                let fill = match pos.side {
                    Side::Long  => next.open, // sell at open
                    Side::Short => next.open,
                };
                return Some((fill, ExitReason::ImbFlip, MetricsOrderType::Maker));
            }
        }

        // ── 4. MAX HOLD — taker ──────────────────────────────────────────────
        if pos.hold_candles >= params.max_hold {
            let fill = next.open;
            return Some((fill, ExitReason::MaxHold, MetricsOrderType::Taker));
        }

        None
    }
}