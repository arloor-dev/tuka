package adkbridge

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"testing"

	"google.golang.org/genai"
)

// Generate the same histories in both binaries. Include malformed and stale
// batches that should never be produced by a new, well-behaved client.
func TestHarnessHistoryRepair(t *testing.T) {
	for _, native := range []bool{false, true} {
		rng := rand.New(rand.NewPCG(41, 20261228))
		digest := sha256.New()
		const trials = 4096
		for trial := range trials {
			ordered := make([]*genai.Content, 1+rng.IntN(12))
			for i := range ordered {
				if rng.IntN(19) == 0 {
					continue
				}
				c := &genai.Content{Role: genai.RoleUser}
				if rng.IntN(2) == 0 {
					c.Role = genai.RoleModel
				}
				ordered[i] = c
				for j := rng.IntN(6); j > 0; j-- {
					id := []string{"", "x", "x", "x", "y", "z"}[rng.IntN(6)]
					name := []string{"a", "a", "b", ""}[rng.IntN(4)]
					part := &genai.Part{ThoughtSignature: []byte{byte(i), byte(j)}}
					switch rng.IntN(11) {
					case 0:
						part = nil
					case 1:
						part.Text = "content"
					case 2, 3, 4, 5:
						part.FunctionCall = &genai.FunctionCall{ID: id, Name: name, Args: map[string]any{"seq": j}}
					default:
						answer := &genai.FunctionResponse{ID: id, Name: name, Response: map[string]any{"value": i*10 + j}}
						if rng.IntN(5) == 0 {
							answer.Response = map[string]any{"error": abortedToolCallMessage}
						}
						if rng.IntN(4) == 0 {
							answer.Parts = []*genai.FunctionResponsePart{
								{InlineData: &genai.FunctionResponseBlob{Data: []byte{byte(i)}, MIMEType: "image/png"}},
								{FileData: &genai.FunctionResponseFileData{FileURI: "file:///fixture", MIMEType: "image/png"}},
							}
						}
						part.FunctionResponse = answer
					}
					c.Parts = append(c.Parts, part)
				}
			}
			before, err := json.Marshal(ordered)
			if err != nil {
				t.Fatal(err)
			}
			projected, err := normalizeToolHistory(ordered, native)
			if err != nil {
				t.Fatal(err)
			}
			if err := json.NewEncoder(digest).Encode(projected); err != nil {
				t.Fatal(err)
			}
			after, err := json.Marshal(ordered)
			if err != nil || !bytes.Equal(before, after) {
				t.Fatalf("changed source at trial %d", trial)
			}
		}
		t.Logf("HARNESS_V1 history %s", fmt.Sprintf(`{"native":%t,"cases":%d,"sha256":"%x"}`, native, trials, digest.Sum(nil)))
	}
}
