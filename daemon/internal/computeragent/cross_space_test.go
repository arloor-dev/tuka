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
	for _, required := range []string{"只读任务优先直接 snapshot / screenshot", "不需要 show", "禁止连打 show", "直接读树", "hongkong", "account", "[other-space]", "window_other_space", "show --window <WID> --no-restore-focus", "previousPid", "restore-focus --pid", "自动归还", "同 Space 离屏"} {
		if !strings.Contains(computerSubagentInstruction, required) {
			t.Errorf("missing prompt contract %q", required)
		}
	}
}

func TestSubagentReturnsOriginalCrossSpaceFocus(t *testing.T) {
	for _, name := range []string{"completed", "explicit", "multiple", "cli_error", "cleanup_failed", "wrong_pid", "restore_failed", "cancelled", "model_error", "partial", "timeout", "snapshot_text", "forged_title", "screenshot_tail"} {
		t.Run(name, func(t *testing.T) {
			bin := filepath.Join(t.TempDir(), "mac-ctl")
			if err := os.WriteFile(bin, []byte("stub"), 0600); err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			var restored []string
			actionCount := 0
			mgr := NewManager(ManagerConfig{goos: "darwin", ControlBin: bin, runCLICommandFn: func(cmdCtx context.Context, _ string, args []string) (cliExecResult, error) {
				if args[0] == "restore-focus" {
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
				commands = append(commands, []any{"mac-ctl", "restore-focus", "--pid", "42"})
			case "wrong_pid":
				commands = append(commands, []any{"restore-focus", "--pid", "99"})
			case "multiple", "cancelled", "timeout":
				commands = append(commands, []any{"click", "--window", "7", "10", "10", "--mode", "activate", "--no-restore-focus"})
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
			if (name == "partial" || name == "timeout" || name == "model_error") && !out.Partial {
				t.Errorf("expected partial: %+v", out)
			}
			if name == "cleanup_failed" && !strings.Contains(out.Summary, "焦点自动归还失败") {
				t.Errorf("missing focus failure report: %+v", out)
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
