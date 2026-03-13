/// All tradeable perp coins on HyperLiquid (top by volume)
pub const TOP_COINS: &[&str] = &[
    "BTC", "ETH", "SOL", "ARB", "AVAX",
    "DOGE", "BNB", "MATIC", "OP", "LINK",
];

/// Default coins for development/testing
pub const DEFAULT_COINS: &[&str] = &[
    "BTC", "ETH", "SOL",
];

/// Channel buffer sizes
pub const EVENT_CHANNEL_BUFFER: usize = 65_536;
pub const WS_CHANNEL_BUFFER: usize = 65_536;

/// WebSocket settings
pub const WS_PING_INTERVAL_SECS: u64 = 20;
pub const WS_RECONNECT_BASE_MS: u64 = 500;
pub const WS_RECONNECT_MAX_MS: u64 = 30_000;

/// Summary print interval
pub const SUMMARY_INTERVAL_SECS: u64 = 5;