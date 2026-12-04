package browseragent

import (
	"encoding/json"
	"hash/fnv"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"unicode"
)

const (
	defaultTabGroupTitle  = "Tuka"
	defaultTabGroupColor  = "purple"
	maxTabGroupTitleRunes = 18
)

var tabGroupPalette = []string{
	"blue",
	"purple",
	"cyan",
	"green",
	"orange",
	"pink",
	"yellow",
	"red",
}

var validTabGroupColors = map[string]bool{
	"grey":   true,
	"blue":   true,
	"red":    true,
	"yellow": true,
	"green":  true,
	"pink":   true,
	"purple": true,
	"cyan":   true,
	"orange": true,
}

var rawURLPattern = regexp.MustCompile(`https?://\S+`)

// TabGroupSpec describes a named Chrome/Edge tab group for a browser intent.
type TabGroupSpec struct {
	Title string `json:"title"`
	Color string `json:"color,omitempty"`
}

// resolveTabGroup determines a concise, intent-based tab group name and
// deterministic Chrome tab group color. Explicit titles win; otherwise a short
// label is derived from the task text or starting URL before falling back to
// the default "Tuka" group.
func resolveTabGroup(explicit, task, startURL string) TabGroupSpec {
	if title := sanitizeTabGroupTitle(explicit, maxTabGroupTitleRunes); title != "" {
		return TabGroupSpec{
			Title: title,
			Color: tabGroupColorForTitle(title),
		}
	}
	if title := deriveTabGroupFromTask(task); title != "" {
		return TabGroupSpec{
			Title: title,
			Color: tabGroupColorForTitle(title),
		}
	}
	candidateURL := strings.TrimSpace(startURL)
	if candidateURL == "" {
		if found := rawURLPattern.FindString(task); found != "" {
			candidateURL = found
		}
	}
	if title := deriveTabGroupFromURL(candidateURL); title != "" {
		return TabGroupSpec{
			Title: title,
			Color: tabGroupColorForTitle(title),
		}
	}
	return TabGroupSpec{
		Title: defaultTabGroupTitle,
		Color: defaultTabGroupColor,
	}
}

func normalizeTabGroupSpec(spec TabGroupSpec) TabGroupSpec {
	title := sanitizeTabGroupTitle(spec.Title, maxTabGroupTitleRunes)
	if title == "" {
		title = defaultTabGroupTitle
	}
	color := strings.ToLower(strings.TrimSpace(spec.Color))
	if !validTabGroupColors[color] {
		color = tabGroupColorForTitle(title)
	}
	return TabGroupSpec{
		Title: title,
		Color: color,
	}
}

func tabGroupColorForTitle(title string) string {
	trimmed := strings.TrimSpace(title)
	if trimmed == "" || strings.EqualFold(trimmed, defaultTabGroupTitle) {
		return defaultTabGroupColor
	}
	h := fnv.New32a()
	_, _ = h.Write([]byte(strings.ToLower(trimmed)))
	return tabGroupPalette[int(h.Sum32())%len(tabGroupPalette)]
}

func sanitizeTabGroupTitle(raw string, maxRunes int) string {
	if maxRunes <= 0 {
		maxRunes = maxTabGroupTitleRunes
	}
	cleaned := strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return ' '
		}
		return r
	}, raw)
	cleaned = strings.Join(strings.Fields(cleaned), " ")
	cleaned = strings.TrimSpace(cleaned)
	cleaned = strings.TrimRight(cleaned, "。，,.;；:：!?！？")
	cleaned = strings.TrimSpace(cleaned)
	cleaned = trimMatchingPairs(cleaned)
	cleaned = strings.TrimRight(cleaned, "。，,.;；:：!?！？")
	cleaned = strings.TrimSpace(cleaned)
	if cleaned == "" {
		return ""
	}
	return truncateRunes(cleaned, maxRunes)
}

func trimMatchingPairs(s string) string {
	pairs := [][2]string{
		{`"`, `"`},
		{`'`, `'`},
		{"`", "`"},
		{"“", "”"},
		{"【", "】"},
		{"[", "]"},
		{"「", "」"},
		{"《", "》"},
	}
	changed := true
	for changed {
		changed = false
		for _, p := range pairs {
			if strings.HasPrefix(s, p[0]) && strings.HasSuffix(s, p[1]) && len(s) > len(p[0])+len(p[1]) {
				s = strings.TrimSpace(s[len(p[0]) : len(s)-len(p[1])])
				changed = true
			}
		}
	}
	return s
}

func deriveTabGroupFromTask(task string) string {
	var firstLine string
	for _, line := range strings.Split(task, "\n") {
		if trimmed := strings.TrimSpace(line); trimmed != "" {
			firstLine = trimmed
			break
		}
	}
	if firstLine == "" {
		return ""
	}

	// Remove raw URLs so ugly schemes/paths do not pollute the tab group badge.
	withoutURLs := rawURLPattern.ReplaceAllString(firstLine, " ")
	clause := firstClause(withoutURLs)
	clause = strings.Join(strings.Fields(clause), " ")
	clause = stripTaskLeadIns(clause)
	return sanitizeTabGroupTitle(clause, 16)
}

func firstClause(s string) string {
	for i, r := range s {
		switch r {
		case '。', '！', '？', '；', '，', '\n':
			return s[:i]
		case '.', '!', '?', ';', ',':
			// Avoid splitting inside domains or version numbers like example.com / v1.2.
			nextIdx := i + len(string(r))
			if nextIdx >= len(s) || unicode.IsSpace(rune(s[nextIdx])) {
				return s[:i]
			}
		}
	}
	return s
}

func stripTaskLeadIns(s string) string {
	zhPrefixes := []string{
		"请帮我", "请帮忙", "麻烦帮我", "帮我", "帮忙", "麻烦", "请",
		"使用浏览器", "用浏览器", "在浏览器中", "在浏览器里", "打开浏览器",
	}
	enPrefixes := []string{
		"please ", "help me ", "can you ", "could you ",
		"use the browser to ", "in the browser ",
	}

	out := strings.TrimSpace(s)
	changed := true
	for changed && out != "" {
		changed = false
		for _, p := range zhPrefixes {
			if strings.HasPrefix(out, p) {
				rest := strings.TrimSpace(strings.TrimPrefix(out, p))
				if rest != "" {
					out = rest
					changed = true
					break
				}
			}
		}
		if changed {
			continue
		}
		lower := strings.ToLower(out)
		for _, p := range enPrefixes {
			if strings.HasPrefix(lower, p) {
				rest := strings.TrimSpace(out[len(p):])
				if rest != "" {
					out = rest
					changed = true
					break
				}
			}
		}
	}
	return out
}

func deriveTabGroupFromURL(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	if !strings.Contains(trimmed, "://") {
		trimmed = "https://" + trimmed
	}
	parsed, err := url.Parse(trimmed)
	if err != nil {
		return ""
	}
	host := strings.TrimPrefix(strings.ToLower(strings.TrimSpace(parsed.Hostname())), "www.")
	if host == "" {
		return ""
	}
	return sanitizeTabGroupTitle(host, maxTabGroupTitleRunes)
}

func truncateRunes(s string, maxRunes int) string {
	runes := []rune(s)
	if len(runes) <= maxRunes {
		return s
	}
	// Prefer breaking cleanly at a word boundary for ASCII phrases when close to the cap.
	cut := runes[:maxRunes]
	if isASCII(cut) {
		for i := len(cut) - 1; i >= maxRunes/2; i-- {
			if unicode.IsSpace(cut[i]) {
				cut = cut[:i]
				break
			}
		}
	}
	return strings.TrimSpace(string(cut))
}

func isASCII(runes []rune) bool {
	for _, r := range runes {
		if r > unicode.MaxASCII {
			return false
		}
	}
	return true
}

// parseTabRefFromListJSON extracts an agent-browser tab reference (such as "t2"
// or its numeric index) matching the given CDP targetID from `tab list --json`
// output, along with whether that tab is already active.
func parseTabRefFromListJSON(raw, targetID string) (tabRef string, alreadyActive bool, ok bool) {
	want := strings.TrimSpace(targetID)
	if want == "" {
		return "", false, false
	}
	payload := extractJSONBody(raw)
	if payload == "" {
		return "", false, false
	}

	type tabEntry struct {
		ID       string `json:"id"`
		TabID    string `json:"tabId"`
		Label    string `json:"label"`
		TargetID string `json:"targetId"`
		Index    *int   `json:"index"`
		Active   bool   `json:"active"`
	}
	var wrapper struct {
		Data struct {
			Tabs   []tabEntry `json:"tabs"`
			Active *int       `json:"active"`
		} `json:"data"`
		Tabs   []tabEntry `json:"tabs"`
		Active *int       `json:"active"`
	}
	if err := json.Unmarshal([]byte(payload), &wrapper); err != nil {
		return "", false, false
	}

	entries := wrapper.Data.Tabs
	activeIdx := wrapper.Data.Active
	if len(entries) == 0 {
		entries = wrapper.Tabs
		activeIdx = wrapper.Active
	}
	for i, entry := range entries {
		if strings.TrimSpace(entry.TargetID) != want {
			continue
		}
		isActive := entry.Active
		if !isActive && activeIdx != nil {
			idx := i
			if entry.Index != nil {
				idx = *entry.Index
			}
			isActive = (*activeIdx == idx)
		}
		for _, candidate := range []string{entry.TabID, entry.ID, entry.Label} {
			if c := strings.TrimSpace(candidate); c != "" {
				return c, isActive, true
			}
		}
		if entry.Index != nil {
			return strconv.Itoa(*entry.Index), isActive, true
		}
		return strconv.Itoa(i), isActive, true
	}
	return "", false, false
}

func extractJSONBody(raw string) string {
	var lines []string
	for _, line := range strings.Split(raw, "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" ||
			strings.HasPrefix(trimmed, "--- AGENT_BROWSER_") ||
			strings.HasPrefix(trimmed, "--- END_AGENT_BROWSER_") {
			continue
		}
		lines = append(lines, line)
	}
	joined := strings.TrimSpace(strings.Join(lines, "\n"))
	start := strings.IndexByte(joined, '{')
	end := strings.LastIndexByte(joined, '}')
	if start < 0 || end <= start {
		return ""
	}
	return joined[start : end+1]
}
