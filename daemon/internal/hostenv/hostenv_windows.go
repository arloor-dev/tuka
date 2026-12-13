//go:build windows

package hostenv

import (
	"context"
	"log/slog"
	"os"
	"strings"
	"sync"
	"time"

	"golang.org/x/sys/windows/registry"
)

const (
	windowsMachineEnvSubkey = `SYSTEM\CurrentControlSet\Control\Session Manager\Environment`
	windowsUserEnvSubkey    = `Environment`
	windowsRefreshTTL       = 2 * time.Second
)

var (
	windowsLiveMu      sync.Mutex
	windowsLiveEnabled bool
	windowsLastRefresh time.Time
	windowsCachedEnv   []string
	windowsPrevReg     map[string]string
)

func startPlatform(_ context.Context, logger *slog.Logger) {
	stateMu.Lock()
	if started {
		stateMu.Unlock()
		return
	}
	started = true
	ch := make(chan struct{})
	close(ch)
	readyCh = ch
	stateMu.Unlock()

	windowsLiveMu.Lock()
	windowsLiveEnabled = true
	windowsLiveMu.Unlock()

	_, applied := refreshWindowsRegistryEnvSnapshot()
	if logger != nil && len(applied) > 0 {
		logger.Info("hydrated local host environment from Windows Registry", "applied_vars", len(applied))
	}
}

func localEnvironPlatform(_ context.Context) []string {
	windowsLiveMu.Lock()
	enabled := windowsLiveEnabled
	last := windowsLastRefresh
	cached := windowsCachedEnv
	windowsLiveMu.Unlock()

	if !enabled {
		return os.Environ()
	}
	if len(cached) > 0 && time.Since(last) < windowsRefreshTTL {
		return append([]string(nil), cached...)
	}

	merged, _ := refreshWindowsRegistryEnvSnapshot()
	if len(merged) == 0 {
		return os.Environ()
	}
	return merged
}

func refreshWindowsRegistryEnvSnapshot() ([]string, map[string]string) {
	machineVars := readRegistryEnvKey(registry.LOCAL_MACHINE, windowsMachineEnvSubkey)
	userVars := readRegistryEnvKey(registry.CURRENT_USER, windowsUserEnvSubkey)
	if len(machineVars) == 0 && len(userVars) == 0 {
		return os.Environ(), nil
	}

	windowsLiveMu.Lock()
	prevReg := windowsPrevReg
	windowsLiveMu.Unlock()

	merged, applied, nextReg := MergeWindowsRegistryEnv(os.Environ(), machineVars, userVars, prevReg)
	proxyUpdated := false
	for k, v := range applied {
		if strings.EqualFold(k, "PATH") {
			if current := os.Getenv("PATH"); current != v {
				_ = os.Setenv("PATH", v)
			}
			continue
		}
		_ = os.Setenv(k, v)
		if isProxyEnvKey(k) {
			proxyUpdated = true
		}
	}
	if proxyUpdated {
		notifyProxyEnvChanged()
	}

	windowsLiveMu.Lock()
	windowsLastRefresh = time.Now()
	windowsCachedEnv = append([]string(nil), merged...)
	windowsPrevReg = nextReg
	windowsLiveMu.Unlock()

	return merged, applied
}

func readRegistryEnvKey(root registry.Key, subkey string) map[string]string {
	k, err := registry.OpenKey(root, subkey, registry.QUERY_VALUE)
	if err != nil {
		return nil
	}
	defer func() { _ = k.Close() }()

	names, err := k.ReadValueNames(0)
	if err != nil || len(names) == 0 {
		return nil
	}

	values := make(map[string]string, len(names))
	for _, name := range names {
		if strings.TrimSpace(name) == "" {
			continue
		}
		val, _, valErr := k.GetStringValue(name)
		if valErr != nil {
			continue
		}
		values[name] = val
	}
	return values
}
