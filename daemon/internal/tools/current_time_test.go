package tools

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"google.golang.org/genai"
)

func TestCurrentTimeServiceUsesRuntimeClockAndTimezone(t *testing.T) {
	location := time.FixedZone("CST", 8*60*60)
	fixed := time.Date(2026, 8, 9, 11, 22, 33, 456_000_000, location)
	service := newCurrentTimeService(func() time.Time { return fixed })

	output, err := service.CurrentTime(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if output.LocalTime != "2026-08-09T11:22:33+08:00" ||
		output.UTC != "2026-08-09T03:22:33Z" ||
		output.Date != "2026-08-09" || output.Timezone != "CST" ||
		output.ZoneAbbreviation != "CST" || output.UTCOffset != "+08:00" ||
		output.UnixSeconds != fixed.Unix() {
		t.Fatalf("output = %#v", output)
	}
}

func TestCurrentTimeServiceHonorsCancellation(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := newCurrentTimeService(time.Now).CurrentTime(ctx)
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorCancelled {
		t.Fatalf("error = %v, code = %q", err, code)
	}
}

func TestCurrentTimeToolHasStableEmptySchema(t *testing.T) {
	currentTimeTool, err := NewCurrentTimeTool()
	if err != nil {
		t.Fatal(err)
	}
	if currentTimeTool.Name() != "current_time" {
		t.Fatalf("tool name = %q", currentTimeTool.Name())
	}
	declarer, ok := currentTimeTool.(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatal("tool does not expose a function declaration")
	}
	declaration := declarer.Declaration()
	schema, err := json.Marshal(declaration.ParametersJsonSchema)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(schema), "current_time") || declaration.Description == "" {
		t.Fatalf("unstable or incomplete declaration: description=%q schema=%s", declaration.Description, schema)
	}
}
