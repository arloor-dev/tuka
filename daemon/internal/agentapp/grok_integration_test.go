package agentapp

import (
	"context"
	"os"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestLiveGrokAgentLoopKeepsResponseBodiesIndependent(t *testing.T) {
	if os.Getenv("TUKA_RUN_GROK_INTEGRATION") != "1" {
		t.Skip("set TUKA_RUN_GROK_INTEGRATION=1 to run the paid Grok agent-loop gate")
	}
	key := strings.TrimSpace(os.Getenv("GROK_API_KEY"))
	if key == "" {
		t.Fatal("GROK_API_KEY is required for the Grok agent-loop gate")
	}
	backend, err := grok.New(grok.Config{
		APIKey: func(context.Context) (string, error) { return key, nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	clock, err := webtools.NewCurrentTimeTool()
	if err != nil {
		t.Fatal(err)
	}
	root, err := New(Config{
		Model: &adkbridge.Bridge{
			Backend: backend, DefaultModel: grok.DefaultModel,
		},
		Tools: []tool.Tool{clock},
	})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "tuka-grok-integration", Agent: root,
		SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	type responseRound struct {
		text        strings.Builder
		toolCalls   int
		finalEvents int
	}
	order := make([]string, 0, 2)
	rounds := make(map[string]*responseRound)
	for event, runErr := range run.Run(
		context.Background(), "integration-user", "integration-session",
		genai.NewContentFromText(
			"严格执行以下步骤，不要使用其他工具：先输出独立正文 ROUND_ONE_BODY，紧接着调用 current_time；收到工具结果后，再输出独立正文 ROUND_TWO_BODY。",
			genai.RoleUser,
		),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
		responseID, _ := event.CustomMetadata[contracts.ResponseIDMetadataKey].(string)
		if responseID == "" || event.Content == nil {
			continue
		}
		round := rounds[responseID]
		if round == nil {
			round = &responseRound{}
			rounds[responseID] = round
			order = append(order, responseID)
		}
		if event.Partial {
			continue
		}
		round.finalEvents++
		for _, part := range event.Content.Parts {
			if part == nil {
				continue
			}
			switch {
			case part.FunctionCall != nil:
				round.toolCalls++
			case part.Text != "" && !part.Thought:
				round.text.WriteString(part.Text)
			}
		}
	}

	if len(order) != 2 {
		t.Fatalf("model response rounds = %d, want 2; ids=%v", len(order), order)
	}
	first, second := rounds[order[0]], rounds[order[1]]
	if first.finalEvents != 1 || first.toolCalls != 1 ||
		!strings.HasPrefix(strings.TrimSpace(first.text.String()), "ROUND_ONE_BODY") {
		t.Fatalf("first response round = text %q, tools %d, finals %d", first.text.String(), first.toolCalls, first.finalEvents)
	}
	if second.finalEvents != 1 || second.toolCalls != 0 ||
		!strings.HasPrefix(strings.TrimSpace(second.text.String()), "ROUND_TWO_BODY") {
		t.Fatalf("second response round = text %q, tools %d, finals %d", second.text.String(), second.toolCalls, second.finalEvents)
	}
	stored, err := sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka-grok-integration", UserID: "integration-user", SessionID: "integration-session",
	})
	if err != nil {
		t.Fatal(err)
	}
	persistedOrder := make([]string, 0, 2)
	persistedText := make(map[string]string)
	for index := 0; index < stored.Session.Events().Len(); index++ {
		event := stored.Session.Events().At(index)
		responseID, _ := event.CustomMetadata[contracts.ResponseIDMetadataKey].(string)
		if responseID == "" || event.Content == nil {
			continue
		}
		persistedOrder = append(persistedOrder, responseID)
		var text strings.Builder
		for _, part := range event.Content.Parts {
			if part != nil && part.Text != "" && !part.Thought {
				text.WriteString(part.Text)
			}
		}
		persistedText[responseID] = text.String()
	}
	if len(persistedOrder) != 2 || persistedOrder[0] != order[0] || persistedOrder[1] != order[1] ||
		persistedText[order[0]] != first.text.String() || persistedText[order[1]] != second.text.String() {
		t.Fatalf("persisted response rounds = ids %v, text %#v", persistedOrder, persistedText)
	}
	t.Logf("agent loop response IDs: %s -> %s", order[0], order[1])
}
