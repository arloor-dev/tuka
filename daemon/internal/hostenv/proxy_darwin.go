//go:build darwin

package hostenv

import (
	"context"
	"os/exec"
	"time"

	"golang.org/x/net/http/httpproxy"
)

const darwinProxyProbeTimeout = 500 * time.Millisecond

func loadSystemProxyPlatform() httpproxy.Config {
	ctx, cancel := context.WithTimeout(context.Background(), darwinProxyProbeTimeout)
	defer cancel()

	out, err := exec.CommandContext(ctx, "/usr/sbin/scutil", "--proxy").Output()
	if err != nil || len(out) == 0 {
		return httpproxy.Config{}
	}
	return parseScutilProxyOutput(string(out))
}
