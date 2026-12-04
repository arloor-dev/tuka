package computeragent

import (
	"reflect"
	"strings"
	"testing"
)

// S3.3: validate the actual tool schema exposed to the subagent, not a duplicate example.
func TestBackgroundScrollToolExampleUsesSemanticDirection(t *testing.T) {
	field, ok := reflect.TypeOf(SubagentCLIInput{}).FieldByName("Args")
	if !ok {
		t.Fatal("Args field missing")
	}
	example := field.Tag.Get("jsonschema")
	if !strings.Contains(example, "--direction") || !strings.Contains(example, "--amount") || strings.Contains(example, "--dy") || strings.Contains(example, "--dx") {
		t.Fatalf("scroll tool example must use semantic direction and amount: %s", example)
	}
}

// RED contract: invisible targets need an explicit restore-first instruction.
// Existing fallback wording permits activate after an ineffective screenshot comparison.
func TestBackgroundPromptRequiresRestoringInvisibleWindows(t *testing.T) {
	for _, state := range []string{"离屏", "最小化", "隐藏"} {
		t.Run(state, func(t *testing.T) {
			for _, line := range strings.Split(computerSubagentInstruction, "\n") {
				if strings.Contains(line, state) && strings.Contains(line, "恢复") &&
					(strings.Contains(line, "禁止") || strings.Contains(line, "不得")) && strings.Contains(line, "activate") {
					return
				}
			}
			t.Errorf("missing restore-before-activate prohibition for %s windows", state)
		})
	}
}

func TestShowIsAllowedAndKeepsSensitiveGuard(t *testing.T) {
	if _, err := validateSubagentCLIArgs([]string{"show", "--app", "Tuka"}); err != nil {
		t.Fatalf("show must be available for invisible targets: %v", err)
	}
	if _, err := validateSubagentCLIArgs([]string{"show", "--app", "Tuka", "--allow-sensitive"}); err == nil {
		t.Fatal("show must not bypass the sensitive-application guard")
	}
}
