package main

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/processsandbox"
	"github.com/arloor/tuka/daemon/internal/telemetry"
)

func main() {
	if handled, err := processsandbox.HandleInvocation(os.Args); handled {
		if err != nil {
			_, _ = fmt.Fprintln(os.Stderr, err)
			os.Exit(125)
		}
		return
	}

	var (
		dataDir          string
		workspaceDir     string
		builtinSkillsDir string
		addr             string
		tokenStdin       bool
		watchParentStdin bool
	)
	flag.StringVar(&dataDir, "data-dir", "", "Tuka local data directory (default OS app support dir)")
	flag.StringVar(&workspaceDir, "workspace-dir", "", "Agent working directory (default ~/tuka-workspace)")
	flag.StringVar(&builtinSkillsDir, "builtin-skills-dir", "", "Built-in skills directory")
	flag.StringVar(&addr, "addr", "", "Loopback listen address (e.g. 127.0.0.1:0 or 127.0.0.1:18789)")
	flag.BoolVar(&tokenStdin, "token-stdin", false, "Read daemon bearer token from first line of stdin")
	flag.BoolVar(&watchParentStdin, "watch-stdin", false, "Exit gracefully when stdin reaches EOF (sidecar parent exited)")
	flag.Parse()

	handshakeOut := reserveHandshakeStdout()
	logger := slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: slog.LevelInfo}))

	var stdinReader *bufio.Reader
	var token string
	if tokenStdin {
		stdinReader = bufio.NewReader(os.Stdin)
		line, err := stdinReader.ReadString('\n')
		if err != nil && err != io.EOF {
			logger.Error("read token from stdin failed", "error", err)
			os.Exit(1)
		}
		token = strings.TrimSpace(line)
	}
	if token == "" {
		token = strings.TrimSpace(os.Getenv("TUKA_DAEMON_TOKEN"))
	}
	if len(token) < 32 {
		token = randomHexToken(32)
	}

	opts := launchOptions{
		DataDir:          dataDir,
		WorkspaceDir:     workspaceDir,
		BuiltinSkillsDir: builtinSkillsDir,
		Addr:             addr,
		Token:            token,
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	if watchParentStdin || tokenStdin {
		if stdinReader == nil {
			stdinReader = bufio.NewReader(os.Stdin)
		}
		go func() {
			_, _ = io.Copy(io.Discard, stdinReader)
			logger.Info("stdin closed; shutting down tukad sidecar")
			stop()
		}()
	}

	cfg, fileCfg, err := loadConfig(opts, os.Getenv, logger)
	if err != nil {
		logger.Error("load tukad configuration failed", "error", err)
		os.Exit(1)
	}

	// Optional APMPlus telemetry if configured.
	teleCfg := telemetry.ConfigFromEnv()
	if teleCfg.APIKey == "" && fileCfg.Telemetry.APIKey != "" {
		teleCfg.APIKey = fileCfg.Telemetry.APIKey
		if fileCfg.Telemetry.Endpoint != "" {
			teleCfg.Endpoint = fileCfg.Telemetry.Endpoint
		}
		if fileCfg.Telemetry.ServiceName != "" {
			teleCfg.ServiceName = fileCfg.Telemetry.ServiceName
		}
	}
	if teleCfg.APIKey != "" {
		tele, teleErr := telemetry.Setup(ctx, teleCfg, logger)
		if teleErr != nil {
			logger.Warn("APMPlus telemetry setup failed; continuing without telemetry", "error", teleErr)
		} else if tele != nil {
			cfg.Telemetry = tele
			defer func() {
				shutCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
				defer cancel()
				tele.Shutdown(shutCtx)
			}()
		}
	}

	cfg.OnReady = func(boundAddr string) {
		handshake := map[string]any{
			"ready":   true,
			"addr":    boundAddr,
			"pid":     os.Getpid(),
			"dataDir": cfg.DataDir,
		}
		if encoded, err := json.Marshal(handshake); err == nil {
			_, _ = fmt.Fprintln(handshakeOut, string(encoded))
			_ = handshakeOut.Sync()
			if handshakeOut != os.Stderr {
				_ = handshakeOut.Close()
			}
		}
	}

	app, err := harness.Bootstrap(ctx, cfg)
	if err != nil {
		logger.Error("bootstrap tukad failed", "error", err)
		os.Exit(1)
	}
	defer func() {
		closeCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		app.Close(closeCtx)
	}()

	if err := app.Run(ctx); err != nil {
		logger.Error("tukad exited with error", "error", err)
		os.Exit(1)
	}
}

func randomHexToken(numBytes int) string {
	b := make([]byte, numBytes)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func defaultAppDataDir() string {
	if base, err := os.UserConfigDir(); err == nil && strings.TrimSpace(base) != "" {
		return filepath.Join(base, "tuka")
	}
	home, err := os.UserHomeDir()
	if err == nil && strings.TrimSpace(home) != "" {
		return filepath.Join(home, ".tuka")
	}
	return filepath.Join(".", "data")
}

func defaultWorkspaceDir() string {
	home, err := os.UserHomeDir()
	if err == nil && strings.TrimSpace(home) != "" {
		return filepath.Join(home, "tuka-workspace")
	}
	return filepath.Join(".", "workspace")
}
