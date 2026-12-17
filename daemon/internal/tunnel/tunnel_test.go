package tunnel

import (
	"errors"
	"strings"
	"testing"
	"time"
)

func TestReconnectDelay(t *testing.T) {
	for _, tc := range []struct {
		name               string
		backoff, onlineFor time.Duration
		kind               string
		min, max, next     time.Duration
	}{
		{"stable", maxBackoff, stableSessionAge, errorKindNetwork, time.Second, 1250 * time.Millisecond, 2 * time.Second},
		{"brief", 8 * time.Second, stableSessionAge - 1, errorKindNetwork, 8 * time.Second, 10 * time.Second, 16 * time.Second},
		{"saturated", maxBackoff, 0, errorKindTimeout, 45 * time.Second, time.Minute, maxBackoff},
		{"credentials", initialBackoff, 0, errorKindCredential, credentialRetry, credentialRetry * 5 / 4, 2 * time.Second},
	} {
		t.Run(tc.name, func(t *testing.T) {
			delay, next := reconnectDelay(tc.backoff, tc.onlineFor, tc.kind)
			if delay < tc.min || delay > tc.max || next != tc.next {
				t.Fatalf("delay=%v next=%v, want [%v, %v] and %v", delay, next, tc.min, tc.max, tc.next)
			}
		})
	}
}

func TestSanitizeDetailRedactsRelayAccessToken(t *testing.T) {
	token := strings.Repeat("x", 32)
	err := errors.New("Bearer " + token + " rejected " + token)
	if sanitizeDetail(err, token) != "Bearer [redacted] rejected [redacted]" {
		t.Fatal("relay token was not redacted")
	}
}
