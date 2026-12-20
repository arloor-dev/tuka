package resilience

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

const (
	// RepetitionLoopReason marks a retryable provider_protocol_error emitted
	// when a model stream gets stuck repeating the same text or thinking unit.
	RepetitionLoopReason = "repetition_loop"

	defaultRepetitionWindowRunes         = 4096
	defaultRepetitionMinUnitRunes        = 16
	defaultRepetitionMaxUnitRunes        = 600
	defaultRepetitionLongUnitRunes       = 24
	defaultRepetitionMinRepeats          = 5
	defaultRepetitionShortUnitMinRepeats = 8
	defaultRepetitionMinAlnumRunes       = 8
	defaultRepetitionMinDistinctRunes    = 3
	defaultRepetitionCheckStride         = 32
	defaultRepetitionSampleRunes         = 120
)

// RepetitionMatch describes a detected consecutive repetition loop at the tail
// of a model text or thinking stream.
type RepetitionMatch struct {
	StreamKind string
	UnitRunes  int
	Repeats    int
	Sample     string
}

// RepetitionEvent reports a stream aborted by RepetitionGuardBackend.
type RepetitionEvent struct {
	Provider   string
	Model      string
	ResponseID string
	Match      RepetitionMatch
}

// RepetitionGuardConfig tunes the rolling-window repetition detector.
// Zero values use conservative defaults designed to catch degenerate LLM loops
// quickly without tripping on legitimate prose, tables, or fenced code blocks.
type RepetitionGuardConfig struct {
	WindowRunes         int
	MinUnitRunes        int
	MaxUnitRunes        int
	LongUnitRunes       int
	MinRepeats          int
	ShortUnitMinRepeats int
	MinAlnumRunes       int
	MinDistinctRunes    int
	OnDetected          func(RepetitionEvent)
}

// RepetitionGuardBackend inspects streamed text and thinking deltas from an
// underlying LLMBackend. When a degenerate repetition loop is detected outside
// fenced code blocks, it immediately cancels the attempt context to stop the
// upstream HTTP stream and yields a retryable contracts.Error so an outer
// RetryBackend can emit response_reset and retry cleanly.
type RepetitionGuardBackend struct {
	backend tukamodel.LLMBackend
	cfg     RepetitionGuardConfig
}

var (
	_ tukamodel.LLMBackend            = (*RepetitionGuardBackend)(nil)
	_ tukamodel.PromptInputNormalizer = (*RepetitionGuardBackend)(nil)
)

func NewRepetitionGuardBackend(backend tukamodel.LLMBackend, cfg RepetitionGuardConfig) (*RepetitionGuardBackend, error) {
	if backend == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "repetition guard backend is required", nil)
	}
	cfg = normalizeRepetitionGuardConfig(cfg)
	return &RepetitionGuardBackend{backend: backend, cfg: cfg}, nil
}

func normalizeRepetitionGuardConfig(cfg RepetitionGuardConfig) RepetitionGuardConfig {
	if cfg.WindowRunes <= 0 {
		cfg.WindowRunes = defaultRepetitionWindowRunes
	}
	if cfg.MinUnitRunes <= 0 {
		cfg.MinUnitRunes = defaultRepetitionMinUnitRunes
	}
	if cfg.MaxUnitRunes <= 0 {
		cfg.MaxUnitRunes = defaultRepetitionMaxUnitRunes
	}
	if cfg.MaxUnitRunes < cfg.MinUnitRunes {
		cfg.MaxUnitRunes = cfg.MinUnitRunes
	}
	if cfg.LongUnitRunes <= 0 {
		cfg.LongUnitRunes = defaultRepetitionLongUnitRunes
	}
	if cfg.LongUnitRunes < cfg.MinUnitRunes {
		cfg.LongUnitRunes = cfg.MinUnitRunes
	}
	if cfg.MinRepeats <= 0 {
		cfg.MinRepeats = defaultRepetitionMinRepeats
	}
	if cfg.ShortUnitMinRepeats <= 0 {
		cfg.ShortUnitMinRepeats = defaultRepetitionShortUnitMinRepeats
	}
	if cfg.ShortUnitMinRepeats < cfg.MinRepeats {
		cfg.ShortUnitMinRepeats = cfg.MinRepeats
	}
	if cfg.MinAlnumRunes <= 0 {
		cfg.MinAlnumRunes = defaultRepetitionMinAlnumRunes
	}
	if cfg.MinDistinctRunes <= 0 {
		cfg.MinDistinctRunes = defaultRepetitionMinDistinctRunes
	}
	minNeededWindow := cfg.MaxUnitRunes * cfg.MinRepeats
	if shortNeeded := (cfg.LongUnitRunes - 1) * cfg.ShortUnitMinRepeats; shortNeeded > minNeededWindow {
		minNeededWindow = shortNeeded
	}
	if cfg.WindowRunes < minNeededWindow {
		cfg.WindowRunes = minNeededWindow
	}
	return cfg
}

// IsRepetitionLoopError reports whether err is a repetition-loop abort produced
// by RepetitionGuardBackend.
func IsRepetitionLoopError(err error) bool {
	var target *contracts.Error
	if !errors.As(err, &target) || target == nil || target.Details == nil {
		return false
	}
	reason, _ := target.Details["reason"].(string)
	return reason == RepetitionLoopReason
}

func (b *RepetitionGuardBackend) ID() string                   { return b.backend.ID() }
func (b *RepetitionGuardBackend) Kind() tukamodel.BackendKind  { return b.backend.Kind() }
func (b *RepetitionGuardBackend) Unwrap() tukamodel.LLMBackend { return b.backend }

func (b *RepetitionGuardBackend) DiscoverModels(ctx context.Context) ([]tukamodel.ModelDescriptor, error) {
	return b.backend.DiscoverModels(ctx)
}

func (b *RepetitionGuardBackend) Capabilities(ctx context.Context, model string) (tukamodel.Capabilities, error) {
	return b.backend.Capabilities(ctx, model)
}

// PromptInput forwards provider-side prompt pruning through the guard wrapper.
func (b *RepetitionGuardBackend) PromptInput(req tukamodel.Request) (tukamodel.Request, error) {
	if p, ok := b.backend.(tukamodel.PromptInputNormalizer); ok {
		return p.PromptInput(req)
	}
	return req, nil
}

func (b *RepetitionGuardBackend) Stream(ctx context.Context, request tukamodel.Request) (tukamodel.EventStream, error) {
	attemptCtx, cancelAttempt := context.WithCancel(ctx)
	stream, err := b.backend.Stream(attemptCtx, request)
	if err != nil {
		cancelAttempt()
		return nil, err
	}
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		defer cancelAttempt()
		textDetector := newStreamRepetitionDetector("text", b.cfg)
		thinkingDetector := newStreamRepetitionDetector("thinking", b.cfg)
		responseID := ""
		modelName := request.Model

		for event, streamErr := range stream {
			if streamErr != nil {
				yield(tukamodel.StreamEvent{}, streamErr)
				return
			}
			switch event.Type {
			case tukamodel.EventResponseStart:
				responseID = event.ResponseID
				if event.Model != "" {
					modelName = event.Model
				}
				textDetector.reset()
				thinkingDetector.reset()
			case tukamodel.EventResponseReset:
				responseID = ""
				textDetector.reset()
				thinkingDetector.reset()
			case tukamodel.EventTextStart, tukamodel.EventTextEnd:
				textDetector.reset()
			case tukamodel.EventThinkingStart, tukamodel.EventThinkingEnd:
				thinkingDetector.reset()
			case tukamodel.EventToolCallStart:
				textDetector.reset()
				thinkingDetector.reset()
			case tukamodel.EventTextDelta:
				if match, detected := textDetector.feed(event.Delta); detected {
					cancelAttempt()
					if b.cfg.OnDetected != nil {
						b.cfg.OnDetected(RepetitionEvent{
							Provider:   b.backend.ID(),
							Model:      modelName,
							ResponseID: responseID,
							Match:      match,
						})
					}
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code:      contracts.ErrProviderProtocol,
						Message:   fmt.Sprintf("%s stream entered a repetition loop", b.backend.ID()),
						Retryable: true,
						Details: map[string]any{
							"reason":      RepetitionLoopReason,
							"stream_kind": match.StreamKind,
							"unit_runes":  match.UnitRunes,
							"repeats":     match.Repeats,
						},
					})
					return
				}
			case tukamodel.EventThinkingDelta:
				if match, detected := thinkingDetector.feed(event.Delta); detected {
					cancelAttempt()
					if b.cfg.OnDetected != nil {
						b.cfg.OnDetected(RepetitionEvent{
							Provider:   b.backend.ID(),
							Model:      modelName,
							ResponseID: responseID,
							Match:      match,
						})
					}
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code:      contracts.ErrProviderProtocol,
						Message:   fmt.Sprintf("%s stream entered a repetition loop", b.backend.ID()),
						Retryable: true,
						Details: map[string]any{
							"reason":      RepetitionLoopReason,
							"stream_kind": match.StreamKind,
							"unit_runes":  match.UnitRunes,
							"repeats":     match.Repeats,
						},
					})
					return
				}
			}
			if !yield(event, nil) {
				return
			}
		}
	}, nil
}

type streamRepetitionDetector struct {
	kind       string
	cfg        RepetitionGuardConfig
	buf        []rune
	sinceCheck int

	// Fenced code block tracking (CommonMark ``` / ~~~ fences).
	inFence   bool
	fenceChar rune
	fenceLen  int
	lineBuf   []rune
	lineOver  bool
}

func newStreamRepetitionDetector(kind string, cfg RepetitionGuardConfig) *streamRepetitionDetector {
	return &streamRepetitionDetector{
		kind: kind,
		cfg:  cfg,
	}
}

func (d *streamRepetitionDetector) reset() {
	d.buf = d.buf[:0]
	d.sinceCheck = 0
	d.inFence = false
	d.fenceChar = 0
	d.fenceLen = 0
	d.lineBuf = d.lineBuf[:0]
	d.lineOver = false
}

func (d *streamRepetitionDetector) feed(delta string) (RepetitionMatch, bool) {
	if delta == "" {
		return RepetitionMatch{}, false
	}
	sawNewline := false
	for _, r := range delta {
		if r == '\r' {
			continue
		}
		wasInFence := d.inFence
		if r == '\n' {
			sawNewline = true
			line := ""
			if !d.lineOver {
				line = string(d.lineBuf)
			}
			d.lineBuf = d.lineBuf[:0]
			d.lineOver = false

			if !wasInFence {
				if fc, fl, ok := parseOpeningFence(line); ok {
					d.inFence = true
					d.fenceChar = fc
					d.fenceLen = fl
					d.buf = d.buf[:0]
					d.sinceCheck = 0
					continue
				}
				d.appendRune(r)
				if match, ok := d.detect(); ok {
					return match, true
				}
				d.sinceCheck = 0
			} else {
				if isClosingFence(line, d.fenceChar, d.fenceLen) {
					d.inFence = false
					d.fenceChar = 0
					d.fenceLen = 0
					d.buf = d.buf[:0]
					d.sinceCheck = 0
				}
			}
			continue
		}

		if len(d.lineBuf) < 128 {
			d.lineBuf = append(d.lineBuf, r)
		} else {
			d.lineOver = true
		}

		if !wasInFence {
			d.appendRune(r)
			if d.sinceCheck >= defaultRepetitionCheckStride {
				if match, ok := d.detect(); ok {
					return match, true
				}
				d.sinceCheck = 0
			}
		}
	}
	if !d.inFence && !sawNewline && d.sinceCheck >= defaultRepetitionCheckStride {
		if match, ok := d.detect(); ok {
			return match, true
		}
		d.sinceCheck = 0
	}
	return RepetitionMatch{}, false
}

func (d *streamRepetitionDetector) appendRune(r rune) {
	d.buf = append(d.buf, r)
	d.sinceCheck++
	if len(d.buf) > d.cfg.WindowRunes+d.cfg.WindowRunes/2 {
		keep := d.cfg.WindowRunes
		copy(d.buf, d.buf[len(d.buf)-keep:])
		d.buf = d.buf[:keep]
	}
}

func (d *streamRepetitionDetector) detect() (RepetitionMatch, bool) {
	n := len(d.buf)
	minBuf := min(d.cfg.LongUnitRunes*d.cfg.MinRepeats, d.cfg.MinUnitRunes*d.cfg.ShortUnitMinRepeats)
	if n < minBuf {
		return RepetitionMatch{}, false
	}
	maxL := min(d.cfg.MaxUnitRunes, n/d.cfg.MinRepeats)
	for unitLen := d.cfg.MinUnitRunes; unitLen <= maxL; unitLen++ {
		reqRepeats := d.cfg.MinRepeats
		if unitLen < d.cfg.LongUnitRunes {
			reqRepeats = d.cfg.ShortUnitMinRepeats
		}
		if n < unitLen*reqRepeats {
			continue
		}
		// Fast 2-rune pre-filter across the last two copies before slice comparison.
		if d.buf[n-1] != d.buf[n-1-unitLen] || d.buf[n-unitLen] != d.buf[n-2*unitLen] {
			continue
		}
		unit := d.buf[n-unitLen : n]
		matched := true
		for k := 1; k < reqRepeats; k++ {
			start := n - (k+1)*unitLen
			if !slices.Equal(d.buf[start:start+unitLen], unit) {
				matched = false
				break
			}
		}
		if !matched {
			continue
		}
		if !hasSubstantiveContent(unit, d.cfg.MinAlnumRunes, d.cfg.MinDistinctRunes) {
			continue
		}
		// Count total consecutive repeats present in the window for diagnostics.
		repeats := reqRepeats
		for start := n - (repeats+1)*unitLen; start >= 0; start -= unitLen {
			if !slices.Equal(d.buf[start:start+unitLen], unit) {
				break
			}
			repeats++
		}
		return RepetitionMatch{
			StreamKind: d.kind,
			UnitRunes:  unitLen,
			Repeats:    repeats,
			Sample:     compactSample(unit, defaultRepetitionSampleRunes),
		}, true
	}
	return RepetitionMatch{}, false
}

func hasSubstantiveContent(unit []rune, minAlnum, minDistinct int) bool {
	alnum := 0
	seen := make(map[rune]struct{}, minDistinct+4)
	for _, r := range unit {
		if unicode.IsSpace(r) {
			continue
		}
		if unicode.IsLetter(r) || unicode.IsDigit(r) {
			alnum++
		}
		if len(seen) < minDistinct {
			seen[r] = struct{}{}
		}
		if alnum >= minAlnum && len(seen) >= minDistinct {
			return true
		}
	}
	return alnum >= minAlnum && len(seen) >= minDistinct
}

func compactSample(unit []rune, maxRunes int) string {
	text := strings.TrimSpace(string(unit))
	text = strings.ReplaceAll(text, "\n", `\n`)
	runes := []rune(text)
	if len(runes) <= maxRunes {
		return text
	}
	return string(runes[:maxRunes]) + "…"
}

func parseOpeningFence(line string) (rune, int, bool) {
	i := 0
	for i < len(line) && i < 3 && line[i] == ' ' {
		i++
	}
	if i >= len(line) {
		return 0, 0, false
	}
	ch := rune(line[i])
	if ch != '`' && ch != '~' {
		return 0, 0, false
	}
	count := 0
	for i < len(line) && rune(line[i]) == ch {
		count++
		i++
	}
	if count < 3 {
		return 0, 0, false
	}
	// Backtick info strings cannot contain backticks in CommonMark.
	if ch == '`' && strings.ContainsRune(line[i:], '`') {
		return 0, 0, false
	}
	return ch, count, true
}

func isClosingFence(line string, fenceChar rune, minLen int) bool {
	i := 0
	for i < len(line) && i < 3 && line[i] == ' ' {
		i++
	}
	count := 0
	for i < len(line) && rune(line[i]) == fenceChar {
		count++
		i++
	}
	if count < minLen {
		return false
	}
	return strings.Trim(line[i:], " \t") == ""
}
