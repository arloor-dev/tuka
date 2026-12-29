use super::*;
fn title(raw: &str, limit: usize) -> String {
    let line = raw
        .replace(char::is_control, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trim = |c: char| "。，,.;；:：!?！？".contains(c);
    let mut t = line.trim_end_matches(trim).trim();
    let pairs = [
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
        ('“', '”'),
        ('【', '】'),
        ('[', ']'),
        ('「', '」'),
        ('《', '》'),
    ];
    while let Some(inside) = pairs.iter().find_map(|(a, b)| {
        t.strip_prefix(*a)?
            .strip_suffix(*b)
            .filter(|s| !s.is_empty())
    }) {
        t = inside.trim()
    }
    let t = t.trim_end_matches(trim).trim();
    let mut out = t.chars().take(limit).collect::<String>();
    if out.len() < t.len()
        && out.is_ascii()
        && let Some(i) = out.rfind(' ')
        && i >= limit / 2
    {
        out.truncate(i)
    }
    out.trim().into()
}
fn from_task(raw: &str) -> String {
    let mut end = raw.len();
    for (i, c) in raw.char_indices() {
        if "。！？，；".contains(c)
            || (".!?;,".contains(c) && raw[i + 1..].chars().next().is_none_or(char::is_whitespace))
        {
            end = i;
            break;
        }
    }
    let mut s = raw[..end].split_whitespace().collect::<Vec<_>>().join(" ");
    let prefixes = [
        "请帮我",
        "请帮忙",
        "麻烦帮我",
        "帮我",
        "帮忙",
        "麻烦",
        "请",
        "使用浏览器",
        "用浏览器",
        "在浏览器中",
        "在浏览器里",
        "打开浏览器",
        "please ",
        "help me ",
        "can you ",
        "could you ",
        "use the browser to ",
        "in the browser ",
    ];
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = prefixes.iter().find_map(|p| {
            lower
                .starts_with(p)
                .then(|| s[p.len()..].trim())
                .filter(|rest| !rest.is_empty())
        }) {
            s = rest.into();
        } else {
            break;
        }
    }
    title(&s, 16)
}
pub(super) fn resolve(req: &Request) -> Value {
    let mut text = title(&req.tab_group, 18);
    if text.is_empty() {
        static URL: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"https?://\S+").unwrap());
        let first = req.task.trim().lines().next().unwrap_or_default();
        text = from_task(&URL.replace_all(first, " "));
        if text.is_empty() {
            let mut url = req.url.trim();
            if url.is_empty()
                && let Some(m) = URL.find(&req.task)
            {
                url = m.as_str()
            }
            if let Ok(parsed) =
                reqwest::Url::parse(url).or_else(|_| reqwest::Url::parse(&format!("https://{url}")))
                && let Some(host) = parsed.host_str()
            {
                text = title(host.strip_prefix("www.").unwrap_or(host), 18);
            }
        }
    }
    if text.is_empty() {
        text = "Tuka".into()
    }
    let color = if text.eq_ignore_ascii_case("Tuka") {
        "purple"
    } else {
        let hash = text
            .to_lowercase()
            .bytes()
            .fold(2166136261u32, |v, b| (v ^ b as u32).wrapping_mul(16777619));
        [
            "blue", "purple", "cyan", "green", "orange", "pink", "yellow", "red",
        ][hash as usize % 8]
    };
    json!({"title":text,"color":color})
}
pub(super) fn tab_ref(output: &str, target: &str) -> Option<(String, bool)> {
    let body = output.get(output.find('{')?..=output.rfind('}')?)?;
    let v: Value = serde_json::from_str(body).ok()?;
    let v = if v["data"]["tabs"].as_array().is_some_and(|a| !a.is_empty()) {
        &v["data"]
    } else {
        &v
    };
    let (index, t) = v["tabs"]
        .as_array()?
        .iter()
        .enumerate()
        .find(|(_, t)| t["targetId"] == target)?;
    let idx = t["index"].as_u64().unwrap_or(index as u64);
    let name = ["tabId", "id", "label"]
        .into_iter()
        .find_map(|k| t[k].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| idx.to_string());
    Some((name, t["active"] == true || v["active"] == idx))
}
