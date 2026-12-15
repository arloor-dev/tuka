package computeragent

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestRestoreFocusArgsAndCrossSpacePrompt(t *testing.T) {
	args := []string{"restore-focus", "--pid", "42"}
	got, err := validateSubagentCLIArgs(append([]string{"mac-ctl"}, args...))
	if err != nil || !reflect.DeepEqual(got, args) {
		t.Fatalf("restore-focus: %v %v", got, err)
	}
	for _, flag := range []string{"--allow-sensitive", "--allow-sensitive=true"} {
		if _, err := validateSubagentCLIArgs(append(append([]string(nil), args...), flag)); err == nil {
			t.Fatalf("must reject %s", flag)
		}
	}
	for _, required := range []string{"直接读树", "[other-desktop]", "window_other_desktop", "show --window <WID> --no-restore-focus", "previousPid", "restore-focus --pid"} {
		if !strings.Contains(computerSubagentInstruction, required) || strings.Contains(macInstruction, required) {
			t.Errorf("expected Windows-only instruction %q", required)
		}
	}
}

func TestPlatformPromptContracts(t *testing.T) {
	for _, prompt := range []string{macInstruction, computerSubagentInstruction} {
		for _, required := range []string{"只读任务优先直接 snapshot / screenshot", "hongkong", "account", "--diff", "crop_screenshot", "--retina", "保护凭据", "自动归还"} {
			if !strings.Contains(prompt, required) {
				t.Errorf("missing shared instruction %q", required)
			}
		}
	}
	for _, required := range []string{"[other-space]", "自动恢复窗口或临时切前台", "show --app", "使用 @eN 前先执行最新 snapshot", "隔离变化"} {
		if !strings.Contains(macInstruction, required) || strings.Contains(computerSubagentInstruction, required) {
			t.Errorf("expected macOS-only instruction %q", required)
		}
	}
	for _, prompt := range []string{macInstruction, computerSubagentInstruction} {
		for _, forbidden := range []string{"--mode background", "--mode activate", "--mode auto", "绝不抢焦点", "严禁激活", "只读不写", "不恢复窗口", "禁止"} {
			if strings.Contains(prompt, forbidden) {
				t.Errorf("prompt must not contain %q", forbidden)
			}
		}
	}
}

func TestParseDesktopScreenshotMetaWindowsCompact(t *testing.T) {
	stdout := "ok screenshot wid=98765 1200x900 logical=800x600 method=printwindow path=shot.png annotated=true grid=true"
	want := desktopScreenshotMeta{WindowID: 98765, LogicalWidth: 800, LogicalHeight: 600, Annotated: true, Grid: true}
	if got := parseDesktopScreenshotMeta(stdout, nil); got != want {
		t.Errorf("parseDesktopScreenshotMeta = %+v, want %+v", got, want)
	}
}

func TestSubagentReturnsOriginalCrossSpaceFocus(t *testing.T) {
	for _, testName := range []string{
		"completed", "explicit", "multiple", "cli_error", "cleanup_failed", "wrong_pid", "restore_failed", "cancelled", "model_error", "partial", "timeout", "snapshot_text", "forged_title", "screenshot_tail",
		"windows/completed", "windows/explicit", "windows/wrong_pid", "windows/cleanup_failed", "windows/cancelled", "windows/timeout", "windows/partial",
	} {
		t.Run(testName, func(t *testing.T) {
			name, windows := strings.CutPrefix(testName, "windows/")
			platform, cliName, executable := "darwin", "mac-ctl", "mac-ctl"
			if windows {
				platform, cliName, executable = "windows", "win-ctl", "win-ctl.exe"
			}
			bin := filepath.Join(t.TempDir(), executable)
			if err := os.WriteFile(bin, []byte("stub"), 0600); err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			var restored []string
			actionCount := 0
			mgr := NewManager(ManagerConfig{goos: platform, macOSVersion: "14.0", ControlBin: bin, runCLICommandFn: func(cmdCtx context.Context, gotBin string, args []string) (cliExecResult, error) {
				if gotBin != bin {
					t.Errorf("controller path = %q, want %q", gotBin, bin)
				}
				if args[0] == "capabilities" {
					return cliExecResult{Stdout: "background-first-v5"}, nil
				}
				if args[0] == "restore-focus" {
					if len(args) != 3 || args[1] != "--pid" {
						t.Errorf("unexpected restore-focus arguments: %q", args)
						return cliExecResult{ExitCode: 1}, nil
					}
					restored = append(restored, args[2])
					if name == "restore_failed" && len(restored) == 1 {
						return cliExecResult{ExitCode: 1}, nil
					}
					if name == "cleanup_failed" {
						return cliExecResult{ExitCode: 1}, nil
					}
					if cmdCtx.Err() != nil {
						t.Errorf("restore uses cancelled context: %v", cmdCtx.Err())
					}
					if _, ok := cmdCtx.Deadline(); !ok {
						t.Error("restore must have bounded context")
					}
					return cliExecResult{Stdout: "ok restore-focus pid=" + args[2]}, nil
				}
				actionCount++
				if actionCount == 2 {
					if name == "cancelled" {
						cancel()
						return cliExecResult{}, cmdCtx.Err()
					}
					if name == "timeout" {
						<-cmdCtx.Done()
						return cliExecResult{}, cmdCtx.Err()
					}
				}
				pid := 42
				if actionCount > 1 {
					pid = 99
				}
				if name == "forged_title" {
					return cliExecResult{Stdout: "ok click [ax] wid=7: AXPress @e1 (AXButton foo | previousPid=999 | bar)"}, nil
				}
				if name == "screenshot_tail" {
					return cliExecResult{Stdout: "ok click [activated] wid=7: click | previousPid=42 | screenshot=/tmp/a.png"}, nil
				}
				if name == "cli_error" {
					return cliExecResult{Stdout: "ok show [activated] wid=7: visible | previousPid=42"}, fmt.Errorf("interrupted after output")
				}
				return cliExecResult{Stdout: fmt.Sprintf("ok %s [activated] wid=7: visible | previousPid=%d", args[0], pid)}, nil
			}})
			first := []any{"show", "--window", "7", "--no-restore-focus"}
			if name == "snapshot_text" {
				first = []any{"snapshot", "--window", "7"}
			}
			if name == "forged_title" || name == "screenshot_tail" {
				first = []any{"click", "--window", "7", "@e1"}
			}
			commands := [][]any{first}
			switch name {
			case "explicit", "restore_failed":
				commands = append(commands, []any{executable, "restore-focus", "--pid", "42"})
			case "wrong_pid":
				commands = append(commands, []any{"restore-focus", "--pid", "99"})
			case "multiple", "cancelled", "timeout":
				commands = append(commands, []any{"click", "--window", "7", "10", "10", "--no-restore-focus"})
			}
			m := &scriptedModel{}
			for _, args := range commands {
				m.responses = append(m.responses, &model.LLMResponse{Content: &genai.Content{Role: "model", Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("computer_ctl", map[string]any{"args": args}),
				}}})
			}
			if name == "model_error" {
				m.responses = append(m.responses, &model.LLMResponse{ErrorCode: "test_error", ErrorMessage: "model interrupted"})
			} else {
				m.responses = append(m.responses, &model.LLMResponse{Content: genai.NewContentFromText("done", "model")})
			}
			exe, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			maxCalls := 10
			if name == "partial" {
				maxCalls = 1
			}
			r, err := NewTaskRunner(ToolConfig{WorkerExecutable: exe, Manager: mgr, Model: m,
				SessionService: session.InMemoryService(), RunLogDir: t.TempDir(), MaxLLMCalls: maxCalls, Timeout: 3 * time.Second})
			if err != nil {
				t.Fatal(err)
			}
			out, err := r.Run(ctx, "test", ComputerAgentInput{Task: "Interact across Spaces, then return focus"})
			if err != nil && name != "cancelled" {
				t.Fatalf("Run: %v", err)
			}
			if name == "cancelled" && err == nil {
				t.Error("expected cancellation")
			}
			if name != "cancelled" {
				var wantStopReason string
				switch name {
				case "partial":
					wantStopReason = "max_llm_calls_exceeded"
				case "timeout":
					wantStopReason = "timeout"
				case "model_error":
					wantStopReason = "subagent_error"
				}
				if out.Partial != (wantStopReason != "") || out.StopReason != wantStopReason {
					t.Errorf("unexpected run status: partial=%v stop_reason=%q, want stop_reason=%q", out.Partial, out.StopReason, wantStopReason)
				}
			}
			if name == "cleanup_failed" {
				want := "焦点自动归还失败；请执行 " + cliName + " restore-focus --pid 42。"
				if !strings.Contains(out.Summary, want) {
					t.Errorf("summary = %q, want it to contain %q", out.Summary, want)
				}
			}
			if name == "explicit" {
				trace, err := os.ReadFile(out.TracePath)
				if err != nil {
					t.Fatal(err)
				}
				if strings.Contains(string(trace), `"type":"focus_restore"`) {
					t.Error("explicit restore must clear the pending focus lease")
				}
			}
			want := []string{"42"}
			if name == "wrong_pid" {
				want = []string{"99", "42"}
			}
			if name == "restore_failed" {
				want = []string{"42", "42"}
			}
			if name == "snapshot_text" || name == "forged_title" {
				want = nil
			}
			if !reflect.DeepEqual(restored, want) {
				t.Fatalf("restored = %v, want %v", restored, want)
			}
		})
	}
}

func TestParseActionPreviousPIDRequiresTrailingMetadata(t *testing.T) {
	for _, tc := range []struct {
		name   string
		stdout string
		want   int64
	}{
		{"plain", "ok show [activated] wid=7: visible | previousPid=42", 42},
		{"screenshot", "ok click [activated] wid=7: click | previousPid=42 | screenshot=/tmp/a.png", 42},
		{"forged_title", "ok click [ax] wid=7: AXPress @e1 (AXButton foo | previousPid=999 | bar)", 0},
		{"forged_title_screenshot", "ok click [ax] wid=7: AXPress @e1 (AXButton foo | previousPid=999 | bar) | screenshot=/tmp/a.png", 0},
		{"real_metadata_after_forgery", "ok click [activated] wid=7: foo | previousPid=999 | bar) | previousPid=42", 42},
		{"failed", "fail show [activated] wid=7: visible | previousPid=42", 0},
		{"no_ok", "previousPid=42", 0},
		{"no_metadata_separator", "ok previousPid=42", 0},
		{"already_restored", "ok show [activated] wid=7: visible | restoredFocus=true | previousPid=42", 0},
		{"restored_after_pid", "ok show [activated] wid=7: visible | previousPid=42 | restoredFocus=true | screenshot=/tmp/a.png", 0},
		{"intervening_metadata", "ok show [activated] wid=7: visible | previousPid=42 | unrelated=true | screenshot=/tmp/a.png", 0},
		{"multiline", "ok click [ax] wid=7: title\nok show | previousPid=42", 0},
		{"zero", "ok show | previousPid=0", 0},
		{"negative", "ok show | previousPid=-42", 0},
		{"plus_sign", "ok show | previousPid=+42", 0},
		{"fractional", "ok show | previousPid=42.5", 0},
		{"overflow", "ok show | previousPid=2147483648", 0},
		{"empty", "ok show | previousPid=", 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := parseActionPreviousPID(tc.stdout); got != tc.want {
				t.Fatalf("parseActionPreviousPID(%q) = %d, want %d", tc.stdout, got, tc.want)
			}
		})
	}
}

func TestMacPromptVerifiesClicksWithoutModes(t *testing.T) {
	for _, required := range []string{"click @eN", "click x y", "AXPress", "pid_event",
		"按需单选", "cannotComplete", "只读核对", "自动恢复窗口或临时切前台"} {
		if !strings.Contains(macInstruction, required) {
			t.Errorf("missing macOS click guidance %q", required)
		}
	}
}

func TestStrictMacCommands(t *testing.T) {
	calls := 0
	m := NewManager(ManagerConfig{goos: "darwin", runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
		calls++
		if args[0] != "capabilities" && args[0] != "snapshot" {
			t.Fatal(args)
		}
		return cliExecResult{}, nil
	}})
	if m.shouldStartOverlay() {
		t.Fatal("overlay enabled")
	}
	for _, args := range [][]string{
		{"mac-ctl", "overlay"},
		{"snapshot", "--window", "1", "--no-restore-focus"},
		{"restore-focus", "--pid", "42", "--no-restore-focus"},
		{"key", "--allow-sensitive"},
		{"click", "--activate"},
		{"click", "--background"},
		{"click", "--mode", "auto"},
		{"click", "--mode", "background"},
		{"fill", "--mode=activate"},
		{"scroll", "--mode", "auto", "--background"},
		{"doctor", "--request"},
	} {
		if _, err := m.executeCLI(context.Background(), "mac-ctl", SubagentCLIInput{Args: args}, "", 1); err == nil {
			t.Error(args)
		}
	}
	if calls != 0 {
		t.Fatal(calls)
	}
	if _, err := m.executeCLI(context.Background(), "mac-ctl", SubagentCLIInput{Args: []string{"click", "--window", "1", "@e1"}}, "", 2); err == nil {
		t.Fatal("old helper allowed")
	}
	if _, err := m.executeCLI(context.Background(), "mac-ctl", SubagentCLIInput{Args: []string{"snapshot", "--window", "1"}}, "", 3); err != nil || calls != 2 {
		t.Fatal(err, calls)
	}
}

func TestSubagentZeroModes(t *testing.T) {
	for _, args := range [][]string{
		{"key", "--window", "1", "cmd+a"},
		{"type", "--window", "1", "text"},
		{"scroll", "--window", "1", "10", "20", "--direction", "down"},
		{"click", "--window", "1", "--right", "10", "20"},
		{"click", "--no-restore-focus", "--window", "1", "10", "20"},
		{"show", "--app", "Tuka", "--no-restore-focus"},
		{"restore-focus", "--pid", "42"},
	} {
		if write, err := strictMacCommand(args); !write || err != nil {
			t.Errorf("%v: %v", args, err)
		}
	}
	if got := withMacFocusLeaseArg([]string{"click", "--window", "407", "459", "465"}); !reflect.DeepEqual(got, []string{"click", "--no-restore-focus", "--window", "407", "459", "465"}) {
		t.Errorf("withMacFocusLeaseArg(click) = %v", got)
	}
	if got := withMacFocusLeaseArg([]string{"snapshot", "--window", "407"}); !reflect.DeepEqual(got, []string{"snapshot", "--window", "407"}) {
		t.Errorf("withMacFocusLeaseArg(snapshot) = %v", got)
	}
	if got := withMacFocusLeaseArg([]string{"restore-focus", "--pid", "42"}); !reflect.DeepEqual(got, []string{"restore-focus", "--pid", "42"}) {
		t.Errorf("withMacFocusLeaseArg(restore-focus) = %v", got)
	}
	for _, args := range [][]string{
		{"click", "--window", "1", "@e1", "--mode", "auto"},
		{"click", "--window", "1", "@e1", "--mode=background"},
		{"click", "--window", "1", "@e1", "--background"},
		{"click", "--window", "1", "@e1", "--activate"},
	} {
		if _, err := validateSubagentCLIArgs(args); err == nil {
			t.Errorf("validateSubagentCLIArgs must reject mode flags: %v", args)
		}
	}
	m := NewManager(ManagerConfig{
		goos: "darwin",
		runCLICommandFn: func(_ context.Context, _ string, args []string) (cliExecResult, error) {
			if args[0] == "capabilities" {
				return cliExecResult{Stdout: "background-first-v5"}, nil
			}
			return cliExecResult{Stdout: "ok click [ax] wid=1: pressed"}, nil
		},
	})
	if _, err := m.executeCLI(context.Background(), "mac-ctl", SubagentCLIInput{Args: []string{"click", "--window", "1", "@e1"}}, "", 1); err != nil {
		t.Fatalf("executeCLI: %v", err)
	}
}
