//! Risk Limits — semua parameter risk yang bisa dikonfigurasi

#[derive(Debug, Clone)]
pub struct RiskLimits {
    // ── Position Limits ───────────────────────────────────────────────────────
    /// Max size per single order (base asset, e.g. BTC)
    pub max_order_size: f64,
    /// Max net position per coin (base asset)
    pub max_position_size: f64,
    /// Max total notional exposure semua coins (USD)
    pub max_total_notional_usd: f64,

    // ── Loss Limits ───────────────────────────────────────────────────────────
    /// Max daily loss (USD) — trigger halt
    pub max_daily_loss_usd: f64,
    /// Max drawdown dari peak equity (fraction, e.g. 0.05 = 5%)
    pub max_drawdown_fraction: f64,
    /// Max loss per single trade (USD)
    pub max_loss_per_trade_usd: f64,

    // ── Order Rate Limits ─────────────────────────────────────────────────────
    /// Max orders per second
    pub max_orders_per_second: u32,
    /// Max open orders sekaligus per coin
    pub max_open_orders_per_coin: u32,
    /// Max total open orders
    pub max_total_open_orders: u32,

    // ── Price Sanity ──────────────────────────────────────────────────────────
    /// Max slippage dari mid price (fraction, e.g. 0.001 = 0.1%)
    pub max_price_slippage: f64,
    /// Min order size (base asset)
    pub min_order_size: f64,

    // ── Circuit Breakers ──────────────────────────────────────────────────────
    /// Halt trading jika spread > N bps
    pub max_spread_bps: f64,
    /// Halt trading jika volatility (short_volatility feature) > threshold
    pub max_volatility_threshold: f64,

    // ── Leverage ──────────────────────────────────────────────────────────────
    pub max_leverage: f64,
}

impl RiskLimits {
    /// Conservative limits untuk awal development
    pub fn conservative() -> Self {
        Self {
            max_order_size:           0.01,    // 0.01 BTC per order
            max_position_size:        0.05,    // max 0.05 BTC position
            max_total_notional_usd:   5_000.0, // max $5k total exposure
            max_daily_loss_usd:       100.0,   // halt setelah rugi $100
            max_drawdown_fraction:    0.02,    // halt setelah 2% drawdown
            max_loss_per_trade_usd:   20.0,    // max $20 loss per trade
            max_orders_per_second:    5,
            max_open_orders_per_coin: 3,
            max_total_open_orders:    10,
            max_price_slippage:       0.001,   // max 0.1% slippage
            min_order_size:           0.001,   // min 0.001 BTC
            max_spread_bps:           5.0,     // halt jika spread > 5bps
            max_volatility_threshold: 50.0,    // halt jika volatile
            max_leverage:             3.0,
        }
    }

    /// Normal trading limits
    pub fn normal() -> Self {
        Self {
            max_order_size:           0.1,
            max_position_size:        0.5,
            max_total_notional_usd:   50_000.0,
            max_daily_loss_usd:       500.0,
            max_drawdown_fraction:    0.05,
            max_loss_per_trade_usd:   100.0,
            max_orders_per_second:    20,
            max_open_orders_per_coin: 10,
            max_total_open_orders:    50,
            max_price_slippage:       0.002,
            min_order_size:           0.001,
            max_spread_bps:           10.0,
            max_volatility_threshold: 100.0,
            max_leverage:             5.0,
        }
    }
}

impl Default for RiskLimits {
    fn default() -> Self { Self::conservative() }
}