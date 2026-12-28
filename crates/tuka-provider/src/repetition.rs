//! Stop a degenerate stream before it can become durable history. Analyze
//! visible text and reasoning independently. Tool JSON and fenced code are
//! opaque, and no sample of a user's output enters the error.
use tuka_runtime::{Error, Generation, Preview, Result, message::Content};

#[derive(Default)]
pub(crate) struct Guard {
    text: Detector,
    thought: Detector,
}
impl Guard {
    pub fn observe(&mut self, value: &Preview) -> Result<()> {
        match value {
            Preview::Text(t) => self.text.feed(t)?,
            Preview::Reasoning(t) => self.thought.feed(t)?,
            Preview::Tool { .. } | Preview::Reset => *self = Self::default(),
        }
        Ok(())
    }

    /// A provider can return only a terminal item, or replace the deltas
    /// with a canonical final answer. Inspect those items before dispatch.
    pub fn finish(result: &Generation) -> Result<()> {
        for block in &result.blocks {
            if let Content::Text(s) | Content::Reasoning(s) = &block.content {
                Detector::default().feed(s)?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Detector {
    window: Vec<char>,
    line: Vec<char>,
    fence: Option<(char, usize)>,
    stride: usize,
}

impl Detector {
    fn feed(&mut self, delta: &str) -> Result<()> {
        for ch in delta.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                let fenced = self.fence.is_some();
                self.boundary();
                self.line.clear();
                if fenced || self.fence.is_some() {
                    continue;
                }
            } else if self.line.len() <= 128 {
                self.line.push(ch)
            }
            if self.fence.is_some() {
                continue;
            }
            self.window.push(ch);
            if self.window.len() > 6144 {
                self.window.drain(..self.window.len() - 4096);
            }
            self.stride += 1;
            if ch == '\n' || self.stride == 32 {
                self.stride = 0;
                if self.repeated() {
                    return Err(Error::Repetition);
                }
            }
        }
        Ok(())
    }

    fn boundary(&mut self) {
        if self.line.len() > 128 {
            return;
        }
        let indent = self.line.iter().take(3).take_while(|c| **c == ' ').count();
        let rest = &self.line[indent..];
        let Some(&ch @ ('`' | '~')) = rest.first() else {
            return;
        };
        let len = rest.iter().take_while(|c| **c == ch).count();
        if len < 3 {
            return;
        }
        let info = &rest[len..];
        match self.fence {
            Some((c, n)) if c == ch && len >= n && info.iter().all(|c| matches!(c, ' ' | '\t')) => {
                self.fence = None
            }
            None if ch == '~' || !info.contains(&ch) => self.fence = Some((ch, len)),
            _ => return,
        }
        self.window.clear();
        self.stride = 0;
    }

    fn repeated(&self) -> bool {
        let s = &self.window;
        let n = s.len();
        if n < 120 {
            return false;
        }
        // The shortest suffix with eight letters/digits and three distinct
        // non-space characters is also a lower bound on all eligible periods.
        let mut distinct = ['\0'; 3];
        let (mut count, mut letters) = (0, 0);
        let max = 600.min(n / 5);
        let mut first = None;
        for (i, &ch) in s.iter().rev().take(max).enumerate() {
            if ch.is_whitespace() {
                continue;
            }
            if ch.is_alphanumeric() {
                letters += 1
            }
            if count < 3 && !distinct[..count].contains(&ch) {
                distinct[count] = ch;
                count += 1
            }
            if count == 3 && letters >= 8 {
                first = Some((i + 1).max(16));
                break;
            }
        }
        let Some(first) = first else { return false };
        for size in first..=max {
            let copies = if size < 24 { 8 } else { 5 };
            if n < size * copies || s[n - 1] != s[n - 1 - size] || s[n - size] != s[n - 2 * size] {
                continue;
            }
            let span = &s[n - size * copies..];
            if span[..span.len() - size] == span[size..] {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignores_fences_and_arguments_but_stops_split_reasoning() {
        let mut guard = Guard::default();
        let line = "I keep revisiting the very same idea again.\n";
        guard.observe(&Preview::Text("  ``".into())).unwrap();
        guard
            .observe(&Preview::Text(format!("`rust\n{}  ```\n", line.repeat(20))))
            .unwrap();
        for _ in 0..4 {
            guard.observe(&Preview::Reasoning(line.into())).unwrap()
        }
        guard
            .observe(&Preview::Tool {
                index: 0,
                name: "Write".into(),
                arguments: line.repeat(10),
            })
            .unwrap();
        for _ in 0..4 {
            guard.observe(&Preview::Reasoning(line.into())).unwrap()
        }
        assert_eq!(
            guard.observe(&Preview::Reasoning(line.into())),
            Err(Error::Repetition)
        );
        guard.observe(&Preview::Reset).unwrap();
        guard
            .observe(&Preview::Text("=========\n".repeat(80)))
            .unwrap();
        assert_eq!(
            guard.observe(&Preview::Text(
                "现在我反复审视同一个候选条件，接下来需要对此作进一步检查。".repeat(10)
            )),
            Err(Error::Repetition)
        );
    }
}
