package relay

import (
	"sync"
	"time"
)

type rateBucket struct {
	reset time.Time
	count int
}

// rateLimiter is a bounded fixed-window limiter keyed by string. The table size
// is capped so hostile handshake keys cannot grow memory without bound.
type rateLimiter struct {
	mu      sync.Mutex
	limit   int
	window  time.Duration
	maxKeys int
	now     func() time.Time
	buckets map[string]*rateBucket
}

func newRateLimiter(limit int, window time.Duration, maxKeys int) *rateLimiter {
	if limit <= 0 {
		limit = 1
	}
	if window <= 0 {
		window = time.Minute
	}
	if maxKeys <= 0 {
		maxKeys = 2048
	}
	return &rateLimiter{
		limit:   limit,
		window:  window,
		maxKeys: maxKeys,
		now:     time.Now,
		buckets: make(map[string]*rateBucket),
	}
}

func (l *rateLimiter) allow(key string) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	now := l.now()
	if b, ok := l.buckets[key]; ok {
		if !now.Before(b.reset) {
			b.reset = now.Add(l.window)
			b.count = 1
			return true
		}
		if b.count >= l.limit {
			return false
		}
		b.count++
		return true
	}
	l.pruneLocked(now)
	l.buckets[key] = &rateBucket{reset: now.Add(l.window), count: 1}
	return true
}

func (l *rateLimiter) pruneLocked(now time.Time) {
	for k, b := range l.buckets {
		if !now.Before(b.reset) {
			delete(l.buckets, k)
		}
	}
	for len(l.buckets) >= l.maxKeys {
		var oldestKey string
		var oldest time.Time
		first := true
		for k, b := range l.buckets {
			if first || b.reset.Before(oldest) {
				oldestKey = k
				oldest = b.reset
				first = false
			}
		}
		if first {
			return
		}
		delete(l.buckets, oldestKey)
	}
}
