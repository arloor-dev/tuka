package weixin

import (
	"strings"
	"unicode/utf8"
)

type inlineFilterKind int

const (
	inlineNone inlineFilterKind = iota
	inlineImage
	inlineBold3
	inlineItalic
	inlineUBold3
	inlineUItalic
)

// MarkdownFilter is a Go port of @tencent-weixin/openclaw-weixin's
// StreamingMarkdownFilter. It keeps code fences, inline code, tables, horizontal
// rules, and bold text, while stripping H5/H6 heading hashes, inline markdown
// image tags, and italic markers around CJK text that WeChat renders poorly.
type MarkdownFilter struct {
	buf       string
	fence     bool
	sol       bool
	codeTicks int
	inl       *inlineState
}

type inlineState struct {
	kind inlineFilterKind
	acc  string
}

func FilterMarkdown(input string) string {
	f := &MarkdownFilter{sol: true}
	return f.Feed(input) + f.Flush()
}

func (f *MarkdownFilter) Feed(delta string) string {
	if f == nil {
		return delta
	}
	f.buf += delta
	return f.pump(false)
}

func (f *MarkdownFilter) Flush() string {
	if f == nil {
		return ""
	}
	return f.pump(true)
}

func (f *MarkdownFilter) pump(eof bool) string {
	var out strings.Builder
	for len(f.buf) > 0 {
		sLen := len(f.buf)
		sSol := f.sol
		sFence := f.fence
		sCodeTicks := f.codeTicks
		sInl := f.inl

		switch {
		case f.fence:
			out.WriteString(f.pumpFence(eof))
		case f.codeTicks > 0:
			out.WriteString(f.pumpInlineCode(eof))
		case f.inl != nil:
			out.WriteString(f.pumpInline())
		case f.sol:
			out.WriteString(f.pumpSOL(eof))
		default:
			out.WriteString(f.pumpBody(eof))
		}

		if len(f.buf) == sLen && f.sol == sSol && f.fence == sFence && f.codeTicks == sCodeTicks && f.inl == sInl {
			break
		}
	}
	if eof && f.inl != nil {
		switch f.inl.kind {
		case inlineImage:
			out.WriteString("![")
		case inlineBold3:
			out.WriteString("***")
		case inlineItalic:
			out.WriteByte('*')
		case inlineUBold3:
			out.WriteString("___")
		case inlineUItalic:
			out.WriteByte('_')
		}
		out.WriteString(f.inl.acc)
		f.inl = nil
	}
	return out.String()
}

func (f *MarkdownFilter) pumpFence(eof bool) string {
	if f.sol {
		if len(f.buf) < 3 && !eof {
			return ""
		}
		if strings.HasPrefix(f.buf, "```") {
			if nl := strings.IndexByte(f.buf[3:], '\n'); nl != -1 {
				idx := 3 + nl
				f.fence = false
				line := f.buf[:idx+1]
				f.buf = f.buf[idx+1:]
				f.sol = true
				return line
			}
			if eof {
				f.fence = false
				line := f.buf
				f.buf = ""
				return line
			}
			return ""
		}
		f.sol = false
	}
	if nl := strings.IndexByte(f.buf, '\n'); nl != -1 {
		chunk := f.buf[:nl+1]
		f.buf = f.buf[nl+1:]
		f.sol = true
		return chunk
	}
	chunk := f.buf
	f.buf = ""
	return chunk
}

func (f *MarkdownFilter) pumpSOL(eof bool) string {
	b := f.buf
	if b[0] == '\n' {
		f.buf = b[1:]
		return "\n"
	}
	if b[0] == '`' {
		if len(b) < 3 && !eof {
			return ""
		}
		if strings.HasPrefix(b, "```") {
			if nl := strings.IndexByte(b[3:], '\n'); nl != -1 {
				idx := 3 + nl
				f.fence = true
				line := b[:idx+1]
				f.buf = b[idx+1:]
				f.sol = true
				return line
			}
			if eof {
				f.buf = ""
				return b
			}
			return ""
		}
		f.sol = false
		return ""
	}
	if b[0] == '>' {
		f.sol = false
		return ""
	}
	if b[0] == '#' {
		n := 0
		for n < len(b) && b[n] == '#' {
			n++
		}
		if n == len(b) && !eof {
			return ""
		}
		if n >= 5 && n <= 6 && n < len(b) && b[n] == ' ' {
			f.buf = b[n+1:]
			f.sol = false
			return ""
		}
		f.sol = false
		return ""
	}
	if b[0] == ' ' || b[0] == '\t' {
		allWS := true
		for i := 0; i < len(b); i++ {
			if b[i] != ' ' && b[i] != '\t' {
				allWS = false
				break
			}
		}
		if allWS && !eof {
			return ""
		}
		f.sol = false
		return ""
	}
	if b[0] == '-' || b[0] == '*' || b[0] == '_' {
		ch := b[0]
		j := 0
		for j < len(b) && (b[j] == ch || b[j] == ' ') {
			j++
		}
		if j == len(b) && !eof {
			return ""
		}
		if j == len(b) || b[j] == '\n' {
			count := 0
			for k := 0; k < j; k++ {
				if b[k] == ch {
					count++
				}
			}
			if count >= 3 {
				if j < len(b) {
					f.buf = b[j+1:]
					f.sol = true
					return b[:j+1]
				}
				f.buf = ""
				return b
			}
		}
		f.sol = false
		return ""
	}
	f.sol = false
	return ""
}

func (f *MarkdownFilter) pumpBody(eof bool) string {
	var out strings.Builder
	i := 0
	for i < len(f.buf) {
		c := f.buf[i]
		if c == '\n' {
			out.WriteString(f.buf[:i+1])
			f.buf = f.buf[i+1:]
			f.sol = true
			return out.String()
		}
		if c == '`' {
			n := 0
			for i+n < len(f.buf) && f.buf[i+n] == '`' {
				n++
			}
			if i+n == len(f.buf) && !eof {
				break
			}
			out.WriteString(f.buf[:i+n])
			f.buf = f.buf[i+n:]
			f.codeTicks = n
			return out.String()
		}
		if c == '!' && i+1 < len(f.buf) && f.buf[i+1] == '[' {
			out.WriteString(f.buf[:i])
			f.buf = f.buf[i+2:]
			f.inl = &inlineState{kind: inlineImage}
			return out.String()
		}
		if c == '~' {
			i++
			continue
		}
		if c == '*' {
			if i+2 < len(f.buf) && f.buf[i+1] == '*' && f.buf[i+2] == '*' {
				out.WriteString(f.buf[:i])
				f.buf = f.buf[i+3:]
				f.inl = &inlineState{kind: inlineBold3}
				return out.String()
			}
			if i+1 < len(f.buf) && f.buf[i+1] == '*' {
				i += 2
				continue
			}
			if i+1 < len(f.buf) && f.buf[i+1] != ' ' && f.buf[i+1] != '\n' {
				out.WriteString(f.buf[:i])
				f.buf = f.buf[i+1:]
				f.inl = &inlineState{kind: inlineItalic}
				return out.String()
			}
			i++
			continue
		}
		if c == '_' {
			if i+2 < len(f.buf) && f.buf[i+1] == '_' && f.buf[i+2] == '_' {
				out.WriteString(f.buf[:i])
				f.buf = f.buf[i+3:]
				f.inl = &inlineState{kind: inlineUBold3}
				return out.String()
			}
			if i+1 < len(f.buf) && f.buf[i+1] == '_' {
				i += 2
				continue
			}
			if i+1 < len(f.buf) && f.buf[i+1] != ' ' && f.buf[i+1] != '\n' {
				out.WriteString(f.buf[:i])
				f.buf = f.buf[i+1:]
				f.inl = &inlineState{kind: inlineUItalic}
				return out.String()
			}
			i++
			continue
		}
		i++
	}

	hold := 0
	if !eof {
		switch {
		case strings.HasSuffix(f.buf, "**"), strings.HasSuffix(f.buf, "__"):
			hold = 2
		case strings.HasSuffix(f.buf, "*"), strings.HasSuffix(f.buf, "_"), strings.HasSuffix(f.buf, "!"), strings.HasSuffix(f.buf, "`"):
			hold = 1
		}
	}
	cut := len(f.buf) - hold
	out.WriteString(f.buf[:cut])
	if hold > 0 {
		f.buf = f.buf[cut:]
	} else {
		f.buf = ""
	}
	return out.String()
}

func (f *MarkdownFilter) pumpInlineCode(eof bool) string {
	var out strings.Builder
	i := 0
	for i < len(f.buf) {
		c := f.buf[i]
		if c == '\n' {
			out.WriteString(f.buf[:i+1])
			f.buf = f.buf[i+1:]
			f.codeTicks = 0
			f.sol = true
			return out.String()
		}
		if c == '`' {
			n := 0
			for i+n < len(f.buf) && f.buf[i+n] == '`' {
				n++
			}
			if i+n == len(f.buf) && !eof {
				break
			}
			if n == f.codeTicks {
				out.WriteString(f.buf[:i+n])
				f.buf = f.buf[i+n:]
				f.codeTicks = 0
				return out.String()
			}
			i += n
			continue
		}
		i++
	}
	if !eof {
		// Hold back trailing backticks that may complete a closing fence.
		hold := 0
		for hold < len(f.buf) && f.buf[len(f.buf)-1-hold] == '`' {
			hold++
		}
		cut := len(f.buf) - hold
		out.WriteString(f.buf[:cut])
		f.buf = f.buf[cut:]
		return out.String()
	}
	out.WriteString(f.buf)
	f.buf = ""
	f.codeTicks = 0
	return out.String()
}

func (f *MarkdownFilter) pumpInline() string {
	if f.inl == nil {
		return ""
	}
	f.inl.acc += f.buf
	f.buf = ""

	switch f.inl.kind {
	case inlineBold3:
		if idx := strings.Index(f.inl.acc, "***"); idx != -1 {
			content := f.inl.acc[:idx]
			f.buf = f.inl.acc[idx+3:]
			f.inl = nil
			if containsCJK(content) {
				return content
			}
			return "***" + content + "***"
		}
	case inlineUBold3:
		if idx := strings.Index(f.inl.acc, "___"); idx != -1 {
			content := f.inl.acc[:idx]
			f.buf = f.inl.acc[idx+3:]
			f.inl = nil
			if containsCJK(content) {
				return content
			}
			return "___" + content + "___"
		}
	case inlineItalic:
		for j := 0; j < len(f.inl.acc); j++ {
			if f.inl.acc[j] == '\n' {
				r := "*" + f.inl.acc[:j+1]
				f.buf = f.inl.acc[j+1:]
				f.inl = nil
				f.sol = true
				return r
			}
			if f.inl.acc[j] == '*' {
				if j+1 < len(f.inl.acc) && f.inl.acc[j+1] == '*' {
					j++
					continue
				}
				content := f.inl.acc[:j]
				f.buf = f.inl.acc[j+1:]
				f.inl = nil
				if containsCJK(content) {
					return content
				}
				return "*" + content + "*"
			}
		}
	case inlineUItalic:
		for j := 0; j < len(f.inl.acc); j++ {
			if f.inl.acc[j] == '\n' {
				r := "_" + f.inl.acc[:j+1]
				f.buf = f.inl.acc[j+1:]
				f.inl = nil
				f.sol = true
				return r
			}
			if f.inl.acc[j] == '_' {
				if j+1 < len(f.inl.acc) && f.inl.acc[j+1] == '_' {
					j++
					continue
				}
				content := f.inl.acc[:j]
				f.buf = f.inl.acc[j+1:]
				f.inl = nil
				if containsCJK(content) {
					return content
				}
				return "_" + content + "_"
			}
		}
	case inlineImage:
		cb := strings.IndexByte(f.inl.acc, ']')
		if cb == -1 || cb+1 >= len(f.inl.acc) {
			return ""
		}
		if f.inl.acc[cb+1] != '(' {
			r := "![" + f.inl.acc[:cb+1]
			f.buf = f.inl.acc[cb+1:]
			f.inl = nil
			return r
		}
		if cp := strings.IndexByte(f.inl.acc[cb+2:], ')'); cp != -1 {
			f.buf = f.inl.acc[cb+2+cp+1:]
			f.inl = nil
			return ""
		}
	}
	return ""
}

func containsCJK(text string) bool {
	for _, r := range text {
		if (r >= 0x2E80 && r <= 0x9FFF) ||
			(r >= 0xAC00 && r <= 0xD7AF) ||
			(r >= 0xF900 && r <= 0xFAFF) {
			return true
		}
	}
	return false
}

// SplitMessageText splits long text into chunks under maxRunes while preferring
// paragraph or line boundaries.
func SplitMessageText(text string, maxRunes int) []string {
	text = strings.TrimSpace(text)
	if text == "" {
		return nil
	}
	if maxRunes <= 0 {
		maxRunes = 3500
	}
	if utf8.RuneCountInString(text) <= maxRunes {
		return []string{text}
	}
	var chunks []string
	remaining := text
	for utf8.RuneCountInString(remaining) > maxRunes {
		runes := []rune(remaining)
		limit := maxRunes
		window := string(runes[:limit])
		splitIdx := -1
		if idx := strings.LastIndex(window, "\n\n"); idx > len(window)/3 {
			splitIdx = idx + 2
		} else if idx := strings.LastIndexByte(window, '\n'); idx > len(window)/3 {
			splitIdx = idx + 1
		}
		if splitIdx <= 0 {
			splitIdx = len(window)
		}
		part := strings.TrimSpace(remaining[:splitIdx])
		if part != "" {
			chunks = append(chunks, part)
		}
		remaining = strings.TrimSpace(remaining[splitIdx:])
	}
	if remaining != "" {
		chunks = append(chunks, remaining)
	}
	return chunks
}
