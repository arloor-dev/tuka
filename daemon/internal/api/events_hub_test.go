package api

import (
	"sync"
	"testing"
	"time"
)

func TestEventHubClose(t *testing.T) {
	hub := NewEventHub()
	for range 3 {
		_, events := hub.subscribe()
		t.Cleanup(func() {
			select {
			case _, open := <-events:
				if open {
					t.Error("subscriber received an event instead of closing")
				}
			case <-time.After(500 * time.Millisecond):
				t.Error("subscriber stayed open after Close")
			}
		})
	}
	hub.Close()
	hub.Close()
	hub.Publish("after_close", nil)
	id, events := hub.subscribe()
	select {
	case _, open := <-events:
		if open {
			t.Fatal("subscription after Close received an event")
		}
	default:
		t.Fatal("subscription after Close is still open")
	}
	hub.unsubscribe(id)
}

func TestEventHubConcurrentClose(t *testing.T) {
	hub := NewEventHub()
	start := make(chan struct{})
	var wg sync.WaitGroup
	for range 32 {
		activeID, _ := hub.subscribe()
		wg.Go(func() {
			<-start
			hub.Publish("update", nil)
			hub.unsubscribe(activeID)
			id, _ := hub.subscribe()
			hub.unsubscribe(id)
		})
		wg.Go(func() {
			<-start
			hub.Close()
		})
	}
	close(start)
	wg.Wait()
}
