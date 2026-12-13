package tools

import (
	"bufio"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"unicode/utf8"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

// ReadInput is compatible with Kimi Code's Read file tool contract.
type ReadInput struct {
	Path       string `json:"path" jsonschema:"Path to a UTF-8 text file. Relative paths resolve against the working directory; a path outside it must be absolute."`
	LineOffset *int   `json:"line_offset,omitempty" jsonschema:"One-based starting line. Negative values read from the end and must be between -1000 and -1. Defaults to 1."`
	NLines     *int   `json:"n_lines,omitempty" jsonschema:"Maximum number of lines to read. Must be positive; the tool always caps it at 1000. Defaults to 1000."`
}

type ReadOutput struct {
	Content    string `json:"content"`
	Message    string `json:"message"`
	LineCount  int    `json:"line_count"`
	TotalLines int    `json:"total_lines"`
	Truncated  bool   `json:"truncated"`
}

type readLine struct {
	number    int
	content   string
	truncated bool
}

func NewReadTool(cfg FileServiceConfig) (adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	return newReadTool(service)
}

func newReadTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "Read",
		Description: "Read a UTF-8 text file with line numbers. Returns at most 1000 lines or 100 KB. " +
			"Use line_offset and n_lines to page large files; a negative line_offset reads from the end. " +
			"Sensitive files are blocked. Images and videos cannot be read as text.",
	}, func(ctx agent.Context, input ReadInput) (ReadOutput, error) {
		return service.Read(ctx, input)
	})
}

func (s *FileService) Read(ctx context.Context, input ReadInput) (ReadOutput, error) {
	const operation = "Read"
	if err := ctx.Err(); err != nil {
		return ReadOutput{}, contextToolError(operation, err)
	}
	lineOffset := 1
	if input.LineOffset != nil {
		lineOffset = *input.LineOffset
	}
	if lineOffset == 0 || lineOffset < -MaxReadLines {
		return ReadOutput{}, toolError(ErrorInvalidArgument, operation, "line_offset must be at least 1, or between -1000 and -1", nil)
	}
	requestedLines := MaxReadLines
	if input.NLines != nil {
		if *input.NLines < 1 {
			return ReadOutput{}, toolError(ErrorInvalidArgument, operation, "n_lines must be positive", nil)
		}
		requestedLines = *input.NLines
	}
	effectiveLimit := min(requestedLines, MaxReadLines)

	path, err := s.resolveExistingPath(input.Path, operation)
	if err != nil {
		return ReadOutput{}, err
	}
	if isSensitiveFile(path) {
		return ReadOutput{}, toolError(ErrorPermissionDenied, operation, "sensitive files cannot be read", nil)
	}
	s.mutationMu.RLock()
	defer s.mutationMu.RUnlock()
	info, err := os.Stat(path)
	if err != nil {
		return ReadOutput{}, filesystemToolError(operation, "file is unavailable", err)
	}
	if !info.Mode().IsRegular() {
		return ReadOutput{}, toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q is not a regular file", input.Path), nil)
	}

	file, err := os.Open(path)
	if err != nil {
		return ReadOutput{}, filesystemToolError(operation, "file could not be opened", err)
	}
	defer func() { _ = file.Close() }()
	header := make([]byte, 512)
	headerSize, readErr := io.ReadFull(file, header)
	if readErr != nil && !errors.Is(readErr, io.EOF) && !errors.Is(readErr, io.ErrUnexpectedEOF) {
		return ReadOutput{}, filesystemToolError(operation, "file header could not be read", readErr)
	}
	header = header[:headerSize]
	if kind := mediaKind(header, path); kind != "" {
		if kind == "image" {
			return ReadOutput{}, toolError(ErrorUnsupportedMedia, operation, fmt.Sprintf("%q is an image file and cannot be read as text", input.Path), nil)
		}
		return ReadOutput{}, toolError(ErrorUnsupportedMedia, operation, fmt.Sprintf("%q is a %s file and cannot be read as text", input.Path, kind), nil)
	}
	if bytesContainNUL(header) || isKnownBinaryExtension(input.Path) {
		return ReadOutput{}, toolError(ErrorUnsupportedEncoding, operation, "file is not readable as UTF-8 text", nil)
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		return ReadOutput{}, filesystemToolError(operation, "file could not be rewound", err)
	}

	candidates, totalLines, lineEnding, digest, err := scanReadLines(ctx, file, lineOffset, effectiveLimit)
	if err != nil {
		return ReadOutput{}, err
	}

	selected, bytesTruncated := fitReadBytes(candidates, lineOffset < 0)
	contentLines := make([]string, 0, len(selected))
	truncatedLineNumbers := make([]string, 0)
	for _, line := range selected {
		contentLines = append(contentLines, fmt.Sprintf("%d\t%s", line.number, line.content))
		if line.truncated {
			truncatedLineNumbers = append(truncatedLineNumbers, fmt.Sprint(line.number))
		}
	}
	startLine := 0
	if len(selected) > 0 {
		startLine = selected[0].number
	}
	maxLinesReached := len(candidates) == MaxReadLines && requestedLines >= MaxReadLines && hasMoreReadLines(totalLines, lineOffset, len(candidates))
	message := finishReadMessage(len(selected), startLine, totalLines, requestedLines, maxLinesReached, bytesTruncated, truncatedLineNumbers, lineEnding)
	s.rememberRead(ctx, path, digest)
	return ReadOutput{
		Content:    strings.Join(contentLines, "\n"),
		Message:    message,
		LineCount:  len(selected),
		TotalLines: totalLines,
		Truncated:  maxLinesReached || bytesTruncated || len(truncatedLineNumbers) > 0,
	}, nil
}

func scanReadLines(ctx context.Context, reader io.Reader, lineOffset, effectiveLimit int) ([]readLine, int, string, [sha256.Size]byte, error) {
	buffered := bufio.NewReader(reader)
	hasher := sha256.New()
	lines := make([]readLine, 0, effectiveLimit)
	tailCount := 0
	tailNext := 0
	if lineOffset < 0 {
		tailCount = -lineOffset
		lines = make([]readLine, 0, tailCount)
	}
	hasLF, hasCRLF, hasLoneCR := false, false, false
	totalLines := 0
	for lineNumber := 1; ; lineNumber++ {
		if err := ctx.Err(); err != nil {
			return nil, 0, "", [sha256.Size]byte{}, contextToolError("Read", err)
		}
		raw, err := buffered.ReadString('\n')
		if len(raw) == 0 && errors.Is(err, io.EOF) {
			break
		}
		totalLines++
		_, _ = io.WriteString(hasher, raw)
		if err != nil && !errors.Is(err, io.EOF) {
			return nil, 0, "", [sha256.Size]byte{}, filesystemToolError("Read", "file could not be read", err)
		}
		if !utf8.ValidString(raw) || strings.IndexByte(raw, 0) >= 0 {
			return nil, 0, "", [sha256.Size]byte{}, toolError(ErrorUnsupportedEncoding, "Read", "file is not readable as UTF-8 text", nil)
		}
		if strings.HasSuffix(raw, "\r\n") {
			hasCRLF = true
			raw = strings.TrimSuffix(raw, "\r\n")
		} else if strings.HasSuffix(raw, "\n") {
			hasLF = true
			raw = strings.TrimSuffix(raw, "\n")
		}
		if strings.ContainsRune(raw, '\r') {
			hasLoneCR = true
		}
		if lineOffset > 0 && (lineNumber < lineOffset || len(lines) >= effectiveLimit) {
			if errors.Is(err, io.EOF) {
				break
			}
			continue
		}
		content, truncated := truncateReadLine(raw, MaxReadLineLength)
		line := readLine{number: lineNumber, content: content, truncated: truncated}
		if lineOffset > 0 {
			lines = append(lines, line)
		} else if len(lines) < tailCount {
			lines = append(lines, line)
		} else {
			lines[tailNext] = line
			tailNext = (tailNext + 1) % tailCount
		}
		if errors.Is(err, io.EOF) {
			break
		}
	}
	lineEnding := "LF"
	if hasLoneCR || (hasCRLF && hasLF) {
		lineEnding = "mixed"
		for index := range lines {
			lines[index].content = strings.ReplaceAll(lines[index].content, "\r", `\r`)
		}
	} else if hasCRLF {
		lineEnding = "CRLF"
	}
	if lineOffset < 0 && len(lines) == tailCount && tailNext > 0 {
		ordered := make([]readLine, 0, len(lines))
		ordered = append(ordered, lines[tailNext:]...)
		ordered = append(ordered, lines[:tailNext]...)
		lines = ordered
	}
	if len(lines) > effectiveLimit {
		lines = lines[:effectiveLimit]
	}
	var digest [sha256.Size]byte
	copy(digest[:], hasher.Sum(nil))
	return lines, totalLines, lineEnding, digest, nil
}

func truncateReadLine(value string, limit int) (string, bool) {
	runes := []rune(value)
	if len(runes) <= limit {
		return value, false
	}
	if limit <= 3 {
		return string(runes[:limit]), true
	}
	return string(runes[:limit-3]) + "...", true
}

func fitReadBytes(lines []readLine, tail bool) ([]readLine, bool) {
	bytes := 0
	keep := len(lines)
	for index, line := range lines {
		renderedBytes := len(fmt.Sprintf("%d\t%s", line.number, line.content))
		if index > 0 {
			renderedBytes++
		}
		if bytes+renderedBytes > MaxReadBytes {
			keep = index
			break
		}
		bytes += renderedBytes
	}
	if keep == len(lines) {
		return lines, false
	}
	if !tail {
		return lines[:keep], true
	}
	// In tail mode retain the lines closest to EOF when the byte cap is hit.
	bytes = 0
	start := len(lines)
	for index := len(lines) - 1; index >= 0; index-- {
		renderedBytes := len(fmt.Sprintf("%d\t%s", lines[index].number, lines[index].content))
		if start < len(lines) {
			renderedBytes++
		}
		if bytes+renderedBytes > MaxReadBytes {
			break
		}
		bytes += renderedBytes
		start = index
	}
	return lines[start:], true
}

func hasMoreReadLines(total, offset, selected int) bool {
	if offset < 0 {
		return abs(offset) > selected
	}
	return offset-1+selected < total
}

func finishReadMessage(lineCount, startLine, totalLines, requestedLines int, maxLinesReached, maxBytesReached bool, truncatedLines []string, lineEnding string) string {
	parts := make([]string, 0, 6)
	if lineCount == 0 {
		parts = append(parts, "No lines read from file.")
	} else {
		parts = append(parts, fmt.Sprintf("%d lines read from file starting from line %d.", lineCount, startLine))
	}
	parts = append(parts, fmt.Sprintf("Total lines in file: %d.", totalLines))
	if maxLinesReached {
		parts = append(parts, fmt.Sprintf("Max %d lines reached.", MaxReadLines))
	} else if maxBytesReached {
		parts = append(parts, fmt.Sprintf("Max %d bytes reached.", MaxReadBytes))
	} else if lineCount < requestedLines {
		parts = append(parts, "End of file reached.")
	}
	if len(truncatedLines) > 0 {
		parts = append(parts, fmt.Sprintf("Lines [%s] were truncated.", strings.Join(truncatedLines, ", ")))
	}
	if lineEnding == "mixed" {
		parts = append(parts, `Mixed or lone carriage-return line endings are shown as \r.`)
	}
	return strings.Join(parts, " ")
}

func abs(value int) int {
	if value < 0 {
		return -value
	}
	return value
}

func bytesContainNUL(data []byte) bool {
	for _, value := range data {
		if value == 0 {
			return true
		}
	}
	return false
}

func mediaKind(header []byte, path string) string {
	lower := strings.ToLower(filepathExtension(path))
	if (len(header) >= 8 && string(header[:8]) == "\x89PNG\r\n\x1a\n") ||
		(len(header) >= 3 && header[0] == 0xff && header[1] == 0xd8 && header[2] == 0xff) ||
		strings.HasPrefix(string(header), "GIF87a") || strings.HasPrefix(string(header), "GIF89a") ||
		(len(header) >= 14 && string(header[:2]) == "BM" && header[6] == 0 && header[7] == 0 && header[8] == 0 && header[9] == 0) {
		return "image"
	}
	if len(header) >= 12 && string(header[:4]) == "RIFF" && string(header[8:12]) == "WEBP" {
		return "image"
	}
	if len(header) >= 12 && string(header[4:8]) == "ftyp" {
		brand := strings.TrimSpace(strings.ToLower(string(header[8:12])))
		if brand == "avif" || brand == "avis" || strings.HasPrefix(brand, "hei") || brand == "mif1" || brand == "msf1" {
			return "image"
		}
		return "video"
	}
	if strings.HasPrefix(string(header), "FLV") || len(header) >= 4 && string(header[:4]) == "\x1aE\xdf\xa3" {
		return "video"
	}
	switch lower {
	case ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tif", ".tiff", ".webp", ".ico", ".heic", ".heif", ".avif":
		return "image"
	case ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".webm", ".m4v", ".flv", ".3gp", ".3g2":
		return "video"
	}
	return ""
}

func filepathExtension(path string) string {
	lastSeparator := strings.LastIndexAny(path, `/\`)
	lastDot := strings.LastIndexByte(path, '.')
	if lastDot <= lastSeparator {
		return ""
	}
	return path[lastDot:]
}

func isKnownBinaryExtension(path string) bool {
	switch strings.ToLower(filepathExtension(path)) {
	case ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx",
		".zip", ".rar", ".7z", ".tar", ".gz", ".bz2", ".xz", ".zst",
		".mp3", ".wav", ".flac", ".ogg", ".aac", ".m4a",
		".ttf", ".otf", ".woff", ".woff2", ".exe", ".dll", ".so", ".dylib",
		".bin", ".apk", ".jar", ".class", ".pyc", ".wasm", ".sqlite", ".db":
		return true
	default:
		return false
	}
}
