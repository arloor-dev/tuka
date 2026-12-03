package tools

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"io"
	"os/exec"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	defaultBashSessionWait = time.Second
	maxBashSessionWait     = 30 * time.Second
	sessionOutputQuiet     = 50 * time.Millisecond
	defaultTerminalRows    = 24
	defaultTerminalColumns = 120
)

// BashSessionInput controls one persistent process. Pipe mode is the default
// for byte-stable machine-oriented programs; PTY mode is opt-in for SSH,
// shells, REPLs, and other terminal-oriented programs.
type BashSessionInput struct {
	Action           string `json:"action" jsonschema:"Operation to perform: start, write, read, or close."`
	SessionID        string `json:"session_id,omitempty" jsonschema:"Opaque session_id returned by start; required by write, read, and close."`
	Command          string `json:"command,omitempty" jsonschema:"Command used to start a persistent process; only valid for start."`
	Mode             string `json:"mode,omitempty" jsonschema:"Transport for start: pipe (default, separate stdout/stderr) or pty (interactive terminal with merged output)."`
	Input            string `json:"input,omitempty" jsonschema:"Exact UTF-8 input for write. Include a trailing newline to submit a command; in PTY mode use the JSON escape \\u0003 for Ctrl-C."`
	WorkingDirectory string `json:"working_directory,omitempty" jsonschema:"Optional working directory for start. Relative paths resolve from the default Bash workspace."`
	TimeoutSeconds   *int   `json:"timeout_seconds,omitempty" jsonschema:"Maximum session lifetime in seconds for start, from 1 to 3600; defaults to 1200."`
	WaitMS           *int   `json:"wait_ms,omitempty" jsonschema:"Maximum time to collect new process output before returning, from 0 to 30000 milliseconds; defaults to 1000."`
	Rows             *int   `json:"rows,omitempty" jsonschema:"Optional PTY row count for start, from 1 to 500; defaults to 24 and is invalid in pipe mode."`
	Columns          *int   `json:"columns,omitempty" jsonschema:"Optional PTY column count for start, from 1 to 500; defaults to 120 and is invalid in pipe mode."`
	Persist          bool   `json:"persist,omitempty" jsonschema:"Set true only when the user explicitly asks to keep this process after the current turn. Tuke otherwise kills the process when the turn ends, is cancelled, or times out."`
}

// BashSessionOutput contains only bytes not returned by an earlier operation.
// Pipe mode populates Stdout and Stderr; PTY mode populates merged Output.
type BashSessionOutput struct {
	Status       string `json:"status"`
	SessionID    string `json:"session_id"`
	Mode         string `json:"mode"`
	Output       string `json:"output,omitempty"`
	Stdout       string `json:"stdout,omitempty"`
	Stderr       string `json:"stderr,omitempty"`
	ExitCode     int    `json:"exit_code"`
	TimedOut     bool   `json:"timed_out"`
	IdleTimedOut bool   `json:"idle_timed_out"`
	Truncated    bool   `json:"truncated"`
	Persist      bool   `json:"persist,omitempty"`
}

type sessionStream uint8

const (
	streamPTY sessionStream = iota
	streamStdout
	streamStderr
)

type sessionReader struct {
	reader io.Reader
	stream sessionStream
}

type bashSessionProcess struct {
	input   io.WriteCloser
	readers []sessionReader
	closers []io.Closer
}

type bashSession struct {
	owner    string
	mode     string
	command  *exec.Cmd
	process  bashSessionProcess
	streams  *sessionStreams
	done     chan struct{}
	stop     chan struct{}
	stopOnce sync.Once
	opMu     sync.Mutex
	mu       sync.Mutex
	endedAt  time.Time
	lastUsed time.Time
	exitCode int
	timedOut bool
	idleOut  bool
	closed   bool
	persist  bool
}

func newBashSessionTool(service *BashService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "bash_session",
		Description: "Start and interact with one persistent process across ordinary ADK tool calls. " +
			"Use action=start once and retain session_id; then use write/read. " +
			"Prefer mode=pipe, which preserves separate incremental stdout/stderr. Use mode=pty only when the command actually requires TTY semantics, such as interactive SSH, shells, REPLs, terminal prompts, terminal control, or Ctrl-C; persistence alone is not a reason to use PTY. PTY output is merged and may contain echo, CR, or ANSI controls. " +
			"By default, a bash_session serves only the current user turn. Tuke closes any session that is not persist=true when the turn ends, is cancelled, or times out; you do not need to close a process that already completed. Keep a session running after the final response only when the user explicitly asks to preserve it across later turns, by setting persist=true on start or on a later write/read in the same turn. In that exceptional case, every final response MUST warn that the session remains open, include its session_id, and offer to close it for the user. " +
			"A session lasts at most one hour. Tuke also force-closes a running session after twenty minutes without a write, read, or close action. " +
			"This is not an ADK long-running function tool.",
	}, func(ctx agent.Context, input BashSessionInput) (BashSessionOutput, error) {
		return service.sessionAction(ctx, input, bashOwner(ctx), []string{
			"AGENT_BROWSER_SESSION=" + browserSessionName(ctx.UserID(), ctx.SessionID()),
		}, service.allowedDirectories(ctx.UserID()))
	})
}

func (s *BashService) sessionAction(ctx context.Context, input BashSessionInput, owner string, additionalEnvironment, allowedDirectories []string) (BashSessionOutput, error) {
	action := strings.ToLower(strings.TrimSpace(input.Action))
	if action == "" {
		return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "action must not be empty", nil)
	}
	wait, err := validateSessionWait(input.WaitMS)
	if err != nil {
		return BashSessionOutput{}, err
	}
	if action == "start" {
		return s.startSession(ctx, input, owner, additionalEnvironment, allowedDirectories, wait)
	}
	if action != "write" && action != "read" && action != "close" {
		return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "action must be start, write, read, or close", nil)
	}
	sessionID := strings.TrimSpace(input.SessionID)
	if sessionID == "" {
		return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "session_id is required", nil)
	}
	s.sessionsMu.Lock()
	s.pruneSessionsLocked(time.Now())
	value := s.sessions[sessionID]
	s.sessionsMu.Unlock()
	if value == nil || value.owner != owner {
		return BashSessionOutput{}, toolError(ErrorNotFound, "bash_session", "process session was not found", nil)
	}

	value.opMu.Lock()
	defer value.opMu.Unlock()
	if input.Persist && action != "close" {
		value.mu.Lock()
		value.persist = true
		value.mu.Unlock()
	}
	value.touch()
	switch action {
	case "write":
		if input.Input == "" {
			return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "input must not be empty", nil)
		}
		if !utf8.ValidString(input.Input) || len(input.Input) > maxBashCommandBytes {
			return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "input must be valid UTF-8 and no larger than 65536 bytes", nil)
		}
		output, writeErr := value.write(input.Input, wait)
		return output.withSessionID(sessionID), writeErr
	case "read":
		return value.read(wait).withSessionID(sessionID), nil
	case "close":
		output := value.close(wait).withSessionID(sessionID)
		s.sessionsMu.Lock()
		if s.sessions[sessionID] == value {
			delete(s.sessions, sessionID)
		}
		s.sessionsMu.Unlock()
		return output, nil
	default:
		panic("unreachable bash session action")
	}
}

func (s *BashService) startSession(ctx context.Context, input BashSessionInput, owner string, additionalEnvironment, allowedDirectories []string, wait time.Duration) (BashSessionOutput, error) {
	command, workingDirectory, _, err := s.validateInput(BashInput{
		Command: input.Command, WorkingDirectory: input.WorkingDirectory,
	})
	if err != nil {
		return BashSessionOutput{}, err
	}
	mode := strings.ToLower(strings.TrimSpace(input.Mode))
	if mode == "" {
		mode = "pipe"
	}
	if mode != "pipe" && mode != "pty" {
		return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "mode must be pipe or pty", nil)
	}
	if mode == "pipe" && (input.Rows != nil || input.Columns != nil) {
		return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", "rows and columns require mode=pty", nil)
	}
	timeout := s.defaultSessionTimeout
	if input.TimeoutSeconds != nil {
		maxSeconds := int(s.maxSessionTimeout / time.Second)
		if *input.TimeoutSeconds < 1 || *input.TimeoutSeconds > maxSeconds {
			return BashSessionOutput{}, toolError(ErrorInvalidArgument, "bash_session", fmt.Sprintf("timeout_seconds must be between 1 and %d", maxSeconds), nil)
		}
		timeout = time.Duration(*input.TimeoutSeconds) * time.Second
	}
	rows, err := terminalDimension(input.Rows, defaultTerminalRows, "rows")
	if err != nil {
		return BashSessionOutput{}, err
	}
	columns, err := terminalDimension(input.Columns, defaultTerminalColumns, "columns")
	if err != nil {
		return BashSessionOutput{}, err
	}
	if err := ctx.Err(); err != nil {
		return BashSessionOutput{}, contextToolError("bash_session", err)
	}
	select {
	case s.sessionSemaphore <- struct{}{}:
	case <-ctx.Done():
		return BashSessionOutput{}, contextToolError("bash_session", ctx.Err())
	}
	release := true
	defer func() {
		if release {
			<-s.sessionSemaphore
		}
	}()

	sessionID, err := newBashSessionID()
	if err != nil {
		return BashSessionOutput{}, toolError(ErrorUnavailable, "bash_session", "could not allocate process session", err)
	}
	value := &bashSession{
		owner: owner, mode: mode, persist: input.Persist, streams: newSessionStreams(s.maxOutputBytes),
		done: make(chan struct{}), stop: make(chan struct{}), lastUsed: time.Now(), exitCode: -1,
	}
	if mode == "pty" {
		additionalEnvironment = append(additionalEnvironment, "TERM=dumb")
	}
	value.command = s.command(command, workingDirectory, additionalEnvironment, allowedDirectories)
	value.process, err = startBashSessionProcess(value.command, mode, rows, columns)
	if err != nil {
		return BashSessionOutput{}, toolError(ErrorUnavailable, "bash_session", "could not start persistent process", err)
	}

	s.sessionsMu.Lock()
	s.pruneSessionsLocked(time.Now())
	s.sessions[sessionID] = value
	s.sessionsMu.Unlock()
	release = false
	go s.runSession(value, timeout, s.sessionIdleTimeout)
	return value.read(wait).withSessionID(sessionID), nil
}

func startBashSessionProcess(command *exec.Cmd, mode string, rows, columns int) (bashSessionProcess, error) {
	if mode == "pty" {
		return startBashPTY(command, rows, columns)
	}
	stdin, err := command.StdinPipe()
	if err != nil {
		return bashSessionProcess{}, err
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		_ = stdin.Close()
		return bashSessionProcess{}, err
	}
	stderr, err := command.StderrPipe()
	if err != nil {
		_ = stdin.Close()
		_ = stdout.Close()
		return bashSessionProcess{}, err
	}
	if err := command.Start(); err != nil {
		_ = stdin.Close()
		_ = stdout.Close()
		_ = stderr.Close()
		return bashSessionProcess{}, err
	}
	return bashSessionProcess{
		input: stdin,
		readers: []sessionReader{
			{reader: stdout, stream: streamStdout},
			{reader: stderr, stream: streamStderr},
		},
		closers: []io.Closer{stdin, stdout, stderr},
	}, nil
}

func (s *BashService) runSession(value *bashSession, timeout, idleTimeout time.Duration) {
	defer func() { <-s.sessionSemaphore }()
	readerDone := make(chan struct{})
	go func() {
		var readers sync.WaitGroup
		for _, source := range value.process.readers {
			readers.Add(1)
			go func(source sessionReader) {
				defer readers.Done()
				_, _ = io.Copy(value.streams.writer(source.stream), source.reader)
			}(source)
		}
		readers.Wait()
		close(readerDone)
	}()
	waitResult := make(chan error, 1)
	go func() { waitResult <- value.command.Wait() }()
	lifetimeTimer := time.NewTimer(timeout)
	defer lifetimeTimer.Stop()
	idleTimer := time.NewTimer(idleTimeout)
	defer idleTimer.Stop()

	var waitErr error

lifecycle:
	for {
		select {
		case waitErr = <-waitResult:
			break lifecycle
		case <-lifetimeTimer.C:
			value.mu.Lock()
			value.timedOut = true
			value.mu.Unlock()
			killBashProcess(value.command)
			waitErr = s.waitForStoppedProcess(waitResult, func() { closeSessionProcess(value.process) })
			break lifecycle
		case <-idleTimer.C:
			value.mu.Lock()
			idleRemaining := idleTimeout - time.Since(value.lastUsed)
			if idleRemaining > 0 {
				value.mu.Unlock()
				idleTimer.Reset(idleRemaining)
				continue
			}
			value.idleOut = true
			value.mu.Unlock()
			killBashProcess(value.command)
			waitErr = s.waitForStoppedProcess(waitResult, func() { closeSessionProcess(value.process) })
			break lifecycle
		case <-value.stop:
			killBashProcess(value.command)
			waitErr = s.waitForStoppedProcess(waitResult, func() { closeSessionProcess(value.process) })
			break lifecycle
		}
	}
	select {
	case <-readerDone:
	case <-time.After(100 * time.Millisecond):
		closeSessionProcess(value.process)
		select {
		case <-readerDone:
		case <-time.After(bashWaitCleanupGrace):
		}
	}
	closeSessionProcess(value.process)
	value.mu.Lock()
	value.exitCode = commandExitCode(waitErr)
	value.endedAt = time.Now()
	value.mu.Unlock()
	close(value.done)
}

func closeSessionProcess(process bashSessionProcess) {
	for _, closer := range process.closers {
		_ = closer.Close()
	}
}

func (s *bashSession) write(input string, wait time.Duration) (BashSessionOutput, error) {
	prefix, sequence := s.streams.drain()
	if s.finished() {
		return s.result(prefix), nil
	}
	if _, err := io.WriteString(s.process.input, input); err != nil {
		if !s.finished() {
			select {
			case <-s.done:
			case <-time.After(100 * time.Millisecond):
			}
		}
		if s.finished() {
			suffix, _ := s.streams.drain()
			return s.result(prefix.append(suffix)), nil
		}
		return BashSessionOutput{}, toolError(ErrorUnavailable, "bash_session", "could not write process input", err)
	}
	if wait > 0 {
		s.streams.waitForQuiescence(sequence, s.done, wait)
	}
	suffix, _ := s.streams.drain()
	return s.result(prefix.append(suffix)), nil
}

func (s *bashSession) read(wait time.Duration) BashSessionOutput {
	output, sequence := s.streams.drain()
	if output.empty() && wait > 0 && !s.finished() {
		s.streams.waitForQuiescence(sequence, s.done, wait)
		output, _ = s.streams.drain()
	}
	return s.result(output)
}

func (s *bashSession) close(wait time.Duration) BashSessionOutput {
	output, sequence := s.streams.drain()
	s.mu.Lock()
	if s.endedAt.IsZero() {
		s.closed = true
		s.stopOnce.Do(func() { close(s.stop) })
	}
	s.mu.Unlock()
	if wait > 0 {
		s.streams.waitForQuiescence(sequence, s.done, wait)
	}
	suffix, _ := s.streams.drain()
	return s.result(output.append(suffix))
}

func (s *bashSession) finished() bool {
	select {
	case <-s.done:
		return true
	default:
		return false
	}
}

func (s *bashSession) touch() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.endedAt.IsZero() && !s.closed {
		s.lastUsed = time.Now()
	}
}

func (s *bashSession) result(output sessionOutput) BashSessionOutput {
	s.mu.Lock()
	defer s.mu.Unlock()
	status := "running"
	if !s.endedAt.IsZero() {
		status = "completed"
		if s.idleOut {
			status = "idle_timed_out"
		} else if s.timedOut {
			status = "timed_out"
		} else if s.closed {
			status = "closed"
		}
	} else if s.closed {
		status = "closing"
	}
	return BashSessionOutput{
		Status: status, Mode: s.mode,
		Output:   strings.ToValidUTF8(output.pty, "\uFFFD"),
		Stdout:   strings.ToValidUTF8(output.stdout, "\uFFFD"),
		Stderr:   strings.ToValidUTF8(output.stderr, "\uFFFD"),
		ExitCode: s.exitCode, TimedOut: s.timedOut || s.idleOut, IdleTimedOut: s.idleOut, Truncated: output.truncated,
		Persist: s.persist,
	}
}

func (output BashSessionOutput) withSessionID(sessionID string) BashSessionOutput {
	output.SessionID = sessionID
	return output
}

func (s *BashService) pruneSessionsLocked(now time.Time) {
	const retention = time.Hour
	for id, value := range s.sessions {
		value.mu.Lock()
		endedAt := value.endedAt
		value.mu.Unlock()
		if !endedAt.IsZero() && now.Sub(endedAt) > retention {
			delete(s.sessions, id)
		}
	}
}

// EndRun closes this chat turn's bash_session processes that were not marked
// persist=true. Completed sessions are dropped from the map; running ones are
// killed. Persist sessions that are still running survive until idle or
// lifetime timeout, or an explicit close.
func (s *BashService) EndRun(userID, sessionID string) {
	if s == nil {
		return
	}
	userID = strings.TrimSpace(userID)
	sessionID = strings.TrimSpace(sessionID)
	if userID == "" || sessionID == "" {
		return
	}
	owner := browserSessionName(userID, sessionID)
	s.sessionsMu.Lock()
	s.pruneSessionsLocked(time.Now())
	var victims []*bashSession
	for id, value := range s.sessions {
		if value.owner != owner {
			continue
		}
		value.mu.Lock()
		keep := value.persist && value.endedAt.IsZero() && !value.closed
		value.mu.Unlock()
		if keep {
			continue
		}
		delete(s.sessions, id)
		victims = append(victims, value)
	}
	s.sessionsMu.Unlock()

	wait := s.processWaitDelay + bashWaitCleanupGrace
	for _, value := range victims {
		value.opMu.Lock()
		value.close(0)
		value.opMu.Unlock()
		timer := time.NewTimer(wait)
		select {
		case <-value.done:
			timer.Stop()
		case <-timer.C:
		}
	}
}

func validateSessionWait(input *int) (time.Duration, error) {
	if input == nil {
		return defaultBashSessionWait, nil
	}
	if *input < 0 || *input > int(maxBashSessionWait/time.Millisecond) {
		return 0, toolError(ErrorInvalidArgument, "bash_session", "wait_ms must be between 0 and 30000", nil)
	}
	return time.Duration(*input) * time.Millisecond, nil
}

func terminalDimension(input *int, fallback int, name string) (int, error) {
	if input == nil {
		return fallback, nil
	}
	if *input < 1 || *input > 500 {
		return 0, toolError(ErrorInvalidArgument, "bash_session", name+" must be between 1 and 500", nil)
	}
	return *input, nil
}

func newBashSessionID() (string, error) {
	var value [16]byte
	if _, err := rand.Read(value[:]); err != nil {
		return "", err
	}
	return "session_" + hex.EncodeToString(value[:]), nil
}

type sessionOutput struct {
	pty       string
	stdout    string
	stderr    string
	truncated bool
}

func (o sessionOutput) empty() bool {
	return o.pty == "" && o.stdout == "" && o.stderr == ""
}

func (o sessionOutput) append(other sessionOutput) sessionOutput {
	return sessionOutput{
		pty: o.pty + other.pty, stdout: o.stdout + other.stdout,
		stderr: o.stderr + other.stderr, truncated: o.truncated || other.truncated,
	}
}

type sessionStreams struct {
	mu        sync.Mutex
	data      [3][]byte
	truncated [3]bool
	limit     int
	sequence  uint64
	changed   chan struct{}
}

func newSessionStreams(limit int) *sessionStreams {
	return &sessionStreams{limit: limit, changed: make(chan struct{})}
}

func (s *sessionStreams) writer(stream sessionStream) io.Writer {
	return sessionStreamWriter{streams: s, stream: stream}
}

type sessionStreamWriter struct {
	streams *sessionStreams
	stream  sessionStream
}

func (w sessionStreamWriter) Write(input []byte) (int, error) {
	w.streams.write(w.stream, input)
	return len(input), nil
}

func (s *sessionStreams) write(stream sessionStream, input []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	index := int(stream)
	if len(input) >= s.limit {
		s.data[index] = append(s.data[index][:0], input[len(input)-s.limit:]...)
		s.truncated[index] = true
	} else {
		overflow := len(s.data[index]) + len(input) - s.limit
		if overflow > 0 {
			copy(s.data[index], s.data[index][overflow:])
			s.data[index] = s.data[index][:len(s.data[index])-overflow]
			s.truncated[index] = true
		}
		s.data[index] = append(s.data[index], input...)
	}
	s.sequence++
	close(s.changed)
	s.changed = make(chan struct{})
}

func (s *sessionStreams) drain() (sessionOutput, uint64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	output := sessionOutput{
		pty: string(s.data[streamPTY]), stdout: string(s.data[streamStdout]),
		stderr:    string(s.data[streamStderr]),
		truncated: s.truncated[streamPTY] || s.truncated[streamStdout] || s.truncated[streamStderr],
	}
	for index := range s.data {
		s.data[index] = s.data[index][:0]
		s.truncated[index] = false
	}
	return output, s.sequence
}

func (s *sessionStreams) waitForQuiescence(sequence uint64, done <-chan struct{}, maximum time.Duration) {
	deadline := time.Now().Add(maximum)
	sawOutput := false
	for {
		s.mu.Lock()
		current := s.sequence
		changed := s.changed
		s.mu.Unlock()
		if current != sequence {
			sequence = current
			sawOutput = true
		}
		remaining := time.Until(deadline)
		if remaining <= 0 {
			return
		}
		wait := remaining
		if sawOutput && wait > sessionOutputQuiet {
			wait = sessionOutputQuiet
		}
		timer := time.NewTimer(wait)
		select {
		case <-changed:
			timer.Stop()
			continue
		case <-done:
			timer.Stop()
			return
		case <-timer.C:
			return
		}
	}
}
