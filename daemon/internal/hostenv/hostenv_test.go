package hostenv

import (
	"bytes"
	"strings"
	"testing"
)

func TestWriteAndParseFramedEnvIgnoresNoiseAndPreservesMultiline(t *testing.T) {
	var buf bytes.Buffer
	buf.WriteString("Welcome to zsh! Oh-My-Zsh update available\n\x1b[32mbanner\x1b[0m\n")
	if err := WriteFramedEnv(&buf, []string{
		"PATH=/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin",
		"MULTILINE=line1\nline2",
		"EMPTY=",
		"MALFORMED_WITHOUT_EQ",
	}); err != nil {
		t.Fatalf("WriteFramedEnv: %v", err)
	}
	buf.WriteString("trailing shell logout text\n")

	parsed, ok := ParseFramedEnv(buf.Bytes())
	if !ok {
		t.Fatal("ParseFramedEnv returned ok=false")
	}
	if got := parsed["PATH"]; got != "/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin" {
		t.Fatalf("PATH = %q", got)
	}
	if got := parsed["MULTILINE"]; got != "line1\nline2" {
		t.Fatalf("MULTILINE = %q", got)
	}
	if val, exists := parsed["EMPTY"]; !exists || val != "" {
		t.Fatalf("EMPTY = (%q, %v)", val, exists)
	}
	if _, exists := parsed["MALFORMED_WITHOUT_EQ"]; exists {
		t.Fatal("malformed entry should be ignored")
	}
}

func TestIsSensitiveKey(t *testing.T) {
	sensitive := []string{
		"TUKA_DAEMON_TOKEN",
		"tuka_data_dir",
		"DEEPSEEK_API_KEY",
		"openai_api_key",
		"OPENCODE_API_KEY",
		"GROK_API_KEY",
		"GEMINI_API_KEY",
		"VERTEX_API_KEY",
		"GOOGLE_API_KEY",
		"GOOGLE_APPLICATION_CREDENTIALS",
		"ANTHROPIC_API_KEY",
		"WEB_SEARCH_API_KEY",
		"FEISHU_APP_SECRET",
		"OBSERVABILITY_OPENTELEMETRY_APMPLUS_API_KEY",
		"AGENT_BROWSER_API_KEY",
	}
	for _, k := range sensitive {
		if !IsSensitiveKey(k) {
			t.Fatalf("IsSensitiveKey(%q) = false, want true", k)
		}
	}

	allowed := []string{
		"PATH",
		"HOME",
		"USERPROFILE",
		"JAVA_HOME",
		"NVM_SYMLINK",
		"ProgramData",
		"HTTP_PROXY",
		"AGENT_BROWSER_CONTENT_BOUNDARIES",
		"AGENT_BROWSER_EXECUTABLE_PATH",
		"AGENT_BROWSER_MAX_OUTPUT",
	}
	for _, k := range allowed {
		if IsSensitiveKey(k) {
			t.Fatalf("IsSensitiveKey(%q) = true, want false", k)
		}
	}
}

func TestMergePathUnixPreservesHomebrewPriorityAndTerminalOverrides(t *testing.T) {
	t.Run("macOS Finder minimal PATH adopts login shell order", func(t *testing.T) {
		got := MergePath(
			"darwin",
			"/usr/bin:/bin:/usr/sbin:/sbin",
			"/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/Users/dev/.local/bin",
			[]string{"/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"},
		)
		want := "/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/Users/dev/.local/bin:/usr/local/sbin"
		if got != want {
			t.Fatalf("MergePath = %q, want %q", got, want)
		}
	})

	t.Run("terminal virtualenv prepended ahead of login shell PATH", func(t *testing.T) {
		got := MergePath(
			"darwin",
			"/proj/.venv/bin:/opt/homebrew/bin:/usr/bin:/bin",
			"/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin",
			nil,
		)
		want := "/proj/.venv/bin:/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
		if got != want {
			t.Fatalf("MergePath = %q, want %q", got, want)
		}
	})
}

func TestMergePathWindowsCaseInsensitiveDedupAndTrailingSlashes(t *testing.T) {
	got := MergePath(
		"windows",
		`C:\proj\.venv\Scripts;C:\Windows\system32\;c:\program files\nodejs`,
		`C:\Windows\System32;C:\Program Files\nodejs\;C:\Users\dev\AppData\Roaming\npm`,
		nil,
	)
	want := `C:\proj\.venv\Scripts;C:\Windows\System32;C:\Program Files\nodejs\;C:\Users\dev\AppData\Roaming\npm`
	if got != want {
		t.Fatalf("MergePath(windows) = %q, want %q", got, want)
	}
}

func TestExpandWindowsVarsTransitiveAndCaseInsensitive(t *testing.T) {
	vars := map[string]string{
		"USERPROFILE": `C:\Users\alice`,
		"GOPATH":      `%userprofile%\go`,
		"APPDATA":     `%USERPROFILE%\AppData\Roaming`,
	}
	lookup := func(k string) (string, bool) {
		v, ok := vars[strings.ToUpper(k)]
		return v, ok
	}

	got := ExpandWindowsVars(`%GOPATH%\bin;%APPDATA%\npm;%UNKNOWN_VAR%\bin`, lookup)
	want := `C:\Users\alice\go\bin;C:\Users\alice\AppData\Roaming\npm;%UNKNOWN_VAR%\bin`
	if got != want {
		t.Fatalf("ExpandWindowsVars = %q, want %q", got, want)
	}
}

func TestMergeWindowsRegistryEnvCombinesMachineUserAndTracksLiveUpdates(t *testing.T) {
	processEnv := []string{
		`USERPROFILE=C:\Users\alice`,
		`APPDATA=C:\Users\alice\AppData\Roaming`,
		`SystemRoot=C:\Windows`,
		`Path=C:\dev\venv\Scripts;C:\Windows\System32`,
		`HTTP_PROXY=http://127.0.0.1:7890`,
	}
	machineVars := map[string]string{
		"Path":      `%SystemRoot%\System32;C:\Program Files\Go\bin`,
		"JAVA_HOME": `C:\Program Files\Java\jdk-17`,
		"HTTP_PROXY": "http://corp-proxy:8080",
	}
	userVars := map[string]string{
		"GOPATH":         `%USERPROFILE%\go`,
		"Path":           `%GOPATH%\bin;%APPDATA%\npm`,
		"JAVA_HOME":      `C:\Users\alice\jdks\jdk-21`,
		"OPENAI_API_KEY": "must-not-import",
		"TUKA_DATA_DIR":  `C:\should-ignore`,
	}

	// First hydration (startup): previousReg is nil, so terminal HTTP_PROXY is preserved.
	merged, applied, snap1 := MergeWindowsRegistryEnv(processEnv, machineVars, userVars, nil)
	envMap := envSliceToUpperMap(merged)

	if got := envMap["JAVA_HOME"]; got != `C:\Users\alice\jdks\jdk-21` {
		t.Fatalf("JAVA_HOME = %q (user should override machine)", got)
	}
	if got := envMap["GOPATH"]; got != `C:\Users\alice\go` {
		t.Fatalf("GOPATH = %q", got)
	}
	if got := envMap["HTTP_PROXY"]; got != "http://127.0.0.1:7890" {
		t.Fatalf("HTTP_PROXY = %q, want terminal override preserved", got)
	}
	if _, leaked := envMap["OPENAI_API_KEY"]; leaked {
		t.Fatal("OPENAI_API_KEY must not be imported from Registry")
	}
	if _, leaked := envMap["TUKA_DATA_DIR"]; leaked {
		t.Fatal("TUKA_DATA_DIR must not be imported from Registry")
	}
	wantPath := `C:\dev\venv\Scripts;C:\Windows\System32;C:\Program Files\Go\bin;C:\Users\alice\go\bin;C:\Users\alice\AppData\Roaming\npm`
	if got := envMap["PATH"]; got != wantPath {
		t.Fatalf("PATH = %q, want %q", got, wantPath)
	}
	if applied["GOPATH"] != `C:\Users\alice\go` {
		t.Fatalf("applied missing GOPATH: %#v", applied)
	}

	// Second refresh: unchanged Registry HTTP_PROXY still must NOT clobber terminal HTTP_PROXY,
	// while a newly installed tool in Path and a newly added NVM_SYMLINK ARE picked up immediately.
	userVars2 := map[string]string{
		"GOPATH":      `%USERPROFILE%\go`,
		"Path":        `%GOPATH%\bin;%APPDATA%\npm;%NVM_SYMLINK%`,
		"JAVA_HOME":   `C:\Users\alice\jdks\jdk-21`,
		"NVM_SYMLINK": `C:\Program Files\nodejs`,
	}
	merged2, _, snap2 := MergeWindowsRegistryEnv(merged, machineVars, userVars2, snap1)
	envMap2 := envSliceToUpperMap(merged2)
	if got := envMap2["HTTP_PROXY"]; got != "http://127.0.0.1:7890" {
		t.Fatalf("HTTP_PROXY after unchanged refresh = %q", got)
	}
	if got := envMap2["NVM_SYMLINK"]; got != `C:\Program Files\nodejs` {
		t.Fatalf("NVM_SYMLINK = %q", got)
	}
	if !strings.Contains(envMap2["PATH"], `C:\Program Files\nodejs`) {
		t.Fatalf("PATH missing newly added NVM_SYMLINK: %q", envMap2["PATH"])
	}

	// Third refresh: user explicitly updates HTTP_PROXY in Windows Settings -> now it updates!
	userVars3 := map[string]string{
		"GOPATH":      `%USERPROFILE%\go`,
		"Path":        `%GOPATH%\bin;%APPDATA%\npm;%NVM_SYMLINK%`,
		"JAVA_HOME":   `C:\Users\alice\jdks\jdk-21`,
		"NVM_SYMLINK": `C:\Program Files\nodejs`,
		"HTTP_PROXY":  "http://127.0.0.1:9090",
	}
	merged3, _, _ := MergeWindowsRegistryEnv(merged2, machineVars, userVars3, snap2)
	envMap3 := envSliceToUpperMap(merged3)
	if got := envMap3["HTTP_PROXY"]; got != "http://127.0.0.1:9090" {
		t.Fatalf("HTTP_PROXY after explicit Registry update = %q", got)
	}
}

func envSliceToUpperMap(entries []string) map[string]string {
	out := make(map[string]string, len(entries))
	for _, raw := range entries {
		if k, v, ok := strings.Cut(raw, "="); ok {
			out[strings.ToUpper(k)] = v
		}
	}
	return out
}
