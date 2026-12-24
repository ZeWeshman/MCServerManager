//! Small rolling history of tick stats, so front-ends can show a trend
//! (sparkline) instead of just the latest instantaneous value.

use std::collections::VecDeque;

/// Downsampled MSPT/TPS history. The mod pushes roughly one tick message
/// per real Minecraft tick (~20/sec), far denser than useful for a
/// sparkline - this averages incoming samples into ~1 point/second buckets.
#[derive(Debug, Clone)]
pub struct TickHistory {
    mspt: VecDeque<f64>,
    tps: VecDeque<f64>,
    maxlen: usize,
    samples_per_point: usize,
    bucket_mspt: Vec<f64>,
    bucket_tps: Vec<f64>,
}

impl Default for TickHistory {
    fn default() -> Self {
        Self::new(120, 20)
    }
}

impl TickHistory {
    pub fn new(maxlen: usize, samples_per_point: usize) -> Self {
        Self {
            mspt: VecDeque::new(),
            tps: VecDeque::new(),
            maxlen,
            samples_per_point: samples_per_point.max(1),
            bucket_mspt: Vec::new(),
            bucket_tps: Vec::new(),
        }
    }

    pub fn record(&mut self, mspt: f64, tps: f64) {
        self.bucket_mspt.push(mspt);
        self.bucket_tps.push(tps);
        if self.bucket_mspt.len() >= self.samples_per_point {
            let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
            push_capped(&mut self.mspt, avg(&self.bucket_mspt), self.maxlen);
            push_capped(&mut self.tps, avg(&self.bucket_tps), self.maxlen);
            self.bucket_mspt.clear();
            self.bucket_tps.clear();
        }
    }

    pub fn clear(&mut self) {
        self.mspt.clear();
        self.tps.clear();
        self.bucket_mspt.clear();
        self.bucket_tps.clear();
    }

    pub fn mspt(&self) -> Vec<f64> {
        self.mspt.iter().copied().collect()
    }

    pub fn tps(&self) -> Vec<f64> {
        self.tps.iter().copied().collect()
    }

    pub fn len(&self) -> usize {
        self.tps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tps.is_empty()
    }
}

fn push_capped(buf: &mut VecDeque<f64>, value: f64, maxlen: usize) {
    if buf.len() == maxlen {
        buf.pop_front();
    }
    buf.push_back(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averages_samples_into_points_and_caps_length() {
        let mut h = TickHistory::new(3, 2);
        h.record(10.0, 20.0);
        assert!(h.is_empty(), "one sample is still a partial bucket");
        h.record(20.0, 18.0);
        assert_eq!((h.mspt(), h.tps()), (vec![15.0], vec![19.0]));
        for i in 0..10 {
            h.record(i as f64, 20.0);
        }
        assert_eq!(h.len(), 3);
        h.clear();
        assert!(h.is_empty());
    }
}
