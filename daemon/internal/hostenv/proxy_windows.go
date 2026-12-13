//go:build windows

package hostenv

import (
	"golang.org/x/net/http/httpproxy"
	"golang.org/x/sys/windows/registry"
)

const windowsInternetSettingsSubkey = `Software\Microsoft\Windows\CurrentVersion\Internet Settings`

func loadSystemProxyPlatform() httpproxy.Config {
	k, err := registry.OpenKey(registry.CURRENT_USER, windowsInternetSettingsSubkey, registry.QUERY_VALUE)
	if err != nil {
		return httpproxy.Config{}
	}
	defer func() { _ = k.Close() }()

	enabled, _, err := k.GetIntegerValue("ProxyEnable")
	if err != nil || enabled == 0 {
		return httpproxy.Config{}
	}
	proxyServer, _, err := k.GetStringValue("ProxyServer")
	if err != nil || proxyServer == "" {
		return httpproxy.Config{}
	}
	proxyOverride, _, _ := k.GetStringValue("ProxyOverride")
	return parseWindowsInternetSettings(enabled, proxyServer, proxyOverride)
}
