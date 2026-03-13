/// hft/mod.rs

pub mod feed;
pub mod features;
pub mod signal;
pub mod paper_engine;
pub mod performance;

pub use feed::{BinanceFeed, FeedEvent, L2Snapshot};
pub use features::{MicroFeatures, FeatureState, compute_features};
pub use signal::{HftSignal, HftCoinParams, SignalGenerator};
pub use paper_engine::HftPaperEngine;
pub use performance::PerfTracker;