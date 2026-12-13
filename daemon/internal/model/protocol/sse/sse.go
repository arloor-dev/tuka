// Package sse implements a small, bounded Server-Sent Events decoder.
package sse

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"iter"
	"strings"
	"unicode/utf8"
)

var (
	ErrEventTooLarge = errors.New("sse event exceeds configured limit")
	ErrInvalidUTF8   = errors.New("sse event contains invalid UTF-8")
)

type Event struct {
	Type string
	Data []byte
}

// Decode parses SSE events, supports multi-line data fields and comments, and
// bounds both individual scan lines and the complete accumulated event. The
// response body is always closed, including when the consumer stops early.
func Decode(ctx context.Context, body io.ReadCloser, maxEventBytes int) iter.Seq2[Event, error] {
	return func(yield func(Event, error) bool) {
		if body == nil {
			yield(Event{}, fmt.Errorf("decode sse: nil body"))
			return
		}
		defer func() { _ = body.Close() }()
		if maxEventBytes <= 0 {
			maxEventBytes = 2 << 20
		}

		// Closing an HTTP body interrupts a blocked read when the request context
		// is cancelled. This also makes Decode useful with custom clients whose
		// transports do not eagerly observe ctx.Done().
		stopCloser := make(chan struct{})
		defer close(stopCloser)
		go func() {
			select {
			case <-ctx.Done():
				_ = body.Close()
			case <-stopCloser:
			}
		}()

		scanner := bufio.NewScanner(body)
		initial := 64 << 10
		if maxEventBytes < initial {
			initial = maxEventBytes
		}
		if initial < 1 {
			initial = 1
		}
		scanner.Buffer(make([]byte, initial), maxEventBytes)

		var eventType string
		var data []string
		dataBytes := 0
		reset := func() {
			eventType = ""
			data = data[:0]
			dataBytes = 0
		}
		flush := func() bool {
			if len(data) == 0 {
				reset()
				return true
			}
			payload := []byte(strings.Join(data, "\n"))
			if !utf8.Valid(payload) {
				reset()
				return yield(Event{}, ErrInvalidUTF8)
			}
			event := Event{Type: eventType, Data: payload}
			reset()
			return yield(event, nil)
		}

		for scanner.Scan() {
			if err := ctx.Err(); err != nil {
				yield(Event{}, err)
				return
			}
			line := scanner.Text()
			if line == "" {
				if !flush() {
					return
				}
				continue
			}
			if strings.HasPrefix(line, ":") {
				continue
			}
			field, value, found := strings.Cut(line, ":")
			if !found {
				value = ""
			}
			value = strings.TrimPrefix(value, " ")
			switch field {
			case "event":
				eventType = value
			case "data":
				additional := len(value)
				if len(data) > 0 {
					additional++ // newline inserted between data fields
				}
				if additional > maxEventBytes-dataBytes {
					yield(Event{}, ErrEventTooLarge)
					return
				}
				data = append(data, value)
				dataBytes += additional
			}
		}

		if err := ctx.Err(); err != nil {
			yield(Event{}, err)
			return
		}
		if err := scanner.Err(); err != nil {
			// Scanner's line-too-long sentinel is internal, so preserve our
			// public limit sentinel by recognizing its stable error text.
			if strings.Contains(err.Error(), "token too long") {
				yield(Event{}, fmt.Errorf("%w: %v", ErrEventTooLarge, err))
			} else {
				yield(Event{}, fmt.Errorf("decode sse: %w", err))
			}
			return
		}
		flush()
	}
}
