//go:build linux

package hostenv

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"golang.org/x/net/http/httpproxy"
)

const linuxProxyProbeTimeout = 500 * time.Millisecond

func loadSystemProxyPlatform() httpproxy.Config {
	if !hasLinuxDesktopSession() {
		return httpproxy.Config{}
	}

	desktop := strings.ToLower(strings.TrimSpace(os.Getenv("XDG_CURRENT_DESKTOP")))
	preferKDE := strings.Contains(desktop, "kde") || strings.TrimSpace(os.Getenv("KDE_FULL_SESSION")) != ""

	if preferKDE {
		if cfg := loadKDEProxy(); cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
			return cfg
		}
		if cfg := loadGNOMEProxy(); cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
			return cfg
		}
		return httpproxy.Config{}
	}

	if cfg := loadGNOMEProxy(); cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
		return cfg
	}
	return loadKDEProxy()
}

func hasLinuxDesktopSession() bool {
	for _, key := range []string{
		"DBUS_SESSION_BUS_ADDRESS",
		"XDG_CURRENT_DESKTOP",
		"GNOME_DESKTOP_SESSION_ID",
		"KDE_FULL_SESSION",
		"DESKTOP_SESSION",
	} {
		if strings.TrimSpace(os.Getenv(key)) != "" {
			return true
		}
	}
	return false
}

func loadKDEProxy() httpproxy.Config {
	configHome := strings.TrimSpace(os.Getenv("XDG_CONFIG_HOME"))
	if configHome == "" {
		home, err := os.UserHomeDir()
		if err != nil || strings.TrimSpace(home) == "" {
			return httpproxy.Config{}
		}
		configHome = filepath.Join(home, ".config")
	}
	raw, err := os.ReadFile(filepath.Join(configHome, "kioslaverc"))
	if err != nil || len(raw) == 0 {
		return httpproxy.Config{}
	}
	return parseKioslavercProxy(string(raw))
}

func loadGNOMEProxy() httpproxy.Config {
	gsettingsPath, err := exec.LookPath("gsettings")
	if err != nil {
		return httpproxy.Config{}
	}

	ctx, cancel := context.WithTimeout(context.Background(), linuxProxyProbeTimeout)
	defer cancel()

	mode, ok := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy", "mode")
	if !ok || trimGSettingsString(mode) != "manual" {
		return httpproxy.Config{}
	}

	httpHost, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.http", "host")
	httpPortStr, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.http", "port")
	httpsHost, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.https", "host")
	httpsPortStr, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.https", "port")
	socksHost, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.socks", "host")
	socksPortStr, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy.socks", "port")
	ignoreHosts, _ := runGSettingsGet(ctx, gsettingsPath, "org.gnome.system.proxy", "ignore-hosts")

	httpPort, _ := strconv.Atoi(strings.TrimSpace(httpPortStr))
	httpsPort, _ := strconv.Atoi(strings.TrimSpace(httpsPortStr))
	socksPort, _ := strconv.Atoi(strings.TrimSpace(socksPortStr))

	return parseGSettingsProxy(mode, httpHost, httpPort, httpsHost, httpsPort, socksHost, socksPort, ignoreHosts)
}

func runGSettingsGet(ctx context.Context, bin, schema, key string) (string, bool) {
	out, err := exec.CommandContext(ctx, bin, "get", schema, key).Output()
	if err != nil {
		return "", false
	}
	return strings.TrimSpace(string(out)), true
}
