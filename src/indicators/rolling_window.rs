//! Generic rolling window — fixed capacity, O(1) push
//! Dipakai oleh semua indicators untuk menyimpan history

use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct RollingWindow<T> {
    data: VecDeque<T>,
    capacity: usize,
}

impl<T: Copy> RollingWindow<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            data: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Push nilai baru. Kalau sudah penuh, nilai terlama dibuang.
    pub fn push(&mut self, value: T) {
        if self.data.len() == self.capacity {
            self.data.pop_front();
        }
        self.data.push_back(value);
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_full(&self) -> bool {
        self.data.len() == self.capacity
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn latest(&self) -> Option<T> {
        self.data.back().copied()
    }

    pub fn oldest(&self) -> Option<T> {
        self.data.front().copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.data.iter()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

impl RollingWindow<f64> {
    pub fn sum(&self) -> f64 {
        self.data.iter().sum()
    }

    pub fn mean(&self) -> Option<f64> {
        if self.data.is_empty() {
            return None;
        }
        Some(self.sum() / self.data.len() as f64)
    }

    pub fn std_dev(&self) -> Option<f64> {
        let mean = self.mean()?;
        if self.data.len() < 2 {
            return None;
        }
        let variance = self.data.iter()
            .map(|x| (x - mean).powi(2))
            .sum::<f64>() / (self.data.len() - 1) as f64;
        Some(variance.sqrt())
    }

    pub fn min(&self) -> Option<f64> {
        self.data.iter().cloned().reduce(f64::min)
    }

    pub fn max(&self) -> Option<f64> {
        self.data.iter().cloned().reduce(f64::max)
    }

    /// Z-score normalization dari latest value
    pub fn z_score(&self) -> Option<f64> {
        let mean = self.mean()?;
        let std = self.std_dev()?;
        let latest = self.latest()?;
        if std < 1e-10 { return Some(0.0); }
        Some((latest - mean) / std)
    }
}

#[derive(Debug, Clone)]
pub struct TimestampedValue {
    pub value: f64,
    pub timestamp_ms: u64,
}

/// Rolling window dengan timestamp — untuk rate calculations
#[derive(Debug, Clone)]
pub struct TimedWindow {
    data: VecDeque<TimestampedValue>,
    capacity: usize,
    /// Time window in milliseconds
    window_ms: u64,
}

impl TimedWindow {
    pub fn new(capacity: usize, window_ms: u64) -> Self {
        Self {
            data: VecDeque::with_capacity(capacity),
            capacity,
            window_ms,
        }
    }

    pub fn push(&mut self, value: f64, timestamp_ms: u64) {
        // Buang data yang sudah terlalu lama
        let cutoff = timestamp_ms.saturating_sub(self.window_ms);
        while self.data.front().map(|v| v.timestamp_ms < cutoff).unwrap_or(false) {
            self.data.pop_front();
        }
        // Buang kalau kapasitas penuh
        if self.data.len() == self.capacity {
            self.data.pop_front();
        }
        self.data.push_back(TimestampedValue { value, timestamp_ms });
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Sum semua values dalam window
    pub fn sum(&self) -> f64 {
        self.data.iter().map(|v| v.value).sum()
    }

    /// Rate per second: sum / elapsed_seconds
    pub fn rate_per_second(&self) -> f64 {
        if self.data.len() < 2 { return 0.0; }
        let oldest_ts = self.data.front().unwrap().timestamp_ms;
        let newest_ts = self.data.back().unwrap().timestamp_ms;
        let elapsed_s = (newest_ts - oldest_ts) as f64 / 1000.0;
        if elapsed_s < 1e-6 { return 0.0; }
        self.sum() / elapsed_s
    }

    /// Count events per second
    pub fn count_per_second(&self) -> f64 {
        if self.data.len() < 2 { return 0.0; }
        let oldest_ts = self.data.front().unwrap().timestamp_ms;
        let newest_ts = self.data.back().unwrap().timestamp_ms;
        let elapsed_s = (newest_ts - oldest_ts) as f64 / 1000.0;
        if elapsed_s < 1e-6 { return 0.0; }
        self.data.len() as f64 / elapsed_s
    }
}