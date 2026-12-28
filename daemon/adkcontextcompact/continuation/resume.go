package continuation

import (
	"bytes"
	"encoding/json"
	"errors"
	"slices"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/utils"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolauth"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/genai"
)

var errConfirmation = errors.New("tuka-harness: missing, ambiguous or already answered confirmation")

type resumeBatch struct {
	calls     *session.Event
	decisions map[string]*toolconfirmation.ToolConfirmation
}

// ValidateControl runs before AppendEvent. Rejected answers must not poison
// the checkpoint or obscure the next valid answer in recovery evidence.
func ValidateControl(ctx agent.InvocationContext, committed bool) error {
	batch, err := matchConfirmation(ctx, committed)
	if err != nil {
		return err
	}
	if batch != nil {
		return nil
	}
	if committed {
		return errConfirmation
	}
	// Legacy side chats may pass a detached control message after a
	// compaction. It may start a fresh generation but must never answer
	// an existing tool call. Only a verified confirmation can do that.
	ids := make(map[string]bool)
	for _, fr := range utils.FunctionResponses(ctx.UserContent()) {
		if fr.ID == "" || fr.Name == "" || ids[fr.ID] {
			return errConfirmation
		}
		ids[fr.ID] = true
	}
	for ev := range ctx.Session().Events().All() {
		for _, fc := range utils.FunctionCalls(ev.Content) {
			if ids[fc.ID] {
				return errConfirmation
			}
		}
	}
	return nil
}

func sameValue(a, b any) bool {
	want, err1 := json.Marshal(a)
	got, err2 := json.Marshal(b)
	return err1 == nil && err2 == nil && bytes.Equal(want, got)
}

// Only the registered ask_user tool can park and resume in Tuka. Credentials
// are managed by the host, never by a credential response from model history.
func matchConfirmation(ctx agent.InvocationContext, committed bool) (*resumeBatch, error) {
	responses := utils.FunctionResponses(ctx.UserContent())
	answers := map[string]*toolconfirmation.ToolConfirmation{}
	for _, fr := range responses {
		if fr.Name == toolauth.RequestCredentialFunctionCallName {
			return nil, errors.New("tuka-harness: unsupported credential response")
		}
		if fr.Name != toolconfirmation.FunctionCallName {
			continue
		}
		if fr.ID == "" || answers[fr.ID] != nil || fr.Response == nil {
			return nil, errConfirmation
		}
		data, err := json.Marshal(fr.Response)
		if v, ok := fr.Response["response"]; ok && len(fr.Response) == 1 {
			if encoded, ok := v.(string); ok {
				data = []byte(encoded)
			} else {
				data, err = json.Marshal(v)
			}
		}
		var answer *toolconfirmation.ToolConfirmation
		if err != nil || json.Unmarshal(data, &answer) != nil || answer == nil || !answer.Confirmed {
			return nil, errConfirmation
		}
		answers[fr.ID] = answer
	}
	if len(answers) == 0 {
		return nil, nil
	}
	a, ok := ctx.Agent().(*chatAgent)
	if !ok || len(answers) != len(ctx.UserContent().Parts) {
		return nil, errConfirmation
	}
	for _, part := range ctx.UserContent().Parts {
		if part == nil || part.FunctionResponse == nil || !sameValue(part, &genai.Part{FunctionResponse: part.FunctionResponse}) {
			return nil, errConfirmation
		}
	}

	// Locate the exact issued control, its original call and (only when
	// committed) one matching user input. No later model step may reuse it.
	events := ctx.Session().Events()
	var question *session.Event
	var answer *session.Event
	anchored := map[string]*genai.FunctionCall{}
	for ev := range events.All() {
		sameRun := ev.InvocationID == ctx.InvocationID() && ev.Branch == ctx.Branch() && ev.IsolationScope == ctx.IsolationScope()
		sameAgent := sameRun && ev.Author == a.Name() && !ev.Partial
		if question != nil && ev.Author == "user" {
			if !committed || answer != nil || !sameRun || ev.Partial || !sameValue(ev.Content, ctx.UserContent()) {
				return nil, errConfirmation
			}
			answer = ev
		} else if question != nil && sameAgent && ev.Content != nil && len(ev.Content.Parts) != 0 {
			return nil, errConfirmation
		}
		for _, fr := range utils.FunctionResponses(ev.Content) {
			if answers[fr.ID] != nil && ev != answer {
				return nil, errConfirmation
			}
		}
		for _, fc := range utils.FunctionCalls(ev.Content) {
			if answers[fc.ID] != nil {
				if !sameAgent || (question != nil && question != ev) || fc.Name != toolconfirmation.FunctionCallName || !slices.Contains(ev.LongRunningToolIDs, fc.ID) {
					return nil, errConfirmation
				}
				question = ev
			} else if question == nil && sameAgent {
				anchored[fc.ID] = fc
			}
		}
	}
	if question == nil || (answer != nil) != committed {
		return nil, errConfirmation
	}
	registered := false
	for _, t := range a.Tools {
		if t.Name() == "ask_user" {
			registered = true
			break
		}
	}
	if !registered {
		return nil, errConfirmation
	}
	batch := &resumeBatch{calls: &session.Event{}, decisions: map[string]*toolconfirmation.ToolConfirmation{}}
	batch.calls.Content = &genai.Content{Role: genai.RoleModel}
	for _, fc := range utils.FunctionCalls(question.Content) {
		decision := answers[fc.ID]
		if decision == nil {
			continue
		}
		delete(answers, fc.ID)
		if confirmation, ok := fc.Args["toolConfirmation"]; ok {
			// A persisted Tuka question carries a receipt (type + request
			// ID), never the text of the answer. Bind it before committing.
			var request toolconfirmation.ToolConfirmation
			encoded, err := json.Marshal(confirmation)
			if err != nil || json.Unmarshal(encoded, &request) != nil ||
				(request.Payload != nil && !sameValue(request.Payload, decision.Payload)) {
				return nil, errConfirmation
			}
		}
		wrapped, err := toolconfirmation.OriginalCallFrom(fc)
		if err != nil || wrapped == nil || wrapped.ID == "" || batch.decisions[wrapped.ID] != nil {
			return nil, errConfirmation
		}
		original := anchored[wrapped.ID]
		if original == nil || original.Name != "ask_user" || !sameValue(original, wrapped) {
			return nil, errConfirmation
		}
		batch.decisions[original.ID] = decision
		batch.calls.Content.Parts = append(batch.calls.Content.Parts, &genai.Part{FunctionCall: original})
	}
	if len(answers) != 0 {
		return nil, errConfirmation
	}
	return batch, nil
}

func (d *driver) start() (native.Action, error) {
	batch, err := matchConfirmation(d.ctx, true)
	if err != nil {
		return native.Action{}, err
	}
	if batch == nil {
		return d.engine.Advance(native.Input{Kind: "start"})
	}
	req := &model.LLMRequest{Tools: map[string]any{}}
	for _, t := range d.cfg.Tools {
		req.Tools[t.Name()] = t
	}
	input := native.Input{Kind: "resume"}
	for _, fc := range utils.FunctionCalls(batch.calls.Content) {
		input.Calls = append(input.Calls, native.Call{ID: fc.ID, Parallel: true})
	}
	a, err := d.engine.Advance(input)
	if err != nil {
		return native.Action{}, err
	}
	return d.dispatch(a, req, batch.calls, batch.decisions)
}
