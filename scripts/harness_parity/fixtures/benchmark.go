// Copied to cmd/harness-bench in isolated worktrees. Optimized executable,
// no network or credentials. All measurements are wall-clock nanoseconds.
package main

/*
#include <stdint.h>
#ifdef __APPLE__
#include <mach/mach.h>
static uint64_t resident(void) {
    mach_task_basic_info_data_t info;
    mach_msg_type_number_t count = MACH_TASK_BASIC_INFO_COUNT;
    if (task_info(mach_task_self(), MACH_TASK_BASIC_INFO, (task_info_t)&info, &count) != KERN_SUCCESS) return 0;
    return info.resident_size;
}
#else
#include <unistd.h>
#include <stdio.h>
static uint64_t resident(void) {
    unsigned long pages = 0;
    FILE *f = fopen("/proc/self/statm", "r");
    if (f) {
        if (fscanf(f, "%*u %lu", &pages) != 1) pages = 0;
        fclose(f);
    }
    return pages * sysconf(_SC_PAGESIZE);
}
#endif
*/
import "C"

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

const streamParts = 128
const samples = 128

type script struct {
	mode              string
	history, steps    int
	started, cancelAt time.Time
	cancel            context.CancelFunc
	tools             atomic.Int32
}

func (*script) Name() string                     { return "script" }
func (*script) Capabilities() model.Capabilities { return model.Capabilities{} }
func (s *script) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		s.steps++
		if s.steps == 1 {
			s.started = time.Now()
			if len(req.Contents) != s.history+1 {
				panic(fmt.Sprintf("partial history %d/%d", len(req.Contents), s.history+1))
			}
			if s.mode == "tools" || s.mode == "cancel" {
				n := 8
				if s.mode == "cancel" {
					n = 1
				}
				c := &genai.Content{Role: genai.RoleModel}
				for i := range n {
					c.Parts = append(c.Parts, &genai.Part{FunctionCall: &genai.FunctionCall{Name: "read_mock", ID: fmt.Sprintf("id%d", i), Args: map[string]any{}}})
				}
				yield(&model.LLMResponse{TurnComplete: true, Content: c}, nil)
				return
			}
		} else if s.steps != 2 || s.mode != "tools" || len(req.Contents) != s.history+3 || len(req.Contents[len(req.Contents)-1].Parts) != 8 {
			panic("unexpected model invocation")
		}
		if s.mode == "stream" {
			if !stream {
				panic("streaming disabled")
			}
			for range streamParts {
				if !yield(&model.LLMResponse{Partial: true, Content: genai.NewContentFromText("unit", genai.RoleModel)}, nil) {
					return
				}
			}
		}
		yield(&model.LLMResponse{TurnComplete: true, Content: genai.NewContentFromText("done", genai.RoleModel)}, nil)
	}
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

type bench struct {
	r     *runner.Runner
	s     *script
	store session.Service
}

func create(store session.Service) bench {
	m := new(script)
	read, err := functiontool.New(functiontool.Config{Name: "read_mock", Description: "fixture"}, func(ctx agent.Context, _ struct{}) (map[string]any, error) {
		m.tools.Add(1)
		if m.mode == "cancel" {
			m.cancelAt = time.Now()
			m.cancel()
			<-ctx.Done()
			return nil, ctx.Err()
		}
		return map[string]any{"ok": true}, nil
	})
	must(err)
	a, err := agentapp.New(agentapp.Config{Model: m, Tools: []tool.Tool{read}, Now: func() time.Time { return time.Unix(1735689600, 0).UTC() }})
	must(err)
	r, err := runner.New(runner.Config{Agent: a, AppName: "bench", SessionService: store, AutoCreateSession: true})
	must(err)
	return bench{r, m, store}
}
func (b bench) seed(ctx context.Context, sid string, n int) {
	record, err := b.store.Create(ctx, &session.CreateRequest{AppName: "bench", UserID: "user", SessionID: sid})
	must(err)
	for i := range n {
		ev := session.NewEvent(ctx, strconv.Itoa(i/2))
		ev.Author = "user"
		role := genai.Role(genai.RoleUser)
		if i%2 == 1 {
			ev.Author = agentapp.Name
			role = genai.RoleModel
			ev.TurnComplete = true
		}
		ev.Content = genai.NewContentFromText(strings.Repeat("x", 256), role)
		must(b.store.AppendEvent(ctx, record.Session, ev))
	}
}
func (b bench) turn(mode, sid string, n int) (int64, int64, int64) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	b.s.cancel, b.s.mode, b.s.history, b.s.steps = cancel, mode, n, 0
	b.s.tools.Store(0)
	start := time.Now()
	var first time.Time
	previews, final := 0, 0
	for e, err := range b.r.Run(ctx, "user", sid, genai.NewContentFromText(strings.Repeat("u", 512), genai.RoleUser), agent.RunConfig{MaxLLMCalls: 2, StreamingMode: agent.StreamingModeSSE}) {
		if mode == "cancel" && errors.Is(err, context.Canceled) {
			break
		}
		must(err)
		if first.IsZero() {
			first = time.Now()
		}
		if e.Partial {
			previews++
		} else if e.Content != nil && e.Content.Parts[0].Text == "done" {
			final++
		}
	}
	end := time.Now()
	if mode == "cancel" {
		if b.s.steps != 1 || b.s.tools.Load() != 1 || ctx.Err() == nil || final != 0 || b.s.cancelAt.IsZero() {
			panic("tool did not stop")
		}
		return 0, 0, end.Sub(b.s.cancelAt).Nanoseconds()
	}
	if final != 1 || first.IsZero() || mode == "stream" && previews != streamParts || mode == "tools" && (b.s.steps != 2 || b.s.tools.Load() != 8) {
		panic("wrong model or tool count")
	}
	return b.s.started.Sub(start).Nanoseconds(), first.Sub(start).Nanoseconds(), end.Sub(start).Nanoseconds()
}
func (b bench) drop(id string) {
	must(b.store.Delete(context.Background(), &session.DeleteRequest{AppName: "bench", UserID: "user", SessionID: id}))
}

type report struct {
	Times   map[string][]int64
	Metrics map[string]int64
}

func main() {
	start := time.Now()
	ctx := context.Background()
	r := report{map[string][]int64{}, map[string]int64{}}
	b := create(session.InMemoryService())
	b.turn("warm", "cold", 0)
	r.Metrics["init_ns"] = time.Since(start).Nanoseconds()
	fmt.Println("FIRST_TURN")
	b.drop("cold")
	for _, mode := range []string{"warm", "stream", "tools", "cancel", "history_100", "history_500", "history_1000"} {
		n, count := 0, samples
		if strings.HasPrefix(mode, "history_") {
			var err error
			n, err = strconv.Atoi(strings.TrimPrefix(mode, "history_"))
			must(err)
			count = 40
		}
		for i := -4; i < count; i++ {
			b.seed(ctx, "sample", n)
			prepare, first, total := b.turn(mode, "sample", n)
			b.drop("sample")
			if i < 0 {
				continue
			}
			if n > 0 {
				r.Times[mode] = append(r.Times[mode], prepare)
				continue
			}
			if mode == "stream" || mode == "warm" {
				r.Times[mode+"_first"] = append(r.Times[mode+"_first"], first)
			}
			r.Times[mode] = append(r.Times[mode], total)
		}
	}
	path := filepath.Join(os.TempDir(), "bench.db")
	sv, err := rt.NewPersistentServices(ctx, path)
	must(err)
	disk := create(sv.Sessions)
	disk.seed(ctx, "persistent", 100)
	for i := range 24 {
		_, _, t := disk.turn("warm", "persistent", 100+i*2)
		r.Times["wal_turn"] = append(r.Times["wal_turn"], t)
		must(sv.Close())
		start = time.Now()
		sv, err = rt.NewPersistentServices(ctx, path)
		must(err)
		current, err := sv.Sessions.Get(ctx, &session.GetRequest{AppName: "bench", UserID: "user", SessionID: "persistent"})
		must(err)
		if current.Session.Events().Len() != 102+i*2 {
			panic("lost history")
		}
		r.Times["reopen"] = append(r.Times["reopen"], time.Since(start).Nanoseconds())
		disk = create(sv.Sessions)
	}
	must(sv.Close())
	var before, after runtime.MemStats
	for i := 0; i <= 10; i++ {
		for j := range 1000 {
			mode := "warm"
			if j%5 == 0 {
				mode = "tools"
			}
			b.turn(mode, "soak", 0)
			b.drop("soak")
		}
		debug.FreeOSMemory()
		runtime.ReadMemStats(&after)
		if i == 0 {
			before = after
		}
		rss := int64(C.resident())
		if rss <= 0 {
			panic("missing resident size")
		}
		r.Times["resident_bytes"] = append(r.Times["resident_bytes"], rss)
		r.Times["heap_bytes"] = append(r.Times["heap_bytes"], int64(after.HeapAlloc))
	}
	r.Metrics["heap_growth"] = int64(after.HeapAlloc) - int64(before.HeapAlloc)
	r.Metrics["alloc_per_turn"] = int64(after.TotalAlloc-before.TotalAlloc) / 10000
	r.Metrics["resident_growth"] = r.Times["resident_bytes"][10] - r.Times["resident_bytes"][0]
	r.Metrics["peak_heap"] = slices.Max(r.Times["heap_bytes"])
	r.Metrics["goroutines"] = int64(runtime.NumGoroutine())
	var u syscall.Rusage
	must(syscall.Getrusage(syscall.RUSAGE_SELF, &u))
	r.Metrics["rss_bytes"] = u.Maxrss
	if runtime.GOOS == "linux" {
		r.Metrics["rss_bytes"] *= 1024
	}
	must(json.NewEncoder(os.Stdout).Encode(r))
}
