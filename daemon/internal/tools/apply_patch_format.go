package tools

import (
	"fmt"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

// Patch syntax and matching follow openai/codex's codex-rs/apply-patch
// (4c4f82e5fbd9fbbfa310010b9ac8c4871b58b258), without Environment ID routing.
// See ../model/provider/openairesponses/apply_patch.LICENSE for upstream terms.
const (
	patchBegin = "*** Begin Patch"
	patchEnd   = "*** End Patch"
	patchEOF   = "*** End of File"
)

type patchFile struct {
	patchChange
	lines  []string
	chunks []patchChunk
}

type patchChunk struct {
	anchor        string
	before, after []string
	context       [][2]int // Corresponding indices of explicitly unchanged lines.
	eof           bool
}

func parsePatch(text string) ([]patchFile, error) {
	if len(text) > maxPatchBytes || !utf8.ValidString(text) {
		return nil, fmt.Errorf("invalid patch: expected UTF-8 text of at most %d bytes", maxPatchBytes)
	}
	lines := strings.Split(strings.ReplaceAll(strings.TrimSpace(text), "\r\n", "\n"), "\n")
	// Codex accepts a literal shell heredoc wrapper, not a shell command.
	if len(lines) >= 4 && strings.HasSuffix(lines[len(lines)-1], "EOF") {
		switch lines[0] {
		case "<<EOF", "<<'EOF'", `<<"EOF"`:
			lines = lines[1 : len(lines)-1]
		}
	}
	if strings.TrimSpace(lines[0]) != patchBegin && !(len(lines) == 1 && lines[0] == "") {
		return nil, fmt.Errorf("invalid patch: The first line of the patch must be '%s'", patchBegin)
	}
	if strings.TrimSpace(lines[len(lines)-1]) != patchEnd {
		return nil, fmt.Errorf("invalid patch: The last line of the patch must be '%s'", patchEnd)
	}

	var files []patchFile
	var file *patchFile
	headerLine := 0
	ended := false
	for i, line := range lines[1:] {
		lineNo := i + 2
		if lineNo < len(lines) {
			line = strings.TrimSuffix(line, "\r")
		}
		trimmed := strings.TrimSpace(line)
		if ended {
			if trimmed != "" && lineNo != len(lines) {
				return nil, fmt.Errorf("invalid patch: The last line of the patch must be '%s'", patchEnd)
			}
			continue
		}
		var action, path string
		if p, ok := strings.CutPrefix(trimmed, "*** Add File: "); ok {
			action, path = "add", p
		} else if p, ok := strings.CutPrefix(trimmed, "*** Delete File: "); ok {
			action, path = "delete", p
		} else if p, ok := strings.CutPrefix(trimmed, "*** Update File: "); ok {
			action, path = "update", p
		}
		if action != "" || trimmed == patchEnd {
			if file != nil && (file.Action == "update" || file.Action == "move") {
				if len(file.chunks) == 0 {
					return nil, fmt.Errorf("invalid hunk at line %d, Update file hunk for path '%s' is empty", headerLine, file.Path)
				}
				chunk := file.chunks[len(file.chunks)-1]
				if len(chunk.before)+len(chunk.after) == 0 {
					if trimmed == patchEnd {
						return nil, fmt.Errorf("invalid hunk at line %d, Update hunk does not contain any lines", lineNo)
					}
					return nil, unexpectedPatchLine(lineNo, trimmed)
				}
			}
			if trimmed == patchEnd {
				ended = true
				continue
			}
			if len(files) >= maxPatchFiles {
				return nil, fmt.Errorf("invalid patch: at most %d file operations are allowed", maxPatchFiles)
			}
			files = append(files, patchFile{patchChange: patchChange{Action: action, Path: path}})
			file, headerLine = &files[len(files)-1], lineNo
			continue
		}
		if file != nil && file.Action == "add" && strings.HasPrefix(line, "+") {
			file.lines = append(file.lines, line[1:])
			continue
		}
		if file == nil || (file.Action != "update" && file.Action != "move") {
			return nil, fmt.Errorf("invalid hunk at line %d, '%s' is not a valid hunk header. Valid hunk headers: '*** Add File: {path}', '*** Delete File: {path}', '*** Update File: {path}'", lineNo, trimmed)
		}

		marker := strings.TrimRightFunc(line, unicode.IsSpace)
		anchor, hasAnchor := strings.CutPrefix(marker, "@@ ")
		isChunkHeader := marker == "@@" || hasAnchor
		var chunk *patchChunk
		if len(file.chunks) != 0 {
			chunk = &file.chunks[len(file.chunks)-1]
			if chunk.eof && marker == "" {
				continue
			}
			if chunk.eof && !isChunkHeader {
				return nil, fmt.Errorf("invalid hunk at line %d, Expected update hunk to start with a @@ context marker, got: '%s'", lineNo, line)
			}
		}
		if move, ok := strings.CutPrefix(marker, "*** Move to: "); ok && chunk == nil && file.Action != "move" {
			file.Action, file.MoveTo = "move", move
			continue
		}
		switch {
		case isChunkHeader:
			if chunk != nil && len(chunk.before)+len(chunk.after) == 0 {
				return nil, unexpectedPatchLine(lineNo, line)
			}
			if !hasAnchor {
				anchor = ""
			}
			file.chunks = append(file.chunks, patchChunk{anchor: anchor})
		case marker == patchEOF:
			if chunk != nil {
				if len(chunk.before)+len(chunk.after) == 0 {
					return nil, fmt.Errorf("invalid hunk at line %d, Update hunk does not contain any lines", lineNo)
				}
				chunk.eof = true
			}
		case line == "" || strings.ContainsRune(" +-", rune(line[0])):
			if chunk == nil {
				file.chunks = append(file.chunks, patchChunk{})
				chunk = &file.chunks[len(file.chunks)-1]
			}
			prefix, value := byte(' '), ""
			if line != "" {
				prefix, value = line[0], line[1:]
			}
			if prefix == ' ' {
				chunk.context = append(chunk.context, [2]int{len(chunk.before), len(chunk.after)})
			}
			if prefix != '+' {
				chunk.before = append(chunk.before, value)
			}
			if prefix != '-' {
				chunk.after = append(chunk.after, value)
			}
		default:
			if chunk != nil && len(chunk.before)+len(chunk.after) != 0 {
				return nil, fmt.Errorf("invalid hunk at line %d, Expected update hunk to start with a @@ context marker, got: '%s'", lineNo, line)
			}
			return nil, unexpectedPatchLine(lineNo, line)
		}
	}
	return files, nil
}

func unexpectedPatchLine(lineNo int, line string) error {
	return fmt.Errorf("invalid hunk at line %d, Unexpected line found in update hunk: '%s'. Every line should start with ' ' (context line), '+' (added line), or '-' (removed line)", lineNo, line)
}

var patchPunctuation = strings.NewReplacer(
	"‐", "-", "‑", "-", "‒", "-", "–", "-", "—", "-", "―", "-", "−", "-",
	"‘", "'", "’", "'", "‚", "'", "‛", "'", "“", `"`, "”", `"`, "„", `"`, "‟", `"`,
	"\u00a0", " ", "\u2002", " ", "\u2003", " ", "\u2004", " ", "\u2005", " ", "\u2006", " ",
	"\u2007", " ", "\u2008", " ", "\u2009", " ", "\u200a", " ", "\u202f", " ", "\u205f", " ", "\u3000", " ",
)

type patchSourceLine struct{ text, ending string }

func seekPatchSequence(lines []patchSourceLine, pattern []string, start int, eof bool, budget *int) (int, error) {
	if len(pattern) == 0 {
		return start, nil
	}
	last := len(lines) - len(pattern)
	if eof {
		// Despite the upstream comment, the implementation only tries the end.
		start = max(start, last)
	}
	for pass := 0; pass < 4; pass++ {
	search:
		for i := start; i <= last; i++ {
			for j, expected := range pattern {
				actual := lines[i+j].text
				*budget -= 1
				if pass != 0 || len(actual) == len(expected) {
					*budget -= len(actual) + len(expected)
				}
				if *budget < 0 {
					return -1, fmt.Errorf("context search exceeded its limit; split the patch")
				}
				switch pass {
				case 1:
					actual, expected = strings.TrimRightFunc(actual, unicode.IsSpace), strings.TrimRightFunc(expected, unicode.IsSpace)
				case 2:
					actual, expected = strings.TrimSpace(actual), strings.TrimSpace(expected)
				case 3:
					actual, expected = patchPunctuation.Replace(strings.TrimSpace(actual)), patchPunctuation.Replace(strings.TrimSpace(expected))
				}
				if actual != expected {
					continue search
				}
			}
			return i, nil
		}
	}
	return -1, nil
}

func applyPatchChunks(original, path string, chunks []patchChunk) (string, error) {
	var lines []patchSourceLine
	preferred := "\n"
	for start := 0; start < len(original); {
		i := strings.IndexAny(original[start:], "\r\n")
		if i < 0 {
			lines = append(lines, patchSourceLine{text: original[start:]})
			break
		}
		i += start
		end := i + 1
		if original[i] == '\r' && end < len(original) && original[end] == '\n' {
			end++
		}
		ending := original[i:end]
		if len(lines) == 0 {
			preferred = ending
		}
		lines = append(lines, patchSourceLine{original[start:i], ending})
		start = end
	}

	type replacement struct {
		start, count int
		lines        []string
	}
	var replacements []replacement
	cursor, budget := 0, 64<<20 // Bound work for model-produced, near-matching sequences.
	for _, chunk := range chunks {
		if chunk.anchor != "" {
			anchor, err := seekPatchSequence(lines, []string{chunk.anchor}, cursor, false, &budget)
			if err != nil {
				return "", err
			}
			if anchor < 0 {
				return "", fmt.Errorf("Failed to find context '%s' in %s", chunk.anchor, path)
			}
			cursor = anchor + 1
		}
		if len(chunk.before) == 0 {
			replacements = append(replacements, replacement{len(lines), 0, chunk.after})
			continue
		}
		before, after := chunk.before, chunk.after
		match, err := seekPatchSequence(lines, before, cursor, chunk.eof, &budget)
		if err == nil && match < 0 && before[len(before)-1] == "" {
			before = before[:len(before)-1]
			if len(after) > 0 && after[len(after)-1] == "" {
				after = after[:len(after)-1]
			}
			match, err = seekPatchSequence(lines, before, cursor, chunk.eof, &budget)
		}
		if err != nil {
			return "", err
		}
		if match < 0 {
			return "", fmt.Errorf("Failed to find expected lines in %s:\n%s", path, strings.Join(chunk.before, "\n"))
		}
		oldStart, newStart := 0, 0
		for _, pair := range chunk.context {
			old, new := pair[0], pair[1]
			if old >= len(before) || new >= len(after) {
				break
			}
			if oldStart != old || newStart != new {
				replacements = append(replacements, replacement{match + oldStart, old - oldStart, after[newStart:new]})
			}
			oldStart, newStart = old+1, new+1
		}
		if oldStart != len(before) || newStart != len(after) {
			replacements = append(replacements, replacement{match + oldStart, len(before) - oldStart, after[newStart:]})
		}
		cursor = match + len(before)
	}

	slices.SortStableFunc(replacements, func(a, b replacement) int { return a.start - b.start })
	var result strings.Builder
	writeOriginal := func(lines []patchSourceLine) {
		for _, line := range lines {
			result.WriteString(line.text)
			if line.ending == "" {
				result.WriteString(preferred)
			} else {
				result.WriteString(line.ending)
			}
		}
	}
	copied := 0
	for _, r := range replacements {
		writeOriginal(lines[copied:r.start])
		for _, line := range r.lines {
			result.WriteString(line)
			result.WriteString(preferred)
		}
		copied = r.start + r.count
	}
	writeOriginal(lines[copied:])
	return result.String(), nil
}
