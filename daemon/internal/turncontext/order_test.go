package turncontext

import (
	"reflect"
	"slices"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/genai"
)

type invocation struct{ agent.InvocationContext }

func (invocation) InvocationID() string { return "new" }

func TestForModelReplaysOnlyPairedContext(t *testing.T) {
	original := genai.NewContentFromText("question", genai.RoleUser)
	original.Parts[0].PartMetadata = map[string]any{"other": true}
	input, err := MarkInput(invocation{}, original)
	if err != nil || marker(input, inputKey) != "new" || input.Parts[0].PartMetadata["other"] != true || len(original.Parts[0].PartMetadata) != 1 {
		t.Fatal("input marker did not preserve the caller's metadata")
	}
	memory, catalog := BeforeInput("new", "memory"), BeforeInput("new", "catalog")
	workspace := BeforeInput("new", "workspace")
	image := &genai.Part{InlineData: &genai.Blob{Data: []byte("image")}}
	steer := genai.NewPartFromText("steering")
	workspace.Parts = append(workspace.Parts, image, steer)
	legacy := genai.NewContentFromText("[Tuka memory snapshot]", genai.RoleUser)
	result := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{Name: "tool"}}}}
	if got, _ := MarkInput(invocation{}, result); got != nil {
		t.Fatal("tool result was marked as input")
	}
	stored := []*genai.Content{original, legacy, input, memory, catalog, workspace, result, legacy}
	before := slices.Clone(stored)
	got := ForModel(stored)
	if !slices.Equal(got[:4], []*genai.Content{original, legacy, memory, catalog}) || len(got[4].Parts) != 1 || got[4].Parts[0] != workspace.Parts[0] ||
		!slices.Equal(got[5].Parts, []*genai.Part{input.Parts[0], image, steer}) || !slices.Equal(got[6:], stored[6:]) {
		t.Fatal("snapshot order, temporary parts or tool boundary changed")
	}
	if !slices.Equal(stored, before) || len(input.Parts) != 1 || len(workspace.Parts) != 3 || !reflect.DeepEqual(ForModel(stored), got) || !reflect.DeepEqual(ForModel(got), got) {
		t.Fatal("replay changed the source or produced different content")
	}
	for _, history := range [][]*genai.Content{
		{original, memory}, {input, legacy}, {memory, input}, {input, BeforeInput("old", "other"), memory}, {input, result, memory}, {input, nil, memory},
	} {
		want := slices.Clone(history)
		if !slices.Equal(ForModel(history), want) {
			t.Fatal("reordered unpaired context")
		}
	}
}
