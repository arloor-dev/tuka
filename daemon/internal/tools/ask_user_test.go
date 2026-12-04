package tools

import (
	"testing"
)

func TestValidateAskUserInput(t *testing.T) {
	if _, err := validateAskUserInput(AskUserInput{}); err == nil {
		t.Fatal("expected error for empty questions")
	}

	tooMany := make([]AskUserQuestionInput, maxAskUserQuestions+1)
	for i := range tooMany {
		tooMany[i] = AskUserQuestionInput{Question: "Q"}
	}
	if _, err := validateAskUserInput(AskUserInput{Questions: tooMany}); err == nil {
		t.Fatal("expected error for >4 questions")
	}

	items, err := validateAskUserInput(AskUserInput{
		Questions: []AskUserQuestionInput{
			{
				Header:   "Framework",
				Question: "Which UI toolkit?",
				Options: []AskUserOptionInput{
					{Label: "GPUI (Recommended)", Description: "Native speed"},
					{Label: "GPUI (Recommended)", Description: "Duplicate ignored"},
					{Label: "WebView"},
				},
				MultiSelect: true,
			},
			{
				ID:          "q1",
				Question:    "Any extra notes?",
				MultiSelect: true, // No options => coerced to false
			},
		},
	})
	if err != nil {
		t.Fatalf("unexpected validation error: %v", err)
	}
	if len(items) != 2 {
		t.Fatalf("expected 2 items, got %d", len(items))
	}
	if items[0].ID != "q1" || len(items[0].Options) != 2 || !items[0].MultiSelect {
		t.Fatalf("unexpected first item: %+v", items[0])
	}
	if items[1].ID != "q1_2" || items[1].MultiSelect {
		t.Fatalf("unexpected second item (expected deduped ID and multiSelect=false): %+v", items[1])
	}
}
