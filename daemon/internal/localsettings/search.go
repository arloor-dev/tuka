package localsettings

import (
	"errors"
	"slices"
	"strings"
)

type SearchSource struct {
	ID      string `json:"id"`
	Enabled bool   `json:"enabled"`
}
type SearchPolicy struct {
	Sources []SearchSource `json:"sources"`
}
type SearchView struct {
	SearchPolicy
	Active    string                  `json:"active"`
	Available []string                `json:"available"`
	Legacy    map[string]SearchPolicy `json:"legacy,omitempty"`
	Unified   bool                    `json:"unified"`
}

var ErrSearchConflict = errors.New("联网搜索已统一，请使用新版客户端修改联网搜索")

func (p SearchPolicy) valid() bool {
	seen := map[string]bool{}
	for _, s := range p.Sources {
		if seen[s.ID] || s.ID != DeepSeekWebSearchModeNative && !slices.Contains(defaultDeepSeekWebSearchPriority, s.ID) {
			return false
		}
		seen[s.ID] = true
	}
	return len(seen) == 4
}
func (p SearchPolicy) First(available []string) string {
	for _, s := range p.Sources {
		if s.Enabled && slices.Contains(available, s.ID) {
			return s.ID
		}
	}
	return ""
}
func (v SearchView) For(id string) SearchPolicy {
	if p, ok := v.Legacy[id]; ok {
		return p
	}
	return v.SearchPolicy
}
func legacySearch(c ProviderConfig) SearchPolicy {
	native := NormalizeDeepSeekWebSearchMode(c.WebSearchMode) == DeepSeekWebSearchModeNative
	p := SearchPolicy{Sources: []SearchSource{{DeepSeekWebSearchModeNative, native}}}
	for _, id := range NormalizeDeepSeekWebSearchPriority(c.WebSearchPriority) {
		p.Sources = append(p.Sources, SearchSource{id, !native})
	}
	return p
}
func (cfg FileConfig) SearchSettings(getenv func(string) string) SearchView {
	if cfg.WebSearch != nil {
		return SearchView{SearchPolicy: *cfg.WebSearch, Unified: true}
	}
	ds, oc := cfg.DeepSeek, cfg.OpenCodeGo
	if mode := strings.TrimSpace(getenv("DEEPSEEK_WEB_SEARCH_MODE")); mode != "" {
		if v, err := ValidateDeepSeekWebSearchMode(mode); err == nil {
			ds.WebSearchMode = v
		}
	}
	if priority := strings.TrimSpace(getenv("DEEPSEEK_WEB_SEARCH_PRIORITY")); priority != "" {
		ds.WebSearchPriority = strings.Split(priority, ",")
	}
	v := SearchView{SearchPolicy: SearchPolicy{Sources: []SearchSource{{DeepSeekWebSearchModeNative, true}, {"openai", true}, {"gemini", true}, {"grok", true}}}}
	d, o := legacySearch(ds), legacySearch(oc)
	hasD := ds.WebSearchMode != "" || len(ds.WebSearchPriority) > 0
	hasO := oc.WebSearchMode != "" || len(oc.WebSearchPriority) > 0
	switch {
	case hasD && hasO && !slices.Equal(d.Sources, o.Sources) && !(d.Sources[0].Enabled && o.Sources[0].Enabled):
		v.Legacy = map[string]SearchPolicy{"deepseek": d, "opencode-go": o}
	case hasD:
		v.SearchPolicy = d
	case hasO:
		v.SearchPolicy = o
	}
	return v
}
