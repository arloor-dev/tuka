// Package browseragent runs agent-browser inside an isolated subagent so
// multi-step web snapshots and DOM interactions stay out of the main agent's
// context window. By default it targets the user's Microsoft Edge profile and
// falls back to Google Chrome when Edge is not installed.
package browseragent

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/tools"
)

const (
	BrowserAuto   = "auto"
	BrowserEdge   = "edge"
	BrowserChrome = "chrome"

	ModeAttached      = "attached"
	ModeStagedProfile = "staged_profile"

	defaultIdleTimeout         = 30 * time.Minute
	defaultLaunchWaitTimeout   = 15 * time.Second
	defaultCDPProbeTimeout     = 1500 * time.Millisecond
	defaultRelayProbeTimeout   = 2500 * time.Millisecond
	defaultRelayReconnectGrace = 3 * time.Second
	defaultLiveLaunchWait      = 10 * time.Second
	liveLaunchCooldown         = 15 * time.Second
	maxStagedProfileBytes      = 512 << 20 // 512 MiB cap for copied profile state
	maxStagedSingleFileBytes   = 128 << 20 // 128 MiB per-file cap
)

// BrowserSpec describes a resolved local browser executable and user profile.
type BrowserSpec struct {
	Kind           string // "edge" or "chrome"
	ExecutablePath string
	UserDataDir    string
	ProfileDir     string
	ProfileDisplay string
}

// ManagerConfig configures browser discovery and session lifecycle.
type ManagerConfig struct {
	// OnTakeover cancels the active browser task. It must not call back into the relay.
	OnTakeover func()
	// PreferredBrowser is "auto" (default: Edge then Chrome), "edge", or "chrome".
	PreferredBrowser string
	// ExecutablePath overrides browser binary auto-discovery when non-empty.
	ExecutablePath string
	// UserDataDir overrides browser user-data-dir discovery when non-empty.
	UserDataDir string
	// DefaultProfile optionally selects a default profile name/directory.
	DefaultProfile string
	// AgentBrowserBin overrides agent-browser binary lookup when non-empty.
	AgentBrowserBin string
	// EnableRelay starts the local loopback CDP WebSocket relay for the Tuka
	// Browser Bridge MV3 extension so live Edge/Chrome can be controlled with
	// zero "Allow remote debugging?" confirmation popups.
	EnableRelay bool
	// RelayAddr overrides the loopback relay bind address (default 127.0.0.1:19222).
	RelayAddr string
	// DataDir stores the persistent relay token and synced browser-extension directory.
	DataDir string
	// IdleTimeout closes idle managed browser sessions after this duration.
	IdleTimeout time.Duration
	Logger      *slog.Logger

	// Test hooks (nil in production).
	goos                  string
	allowEmptyExtOrigin   bool
	relayExtPingInterval  time.Duration
	relayExtReadTimeout   time.Duration
	executablePath        func() (string, error)
	homeDir               func() (string, error)
	getenv                func(string) string
	statFile              func(string) (os.FileInfo, error)
	lookPath              func(string) (string, error)
	now                   func() time.Time
	probeCDP              func(ctx context.Context, port string) bool
	launchBrowser         func(ctx context.Context, spec BrowserSpec, stagedDir string, headed bool, env []string) (*launchedBrowser, error)
	hasBridgeExtension    func(userDataDir, profileDir, extDir string) bool
	launchLiveBrowser     func(ctx context.Context, spec BrowserSpec, env []string) error
	liveLaunchWaitTimeout time.Duration
	connectSession        func(ctx context.Context, abBin, abSession, wsURL string, pinTab bool, env []string) error
	closeABSession        func(ctx context.Context, abBin, abSession string, env []string) error
	runCLICommandFn       func(ctx context.Context, abBin string, args []string, stdin string, env []string) (cliExecResult, error)
}

type launchedBrowser struct {
	cmd   *exec.Cmd
	done  chan struct{}
	wsURL string
	stop  func()
}

func (b *launchedBrowser) alive() bool {
	if b == nil {
		return false
	}
	if b.done == nil {
		return true
	}
	select {
	case <-b.done:
		return false
	default:
		return true
	}
}

func (b *launchedBrowser) close() {
	if b == nil {
		return
	}
	if b.stop != nil {
		b.stop()
		return
	}
	terminateProcessTree(b.cmd, b.done)
}

// SessionRequest controls how a managed browser session is opened or reused.
type SessionRequest struct {
	Browser     string
	Profile     string
	Headless    bool
	RequireLive bool
}

// ManagedSession represents one active browser + agent-browser session bound
// to a parent conversation.
type ManagedSession struct {
	Key           string
	ABSession     string
	Spec          BrowserSpec
	Mode          string // ModeAttached, ModeExtension, or ModeStagedProfile
	Headed        bool
	ScreenshotDir string

	socketDir string
	runRelay  *CDPRelay // non-nil for a task-scoped extension connection
	cdpPort   string
	cdpURL    string
	pinTab    bool
	stagedDir string
	owned     *launchedBrowser
	lastUsed  time.Time
}

// Manager owns per-conversation Edge/Chrome processes and staged user profiles.
type Manager struct {
	cfg   ManagerConfig
	relay *CDPRelay

	mu       sync.Mutex
	sessions map[string]*ManagedSession
	locks    map[string]*sync.Mutex
	abLocks  map[string]*sync.Mutex
	runSems  map[string]chan struct{}
	closed   bool
	stopCh   chan struct{}
	stopOnce sync.Once

	liveLaunchMu sync.Mutex
	liveLaunches map[[3]string]time.Time // browser kind, user data directory, profile directory
}

// NewManager creates a browser session manager and starts its idle reaper.
func NewManager(cfg ManagerConfig) *Manager {
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.IdleTimeout <= 0 {
		cfg.IdleTimeout = defaultIdleTimeout
	}
	if cfg.goos == "" {
		cfg.goos = runtime.GOOS
	}
	if cfg.executablePath == nil {
		cfg.executablePath = os.Executable
	}
	if cfg.homeDir == nil {
		cfg.homeDir = os.UserHomeDir
	}
	if cfg.getenv == nil {
		cfg.getenv = os.Getenv
	}
	if cfg.statFile == nil {
		cfg.statFile = os.Stat
	}
	if cfg.lookPath == nil {
		cfg.lookPath = exec.LookPath
	}
	if cfg.now == nil {
		cfg.now = time.Now
	}
	if cfg.probeCDP == nil {
		cfg.probeCDP = defaultProbeCDP
	}
	if cfg.launchBrowser == nil {
		cfg.launchBrowser = defaultLaunchBrowser
	}
	if cfg.hasBridgeExtension == nil {
		cfg.hasBridgeExtension = hasInstalledBridgeExtension
	}
	if cfg.launchLiveBrowser == nil {
		cfg.launchLiveBrowser = launchLiveBrowser
	}
	if cfg.liveLaunchWaitTimeout <= 0 {
		cfg.liveLaunchWaitTimeout = defaultLiveLaunchWait
	}
	if cfg.connectSession == nil {
		cfg.connectSession = defaultConnectSession
	}
	if cfg.closeABSession == nil {
		cfg.closeABSession = defaultCloseABSession
	}
	if cfg.runCLICommandFn == nil {
		cfg.runCLICommandFn = defaultRunCLICommand
	}
	m := &Manager{
		cfg:          cfg,
		sessions:     make(map[string]*ManagedSession),
		locks:        make(map[string]*sync.Mutex),
		abLocks:      make(map[string]*sync.Mutex),
		runSems:      make(map[string]chan struct{}),
		stopCh:       make(chan struct{}),
		liveLaunches: make(map[[3]string]time.Time),
	}
	if cfg.EnableRelay {
		relay, err := startCDPRelay(relayConfig{
			OnTakeover:          cfg.OnTakeover,
			Addr:                cfg.RelayAddr,
			DataDir:             cfg.DataDir,
			Logger:              cfg.Logger,
			AllowEmptyExtOrigin: cfg.allowEmptyExtOrigin,
			ExtPingInterval:     cfg.relayExtPingInterval,
			ExtReadTimeout:      cfg.relayExtReadTimeout,
		})
		if err != nil {
			cfg.Logger.Warn("browser CDP extension relay failed to start; falling back to direct CDP/staged profile",
				"addr", cfg.RelayAddr, "error", err)
		} else {
			m.relay = relay
		}
	}
	go m.reapLoop()
	return m
}

// Relay returns the local browser extension CDP relay if enabled and running.
func (m *Manager) Relay() *CDPRelay {
	if m == nil {
		return nil
	}
	return m.relay
}

func (m *Manager) sessionLock(key string) *sync.Mutex {
	m.mu.Lock()
	defer m.mu.Unlock()
	lk, ok := m.locks[key]
	if !ok {
		lk = &sync.Mutex{}
		m.locks[key] = lk
	}
	return lk
}

func (m *Manager) abSessionLock(abSession string) *sync.Mutex {
	m.mu.Lock()
	defer m.mu.Unlock()
	lk, ok := m.abLocks[abSession]
	if !ok {
		lk = &sync.Mutex{}
		m.abLocks[abSession] = lk
	}
	return lk
}

// acquireRunSlot serializes concurrent subagent runs sharing the same
// agent-browser session (for example, multiple conversations reusing one live
// Edge CDP WebSocket connection) while respecting context cancellation.
func (m *Manager) acquireRunSlot(ctx context.Context, abSession string) (func(), error) {
	m.mu.Lock()
	sem, ok := m.runSems[abSession]
	if !ok {
		sem = make(chan struct{}, 1)
		m.runSems[abSession] = sem
	}
	m.mu.Unlock()

	select {
	case sem <- struct{}{}:
		return func() { <-sem }, nil
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func sessionKey(userID, parentSessionID string) string {
	return strings.TrimSpace(userID) + "\x00" + strings.TrimSpace(parentSessionID)
}

func makeABSessionName(key string) string {
	sum := sha256.Sum256([]byte(key))
	var nonce [4]byte
	_, _ = rand.Read(nonce[:])
	return fmt.Sprintf("tuka-br-%x-%s", sum[:6], hex.EncodeToString(nonce[:]))
}

// makeLiveABSessionName derives a stable, deterministic agent-browser session
// name for an already-running browser profile. Sharing one daemon session
// across conversations and Tuka restarts keeps the user-approved CDP WebSocket
// connection open so Chromium/Edge M144+ does not repeatedly show the
// "Allow remote debugging?" confirmation dialog.
func makeLiveABSessionName(kind, userDataDir string) string {
	sum := sha256.Sum256([]byte(strings.ToLower(strings.TrimSpace(kind)) + "\x00" + filepath.Clean(strings.TrimSpace(userDataDir))))
	return fmt.Sprintf("tuka-live-%x", sum[:6])
}

func makeExtensionABSessionName(kind, relayAddr string) string {
	sum := sha256.Sum256([]byte(strings.ToLower(strings.TrimSpace(kind)) + "\x00" + strings.TrimSpace(relayAddr)))
	return fmt.Sprintf("tuka-ext-%x", sum[:6])
}

// openRunSession never enters the shared conversation cache or falls back to
// another browser. A failed isolated connection must not inherit a sibling's tab.
func (m *Manager) openRunSession(ctx context.Context, relay *CDPRelay, req SessionRequest) (*ManagedSession, string, error) {
	bin, err := m.ResolveAgentBrowserBin()
	if err != nil {
		return nil, "", err
	}
	spec, err := m.DetectBrowser(req)
	if err != nil {
		return nil, "", err
	}
	spec.Kind = relay.BrowserKind()
	if spec.Kind == "" {
		return nil, "", errors.New("浏览器任务连接已断开")
	}
	// A private socket directory also contains the CLI's pin and lock files.
	dir, err := os.MkdirTemp("", "tuka-ab-")
	if err != nil {
		return nil, "", err
	}
	sess := &ManagedSession{
		ABSession: makeExtensionABSessionName(spec.Kind, relay.Token()),
		Spec:      spec,
		Mode:      ModeExtension,
		socketDir: dir,
		Headed:    true,
		runRelay:  relay,
		cdpURL:    relay.CDPWebSocketURL(),
		pinTab:    true,
	}
	env := m.sessionEnv(sess)
	err = m.cfg.connectSession(ctx, bin, sess.ABSession, sess.cdpURL, true, env)
	return sess, bin, err
}

func (m *Manager) sessionEnv(sess *ManagedSession) []string {
	env := cleanBrowserEnv(m.cfg.getenv)
	if sess.socketDir != "" {
		env = append(env, "AGENT_BROWSER_SOCKET_DIR="+sess.socketDir)
	}
	return env
}

func (m *Manager) closeRunSession(bin string, sess *ManagedSession) error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := m.cfg.closeABSession(ctx, bin, sess.ABSession, m.sessionEnv(sess)); err != nil {
		return err
	}
	return os.RemoveAll(sess.socketDir)
}

func (m *Manager) sessionRelay(sess *ManagedSession) *CDPRelay {
	if sess.runRelay != nil {
		return sess.runRelay
	}
	return m.relay
}

// ResolveAgentBrowserBin locates the agent-browser executable.
func (m *Manager) ResolveAgentBrowserBin() (string, error) {
	unwrap := func(found string) string {
		if m.cfg.goos != "windows" {
			return found
		}
		lower := strings.ToLower(found)
		if strings.HasSuffix(lower, ".exe") {
			return found
		}
		arch := "x64"
		if runtime.GOARCH == "arm64" {
			arch = "arm64"
		}
		dir := filepath.Dir(found)
		native := filepath.Join(dir, "node_modules", "agent-browser", "bin", "agent-browser-win32-"+arch+".exe")
		if info, err := m.cfg.statFile(native); err == nil && !info.IsDir() {
			return native
		}
		return found
	}

	if explicit := strings.TrimSpace(m.cfg.AgentBrowserBin); explicit != "" {
		if info, err := m.cfg.statFile(explicit); err == nil && !info.IsDir() {
			return unwrap(explicit), nil
		}
		if found, err := m.cfg.lookPath(explicit); err == nil {
			return unwrap(found), nil
		}
		return "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    fmt.Sprintf("configured agent-browser executable %q was not found", explicit),
		}
	}
	// Desktop distributions bundle agent-browser next to tukad so browser
	// automation works out of the box without Node.js or external PATH setup.
	binName := "agent-browser"
	if m.cfg.goos == "windows" {
		binName = "agent-browser.exe"
	}
	if exe, err := m.cfg.executablePath(); err == nil && strings.TrimSpace(exe) != "" {
		exeDir := filepath.Dir(exe)
		for _, candidate := range []string{
			filepath.Join(exeDir, binName),
			filepath.Join(exeDir, "..", "Resources", binName),
		} {
			if info, statErr := m.cfg.statFile(candidate); statErr == nil && !info.IsDir() {
				if abs, absErr := filepath.Abs(candidate); absErr == nil {
					return unwrap(abs), nil
				}
				return unwrap(candidate), nil
			}
		}
	}
	if found, err := m.cfg.lookPath("agent-browser"); err == nil {
		return unwrap(found), nil
	}
	// Check common platform global install locations in case GUI PATH is minimal.
	var extra []string
	if m.cfg.goos == "windows" {
		arch := "x64"
		if runtime.GOARCH == "arm64" {
			arch = "arm64"
		}
		if appData := strings.TrimSpace(m.cfg.getenv("APPDATA")); appData != "" {
			extra = append(extra,
				filepath.Join(appData, "npm", "node_modules", "agent-browser", "bin", "agent-browser-win32-"+arch+".exe"),
				filepath.Join(appData, "npm", "agent-browser.cmd"),
			)
		}
		if home, err := m.cfg.homeDir(); err == nil && home != "" {
			extra = append(extra,
				filepath.Join(home, ".cargo", "bin", "agent-browser.exe"),
				filepath.Join(home, ".local", "bin", "agent-browser.exe"),
			)
		}
	} else {
		extra = append(extra,
			"/opt/homebrew/bin/agent-browser",
			"/usr/local/bin/agent-browser",
		)
		if home, err := m.cfg.homeDir(); err == nil && home != "" {
			extra = append(extra,
				filepath.Join(home, ".npm-global", "bin", "agent-browser"),
				filepath.Join(home, ".cargo", "bin", "agent-browser"),
				filepath.Join(home, ".local", "bin", "agent-browser"),
			)
		}
	}
	for _, candidate := range extra {
		if info, err := m.cfg.statFile(candidate); err == nil && !info.IsDir() {
			return unwrap(candidate), nil
		}
	}
	return "", &tools.ToolError{
		Code:      tools.ErrorUnavailable,
		Operation: "browser_agent",
		Detail:    "agent-browser CLI is not installed or not in PATH (install via `npm i -g agent-browser` or `brew install agent-browser`)",
	}
}

// DetectBrowser resolves the target browser and user profile.
// Default order: Microsoft Edge under the user's profile, falling back to Google Chrome.
func (m *Manager) DetectBrowser(req SessionRequest) (BrowserSpec, error) {
	home, err := m.cfg.homeDir()
	if err != nil || strings.TrimSpace(home) == "" {
		return BrowserSpec{}, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "unable to resolve user home directory for browser profiles",
		}
	}

	preferred := strings.ToLower(strings.TrimSpace(req.Browser))
	if preferred == "" {
		preferred = strings.ToLower(strings.TrimSpace(m.cfg.PreferredBrowser))
	}
	if preferred == "" {
		preferred = BrowserAuto
	}
	if preferred != BrowserAuto && preferred != BrowserEdge && preferred != BrowserChrome {
		return BrowserSpec{}, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "browser_agent",
			Detail:    fmt.Sprintf("unsupported browser %q; expected auto, edge, or chrome", preferred),
		}
	}

	profileReq := strings.TrimSpace(req.Profile)
	if profileReq == "" {
		profileReq = strings.TrimSpace(m.cfg.DefaultProfile)
	}

	// Explicit executable override.
	if explicitExe := strings.TrimSpace(m.cfg.ExecutablePath); explicitExe != "" {
		if info, statErr := m.cfg.statFile(explicitExe); statErr != nil || info.IsDir() {
			return BrowserSpec{}, &tools.ToolError{
				Code:      tools.ErrorUnavailable,
				Operation: "browser_agent",
				Detail:    fmt.Sprintf("configured browser executable %q not found", explicitExe),
			}
		}
		kind := preferred
		if kind == BrowserAuto {
			if strings.Contains(strings.ToLower(explicitExe), "edge") {
				kind = BrowserEdge
			} else {
				kind = BrowserChrome
			}
		}
		userDataDir := strings.TrimSpace(m.cfg.UserDataDir)
		if userDataDir == "" {
			userDataDir = m.defaultUserDataDir(kind, home)
		}
		profileDir, display, profErr := m.resolveProfileDirectory(userDataDir, profileReq)
		if profErr != nil {
			return BrowserSpec{}, profErr
		}
		return BrowserSpec{
			Kind:           kind,
			ExecutablePath: explicitExe,
			UserDataDir:    userDataDir,
			ProfileDir:     profileDir,
			ProfileDisplay: display,
		}, nil
	}

	var order []string
	switch preferred {
	case BrowserEdge:
		order = []string{BrowserEdge}
	case BrowserChrome:
		order = []string{BrowserChrome}
	default:
		order = []string{BrowserEdge, BrowserChrome}
	}

	for _, kind := range order {
		exe := m.findBrowserExecutable(kind, home)
		if exe == "" {
			continue
		}
		userDataDir := strings.TrimSpace(m.cfg.UserDataDir)
		if userDataDir == "" {
			userDataDir = m.defaultUserDataDir(kind, home)
		}
		profileDir, display, profErr := m.resolveProfileDirectory(userDataDir, profileReq)
		if profErr != nil {
			return BrowserSpec{}, profErr
		}
		return BrowserSpec{
			Kind:           kind,
			ExecutablePath: exe,
			UserDataDir:    userDataDir,
			ProfileDir:     profileDir,
			ProfileDisplay: display,
		}, nil
	}

	switch preferred {
	case BrowserEdge:
		return BrowserSpec{}, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "Microsoft Edge executable was not found on this machine",
		}
	case BrowserChrome:
		return BrowserSpec{}, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "Google Chrome executable was not found on this machine",
		}
	default:
		return BrowserSpec{}, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "neither Microsoft Edge nor Google Chrome was found on this machine",
		}
	}
}

func darwinAppBundlePath(executablePath string) string {
	// Use macOS path semantics regardless of the host OS.
	for dir := path.Dir(executablePath); dir != path.Dir(dir); dir = path.Dir(dir) {
		if strings.EqualFold(path.Ext(dir), ".app") {
			return dir
		}
	}
	return ""
}

func (m *Manager) findBrowserExecutable(kind, home string) string {
	var paths []string
	var commands []string

	switch m.cfg.goos {
	case "darwin":
		if kind == BrowserEdge {
			paths = []string{
				"/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
				filepath.Join(home, "Applications", "Microsoft Edge.app", "Contents", "MacOS", "Microsoft Edge"),
			}
		} else {
			paths = []string{
				"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
				filepath.Join(home, "Applications", "Google Chrome.app", "Contents", "MacOS", "Google Chrome"),
			}
		}
	case "windows":
		pf := m.cfg.getenv("ProgramFiles")
		pf86 := m.cfg.getenv("ProgramFiles(x86)")
		localApp := m.cfg.getenv("LOCALAPPDATA")
		if kind == BrowserEdge {
			for _, base := range []string{pf86, pf, localApp} {
				if base != "" {
					paths = append(paths, filepath.Join(base, "Microsoft", "Edge", "Application", "msedge.exe"))
				}
			}
			commands = []string{"msedge.exe", "msedge"}
		} else {
			for _, base := range []string{pf, pf86, localApp} {
				if base != "" {
					paths = append(paths, filepath.Join(base, "Google", "Chrome", "Application", "chrome.exe"))
				}
			}
			commands = []string{"chrome.exe", "chrome"}
		}
	default: // linux and other unix
		if kind == BrowserEdge {
			paths = []string{
				"/usr/bin/microsoft-edge",
				"/usr/bin/microsoft-edge-stable",
				"/opt/microsoft/msedge/msedge",
			}
			commands = []string{"microsoft-edge", "microsoft-edge-stable"}
		} else {
			paths = []string{
				"/usr/bin/google-chrome",
				"/usr/bin/google-chrome-stable",
				"/usr/bin/chromium",
				"/usr/bin/chromium-browser",
			}
			commands = []string{"google-chrome", "google-chrome-stable", "chromium"}
		}
	}

	for _, candidate := range paths {
		if info, err := m.cfg.statFile(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	for _, cmdName := range commands {
		if found, err := m.cfg.lookPath(cmdName); err == nil && found != "" {
			return found
		}
	}
	return ""
}

func (m *Manager) defaultUserDataDir(kind, home string) string {
	switch m.cfg.goos {
	case "darwin":
		if kind == BrowserEdge {
			return filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
		}
		return filepath.Join(home, "Library", "Application Support", "Google", "Chrome")
	case "windows":
		localApp := m.cfg.getenv("LOCALAPPDATA")
		if localApp == "" {
			localApp = filepath.Join(home, "AppData", "Local")
		}
		if kind == BrowserEdge {
			return filepath.Join(localApp, "Microsoft", "Edge", "User Data")
		}
		return filepath.Join(localApp, "Google", "Chrome", "User Data")
	default:
		cfgHome := m.cfg.getenv("XDG_CONFIG_HOME")
		if cfgHome == "" {
			cfgHome = filepath.Join(home, ".config")
		}
		if kind == BrowserEdge {
			return filepath.Join(cfgHome, "microsoft-edge")
		}
		return filepath.Join(cfgHome, "google-chrome")
	}
}

type localStateFile struct {
	Profile struct {
		LastUsed  string `json:"last_used"`
		InfoCache map[string]struct {
			Name     string `json:"name"`
			GaiaName string `json:"gaia_name"`
			UserName string `json:"user_name"`
		} `json:"info_cache"`
	} `json:"profile"`
}

func (m *Manager) resolveProfileDirectory(userDataDir, requested string) (dirName string, displayName string, err error) {
	var state localStateFile
	if userDataDir != "" {
		if raw, readErr := os.ReadFile(filepath.Join(userDataDir, "Local State")); readErr == nil {
			_ = json.Unmarshal(raw, &state)
		}
	}

	dirExists := func(name string) bool {
		if userDataDir == "" || name == "" {
			return false
		}
		if strings.ContainsAny(name, `/\`) || name == "." || name == ".." {
			return false
		}
		info, statErr := m.cfg.statFile(filepath.Join(userDataDir, name))
		return statErr == nil && info.IsDir()
	}

	displayFor := func(name string) string {
		if info, ok := state.Profile.InfoCache[name]; ok {
			if strings.TrimSpace(info.Name) != "" {
				return strings.TrimSpace(info.Name)
			}
			if strings.TrimSpace(info.UserName) != "" {
				return strings.TrimSpace(info.UserName)
			}
		}
		return name
	}

	if requested != "" {
		if strings.ContainsAny(requested, `/\`) || requested == "." || requested == ".." {
			return "", "", &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "browser_agent",
				Detail:    "profile must be a profile directory or display name, not a filesystem path",
			}
		}
		if dirExists(requested) {
			return requested, displayFor(requested), nil
		}
		lower := strings.ToLower(requested)
		var matches []string
		for candidate, info := range state.Profile.InfoCache {
			if !dirExists(candidate) {
				continue
			}
			if strings.EqualFold(candidate, requested) ||
				strings.ToLower(strings.TrimSpace(info.Name)) == lower ||
				strings.ToLower(strings.TrimSpace(info.GaiaName)) == lower ||
				strings.ToLower(strings.TrimSpace(info.UserName)) == lower {
				matches = append(matches, candidate)
			}
		}
		sort.Strings(matches)
		if len(matches) == 1 {
			return matches[0], displayFor(matches[0]), nil
		}
		if len(matches) > 1 {
			return "", "", &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "browser_agent",
				Detail:    fmt.Sprintf("ambiguous profile name %q; matches: %s", requested, strings.Join(matches, ", ")),
			}
		}
		avail := listAvailableProfiles(userDataDir, state)
		if len(avail) > 0 {
			return "", "", &tools.ToolError{
				Code:      tools.ErrorNotFound,
				Operation: "browser_agent",
				Detail:    fmt.Sprintf("browser profile %q not found; available: %s", requested, strings.Join(avail, ", ")),
			}
		}
		return requested, requested, nil
	}

	// Default selection: last_used -> Default -> first Profile * -> Default.
	if last := strings.TrimSpace(state.Profile.LastUsed); last != "" && dirExists(last) {
		return last, displayFor(last), nil
	}
	if dirExists("Default") {
		return "Default", displayFor("Default"), nil
	}
	if userDataDir != "" {
		if entries, readErr := os.ReadDir(userDataDir); readErr == nil {
			var profiles []string
			for _, entry := range entries {
				if entry.IsDir() && strings.HasPrefix(entry.Name(), "Profile ") {
					profiles = append(profiles, entry.Name())
				}
			}
			sort.Strings(profiles)
			if len(profiles) > 0 {
				return profiles[0], displayFor(profiles[0]), nil
			}
		}
	}
	return "Default", "Default", nil
}

func listAvailableProfiles(userDataDir string, state localStateFile) []string {
	seen := map[string]struct{}{}
	var out []string
	for dir, info := range state.Profile.InfoCache {
		if strings.TrimSpace(dir) == "" {
			continue
		}
		seen[dir] = struct{}{}
		label := dir
		if name := strings.TrimSpace(info.Name); name != "" && name != dir {
			label = fmt.Sprintf("%s (%s)", dir, name)
		}
		out = append(out, label)
	}
	if userDataDir != "" {
		if entries, err := os.ReadDir(userDataDir); err == nil {
			for _, entry := range entries {
				if !entry.IsDir() {
					continue
				}
				n := entry.Name()
				if n == "Default" || strings.HasPrefix(n, "Profile ") {
					if _, ok := seen[n]; !ok {
						out = append(out, n)
					}
				}
			}
		}
	}
	sort.Strings(out)
	return out
}

func hasInstalledBridgeExtension(userDataDir, profileDir, extDir string) bool {
	if extDir == "" {
		return false
	}
	extDir = filepath.Clean(extDir)
	extInfo, extStatErr := os.Stat(extDir)
	realExtDir := extDir
	if resolved, err := filepath.EvalSymlinks(extDir); err == nil {
		realExtDir = resolved
	}
	samePath := func(left, right string) bool {
		if runtime.GOOS == "windows" || (runtime.GOOS == "darwin" && errors.Is(extStatErr, os.ErrNotExist)) {
			return strings.EqualFold(left, right)
		}
		return left == right
	}

	for _, file := range []string{"Secure Preferences", "Preferences"} {
		data, err := os.ReadFile(filepath.Join(userDataDir, profileDir, file))
		if err != nil {
			continue
		}
		var prefs struct {
			Extensions struct {
				Settings map[string]json.RawMessage `json:"settings"`
			} `json:"extensions"`
		}
		if json.Unmarshal(data, &prefs) != nil {
			continue
		}
		for _, raw := range prefs.Extensions.Settings {
			var entry struct {
				Path           string          `json:"path"`
				State          json.RawMessage `json:"state"`
				DisableReasons any             `json:"disable_reasons"`
			}
			if json.Unmarshal(raw, &entry) != nil || entry.Path == "" {
				continue
			}
			if len(entry.State) != 0 && string(entry.State) != "1" {
				var state string
				if json.Unmarshal(entry.State, &state) != nil ||
					(state != "1" && !strings.EqualFold(state, "active") && !strings.EqualFold(state, "enabled")) {
					continue
				}
			}
			switch reasons := entry.DisableReasons.(type) {
			case nil:
			case float64: // Older Chromium profiles store a bitmask.
				if reasons != 0 {
					continue
				}
			case []any:
				if len(reasons) != 0 {
					continue
				}
			default:
				continue
			}
			path := filepath.Clean(entry.Path)
			if samePath(path, extDir) || samePath(path, realExtDir) {
				return true
			}
			if extStatErr == nil {
				if pathInfo, err := os.Stat(path); err == nil && os.SameFile(extInfo, pathInfo) {
					return true
				}
			}
			if resolved, err := filepath.EvalSymlinks(path); err == nil && samePath(resolved, realExtDir) {
				return true
			}
		}
	}
	return false
}

// EnsureSession returns an active ManagedSession for (userID, parentSessionID),
// launching or attaching to Edge (or fallback Chrome) when needed.
func (m *Manager) EnsureSession(ctx context.Context, userID, parentSessionID string, req SessionRequest) (*ManagedSession, string, error) {
	if req.RequireLive && strings.TrimSpace(req.Profile) != "" {
		return nil, "", &tools.ToolError{
			Code: tools.ErrorInvalidArgument, Operation: ToolName,
			Detail: "live attachment uses the active browser profile; omit the profile override",
		}
	}
	abBin, err := m.ResolveAgentBrowserBin()
	if err != nil {
		return nil, "", err
	}

	key := sessionKey(userID, parentSessionID)
	lk := m.sessionLock(key)
	lk.Lock()
	defer lk.Unlock()

	spec, err := m.DetectBrowser(req)
	if err != nil {
		return nil, "", err
	}

	m.mu.Lock()
	if m.closed {
		m.mu.Unlock()
		return nil, "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "browser manager is shut down",
		}
	}
	existing := m.sessions[key]
	m.mu.Unlock()

	wantHeaded := !req.Headless
	useActiveProfile := strings.TrimSpace(req.Profile) == ""
	reqBrowser := strings.ToLower(strings.TrimSpace(req.Browser))
	upgradeStaged := false
	if existing != nil && existing.Mode == ModeStagedProfile && wantHeaded && useActiveProfile && m.relay.Connected() {
		extBrowser := m.relay.BrowserKind()
		if extBrowser == "" {
			extBrowser = spec.Kind
		}
		upgradeStaged = browserRequestMatches(reqBrowser, extBrowser)
	}
	if existing != nil && !upgradeStaged && (!req.RequireLive || existing.Mode != ModeStagedProfile) &&
		existing.matches(spec, wantHeaded) && m.isSessionHealthy(ctx, existing) {
		m.mu.Lock()
		existing.lastUsed = m.cfg.now()
		m.mu.Unlock()
		return existing, abBin, nil
	}

	// Replace stale, mismatched, or superseded sessions.
	if existing != nil {
		m.destroySessionLocked(key, existing, abBin)
	}

	env := cleanBrowserEnv(m.cfg.getenv)
	abSession := makeABSessionName(key)
	screenshotDir, err := os.MkdirTemp("", "tuka-browser-shots-*")
	if err != nil {
		return nil, "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    "failed to create screenshot directory",
		}
	}
	_ = os.Chmod(screenshotDir, 0o700)

	// Case 0: Prefer the Tuka Browser Bridge MV3 extension relay when connected.
	// It controls the user's live Edge/Chrome directly via chrome.debugger with
	// zero "Allow remote debugging?" confirmation popups.
	if useActiveProfile && m.relay != nil {
		if !m.relay.Connected() && m.relay.EverConnected() {
			waitCtx, waitCancel := context.WithTimeout(ctx, defaultRelayReconnectGrace)
			_ = m.relay.WaitConnected(waitCtx)
			waitCancel()
		}
		if !m.relay.Connected() && wantHeaded && ctx.Err() == nil && browserRequestMatches(reqBrowser, spec.Kind) &&
			(m.relay.EverConnected() || m.cfg.hasBridgeExtension(spec.UserDataDir, spec.ProfileDir, m.relay.ExtensionDir())) {
			m.wakeLiveBrowser(ctx, spec, env)
		}
		if ctx.Err() == nil && m.relay.Connected() {
			probeCtx, probeCancel := context.WithTimeout(ctx, defaultRelayProbeTimeout)
			probeErr := m.relay.PingExtension(probeCtx)
			probeCancel()
			if probeErr != nil {
				m.cfg.Logger.Warn("browser extension unresponsive before connect; waiting briefly for reconnect", "error", probeErr)
				waitCtx, waitCancel := context.WithTimeout(ctx, defaultRelayReconnectGrace)
				_ = m.relay.WaitConnected(waitCtx)
				waitCancel()
			}
		}
		if ctx.Err() == nil && m.relay.Connected() {
			extBrowser := m.relay.BrowserKind()
			if extBrowser == "" {
				extBrowser = spec.Kind
			}
			if browserRequestMatches(reqBrowser, extBrowser) {
				wsURL := m.relay.CDPWebSocketURL()
				extSession := makeExtensionABSessionName(extBrowser, m.relay.Addr())
				abLk := m.abSessionLock(extSession)
				abLk.Lock()
				connErr := m.cfg.connectSession(ctx, abBin, extSession, wsURL, true, env)
				if connErr != nil && m.relay.Connected() {
					// Reset any wedged agent-browser daemon CDP socket and retry once.
					m.cfg.Logger.Warn("extension bridge CDP connect failed; resetting CDP client and retrying once",
						"browser", extBrowser, "error", connErr)
					m.relay.ResetCDPClient("connect_retry")
					connErr = m.cfg.connectSession(ctx, abBin, extSession, wsURL, true, env)
				}
				abLk.Unlock()
				if connErr == nil {
					extSpec := spec
					extSpec.Kind = extBrowser
					sess := &ManagedSession{
						Key:           key,
						ABSession:     extSession,
						Spec:          extSpec,
						Mode:          ModeExtension,
						Headed:        true,
						ScreenshotDir: screenshotDir,
						cdpURL:        wsURL,
						pinTab:        true,
						lastUsed:      m.cfg.now(),
					}
					m.mu.Lock()
					m.sessions[key] = sess
					m.mu.Unlock()
					m.cfg.Logger.Info("browser subagent connected via Tuka Browser Bridge extension",
						"browser", extSpec.Kind, "profile", extSpec.ProfileDir, "session", extSession)
					return sess, abBin, nil
				}
				m.cfg.Logger.Warn("extension bridge CDP connect failed; falling back to direct CDP/staged profile",
					"browser", extBrowser, "error", connErr)
			}
		}
	}

	// Case 1: Always prefer attaching to the user's already-running browser window
	// when DevToolsActivePort is active (e.g. via edge://inspect/#remote-debugging,
	// chrome://inspect/#remote-debugging, or --remote-debugging-port) with tab
	// pinning so we reuse their existing window without disturbing other tabs.
	// Use a deterministic shared agent-browser session name per live browser so
	// multiple conversations and daemon restarts reuse the single approved
	// WebSocket connection instead of triggering repeated approval prompts.
	if useActiveProfile && ctx.Err() == nil {
		if port, wsURL, ok := m.discoverLiveCDP(ctx, spec.UserDataDir); ok {
			liveSession := makeLiveABSessionName(spec.Kind, spec.UserDataDir)
			abLk := m.abSessionLock(liveSession)
			abLk.Lock()
			connErr := m.cfg.connectSession(ctx, abBin, liveSession, wsURL, true, env)
			abLk.Unlock()
			if connErr == nil {
				sess := &ManagedSession{
					Key:           key,
					ABSession:     liveSession,
					Spec:          spec,
					Mode:          ModeAttached,
					Headed:        true,
					ScreenshotDir: screenshotDir,
					cdpPort:       port,
					cdpURL:        wsURL,
					pinTab:        true,
					lastUsed:      m.cfg.now(),
				}
				m.mu.Lock()
				m.sessions[key] = sess
				m.mu.Unlock()
				m.cfg.Logger.Info("browser subagent attached to running browser via CDP",
					"browser", spec.Kind, "profile", spec.ProfileDir, "session", liveSession)
				return sess, abBin, nil
			}
			m.cfg.Logger.Warn("CDP attach to running browser failed; falling back to staged profile",
				"browser", spec.Kind, "error", connErr)
		}
	}

	if err := ctx.Err(); err != nil {
		_ = os.RemoveAll(screenshotDir)
		return nil, "", contextErr(ToolName, err)
	}
	if req.RequireLive {
		_ = os.RemoveAll(screenshotDir)
		detail := fmt.Sprintf("could not attach to running %s; open the browser and connect Tuka Browser Bridge or enable live remote debugging", spec.Kind)
		if extDir := m.relay.ExtensionDir(); extDir != "" {
			extURL := "edge://extensions"
			if spec.Kind == BrowserChrome {
				extURL = "chrome://extensions"
			}
			detail = fmt.Sprintf(
				"could not attach to running %s; install and enable the Tuka Browser Bridge extension from %q via %s (Developer Mode -> Load unpacked), or enable live remote debugging",
				spec.Kind, extDir, extURL,
			)
		}
		return nil, "", &tools.ToolError{
			Code: tools.ErrorUnavailable, Operation: ToolName,
			Detail: detail,
		}
	}

	// Case 2: Stage a lightweight read-only snapshot of the user's browser profile
	// and launch Edge (or fallback Chrome) without --use-mock-keychain so the OS
	// keychain can decrypt real profile cookies while keeping the user's live
	// browser untouched.
	stagedDir, stageErr := stageUserProfile(spec.UserDataDir, spec.ProfileDir, m.cfg.Logger)
	if stageErr != nil {
		_ = os.RemoveAll(screenshotDir)
		return nil, "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    fmt.Sprintf("failed to stage %s profile %q: %v", spec.Kind, spec.ProfileDir, stageErr),
		}
	}

	launched, launchErr := m.cfg.launchBrowser(ctx, spec, stagedDir, wantHeaded, env)
	if launchErr != nil {
		_ = os.RemoveAll(stagedDir)
		_ = os.RemoveAll(screenshotDir)
		return nil, "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    fmt.Sprintf("failed to launch %s: %v", spec.Kind, launchErr),
		}
	}

	if connErr := m.cfg.connectSession(ctx, abBin, abSession, launched.wsURL, false, env); connErr != nil {
		launched.close()
		_ = os.RemoveAll(stagedDir)
		_ = os.RemoveAll(screenshotDir)
		return nil, "", &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "browser_agent",
			Detail:    fmt.Sprintf("agent-browser failed to connect to %s CDP: %v", spec.Kind, connErr),
		}
	}

	sess := &ManagedSession{
		Key:           key,
		ABSession:     abSession,
		Spec:          spec,
		Mode:          ModeStagedProfile,
		Headed:        wantHeaded,
		ScreenshotDir: screenshotDir,
		cdpURL:        launched.wsURL,
		stagedDir:     stagedDir,
		owned:         launched,
		lastUsed:      m.cfg.now(),
	}
	m.mu.Lock()
	m.sessions[key] = sess
	m.mu.Unlock()
	m.cfg.Logger.Info("browser subagent launched browser with staged user profile",
		"browser", spec.Kind, "profile", spec.ProfileDir, "headed", wantHeaded, "session", abSession)
	return sess, abBin, nil
}

func browserRequestMatches(requested, actual string) bool {
	return requested == "" || requested == BrowserAuto || requested == actual
}

func (m *Manager) wakeLiveBrowser(ctx context.Context, spec BrowserSpec, env []string) {
	userDataDir, profileDir := filepath.Clean(spec.UserDataDir), spec.ProfileDir
	if runtime.GOOS == "windows" {
		userDataDir = strings.ToLower(userDataDir)
		profileDir = strings.ToLower(profileDir)
	}
	key := [3]string{spec.Kind, userDataDir, profileDir}
	m.liveLaunchMu.Lock()
	now := m.cfg.now()
	last, attempted := m.liveLaunches[key]
	shouldLaunch := (!attempted || now.Sub(last) >= liveLaunchCooldown) && !m.relay.Connected() && ctx.Err() == nil
	if shouldLaunch {
		m.liveLaunches[key] = now
	}
	m.liveLaunchMu.Unlock()

	waitCtx, cancel := context.WithTimeout(ctx, m.cfg.liveLaunchWaitTimeout)
	defer cancel()
	if shouldLaunch {
		if err := m.cfg.launchLiveBrowser(waitCtx, spec, env); err != nil {
			m.cfg.Logger.Warn("failed to open live browser for Tuka Browser Bridge", "browser", spec.Kind, "profile", spec.ProfileDir, "error", err)
			return
		}
	}

	if !m.relay.WaitConnected(waitCtx) && ctx.Err() == nil {
		m.cfg.Logger.Warn("Tuka Browser Bridge did not connect after requesting live browser", "browser", spec.Kind, "profile", spec.ProfileDir)
	}
}

func (s *ManagedSession) matches(spec BrowserSpec, headed bool) bool {
	if s == nil {
		return false
	}
	if s.Spec.Kind != spec.Kind || s.Spec.ProfileDir != spec.ProfileDir {
		return false
	}
	// If attached to a live browser (via extension bridge or direct CDP), keep
	// reusing unless caller explicitly switches profile.
	if s.Mode == ModeExtension || s.Mode == ModeAttached {
		return true
	}
	return s.Headed == headed
}

func (m *Manager) isSessionHealthy(ctx context.Context, s *ManagedSession) bool {
	if s == nil {
		return false
	}
	if s.Mode == ModeExtension {
		if m.relay == nil || s.cdpURL == "" || s.cdpURL != m.relay.CDPWebSocketURL() {
			return false
		}
		if !m.relay.Connected() {
			if !m.relay.EverConnected() {
				return false
			}
			waitCtx, waitCancel := context.WithTimeout(ctx, defaultRelayReconnectGrace)
			ok := m.relay.WaitConnected(waitCtx)
			waitCancel()
			if !ok {
				return false
			}
		}
		probeCtx, probeCancel := context.WithTimeout(ctx, defaultRelayProbeTimeout)
		err := m.relay.PingExtension(probeCtx)
		probeCancel()
		if err != nil {
			m.cfg.Logger.Warn("browser extension session health probe failed; waiting briefly for reconnect", "error", err)
			waitCtx, waitCancel := context.WithTimeout(ctx, defaultRelayReconnectGrace)
			ok := m.relay.WaitConnected(waitCtx)
			waitCancel()
			if !ok {
				return false
			}
		}
		return true
	}
	if s.Mode == ModeAttached {
		if s.cdpPort == "" || s.cdpURL == "" {
			return false
		}
		// Ensure DevToolsActivePort still points to the same WebSocket endpoint
		// (a restarted browser generates a new /devtools/browser/<uuid> path).
		port, wsPath, ok := readDevToolsActivePort(filepath.Join(s.Spec.UserDataDir, "DevToolsActivePort"))
		if !ok || port != s.cdpPort || fmt.Sprintf("ws://127.0.0.1:%s%s", port, wsPath) != s.cdpURL {
			return false
		}
		probeCtx, cancel := context.WithTimeout(ctx, defaultCDPProbeTimeout)
		defer cancel()
		return m.cfg.probeCDP(probeCtx, s.cdpPort)
	}
	return s.owned.alive()
}

func (s *ManagedSession) isHealthy() bool {
	if s == nil {
		return false
	}
	if s.Mode == ModeExtension || s.Mode == ModeAttached {
		return true
	}
	return s.owned.alive()
}

// CloseSession terminates and cleans up any browser session owned by (userID, parentSessionID).
func (m *Manager) CloseSession(userID, parentSessionID string) {
	if m == nil {
		return
	}
	key := sessionKey(userID, parentSessionID)
	lk := m.sessionLock(key)
	lk.Lock()
	defer lk.Unlock()

	m.mu.Lock()
	sess := m.sessions[key]
	m.mu.Unlock()
	if sess == nil {
		return
	}
	abBin, _ := m.ResolveAgentBrowserBin()
	m.destroySessionLocked(key, sess, abBin)
}

// Close shuts down the idle reaper and terminates all active browser sessions.
func (m *Manager) Close(_ context.Context) {
	if m == nil {
		return
	}
	m.stopOnce.Do(func() {
		close(m.stopCh)
	})
	m.mu.Lock()
	m.closed = true
	keys := make([]string, 0, len(m.sessions))
	for k := range m.sessions {
		keys = append(keys, k)
	}
	m.mu.Unlock()

	abBin, _ := m.ResolveAgentBrowserBin()
	extSessionsToClose := make(map[string]struct{})
	for _, key := range keys {
		lk := m.sessionLock(key)
		lk.Lock()
		m.mu.Lock()
		sess := m.sessions[key]
		m.mu.Unlock()
		if sess != nil {
			if sess.Mode == ModeExtension && sess.ABSession != "" {
				extSessionsToClose[sess.ABSession] = struct{}{}
			}
			m.destroySessionLocked(key, sess, abBin)
		}
		lk.Unlock()
	}
	// On full manager shutdown, close extension-backed agent-browser daemons
	// cleanly before stopping our local relay server.
	if abBin != "" {
		env := cleanBrowserEnv(m.cfg.getenv)
		for abSess := range extSessionsToClose {
			closeCtx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			_ = m.cfg.closeABSession(closeCtx, abBin, abSess, env)
			cancel()
		}
	}
	if m.relay != nil {
		m.relay.Close()
	}
}

func (m *Manager) destroySessionLocked(key string, sess *ManagedSession, abBin string) {
	m.mu.Lock()
	if m.sessions[key] == sess {
		delete(m.sessions, key)
	}
	m.mu.Unlock()

	// Do not tear down the shared agent-browser daemon for live browser modes
	// (ModeAttached / ModeExtension): closing it drops the shared CDP WebSocket
	// (and for ModeAttached forces a new Chromium/Edge M144+ "Allow remote
	// debugging?" dialog on the next call).
	if sess.Mode != ModeAttached && sess.Mode != ModeExtension && abBin != "" && sess.ABSession != "" {
		closeCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		_ = m.cfg.closeABSession(closeCtx, abBin, sess.ABSession, cleanBrowserEnv(m.cfg.getenv))
		cancel()
	}
	if sess.owned != nil {
		sess.owned.close()
	}
	if sess.stagedDir != "" {
		_ = os.RemoveAll(sess.stagedDir)
	}
	if sess.ScreenshotDir != "" {
		_ = os.RemoveAll(sess.ScreenshotDir)
	}
}

func (m *Manager) reapLoop() {
	interval := m.cfg.IdleTimeout / 4
	if interval < 30*time.Second {
		interval = 30 * time.Second
	}
	if interval > 5*time.Minute {
		interval = 5 * time.Minute
	}
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	for {
		select {
		case <-m.stopCh:
			return
		case <-ticker.C:
			m.reapIdle()
		}
	}
}

func (m *Manager) reapIdle() {
	now := m.cfg.now()
	m.mu.Lock()
	var expired []string
	for key, sess := range m.sessions {
		if now.Sub(sess.lastUsed) >= m.cfg.IdleTimeout || !sess.isHealthy() {
			expired = append(expired, key)
		}
	}
	m.mu.Unlock()

	if len(expired) == 0 {
		return
	}
	abBin, _ := m.ResolveAgentBrowserBin()
	for _, key := range expired {
		lk := m.sessionLock(key)
		lk.Lock()
		m.mu.Lock()
		sess := m.sessions[key]
		m.mu.Unlock()
		if sess != nil && (m.cfg.now().Sub(sess.lastUsed) >= m.cfg.IdleTimeout || !sess.isHealthy()) {
			m.destroySessionLocked(key, sess, abBin)
		}
		lk.Unlock()
	}
}

func (m *Manager) discoverLiveCDP(ctx context.Context, userDataDir string) (string, string, bool) {
	if strings.TrimSpace(userDataDir) == "" {
		return "", "", false
	}
	port, wsPath, ok := readDevToolsActivePort(filepath.Join(userDataDir, "DevToolsActivePort"))
	if !ok {
		return "", "", false
	}
	probeCtx, cancel := context.WithTimeout(ctx, defaultCDPProbeTimeout)
	defer cancel()
	if !m.cfg.probeCDP(probeCtx, port) {
		return "", "", false
	}
	return port, fmt.Sprintf("ws://127.0.0.1:%s%s", port, wsPath), true
}

func readDevToolsActivePort(path string) (port string, wsPath string, ok bool) {
	raw, err := os.ReadFile(path)
	if err != nil {
		return "", "", false
	}
	lines := strings.Split(strings.TrimSpace(string(raw)), "\n")
	if len(lines) < 2 {
		return "", "", false
	}
	port = strings.TrimSpace(lines[0])
	wsPath = strings.TrimSpace(lines[1])
	if _, err := strconv.Atoi(port); err != nil || !strings.HasPrefix(wsPath, "/") {
		return "", "", false
	}
	return port, wsPath, true
}

// defaultProbeCDP checks whether the local CDP port from DevToolsActivePort is
// accepting connections. Using TCP dial instead of HTTP /json/version is
// required for Chromium M144+ (including Edge/Chrome 144+) where enabling
// remote debugging via edge://inspect/#remote-debugging serves WebSocket-only
// CDP endpoints and returns 404 for /json/version.
func defaultProbeCDP(ctx context.Context, port string) bool {
	dialer := &net.Dialer{Timeout: defaultCDPProbeTimeout}
	conn, err := dialer.DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", port))
	if err != nil {
		return false
	}
	_ = conn.Close()
	return true
}

func buildStagedBrowserArgs(spec BrowserSpec, stagedDir string, headed bool) []string {
	args := []string{
		"--remote-debugging-port=0",
		"--user-data-dir=" + stagedDir,
		"--profile-directory=" + spec.ProfileDir,
		"--no-first-run",
		"--no-default-browser-check",
		"--disable-background-networking",
		"--disable-backgrounding-occluded-windows",
		"--disable-component-update",
		"--disable-default-apps",
		"--disable-extensions",
		"--disable-hang-monitor",
		"--disable-popup-blocking",
		"--disable-prompt-on-repost",
		"--disable-sync",
		"--disable-features=Translate",
		"--metrics-recording-only",
		"--window-size=1280,800",
	}
	if !headed {
		args = append(args, "--headless=new")
	}
	return append(args, "about:blank")
}

func defaultLaunchBrowser(ctx context.Context, spec BrowserSpec, stagedDir string, headed bool, env []string) (*launchedBrowser, error) {
	cmd := exec.Command(spec.ExecutablePath, buildStagedBrowserArgs(spec, stagedDir, headed)...)
	cmd.Env = env
	var stderrBuf boundedBuffer
	stderrBuf.limit = 8 << 10
	cmd.Stderr = &stderrBuf
	cmd.Stdout = io.Discard
	configureBrowserProcess(cmd, headed)

	if err := cmd.Start(); err != nil {
		return nil, err
	}
	done := make(chan struct{})
	var waitErr error
	go func() {
		waitErr = cmd.Wait()
		close(done)
	}()

	launched := &launchedBrowser{cmd: cmd, done: done}
	portFile := filepath.Join(stagedDir, "DevToolsActivePort")
	deadline := time.NewTimer(defaultLaunchWaitTimeout)
	defer deadline.Stop()
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()

	for {
		if port, wsPath, ok := readDevToolsActivePort(portFile); ok {
			launched.wsURL = fmt.Sprintf("ws://127.0.0.1:%s%s", port, wsPath)
			return launched, nil
		}
		select {
		case <-ctx.Done():
			launched.close()
			return nil, ctx.Err()
		case <-done:
			detail := strings.TrimSpace(stderrBuf.String())
			if detail != "" {
				return nil, fmt.Errorf("browser exited early (%v): %s", waitErr, detail)
			}
			return nil, fmt.Errorf("browser exited early without writing DevToolsActivePort (%v)", waitErr)
		case <-deadline.C:
			launched.close()
			detail := strings.TrimSpace(stderrBuf.String())
			if detail != "" {
				return nil, fmt.Errorf("timed out waiting for DevToolsActivePort: %s", detail)
			}
			return nil, errors.New("timed out waiting for DevToolsActivePort")
		case <-ticker.C:
		}
	}
}

func defaultConnectSession(ctx context.Context, abBin, abSession, wsURL string, pinTab bool, env []string) error {
	runConnect := func(withPinTab bool) (cliExecResult, error) {
		args := []string{"--session", abSession}
		timeout := 20 * time.Second
		if withPinTab {
			args = append(args, "--pin-tab")
			// Allow extra time when Chromium M144+ displays a user approval prompt
			// ("Allow remote debugging?") in the existing browser window.
			timeout = 60 * time.Second
		}
		args = append(args, "connect", wsURL)
		connectCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		return defaultRunCLICommand(connectCtx, abBin, args, "", env)
	}
	res, err := runConnect(pinTab)
	if err != nil {
		return err
	}
	if res.ExitCode != 0 && pinTab {
		combined := strings.ToLower(res.Stderr + "\n" + res.Stdout)
		if strings.Contains(combined, "--pin-tab") && (strings.Contains(combined, "unknown") || strings.Contains(combined, "unexpected")) {
			res, err = runConnect(false)
			if err != nil {
				return err
			}
		}
	}
	if res.ExitCode != 0 {
		msg := strings.TrimSpace(res.Stderr)
		if msg == "" {
			msg = strings.TrimSpace(res.Stdout)
		}
		return fmt.Errorf("exit %d: %s", res.ExitCode, msg)
	}
	return nil
}

func defaultCloseABSession(ctx context.Context, abBin, abSession string, env []string) error {
	result, err := defaultRunCLICommand(ctx, abBin, []string{"--session", abSession, "close"}, "", env)
	if err != nil {
		return err
	}
	if result.TimedOut || result.ExitCode != 0 {
		return fmt.Errorf("agent-browser close did not confirm shutdown (exit=%d, timed_out=%v)", result.ExitCode, result.TimedOut)
	}
	return nil
}

// stageUserProfile copies essential authentication and preference state from a
// real Edge/Chrome user data directory into an isolated temporary directory so
// the automated browser can reuse login sessions without locking or mutating
// the user's running browser.
func stageUserProfile(srcUserDataDir, profileDir string, logger *slog.Logger) (string, error) {
	stagedDir, err := os.MkdirTemp("", "tuka-browser-profile-*")
	if err != nil {
		return "", err
	}
	if err := os.Chmod(stagedDir, 0o700); err != nil {
		_ = os.RemoveAll(stagedDir)
		return "", err
	}
	dstProfileDir := filepath.Join(stagedDir, profileDir)
	if err := os.MkdirAll(dstProfileDir, 0o700); err != nil {
		_ = os.RemoveAll(stagedDir)
		return "", err
	}

	if strings.TrimSpace(srcUserDataDir) == "" {
		return stagedDir, nil
	}
	srcProfileDir := filepath.Join(srcUserDataDir, profileDir)
	if info, statErr := os.Stat(srcProfileDir); statErr != nil || !info.IsDir() {
		return stagedDir, nil
	}

	budget := int64(maxStagedProfileBytes)

	// Copy root Local State (needed for profile metadata & encryption keys).
	copyOptionalFile(filepath.Join(srcUserDataDir, "Local State"), filepath.Join(stagedDir, "Local State"), &budget, logger)

	essentialFiles := []string{
		"Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm",
		"Preferences", "Secure Preferences",
		"Web Data", "Web Data-journal", "Web Data-wal", "Web Data-shm",
		"Login Data", "Login Data-journal", "Login Data-wal", "Login Data-shm",
		"Extension Cookies", "Extension Cookies-journal", "Extension Cookies-wal", "Extension Cookies-shm",
		"DIPS", "DIPS-journal", "DIPS-wal", "DIPS-shm",
		"Trust Tokens", "Trust Tokens-journal", "Trust Tokens-wal", "Trust Tokens-shm",
		"SharedStorage", "SharedStorage-wal", "SharedStorage-shm",
		"Bookmarks",
		"TransportSecurity",
		"Affiliation Database", "Affiliation Database-journal",
	}
	for _, name := range essentialFiles {
		copyOptionalFile(filepath.Join(srcProfileDir, name), filepath.Join(dstProfileDir, name), &budget, logger)
	}

	essentialDirs := []string{
		"Network",
		"Local Storage",
		"Session Storage",
		"Storage",
		"Sync Extension Settings",
	}
	for _, dir := range essentialDirs {
		copyOptionalDir(filepath.Join(srcProfileDir, dir), filepath.Join(dstProfileDir, dir), &budget, logger)
	}

	return stagedDir, nil
}

func shouldSkipProfileEntry(name string) bool {
	lower := strings.ToLower(name)
	switch lower {
	case "lock", "singletonlock", "singletoncookie", "singletonsocket",
		"cache", "code cache", "gpucache", "grshadercache", "shadercache",
		"dawngraphitecache", "dawnwebgpucache", "graphitedawncache",
		"service worker", "crashpad", "browsermetrics":
		return true
	}
	return strings.HasSuffix(lower, ".lock") || strings.HasSuffix(lower, ".tmp") || strings.HasPrefix(lower, "singleton")
}

func copyOptionalFile(src, dst string, budget *int64, logger *slog.Logger) {
	if *budget <= 0 {
		return
	}
	info, err := os.Lstat(src)
	if err != nil || !info.Mode().IsRegular() {
		return
	}
	if info.Size() > maxStagedSingleFileBytes || info.Size() > *budget {
		return
	}
	in, err := os.Open(src)
	if err != nil {
		if logger != nil {
			logger.Debug("skipping unreadable browser profile file", "path", src, "error", err)
		}
		return
	}
	defer func() { _ = in.Close() }()

	if err := os.MkdirAll(filepath.Dir(dst), 0o700); err != nil {
		return
	}
	out, err := os.OpenFile(dst, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
	if err != nil {
		return
	}
	n, copyErr := io.Copy(out, io.LimitReader(in, *budget))
	closeErr := out.Close()
	if copyErr != nil || closeErr != nil {
		_ = os.Remove(dst)
		return
	}
	*budget -= n
}

func copyOptionalDir(src, dst string, budget *int64, logger *slog.Logger) {
	if *budget <= 0 {
		return
	}
	info, err := os.Stat(src)
	if err != nil || !info.IsDir() {
		return
	}
	_ = filepath.WalkDir(src, func(path string, d os.DirEntry, walkErr error) error {
		if walkErr != nil {
			return nil
		}
		if *budget <= 0 {
			return filepath.SkipAll
		}
		rel, err := filepath.Rel(src, path)
		if err != nil {
			return nil
		}
		if rel == "." {
			return os.MkdirAll(dst, 0o700)
		}
		if shouldSkipProfileEntry(d.Name()) {
			if d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		target := filepath.Join(dst, rel)
		if d.IsDir() {
			return os.MkdirAll(target, 0o700)
		}
		if d.Type().IsRegular() {
			copyOptionalFile(path, target, budget, logger)
		}
		return nil
	})
}

// cleanBrowserEnv builds a minimal local environment for browser and
// agent-browser child processes without leaking LLM API keys or daemon tokens.
func cleanBrowserEnv(getenv func(string) string) []string {
	if getenv == nil {
		getenv = os.Getenv
	}
	allow := []string{
		"HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "TMPDIR",
		"DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
		"DBUS_SESSION_BUS_ADDRESS",
		"LOCALAPPDATA", "APPDATA", "USERPROFILE", "SYSTEMROOT", "WINDIR", "SystemDrive", "COMSPEC", "PATHEXT", "TEMP", "TMP",
		"ProgramFiles", "ProgramFiles(x86)",
	}
	env := make([]string, 0, len(allow)+12)
	for _, name := range allow {
		if v := getenv(name); v != "" {
			env = append(env, name+"="+v)
		}
	}
	for _, pair := range [][2]string{
		{"HTTP_PROXY", "http_proxy"},
		{"HTTPS_PROXY", "https_proxy"},
		{"ALL_PROXY", "all_proxy"},
	} {
		upper := getenv(pair[0])
		lower := getenv(pair[1])
		if runtime.GOOS == "windows" {
			if lower != "" {
				env = append(env, pair[1]+"="+lower)
			} else if upper != "" {
				env = append(env, pair[1]+"="+upper)
			}
			continue
		}
		if upper != "" {
			env = append(env, pair[0]+"="+upper)
		} else if lower != "" {
			env = append(env, pair[0]+"="+lower)
		}
		if lower != "" {
			env = append(env, pair[1]+"="+lower)
		} else if upper != "" {
			env = append(env, pair[1]+"="+upper)
		}
	}
	noProxy := ensureLoopbackNoProxy(firstNonEmptyEnv(getenv("NO_PROXY"), getenv("no_proxy")))
	if runtime.GOOS == "windows" {
		env = append(env, "no_proxy="+noProxy)
	} else {
		env = append(env, "NO_PROXY="+noProxy, "no_proxy="+noProxy)
	}
	env = append(env,
		"AGENT_BROWSER_CONTENT_BOUNDARIES=1",
		"AGENT_BROWSER_MAX_OUTPUT=32768",
	)
	return env
}

func firstNonEmptyEnv(values ...string) string {
	for _, v := range values {
		if strings.TrimSpace(v) != "" {
			return strings.TrimSpace(v)
		}
	}
	return ""
}

// ensureLoopbackNoProxy guarantees loopback hosts bypass local HTTP proxies so
// localhost CDP WebSocket and local dev-server traffic are never intercepted.
func ensureLoopbackNoProxy(existing string) string {
	var parts []string
	seen := make(map[string]struct{})
	add := func(entry string) {
		trimmed := strings.TrimSpace(entry)
		if trimmed == "" {
			return
		}
		key := strings.ToLower(trimmed)
		if _, ok := seen[key]; ok {
			return
		}
		seen[key] = struct{}{}
		parts = append(parts, trimmed)
	}
	for _, item := range strings.Split(existing, ",") {
		add(item)
	}
	for _, host := range []string{"127.0.0.1", "localhost", "::1"} {
		add(host)
	}
	return strings.Join(parts, ",")
}

type boundedBuffer struct {
	mu        sync.Mutex
	buf       bytes.Buffer
	limit     int
	truncated bool
}

func (b *boundedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.limit <= 0 {
		return b.buf.Write(p)
	}
	remaining := b.limit - b.buf.Len()
	if remaining <= 0 {
		b.truncated = true
		return len(p), nil
	}
	if len(p) > remaining {
		_, _ = b.buf.Write(p[:remaining])
		b.truncated = true
		return len(p), nil
	}
	return b.buf.Write(p)
}

func (b *boundedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func (b *boundedBuffer) Truncated() bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.truncated
}
