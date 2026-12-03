package sse

import (
	"context"
	"errors"
	"io"
	"strings"
	"testing"
)

func TestDecodeMultilineDataAndComments(t *testing.T) {
	raw := ": keep-alive\nevent: message\ndata: one\ndata: two\n\n"
	var events []Event
	for event, err := range Decode(context.Background(), io.NopCloser(strings.NewReader(raw)), 64) {
		if err != nil {
			t.Fatal(err)
		}
		events = append(events, event)
	}
	if len(events) != 1 || events[0].Type != "message" || string(events[0].Data) != "one\ntwo" {
		t.Fatalf("events=%#v", events)
	}
}

func TestDecodeBoundsCompleteMultilineEvent(t *testing.T) {
	raw := "data: 1234\ndata: 5678\n\n"
	var gotErr error
	for _, err := range Decode(context.Background(), io.NopCloser(strings.NewReader(raw)), 8) {
		if err != nil {
			gotErr = err
		}
	}
	if !errors.Is(gotErr, ErrEventTooLarge) {
		t.Fatalf("error=%v", gotErr)
	}
}

func TestDecodeRejectsInvalidUTF8(t *testing.T) {
	raw := append([]byte("data: {\"text\":\""), 0xff)
	raw = append(raw, []byte("\"}\n\n")...)
	var gotErr error
	for _, err := range Decode(context.Background(), io.NopCloser(strings.NewReader(string(raw))), 64) {
		if err != nil {
			gotErr = err
		}
	}
	if !errors.Is(gotErr, ErrInvalidUTF8) {
		t.Fatalf("error=%v", gotErr)
	}
}
