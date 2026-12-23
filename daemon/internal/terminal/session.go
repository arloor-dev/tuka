package terminal

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"os"
	"sync"
	"time"
)

const (
	Output     byte = 0x01
	StateFrame byte = 0x02
	Ping       byte = 0x03
	Reset      byte = 0x04
	ExitFrame  byte = 0x05

	writeTimeout = 2 * time.Second
	gracePeriod  = 700 * time.Millisecond
)

type State struct {
	Status   string `json:"status"`
	Shell    string `json:"shell"`
	Cwd      string `json:"cwd"`
	Busy     bool   `json:"busy"`
	Platform string `json:"platform"`
}

type Info struct {
	State
	ID        string    `json:"id"`
	Cols      uint16    `json:"cols"`
	Rows      uint16    `json:"rows"`
	CreatedAt time.Time `json:"createdAt"`
}

type Exit struct {
	ExitCode uint32 `json:"exitCode"`
	Reason   string `json:"reason"`
}

type Frame struct {
	Type    byte
	Seq     uint64
	Payload []byte
}

type Session struct {
	root           string
	detachTTL      time.Duration
	generation     uint64
	done           chan struct{}
	writeSlot      chan struct{}
	lastGeneration uint64
	lastInput      *uint64 // protected by writeSlot

	mu                 sync.Mutex
	proc               *process
	info               Info
	output             ring
	attached           *Attachment
	orphan, escalation *time.Timer
	reason             string
	exit               *Exit
}

func (s *Session) Info() Info {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.info
}

func (s *Session) Resize(size Size) error {
	if !size.Valid() {
		return os.ErrInvalid
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.reason != "" {
		return ErrClosed
	}
	if err := s.proc.Resize(size.Cols, size.Rows, size.PixelWidth, size.PixelHeight); err != nil {
		return err
	}
	s.info.Cols, s.info.Rows = size.Cols, size.Rows
	return nil
}

// Serialize retries with the original write. A timed-out write may have
// partially succeeded, so close the PTY instead of risking a replay.
func (s *Session) Input(ctx context.Context, data []byte, seq *uint64) error {
	return s.InputAt(ctx, data, seq, 0)
}
func (s *Session) InputAt(ctx context.Context, data []byte, seq *uint64, generation uint64) error {
	if len(data) > MaxInput {
		return ErrInputSize
	}
	timer := time.NewTimer(writeTimeout)
	defer timer.Stop()
	select {
	case s.writeSlot <- struct{}{}:
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return ErrTimeout
	}
	defer func() { <-s.writeSlot }()
	if err := ctx.Err(); err != nil {
		return err
	}
	s.mu.Lock()
	if s.reason != "" {
		s.mu.Unlock()
		return ErrClosed
	}
	if generation != s.generation {
		s.mu.Unlock()
		return ErrGeneration
	}
	writer := s.proc.writer
	s.mu.Unlock()
	if seq != nil && s.lastInput != nil && s.lastGeneration == generation {
		last := *s.lastInput
		if *seq == last {
			return nil
		}
		if *seq < last || *seq != last+1 {
			return ErrSequence
		}
	}
	result := make(chan error, 1)
	go func() {
		_, err := writer.Write(data)
		result <- err
	}()
	// Once submitted, finish even if the HTTP client disconnects.
	select {
	case err := <-result:
		if err != nil {
			s.Close(true)
			return err
		}
		if seq != nil {
			s.lastGeneration = generation
			s.lastInput = new(*seq)
		}
		return nil
	case <-timer.C:
		s.Close(true)
		return ErrTimeout
	}
}

func (s *Session) run() Exit {
	p := s.proc
	readDone := make(chan struct{})
	go func() {
		defer close(readDone)
		buf := make([]byte, 32<<10)
		for {
			n, err := p.reader.Read(buf)
			if n > 0 {
				s.mu.Lock()
				s.output.append(buf[:n])
				s.notify()
				s.mu.Unlock()
			}
			if err != nil {
				return
			}
		}
	}()
	waited := make(chan uint32, 1)
	go func() { waited <- p.wait() }()
	ticker := time.NewTicker(250 * time.Millisecond)
	defer ticker.Stop()
	for {
		select {
		case <-ticker.C:
			s.mu.Lock()
			if s.reason == "" {
				if busy := p.HasForegroundJob(); busy != s.info.Busy {
					s.info.Busy = busy
					s.notify()
				}
			}
			s.mu.Unlock()
		case code := <-waited:
			s.mu.Lock()
			if s.reason == "" {
				s.reason = "exited"
			}
			s.cancelOrphan()
			if s.escalation != nil {
				s.escalation.Stop()
			}
			s.proc = nil
			s.mu.Unlock()
			p.drain()
			<-readDone
			p.reader.Close()
			s.mu.Lock()
			s.info.Status, s.info.Busy = "exited", false
			s.exit = &Exit{code, s.reason}
			s.notify()
			s.mu.Unlock()
			return *s.exit
		}
	}
}

func (s *Session) Close(force bool) { s.stop("closed", force) }

func (s *Session) stop(reason string, force bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.stopLocked(reason, force)
}

func (s *Session) stopLocked(reason string, force bool) {
	if s.proc == nil || (s.reason != "" && !force) {
		return
	}
	if s.reason == "" {
		s.reason = reason
		s.info.Status = "closing"
		s.cancelOrphan()
		s.notify()
	}
	s.proc.Terminate(force)
	if !force {
		s.escalation = time.AfterFunc(gracePeriod, func() { s.stop(reason, true) })
	} else if s.escalation != nil {
		s.escalation.Stop()
	}
}

func (s *Session) cancelOrphan() {
	if s.orphan != nil {
		s.orphan.Stop()
		s.orphan = nil
	}
}

func (s *Session) startOrphanTimer(ttl time.Duration) {
	var timer *time.Timer
	timer = time.AfterFunc(ttl, func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.orphan == timer {
			s.stopLocked("closed", false)
		}
	})
	s.orphan = timer
}

// Attachment is a single consumer cursor. Only wakeups are coalesced, never
// queued output: slow clients catch up from the ring or receive a Reset.
type Attachment struct {
	ReplayEnd  uint64
	Generation uint64
	skip       *boundary
	Replay     string // initial backlog: "output", "exit" (read-only), or empty
	s          *Session
	wake       chan struct{}
	detached   chan struct{}
	seq        uint64
	state      State
}

func (s *Session) notify() {
	if a := s.attached; a != nil {
		select {
		case a.wake <- struct{}{}:
		default:
		}
	}
}

func (s *Session) Attach(after uint64) (*Attachment, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if after > s.output.endSeq {
		return nil, ErrSequence
	}
	s.cancelOrphan()
	if s.attached != nil {
		s.notify() // wake the displaced reader so it observes the replacement
		close(s.attached.detached)
	}
	a := &Attachment{s: s, seq: after, ReplayEnd: s.output.endSeq, Generation: s.generation, wake: make(chan struct{}, 1), detached: make(chan struct{})}
	if s.reason != "" {
		a.Replay = "exit"
	} else if after < s.output.endSeq {
		a.Replay = "output"
	}
	s.attached = a
	return a, nil
}

func (a *Attachment) Detach() {
	s := a.s
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.attached == a {
		s.notify()
		close(a.detached)
		s.attached = nil
		if s.reason == "" {
			s.startOrphanTimer(s.detachTTL)
		}
	}
}

func (a *Attachment) Wake() <-chan struct{} { return a.wake }

// Next returns false on preemption and a zero frame when caught up.
// The caller waits on Wake (or a heartbeat) only after a zero frame.
func (a *Attachment) Next() (Frame, bool) {
	s := a.s
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.attached != a {
		return Frame{}, false
	}
	if s.exit == nil && a.state != s.info.State {
		a.state = s.info.State
		payload, _ := json.Marshal(a.state)
		return Frame{StateFrame, a.seq, payload}, true
	}
	if a.seq < s.output.baseSeq {
		// Wait for an admitted write to finish before publishing the new
		// generation. Never hold the ring lock while waiting on the pipe.
		s.mu.Unlock()
		s.writeSlot <- struct{}{}
		defer func() { <-s.writeSlot }()
		s.mu.Lock()
		if s.attached != a {
			return Frame{}, false
		}
		s.generation++
		a.Generation = s.generation
		a.seq = s.output.baseSeq
		a.ReplayEnd = s.output.endSeq
		scan := s.output.base
		a.skip = &scan
		payload := make([]byte, 16)
		binary.BigEndian.PutUint64(payload, a.Generation)
		binary.BigEndian.PutUint64(payload[8:], a.ReplayEnd)
		return Frame{Reset, a.seq, payload}, true
	}
	if a.skip != nil {
		start := a.seq
		for _, ch := range s.output.chunk(a.seq) {
			if a.skip.safe() {
				break
			}
			a.skip.advance(ch)
			a.seq++
		}
		if a.skip.safe() {
			a.skip = nil
		}
		if a.seq != start {
			// Reset continuation: move past the unusable prefix without
			// injecting any part of it into the desktop parser.
			var marker []byte
			if a.skip == nil {
				marker = []byte{1}
			}
			return Frame{Reset, a.seq, marker}, true
		}
	}
	if a.seq < s.output.endSeq {
		f := s.output.after(a.seq)
		if a.seq < a.ReplayEnd && f.Seq > a.ReplayEnd {
			f.Payload = f.Payload[:a.ReplayEnd-a.seq]
			f.Seq = a.ReplayEnd
		}
		a.seq = f.Seq
		return f, true
	}
	if s.exit != nil {
		payload, _ := json.Marshal(s.exit)
		return Frame{ExitFrame, a.seq, payload}, true
	}
	return Frame{Seq: a.seq}, true
}
