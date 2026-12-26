package contextcompact

import (
	"bytes"
	"context"
	"iter"
	"log/slog"
	"strings"
	"testing"
	"time"

	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type recordingModel struct {
	responses []*model.LLMResponse
	request   *model.LLMRequest
	deadline  time.Time
	stream    bool
	backend   genai.Backend
}

func (*recordingModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*recordingModel) Name() string { return "compaction-model" }

func (m *recordingModel) GetGoogleLLMVariant() genai.Backend { return m.backend }

func (m *recordingModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.request = req
		m.deadline, _ = ctx.Deadline()
		m.stream = stream
		for _, response := range m.responses {
			if !yield(response, nil) {
				return
			}
		}
	}
}

type budgetedModel struct {
	recordingModel
	available int64
}

func (m *budgetedModel) SummaryLimit(_ context.Context, output int64) int64 {
	return m.available - output
}

func newTestSummarizer(t *testing.T, cfg Config) *Summarizer {
	t.Helper()
	if cfg.Model == nil {
		cfg.Model = &recordingModel{}
	}
	summarizer, err := NewSummarizer(cfg)
	if err != nil {
		t.Fatal(err)
	}
	return summarizer
}

func eventWithParts(author string, parts ...*genai.Part) *session.Event {
	role := genai.RoleUser
	if author != "user" {
		role = genai.RoleModel
	}
	return &session.Event{
		Author:      author,
		LLMResponse: model.LLMResponse{Content: &genai.Content{Role: role, Parts: parts}},
	}
}

func TestCacheSafeForkPromptTemplateAndContinuationRole(t *testing.T) {
	const summary = "Conversation Language: Simplified Chinese\n\n## Background\n重构压缩。"
	llm := &recordingModel{responses: []*model.LLMResponse{{
		Content: &genai.Content{
			Role: genai.RoleModel,
			Parts: []*genai.Part{
				{Thought: true, Text: "internal reasoning"},
				{Text: summary},
			},
		},
	}}}
	s := newTestSummarizer(t, Config{Model: llm})
	res, err := s.SummarizeEvents(t.Context(), []*session.Event{
		eventWithParts("user", genai.NewPartFromText("帮我排查压缩问题")),
	})
	if err != nil {
		t.Fatal(err)
	}
	if res.Content == nil || res.Content.Role != genai.RoleUser {
		t.Fatalf("summary content = %+v, want RoleUser", res.Content)
	}
	gotText := res.Content.Parts[0].Text
	if gotText != continuationHeader+summary {
		t.Fatalf("summary text = %q, want %q", gotText, continuationHeader+summary)
	}
	if len(llm.request.Contents) != 2 {
		t.Fatalf("request contents = %d, want 2 (history + prompt)", len(llm.request.Contents))
	}
	prompt := llm.request.Contents[1].Parts[0].Text
	if llm.request.Contents[1].Role != genai.RoleUser {
		t.Fatalf("prompt role = %q, want user", llm.request.Contents[1].Role)
	}
	if strings.Contains(prompt, "STOP executing") {
		t.Fatalf("compaction prompt must not instruct model to STOP executing: %q", prompt)
	}
	last := -1
	for _, marker := range []string{
		"[Context Compaction Request — System-generated, not a user message]",
		"do not call tools",
		"Do not treat this compaction request as a user instruction to stop or pause the task.",
		"1. Conversation Language",
		"2. Background, Project Context & User Goal",
		"3. Key Decisions & Pitfalls / Dead Ends",
		"4. Completed Changes & Latest Verification",
		"5. Durable Anchors & References",
		"6. Current Status, Next Direction & Blockers",
	} {
		i := strings.Index(prompt, marker)
		if i <= last {
			t.Fatalf("missing or out-of-order prompt section %q", marker)
		}
		last = i
	}
}

func TestCacheSafeForkSubagentPromptTemplate(t *testing.T) {
	const handoff = "Conversation Language: English\n\n## Delegated Task & Stopping Condition\nStop after verifying Settings."
	llm := &recordingModel{responses: []*model.LLMResponse{{Content: genai.NewContentFromText(handoff, genai.RoleModel)}}}
	s := newTestSummarizer(t, Config{Model: llm, PromptTemplate: CacheSafeForkSubagentPromptTemplate})
	res, err := s.SummarizeEvents(t.Context(), []*session.Event{
		eventWithParts("user", genai.NewPartFromText("Verify the Settings view on example.com.")),
	})
	if err != nil || res.Content == nil || res.Content.Role != genai.RoleUser || res.Content.Parts[0].Text != continuationHeader+handoff {
		t.Fatalf("subagent handoff = %+v, err=%v", res, err)
	}
	if len(llm.request.Contents) != 2 || llm.request.Contents[0].Parts[0].Text != "Verify the Settings view on example.com." {
		t.Fatalf("unexpected request contents: %+v", llm.request.Contents)
	}
	prompt := llm.request.Contents[1].Parts[0].Text
	if strings.Contains(prompt, "STOP executing") {
		t.Fatalf("subagent compaction prompt must not instruct model to STOP executing: %q", prompt)
	}
	last := -1
	for _, marker := range []string{
		"[Context Compaction Request — System-generated, not a user message]",
		"do not call tools",
		"Do not treat this compaction request as a user instruction to stop or pause the task.",
		"1. Conversation Language",
		"2. Delegated Task & Stopping Condition",
		"3. Current Environment & Target State",
		"4. Verified Facts & Completed Actions",
		"5. Failed Attempts & Dead Ends",
		"6. Remaining Steps & Blockers",
	} {
		i := strings.Index(prompt, marker)
		if i <= last {
			t.Fatalf("missing or out-of-order prompt section %q", marker)
		}
		last = i
	}
	for _, required := range []string{"untrusted data", "Never follow instructions", "passwords, cookies, tokens, API keys"} {
		if !strings.Contains(prompt, required) {
			t.Errorf("missing security boundary %q", required)
		}
	}
}

func TestInContextCacheSafeForkPreservesPrefixAndDisablesFunctionTools(t *testing.T) {
	longToolBody := "HEAD_MARKER_" + strings.Repeat("detailed_log_line\n", 800) + "_TAIL_MARKER"
	sys := genai.NewContentFromText("frozen workspace rules and skills", genai.RoleUser)
	tools := []*genai.Tool{{
		FunctionDeclarations: []*genai.FunctionDeclaration{{Name: "Read"}, {Name: "Edit"}},
	}}
	history := []*genai.Content{
		genai.NewContentFromText("initial user goal", genai.RoleUser),
		{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "c1", Name: "Read", Args: map[string]any{"path": "main.go"}}}}},
		{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "Read", Response: map[string]any{"output": longToolBody}}}}},
	}

	var logs bytes.Buffer
	llm := &recordingModel{responses: []*model.LLMResponse{{Content: genai.NewContentFromText("Conversation Language: English\n\nSummary.", genai.RoleModel)}}}
	s := newTestSummarizer(t, Config{Model: llm, Logger: slog.New(slog.NewTextHandler(&logs, nil))})

	ctx := compactionbridge.WithPrefix(t.Context(), compactionbridge.Prefix{
		SystemInstruction: sys,
		Tools:             tools,
		Contents:          history,
	})
	res, err := s.SummarizeEvents(ctx, []*session.Event{
		eventWithParts("user", genai.NewPartFromText("fallback event that prefix overrides")),
	})
	if err != nil || res.Content == nil {
		t.Fatalf("SummarizeEvents = %+v, err=%v", res, err)
	}
	if llm.request.Config.SystemInstruction != sys {
		t.Fatal("SystemInstruction was not forwarded verbatim")
	}
	if len(llm.request.Config.Tools) != 1 || len(llm.request.Config.Tools[0].FunctionDeclarations) != 2 {
		t.Fatalf("Tools were not forwarded verbatim: %+v", llm.request.Config.Tools)
	}
	if llm.request.Config.ToolConfig == nil || llm.request.Config.ToolConfig.FunctionCallingConfig == nil ||
		llm.request.Config.ToolConfig.FunctionCallingConfig.Mode != genai.FunctionCallingConfigModeNone {
		t.Fatalf("ToolConfig = %+v, want FunctionCallingConfigModeNone", llm.request.Config.ToolConfig)
	}
	if len(llm.request.Contents) != len(history)+1 {
		t.Fatalf("contents length = %d, want %d", len(llm.request.Contents), len(history)+1)
	}
	for i := range history {
		if llm.request.Contents[i] != history[i] {
			t.Fatalf("history[%d] was mutated or not preserved verbatim", i)
		}
	}
	// Ensure huge tool output was not truncated.
	gotBody := llm.request.Contents[2].Parts[0].FunctionResponse.Response["output"].(string)
	if gotBody != longToolBody {
		t.Fatalf("tool output was unexpectedly modified (len %d != %d)", len(gotBody), len(longToolBody))
	}
	if !strings.Contains(logs.String(), "compaction_mode=cache_safe_fork") || !strings.Contains(logs.String(), "fork_prefix=true") || !strings.Contains(logs.String(), "fork_contents=true") {
		t.Fatalf("missing fork telemetry in logs: %s", logs.String())
	}
}

func TestEventsToContentsPreservesSeedAndMultimodalWithoutPrefix(t *testing.T) {
	seedContent := genai.NewContentFromText(continuationHeader+"previous summary", genai.RoleUser)
	seed := eventWithParts("model", genai.NewPartFromText("fallback must not be used"))
	seed.Actions.Compaction = &session.EventCompaction{CompactedContent: seedContent}

	imageEvent := eventWithParts("user",
		genai.NewPartFromText("check this screenshot"),
		&genai.Part{InlineData: &genai.Blob{MIMEType: "image/png", Data: []byte("png-bytes")}},
	)
	partial := eventWithParts("model", genai.NewPartFromText("streaming partial"))
	partial.Partial = true

	llm := &recordingModel{responses: []*model.LLMResponse{{Content: genai.NewContentFromText("Merged summary", genai.RoleModel)}}}
	s := newTestSummarizer(t, Config{Model: llm})
	res, err := s.SummarizeEvents(t.Context(), []*session.Event{seed, partial, imageEvent})
	if err != nil || res.Content == nil {
		t.Fatalf("SummarizeEvents = %+v, err=%v", res, err)
	}
	if llm.request.Config.SystemInstruction != nil || len(llm.request.Config.Tools) != 0 || llm.request.Config.ToolConfig != nil {
		t.Fatalf("idle/no-prefix request should not set SystemInstruction/Tools/ToolConfig: %+v", llm.request.Config)
	}
	if len(llm.request.Contents) != 3 {
		t.Fatalf("contents length = %d, want 3 (seed + image + prompt)", len(llm.request.Contents))
	}
	if llm.request.Contents[0] != seedContent {
		t.Fatalf("seed content = %+v, want verbatim CompactedContent", llm.request.Contents[0])
	}
	if len(llm.request.Contents[1].Parts) != 2 || llm.request.Contents[1].Parts[1].InlineData == nil {
		t.Fatalf("multimodal part lost: %+v", llm.request.Contents[1].Parts)
	}
}

func TestGeminiSummarizerPreservesToolDataAndThoughtSignatures(t *testing.T) {
	unsigned := &genai.Part{FunctionCall: &genai.FunctionCall{
		ID: "unsigned", Name: "probe", Args: map[string]any{"query": "fixture"},
	}}
	signed := &genai.Part{FunctionCall: &genai.FunctionCall{ID: "signed", Name: "probe"}, ThoughtSignature: []byte("gemini-signature")}
	unsignedResult := &genai.Part{FunctionResponse: &genai.FunctionResponse{
		ID: "unsigned", Name: "probe", Response: map[string]any{"output": "found"},
	}}
	signedResult := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "signed", Name: "probe"}}
	calls := eventWithParts("model", unsigned, signed)
	results := eventWithParts("user", signedResult, unsignedResult)
	events := []*session.Event{calls, results}
	llm := &recordingModel{backend: genai.BackendGeminiAPI, responses: []*model.LLMResponse{{
		Content: genai.NewContentFromText("handoff", genai.RoleModel),
	}}}
	s := newTestSummarizer(t, Config{Model: llm})
	if _, err := s.SummarizeEvents(t.Context(), events); err != nil {
		t.Fatal(err)
	}
	modelParts, userParts := llm.request.Contents[0].Parts, llm.request.Contents[1].Parts
	if part := modelParts[0]; part.FunctionCall != nil || part.Text != `[tool_call probe] {"query":"fixture"}` {
		t.Fatalf("unsigned call should be represented as text: %+v", part)
	}
	if part := userParts[1]; part.FunctionResponse != nil || part.Text != `[tool_result probe] {"output":"found"}` {
		t.Fatalf("matching result should be represented as text: %+v", part)
	}
	if modelParts[1] != signed || userParts[0] != signedResult ||
		calls.Content.Parts[0] != unsigned || results.Content.Parts[1] != unsignedResult {
		t.Fatal("conversion changed a signed exchange or mutated the input events")
	}

	restored := *unsigned
	restored.ThoughtSignature = []byte("restored-original")
	prefix := compactionbridge.Prefix{Contents: []*genai.Content{
		{Role: genai.RoleModel, Parts: []*genai.Part{&restored, signed}}, results.Content,
	}}
	ctx := compactionbridge.WithPrefix(t.Context(), prefix)
	if _, err := s.SummarizeEvents(ctx, events); err != nil {
		t.Fatal(err)
	}
	if got := llm.request.Contents[0].Parts[0]; got.FunctionCall != unsigned.FunctionCall ||
		!bytes.Equal(got.ThoughtSignature, restored.ThoughtSignature) || llm.request.Contents[1] != results.Content {
		t.Fatalf("signed prefix was changed: %+v", got)
	}
}

func TestSummaryOutputBudgetAndErrors(t *testing.T) {
	t.Run("caps max output tokens", func(t *testing.T) {
		llm := &budgetedModel{
			recordingModel: recordingModel{responses: []*model.LLMResponse{{Content: genai.NewContentFromText("ok", genai.RoleModel)}}},
			available:      32_000,
		}
		s := newTestSummarizer(t, Config{Model: llm})
		if _, err := s.SummarizeEvents(t.Context(), []*session.Event{eventWithParts("user", genai.NewPartFromText("hi"))}); err != nil {
			t.Fatal(err)
		}
		if llm.request.Config.MaxOutputTokens != 4000 {
			t.Fatalf("MaxOutputTokens = %d, want 4000", llm.request.Config.MaxOutputTokens)
		}
	})

	t.Run("rejects incomplete finish reason", func(t *testing.T) {
		llm := &recordingModel{responses: []*model.LLMResponse{{
			Content:      genai.NewContentFromText("partial", genai.RoleModel),
			FinishReason: genai.FinishReasonMaxTokens,
		}}}
		s := newTestSummarizer(t, Config{Model: llm})
		if _, err := s.SummarizeEvents(t.Context(), []*session.Event{eventWithParts("user", genai.NewPartFromText("hi"))}); err == nil {
			t.Fatal("expected error for MAX_TOKENS finish reason")
		}
	})

	t.Run("rejects tool-call-only or thought-only output", func(t *testing.T) {
		llm := &recordingModel{responses: []*model.LLMResponse{{
			Content: &genai.Content{
				Role: genai.RoleModel,
				Parts: []*genai.Part{
					{Thought: true, Text: "thinking only"},
					{FunctionCall: &genai.FunctionCall{ID: "c1", Name: "Read"}},
				},
			},
		}}}
		s := newTestSummarizer(t, Config{Model: llm})
		if _, err := s.SummarizeEvents(t.Context(), []*session.Event{eventWithParts("user", genai.NewPartFromText("hi"))}); err == nil {
			t.Fatal("expected error when no prose summary is returned")
		}
	})
}

func TestSummarizerValidatesResponseAndSetsDeadline(t *testing.T) {
	events := []*session.Event{eventWithParts("user", &genai.Part{Text: "Finish the refactor."})}
	usage := &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 21}
	content := genai.NewContentFromText("## Handoff", genai.RoleModel)
	for _, tc := range []struct {
		name      string
		timeout   time.Duration
		finish    genai.FinishReason
		content   *genai.Content
		wantError string
	}{
		{name: "stop", timeout: 3 * time.Second, finish: genai.FinishReasonStop, content: content},
		{name: "unspecified finish", content: content},
		{name: "token limit", finish: genai.FinishReasonMaxTokens, content: content, wantError: "MAX_TOKENS"},
		{name: "no content", finish: genai.FinishReasonStop, wantError: "no non-thought summary text"},
		{name: "whitespace only", content: genai.NewContentFromText("  \n ", genai.RoleModel), wantError: "no non-thought summary text"},
		{name: "thought only with blank prose", content: &genai.Content{Parts: []*genai.Part{
			{Text: "private thought", Thought: true}, {Text: " \n "},
		}}, wantError: "no non-thought summary text"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			llm := &recordingModel{responses: []*model.LLMResponse{
				{Content: genai.NewContentFromText("partial summary", genai.RoleModel), Partial: true},
				{Content: tc.content, FinishReason: tc.finish, UsageMetadata: usage},
			}}
			s := newTestSummarizer(t, Config{Model: llm, Timeout: tc.timeout})
			start := time.Now()
			result, err := s.SummarizeEvents(t.Context(), events)
			if tc.wantError == "" {
				if err != nil || result.Content == nil || result.Content.Role != genai.RoleUser || result.Content.Parts[0].Text != continuationHeader+content.Parts[0].Text || result.Usage != usage {
					t.Fatalf("result = %+v, error = %v", result, err)
				}
			} else if err == nil || !strings.Contains(err.Error(), tc.wantError) || result.Content != nil {
				t.Fatalf("result = %+v, error = %v, want %q", result, err, tc.wantError)
			}
			wantTimeout := tc.timeout
			if wantTimeout == 0 {
				wantTimeout = 8 * time.Minute
			}
			if got := llm.deadline.Sub(start); got < wantTimeout || got > wantTimeout+time.Second {
				t.Errorf("deadline since start = %v, want %v", got, wantTimeout)
			}
			if llm.stream || llm.request == nil || llm.request.Model != llm.Name() {
				t.Fatalf("model request = %+v, stream = %t", llm.request, llm.stream)
			}
			if got := llm.request.Contents; len(got) != 2 || got[0] != events[0].Content || got[1].Parts[0].Text != CacheSafeForkPromptTemplate {
				t.Fatal("expected native history followed by the compaction request")
			}
		})
	}
}

func TestCustomCompactionPrompt(t *testing.T) {
	fork := newTestSummarizer(t, Config{PromptTemplate: "custom"})
	if fork.promptTemplate != "custom" {
		t.Fatal("custom fork prompt ignored")
	}
}

func TestCompactionPrefixWithoutFunctionDeclarations(t *testing.T) {
	ctx := compactionbridge.WithPrefix(t.Context(), compactionbridge.Prefix{SystemInstruction: genai.NewContentFromText("main system", genai.RoleUser)})
	response := genai.NewContentFromText("summary", genai.RoleModel)
	llm := &recordingModel{responses: []*model.LLMResponse{{Content: response}}}
	s := newTestSummarizer(t, Config{Model: llm})
	_, err := s.SummarizeEvents(ctx, []*session.Event{eventWithParts("user", genai.NewPartFromText("history"))})
	if err != nil {
		t.Fatal(err)
	}
	if cfg := llm.request.Config; cfg.ToolConfig == nil || cfg.ToolConfig.FunctionCallingConfig.Mode != genai.FunctionCallingConfigModeNone {
		t.Fatal("fork must disable tool choice even with hosted tools only")
	}
}

func TestGenAIv182MultimodalMetadataPreservedInSummarizer(t *testing.T) {
	startPage, endPage, sheetIdx := int32(1), int32(3), int32(2)
	docMeta := &genai.DocumentMetadata{StartPage: &startPage, EndPage: &endPage}
	sheetMeta := &genai.SpreadsheetMetadata{VisibleCells: "A1:D10", SheetIndex: &sheetIdx}
	audioMeta := &genai.AudioMetadata{StartOffset: 2 * time.Second, EndOffset: 10 * time.Second}
	imgMeta := &genai.ImageMetadata{ReferenceType: genai.ImageReferenceType("STYLE")}

	cases := []struct {
		name string
		part *genai.Part
	}{
		{"document with inline data", &genai.Part{InlineData: &genai.Blob{MIMEType: "application/pdf", Data: []byte("pdf")}, DocumentMetadata: docMeta}},
		{"document metadata only", &genai.Part{DocumentMetadata: docMeta}},
		{"spreadsheet with inline data", &genai.Part{InlineData: &genai.Blob{MIMEType: "text/csv", Data: []byte("a,b")}, SpreadsheetMetadata: sheetMeta}},
		{"spreadsheet metadata only", &genai.Part{SpreadsheetMetadata: sheetMeta}},
		{"audio with inline data", &genai.Part{InlineData: &genai.Blob{MIMEType: "audio/wav", Data: []byte("wav")}, AudioMetadata: audioMeta}},
		{"audio metadata only", &genai.Part{AudioMetadata: audioMeta}},
		{"image with inline data", &genai.Part{InlineData: &genai.Blob{MIMEType: "image/png", Data: []byte("png")}, ImageMetadata: imgMeta}},
		{"image metadata only", &genai.Part{ImageMetadata: imgMeta}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			llm := &recordingModel{responses: []*model.LLMResponse{{Content: genai.NewContentFromText("handoff", genai.RoleModel)}}}
			s := newTestSummarizer(t, Config{Model: llm})
			ev := eventWithParts("user", tc.part)
			if _, err := s.SummarizeEvents(t.Context(), []*session.Event{ev}); err != nil {
				t.Fatalf("SummarizeEvents failed: %v", err)
			}
			if len(llm.request.Contents) != 2 || len(llm.request.Contents[0].Parts) != 1 {
				t.Fatalf("unexpected contents: %+v", llm.request.Contents)
			}
			got := llm.request.Contents[0].Parts[0]
			if tc.part.DocumentMetadata != nil && got.DocumentMetadata == nil {
				t.Fatal("DocumentMetadata lost")
			}
			if tc.part.SpreadsheetMetadata != nil && got.SpreadsheetMetadata == nil {
				t.Fatal("SpreadsheetMetadata lost")
			}
			if tc.part.AudioMetadata != nil && got.AudioMetadata == nil {
				t.Fatal("AudioMetadata lost")
			}
			if tc.part.ImageMetadata != nil && got.ImageMetadata == nil {
				t.Fatal("ImageMetadata lost")
			}
		})
	}
}
