//! Read-only subscription meters. The local Codex CLI file is a separate
//! identity; it never supplies credentials for model execution or login.
use super::*;
use std::time::Duration;
const WHAM: &str = "https://chatgpt.com/backend-api/wham/usage";
const OPEN_CODE: &str = "https://opencode.ai/inference/go/v1/usage";

fn first<'a>(items: &[&'a str]) -> &'a str {
    items
        .iter()
        .copied()
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}
fn claims(raw: &str) -> Value {
    let mut p = raw.split('.');
    let _ = p.next();
    let body = p.next().unwrap_or_default();
    if p.next().is_none() || p.next().is_some() {
        return Value::Null;
    }
    wire::decode_part(body).unwrap_or_default()
}
fn match_id(status: &Value, org: &str, email: &str, name: &str) -> String {
    let Some(accounts) = status["accounts"].as_array() else {
        return String::new();
    };
    for (field, target) in [("chatgptAccountId", org), ("email", email), ("name", name)] {
        if target.is_empty() {
            continue;
        }
        if let Some(acct) = accounts
            .iter()
            .filter(|a| {
                text(a, field).eq_ignore_ascii_case(target)
                    && (field != "name" || email.is_empty() || text(a, "email").is_empty())
            })
            .min_by_key(|a| field != "chatgptAccountId" && a["active"] != true)
        {
            return text(acct, "id").into();
        }
    }
    String::new()
}
fn normalize_usage(raw: &Value, at: i64, v: &mut Value) {
    let rate = &raw["rate_limit"];
    if rate.is_object() {
        v["allowed"] = json!(rate["allowed"] == true);
        v["limitReached"] = json!(rate["limit_reached"] == true);
        let mut windows = vec![];
        for key in ["primary", "secondary"] {
            let w = &rate[format!("{key}_window")];
            if !w.is_object() {
                continue;
            }
            let percent = w["used_percent"]
                .as_f64()
                .unwrap_or_default()
                .round()
                .clamp(0.0, 100.0) as u32;
            let secs = w["limit_window_seconds"].as_u64().unwrap_or_default();
            let reset = w["reset_at"].as_i64().filter(|t| *t > 0).or_else(|| {
                w["reset_after_seconds"]
                    .as_i64()
                    .filter(|s| *s > 0)
                    .and_then(|s| at.checked_add(s))
            });
            windows.push(json!({"id":key,"usedPercent":percent,"limitWindowSeconds":secs,"resetAt":reset.map(iso).unwrap_or_default()}))
        }
        if windows
            .iter()
            .all(|w| w["limitWindowSeconds"].as_u64().unwrap_or(0) > 0)
        {
            windows.sort_by_key(|w| w["limitWindowSeconds"].as_u64())
        }
        v["windows"] = json!(windows)
    }
    let c = &raw["credits"];
    if c.is_object() {
        let balance = match &c["balance"] {
            Value::String(s) => s.trim().into(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        v["credits"] = json!({"hasCredits":c["has_credits"]==true,"unlimited":c["unlimited"]==true,"balance":balance})
    }
}
impl Accounts {
    pub async fn codex_usage(&self) -> Result<Value> {
        let path = std::env::var_os("CODEX_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(".codex")))
            .ok_or(Error::Storage)?
            .join("auth.json");
        self.query_usage(&path, WHAM).await
    }
    pub(super) async fn query_usage(&self, path: &Path, url: &str) -> Result<Value> {
        let at = now();
        let missing = |reason: &str| json!({"available":false,"reason":reason,"source":"codex_auth_json","fetchedAt":iso(at)});
        match tokio::fs::metadata(&path).await {
            Ok(m) if !m.is_file() || m.len() > 256 << 10 => {
                return Ok(missing("invalid_auth_file"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(missing("not_found")),
            Err(_) => return Err(Error::Storage),
            _ => {}
        }
        let buf =
            zeroize::Zeroizing::new(tokio::fs::read(&path).await.map_err(|_| Error::Storage)?);
        let Ok(data) = serde_json::from_slice::<Value>(&buf) else {
            return Ok(missing("invalid_auth_file"));
        };
        if !matches!(
            text(&data, "auth_mode").to_lowercase().as_str(),
            "" | "chatgpt" | "chatgpt_auth_tokens"
        ) {
            return Ok(missing("not_chatgpt_mode"));
        }
        let t = &data["tokens"];
        let access = text(t, "access_token");
        if access.is_empty() {
            return Ok(missing("missing_token"));
        }
        let id = claims(text(t, "id_token"));
        let token = claims(access);
        let profile = &token["https://api.openai.com/profile"];
        let auth = "https://api.openai.com/auth";
        let org = first(&[
            text(t, "account_id"),
            text(&id[auth], "chatgpt_account_id"),
            text(&token[auth], "chatgpt_account_id"),
        ]);
        let email = first(&[
            text(&id, "email"),
            text(profile, "email"),
            text(&token, "email"),
        ]);
        let name = first(&[
            text(&id, "name"),
            text(profile, "name"),
            text(&token, "name"),
        ]);
        let plan = first(&[
            text(&id[auth], "chatgpt_plan_type"),
            text(&token[auth], "chatgpt_plan_type"),
        ]);
        let status = self.status()?;
        let mut v = missing("token_expired");
        v["email"] = json!(email);
        v["name"] = json!(name);
        v["chatgptAccountId"] = json!(org);
        v["planType"] = json!(plan);
        v["matchedAccountId"] = json!(match_id(&status, org, email, name));
        if token["exp"]
            .as_i64()
            .is_some_and(|exp| exp > 0 && exp < at + 10)
        {
            return Ok(v);
        }
        let mut req = self
            .wire
            .client
            .client()
            .await
            .map_err(|_| Error::Transport)?
            .get(url)
            .timeout(Duration::from_secs(10))
            .bearer_auth(access)
            .header("User-Agent", "codex_cli_rs/0.0.0");
        if !org.is_empty() {
            req = req.header("ChatGPT-Account-Id", org)
        }
        let (code, raw) = wire::request_limit(req, 256 << 10).await?;
        if matches!(code, 401 | 403) {
            return Ok(v);
        }
        if code != 200 || !raw.is_object() {
            return Err(Error::Transport);
        }
        let org = first(&[text(&raw, "account_id"), org]);
        let email = first(&[text(&raw, "email"), email]);
        v["available"] = json!(true);
        v.as_object_mut().unwrap().remove("reason");
        v["chatgptAccountId"] = json!(org);
        v["email"] = json!(email);
        v["planType"] = json!(first(&[text(&raw, "plan_type"), plan]));
        v["matchedAccountId"] = json!(match_id(&status, org, email, name));
        normalize_usage(&raw, at, &mut v);
        Ok(v)
    }
    pub async fn opencode_usage(&self, key: &str) -> Result<Value> {
        if key.is_empty() {
            return Err(Error::Input);
        }
        let req = self
            .wire
            .client
            .client()
            .await
            .map_err(|_| Error::Transport)?
            .get(OPEN_CODE)
            .timeout(Duration::from_secs(10))
            .bearer_auth(key)
            .header("User-Agent", "Tuka/tukad");
        let (code, raw) = wire::request_limit(req, 64 << 10).await?;
        if code != 200 {
            return Err(Error::Transport);
        }
        let mut view = json!({"resetsAt":{}});
        for key in ["rolling", "weekly", "monthly"] {
            let v = &raw["usage"][key];
            view[key] = json!(
                v["percent"]
                    .as_u64()
                    .filter(|v| *v <= 100)
                    .ok_or(Error::Transport)?
            );
            if let Some(t) = timestamp(text(v, "resetsAt")) {
                view["resetsAt"][key] = json!(iso(t))
            }
        }
        Ok(view)
    }
}
