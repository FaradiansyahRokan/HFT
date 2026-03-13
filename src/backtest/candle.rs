/// candle.rs — Candle data structures + institutional-grade feature extraction
///
/// Features computed per candle:
///   - Imbalance proxy    : (close - low) / (high - low)  →  analog LOB imbalance
///   - EMA trend          : EMA-8 vs EMA-21  →  regime filter
///   - ATR volatility     : True Range(14) in bps  →  filter news/spike candles
///   - Volume ratio       : current / rolling-20 avg  →  volume confirmation
///   - IMB z-score        : statistical significance filter
///   - Momentum           : 5-candle price change in bps
///   - OFI proxy          : order flow imbalance via body+wick decomposition

#[derive(Debug, Clone)]
pub struct Candle {
    pub timestamp_ms: u64,
    pub open:         f64,
    pub high:         f64,
    pub low:          f64,
    pub close:        f64,
    pub volume:       f64,
    pub num_trades:   u64,
}

/// Full feature snapshot per candle — analogous to FeatureSnapshot in live system
#[derive(Debug, Clone)]
pub struct CandleFeatures {
    // ── Core imbalance ───────────────────────────────────────────────────────
    /// (close - low) / (high - low) → 0=bearish close, 1=bullish close
    pub imb: f64,
    /// imb - prev_imb: acceleration of imbalance
    pub delta_imb: f64,
    /// Z-score of imb over 20-candle rolling window
    pub imb_zscore: f64,

    // ── Price action ─────────────────────────────────────────────────────────
    /// close - prev_close (raw dollar velocity)
    pub velocity: f64,
    /// 5-candle momentum in basis points
    pub momentum_bps: f64,
    /// Current close price
    pub mid: f64,

    // ── Volume / pressure ────────────────────────────────────────────────────
    /// Volume × body_ratio: positive = buy pressure, negative = sell pressure
    pub vol_delta: f64,
    /// current_volume / avg_20_volume: > 1.0 = above average activity
    pub vol_ratio: f64,

    // ── Volatility regime ────────────────────────────────────────────────────
    /// ATR(14) as percentage of price in bps — filter spike/news candles
    pub atr_bps: f64,
    /// (high - low) / close in bps — instantaneous range of THIS candle
    pub spread_bps: f64,
    /// (high - low) / close in bps of the PREVIOUS candle — pre-signal range
    pub prev_spread_bps: f64,

    // ── Trend ────────────────────────────────────────────────────────────────
    /// EMA-8 of close
    pub ema_fast: f64,
    /// EMA-21 of close
    pub ema_slow: f64,
    /// ema_fast > ema_slow → bullish regime
    pub trend_up: bool,
    /// (ema_fast - ema_slow) / ema_slow in bps — trend strength
    pub trend_strength_bps: f64,

    // ── Candle structure ─────────────────────────────────────────────────────
    /// Upper wick ratio: (high - max(open,close)) / (high - low)
    /// High upper wick on bullish candle = rejection at high (bearish signal)
    pub upper_wick_ratio: f64,
    /// Lower wick ratio: (min(open,close) - low) / (high - low)
    /// High lower wick on bearish candle = rejection at low (bullish signal)
    pub lower_wick_ratio: f64,
}

// ── Internal helpers ─────────────────────────────────────────────────────────

/// Streaming EMA over candles[0..=idx].close with 3× warmup period
fn ema_at(candles: &[Candle], idx: usize, period: usize) -> f64 {
    let warmup = (period * 3).min(idx);
    let start  = idx.saturating_sub(warmup);
    let k      = 2.0 / (period as f64 + 1.0);
    let mut ema = candles[start].close;
    for i in (start + 1)..=idx {
        ema = candles[i].close * k + ema * (1.0 - k);
    }
    ema
}

/// Average True Range over `period` candles ending at `idx`, in bps
fn atr_bps_at(candles: &[Candle], idx: usize, period: usize) -> f64 {
    if idx < 1 { return 0.0; }
    let start = idx.saturating_sub(period);
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    for i in (start + 1)..=idx {
        let tr = (candles[i].high - candles[i].low)
            .max((candles[i].high - candles[i - 1].close).abs())
            .max((candles[i].low  - candles[i - 1].close).abs());
        sum += tr;
        count += 1;
    }
    if count == 0 || candles[idx].close <= 1e-10 { return 0.0; }
    (sum / count as f64) / candles[idx].close * 10_000.0
}

/// Compute imbalance proxy for a single candle
pub fn imb_of(c: &Candle) -> f64 {
    let r = c.high - c.low;
    if r < 1e-10 { 0.5 } else { (c.close - c.low) / r }
}

// ── Public API ───────────────────────────────────────────────────────────────

/// Compute all features for candles[idx].
/// Requires idx >= 25 (enough history for EMA-21 warmup + ATR).
pub fn compute_features(candles: &[Candle], idx: usize) -> Option<CandleFeatures> {
    if idx < 25 { return None; }

    let c    = &candles[idx];
    let prev = &candles[idx - 1];

    // ── Imbalance ────────────────────────────────────────────────────────────
    let imb      = imb_of(c);
    let prev_imb = imb_of(prev);
    let delta_imb = imb - prev_imb;

    // IMB Z-score (rolling 20)
    let ws = idx.saturating_sub(20);
    let window: Vec<f64> = candles[ws..=idx].iter().map(imb_of).collect();
    let n    = window.len() as f64;
    let mean = window.iter().sum::<f64>() / n;
    let var  = window.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
    let std  = var.sqrt();
    let imb_zscore = if std > 1e-10 { (imb - mean) / std } else { 0.0 };

    // ── Price action ─────────────────────────────────────────────────────────
    let velocity = c.close - prev.close;

    let lb_idx      = idx.saturating_sub(5);
    let momentum_bps = if candles[lb_idx].close > 1e-10 {
        (c.close - candles[lb_idx].close) / candles[lb_idx].close * 10_000.0
    } else { 0.0 };

    // ── Volume ───────────────────────────────────────────────────────────────
    let range      = c.high - c.low;
    let body       = c.close - c.open;
    let body_ratio = if range > 1e-10 { body / range } else { 0.0 };
    let vol_delta  = c.volume * body_ratio;

    let vol_window = &candles[idx.saturating_sub(20)..idx];
    let avg_vol    = if vol_window.is_empty() {
        c.volume
    } else {
        vol_window.iter().map(|x| x.volume).sum::<f64>() / vol_window.len() as f64
    };
    let vol_ratio = if avg_vol > 1e-10 { c.volume / avg_vol } else { 1.0 };

    // ── Volatility ───────────────────────────────────────────────────────────
    let spread_bps = if c.close > 1e-10 { range / c.close * 10_000.0 } else { 0.0 };
    let atr_bps    = atr_bps_at(candles, idx, 14);

    // Previous candle spread — used to detect if the signal candle itself is the spike
    let prev_range       = prev.high - prev.low;
    let prev_spread_bps  = if prev.close > 1e-10 { prev_range / prev.close * 10_000.0 } else { 0.0 };

    // ── Trend ────────────────────────────────────────────────────────────────
    let ema_fast = ema_at(candles, idx, 8);
    let ema_slow = ema_at(candles, idx, 21);
    let trend_up = ema_fast > ema_slow;
    let trend_strength_bps = if ema_slow > 1e-10 {
        (ema_fast - ema_slow) / ema_slow * 10_000.0
    } else { 0.0 };

    // ── Candle structure: wick ratios ─────────────────────────────────────────
    let body_top    = c.open.max(c.close);
    let body_bottom = c.open.min(c.close);
    let upper_wick_ratio = if range > 1e-10 { (c.high - body_top)    / range } else { 0.0 };
    let lower_wick_ratio = if range > 1e-10 { (body_bottom - c.low)  / range } else { 0.0 };

    Some(CandleFeatures {
        imb,
        delta_imb,
        imb_zscore,
        velocity,
        momentum_bps,
        mid: c.close,
        vol_delta,
        vol_ratio,
        spread_bps,
        prev_spread_bps,
        atr_bps,
        ema_fast,
        ema_slow,
        trend_up,
        trend_strength_bps,
        upper_wick_ratio,
        lower_wick_ratio,
    })
}