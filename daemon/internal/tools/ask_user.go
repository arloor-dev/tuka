package tools

import (
	"fmt"
	"strings"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	AskUserToolName          = "ask_user"
	maxAskUserQuestions      = 4
	maxAskUserOptions        = 8
	maxAskUserQuestionRunes  = 2000
	maxAskUserLabelRunes     = 200
	maxAskUserDescRunes      = 500
	maxAskUserHeaderRunes    = 60
	maxAskUserPlaceholderLen = 200
)

// AskUserOptionInput defines one selectable option presented to the user.
type AskUserOptionInput struct {
	Label       string `json:"label" jsonschema:"Concise option text shown to the user. Prefix the recommended choice with '(Recommended)' when you have a clear recommendation."`
	Description string `json:"description,omitempty" jsonschema:"Optional brief explanation of trade-offs or implications of this option."`
}

// AskUserQuestionInput defines one structured question inside an ask_user call.
type AskUserQuestionInput struct {
	ID          string               `json:"id,omitempty" jsonschema:"Optional stable identifier for this question (defaults to q1, q2, ...)."`
	Header      string               `json:"header,omitempty" jsonschema:"Optional short category label (e.g. 'Tech Stack', 'Scope', 'Confirmation')."`
	Question    string               `json:"question" jsonschema:"Clear, specific question to ask the user."`
	Options     []AskUserOptionInput `json:"options,omitempty" jsonschema:"Optional list of choices (up to 8). Omit or leave empty for an open-ended text question. The UI automatically offers a custom 'Other' reply box when options are provided, so do not add an 'Other' option."`
	MultiSelect bool                 `json:"multi_select,omitempty" jsonschema:"Set true to let the user select multiple options. Defaults to false (single choice)."`
	Placeholder string               `json:"placeholder,omitempty" jsonschema:"Optional hint shown in the free-text or custom reply input box."`
}

// AskUserInput is the input schema exposed to the LLM for the ask_user tool.
type AskUserInput struct {
	Questions []AskUserQuestionInput `json:"questions" jsonschema:"1 to 4 focused questions to ask the user. Group related clarifications into a single call."`
}

// AskUserAnswerOutput reports the user's answer for one question.
type AskUserAnswerOutput struct {
	QuestionID string   `json:"question_id"`
	Question   string   `json:"question"`
	Selected   []string `json:"selected,omitempty"`
	CustomText string   `json:"custom_text,omitempty"`
}

// AskUserOutput is returned to the LLM after the user responds, skips, or when
// interactive input is unavailable.
type AskUserOutput struct {
	Status  string                `json:"status"`
	Answers []AskUserAnswerOutput `json:"answers,omitempty"`
	Note    string                `json:"note,omitempty"`
}

// NewAskUserTool creates the Human-in-the-Loop ask_user tool backed by broker.
func NewAskUserTool(broker *hitl.Broker) (adktool.Tool, error) {
	if broker == nil {
		return nil, toolError(ErrorInvalidArgument, AskUserToolName, "hitl broker is required", nil)
	}
	return functiontool.New(functiontool.Config{
		Name: AskUserToolName,
		Description: "Pause execution and ask the user 1 to 4 structured questions (single-choice, multi-choice, or open-ended text) to clarify ambiguous requirements, confirm design trade-offs, get approval before high-impact/external actions, or wait for a manual step (such as login/2FA). " +
			"The tool blocks until the user responds and returns their structured answers so you can continue the task in the same turn. " +
			"Do not use this tool for routine reversible implementation details you can decide from repository conventions.",
	}, func(ctx agent.Context, input AskUserInput) (AskUserOutput, error) {
		return executeAskUser(ctx, broker, input)
	})
}

func executeAskUser(ctx agent.Context, broker *hitl.Broker, input AskUserInput) (AskUserOutput, error) {
	if err := ctx.Err(); err != nil {
		return AskUserOutput{}, contextToolError(AskUserToolName, err)
	}
	questions, err := validateAskUserInput(input)
	if err != nil {
		return AskUserOutput{}, err
	}

	// Belt-and-suspenders guard: scheduled sessions are never interactive even if
	// a caller forgot to attach hitl.ModeNonInteractive to ctx.
	if state := ctx.ReadonlyState(); state != nil {
		if src, getErr := state.Get("source"); getErr == nil {
			if srcStr, ok := src.(string); ok && strings.EqualFold(strings.TrimSpace(srcStr), "schedule") {
				return AskUserOutput{
					Status: hitl.StatusUnavailable,
					Note:   "This run is an automated scheduled task with no interactive user present. Proceed with reasonable defaults and clearly state your assumptions in the final response.",
				}, nil
			}
		}
	}

	callID := strings.TrimSpace(ctx.FunctionCallID())
	pending := hitl.PendingQuestion{
		RequestID:    callID,
		SessionID:    strings.TrimSpace(ctx.SessionID()),
		UserID:       strings.TrimSpace(ctx.UserID()),
		InvocationID: strings.TrimSpace(ctx.InvocationID()),
		CallID:       callID,
		Questions:    questions,
	}

	var res hitl.Resolution
	if origin, ok := hitl.TurnOrigin(ctx); ok && broker.Store != nil && hitl.ModeFromContext(ctx) != hitl.ModeNonInteractive {
		if c := ctx.ToolConfirmation(); c != nil {
			r, ok := hitl.Resume(ctx)
			payload, _ := c.Payload.(map[string]any)
			if !ok || !c.Confirmed || payload["type"] != hitl.ReceiptVersion || payload["requestId"] != r.RequestID || r.SessionID != pending.SessionID || r.UserID != pending.UserID || r.InvocationID != pending.InvocationID || r.CallID != callID {
				return AskUserOutput{}, fmt.Errorf("invalid question continuation")
			}
			stored, err := broker.Store.Lookup(ctx, r.UserID, r.SessionID, r.RequestID)
			if err != nil {
				return AskUserOutput{}, err
			}
			if stored.Phase != hitl.Resuming || stored.ConfirmationID != r.ConfirmationID {
				return AskUserOutput{}, fmt.Errorf("question is no longer resumable")
			}
			res = stored.Resolution
		} else {
			anchor, early, err := broker.Store.Anchor(ctx, pending)
			if err != nil {
				return AskUserOutput{}, err
			}
			// Parallel questions can become visible as soon as Create commits,
			// before the runner emits the confirmation event to Park.
			rollback, err := hitl.ReserveQuestion(ctx)
			if err != nil {
				return AskUserOutput{}, err
			}
			r, err := broker.Store.Create(ctx, pending, origin, anchor, early)
			if err != nil {
				rollback()
				return AskUserOutput{}, err
			}
			if err = ctx.RequestConfirmation("Answer the pending question", map[string]any{"type": hitl.ReceiptVersion, "requestId": r.RequestID}); err != nil {
				_ = broker.Store.Transition(ctx, r, hitl.StatusCancelled, "confirmation_failed")
				rollback()
				return AskUserOutput{}, err
			}
			if early {
				broker.NotifyRequested(r.PendingQuestion)
			}
			return AskUserOutput{Status: hitl.WaitingForUser}, nil
		}
	} else {
		res, err = broker.Ask(ctx, pending)
	}
	if err != nil {
		return AskUserOutput{}, contextToolError(AskUserToolName, err)
	}

	return QuestionOutput(res), nil
}

// QuestionOutput keeps early UI receipts and the eventual model response identical.
func QuestionOutput(res hitl.Resolution) AskUserOutput {
	out := AskUserOutput{
		Status: res.Status,
		Note:   res.Reason,
	}
	if len(res.Answers) > 0 {
		out.Answers = make([]AskUserAnswerOutput, 0, len(res.Answers))
		for _, ans := range res.Answers {
			out.Answers = append(out.Answers, AskUserAnswerOutput{
				QuestionID: ans.QuestionID,
				Question:   ans.Question,
				Selected:   ans.Selected,
				CustomText: ans.CustomText,
			})
		}
	}
	return out
}

func validateAskUserInput(input AskUserInput) ([]hitl.QuestionItem, error) {
	if len(input.Questions) == 0 {
		return nil, toolError(ErrorInvalidArgument, AskUserToolName, "at least one question is required", nil)
	}
	if len(input.Questions) > maxAskUserQuestions {
		return nil, toolError(ErrorInvalidArgument, AskUserToolName, fmt.Sprintf("at most %d questions may be asked in one call", maxAskUserQuestions), nil)
	}
	usedIDs := make(map[string]struct{}, len(input.Questions))
	items := make([]hitl.QuestionItem, 0, len(input.Questions))
	for i, raw := range input.Questions {
		qText := strings.TrimSpace(raw.Question)
		if qText == "" {
			return nil, toolError(ErrorInvalidArgument, AskUserToolName, fmt.Sprintf("question %d text cannot be empty", i+1), nil)
		}
		if utf8.RuneCountInString(qText) > maxAskUserQuestionRunes {
			return nil, toolError(ErrorInvalidArgument, AskUserToolName, fmt.Sprintf("question %d exceeds %d characters", i+1, maxAskUserQuestionRunes), nil)
		}
		id := strings.TrimSpace(raw.ID)
		if id == "" {
			id = fmt.Sprintf("q%d", i+1)
		}
		if _, dup := usedIDs[id]; dup {
			id = fmt.Sprintf("%s_%d", id, i+1)
		}
		usedIDs[id] = struct{}{}

		header := clipAskUserRunes(strings.TrimSpace(raw.Header), maxAskUserHeaderRunes)
		placeholder := clipAskUserRunes(strings.TrimSpace(raw.Placeholder), maxAskUserPlaceholderLen)

		if len(raw.Options) > maxAskUserOptions {
			return nil, toolError(ErrorInvalidArgument, AskUserToolName, fmt.Sprintf("question %d has more than %d options", i+1, maxAskUserOptions), nil)
		}
		opts := make([]hitl.QuestionOption, 0, len(raw.Options))
		seenLabels := make(map[string]struct{}, len(raw.Options))
		for _, opt := range raw.Options {
			label := clipAskUserRunes(strings.TrimSpace(opt.Label), maxAskUserLabelRunes)
			if label == "" {
				continue
			}
			key := strings.ToLower(label)
			if _, dup := seenLabels[key]; dup {
				continue
			}
			seenLabels[key] = struct{}{}
			opts = append(opts, hitl.QuestionOption{
				Label:       label,
				Description: clipAskUserRunes(strings.TrimSpace(opt.Description), maxAskUserDescRunes),
			})
		}

		items = append(items, hitl.QuestionItem{
			ID:          id,
			Header:      header,
			Question:    qText,
			Options:     opts,
			MultiSelect: raw.MultiSelect && len(opts) > 0,
			Placeholder: placeholder,
		})
	}
	return items, nil
}

func clipAskUserRunes(s string, maxRunes int) string {
	if maxRunes <= 0 || utf8.RuneCountInString(s) <= maxRunes {
		return s
	}
	runes := []rune(s)
	return string(runes[:maxRunes])
}
