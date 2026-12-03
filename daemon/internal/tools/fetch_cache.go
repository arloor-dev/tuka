package tools

import (
	"container/list"
	"strings"
	"sync"
	"time"
)

const fetchPolicyVersion = "fetch-v2"

type fetchCacheEntry struct {
	key       string
	value     WebFetchOutput
	expiresAt time.Time
}

type fetchCache struct {
	mu       sync.Mutex
	entries  map[string]*list.Element
	lru      *list.List
	capacity int
	ttl      time.Duration
	now      func() time.Time
}

func newFetchCache(capacity int, ttl time.Duration, now func() time.Time) *fetchCache {
	if capacity <= 0 || ttl <= 0 {
		return nil
	}
	return &fetchCache{
		entries:  make(map[string]*list.Element, capacity),
		lru:      list.New(),
		capacity: capacity,
		ttl:      ttl,
		now:      now,
	}
}

func (c *fetchCache) get(key string) (WebFetchOutput, bool) {
	if c == nil {
		return WebFetchOutput{}, false
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	element, ok := c.entries[key]
	if !ok {
		return WebFetchOutput{}, false
	}
	entry := element.Value.(*fetchCacheEntry)
	if !entry.expiresAt.After(c.now()) {
		c.remove(element)
		return WebFetchOutput{}, false
	}
	c.lru.MoveToFront(element)
	result := cloneFetchOutput(entry.value)
	result.FromCache = true
	return result, true
}

func (c *fetchCache) put(key string, value WebFetchOutput, ttl time.Duration) {
	if c == nil {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if existing, ok := c.entries[key]; ok {
		entry := existing.Value.(*fetchCacheEntry)
		entry.value = cloneFetchOutput(value)
		entry.expiresAt = c.now().Add(ttl)
		c.lru.MoveToFront(existing)
		return
	}
	entry := &fetchCacheEntry{key: key, value: cloneFetchOutput(value), expiresAt: c.now().Add(ttl)}
	element := c.lru.PushFront(entry)
	c.entries[key] = element
	for c.lru.Len() > c.capacity {
		c.remove(c.lru.Back())
	}
}

func (c *fetchCache) remove(element *list.Element) {
	if element == nil {
		return
	}
	entry := element.Value.(*fetchCacheEntry)
	delete(c.entries, entry.key)
	c.lru.Remove(element)
}

func cloneFetchOutput(value WebFetchOutput) WebFetchOutput {
	if value.NextOffset != nil {
		next := *value.NextOffset
		value.NextOffset = &next
	}
	value.Redirects = append([]Redirect(nil), value.Redirects...)
	return value
}

func (c *fetchCache) invalidateURL(url string) {
	if c == nil {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	for key, element := range c.entries {
		if strings.HasPrefix(key, url+"\x00") {
			c.remove(element)
		}
	}
}
