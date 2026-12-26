package agentapp

import (
	"fmt"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/genai"
)

// AfterCompaction handles foreground compaction, which runs after BeforeModel.
// Keep the summary fork on the old prefix and update only the resumed request.
func AfterCompaction(loader workspace.Loader, sessions session.Service, skills *skilltoolset.SkillToolset) func(agent.InvocationContext, *model.LLMRequest) error {
	return func(ic agent.InvocationContext, req *model.LLMRequest) error {
		ctx := agent.NewContext(ic)
		before, err := skillCalendarSuffix(ctx, skills)
		if err != nil {
			return err
		}
		old, current, err := loader.EnsureSessionSnapshot(ic, sessions, req)
		if err != nil {
			return err
		}
		after, err := skillCalendarSuffix(ctx, skills)
		if err != nil {
			return err
		}
		if old == current && before == after {
			return nil
		}
		if old == "" || req.Config == nil || req.Config.SystemInstruction == nil {
			return fmt.Errorf("missing workspace snapshot or system instruction")
		}
		system := *req.Config.SystemInstruction
		i := slices.IndexFunc(system.Parts, func(p *genai.Part) bool { return p != nil && p.Text == old })
		if i < 0 {
			return fmt.Errorf("workspace snapshot does not match assembled request")
		}
		system.Parts = slices.Clone(system.Parts)
		system.Parts[i] = genai.NewPartFromText(current)
		if before != after {
			// ADK appends skills to the identity part just before our calendar.
			// Match the entire suffix, not arbitrary XML in user instructions.
			if i == 0 || system.Parts[i-1] == nil {
				return fmt.Errorf("missing skill instruction part")
			}
			base, found := strings.CutSuffix(system.Parts[i-1].Text, before)
			if !found {
				return fmt.Errorf("skill snapshot does not match assembled request")
			}
			system.Parts[i-1] = genai.NewPartFromText(base + after)
		}
		req.Config.SystemInstruction = &system
		return nil
	}
}

func skillCalendarSuffix(ctx agent.Context, skills *skilltoolset.SkillToolset) (string, error) {
	if skills == nil {
		return "", nil
	}
	var scratch model.LLMRequest
	if err := skills.ProcessRequest(ctx, &scratch); err != nil {
		return "", err
	}
	raw, _ := ctx.ReadonlyState().Get(calendarContextStateKey)
	calendar, _ := raw.(string)
	appendCalendarSuffix(&scratch, calendar)
	if scratch.Config == nil || scratch.Config.SystemInstruction == nil {
		return "", nil
	}
	return "\n\n" + scratch.Config.SystemInstruction.Parts[0].Text, nil
}
