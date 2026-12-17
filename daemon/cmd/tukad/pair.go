package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"net/http"
	"net/url"
	"os"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/computerclient"
	"github.com/arloor/tuka/daemon/internal/localsettings"
)

func pairCommand(args []string) (string, error) {
	flags := flag.NewFlagSet("tukad pair", flag.ContinueOnError)
	flags.Usage = func() {
		fmt.Fprintln(flags.Output(), "Usage: tukad pair [--data-dir DIR] [--ttl DURATION]")
		fmt.Fprintln(flags.Output(), "Print a one-time Relay V2 link from the running desktop daemon. Each link expires in 4 hours by default and replaces any unused link. Unused links are held in memory and expire when tukad restarts.")
		flags.PrintDefaults()
	}
	var client computerclient.Client
	flags.StringVar(&client.DataDir, "data-dir", firstNonEmpty(os.Getenv("TUKA_DATA_DIR"), defaultAppDataDir()), "Tuka daemon data directory")
	var ttlRaw string
	flags.StringVar(&ttlRaw, "ttl", fmt.Sprintf("%dh", api.DefaultCLIPairingTTL/time.Hour), "Pairing link lifetime, from 1m to 720h (e.g. 30m, 24h)")
	if err := flags.Parse(args); err != nil {
		return "", err
	}
	if flags.NArg() != 0 {
		return "", errors.New("unexpected arguments; use tukad pair --help")
	}
	ttl, err := api.ParsePairingTTL(ttlRaw)
	if err != nil {
		return "", err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	var settings struct {
		Settings localsettings.PublicView `json:"settings"`
	}
	if err := client.Do(ctx, http.MethodGet, "/api/chat/settings", nil, &settings); err != nil {
		return "", err
	}
	tunnel := settings.Settings.RemoteAccess.Tunnel
	if tunnel == nil || !tunnel.Enabled {
		return "", errors.New("请先在桌面端「设置 → 远程访问」启用公网中继 V2")
	}
	var status struct {
		Remote api.RemoteStatus `json:"remote"`
	}
	if err := client.Do(ctx, http.MethodGet, "/api/chat/remote/status", nil, &status); err != nil {
		return "", err
	}
	if status.Remote.Tunnel.State != "connected" || status.Remote.Tunnel.InstanceID != tunnel.InstanceID {
		return "", errors.New("公网中继尚未连接，请连接后重试")
	}

	// The reveal response also contains long-lived credentials. Only return a
	// V2 link for the instance we checked, even if settings changed meanwhile.
	revealPath := "/api/chat/remote/token/reveal"
	if ttl != api.DefaultPairingTTL {
		revealPath += "?ttl=" + url.QueryEscape(ttlRaw)
	}
	var result struct {
		Link string `json:"relayConnectUrl"`
	}
	if err := client.Do(ctx, http.MethodPost, revealPath, nil, &result); err != nil {
		return "", errors.New("生成配对链接失败，请检查本机 Tuka 是否仍在运行")
	}
	invalid := errors.New("未获得有效的 V2 配对链接，请检查中继配置")
	u, err := url.Parse(result.Link)
	if err != nil || u.Scheme != "tuka" || u.Host != "connect" || u.User != nil || u.Path != "" || u.Fragment != "" {
		return "", invalid
	}
	q, err := url.ParseQuery(u.RawQuery)
	if err != nil || len(q["v"]) != 1 || q.Get("v") != "2" || q.Has("token") ||
		len(q["pair"]) != 1 || !localsettings.IsValidHex64(q.Get("pair")) ||
		len(q["url"]) != 1 || q.Get("url") == "" || q.Get("url") != tunnel.PublicBaseURL {
		return "", invalid
	}
	return result.Link, nil
}
