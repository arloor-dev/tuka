package tools

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

type GrepInput struct {
	Pattern        string `json:"pattern" jsonschema:"Ripgrep regular expression to search for."`
	Path           string `json:"path,omitempty" jsonschema:"File or directory to search. Relative paths resolve against the working directory; defaults to the working directory. Must not be a broad root such as the user home directory (~/$HOME), drive/filesystem root, /Users, /home, AppData, or Library."`
	Type           string `json:"type,omitempty" jsonschema:"Optional ripgrep file type filter such as ts, py, go, or java."`
	Glob           string `json:"glob,omitempty" jsonschema:"Optional glob filter such as *.js or *.{ts,tsx}."`
	OutputMode     string `json:"output_mode,omitempty" jsonschema:"Output mode: files_with_matches, content, or count_matches. Defaults to files_with_matches."`
	BeforeContext  *int   `json:"-B,omitempty" jsonschema:"Context lines before a match in content mode. Must be non-negative."`
	AfterContext   *int   `json:"-A,omitempty" jsonschema:"Context lines after a match in content mode. Must be non-negative."`
	Context        *int   `json:"-C,omitempty" jsonschema:"Context lines before and after a match in content mode. Takes precedence over -A and -B."`
	IgnoreCase     bool   `json:"-i,omitempty" jsonschema:"Perform a case-insensitive search."`
	LineNumber     *bool  `json:"-n,omitempty" jsonschema:"Show line numbers in content mode. Defaults to true."`
	Multiline      bool   `json:"multiline,omitempty" jsonschema:"Allow patterns to span lines and make dot match newlines."`
	Offset         int    `json:"offset,omitempty" jsonschema:"Skip this many result lines or entries before applying head_limit."`
	HeadLimit      *int   `json:"head_limit,omitempty" jsonschema:"Maximum result lines or entries after offset. Defaults to 250; 0 means unlimited."`
	IncludeIgnored bool   `json:"include_ignored,omitempty" jsonschema:"Search files excluded by ignore rules. Sensitive files and VCS metadata remain filtered."`
}

type GrepOutput struct {
	Content    string `json:"content"`
	Mode       string `json:"mode"`
	NumFiles   int    `json:"num_files"`
	NumMatches int    `json:"num_matches,omitempty"`
	Truncated  bool   `json:"truncated"`
}

type GlobInput struct {
	Pattern        string `json:"pattern" jsonschema:"Glob pattern to match files, including brace patterns such as *.{ts,tsx}."`
	Path           string `json:"path,omitempty" jsonschema:"Directory to search. Relative paths resolve against the working directory; defaults to the working directory. Must not be a broad root such as the user home directory (~/$HOME), drive/filesystem root, /Users, /home, AppData, or Library."`
	IncludeIgnored bool   `json:"include_ignored,omitempty" jsonschema:"Include files excluded by ignore rules. Sensitive files and VCS metadata remain filtered."`
}

type GlobOutput struct {
	Files      []string `json:"files"`
	Message    string   `json:"message"`
	Truncated  bool     `json:"truncated"`
	TotalFound int      `json:"total_found"`
}

type grepRecord struct {
	path      string
	payload   string
	separator bool
}

func NewGrepTool(cfg FileServiceConfig) (adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	return newGrepTool(service)
}

func newGrepTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "Grep",
		Description: "Search UTF-8 file contents with ripgrep regular expressions. Supports content, files_with_matches, " +
			"and count_matches output; type/glob filters; context lines; case-insensitive and multiline search; and offset/head_limit pagination. " +
			"Hidden files are searched, ignored files are optional, and sensitive files are always filtered. " +
			"Never recursively search broad roots such as ~, $HOME, drive/filesystem roots, or AppData/Library; narrow to a specific project or subdirectory first.",
	}, func(ctx agent.Context, input GrepInput) (GrepOutput, error) {
		return service.Grep(ctx, input)
	})
}

func (s *FileService) Grep(ctx context.Context, input GrepInput) (GrepOutput, error) {
	const operation = "Grep"
	if strings.IndexByte(input.Pattern, 0) >= 0 || strings.IndexByte(input.Glob, 0) >= 0 || strings.IndexByte(input.Type, 0) >= 0 {
		return GrepOutput{}, toolError(ErrorInvalidArgument, operation, "search parameters contain a NUL byte", nil)
	}
	mode := input.OutputMode
	if mode == "" {
		mode = "files_with_matches"
	}
	if mode != "files_with_matches" && mode != "content" && mode != "count_matches" {
		return GrepOutput{}, toolError(ErrorInvalidArgument, operation, "output_mode must be files_with_matches, content, or count_matches", nil)
	}
	for name, value := range map[string]*int{"-A": input.AfterContext, "-B": input.BeforeContext, "-C": input.Context} {
		if value != nil && *value < 0 {
			return GrepOutput{}, toolError(ErrorInvalidArgument, operation, name+" must be non-negative", nil)
		}
	}
	if input.Offset < 0 {
		return GrepOutput{}, toolError(ErrorInvalidArgument, operation, "offset must be non-negative", nil)
	}
	headLimit := DefaultGrepLimit
	if input.HeadLimit != nil {
		if *input.HeadLimit < 0 {
			return GrepOutput{}, toolError(ErrorInvalidArgument, operation, "head_limit must be non-negative", nil)
		}
		headLimit = *input.HeadLimit
	}
	searchPath := input.Path
	if searchPath == "" {
		searchPath = s.workingDirectory
	}
	path, err := s.resolveExistingPath(searchPath, operation)
	if err != nil {
		return GrepOutput{}, err
	}
	info, err := os.Stat(path)
	if err != nil {
		return GrepOutput{}, filesystemToolError(operation, "search path is unavailable", err)
	}
	if !info.IsDir() && !info.Mode().IsRegular() {
		return GrepOutput{}, toolError(ErrorInvalidArgument, operation, "search path must be a file or directory", nil)
	}
	if info.IsDir() {
		if err := validateBroadSearchRoot(path, operation); err != nil {
			return GrepOutput{}, err
		}
	}
	if info.Mode().IsRegular() && isSensitiveFile(path) {
		return GrepOutput{Content: "No non-sensitive matches found", Mode: mode}, nil
	}

	args := s.grepArgs(input, mode, path)
	stdout, stderr, truncated, timedOut, exitCode, err := s.runRipgrep(ctx, operation, "", args)
	if err != nil {
		return GrepOutput{}, err
	}
	if exitCode != 0 && exitCode != 1 && !timedOut {
		detail := strings.TrimSpace(stderr)
		if detail == "" {
			detail = fmt.Sprintf("ripgrep exited with code %d", exitCode)
		}
		return GrepOutput{}, toolError(ErrorInvalidArgument, operation, detail, nil)
	}
	if timedOut && strings.TrimSpace(stdout) == "" {
		return GrepOutput{}, toolError(ErrorTimeout, operation, "search timed out; use a more specific path or pattern", nil)
	}
	records := parseGrepRecords(stdout, mode, truncated || timedOut)
	var allowedFiles map[string]struct{}
	if info.IsDir() && !input.IncludeIgnored && input.Glob != "" {
		allowedFiles, err = s.ripgrepVisibleFiles(ctx, operation, path)
		if err != nil {
			return GrepOutput{}, err
		}
	}
	filtered := make([]grepRecord, 0, len(records))
	filteredSensitivePaths := make(map[string]struct{})
	for _, record := range records {
		if !record.separator && allowedFiles != nil {
			if _, visible := allowedFiles[filepath.Clean(record.path)]; !visible {
				continue
			}
		}
		if !record.separator && isSensitiveFile(record.path) {
			filteredSensitivePaths[record.path] = struct{}{}
			continue
		}
		if !record.separator && s.isDeniedPath(filepath.Clean(record.path)) {
			continue
		}
		filtered = append(filtered, record)
	}
	filtered = normalizeGrepSeparators(filtered)
	if mode == "files_with_matches" && !timedOut {
		sort.SliceStable(filtered, func(i, j int) bool {
			return fileMtime(filtered[i].path) > fileMtime(filtered[j].path)
		})
	}
	orderedRecords := append([]grepRecord(nil), filtered...)
	orderedCount := len(orderedRecords)
	if input.Offset < len(filtered) {
		filtered = filtered[input.Offset:]
	} else {
		filtered = nil
	}
	paginationTruncated := headLimit > 0 && len(filtered) > headLimit
	if paginationTruncated {
		filtered = filtered[:headLimit]
	}

	paths := make(map[string]struct{})
	numMatches := 0
	lines := make([]string, 0, len(filtered)+4)
	if mode == "count_matches" && orderedCount > 0 {
		for _, record := range orderedRecords {
			if record.separator {
				continue
			}
			count, parseErr := strconv.Atoi(record.payload)
			if parseErr == nil {
				numMatches += count
			}
			paths[record.path] = struct{}{}
		}
		lines = append(lines, fmt.Sprintf("Found %d total occurrences across %d files.", numMatches, len(paths)))
	}
	lineNumbers := input.LineNumber == nil || *input.LineNumber
	for _, record := range filtered {
		if record.separator {
			lines = append(lines, "--")
			continue
		}
		paths[record.path] = struct{}{}
		displayPath := s.displaySearchPath(record.path, false, path)
		switch mode {
		case "files_with_matches":
			lines = append(lines, displayPath)
		case "count_matches":
			lines = append(lines, displayPath+":"+record.payload)
		case "content":
			separator := ":"
			if lineNumbers && strings.Contains(record.payload, "-") && !strings.Contains(strings.SplitN(record.payload, "-", 2)[0], ":") {
				separator = "-"
			}
			lines = append(lines, displayPath+separator+record.payload)
		}
	}
	if len(filtered) == 0 && (mode != "count_matches" || len(lines) == 0) {
		if len(filteredSensitivePaths) > 0 {
			lines = append(lines, "No non-sensitive matches found")
		} else {
			lines = append(lines, "No matches found")
		}
	}
	if paginationTruncated {
		lines = append(lines, fmt.Sprintf("Results truncated to %d lines (total: %d). Use offset=%d to see more.", headLimit, orderedCount, input.Offset+headLimit))
	}
	if truncated {
		lines = append(lines, fmt.Sprintf("[stdout truncated at %d bytes; results may be incomplete]", s.maxSearchBytes))
	}
	if timedOut {
		lines = append(lines, fmt.Sprintf("Grep timed out after %s; partial results returned.", s.searchTimeout))
	}
	if len(filteredSensitivePaths) > 0 {
		lines = append(lines, fmt.Sprintf("Filtered %d sensitive file(s).", len(filteredSensitivePaths)))
	}
	return GrepOutput{
		Content:    strings.Join(lines, "\n"),
		Mode:       mode,
		NumFiles:   len(paths),
		NumMatches: numMatches,
		Truncated:  paginationTruncated || truncated || timedOut,
	}, nil
}

func (s *FileService) grepArgs(input GrepInput, mode, path string) []string {
	args := []string{"--hidden", "--null"}
	if mode != "content" {
		args = append(args, "--max-columns", "500")
	}
	switch mode {
	case "files_with_matches":
		args = append(args, "--files-with-matches")
	case "count_matches":
		args = append(args, "--count-matches", "--with-filename")
	case "content":
		args = append(args, "--with-filename")
		if input.LineNumber == nil || *input.LineNumber {
			args = append(args, "--line-number")
		} else {
			args = append(args, "--field-context-separator", ":")
		}
		if input.Context != nil {
			args = append(args, "--context", strconv.Itoa(*input.Context))
		} else {
			if input.AfterContext != nil {
				args = append(args, "--after-context", strconv.Itoa(*input.AfterContext))
			}
			if input.BeforeContext != nil {
				args = append(args, "--before-context", strconv.Itoa(*input.BeforeContext))
			}
		}
	}
	if input.IgnoreCase {
		args = append(args, "--ignore-case")
	}
	if input.Multiline {
		args = append(args, "--multiline", "--multiline-dotall")
	}
	if input.Glob != "" {
		args = append(args, "--glob", input.Glob)
	}
	for _, directory := range []string{".git", ".svn", ".hg", ".bzr", ".jj", ".sl"} {
		args = append(args, "--glob", "!"+directory)
	}
	args = append(args, s.deniedRipgrepGlobs(path)...)
	if input.Type != "" {
		args = append(args, "--type", input.Type)
	}
	if input.IncludeIgnored {
		args = append(args, "--no-ignore")
	}
	args = append(args, "--", input.Pattern, path)
	return args
}

func NewGlobTool(cfg FileServiceConfig) (adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	return newGlobTool(service)
}

func newGlobTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "Glob",
		Description: "Find files by glob pattern, most-recently-modified first. Results are files only and capped at 100. " +
			"Ripgrep brace patterns are supported. Ignore files are respected unless include_ignored=true; sensitive files and VCS metadata are always filtered. " +
			"Never recursively search broad roots such as ~, $HOME, drive/filesystem roots, or AppData/Library; narrow to a specific project or subdirectory first.",
	}, func(ctx agent.Context, input GlobInput) (GlobOutput, error) {
		return service.Glob(ctx, input)
	})
}

func (s *FileService) Glob(ctx context.Context, input GlobInput) (GlobOutput, error) {
	const operation = "Glob"
	if strings.IndexByte(input.Pattern, 0) >= 0 {
		return GlobOutput{}, toolError(ErrorInvalidArgument, operation, "pattern must not contain NUL", nil)
	}
	searchPath := input.Path
	if searchPath == "" {
		searchPath = s.workingDirectory
	}
	root, err := s.resolveExistingPath(searchPath, operation)
	if err != nil {
		return GlobOutput{}, err
	}
	info, err := os.Stat(root)
	if err != nil {
		return GlobOutput{}, filesystemToolError(operation, "search path is unavailable", err)
	}
	if !info.IsDir() {
		return GlobOutput{}, toolError(ErrorInvalidArgument, operation, "search path is not a directory", nil)
	}
	if err := validateBroadSearchRoot(root, operation); err != nil {
		return GlobOutput{}, err
	}
	args := []string{"--files", "--hidden"}
	args = append(args, "--glob", input.Pattern)
	for _, directory := range []string{".git", ".svn", ".hg", ".bzr", ".jj", ".sl"} {
		args = append(args, "--glob", "!"+directory)
	}
	args = append(args, s.deniedRipgrepGlobs(root)...)
	if input.IncludeIgnored {
		args = append(args, "--no-ignore")
	}
	args = append(args, ".")
	stdout, stderr, outputTruncated, timedOut, exitCode, err := s.runRipgrep(ctx, operation, root, args)
	if err != nil {
		return GlobOutput{}, err
	}
	if exitCode != 0 && exitCode != 1 && !timedOut {
		detail := strings.TrimSpace(stderr)
		if detail == "" {
			detail = fmt.Sprintf("ripgrep exited with code %d", exitCode)
		}
		return GlobOutput{}, toolError(ErrorInvalidArgument, operation, detail, nil)
	}
	if outputTruncated || timedOut {
		if !strings.HasSuffix(stdout, "\n") {
			if last := strings.LastIndexByte(stdout, '\n'); last >= 0 {
				stdout = stdout[:last+1]
			} else {
				stdout = ""
			}
		}
	}
	var allowedFiles map[string]struct{}
	if !input.IncludeIgnored {
		allowedFiles, err = s.ripgrepVisibleFiles(ctx, operation, root)
		if err != nil {
			return GlobOutput{}, err
		}
	}
	type match struct {
		absolute string
		mtime    int64
	}
	matches := make([]match, 0)
	filteredSensitive := 0
	for _, relative := range strings.Split(stdout, "\n") {
		relative = strings.TrimSuffix(relative, "\r")
		if relative == "" {
			continue
		}
		absolute := filepath.Clean(filepath.Join(root, strings.TrimPrefix(relative, "."+string(filepath.Separator))))
		if allowedFiles != nil {
			if _, visible := allowedFiles[absolute]; !visible {
				continue
			}
		}
		if isSensitiveFile(absolute) {
			filteredSensitive++
			continue
		}
		if s.isDeniedPath(absolute) {
			continue
		}
		stat, statErr := os.Stat(absolute)
		if statErr != nil || !stat.Mode().IsRegular() {
			continue
		}
		matches = append(matches, match{absolute: absolute, mtime: stat.ModTime().UnixNano()})
	}
	sort.SliceStable(matches, func(i, j int) bool { return matches[i].mtime > matches[j].mtime })
	total := len(matches)
	matchTruncated := total > MaxGlobMatches
	if matchTruncated {
		matches = matches[:MaxGlobMatches]
	}
	files := make([]string, 0, len(matches))
	for _, item := range matches {
		files = append(files, s.displaySearchPath(item.absolute, pathWithin(root, s.workingDirectory), root))
	}
	message := fmt.Sprintf("Found %d matches for pattern %q.", total, input.Pattern)
	if total == 0 {
		message = fmt.Sprintf("No matches found for pattern %q.", input.Pattern)
	}
	if matchTruncated {
		message += fmt.Sprintf(" Only the first %d matches are returned; use a more specific pattern.", MaxGlobMatches)
	}
	if outputTruncated {
		message += fmt.Sprintf(" Ripgrep output was truncated at %d bytes.", s.maxSearchBytes)
	}
	if timedOut {
		message += fmt.Sprintf(" Search timed out after %s; partial results are returned.", s.searchTimeout)
	}
	if filteredSensitive > 0 {
		message += fmt.Sprintf(" Filtered %d sensitive file(s).", filteredSensitive)
	}
	return GlobOutput{
		Files:      files,
		Message:    message,
		Truncated:  matchTruncated || outputTruncated || timedOut,
		TotalFound: total,
	}, nil
}

func (s *FileService) runRipgrep(ctx context.Context, operation, workingDirectory string, args []string) (stdout, stderr string, truncated, timedOut bool, exitCode int, err error) {
	searchCtx, cancel, err := s.searchContext(ctx, operation)
	if err != nil {
		return "", "", false, false, -1, err
	}
	defer cancel()
	command := exec.CommandContext(searchCtx, s.ripgrepExecutable, args...)
	configureSearchProcess(command)
	if workingDirectory != "" {
		command.Dir = workingDirectory
	}
	env := []string{"LANG=C.UTF-8", "LC_ALL=C.UTF-8", "PATH=" + os.Getenv("PATH")}
	for _, key := range []string{"SystemRoot", "WINDIR", "TEMP", "TMP"} {
		if v := os.Getenv(key); v != "" {
			env = append(env, key+"="+v)
		}
	}
	command.Env = env
	stdoutBuffer := newCappedBuffer(s.maxSearchBytes)
	stderrBuffer := newCappedBuffer(min(s.maxSearchBytes, 64<<10))
	command.Stdout = stdoutBuffer
	command.Stderr = stderrBuffer
	runErr := command.Run()
	stdout, stdoutTruncated := stdoutBuffer.result()
	stderr, stderrTruncated := stderrBuffer.result()
	truncated = stdoutTruncated || stderrTruncated
	if ctx.Err() != nil {
		return "", "", truncated, false, -1, contextToolError(operation, ctx.Err())
	}
	if errors.Is(searchCtx.Err(), context.DeadlineExceeded) {
		return stdout, stderr, truncated, true, -1, nil
	}
	if runErr == nil {
		return stdout, stderr, truncated, false, 0, nil
	}
	var exitError *exec.ExitError
	if errors.As(runErr, &exitError) {
		return stdout, stderr, truncated, false, exitError.ExitCode(), nil
	}
	return "", "", truncated, false, -1, toolError(ErrorUnavailable, operation, "ripgrep could not be started", runErr)
}

// A positive --glob can re-include a path ignored by ripgrep. Build the
// unfiltered-by-pattern visible set separately so Glob and Grep still honor
// .gitignore, .ignore, and .rgignore exactly as their public contract says.
func (s *FileService) ripgrepVisibleFiles(ctx context.Context, operation, root string) (map[string]struct{}, error) {
	args := []string{"--files", "--hidden"}
	for _, directory := range []string{".git", ".svn", ".hg", ".bzr", ".jj", ".sl"} {
		args = append(args, "--glob", "!"+directory)
	}
	args = append(args, s.deniedRipgrepGlobs(root)...)
	args = append(args, ".")
	stdout, stderr, _, timedOut, exitCode, err := s.runRipgrep(ctx, operation, root, args)
	if err != nil {
		return nil, err
	}
	if timedOut {
		return nil, toolError(ErrorTimeout, operation, "ignore-rule scan timed out", nil)
	}
	if exitCode != 0 && exitCode != 1 {
		detail := strings.TrimSpace(stderr)
		if detail == "" {
			detail = fmt.Sprintf("ripgrep ignore-rule scan exited with code %d", exitCode)
		}
		return nil, toolError(ErrorUnavailable, operation, detail, nil)
	}
	visible := make(map[string]struct{})
	for _, relative := range strings.Split(stdout, "\n") {
		relative = strings.TrimSuffix(relative, "\r")
		if relative == "" {
			continue
		}
		absolute := filepath.Clean(filepath.Join(root, strings.TrimPrefix(relative, "."+string(filepath.Separator))))
		if s.isDeniedPath(absolute) {
			continue
		}
		visible[absolute] = struct{}{}
	}
	return visible, nil
}

func (s *FileService) deniedRipgrepGlobs(searchRoot string) []string {
	globs := make([]string, 0, len(s.deniedDirectories)*8)
	for _, denied := range s.deniedDirectories {
		if !pathWithin(denied, searchRoot) || denied == searchRoot {
			continue
		}
		relative, err := filepath.Rel(searchRoot, denied)
		if err != nil || relative == "." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
			continue
		}
		relative = escapeRipgrepGlob(filepath.ToSlash(relative))
		absolute := escapeRipgrepGlob(filepath.ToSlash(denied))
		// Glob runs with a relative `.` search path while Grep passes an
		// absolute path to ripgrep. Supplying both forms prevents traversal in
		// either invocation shape; result filtering below remains authoritative.
		globs = append(globs,
			"--glob", "!"+relative,
			"--glob", "!"+relative+"/**",
			"--glob", "!"+absolute,
			"--glob", "!"+absolute+"/**",
		)
	}
	return globs
}

func escapeRipgrepGlob(path string) string {
	var builder strings.Builder
	for _, char := range path {
		if strings.ContainsRune(`\\*?[]{}!`, char) {
			builder.WriteByte('\\')
		}
		builder.WriteRune(char)
	}
	return builder.String()
}

func parseGrepRecords(output, mode string, incomplete bool) []grepRecord {
	if output == "" {
		return nil
	}
	if mode == "files_with_matches" {
		if incomplete && !strings.HasSuffix(output, "\x00") {
			if last := strings.LastIndexByte(output, 0); last >= 0 {
				output = output[:last+1]
			} else {
				return nil
			}
		}
		parts := strings.Split(output, "\x00")
		records := make([]grepRecord, 0, len(parts))
		for _, path := range parts {
			path = strings.TrimSuffix(path, "\r")
			if path != "" {
				records = append(records, grepRecord{path: filepath.Clean(path)})
			}
		}
		return records
	}
	records := make([]grepRecord, 0)
	for cursor := 0; cursor < len(output); {
		if strings.HasPrefix(output[cursor:], "--\r\n") {
			records = append(records, grepRecord{separator: true})
			cursor += 4
			continue
		}
		if strings.HasPrefix(output[cursor:], "--\n") {
			records = append(records, grepRecord{separator: true})
			cursor += 3
			continue
		}
		if output[cursor] == '\n' {
			cursor++
			continue
		}
		nul := strings.IndexByte(output[cursor:], 0)
		if nul < 0 {
			break
		}
		nul += cursor
		newline := strings.IndexByte(output[nul+1:], '\n')
		if newline < 0 {
			if incomplete {
				break
			}
			newline = len(output)
		} else {
			newline += nul + 1
		}
		payload := strings.TrimSuffix(output[nul+1:newline], "\r")
		records = append(records, grepRecord{path: filepath.Clean(output[cursor:nul]), payload: payload})
		cursor = newline
	}
	return records
}

func normalizeGrepSeparators(records []grepRecord) []grepRecord {
	result := make([]grepRecord, 0, len(records))
	for _, record := range records {
		if record.separator && (len(result) == 0 || result[len(result)-1].separator) {
			continue
		}
		result = append(result, record)
	}
	for len(result) > 0 && result[len(result)-1].separator {
		result = result[:len(result)-1]
	}
	return result
}

func fileMtime(path string) int64 {
	info, err := os.Stat(path)
	if err != nil {
		return 0
	}
	return info.ModTime().UnixNano()
}

func (s *FileService) displaySearchPath(path string, relative bool, base string) string {
	if relative {
		if value, err := filepath.Rel(base, path); err == nil {
			return filepath.Clean(value)
		}
	}
	if pathWithin(path, s.workingDirectory) {
		if value, err := filepath.Rel(s.workingDirectory, path); err == nil {
			return filepath.Clean(value)
		}
	}
	return filepath.Clean(path)
}

func validateBroadSearchRoot(path, operation string) error {
	clean := filepath.Clean(path)
	if filepath.Dir(clean) == clean {
		return broadSearchRootError(path, operation)
	}
	home, err := os.UserHomeDir()
	if err != nil || strings.TrimSpace(home) == "" {
		return nil
	}
	canonicalHome, err := canonicalExistingPath(home)
	if err != nil {
		canonicalHome = filepath.Clean(home)
	}
	blocked := []string{canonicalHome}
	if parent := filepath.Dir(canonicalHome); parent != canonicalHome && filepath.Dir(parent) != parent {
		blocked = append(blocked, parent)
	}
	switch runtime.GOOS {
	case "windows":
		blocked = append(blocked,
			filepath.Join(canonicalHome, "AppData"),
			filepath.Join(canonicalHome, "AppData", "Local"),
			filepath.Join(canonicalHome, "AppData", "Roaming"),
			filepath.Join(canonicalHome, "AppData", "LocalLow"),
		)
	case "darwin":
		blocked = append(blocked,
			filepath.Join(canonicalHome, "Library"),
			filepath.Join(canonicalHome, "Library", "Application Support"),
			filepath.Join(canonicalHome, "Library", "Caches"),
		)
	}
	for _, candidate := range blocked {
		if resolved, resolveErr := canonicalExistingPath(candidate); resolveErr == nil {
			candidate = resolved
		}
		if sameCleanPath(clean, candidate) {
			return broadSearchRootError(path, operation)
		}
	}
	return nil
}

func broadSearchRootError(path, operation string) error {
	return toolError(
		ErrorPermissionDenied,
		operation,
		fmt.Sprintf("refusing to recursively search broad directory %q; list top-level entries non-recursively or narrow to a concrete subdirectory (for example a project folder) instead", path),
		nil,
	)
}

func sameCleanPath(left, right string) bool {
	left = filepath.Clean(left)
	right = filepath.Clean(right)
	if runtime.GOOS == "windows" {
		return strings.EqualFold(left, right)
	}
	return left == right
}
