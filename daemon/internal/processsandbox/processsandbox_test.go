package processsandbox

import (
	"reflect"
	"testing"
)

func TestWrapCommandAndParseExecArguments(t *testing.T) {
	arguments := WrapCommand(
		[]string{"/data", "/private/sessions"},
		[]string{"/data/skills/users/u1"},
		"/usr/bin/bash",
		"--noprofile",
		"-c",
		"printf ok",
	)
	if arguments[0] != execArgument {
		t.Fatalf("first argument = %q, want %q", arguments[0], execArgument)
	}
	denied, allowed, command, commandArguments, err := parseExecArguments(arguments[1:])
	if err != nil {
		t.Fatalf("parseExecArguments: %v", err)
	}
	if !reflect.DeepEqual(denied, []string{"/data", "/private/sessions"}) {
		t.Fatalf("denied directories = %#v", denied)
	}
	if !reflect.DeepEqual(allowed, []string{"/data/skills/users/u1"}) {
		t.Fatalf("allowed directories = %#v", allowed)
	}
	if command != "/usr/bin/bash" || !reflect.DeepEqual(commandArguments, []string{"--noprofile", "-c", "printf ok"}) {
		t.Fatalf("command = %q, arguments = %#v", command, commandArguments)
	}
}

func TestWrapCommandWithoutAllowedDirectories(t *testing.T) {
	arguments := WrapCommand([]string{"/data"}, nil, "/usr/bin/bash", "-c", "printf ok")
	denied, allowed, command, commandArguments, err := parseExecArguments(arguments[1:])
	if err != nil {
		t.Fatalf("parseExecArguments: %v", err)
	}
	if !reflect.DeepEqual(denied, []string{"/data"}) || allowed != nil {
		t.Fatalf("denied = %#v, allowed = %#v", denied, allowed)
	}
	if command != "/usr/bin/bash" || !reflect.DeepEqual(commandArguments, []string{"-c", "printf ok"}) {
		t.Fatalf("command = %q, arguments = %#v", command, commandArguments)
	}
}

func TestParseExecArgumentsRejectsMalformedInput(t *testing.T) {
	for _, arguments := range [][]string{
		nil,
		{"--deny-dir"},
		{"--deny-dir", ""},
		{"--allow-dir"},
		{"--allow-dir", ""},
		{"unexpected"},
		{"--deny-dir", "/data", "--"},
	} {
		if _, _, _, _, err := parseExecArguments(arguments); err == nil {
			t.Fatalf("parseExecArguments(%#v) unexpectedly succeeded", arguments)
		}
	}
}

func TestParseDeniedArguments(t *testing.T) {
	denied, err := parseDeniedArguments([]string{"--deny-dir", "/data", "--deny-dir", "/sessions"})
	if err != nil || !reflect.DeepEqual(denied, []string{"/data", "/sessions"}) {
		t.Fatalf("parseDeniedArguments = %#v, %v", denied, err)
	}
	for _, arguments := range [][]string{nil, {"--deny-dir"}, {"--deny-dir", ""}, {"unexpected", "/data"}} {
		if _, err := parseDeniedArguments(arguments); err == nil {
			t.Fatalf("parseDeniedArguments(%#v) unexpectedly succeeded", arguments)
		}
	}
}
