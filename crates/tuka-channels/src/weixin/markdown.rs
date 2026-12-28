use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

#[derive(Debug, PartialEq)]
pub enum Part {
    Text(String),
    Image(String),
}

use crate::TOKENS;
static MARKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^#{5,6} |(?:\*{3}[^*\n]+\*{3}|_{3}[^_\n]+_{3})|\*{2}|_{2}|\*[^*\n]+\*|_[^_\n]+_",
    )
    .unwrap()
});
fn filter(out: &mut String, raw: &str) {
    let mut offset = 0;
    for m in MARKS.find_iter(raw) {
        out.push_str(&raw[offset..m.start()]);
        let s = m.as_str();
        if !s.starts_with('#') {
            if s.chars().any(|ch|matches!(ch,'\u{2e80}'..='\u{9fff}'|'\u{ac00}'..='\u{d7af}'|'\u{f900}'..='\u{faff}')){
                let n=if s.starts_with("***")||s.starts_with("___"){3}else{1};
                out.push_str(&s[n..s.len()-n]);
            }else{out.push_str(s)}
        }
        offset = m.end();
    }
    out.push_str(&raw[offset..]);
}
pub fn parts(markdown: &str, footer: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let limit = 3500usize.saturating_sub(footer.chars().count()).max(1);
    let mut images = HashSet::new();
    let mut text = String::new();
    let mut start = 0;
    let mut count = 0;
    let mut truncated = false;
    let mut flush = |parts: &mut Vec<Part>, raw: &str| {
        let mut rest = raw.trim();
        while !rest.is_empty() {
            if count == 5 {
                truncated = true;
                break;
            }
            let at = if let Some((i, _)) = rest.char_indices().nth(limit) {
                let window = &rest[..i];
                ["\n\n", "\n"]
                    .iter()
                    .find_map(|sep| {
                        window
                            .rfind(sep)
                            .filter(|&p| p > i / 3)
                            .map(|p| p + sep.len())
                    })
                    .unwrap_or(i)
            } else {
                rest.len()
            };
            let chunk = rest[..at].trim();
            if !chunk.is_empty() {
                parts.push(Part::Text(chunk.to_owned()));
                count += 1;
            }
            rest = rest[at..].trim();
        }
    };
    for cap in TOKENS.captures_iter(markdown) {
        let m = cap.get(0).unwrap();
        filter(&mut text, &markdown[start..m.start()]);
        start = m.end();
        if let Some(src) = cap.get(2) {
            let src = src
                .as_str()
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .trim()
                .replace(r"\(", "(")
                .replace(r"\)", ")");
            if !src.is_empty() && images.len() < 4 && images.insert(src.clone()) {
                flush(&mut parts, &text);
                text.clear();
                parts.push(Part::Image(src));
            }
        } else {
            text.push_str(m.as_str())
        }
    }
    filter(&mut text, &markdown[start..]);
    flush(&mut parts, &text);
    if let Some(Part::Text(last)) = parts.iter_mut().rev().find(|p| matches!(p, Part::Text(_))) {
        if truncated {
            let notice = "\n\n…（回复过长已截断，完整内容请在 Tuka 桌面端查看）";
            let keep = limit.saturating_sub(notice.chars().count());
            if let Some((i, _)) = last.char_indices().nth(keep) {
                last.truncate(i)
            }
            *last = format!("{}{notice}", last.trim())
        }
        last.push_str(footer)
    }
    parts
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weixin_order() {
        let v = parts(
            "##### 前言\n*中文* **粗体** `![图](ignore)`\n![一](https://a) 中段 ![二](https://a) 重复图\n![三](<https://b>) 后文",
            " (tuka)",
        );
        assert_eq!(
            v,
            [
                Part::Text("前言\n中文 **粗体** `![图](ignore)`".into()),
                Part::Image("https://a".into()),
                Part::Text("中段  重复图".into()),
                Part::Image("https://b".into()),
                Part::Text("后文 (tuka)".into())
            ]
        );
    }
}
