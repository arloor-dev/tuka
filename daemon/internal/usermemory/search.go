package usermemory

import (
	"context"
	"encoding/json"
	"sort"
	"strings"
	"unicode"
	"unicode/utf8"

	"google.golang.org/adk/v2/memory"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

var _ memory.Service = (*Service)(nil)

// AddSessionToMemory only releases previously registered invocations. It never
// backfills historical sessions; registration happens in BeforeRun.
func (s *Service) AddSessionToMemory(ctx context.Context, sess session.Session) error {
	if sess.AppName() != s.cfg.AppName || !Eligible(sess.UserID()) {
		return ErrIdentity
	}
	u, err := s.user(sess.UserID())
	if err != nil {
		return err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return err
	}
	changed := false
	for id, j := range u.state.Jobs {
		if _, active := u.active[id]; j.SessionID == sess.ID() && !j.Ready && !active {
			j.Ready = true
			u.state.Jobs[id] = j
			changed = true
		}
	}
	if !changed {
		return nil
	}
	s.notify()
	return u.saveFast()
}

type Match struct {
	Note
	Snippet string `json:"snippet"`
}

var hanStopwords = map[string]bool{
	"我的": true, "可以": true, "一下": true, "什么": true, "这个": true, "那个": true,
	"请给": true, "给我": true, "帮我": true, "请问": true, "你好": true, "谢谢": true,
	"应该": true, "觉得": true, "不是": true, "没有": true, "就是": true, "因为": true,
	"所以": true, "如果": true, "或者": true, "我们": true, "你们": true, "他们": true,
}

func queryTerms(query string) []string {
	fields := strings.FieldsFunc(strings.ToLower(query), func(r rune) bool { return unicode.IsSpace(r) || unicode.IsPunct(r) })
	seen := map[string]bool{}
	var terms []string
	for _, f := range fields {
		if !seen[f] && !hanStopwords[f] {
			terms = append(terms, f)
			seen[f] = true
		}
		// Chinese prompts rarely have word boundaries. Bigrams allow a short
		// concept such as 咖啡 to match 请记住我喜欢咖啡 without embeddings.
		runes := []rune(f)
		for i := 0; i+1 < len(runes); i++ {
			if unicode.Is(unicode.Han, runes[i]) && unicode.Is(unicode.Han, runes[i+1]) {
				t := string(runes[i : i+2])
				if !seen[t] && !hanStopwords[t] {
					terms = append(terms, t)
					seen[t] = true
				}
			}
		}
	}
	return terms
}

func ranked(notes []Note, query string) []Note {
	terms := queryTerms(clip(query, 4096))
	if len(terms) == 0 {
		return nil
	}
	titles, bodies := make([]string, len(notes)), make([]string, len(notes))
	for i, n := range notes {
		titles[i] = strings.ToLower(n.Name + " " + n.Summary + " " + n.Scope)
		bodies[i] = strings.ToLower(n.Body)
	}
	scores := make(map[string]float64, len(notes))
	matches := make([]int, len(notes))
	for _, term := range terms {
		df := 0
		for i := range notes {
			match := 0
			if strings.Contains(titles[i], term) {
				match += 8
			}
			if strings.Contains(bodies[i], term) {
				match++
			}
			matches[i] = match
			if match != 0 {
				df++
			}
		}
		weight := min(8, 1+float64(len(notes))/float64(1+df))
		for i, match := range matches {
			if match != 0 {
				scores[notes[i].Path] += float64(match) * weight
			}
		}
	}
	var found []Note
	for _, n := range notes {
		if scores[n.Path] > 0 {
			found = append(found, n)
		}
	}
	sort.SliceStable(found, func(i, j int) bool {
		a, b := scores[found[i].Path], scores[found[j].Path]
		if a == b {
			return found[i].Path < found[j].Path
		}
		return a > b
	})
	return found
}

func (s *Service) Search(ctx context.Context, userID, query string) ([]Match, error) {
	if len(query) > 4096 {
		return nil, ErrInvalid
	}
	notes, err := s.List(ctx, userID)
	if err != nil {
		return nil, err
	}
	result := make([]Match, 0)
	budget := SearchBytes - 2 // JSON array brackets, plus one separator per item.
	for _, n := range ranked(notes, query) {
		// Include the matching neighborhood instead of always the file prefix.
		start := 0
		lower := strings.ToLower(n.Body)
		for _, t := range queryTerms(query) {
			if pos := strings.Index(lower, t); pos > 0 {
				// Unicode lowercasing can change UTF-8 byte lengths (Ⱥ → ⱥ).
				// Convert through a rune position before slicing the original.
				remaining := utf8.RuneCountInString(lower[:pos])
				for offset := range n.Body {
					if remaining == 0 {
						start = max(0, offset-200)
						break
					}
					remaining--
				}
				break
			}
		}
		for start > 0 && !utf8.RuneStart(n.Body[start]) {
			start--
		}
		m := Match{Note: n, Snippet: clip(n.Body[start:], 1500)}
		data, _ := json.Marshal(m)
		if len(data)+1 > budget {
			break
		}
		result = append(result, m)
		budget -= len(data) + 1
		if len(result) == 10 {
			break
		}
	}
	return result, nil
}

func (s *Service) SearchMemory(ctx context.Context, req *memory.SearchRequest) (*memory.SearchResponse, error) {
	response := &memory.SearchResponse{Memories: []memory.Entry{}}
	if req == nil || req.AppName != s.cfg.AppName || !Eligible(req.UserID) {
		return response, nil
	}
	matches, err := s.Search(ctx, req.UserID, req.Query)
	if err != nil {
		s.metrics.readFailures.Add(ctx, 1)
		s.cfg.Logger.Warn("memory search failed", "error", err)
		return response, nil // Reading memory must not prevent ordinary conversation.
	}
	for _, m := range matches {
		data, _ := json.Marshal(m)
		response.Memories = append(response.Memories, memory.Entry{ID: m.Path, Author: s.cfg.AgentName, Timestamp: m.UpdatedAt,
			Content: genai.NewContentFromText(string(data), genai.RoleUser), CustomMetadata: map[string]any{"path": m.Path, "revision": m.Revision, "sources": m.Sources}})
	}
	return response, nil
}
