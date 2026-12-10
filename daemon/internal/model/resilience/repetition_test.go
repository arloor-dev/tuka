package resilience

import (
	"context"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

type scriptedBackend struct {
	id         string
	streams    []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error)
	promptHook func(tukemodel.Request) (tukemodel.Request, error)
}

func (b *scriptedBackend) ID() string                  { return b.id }
func (b *scriptedBackend) Kind() tukemodel.BackendKind { return tukemodel.BackendLLM }
func (b *scriptedBackend) DiscoverModels(context.Context) ([]tukemodel.ModelDescriptor, error) {
	return nil, nil
}
func (b *scriptedBackend) Capabilities(context.Context, string) (tukemodel.Capabilities, error) {
	return tukemodel.Capabilities{}, nil
}
func (b *scriptedBackend) PromptInput(req tukemodel.Request) (tukemodel.Request, error) {
	if b.promptHook != nil {
		return b.promptHook(req)
	}
	return req, nil
}
func (b *scriptedBackend) Stream(ctx context.Context, req tukemodel.Request) (tukemodel.EventStream, error) {
	if len(b.streams) == 0 {
		return nil, contracts.E(contracts.ErrUnavailable, "no scripted stream", nil)
	}
	fn := b.streams[0]
	b.streams = b.streams[1:]
	return fn(ctx, req)
}

func TestRepetitionGuardAbortsSentenceLoopAndCancelsUpstream(t *testing.T) {
	sentence := "目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`。先停服务、改成本机通用目录，并尽量把 GitHub 侧的 runner 名也一并改掉。\n"
	var upstreamCanceled atomic.Bool
	var yieldedChunks atomic.Int32
	var detected RepetitionEvent

	backend := &scriptedBackend{
		id: "grok",
		streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
			func(ctx context.Context, _ tukemodel.Request) (tukemodel.EventStream, error) {
				return func(yield func(tukemodel.StreamEvent, error) bool) {
					if !yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_loop", Model: "grok-4.6"}, nil) {
						return
					}
					if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextStart}, nil) {
						return
					}
					runes := []rune(sentence)
					for rep := 0; rep < 100; rep++ {
						for i := 0; i < len(runes); i += 3 {
							if ctx.Err() != nil {
								upstreamCanceled.Store(true)
								return
							}
							end := min(i+3, len(runes))
							yieldedChunks.Add(1)
							if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: string(runes[i:end])}, nil) {
								upstreamCanceled.Store(ctx.Err() != nil)
								return
							}
						}
					}
					yield(tukemodel.StreamEvent{Type: tukemodel.EventTextEnd}, nil)
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
				}, nil
			},
		},
	}

	guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{
		OnDetected: func(event RepetitionEvent) { detected = event },
	})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := guarded.Stream(context.Background(), tukemodel.Request{Model: "grok-4.6"})
	if err != nil {
		t.Fatal(err)
	}

	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
			break
		}
	}
	if !IsRepetitionLoopError(gotErr) {
		t.Fatalf("expected repetition loop error, got %v", gotErr)
	}
	if !isRetryable(gotErr) || contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("expected retryable provider_protocol_error, got %v", gotErr)
	}
	if !upstreamCanceled.Load() {
		t.Fatalf("expected upstream attempt context to be canceled on repetition abort")
	}
	if detected.Provider != "grok" || detected.Model != "grok-4.6" || detected.ResponseID != "resp_loop" {
		t.Fatalf("unexpected detected event metadata: %+v", detected)
	}
	if detected.Match.StreamKind != "text" || detected.Match.Repeats < defaultRepetitionMinRepeats {
		t.Fatalf("unexpected match: %+v", detected.Match)
	}
	// Should abort right around the 5th copy rather than draining all 100 copies.
	maxExpectedChunks := int32((len([]rune(sentence))/3 + 2) * 7)
	if yieldedChunks.Load() > maxExpectedChunks {
		t.Fatalf("aborted too late: yielded %d chunks (max expected %d)", yieldedChunks.Load(), maxExpectedChunks)
	}
}

func TestRepetitionGuardDetectsInlineAndThinkingLoops(t *testing.T) {
	t.Run("inline without newlines", func(t *testing.T) {
		phrase := "我先检查本机 runner 配置目录和标签引用，再改成本机通用路径。"
		backend := &scriptedBackend{
			id: "grok",
			streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
				func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
					return func(yield func(tukemodel.StreamEvent, error) bool) {
						yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_inline"}, nil)
						for range 12 {
							if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: phrase}, nil) {
								return
							}
						}
						yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
					}, nil
				},
			},
		}
		guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{})
		if err != nil {
			t.Fatal(err)
		}
		stream, err := guarded.Stream(context.Background(), tukemodel.Request{})
		if err != nil {
			t.Fatal(err)
		}
		var gotErr error
		for _, streamErr := range stream {
			if streamErr != nil {
				gotErr = streamErr
				break
			}
		}
		if !IsRepetitionLoopError(gotErr) {
			t.Fatalf("expected inline repetition loop error, got %v", gotErr)
		}
	})

	t.Run("thinking loop", func(t *testing.T) {
		thought := "先检查当前 LaunchAgent 服务状态，然后确认新目录路径是否冲突。\n"
		var detected RepetitionEvent
		backend := &scriptedBackend{
			id: "grok",
			streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
				func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
					return func(yield func(tukemodel.StreamEvent, error) bool) {
						yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_think"}, nil)
						for range 10 {
							if !yield(tukemodel.StreamEvent{Type: tukemodel.EventThinkingDelta, Delta: thought}, nil) {
								return
							}
						}
						yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
					}, nil
				},
			},
		}
		guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{
			OnDetected: func(e RepetitionEvent) { detected = e },
		})
		if err != nil {
			t.Fatal(err)
		}
		stream, err := guarded.Stream(context.Background(), tukemodel.Request{})
		if err != nil {
			t.Fatal(err)
		}
		var gotErr error
		for _, streamErr := range stream {
			if streamErr != nil {
				gotErr = streamErr
				break
			}
		}
		if !IsRepetitionLoopError(gotErr) || detected.Match.StreamKind != "thinking" {
			t.Fatalf("expected thinking repetition abort, err=%v detected=%+v", gotErr, detected)
		}
	})
}

func TestRepetitionGuardDoesNotTripOnLegitimateOutput(t *testing.T) {
	cases := []struct {
		name string
		text string
	}{
		{
			name: "fenced backtick code block with identical lines",
			text: "示例代码如下：\n```go\n" +
				strings.Repeat("assert.Equal(t, expectedValue, actualValue)\n", 25) +
				"```\n以上代码可直接运行。\n",
		},
		{
			name: "fenced tilde code block with identical lines",
			text: "日志内容：\n~~~\n" +
				strings.Repeat("2026-12-10 INFO worker heartbeat ok status=healthy\n", 25) +
				"~~~\n恢复正常。\n",
		},
		{
			name: "markdown table and dividers",
			text: strings.Repeat("========================================\n", 20) +
				"| 序号 | 状态 | 说明 |\n" +
				strings.Repeat("| --- | --- | --- |\n", 15) +
				"| 1 | 完成 | 检查配置目录 |\n" +
				"| 2 | 完成 | 检查服务状态 |\n" +
				"| 3 | 完成 | 检查标签名称 |\n" +
				"| 4 | 完成 | 检查工作流文件 |\n" +
				"| 5 | 完成 | 检查推送结果 |\n" +
				"| 6 | 完成 | 检查运行器在线 |\n",
		},
		{
			name: "normal prose with occasional repeated phrase",
			text: "目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`。\n" +
				"我们先停掉现有服务，再迁移目录。\n" +
				"目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`。\n" +
				"迁移完成后重新注册为通用名称 Mac-mini。\n",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			backend := &scriptedBackend{
				id: "grok",
				streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
					func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
						return func(yield func(tukemodel.StreamEvent, error) bool) {
							yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_ok"}, nil)
							for i := 0; i < len(tc.text); i += 17 {
								end := min(i+17, len(tc.text))
								if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: tc.text[i:end]}, nil) {
									return
								}
							}
							yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
						}, nil
					},
				},
			}
			guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{})
			if err != nil {
				t.Fatal(err)
			}
			stream, err := guarded.Stream(context.Background(), tukemodel.Request{})
			if err != nil {
				t.Fatal(err)
			}
			var sb strings.Builder
			done := false
			for ev, streamErr := range stream {
				if streamErr != nil {
					t.Fatalf("unexpected error for %s: %v", tc.name, streamErr)
				}
				if ev.Type == tukemodel.EventTextDelta {
					sb.WriteString(ev.Delta)
				}
				if ev.Type == tukemodel.EventResponseDone {
					done = true
				}
			}
			if !done || sb.String() != tc.text {
				t.Fatalf("stream truncated or mutated: done=%v len=%d want=%d", done, sb.Len(), len(tc.text))
			}
		})
	}
}

func TestRepetitionGuardResumesDetectionAfterClosedFence(t *testing.T) {
	text := "```text\n" +
		strings.Repeat("repeated inside code block is completely fine\n", 10) +
		"```\n" +
		strings.Repeat("目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`，现在重新执行。\n", 8)

	backend := &scriptedBackend{
		id: "grok",
		streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
			func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
				return func(yield func(tukemodel.StreamEvent, error) bool) {
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_after_fence"}, nil)
					for _, line := range strings.SplitAfter(text, "\n") {
						if line == "" {
							continue
						}
						if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: line}, nil) {
							return
						}
					}
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
				}, nil
			},
		},
	}
	guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := guarded.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
			break
		}
	}
	if !IsRepetitionLoopError(gotErr) {
		t.Fatalf("expected repetition loop error after fence closed, got %v", gotErr)
	}
}

func TestRepetitionGuardComposesWithRetryBackend(t *testing.T) {
	repeatedLine := "目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`。先停服务、改成本机通用目录。\n"
	backend := &scriptedBackend{
		id: "grok",
		streams: []func(context.Context, tukemodel.Request) (tukemodel.EventStream, error){
			func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
				return func(yield func(tukemodel.StreamEvent, error) bool) {
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_1"}, nil)
					for range 10 {
						if !yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: repeatedLine}, nil) {
							return
						}
					}
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
				}, nil
			},
			func(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
				return func(yield func(tukemodel.StreamEvent, error) bool) {
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseStart, ResponseID: "resp_2"}, nil)
					yield(tukemodel.StreamEvent{Type: tukemodel.EventTextDelta, Delta: "已完成迁移。"}, nil)
					yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone, Finish: &tukemodel.Finish{Reason: "stop"}}, nil)
				}, nil
			},
		},
	}

	guarded, err := NewRepetitionGuardBackend(backend, RepetitionGuardConfig{})
	if err != nil {
		t.Fatal(err)
	}
	retrying, err := NewRetryBackend(guarded, RetryConfig{
		MaxAttempts:    2,
		InitialBackoff: time.Millisecond,
		MaxBackoff:     time.Millisecond,
		Jitter:         func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	stream, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}

	sawReset := false
	var afterReset strings.Builder
	done := false
	for ev, streamErr := range stream {
		if streamErr != nil {
			t.Fatalf("unexpected retry error: %v", streamErr)
		}
		switch ev.Type {
		case tukemodel.EventResponseReset:
			sawReset = true
		case tukemodel.EventTextDelta:
			if sawReset {
				afterReset.WriteString(ev.Delta)
			}
		case tukemodel.EventResponseDone:
			done = true
		}
	}
	if !sawReset || !done || afterReset.String() != "已完成迁移。" {
		t.Fatalf("sawReset=%v done=%v afterReset=%q", sawReset, done, afterReset.String())
	}
}
