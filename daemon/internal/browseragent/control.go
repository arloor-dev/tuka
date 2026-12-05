package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
)

// SetControl requires an acknowledgement from the extension. A closed CLI or
// WebSocket alone does not prove queued browser inputs have drained.
func (r *CDPRelay) SetControl(ctx context.Context, allow bool) error {
	// Serialize grant/revoke handshakes; a late grant must not overtake revoke.
	r.controlMu.Lock()
	defer r.controlMu.Unlock()
	if ctx.Err() != nil {
		return ctx.Err()
	}
	r.mu.Lock()
	if !allow {
		r.controlRevoked = true
		if r.controlReleased {
			r.mu.Unlock()
			return nil
		}
		// Retire this generation even when the acknowledgement times out.
		// A later notice cannot cancel the next task using the shared slot.
		defer func() {
			r.mu.Lock()
			r.controlLeaseID = ""
			r.mu.Unlock()
		}()
	} else {
		r.controlReleased = false
		r.controlLeaseID = ""
	}
	ext := r.extConn
	if ext == nil || !r.extControlLeases {
		r.mu.Unlock()
		return errors.New("浏览器扩展尚不支持控制权确认，请在扩展管理页重新加载 Tuka Browser Bridge")
	}
	id := fmt.Sprintf("control-%d", r.pingSeq.Add(1))
	if r.pendingControl == nil {
		r.pendingControl = map[string]chan string{}
	}
	ch := make(chan string, 1)
	r.pendingControl[id] = ch
	r.mu.Unlock()
	defer func() { r.mu.Lock(); delete(r.pendingControl, id); r.mu.Unlock() }()
	if !allow {
		// Do not send client_disconnected here: it would discard the extension's
		// attached-tab inventory before the acknowledged revocation can verify it.
		r.mu.Lock()
		cdp := r.cdpConn
		r.cdpConn = nil
		r.mu.Unlock()
		if cdp != nil {
			cdp.close()
		}
	}
	raw, _ := json.Marshal(map[string]any{"type": "control_lease", "id": id, "allow": allow})
	if err := ext.writeText(raw); err != nil {
		return err
	}
	select {
	case result := <-ch:
		if result != "" {
			return errors.New(result)
		}
		r.mu.Lock()
		defer r.mu.Unlock()
		if r.extConn != ext {
			return errors.New("browser extension changed during control handshake")
		}
		r.controlRevoked = !allow
		r.controlReleased = !allow
		if allow {
			r.controlLeaseID = id
		}
		return nil
	case <-ctx.Done():
		return fmt.Errorf("browser control acknowledgement: %w", ctx.Err())
	}
}
