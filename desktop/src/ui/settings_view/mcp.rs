use super::*;
use serde_json::Value;
use std::collections::HashSet;

fn is_valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_valid_http_url(raw: &str) -> bool {
    if raw.contains(['?', '@', '#', '\r', '\n']) || raw.contains("${") {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    let (is_https, rest) = if let Some(r) = lower.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = lower.strip_prefix("http://") {
        (false, r)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    if is_https {
        return true;
    }
    // Loopback HTTP only (localhost / 127.x.x.x / [::1])
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn check_json_structure(raw: &str) -> Result<(), String> {
    struct Scanner<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl<'a> Scanner<'a> {
        fn skip_ws(&mut self) {
            while self.pos < self.bytes.len()
                && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
            {
                self.pos += 1;
            }
        }
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }
        fn parse_string(&mut self) -> Result<String, String> {
            let start = self.pos;
            if self.peek() != Some(b'"') {
                return Err("请检查 JSON 格式".into());
            }
            self.pos += 1;
            let mut escaped = false;
            while self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                self.pos += 1;
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| "请检查 JSON 格式".to_string())?;
                    return serde_json::from_str::<String>(slice)
                        .map_err(|_| "请检查 JSON 格式".to_string());
                }
            }
            Err("请检查 JSON 格式".into())
        }
        fn parse_value(&mut self, depth: usize) -> Result<(), String> {
            if depth > 96 {
                return Err("JSON 嵌套层数过多".into());
            }
            self.skip_ws();
            match self.peek() {
                Some(b'{') => {
                    self.pos += 1;
                    self.skip_ws();
                    let mut seen = HashSet::new();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Ok(());
                    }
                    loop {
                        self.skip_ws();
                        let key = self.parse_string()?;
                        let lower = key.to_ascii_lowercase();
                        if !seen.insert(lower) {
                            return Err(format!("JSON 包含重复字段「{key}」（不区分大小写）"));
                        }
                        self.skip_ws();
                        if self.peek() != Some(b':') {
                            return Err("请检查 JSON 格式".into());
                        }
                        self.pos += 1;
                        self.parse_value(depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b'}') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err("请检查 JSON 格式".into()),
                        }
                    }
                }
                Some(b'[') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Ok(());
                    }
                    loop {
                        self.parse_value(depth + 1)?;
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.pos += 1,
                            Some(b']') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err("请检查 JSON 格式".into()),
                        }
                    }
                }
                Some(b'"') => {
                    self.parse_string()?;
                    Ok(())
                }
                Some(b'n') => {
                    if self.bytes[self.pos..].starts_with(b"null") {
                        Err("配置中不允许使用 null 值，请删除对应字段".into())
                    } else {
                        Err("请检查 JSON 格式".into())
                    }
                }
                Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                    self.pos += 4;
                    Ok(())
                }
                Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                    self.pos += 5;
                    Ok(())
                }
                Some(b'-' | b'0'..=b'9') => {
                    while self.pos < self.bytes.len()
                        && matches!(
                            self.bytes[self.pos],
                            b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                        )
                    {
                        self.pos += 1;
                    }
                    Ok(())
                }
                _ => Err("请检查 JSON 格式".into()),
            }
        }
    }

    let mut scanner = Scanner {
        bytes: raw.as_bytes(),
        pos: 0,
    };
    scanner.parse_value(0)?;
    scanner.skip_ws();
    if scanner.pos != scanner.bytes.len() {
        return Err("请检查 JSON 格式".into());
    }
    Ok(())
}

fn validate_server_config(
    id: &str,
    config: &Value,
    single: bool,
) -> Result<String, String> {
    if !single && !is_valid_server_id(id) {
        return Err(format!(
            "服务 ID「{id}」无效（仅支持 1–64 位字母、数字、_ . -，不能为 . 或 ..）"
        ));
    }
    let Some(obj) = config.as_object() else {
        return Err(format!("服务「{id}」配置必须是 JSON 对象"));
    };
    let allowed_keys = [
        "type",
        "command",
        "args",
        "cwd",
        "env",
        "url",
        "headers",
        "startupTimeoutSeconds",
        "timeoutSeconds",
        "disabledTools",
        "enabled",
        "keepArgs",
        "keepEnv",
        "keepHeaders",
    ];
    for key in obj.keys() {
        if !allowed_keys.contains(&key.as_str()) {
            return Err(format!("服务「{id}」包含未知字段「{key}」"));
        }
    }
    if let Some(v) = obj.get("startupTimeoutSeconds") {
        let ok = v.as_i64().is_some_and(|n| (0..=120).contains(&n));
        if !ok {
            return Err(format!("服务「{id}」的 startupTimeoutSeconds 须在 0–120 秒之间"));
        }
    }
    if let Some(v) = obj.get("timeoutSeconds") {
        let ok = v.as_i64().is_some_and(|n| (0..=600).contains(&n));
        if !ok {
            return Err(format!("服务「{id}」的 timeoutSeconds 须在 0–600 秒之间"));
        }
    }

    let raw_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let cmd = obj.get("command").and_then(Value::as_str).map(str::trim);
    let url = obj.get("url").and_then(Value::as_str).map(str::trim);

    let (is_http, target) = match (cmd, url) {
        (Some(c), None) if !c.is_empty() => {
            if !raw_type.is_empty() && raw_type != "stdio" {
                return Err(format!("服务「{id}」同时指定了 command 与非 stdio 类型"));
            }
            if c.split_whitespace().count() > 1
                && c.split_whitespace()
                    .next()
                    .is_some_and(|first| !first.contains('/') && !first.contains('\\'))
            {
                return Err(format!(
                    "服务「{id}」的 command 只能填写单个可执行程序，请将参数拆分到 args 数组"
                ));
            }
            if c.contains("${") {
                return Err(format!("服务「{id}」的 command 不支持 ${{env:...}} 变量引用"));
            }
            if obj.contains_key("headers") {
                return Err(format!("stdio 服务「{id}」不能配置 headers"));
            }
            (false, c)
        }
        (None, Some(u)) if !u.is_empty() => {
            if !raw_type.is_empty() && raw_type != "http" && raw_type != "streamable-http" {
                return Err(format!("服务「{id}」同时指定了 url 与非 HTTP 类型"));
            }
            if !is_valid_http_url(u) {
                return Err(format!(
                    "服务「{id}」的 URL 仅支持 HTTPS 或本机回环 HTTP，且不能包含用户凭据、查询参数或片段"
                ));
            }
            if obj.contains_key("args") || obj.contains_key("env") || obj.contains_key("cwd") {
                return Err(format!("HTTP 服务「{id}」不能配置 args、env 或 cwd"));
            }
            (true, u)
        }
        _ => return Err("请指定 command 或无凭据的 url（两者不能同时填写）".into()),
    };

    let keep_args = obj
        .get("keepArgs")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if keep_args && obj.contains_key("args") {
        return Err(
            "不能同时保留旧参数（keepArgs: true）并填写新 args；替换参数请删除 keepArgs 或设为 false"
                .into(),
        );
    }
    if let Some(args) = obj.get("args") {
        let Some(arr) = args.as_array() else {
            return Err(format!("服务「{id}」的 args 必须是字符串数组"));
        };
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(format!("服务「{id}」的 args 元素必须是字符串"));
            };
            if s.contains("${") {
                return Err(format!("服务「{id}」的 args 不支持 ${{env:...}} 变量引用"));
            }
        }
    }

    for (keep_key, map_key, label) in [
        ("keepEnv", "env", "环境变量"),
        ("keepHeaders", "headers", "请求头"),
    ] {
        let keep_list: Vec<&str> = match obj.get(keep_key) {
            None => Vec::new(),
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| {
                    v.as_str()
                        .ok_or_else(|| format!("服务「{id}」的 {keep_key} 必须是字符串数组"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(format!("服务「{id}」的 {keep_key} 必须是字符串数组")),
        };
        if let Some(map_val) = obj.get(map_key) {
            let Some(map) = map_val.as_object() else {
                return Err(format!("服务「{id}」的 {map_key} 必须是键值对象"));
            };
            for k in &keep_list {
                if map.contains_key(*k) {
                    return Err(format!(
                        "{keep_key} 与 {map_key} 存在重复键「{k}」；覆盖该{label}请先从 {keep_key} 中移除"
                    ));
                }
            }
        }
    }

    let n = obj
        .get("args")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let mut summary = if !is_http && keep_args {
        format!("{id} · {target} · 保留已有参数")
    } else {
        format!("{id} · {target} · {n} 个新参数")
    };
    let keep_secret_count = obj
        .get("keepEnv")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
        + obj
            .get("keepHeaders")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
    if keep_secret_count > 0 {
        summary.push_str(&format!(" · 保留 {keep_secret_count} 项凭据/变量"));
    }
    Ok(summary)
}

pub(crate) fn preview_with_existing(
    raw: &str,
    single: bool,
    existing_ids: &[String],
) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Err("请填写完整的 MCP 配置".into());
    }
    check_json_structure(raw)?;
    let data: Value = serde_json::from_str(raw).map_err(|_| "请检查 JSON 格式".to_string())?;
    let mut lines = Vec::new();
    if single {
        lines.push(validate_server_config("当前服务", &data, true)?);
    } else {
        let Some(root) = data.as_object() else {
            return Err("需要包含 mcpServers 的 JSON 对象".into());
        };
        for key in root.keys() {
            if !matches!(key.as_str(), "mcpServers" | "revisions") {
                return Err(format!("顶层包含未知字段「{key}」，仅支持 mcpServers"));
            }
        }
        let servers = data["mcpServers"]
            .as_object()
            .ok_or_else(|| "需要 mcpServers 对象".to_string())?;
        let existing_lower: HashSet<String> = existing_ids
            .iter()
            .map(|id| id.to_ascii_lowercase())
            .collect();
        for (id, config) in servers {
            if existing_lower.contains(&id.to_ascii_lowercase()) {
                return Err(format!(
                    "服务 ID「{id}」已存在，请在列表中点击「管理 → 编辑」修改，或更换其他 ID"
                ));
            }
            lines.push(validate_server_config(id, config, false)?);
        }
    }
    if lines.is_empty() {
        return Err("没有可保存的服务".into());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
pub(crate) fn preview(raw: &str, single: bool) -> Result<String, String> {
    preview_with_existing(raw, single, &[])
}

pub(crate) fn server_status_meta(
    state: &str,
    cx: &App,
) -> (&'static str, gpui::Hsla, gpui::Hsla, gpui::Hsla) {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    match state {
        "connected" => (
            "已连接",
            theme.success,
            theme.success.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.success.opacity(0.32),
        ),
        "idle" => (
            "待连接",
            theme.info,
            theme.info.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.info.opacity(0.32),
        ),
        "failed" => (
            "连接失败",
            theme.danger,
            theme.danger.opacity(if is_dark { 0.18 } else { 0.10 }),
            theme.danger.opacity(0.35),
        ),
        "untrusted" => (
            "未信任",
            theme.warning,
            theme.warning.opacity(if is_dark { 0.18 } else { 0.12 }),
            theme.warning.opacity(0.35),
        ),
        "disabled" => (
            "已禁用",
            theme.muted_foreground,
            theme.muted,
            crate::ui::theme::subtle_card_border(is_dark),
        ),
        _ => (
            "发现中",
            theme.primary,
            theme.primary.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.primary.opacity(0.32),
        ),
    }
}

pub(crate) fn server_details(s: &McpServer, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let c = &s.config;
    let target = if c.command.is_empty() {
        c.url.clone()
    } else {
        let mut cmd_line = c.command.clone();
        if !s.arg_preview.is_empty() {
            cmd_line.push(' ');
            cmd_line.push_str(&s.arg_preview.join(" "));
            if s.arg_count > s.arg_preview.len() {
                cmd_line.push_str(" …");
            }
        }
        format!(
            "{cmd_line} · {} 个参数 · 工作目录 {}",
            s.arg_count,
            if c.cwd.is_empty() {
                "专用目录"
            } else {
                &c.cwd
            }
        )
    };
    let keys = c
        .keep_env
        .iter()
        .chain(c.keep_headers.iter())
        .map(|k| {
            if s.references.contains(k) {
                format!("{k}（环境引用）")
            } else {
                k.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("、");
    let summary_line = if s.version.trim().is_empty() {
        s.summary.clone()
    } else if s.summary.trim().is_empty() {
        format!("版本 {}", s.version)
    } else {
        format!("v{} · {}", s.version.trim_start_matches('v'), s.summary)
    };
    let notice = "测试和启用会运行本机程序或访问目标地址，程序具有本机用户权限。启用后，连接此实例的普通会话可调用全部现有和新增工具（可能写入数据），结果会发送给模型并在会话各端显示。如不确定隐藏参数，请编辑并完整重填。";
    v_flex()
        .gap_2()
        .text_xs()
        .child(
            div()
                .w_full()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .bg(theme.sidebar)
                .border_1()
                .border_color(crate::ui::theme::subtle_card_border(is_dark))
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.foreground)
                .child(target),
        )
        .when(!keys.is_empty(), |v| {
            v.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(format!("已配置环境变量或请求头：{keys}")),
            )
        })
        .when(!summary_line.is_empty(), |v| {
            v.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(summary_line),
            )
        })
        .when(!s.last_error.is_empty(), |v| {
            v.child(
                h_flex()
                    .id(named_id(format!("mcp-err:{}", s.id)))
                    .role(Role::Alert)
                    .items_start()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .rounded_md()
                    .bg(theme.danger.opacity(if is_dark { 0.14 } else { 0.08 }))
                    .border_1()
                    .border_color(theme.danger.opacity(0.32))
                    .text_color(theme.danger)
                    .child(Icon::new(IconName::CircleAlert).xsmall().mt(px(2.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(s.last_error.clone())
                                    .selectable(true)
                                    .cursor_text()
                                    .text_color(theme.danger),
                            )
                            .contain_text_selection("server-error"),
                    ),
            )
        })
        .when(!s.enabled, |v| {
            v.child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .px_2p5()
                    .py_2()
                    .rounded_md()
                    .bg(theme.warning.opacity(if is_dark { 0.12 } else { 0.08 }))
                    .border_1()
                    .border_color(theme.warning.opacity(0.30))
                    .text_color(theme.muted_foreground)
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .xsmall()
                            .mt(px(2.))
                            .text_color(theme.warning),
                    )
                    .child(div().flex_1().min_w_0().child(notice)),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_hides_credentials() {
        let label = preview(
            r#"{"mcpServers":{"demo":{"command":"node","args":["private"],"env":{"KEY":"private"}}}}"#,
            false,
        )
        .unwrap();
        assert_eq!(label, "demo · node · 1 个新参数");
        assert!(preview(r#"{"url":"http://host?key=secret"}"#, true).is_err());
    }

    #[test]
    fn preview_rejects_invalid_ids_duplicates_and_keep_conflicts() {
        assert!(preview(r#"{"mcpServers":{"bad id":{"command":"node"}}}"#, false).is_err());
        assert!(
            preview(
                r#"{"mcpServers":{"demo":{"command":"node","command":"python"}}}"#,
                false
            )
            .is_err()
        );
        assert!(
            preview(
                r#"{"command":"node","keepArgs":true,"args":["--stdio"]}"#,
                true
            )
            .is_err()
        );
        assert!(
            preview(
                r#"{"command":"node","keepEnv":["TOKEN"],"env":{"TOKEN":"x"}}"#,
                true
            )
            .is_err()
        );
        assert!(preview(r#"{"command":"npx -y @foo/bar"}"#, true).is_err());
        assert!(
            preview(r#"{"command":"/Applications/My App/bin/server"}"#, true).is_ok()
        );
        assert!(preview(r#"{"url":"http://example.com/mcp"}"#, true).is_err());
        assert!(preview(r#"{"url":"http://127.0.0.1:8080/mcp"}"#, true).is_ok());
        assert!(preview(r#"{"url":"https://mcp.example.com/mcp"}"#, true).is_ok());
        assert!(
            preview_with_existing(
                r#"{"mcpServers":{"Docs":{"command":"node"}}}"#,
                false,
                &["docs".into()]
            )
            .is_err()
        );
    }

    #[test]
    fn preview_summarizes_preserved_args_and_secrets() {
        let label = preview(
            r#"{"command":"/usr/local/bin/docs","keepArgs":true,"keepEnv":["API_KEY"]}"#,
            true,
        )
        .unwrap();
        assert_eq!(
            label,
            "当前服务 · /usr/local/bin/docs · 保留已有参数 · 保留 1 项凭据/变量"
        );
    }
}
