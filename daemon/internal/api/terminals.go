package api

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net/http"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/terminal"
	"github.com/arloor/tuka/daemon/internal/tunnel"
	"github.com/arloor/tuka/daemon/internal/workspace"
)

func (s *Server) remoteTerminalEnabled() bool {
	return s.cfg.Terminals != nil && s.cfg.Terminals.Enabled()
}

func (s *Server) SetRemoteTerminalEnabled(enabled bool) {
	if enabled {
		s.cfg.Terminals.Enable()
		return
	}
	s.cfg.Terminals.CloseAll(context.Background())
}

func (s *Server) terminalRequest(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	if !manage(r) || !s.remoteTerminalEnabled() {
		writeError(w, 403, "forbidden", "此连接无权使用远程终端")
		return
	}
	m := s.cfg.Terminals
	id := r.PathValue("id")
	// V1 interprets Reset metadata as PTY output. Reject before spawning
	// or displacing an existing reader. Listing remains backward compatible.
	if (id != "" || r.Method == http.MethodPost) && r.Header.Get("X-Terminal-Protocol") != "2" {
		writeError(w, 426, "terminal_upgrade_required", "请升级桌面端以使用远程终端 V2")
		return
	}
	w.Header().Set("X-Terminal-Protocol", "2")
	if id == "" {
		if r.Method == http.MethodPost {
			s.createTerminal(w, r)
			return
		}
		writeJSON(w, 200, map[string]any{
			"terminals": m.List(),
			// Keep the legacy field. One workspace can use the entire instance quota.
			"limits": map[string]int{"maxLive": terminal.MaxLive, "maxPerWorkspace": terminal.MaxLive},
		})
		return
	}
	session := m.Get(id)
	if session == nil && (r.Method == http.MethodGet || r.Method == http.MethodHead) {
		session = m.Exited(id)
	}
	if session == nil {
		writeError(w, 404, "not_found", "终端不存在或已退出")
		return
	}
	switch {
	case r.Method == http.MethodDelete:
		force := r.URL.Query().Get("force")
		if force != "" && force != "0" && force != "1" {
			writeError(w, 400, "invalid_argument", "force 必须为 0 或 1")
			return
		}
		session.Close(force == "1")
		w.WriteHeader(http.StatusAccepted)
	case r.Method == http.MethodGet || r.Method == http.MethodHead:
		s.streamTerminal(w, r, session)
	case strings.HasSuffix(r.Pattern, "/resize"):
		var size terminal.Size
		if decodeJSON(r.Body, 2048, &size) != nil || !size.Valid() {
			writeError(w, 400, "invalid_argument", "终端尺寸无效")
			return
		}
		if err := session.Resize(size); err != nil {
			writeError(w, 409, "terminal_unavailable", "无法调整终端尺寸")
			return
		}
		w.WriteHeader(http.StatusNoContent)
	case strings.HasSuffix(r.Pattern, "/input"):
		terminalInput(w, r, session)
	default:
		http.NotFound(w, r)
	}
}

func (s *Server) createTerminal(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var input struct {
		terminal.Size
		Cwd       string `json:"cwd"`
		ProjectID string `json:"projectId"`
		SessionID string `json:"sessionId"`
	}
	if decodeJSON(r.Body, 64<<10, &input) != nil || !input.Valid() {
		writeError(w, 400, "invalid_argument", "终端参数无效")
		return
	}
	if input.SessionID != "" || input.ProjectID != "" {
		r = r.Clone(r.Context())
		q := r.URL.Query()
		q.Set("sessionId", input.SessionID)
		q.Set("projectId", input.ProjectID)
		r.URL.RawQuery = q.Encode()
	}
	roots, ok := s.resolveWorkspaceRoots(w, r, user)
	if !ok {
		return
	}
	if input.Cwd == "" && len(roots) > 0 {
		input.Cwd = roots[0]
	}
	denied := s.cfg.WorkspaceLoader.Denied
	if s.cfg.WorkDataDir != "" {
		denied = append(slices.Clone(denied), s.cfg.WorkDataDir)
	}
	cwd, err := workspace.BrowseRoot(input.Cwd, denied)
	if err != nil {
		if errors.Is(err, os.ErrPermission) {
			writeError(w, 403, "forbidden", "禁止使用该终端目录")
		} else {
			writeError(w, 400, "invalid_workspace", "终端目录不可用")
		}
		return
	}
	authorized := false
	for _, candidate := range roots {
		if resolved, err := workspace.BrowseRoot(candidate, denied); err == nil && workspace.Within(resolved, cwd) {
			authorized = true
			break
		}
	}
	if !authorized {
		writeError(w, 403, "forbidden", "终端目录不在当前工作区内")
		return
	}
	client := "local"
	if _, paired := r.Context().Value(tunnel.DeviceIDKey{}).(string); paired {
		client = "relay"
	} else if directManagement(r) {
		client = "instance"
	}
	session, err := s.cfg.Terminals.Create(cwd, client, input.Size)
	switch {
	case errors.Is(err, terminal.ErrConPTY):
		writeError(w, 424, "terminal_runtime_missing", "请修复远端 Windows 终端组件 conpty.dll 和 OpenConsole.exe")
	case errors.Is(err, terminal.ErrLimit):
		writeError(w, 429, "terminal_limit", "已达到终端数量上限")
	case errors.Is(err, terminal.ErrDisabled):
		writeError(w, 403, "forbidden", "远程终端已禁用")
	case err != nil:
		writeError(w, 503, "terminal_unavailable", "无法启动终端，请检查目录与默认 Shell")
	default:
		writeJSON(w, 201, session.Info())
	}
}

func terminalInput(w http.ResponseWriter, r *http.Request, session *terminal.Session) {
	var seq *uint64
	if values := r.Header.Values("X-Terminal-Seq"); len(values) > 0 {
		n, err := strconv.ParseUint(values[0], 10, 64)
		if err != nil || len(values) != 1 {
			writeError(w, 400, "invalid_argument", "无效的输入序号")
			return
		}
		seq = &n
	}
	data, err := io.ReadAll(io.LimitReader(r.Body, terminal.MaxInput+1))
	if err != nil {
		writeError(w, 400, "invalid_argument", "无法读取终端输入")
		return
	}
	generation := uint64(0)
	if h := r.Header.Get("X-Terminal-Generation"); h != "" && len(r.Header.Values("X-Terminal-Generation")) == 1 {
		generation, err = strconv.ParseUint(h, 10, 64)
		if err != nil {
			writeError(w, 400, "invalid_argument", "无效的终端输入代次")
			return
		}
	} else {
		writeError(w, 400, "invalid_argument", "缺少终端输入代次")
		return
	}
	switch err := session.InputAt(r.Context(), data, seq, generation); err {
	case terminal.ErrGeneration:
		writeError(w, 412, "stale_input", "终端输出已重置，未重复写入")
	case nil:
		w.WriteHeader(http.StatusNoContent)
	case terminal.ErrInputSize:
		writeError(w, 413, "input_too_large", "终端输入过长")
	case terminal.ErrSequence:
		writeError(w, 409, "invalid_sequence", "终端输入序号不连续")
	case terminal.ErrTimeout:
		writeError(w, 504, "timeout", "终端输入超时")
	default:
		writeError(w, 409, "terminal_unavailable", "终端不可写")
	}
}

func (s *Server) streamTerminal(w http.ResponseWriter, r *http.Request, session *terminal.Session) {
	var after uint64
	if values := r.URL.Query()["afterSeq"]; len(values) > 0 {
		n, err := strconv.ParseUint(values[0], 10, 64)
		if err != nil || len(values) != 1 {
			writeError(w, 400, "invalid_argument", "无效的输出偏移量")
			return
		}
		after = n
	}
	// HEAD must never take over an existing stream.
	if r.Method == http.MethodHead {
		w.Header().Set("Content-Type", "application/vnd.tuka.terminal-stream")
		return
	}
	changed, _ := r.Context().Value(remoteKeyChangedKey{}).(chan struct{})
	select {
	case <-changed:
		writeError(w, 401, "unauthorized", "远程访问凭据已失效")
		return
	default:
	}
	stream, err := session.Attach(after)
	if err != nil {
		writeError(w, 409, "invalid_sequence", "输出偏移量超出终端范围")
		return
	}
	defer stream.Detach()
	w.Header().Set("X-Terminal-Replay-End", strconv.FormatUint(stream.ReplayEnd, 10))
	w.Header().Set("X-Terminal-Generation", strconv.FormatUint(stream.Generation, 10))
	if stream.Replay != "" {
		w.Header().Set("X-Terminal-Replay", stream.Replay)
	}
	w.Header().Set("Content-Type", "application/vnd.tuka.terminal-stream")
	w.Header().Set("X-Accel-Buffering", "no")
	ctrl := http.NewResponseController(w)
	defer ctrl.SetWriteDeadline(time.Time{})
	interval := s.cfg.SSEKeepaliveInterval
	if interval <= 0 {
		interval = 20 * time.Second
	}
	ping := time.NewTicker(interval)
	defer ping.Stop()
	for r.Context().Err() == nil {
		frame, ok := stream.Next()
		if !ok {
			return
		}
		if frame.Type == 0 {
			select {
			case <-changed:
				return
			case <-r.Context().Done():
				return
			case <-stream.Wake():
				continue
			case <-ping.C:
				frame.Type = terminal.Ping
			}
		}
		// Also check on a continuously busy PTY that never waits on Wake.
		select {
		case <-changed:
			return
		default:
		}
		var header [13]byte
		header[0] = frame.Type
		binary.BigEndian.PutUint64(header[1:9], frame.Seq)
		binary.BigEndian.PutUint32(header[9:], uint32(len(frame.Payload)))
		_ = ctrl.SetWriteDeadline(time.Now().Add(s.cfg.SSEWriteTimeout))
		if _, err := w.Write(header[:]); err != nil {
			return
		}
		if len(frame.Payload) > 0 {
			if _, err := w.Write(frame.Payload); err != nil {
				return
			}
		}
		if ctrl.Flush() != nil || frame.Type == terminal.ExitFrame {
			return
		}
		_ = ctrl.SetWriteDeadline(time.Time{})
	}
}
