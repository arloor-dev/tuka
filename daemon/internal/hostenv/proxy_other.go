//go:build !darwin && !windows && !linux

package hostenv

import "golang.org/x/net/http/httpproxy"

func loadSystemProxyPlatform() httpproxy.Config {
	return httpproxy.Config{}
}
