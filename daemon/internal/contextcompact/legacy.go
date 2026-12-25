package contextcompact

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/genai"
)

func (s *Summarizer) summarizeLegacy(ctx context.Context, events []*session.Event) (result compaction.SummarizeResult, err error) {
	if len(events) == 0 {
		return compaction.SummarizeResult{}, nil
	}
	// Unlike cache-safe forks, the legacy transcript flattens PartMetadata.
	// Filter before flattening; unbound idle summaries omit private notices.
	if slices.ContainsFunc(events, asynctask.Internal) {
		events = slices.DeleteFunc(slices.Clone(events), func(e *session.Event) bool {
			return asynctask.Internal(e) && (e.Content == nil || len(asynctask.VisibleContents(ctx, []*genai.Content{e.Content})) == 0)
		})
	}
	start := time.Now()
	transcript, hasSeed, err := s.renderTranscript(events)
	if s.logger != nil {
		defer func() {
			attrs := []any{"compaction_mode", string(s.mode), "events", len(events), "has_seed", hasSeed,
				"duration", time.Since(start)}
			if err != nil {
				s.logger.Warn("context compaction failed", append(attrs, "error", err)...)
				return
			}
			s.logger.Info("context compaction summary generated",
				append(attrs, "transcript_chars", utf8.RuneCountInString(transcript))...)
		}()
	}
	if err != nil {
		return compaction.SummarizeResult{}, err
	}

	ctx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	prompt := strings.Replace(s.promptTemplate, ConversationHistoryPlaceholder, transcript, 1)
	request := &model.LLMRequest{
		Model:    s.model.Name(),
		Contents: []*genai.Content{genai.NewContentFromText(prompt, genai.RoleUser)},
	}
	// Re-render from the original events, never slice through the seed or a
	// serialized tool field. Include the template and opaque overhead in every probe.
	if estimator, ok := s.model.(interface {
		SummaryLimit(context.Context, int64) int64
		EstimateBudget(context.Context, *model.LLMRequest) (int, error)
	}); ok {
		if available := estimator.SummaryLimit(ctx, 0); available >= 0 {
			output := min(int64(8192), available/8)
			if output <= 0 {
				return result, fmt.Errorf("no budget for summary output")
			}
			request.Config = &genai.GenerateContentConfig{MaxOutputTokens: int32(output)}
			limit := estimator.SummaryLimit(ctx, output)
			bounded := *s
			for attempt := 0; ; attempt++ {
				used, measureErr := estimator.EstimateBudget(ctx, request)
				if measureErr != nil {
					return result, measureErr
				}
				if int64(used) <= limit {
					break
				}
				if attempt >= 6 || limit <= 0 {
					return result, fmt.Errorf("summary input exceeds %d tokens", limit)
				}
				bounded.maxTranscriptChars = int(float64(utf8.RuneCountInString(transcript)) * float64(limit) / float64(used) * 0.95)
				if bounded.maxTranscriptChars <= 0 {
					return result, fmt.Errorf("no budget for summary input")
				}
				transcript, _, err = bounded.renderTranscript(events)
				if err != nil {
					return result, err
				}
				request.Contents[0].Parts[0].Text = strings.Replace(s.promptTemplate, ConversationHistoryPlaceholder, transcript, 1)
			}
		}
	}
	for response, err := range s.model.GenerateContent(ctx, request, false) {
		if err != nil {
			return compaction.SummarizeResult{}, fmt.Errorf("compaction model call: %w", err)
		}
		if response == nil || response.Partial {
			continue
		}
		result.Usage = response.UsageMetadata
		if reason := response.FinishReason; reason != "" && reason != genai.FinishReasonStop {
			return result, fmt.Errorf("compaction summary is incomplete (finish reason %q)", reason)
		}
		if hasProse(proseParts(response.Content)) {
			result.Content = response.Content
			return result, nil
		}
	}
	return result, fmt.Errorf("compaction model returned no non-thought summary text")
}

type transcriptLine struct {
	prefix  string
	text    string
	toolMap map[string]any
}

func (s *Summarizer) renderTranscript(events []*session.Event) (string, bool, error) {
	var seeds []string
	var lines []transcriptLine
	for _, event := range events {
		if event == nil {
			continue
		}
		if seed := event.Actions.Compaction; seed != nil {
			text := proseParts(seed.CompactedContent)
			if !hasProse(text) {
				text = proseParts(event.Content)
			}
			if !hasProse(text) {
				continue
			}
			seeds = append(seeds, previousOpen+"\n"+strings.Join(text, "\n")+"\n"+previousClose+"\n")
			continue
		}
		lines = appendRecentLines(lines, event)
	}

	seedText := strings.Join(seeds, "")
	hasSeed := len(seeds) > 0
	seedChars := utf8.RuneCountInString(seedText)
	wrapperOverhead := len(recentOpen) + 1 + len(recentClose)
	lineOverhead := 0
	for _, line := range lines {
		lineOverhead += utf8.RuneCountInString(line.prefix) + 1
	}

	recent, sizes, err := renderRecent(lines, s.maxToolContentChars)
	if err != nil {
		return "", hasSeed, err
	}
	budget := s.maxTranscriptChars
	size := seedChars + wrapperOverhead + utf8.RuneCountInString(recent)
	if budget > 0 && size > budget {
		remaining := budget - seedChars - wrapperOverhead - lineOverhead
		if remaining > 0 && len(lines) > 0 {
			cap := sharedCap(sizes, remaining)
			recent, _, err = renderRecent(lines, cap)
			if err != nil {
				return "", hasSeed, err
			}
			size = seedChars + wrapperOverhead + utf8.RuneCountInString(recent)
		}
		if size > budget {
			return "", hasSeed, fmt.Errorf("compaction transcript requires %d characters with the previous summary intact (%d summary characters including wrappers), limit %d", size, seedChars, budget)
		}
	}

	return seedText + recentOpen + "\n" + recent + recentClose, hasSeed, nil
}

func appendRecentLines(lines []transcriptLine, event *session.Event) []transcriptLine {
	content := event.Content
	if content == nil {
		return lines
	}
	author := event.Author
	if author == "" {
		author = content.Role
	}
	if author == "" {
		author = "unknown"
	}
	prefix := escapeLines(author) + ": "
	for _, part := range content.Parts {
		if part == nil || part.Thought {
			continue
		}
		if part.Text != "" {
			lines = append(lines, transcriptLine{prefix: prefix, text: escapeLines(part.Text)})
		}
		if call := part.FunctionCall; call != nil {
			lines = append(lines, transcriptLine{
				prefix: prefix + "call " + escapeLines(call.Name) + " ", text: "{}", toolMap: call.Args,
			})
		}
		if response := part.FunctionResponse; response != nil {
			lines = append(lines, transcriptLine{
				prefix: prefix + "result " + escapeLines(response.Name) + " ", text: "{}", toolMap: response.Response,
			})
			for _, media := range response.Parts {
				if media == nil {
					continue
				}
				if media.InlineData != nil {
					lines = append(lines, transcriptLine{prefix: prefix + attachmentLabel(media.InlineData.MIMEType, "inline data")})
				}
				if media.FileData != nil {
					lines = append(lines, transcriptLine{prefix: prefix + attachmentLabel(media.FileData.MIMEType, "file")})
				}
			}
		}
		switch {
		case part.InlineData != nil:
			lines = append(lines, transcriptLine{prefix: prefix + attachmentLabel(part.InlineData.MIMEType, "inline data")})
		case part.FileData != nil:
			lines = append(lines, transcriptLine{prefix: prefix + attachmentLabel(part.FileData.MIMEType, "file")})
		case part.ExecutableCode != nil:
			lines = append(lines, transcriptLine{prefix: prefix + "[executable code]"})
		case part.CodeExecutionResult != nil:
			lines = append(lines, transcriptLine{prefix: prefix + "[code execution result]"})
		}
	}
	return lines
}

func attachmentLabel(mimeType, fallback string) string {
	if mimeType == "" {
		mimeType = fallback
	}
	return "[" + truncateMiddle(escapeLines(mimeType), 128) + " attachment]"
}

// renderRecent returns the labeled lines and the sizes of their variable
// payloads so the second pass can account for labels and attachments exactly.
func renderRecent(lines []transcriptLine, limit int) (string, []int, error) {
	var recent strings.Builder
	sizes := make([]int, 0, len(lines))
	for _, line := range lines {
		text := truncateMiddle(line.text, limit)
		if line.toolMap != nil {
			var err error
			text, err = renderToolMap(line.toolMap, limit)
			if err != nil {
				return "", nil, fmt.Errorf("encode compaction tool payload: %w", err)
			}
		}
		sizes = append(sizes, utf8.RuneCountInString(text))
		recent.WriteString(line.prefix)
		recent.WriteString(text)
		recent.WriteByte('\n')
	}
	return recent.String(), sizes, nil
}

var escapedLines = strings.NewReplacer(
	"\r\n", `\n`, "\r", `\r`, "\n", `\n`, "\v", `\v`, "\f", `\f`,
	"\u0085", `\u0085`, "\u2028", `\u2028`, "\u2029", `\u2029`,
	recentOpen, "&lt;recent_events&gt;", recentClose, "&lt;/recent_events&gt;",
	previousOpen, "&lt;previous_compaction_summary&gt;", previousClose, "&lt;/previous_compaction_summary&gt;",
)

func escapeLines(text string) string {
	return escapedLines.Replace(text)
}

// sharedCap allocates room evenly to the largest items, reusing any room
// that smaller items do not need. The caller accounts for fixed overhead.
func sharedCap(sizes []int, room int) int {
	slices.Sort(sizes)
	for i, size := range sizes {
		share := room / (len(sizes) - i)
		if size > share {
			return max(1, share)
		}
		room -= size
	}
	return max(1, room)
}

func renderToolMap(fields map[string]any, limit int) (string, error) {
	keys := slices.Sorted(maps.Keys(fields))
	values := make([]string, len(keys))
	sizes := make([]int, len(keys))
	overhead := 2 + max(0, len(keys)-1)
	valueChars := 0
	for i, key := range keys {
		value, err := json.Marshal(fields[key])
		if err != nil {
			return "", err
		}
		encodedKey, _ := json.Marshal(key)
		keys[i] = escapeLines(string(encodedKey))
		values[i] = escapeLines(string(value))
		sizes[i] = utf8.RuneCountInString(values[i])
		overhead += utf8.RuneCountInString(keys[i]) + 1
		valueChars += sizes[i]
	}

	valueCap := limit
	const shortValueChars = 256
	reserveShort := false
	if limit > 0 && overhead+valueChars > limit {
		room := limit - overhead
		var large []int
		for _, size := range sizes {
			if size <= shortValueChars {
				room -= size
			} else {
				large = append(large, size)
			}
		}
		// Reserve short values such as paths and statuses before sharing
		// the remaining space between large fields like stdout and content.
		reserveShort = len(large) > 0 && room >= 40*len(large)
		if reserveShort {
			valueCap = sharedCap(large, room)
		} else {
			valueCap = sharedCap(slices.Clone(sizes), limit-overhead)
		}
	}
	var payload strings.Builder
	payload.WriteByte('{')
	for i, key := range keys {
		if i > 0 {
			payload.WriteByte(',')
		}
		payload.WriteString(key)
		payload.WriteByte(':')
		value := values[i]
		if !reserveShort || sizes[i] > shortValueChars {
			value = truncateMiddle(value, valueCap)
		}
		payload.WriteString(value)
	}
	payload.WriteByte('}')
	return truncateMiddle(payload.String(), limit), nil
}

// The limit includes the marker. If the full marker itself cannot fit, the
// caller can report an exhausted transcript budget instead of losing the line.
func truncateMiddle(text string, limit int) string {
	if limit <= 0 || utf8.RuneCountInString(text) <= limit {
		return text
	}
	runes := []rune(text)
	kept := limit
	for {
		marker := fmt.Sprintf("... [truncated %d chars] ...", len(runes)-kept)
		if kept+len(marker) <= limit || kept == 0 {
			head := (kept*55 + 50) / 100
			tail := kept - head
			return string(runes[:head]) + marker + string(runes[len(runes)-tail:])
		}
		kept = max(0, limit-len(marker))
	}
}
