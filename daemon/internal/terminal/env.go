// Package terminal manages interactive PTYs independently of agent shell tools.
package terminal

import (
	"os"
	"runtime"
	"slices"
	"strings"
)

// Keep this allowlist in sync with desktop/src/terminal/shell.rs. In particular
// never start from a copy of the daemon environment and redact known secrets.
func environment(exe string) []string {
	var env []string
	for _, entry := range os.Environ() {
		key, _, _ := strings.Cut(entry, "=")
		switch strings.ToUpper(key) {
		case "PATH", "HOME", "USER", "LOGNAME", "LANG", "TMP", "TEMP", "TMPDIR", "TZ",
			"USERPROFILE", "USERNAME", "USERDOMAIN", "SYSTEMROOT", "SYSTEMDRIVE", "COMSPEC",
			"WINDIR", "APPDATA", "LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)",
			"PROGRAMW6432", "PROGRAMDATA", "HOMEDRIVE", "HOMEPATH", "PATHEXT", "PSMODULEPATH",
			"COMMONPROGRAMFILES", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "PUBLIC",
			"HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "GOPATH", "GOROOT",
			"CARGO_HOME", "RUSTUP_HOME", "JAVA_HOME", "SSH_AUTH_SOCK", "XDG_CONFIG_HOME",
			"XDG_DATA_HOME", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "LC_TIME":
			env = append(env, entry)
		}
	}
	env = append(env, "TERM=xterm-256color", "COLORTERM=truecolor", "TERM_PROGRAM=ghostty")
	if runtime.GOOS != "windows" {
		env = append(env, "SHELL="+exe)
		if _, ok := os.LookupEnv("LANG"); !ok {
			env = append(env, "LANG=en_US.UTF-8")
		}
	}
	// Windows requires a case-insensitively sorted Unicode environment block.
	slices.SortFunc(env, func(a, b string) int {
		ka, _, _ := strings.Cut(a, "=")
		kb, _, _ := strings.Cut(b, "=")
		return strings.Compare(strings.ToUpper(ka), strings.ToUpper(kb))
	})
	return env
}
