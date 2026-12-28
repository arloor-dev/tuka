use crate::{Error, Result};

#[derive(Default, Debug, Clone, Copy)]
pub struct Limits {
    pub context: u64,
    pub input: u64,
    pub output: u64,
    pub override_input: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub input: Option<u64>,
    pub output: u64,
    pub threshold: u64,
}

impl Limits {
    pub fn resolve(self, output: u64, ratio: f64, fallback: u64) -> Budget {
        let input = [self.context, self.input, self.override_input]
            .into_iter()
            .filter(|v| *v > 0)
            .min();
        let threshold = match input {
            Some(n) if ratio > 0.0 && ratio.is_finite() && fallback > 0 => {
                ((n as f64 * ratio) as u64).max(1)
            }
            _ => fallback,
        };
        Budget {
            input,
            output: if self.output > 0 {
                output.min(self.output)
            } else {
                output
            },
            threshold,
        }
    }
}

impl Budget {
    /// Measured after provider input normalization including tools, media,
    /// one-use tail and safety margin. Historical usage is not an input.
    pub fn should_compact(&self, measured: u64) -> bool {
        self.threshold > 0 && measured >= self.threshold
    }
    pub fn preflight(&self, measured: u64) -> Result<()> {
        if self.input.is_some_and(|limit| measured > limit) {
            Err(Error::Budget)
        } else {
            Ok(())
        }
    }
}
