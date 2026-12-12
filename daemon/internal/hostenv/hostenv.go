package hostenv

import (
	"bytes"
	"context"
	"io"
	"log/slog"
	"os"
	"strings"
	"sync"
)

// PrintEnvArg is an internal hidden flag handled early in tukad main so a
// login shell probe can dump its exact NUL-separated environment without
// relying on platform-specific `/usr/bin/env -0` support.
const PrintEnvArg = "--print-host-env"

const (
	envStartMarker = "__TUKA_HOSTENV_START__\x00"
	envEndMarker   = "__TUKA_HOSTENV_END__\x00"
	probeGuardEnv  = "TUKA_HOSTENV_PROBE"
)

var (
	stateMu       sync.RWMutex
	started       bool
	readyCh       chan struct{}
	windowsLiveMu sync.Mutex
)

// HandlePrintEnv handles `tukad --print-host-env` and writes the framed
// NUL-separated process environment to stdout.
func HandlePrintEnv(args []string) bool {
	if len(args) != 2 || args[1] != PrintEnvArg {
		return false
	}
	_ = WriteFramedEnv(os.Stdout, os.Environ())
	return true
}

// WriteFramedEnv writes a NUL-separated environment dump surrounded by start
// and end markers so noisy shell startup output cannot corrupt parsing.
func WriteFramedEnv(w io.Writer, environ []string) error {
	var buf bytes.Buffer
	buf.WriteString(envStartMarker)
	for _, entry := range environ {
		buf.WriteString(entry)
		buf.WriteByte(0)
	}
	buf.WriteString(envEndMarker)
	_, err := w.Write(buf.Bytes())
	return err
}

// ParseFramedEnv extracts KEY=VALUE pairs from framed output produced by
// WriteFramedEnv.
func ParseFramedEnv(data []byte) (map[string]string, bool) {
	start := bytes.Index(data, []byte(envStartMarker))
	if start < 0 {
		return nil, false
	}
	rest := data[start+len(envStartMarker):]
	end := bytes.Index(rest, []byte(envEndMarker))
	if end < 0 {
		return nil, false
	}
	payload := rest[:end]
	result := make(map[string]string)
	for _, raw := range bytes.Split(payload, []byte{0}) {
		if len(raw) == 0 {
			continue
		}
		eq := bytes.IndexByte(raw, '=')
		if eq <= 0 {
			continue
		}
		key := string(raw[:eq])
		val := string(raw[eq+1:])
		result[key] = val
	}
	return result, true
}

// IsSensitiveKey reports whether key belongs to Tuka's own daemon, telemetry,
// Feishu, or LLM provider credentials and must never be exposed to local shell
// tools or imported from a login shell into tukad.
func IsSensitiveKey(key string) bool {
	upper := strings.ToUpper(strings.TrimSpace(key))
	if upper == "" {
		return true
	}
	if strings.HasPrefix(upper, "TUKA_") {
		return true
	}
	if strings.HasPrefix(upper, "AGENT_BROWSER_") {
		switch upper {
		case "AGENT_BROWSER_CONTENT_BOUNDARIES",
			"AGENT_BROWSER_EXECUTABLE_PATH",
			"AGENT_BROWSER_MAX_OUTPUT":
			return false
		default:
			return true
		}
	}
	switch upper {
	case "DEEPSEEK_API_KEY",
		"OPENAI_API_KEY",
		"GROK_API_KEY",
		"GEMINI_API_KEY",
		"VERTEX_API_KEY",
		"GOOGLE_API_KEY",
		"GOOGLE_APPLICATION_CREDENTIALS",
		"ANTHROPIC_API_KEY",
		"WEB_SEARCH_API_KEY",
		"FEISHU_APP_SECRET",
		"OBSERVABILITY_OPENTELEMETRY_APMPLUS_API_KEY":
		return true
	default:
		return false
	}
}

// IsTransientShellKey reports whether key is tied to the temporary probe shell
// process itself and should not be copied into tukad's environment.
func IsTransientShellKey(key string) bool {
	switch strings.ToUpper(strings.TrimSpace(key)) {
	case "_", "SHLVL", "PWD", "OLDPWD", "PS1", "PS2", "PROMPT", "RPROMPT", probeGuardEnv:
		return true
	default:
		return false
	}
}

// Start begins host developer environment hydration for local (non-headless)
// tukad runs. It is safe to call once at startup.
func Start(ctx context.Context, logger *slog.Logger) {
	InstallDefaultHTTPProxy()
	EnableSystemProxyFallback()
	startPlatform(ctx, logger)
}

// Wait blocks until any in-flight startup hydration completes or ctx ends.
// If Start was never called (e.g. in unit tests or headless mode), Wait
// returns immediately.
func Wait(ctx context.Context) {
	stateMu.RLock()
	ch := readyCh
	stateMu.RUnlock()
	if ch == nil {
		return
	}
	select {
	case <-ch:
	case <-ctx.Done():
	}
}

// LocalEnviron returns the hydrated local environment entries for a local
// developer shell command. On Unix this waits for any in-flight startup
// login-shell capture; on Windows it also performs a fast, TTL-cached Registry
// refresh when Start was enabled so tools installed while Tuka runs in the
// system tray are immediately visible.
func LocalEnviron(ctx context.Context) []string {
	Wait(ctx)
	return localEnvironPlatform(ctx)
}

// MergePath merges the current process PATH with a preferred host PATH (login
// shell PATH on Unix or Registry Machine+User PATH on Windows) and optional
// fallback directories.
//
// Any directory present in currentPath that is NOT in preferredPath (such as a
// developer virtualenv or custom directory prepended in a launching terminal)
// is kept at the front, followed by preferredPath in its exact user-configured
// order (so Homebrew / node@24 / user tools stay ahead of /usr/bin), followed
// by any missing fallbackDirs. Entries are deduplicated case-insensitively on
// Windows and case-sensitively on Unix.
func MergePath(goos, currentPath, preferredPath string, fallbackDirs []string) string {
	sep := ":"
	caseInsensitive := false
	if goos == "windows" {
		sep = ";"
		caseInsensitive = true
	}

	split := func(raw string) []string {
		if strings.TrimSpace(raw) == "" {
			return nil
		}
		parts := strings.Split(raw, sep)
		out := make([]string, 0, len(parts))
		for _, p := range parts {
			p = strings.TrimSpace(p)
			if p == "" {
				continue
			}
			out = append(out, p)
		}
		return out
	}

	normalizeKey := func(entry string) string {
		cleaned := entry
		if caseInsensitive {
			cleaned = strings.ReplaceAll(cleaned, "/", `\`)
			for len(cleaned) > 3 && strings.HasSuffix(cleaned, `\`) {
				cleaned = strings.TrimSuffix(cleaned, `\`)
			}
			return strings.ToLower(cleaned)
		}
		for len(cleaned) > 1 && strings.HasSuffix(cleaned, "/") {
			cleaned = strings.TrimSuffix(cleaned, "/")
		}
		return cleaned
	}

	currentEntries := split(currentPath)
	preferredEntries := split(preferredPath)

	preferredSet := make(map[string]struct{}, len(preferredEntries))
	for _, entry := range preferredEntries {
		preferredSet[normalizeKey(entry)] = struct{}{}
	}

	seen := make(map[string]struct{}, len(currentEntries)+len(preferredEntries)+len(fallbackDirs))
	merged := make([]string, 0, len(currentEntries)+len(preferredEntries)+len(fallbackDirs))
	appendUnique := func(entry string) {
		entry = strings.TrimSpace(entry)
		if entry == "" {
			return
		}
		key := normalizeKey(entry)
		if _, exists := seen[key]; exists {
			return
		}
		seen[key] = struct{}{}
		merged = append(merged, entry)
	}

	// Preserve extra entries from currentPath (e.g. activated venv or terminal
	// override) ahead of preferredPath, while letting entries that also appear
	// in preferredPath follow preferredPath's priority order.
	for _, entry := range currentEntries {
		if len(preferredSet) > 0 {
			if _, inPreferred := preferredSet[normalizeKey(entry)]; inPreferred {
				continue
			}
		}
		appendUnique(entry)
	}
	for _, entry := range preferredEntries {
		appendUnique(entry)
	}
	for _, entry := range fallbackDirs {
		appendUnique(entry)
	}
	return strings.Join(merged, sep)
}

// ExpandWindowsVars expands %VAR% references in value using case-insensitive
// lookups against lookup, running up to 3 passes for transitive references
// (e.g. GOPATH=%USERPROFILE%\go followed by Path=%GOPATH%\bin). Unresolved
// references are preserved verbatim, matching Win32 ExpandEnvironmentStringsW.
func ExpandWindowsVars(value string, lookup func(string) (string, bool)) string {
	if !strings.Contains(value, "%") || lookup == nil {
		return value
	}
	current := value
	for pass := 0; pass < 3; pass++ {
		expanded, changed := expandWindowsVarsOnce(current, lookup)
		current = expanded
		if !changed || !strings.Contains(current, "%") {
			break
		}
	}
	return current
}

func expandWindowsVarsOnce(value string, lookup func(string) (string, bool)) (string, bool) {
	var b strings.Builder
	b.Grow(len(value))
	changed := false
	i := 0
	for i < len(value) {
		if value[i] != '%' {
			b.WriteByte(value[i])
			i++
			continue
		}
		end := strings.IndexByte(value[i+1:], '%')
		if end < 0 {
			b.WriteString(value[i:])
			break
		}
		name := value[i+1 : i+1+end]
		if name == "" {
			b.WriteString("%%")
			i += 2
			continue
		}
		if replacement, ok := lookup(name); ok {
			b.WriteString(replacement)
			changed = true
		} else {
			b.WriteString(value[i : i+1+end+1])
		}
		i += end + 2
	}
	return b.String(), changed
}

// MergeWindowsRegistryEnv combines current process environment entries with
// Windows Machine and User Registry environment maps.
//
// Semantics match Windows Explorer / Userenv:
//   - Key comparison is case-insensitive.
//   - For PATH: Registry Machine PATH + ";" + User PATH is expanded and merged
//     with process PATH via MergePath.
//   - For non-PATH variables: User Registry overrides Machine Registry;
//     %VAR% references are expanded across process + Machine + User values;
//     existing non-empty process variables are preserved unless previousReg
//     shows the Registry value itself changed since the last snapshot.
//   - Sensitive Tuka/provider variables from Registry are skipped.
//
// It returns the merged environ slice, the map of newly applied/updated keys,
// and the resolved non-PATH Registry snapshot (keyed by uppercase name) to pass
// as previousReg on subsequent refreshes.
func MergeWindowsRegistryEnv(
	processEnv []string,
	machineVars map[string]string,
	userVars map[string]string,
	previousReg map[string]string,
) ([]string, map[string]string, map[string]string) {
	type envEntry struct {
		key string
		val string
	}

	order := make([]string, 0, len(processEnv)+len(machineVars)+len(userVars))
	entries := make(map[string]envEntry, len(processEnv)+len(machineVars)+len(userVars))
	setEntry := func(key, val string) {
		upper := strings.ToUpper(key)
		if _, exists := entries[upper]; !exists {
			order = append(order, upper)
		}
		entries[upper] = envEntry{key: key, val: val}
	}

	for _, raw := range processEnv {
		eq := strings.IndexByte(raw, '=')
		if eq <= 0 {
			continue
		}
		setEntry(raw[:eq], raw[eq+1:])
	}

	// Build raw non-PATH Registry layer (User overrides Machine).
	regNonPath := make(map[string]envEntry, len(machineVars)+len(userVars))
	var machinePathRaw, userPathRaw string
	for k, v := range machineVars {
		if strings.TrimSpace(k) == "" || IsSensitiveKey(k) || IsTransientShellKey(k) {
			continue
		}
		if strings.EqualFold(k, "PATH") {
			machinePathRaw = v
			continue
		}
		regNonPath[strings.ToUpper(k)] = envEntry{key: k, val: v}
	}
	for k, v := range userVars {
		if strings.TrimSpace(k) == "" || IsSensitiveKey(k) || IsTransientShellKey(k) {
			continue
		}
		if strings.EqualFold(k, "PATH") {
			userPathRaw = v
			continue
		}
		regNonPath[strings.ToUpper(k)] = envEntry{key: k, val: v}
	}

	// Lookup table for %VAR% expansion: process env overlaid with non-PATH Registry values.
	expandLookup := func(name string) (string, bool) {
		upper := strings.ToUpper(name)
		if reg, ok := regNonPath[upper]; ok {
			return reg.val, true
		}
		if cur, ok := entries[upper]; ok {
			return cur.val, true
		}
		return "", false
	}

	// Resolve non-PATH Registry values first so PATH can reference them (e.g. %GOPATH%\bin).
	resolvedReg := make(map[string]envEntry, len(regNonPath))
	resolvedSnapshot := make(map[string]string, len(regNonPath))
	for upper, e := range regNonPath {
		expanded := ExpandWindowsVars(e.val, expandLookup)
		resolvedReg[upper] = envEntry{key: e.key, val: expanded}
		resolvedSnapshot[upper] = expanded
	}
	// Update lookup to prefer already-expanded non-PATH Registry values.
	expandedLookup := func(name string) (string, bool) {
		upper := strings.ToUpper(name)
		if reg, ok := resolvedReg[upper]; ok {
			return reg.val, true
		}
		if cur, ok := entries[upper]; ok {
			return cur.val, true
		}
		return "", false
	}

	applied := make(map[string]string)
	for upper, e := range resolvedReg {
		existing, exists := entries[upper]
		changedInRegistry := false
		if previousReg != nil {
			prevVal, hadPrev := previousReg[upper]
			changedInRegistry = !hadPrev || prevVal != e.val
		}
		if !exists || strings.TrimSpace(existing.val) == "" || changedInRegistry {
			keyName := e.key
			if exists {
				keyName = existing.key
			}
			setEntry(keyName, e.val)
			applied[keyName] = e.val
		}
	}

	// Combine Machine PATH + ";" + User PATH, expand %VAR%, and merge with process PATH.
	var regPathParts []string
	if strings.TrimSpace(machinePathRaw) != "" {
		regPathParts = append(regPathParts, ExpandWindowsVars(machinePathRaw, expandedLookup))
	}
	if strings.TrimSpace(userPathRaw) != "" {
		regPathParts = append(regPathParts, ExpandWindowsVars(userPathRaw, expandedLookup))
	}
	if len(regPathParts) > 0 {
		regPath := strings.Join(regPathParts, ";")
		currentPath := ""
		pathKey := "PATH"
		if existing, ok := entries["PATH"]; ok {
			currentPath = existing.val
			pathKey = existing.key
		}
		mergedPath := MergePath("windows", currentPath, regPath, nil)
		setEntry(pathKey, mergedPath)
		applied[pathKey] = mergedPath
	}

	result := make([]string, 0, len(order))
	for _, upper := range order {
		e := entries[upper]
		result = append(result, e.key+"="+e.val)
	}
	return result, applied, resolvedSnapshot
}
