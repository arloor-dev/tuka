// Package contextusage estimates client-supplied input without contacting a model.
package contextusage

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"slices"
	"strings"
	"sync"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/tiktoken-go/tokenizer"
)

const sampleLimit = 15

// One estimator per configured backend isolates credentials, endpoint, and
// provider. The key also separates models and tool definitions on that backend.
type Estimator struct {
	PDFPages func(context.Context, string) int

	mu       sync.Mutex
	samples  map[key][]int
	versions map[string]string
}

type key struct {
	model   string
	version string
	tools   [32]byte
}

type Estimate struct {
	Local, Input, Reserve int
	key                   key
	calibratable          bool
}

var codec = sync.OnceValue(func() tokenizer.Codec {
	c, err := tokenizer.Get(tokenizer.O200kBase)
	if err != nil {
		panic(err) // compiled-in encoding
	}
	return c
})

// CountTokens approximates token counts using the compiled-in o200k_base
// vocabulary. Large strings are chunked to bound regex/BPE work.
func CountTokens(text string) int {
	return count(text)
}

// count uses a shared offline vocabulary as an approximation, not a claim
// that Gemini or Grok use that vocabulary. Large individual strings are
// chunked to bound regex/BPE work on long, unbroken tool output.
func count(text string) int {
	var total int
	for len(text) > 0 {
		n := min(len(text), 8<<10)
		for n < len(text) && !utf8.RuneStart(text[n]) {
			n++
		}
		tokens, err := codec().Count(text[:n])
		if err != nil {
			tokens = n // conservative on tokenizer failure
		}
		total += tokens
		text = text[n:]
	}
	return total
}

func (e *Estimator) Measure(ctx context.Context, req model.Request) Estimate {
	tools, _ := json.Marshal(struct {
		Local  []model.ToolDefinition
		Hosted []model.HostedToolDefinition
	}{req.Tools, req.HostedTools})
	out := Estimate{key: key{model: req.Model, tools: sha256.Sum256(tools)}, calibratable: true}
	out.Local = 8
	if len(req.Tools)+len(req.HostedTools) > 0 {
		out.Local += count(string(tools))
	}
	for _, msg := range req.Messages {
		out.Local += 4 + count(msg.Role) + count(msg.Content) + count(msg.Name) + count(msg.ToolCallID)
		for _, call := range msg.ToolCalls {
			out.Local += 4 + count(call.Name) + count(call.ID) + count(string(call.Arguments))
		}
		for _, text := range msg.ReplayText {
			out.Local += 4 + count(text)
		}
		out.Reserve += msg.OpaqueReplay * 128
		if msg.OpaqueReplay > 0 {
			out.calibratable = false
		}
		// Opaque items and attachments are not literal prompt text. Reserve
		// tokens separately instead of tokenizing URLs, binary or ciphertext.
		if len(msg.RawItems) > 0 {
			var items []json.RawMessage
			// Account for multiple replay items in one event, without tokenizing
			// the provider-owned payload. The reserve is not a wire token count.
			_ = json.Unmarshal(msg.RawItems, &items)
			out.Reserve += max(1, len(items)) * 128
			out.calibratable = false
		}
		out.Reserve += len(msg.Images) * 2048
		for _, file := range msg.Files {
			reserve := 8192
			if file.MIMEType == "application/pdf" && e.PDFPages != nil {
				// The provider can ingest both text and images from each page.
				// This is a budget reserve, not a provider-specific token count.
				reserve = max(reserve, min(e.PDFPages(ctx, file.URL), 10_000)*2048)
			}
			out.Reserve += reserve
		}
		for _, attachment := range msg.ToolMedia {
			if strings.HasPrefix(attachment.MIMEType, "image/") {
				out.Reserve += 2048
			} else {
				out.Reserve += 8192
			}
		}
		if len(msg.Images)+len(msg.Files)+len(msg.ToolMedia) > 0 {
			out.calibratable = false
		}
	}
	if req.Continuation.ProviderResponseID != "" || len(req.Continuation.OpaqueItems) > 0 {
		out.calibratable = false
	}
	e.mu.Lock()
	out.key.version = e.versions[req.Model]
	samples := slices.Clone(e.samples[out.key])
	e.mu.Unlock()
	out.Input = out.Local
	if len(samples) >= 3 {
		slices.Sort(samples)
		// Bound correction for the current prompt size too, so large samples
		// can't dominate a newly compacted or short request.
		bound := max(64, min(8192, out.Local/4))
		out.Input = max(1, out.Local+min(bound, max(-bound, samples[len(samples)/2])))
	}
	return out
}

// Observe requires a provider-confirmed count for the initial request, not a
// runtime total. Never learn from media/opaque inputs or implausible outliers.
func (e *Estimator) Observe(est Estimate, version string, input int64) {
	e.mu.Lock()
	defer e.mu.Unlock()
	current := e.versions[est.key.model]
	// A slow response from the previous version must not evict newer samples.
	if current != est.key.version && version != current {
		return
	}
	if version != "" && version != current {
		if e.versions == nil {
			e.versions = make(map[string]string)
		}
		if len(e.versions) < 64 || e.versions[est.key.model] != "" {
			for k := range e.samples {
				if k.model == est.key.model {
					delete(e.samples, k)
				}
			}
			e.versions[est.key.model] = version
		}
	}
	if version == "" || e.versions[est.key.model] != version || !est.calibratable || input <= 0 {
		return
	}
	bound := int64(max(64, min(8192, est.Local/4)))
	if input < int64(est.Local)-bound || input > int64(est.Local)+bound {
		return
	}
	delta := int(input) - est.Local
	est.key.version = version
	if e.samples == nil {
		e.samples = make(map[key][]int)
	}
	samples := e.samples[est.key]
	if len(samples) == 0 && len(e.samples) >= 64 {
		return
	}
	if len(samples) >= sampleLimit {
		copy(samples, samples[1:])
		samples = samples[:sampleLimit-1]
	}
	e.samples[est.key] = append(samples, delta)
}

func (e Estimate) PromptTokens() int { return e.Input + e.Reserve }

// BudgetMarginTokens is the safety margin above the estimated prompt, not the
// allowance for attachments and opaque items already included in PromptTokens.
func (e Estimate) BudgetMarginTokens() int { return max(32, e.Input/20) }

func (e Estimate) BudgetUsed() int {
	return e.PromptTokens() + e.BudgetMarginTokens()
}
