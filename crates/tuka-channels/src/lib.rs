//! Wire clients. Account ownership, routing, and durable delivery are daemon concerns.
use serde_json::Value;
pub mod weixin;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("channel request timed out")]
    Timeout,
    #[error("channel transport unavailable")]
    Transport,
    #[error("channel HTTP {0}")]
    Http(u16),
    #[error("channel API error {0}")]
    Api(i64),
    #[error("invalid channel response")]
    Protocol,
    #[error("channel payload too large")]
    Size,
    #[error("invalid channel attachment")]
    Media,
}
pub type Result<T> = std::result::Result<T, Error>;

impl From<reqwest::Error> for Error {
    // Never print request URLs. QR tickets, download parameters, etc. are credentials.
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            Self::Timeout
        } else if let Some(code) = e.status() {
            Self::Http(code.as_u16())
        } else {
            Self::Transport
        }
    }
}
pub fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default().trim()
}
pub fn id(value: &Value, name: &str) -> String {
    match &value[name] {
        Value::Number(x) => x.to_string(),
        Value::String(x) => x.trim().to_owned(),
        _ => String::new(),
    }
}
async fn read(response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    response.error_for_status_ref()?;
    read_body(response, max).await
}
async fn read_body(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(Error::Size);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > max - bytes.len() {
            return Err(Error::Size);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
async fn response(req: reqwest::RequestBuilder) -> Result<Value> {
    let body = read(req.send().await?, 8 << 20).await?;
    serde_json::from_slice(&body).map_err(|_| Error::Protocol)
}
pub mod feishu;

use regex::Regex;
use std::sync::LazyLock;
static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?ms:^[ \t]{0,3}`{3,}[^\n]*\n.*?(?:^[ \t]{0,3}`{3,}[ \t]*$|\z))|",
        r"(?ms:^[ \t]{0,3}~{3,}[^\n]*\n.*?(?:^[ \t]{0,3}~{3,}[ \t]*$|\z))|",
        r"`+[^`\n]*`+|\\[\\!]|",
        r#"!\[([^\]\n]*)\]\((<[^>\n]+>|(?:\\[()]|\([^()\n]*\)|[^()\n])*?)\s*(?:\s+"[^"\n]*")?\)"#,
    ))
    .unwrap()
});
