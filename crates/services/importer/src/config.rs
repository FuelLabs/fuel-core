#[derive(Debug, Clone)]
pub struct Config {
    /// Maximum on-chain blocks ahead of the slowest import-result subscriber.
    /// Each committed block holds one permit until every subscriber finishes
    /// processing (see fuel-core#1579). A value of `1` keeps the off-chain index
    /// within one block of on-chain; larger values trade gap for sync throughput.
    pub max_block_notify_buffer: usize,
    pub metrics: bool,
}

impl Config {
    pub fn new(metrics: bool) -> Self {
        Self {
            max_block_notify_buffer: 1,
            metrics,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::new(false)
    }
}
