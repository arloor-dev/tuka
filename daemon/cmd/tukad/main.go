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
	"runtime/debug"
	"strings"
	"sync"
	"syscall"
	"time"
	_ "time/tzdata"

	"github.com/arloor/tuka/daemon/internal/agentworker"
	"github.com/arloor/tuka/daemon/internal/computerclient"
	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/hostenv"
	"github.com/arloor/tuka/daemon/internal/localdb"
	"github.com/arloor/tuka/daemon/internal/processsandbox"
	"github.com/arloor/tuka/daemon/internal/telemetry"
)

func main() {
	if hostenv.HandlePrintEnv(os.Args) {
		return
	}
	if len(os.Args) >= 2 && os.Args[1] == "db" {
		if err := dbCommand(os.Args[2:]); err != nil && err != flag.ErrHelp {
			fmt.Fprintln(os.Stderr, "tukad db:", err)
			os.Exit(1)
		}
		return
	}
	if len(os.Args) >= 2 && os.Args[1] == "pair" {
		link, err := pairCommand(os.Args[2:])
		if err == flag.ErrHelp {
			return
		}
		if err == nil {
			_, err = fmt.Fprintln(os.Stdout, link)
		}
		if err != nil {
			fmt.Fprintln(os.Stderr, "tukad pair:", err)
			os.Exit(1)
		}
		return
	}
	if len(os.Args) >= 2 && os.Args[1] == "browser" {
		if err := browserCommand(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	if len(os.Args) >= 2 && os.Args[1] == "computer-use" {
		if err := computerCommand(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}

	if len(os.Args) == 2 && os.Args[1] == agentworker.Argument {
		if err := agentworker.Serve(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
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
		headless         bool
		tokenStdin       bool
		watchParentStdin bool
	)
	flag.Usage = func() {
		fmt.Fprintln(flag.CommandLine.Output(), "Usage: tukad [flags] | tukad <pair|browser|computer-use|db> [options]")
		flag.PrintDefaults()
	}
	flag.StringVar(&dataDir, "data-dir", "", "Tuka local data directory (default OS app support dir)")
	flag.StringVar(&workspaceDir, "workspace-dir", "", "Agent working directory (default ~/tuka-workspace)")
	flag.StringVar(&builtinSkillsDir, "builtin-skills-dir", "", "Built-in skills directory")
	flag.StringVar(&addr, "addr", "", "Listen address (e.g. 127.0.0.1:0, 127.0.0.1:18789, or 0.0.0.0:18789)")
	flag.BoolVar(&headless, "headless", false, "Run in standalone headless cloud mode (disables browser/computer desktop agents)")
	flag.BoolVar(&tokenStdin, "token-stdin", false, "Read daemon bearer token from first line of stdin")
	flag.BoolVar(&watchParentStdin, "watch-stdin", false, "Exit gracefully when stdin reaches EOF (sidecar parent exited)")
	keyFile := flag.String("db-key-file", os.Getenv("TUKA_DB_KEY_FILE"), "private SQLCipher key file")
	keyStdin := flag.Bool("db-key-stdin", false, "read database credentials after token")
	flag.Parse()

	handshakeOut := reserveHandshakeStdout()
	resolvedDataDir := firstNonEmpty(dataDir, os.Getenv("TUKA_DATA_DIR"), defaultAppDataDir())
	logWriter, closeLog := openDaemonLogWriter(resolvedDataDir)
	defer closeLog()
	configureCrashOutput(resolvedDataDir)
	logger := slog.New(slog.NewTextHandler(logWriter, &slog.HandlerOptions{Level: slog.LevelInfo}))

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
	var creds localdb.Credentials
	var keyErr error
	if *keyStdin {
		if stdinReader == nil {
			stdinReader = bufio.NewReader(os.Stdin)
		}
		creds, keyErr = localdb.ReadCredentials(stdinReader)
		*keyFile = ""
	} else {
		creds, keyErr = localdb.ReadKeyFile(*keyFile)
	}
	if keyErr != nil {
		logger.Error("database credentials unavailable", "error", keyErr)
		os.Exit(1)
	}
	defer clear(creds.Key)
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
		Headless:         headless,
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

	// Replace Go's one-shot http.ProxyFromEnvironment before any outbound HTTP
	// request runs so asynchronously hydrated shell/registry proxy env vars and
	// local OS system proxy settings take effect immediately.
	hostenv.InstallDefaultHTTPProxy()

	cfg, fileCfg, err := loadConfig(opts, os.Getenv, logger)
	if err != nil {
		logger.Error("load tukad configuration failed", "error", err)
		os.Exit(1)
	}
	lock, err := localdb.Lock(cfg.Isolation.DatabasePath)
	if err != nil {
		logger.Error("database lock failed", "error", err)
		os.Exit(1)
	}
	defer lock.Close()
	if *keyFile != "" {
		cfg.Isolation.KeyFile, err = filepath.EvalSymlinks(*keyFile)
		if err == nil {
			cfg.Isolation.KeyFile, err = filepath.Abs(cfg.Isolation.KeyFile)
		}
		if err != nil {
			logger.Error("cannot resolve database key path")
			os.Exit(1)
		}
	}
	if err = localdb.Prepare(ctx, cfg.Isolation.DatabasePath, creds, true, false); err != nil {
		if *keyStdin {
			fmt.Fprintln(handshakeOut, `{"databaseLocked":true}`)
		}
		logger.Error("database initialization failed", "error", err)
		os.Exit(1)
	}
	cfg.Isolation.DatabaseKey = creds.Key
	if !cfg.Headless {
		hostenv.Start(ctx, logger)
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

	var removeEndpoint func()
	defer func() {
		if removeEndpoint != nil {
			removeEndpoint()
		}
	}()
	endpointDir := cfg.DataDir
	cfg.OnReady = func(boundAddr string) {
		var err error
		removeEndpoint, err = computerclient.Publish(endpointDir, boundAddr, token)
		if err != nil {
			logger.Error("publish computer endpoint failed", "error", err)
			stop()
			return
		}

		handshake := map[string]any{
			"ready":   true,
			"addr":    boundAddr,
			"pid":     os.Getpid(),
			"dataDir": endpointDir,
		}
		if encoded, err := json.Marshal(handshake); err == nil {
			_, _ = fmt.Fprintln(handshakeOut, string(encoded))
			_ = handshakeOut.Sync()
			if handshakeOut != os.Stderr {
				_ = handshakeOut.Close()
			}
		}
	}

	cfg.DesktopManaged = watchParentStdin && tokenStdin && !cfg.Headless
	if cfg.DesktopManaged && os.Getenv("TUKA_MANAGED_RESTART_V1") == "1" {
		cfg.RestartEngine = stop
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

const maxDaemonLogBytes = 5 << 20

type daemonLogWriter struct {
	mu       sync.Mutex
	stderr   io.Writer
	filePath string
	file     *os.File
	written  int64
}

func openDaemonLogWriter(dataDir string) (io.Writer, func()) {
	if strings.TrimSpace(dataDir) == "" {
		return os.Stderr, func() {}
	}
	logDir := filepath.Join(dataDir, "logs")
	if err := os.MkdirAll(logDir, 0o700); err != nil {
		return os.Stderr, func() {}
	}
	logPath := filepath.Join(logDir, "tukad.log")
	file, size, err := openLogFile(logPath)
	if err != nil {
		return os.Stderr, func() {}
	}
	writer := &daemonLogWriter{
		stderr:   os.Stderr,
		filePath: logPath,
		file:     file,
		written:  size,
	}
	return writer, writer.Close
}

func openLogFile(path string) (*os.File, int64, error) {
	if info, err := os.Stat(path); err == nil && info.Size() >= maxDaemonLogBytes {
		backup := path + ".1"
		_ = os.Remove(backup)
		_ = os.Rename(path, backup)
	}
	file, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return nil, 0, err
	}
	var size int64
	if info, statErr := file.Stat(); statErr == nil {
		size = info.Size()
	}
	return file, size, nil
}

func (w *daemonLogWriter) Write(p []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.stderr != nil {
		_, _ = w.stderr.Write(p)
	}
	if w.file != nil {
		if w.written+int64(len(p)) > maxDaemonLogBytes {
			_ = w.file.Close()
			w.file = nil
			backup := w.filePath + ".1"
			_ = os.Remove(backup)
			_ = os.Rename(w.filePath, backup)
			if reopened, size, err := openLogFile(w.filePath); err == nil {
				w.file = reopened
				w.written = size
			}
		}
		if w.file != nil {
			n, _ := w.file.Write(p)
			w.written += int64(n)
		}
	}
	return len(p), nil
}

func (w *daemonLogWriter) Close() {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.file != nil {
		_ = w.file.Close()
		w.file = nil
	}
}

func configureCrashOutput(dataDir string) {
	if strings.TrimSpace(dataDir) == "" {
		return
	}
	logDir := filepath.Join(dataDir, "logs")
	if err := os.MkdirAll(logDir, 0o700); err != nil {
		return
	}
	crashPath := filepath.Join(logDir, "tukad-crash.log")
	file, _, err := openLogFile(crashPath)
	if err != nil {
		return
	}
	_ = debug.SetCrashOutput(file, debug.CrashOptions{})
	_ = file.Close()
}
