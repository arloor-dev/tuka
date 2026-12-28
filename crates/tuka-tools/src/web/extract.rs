use super::{DECODED, Result, Url, validate};
use ego_tree::iter::Edge;
use scraper::{Html, Node};

pub(super) struct Extracted {
    pub title: String,
    pub body: String,
    pub mime: String,
    pub redirect: Option<String>,
}

fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn page(data: Vec<u8>, ty: &str, url: &Url, md: bool) -> Result<Extracted> {
    let ty = ty.to_ascii_lowercase();
    let mut parts = ty.split(';');
    let mut mime = parts.next().unwrap_or_default().trim();
    if data.starts_with(b"%PDF-")
        || data.starts_with(b"PK\x03\x04")
        || data.starts_with(b"\x7fELF")
        || data.starts_with(b"\x89PNG")
        || data.starts_with(b"GIF8")
    {
        return Err("binary response");
    }
    let encoding = parts
        .find_map(|s| s.trim().strip_prefix("charset="))
        .map(|s| {
            encoding_rs::Encoding::for_label(s.trim_matches([' ', '"', '\'']).as_bytes())
                .ok_or("unsupported charset")
        })
        .transpose()?
        .unwrap_or(encoding_rs::UTF_8);
    let (decoded, _, bad) = encoding.decode(&data);
    if decoded.len() > DECODED || decoded.contains('\0') || bad {
        return Err("invalid or oversized text");
    }
    if mime.is_empty() || mime == "application/octet-stream" {
        let start = decoded
            .trim_start()
            .chars()
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        mime = if start.starts_with("<!doctype html") || start.starts_with("<html") {
            "text/html"
        } else {
            "text/plain"
        }
    }
    let html = matches!(mime, "text/html" | "application/xhtml+xml");
    if !html
        && !(mime.starts_with("text/")
            || mime.ends_with("+xml")
            || mime.ends_with("+json")
            || matches!(
                mime,
                "application/json"
                    | "application/xml"
                    | "application/javascript"
                    | "application/yaml"
                    | "application/x-yaml"
            ))
    {
        return Err("unsupported media type");
    }
    let mut out = Extracted {
        title: String::new(),
        body: String::new(),
        mime: mime.into(),
        redirect: None,
    };
    if !html {
        out.body = decoded.trim().replace("\r\n", "\n").replace('\r', "\n");
        return Ok(out);
    }
    // Cap element count before allocating a DOM. Walk iteratively so malformed
    // or deeply nested third-party markup cannot overflow the call stack.
    if decoded.as_bytes().iter().filter(|b| **b == b'<').count() > 250_000 {
        return Err("too many elements");
    }
    let doc = Html::parse_document(&decoded);
    let mut body = false;
    let mut title = false;
    let mut ignored = 0;
    let mut verbatim = 0;
    let mut base = url.clone();
    let mut links = vec![];
    for edge in doc.tree.root().traverse() {
        let open = matches!(edge, Edge::Open(_));
        let node = match edge {
            Edge::Open(n) | Edge::Close(n) => n,
        };
        if out.body.len() > DECODED {
            return Err("extracted text exceeds byte limit");
        }
        if ignored > 0 {
            if open {
                ignored += 1
            } else {
                ignored -= 1
            }
            continue;
        }
        match node.value() {
            Node::Text(t) if open && title && out.title.len() < 4096 => out.title.push_str(t),
            Node::Text(t) if open && body => {
                if verbatim > 0 {
                    out.body.push_str(t)
                } else {
                    let clean = line(t);
                    if t.starts_with(char::is_whitespace)
                        && !out.body.ends_with(char::is_whitespace)
                    {
                        out.body.push(' ')
                    }
                    out.body.push_str(&clean);
                    if t.ends_with(char::is_whitespace) && !clean.is_empty() {
                        out.body.push(' ')
                    }
                }
            }
            Node::Element(e) => {
                let name = e.name();
                if open
                    && (matches!(
                        name,
                        "script"
                            | "style"
                            | "noscript"
                            | "template"
                            | "svg"
                            | "canvas"
                            | "iframe"
                            | "form"
                            | "button"
                            | "nav"
                    ) || e.attr("hidden").is_some()
                        || e.attr("aria-hidden") == Some("true"))
                {
                    ignored = 1;
                    continue;
                }
                match name {
                    "body" => body = open,
                    "title" => title = open,
                    "base" if open && base == *url => {
                        if let Some(next) = e.attr("href").and_then(|v| validate(v, Some(url)).ok())
                        {
                            base = next
                        }
                    }
                    "meta"
                        if open
                            && e.attr("http-equiv")
                                .is_some_and(|s| s.eq_ignore_ascii_case("refresh")) =>
                    {
                        if let Some((delay, rest)) =
                            e.attr("content").and_then(|s| s.split_once(';'))
                            && delay
                                .trim()
                                .parse::<f64>()
                                .is_ok_and(|s| (0.0..=1.0).contains(&s))
                            && let Some((key, v)) = rest.split_once('=')
                            && key.trim().eq_ignore_ascii_case("url")
                        {
                            out.redirect = Some(v.trim().trim_matches(['"', '\'']).to_owned());
                            return Ok(out);
                        }
                    }
                    _ if !body => (),
                    "p" | "div" | "article" | "section" | "blockquote" | "br" | "li" | "hr"
                    | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "tr" => {
                        if !out.body.ends_with('\n') {
                            out.body.push('\n')
                        }
                        if name == "pre" {
                            if open { verbatim += 1 } else { verbatim -= 1 }
                        }
                        if md {
                            if name == "pre" {
                                out.body.push_str("```\n")
                            }
                            if open {
                                match name {
                                    "li" => out.body.push_str("- "),
                                    "blockquote" => out.body.push_str("> "),
                                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                        out.body.push_str(
                                            &"#".repeat((name.as_bytes()[1] - b'0') as usize),
                                        );
                                        out.body.push(' ')
                                    }
                                    _ => (),
                                }
                            }
                        }
                    }
                    "th" | "td" if !open => out.body.push('\t'),
                    "code" if md && verbatim == 0 => out.body.push('`'),
                    "a" if md => {
                        if open {
                            let target = e.attr("href").and_then(|s| validate(s, Some(&base)).ok());
                            if target.is_some() {
                                out.body.push('[')
                            }
                            links.push(target)
                        } else if let Some(Some(target)) = links.pop() {
                            out.body.push_str(&format!("]({target})"))
                        }
                    }
                    "img" if open => {
                        let label = line(e.attr("alt").unwrap_or_default());
                        if md
                            && let Some(src) =
                                e.attr("src").and_then(|s| validate(s, Some(&base)).ok())
                        {
                            out.body
                                .push_str(&format!("![{}]({src})", label.replace(']', "\\]")))
                        } else {
                            out.body.push_str(&label)
                        }
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }
    out.title = line(&out.title).chars().take(512).collect();
    out.body = out.body.trim().to_owned();
    Ok(out)
}
