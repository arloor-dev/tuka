use serde::{Deserialize, Serialize};

/// Missing counters differ from a measured zero. Never add reasoning to
/// output, or cached input to total input, a second time.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub total: Option<u64>,
    pub reasoning: Option<u64>,
    pub uncached: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub billed_units: Option<u64>,
}

impl Usage {
    pub fn add(&mut self, other: Self) {
        fn sum(dst: &mut Option<u64>, value: Option<u64>) {
            if let Some(n) = value {
                *dst = Some(dst.unwrap_or(0).saturating_add(n));
            }
        }
        sum(&mut self.input, other.input);
        sum(&mut self.output, other.output);
        sum(
            &mut self.total,
            other
                .total
                .or_else(|| Some(other.input?.saturating_add(other.output?))),
        );
        sum(&mut self.reasoning, other.reasoning);
        sum(&mut self.uncached, other.uncached);
        sum(&mut self.cache_read, other.cache_read);
        sum(&mut self.cache_write, other.cache_write);
        sum(&mut self.billed_units, other.billed_units);
    }
}
