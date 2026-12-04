package computeragent

import (
	"context"
	"encoding/json"
	"fmt"
	"iter"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// TaskRunner invokes the same computer service as the built-in tool without
// asking a parent LLM to interpret or dispatch an external client's request.
type TaskRunner struct{ runner *runner.Runner }

func NewTaskRunner(cfg ToolConfig) (*TaskRunner, error) {
	if cfg.WorkerExecutable == "" {
		return nil, fmt.Errorf("external computer tasks require a worker executable")
	}
	svc, err := newService(cfg)
	if err != nil {
		return nil, err
	}
	a, err := agent.New(agent.Config{
		Name: "external_computer_task",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				var input ComputerAgentInput
				if err := json.Unmarshal([]byte(ctx.UserContent().Parts[0].Text), &input); err != nil {
					yield(nil, err)
					return
				}
				output, runErr := svc.Run(agent.NewToolContext(ctx, ctx.InvocationID(), &session.EventActions{}, nil), input)
				data, err := json.Marshal(output)
				if err != nil {
					yield(nil, err)
					return
				}
				event := session.NewEvent(ctx, ctx.InvocationID())
				event.Author = ctx.Agent().Name()
				event.Content = genai.NewContentFromText(string(data), genai.RoleModel)
				if !yield(event, nil) {
					return
				}
				if runErr != nil {
					yield(nil, runErr)
				}
			}
		},
	})
	if err != nil {
		return nil, err
	}
	r, err := runner.New(runner.Config{AppName: "tuka_external_computer", Agent: a, SessionService: cfg.SessionService, AutoCreateSession: true})
	if err != nil {
		return nil, err
	}
	return &TaskRunner{runner: r}, nil
}

func (r *TaskRunner) Run(ctx context.Context, user string, input ComputerAgentInput) (output ComputerAgentOutput, err error) {
	data, err := json.Marshal(input)
	if err != nil {
		return output, err
	}
	for event, runErr := range r.runner.Run(ctx, user, uuid.NewString(), genai.NewContentFromText(string(data), genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			return output, runErr
		}
		if event != nil && event.Content != nil && len(event.Content.Parts) > 0 {
			if err := json.Unmarshal([]byte(event.Content.Parts[0].Text), &output); err != nil {
				return output, err
			}
		}
	}
	return output, nil
}
