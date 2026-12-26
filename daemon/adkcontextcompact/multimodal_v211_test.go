package compactionbridge

import (
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/internal/llminternal"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestV211ContentsProcessorClonesMultimodalMetadata(t *testing.T) {
	startPage, endPage, sheetIdx := int32(1), int32(4), int32(2)
	docMeta := &genai.DocumentMetadata{StartPage: &startPage, EndPage: &endPage}
	sheetMeta := &genai.SpreadsheetMetadata{VisibleCells: "A1:C5", SheetIndex: &sheetIdx}
	audioMeta := &genai.AudioMetadata{StartOffset: time.Second, EndOffset: 5 * time.Second}
	imgMeta := &genai.ImageMetadata{ReferenceType: genai.ImageReferenceType("SUBJECT")}

	base := time.Date(2026, 12, 1, 12, 0, 0, 0, time.UTC)
	cases := []struct {
		name  string
		part  *genai.Part
		check func(t *testing.T, orig, got *genai.Part)
	}{
		{
			name: "document metadata only",
			part: &genai.Part{DocumentMetadata: docMeta},
			check: func(t *testing.T, orig, got *genai.Part) {
				if got.DocumentMetadata == nil || got.DocumentMetadata == orig.DocumentMetadata {
					t.Fatalf("DocumentMetadata nil or aliased: %p vs %p", got.DocumentMetadata, orig.DocumentMetadata)
				}
				if *got.DocumentMetadata.StartPage != 1 || *got.DocumentMetadata.EndPage != 4 {
					t.Fatalf("DocumentMetadata fields changed: %+v", got.DocumentMetadata)
				}
			},
		},
		{
			name: "spreadsheet metadata only",
			part: &genai.Part{SpreadsheetMetadata: sheetMeta},
			check: func(t *testing.T, orig, got *genai.Part) {
				if got.SpreadsheetMetadata == nil || got.SpreadsheetMetadata == orig.SpreadsheetMetadata {
					t.Fatalf("SpreadsheetMetadata nil or aliased")
				}
				if got.SpreadsheetMetadata.VisibleCells != "A1:C5" || *got.SpreadsheetMetadata.SheetIndex != 2 {
					t.Fatalf("SpreadsheetMetadata fields changed: %+v", got.SpreadsheetMetadata)
				}
			},
		},
		{
			name: "audio metadata only",
			part: &genai.Part{AudioMetadata: audioMeta},
			check: func(t *testing.T, orig, got *genai.Part) {
				if got.AudioMetadata == nil || got.AudioMetadata == orig.AudioMetadata {
					t.Fatalf("AudioMetadata nil or aliased")
				}
				if got.AudioMetadata.StartOffset != time.Second || got.AudioMetadata.EndOffset != 5*time.Second {
					t.Fatalf("AudioMetadata fields changed: %+v", got.AudioMetadata)
				}
			},
		},
		{
			name: "image metadata only",
			part: &genai.Part{ImageMetadata: imgMeta},
			check: func(t *testing.T, orig, got *genai.Part) {
				if got.ImageMetadata == nil || got.ImageMetadata == orig.ImageMetadata {
					t.Fatalf("ImageMetadata nil or aliased")
				}
				if got.ImageMetadata.ReferenceType != genai.ImageReferenceType("SUBJECT") {
					t.Fatalf("ImageMetadata fields changed: %+v", got.ImageMetadata)
				}
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			svc := session.InMemoryService()
			c, err := svc.Create(t.Context(), &session.CreateRequest{AppName: "app", UserID: "u1", SessionID: "s1"})
			if err != nil {
				t.Fatal(err)
			}
			ev := newTestEvent("mm", "inv-0", "user", "", "", base, &genai.Content{
				Role:  genai.RoleUser,
				Parts: []*genai.Part{tc.part},
			})
			if err := svc.AppendEvent(t.Context(), c.Session, ev); err != nil {
				t.Fatal(err)
			}
			var gotPart *genai.Part
			runWithCompact(t, svc, nil, "next", func(ic agent.InvocationContext, _ *model.LLMRequest) Result {
				var req model.LLMRequest
				for _, err := range llminternal.ContentsRequestProcessor(ic, &req, nil) {
					if err != nil {
						t.Fatalf("ContentsRequestProcessor: %v", err)
					}
				}
				if len(req.Contents) == 0 || len(req.Contents[0].Parts) == 0 {
					t.Fatalf("metadata-only part was dropped as empty: %+v", req.Contents)
				}
				gotPart = req.Contents[0].Parts[0]
				return Result{}
			})
			tc.check(t, tc.part, gotPart)
		})
	}
}
