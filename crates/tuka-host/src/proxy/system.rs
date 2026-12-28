use super::*;

fn settings(
    http: Option<Url>,
    https: Option<Url>,
    socks: Option<Url>,
    ignore: &str,
) -> Option<Settings> {
    let result = Settings {
        http: http.or_else(|| socks.clone()),
        https: https.or(socks),
        bypass: ignore
            .split([',', ';'])
            .map(|s| s.trim().trim_matches(['\'', '"']).to_owned())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("<local>"))
            .collect(),
    };
    result.any().then_some(result)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn endpoint(host: &str, port: &str, scheme: &str) -> Option<Url> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    let mut url = if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        address(&format!("[{ip}]"), scheme)?
    } else {
        address(host, scheme)?
    };
    if let Ok(port) = port.parse::<u16>()
        && port != 0
    {
        url.set_port(Some(port)).ok()?;
    }
    Some(url)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn output(exe: &str, args: &[&str]) -> Option<String> {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env_clear()
        .envs(&*local());
    let output = tokio::time::timeout(Duration::from_millis(500), cmd.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "macos")]
pub(super) async fn read() -> Option<Settings> {
    mac(&output("/usr/sbin/scutil", &["--proxy"]).await?)
}

#[cfg(any(target_os = "macos", test))]
fn mac(text: &str) -> Option<Settings> {
    let mut fields = BTreeMap::new();
    let mut exclusions = vec![];
    let mut exceptions = false;
    for line in text.lines().map(str::trim) {
        if line == "}" {
            exceptions = false;
            continue;
        }
        let Some((key, v)) = line.split_once(':') else {
            continue;
        };
        if exceptions {
            exclusions.push(v.trim())
        } else if key.trim() == "ExceptionsList" {
            exceptions = true
        } else {
            fields.insert(key.trim(), v.trim());
        }
    }
    let read = |scheme: &str, kind: &str| {
        if fields.get(format!("{kind}Enable").as_str()) != Some(&"1") {
            return None;
        }
        endpoint(
            fields.get(format!("{kind}Proxy").as_str())?,
            fields.get(format!("{kind}Port").as_str()).unwrap_or(&""),
            scheme,
        )
    };
    settings(
        read("http", "HTTP"),
        read("http", "HTTPS"),
        read("socks5", "SOCKS"),
        &exclusions.join(","),
    )
}

#[cfg(windows)]
pub(super) async fn read() -> Option<Settings> {
    let key = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    if key.get_u32("ProxyEnable").ok()? == 0 {
        return None;
    }
    windows(
        &key.get_string("ProxyServer").ok()?,
        &key.get_string("ProxyOverride").unwrap_or_default(),
    )
}

#[cfg(any(windows, test))]
fn windows(raw: &str, ignore: &str) -> Option<Settings> {
    if !raw.contains('=') {
        let both = address(raw, "http");
        return settings(both.clone(), both, None, ignore);
    }
    let (mut http, mut https, mut socks) = (None, None, None);
    for (k, v) in raw
        .split([';', ' ', '\t'])
        .filter_map(|p| p.split_once('='))
    {
        match k.to_ascii_lowercase().as_str() {
            "http" => http = address(v, "http"),
            "https" => https = address(v, "http"),
            "socks" | "socks4" | "socks5" => socks = address(v, "socks5"),
            _ => {}
        }
    }
    settings(http, https, socks, ignore)
}

#[cfg(target_os = "linux")]
pub(super) async fn read() -> Option<Settings> {
    let has = |name| var_os(name).is_some_and(|v| !v.is_empty());
    if ![
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_CURRENT_DESKTOP",
        "GNOME_DESKTOP_SESSION_ID",
        "KDE_FULL_SESSION",
        "DESKTOP_SESSION",
        "DISPLAY",
        "WAYLAND_DISPLAY",
    ]
    .into_iter()
    .any(has)
    {
        return None;
    }
    let kde_first = has("KDE_FULL_SESSION")
        || var_os("XDG_CURRENT_DESKTOP")
            .is_some_and(|v| v.to_string_lossy().to_ascii_lowercase().contains("kde"));
    for use_kde in [kde_first, !kde_first] {
        if use_kde {
            let path = var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| env::home_dir().map(|p| p.join(".config")));
            if let Some(dir) = path
                && let Ok(raw) = tokio::fs::read_to_string(dir.join("kioslaverc")).await
                && let Some(found) = kde(&raw)
            {
                return Some(found);
            }
        } else if let Some(raw) = output(
            "/usr/bin/gsettings",
            &["list-recursively", "org.gnome.system.proxy"],
        )
        .await
            && let Some(found) = gnome(&raw)
        {
            return Some(found);
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn gnome(text: &str) -> Option<Settings> {
    let vars = text
        .lines()
        .filter_map(|line| {
            let (key, value) = line
                .strip_prefix("org.gnome.system.proxy")?
                .split_once(' ')?;
            let (suffix, v) = value.split_once(' ')?;
            Some((
                format!("{key}.{suffix}"),
                v.trim().trim_matches(['\'', '"']),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    if *vars.get(".mode")? != "manual" {
        return None;
    }
    let read = |k: &str, proto: &str| {
        let port = vars.get(&format!(".{k}.port"))?;
        if port.parse::<u16>().ok()? == 0 {
            return None;
        }
        endpoint(vars.get(&format!(".{k}.host"))?, port, proto)
    };
    settings(
        read("http", "http"),
        read("https", "http"),
        read("socks", "socks5"),
        vars.get(".ignore-hosts")
            .unwrap_or(&"")
            .trim_matches(['[', ']']),
    )
}

#[cfg(any(target_os = "linux", test))]
fn kde(text: &str) -> Option<Settings> {
    let mut active = false;
    let mut fields = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            active = line.eq_ignore_ascii_case("[Proxy Settings]")
        } else if active && let Some((name, value)) = line.split_once('=') {
            fields.insert(name.trim(), value.trim());
        }
    }
    if *fields.get("ProxyType")? != "1" {
        return None;
    }
    let read = |name: &str, scheme: &str| {
        let mut parts = fields.get(name)?.split_whitespace();
        endpoint(parts.next()?, parts.next().unwrap_or_default(), scheme)
    };
    let ignore = if fields
        .get("ReversedException")
        .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    {
        ""
    } else {
        fields.get("NoProxyFor").copied().unwrap_or_default()
    };
    settings(
        read("httpProxy", "http"),
        read("httpsProxy", "http"),
        read("socksProxy", "socks5"),
        ignore,
    )
}

#[test]
fn desktop_manual_settings() {
    let mac=mac("HTTPEnable : 1\nHTTPProxy : 127.0.0.1\nHTTPPort : 3000\nSOCKSEnable : 1\nSOCKSProxy : ::1\nSOCKSPort : 3001\nExceptionsList : <array> {\n  0 : 10/8\n}").unwrap();
    assert_eq!(mac.http.unwrap().port(), Some(3000));
    assert_eq!(mac.https.unwrap().scheme(), "socks5");
    assert_eq!(mac.bypass, ["10/8"]);
    let win = windows("http=a:33;https=b:44", "<local>;*.test;10.*").unwrap();
    assert_eq!(win.https.unwrap().host_str(), Some("b"));
    assert_eq!(win.bypass, ["*.test", "10.*"]);
    let kp = kde("[Proxy Settings]\nProxyType=1\nhttpProxy=http://127.0.0.1 7890").unwrap();
    let gp=gnome("org.gnome.system.proxy mode 'manual'\norg.gnome.system.proxy.http host '127.0.0.1'\norg.gnome.system.proxy.http port 7890").unwrap();
    assert_eq!(kp.http, gp.http);
}
