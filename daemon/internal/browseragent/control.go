package browseragent

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
)

// EnsureControlLease waits for the current extension socket handshake and, if
// the extension supports control_leases during an active takeover without an
// acknowledged lease (for example after a service-worker reconnect), acquires a
// recovery grant before CDP retries resume. Legacy extensions without
// control_leases return nil.
func (r *CDPRelay) EnsureControlLease(ctx context.Context) error {
	if r == nil {
		return nil
	}
	r.mu.Lock()
	if err := r.waitExtensionHelloLocked(ctx, false); err != nil {
		r.mu.Unlock()
		return err
	}
	if r.closed || r.extConn == nil {
		r.mu.Unlock()
		return errors.New("browser extension not connected")
	}
	if r.controlRevoked {
		r.mu.Unlock()
		return errors.New("浏览器控制权已被用户接管，拒绝自动恢复")
	}
	needGrant := r.leaseRequired && r.controlLeaseID == ""
	supportsRecovery := r.extControlLeases && r.extLeaseRecovery
	r.mu.Unlock()
	if !needGrant {
		return nil
	}
	if !supportsRecovery {
		return errors.New("浏览器扩展版本不支持安全断线恢复，请重新加载 Tuka Browser Bridge 后重试")
	}
	return r.setControl(ctx, true, true)
}

// waitExtensionHelloLocked releases r.mu while waiting and returns with it held.
func (r *CDPRelay) waitExtensionHelloLocked(ctx context.Context, dropOnTimeout bool) error {
	for r.extConn != nil && !r.extHelloDone && !r.closed {
		ch, ext := r.connCh, r.extConn
		r.mu.Unlock()
		select {
		case <-ctx.Done():
			if dropOnTimeout {
				r.dropExtensionConn(ext, fmt.Sprintf("revoke browser control timed out waiting for hello: %v", ctx.Err()))
			}
			r.mu.Lock()
			return fmt.Errorf("wait for browser extension handshake: %w", ctx.Err())
		case <-ch:
			r.mu.Lock()
		}
	}
	return nil
}

// SetControl requires an acknowledgement from the extension. A closed CLI or
// WebSocket alone does not prove queued browser inputs have drained.
func (r *CDPRelay) SetControl(ctx context.Context, allow bool) error {
	return r.setControl(ctx, allow, false)
}

func (r *CDPRelay) setControl(ctx context.Context, allow, recovery bool) error {
	// Serialize grant/revoke handshakes; a late grant must not overtake revoke.
	r.controlMu.Lock()
	defer r.controlMu.Unlock()
	if ctx.Err() != nil {
		return ctx.Err()
	}
	r.mu.Lock()
	if !allow {
		r.controlRevoked = true
		r.activeActionNote = ""
		r.lastControlLeaseID = ""
		r.leaseRequired = false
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
		if recovery && r.controlRevoked {
			r.mu.Unlock()
			return errors.New("浏览器控制权已被用户接管，拒绝自动恢复")
		}
		r.controlReleased = false
		r.controlLeaseID = ""
		// Raise the CDP lease gate before sending the grant so no CDP client can
		// slip through between extension approval and daemon lease publication.
		r.leaseRequired = true
	}
	if err := r.waitExtensionHelloLocked(ctx, !allow); err != nil {
		r.mu.Unlock()
		return err
	}
	if allow && recovery && r.controlRevoked {
		r.mu.Unlock()
		return errors.New("浏览器控制权已被用户接管，拒绝自动恢复")
	}
	ext := r.extConn
	prevLeaseID := r.lastControlLeaseID
	if ext == nil || !r.extControlLeases {
		r.mu.Unlock()
		return errors.New("浏览器扩展尚不支持控制权确认，请在扩展管理页重新加载 Tuka Browser Bridge")
	}
	if allow && recovery && (!r.extLeaseRecovery || prevLeaseID == "") {
		r.mu.Unlock()
		return errors.New("浏览器扩展版本不支持安全断线恢复，请重新加载 Tuka Browser Bridge 后重试")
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
	reqPayload := map[string]any{"type": "control_lease", "id": id, "allow": allow}
	if recovery {
		reqPayload["recovery"] = true
		reqPayload["previousLeaseId"] = prevLeaseID
	}
	raw, _ := json.Marshal(reqPayload)
	if err := ext.writeTextContext(ctx, raw); err != nil {
		if !allow {
			// If revocation could not acquire ext.writeSem or deliver the revoke
			// frame (e.g. a stalled CDP write holds the write slot), drop the
			// extension socket immediately so the stalled frame cannot finish and
			// reach an active extension after revocation returns.
			r.dropExtensionConn(ext, fmt.Sprintf("revoke browser control write failed: %v", err))
		}
		return err
	}
	select {
	case result := <-ch:
		if result != "" {
			return errors.New(result)
		}
		if !allow {
			// Revoke confirmation does not send replay frames and must not block on
			// stalled extension state writes.
			r.mu.Lock()
			if r.extConn != ext || r.closed {
				r.mu.Unlock()
				return errors.New("browser extension changed during control handshake")
			}
			r.controlRevoked = true
			r.controlReleased = true
			r.mu.Unlock()
			return nil
		}
		if ctx.Err() != nil {
			return fmt.Errorf("browser control acknowledgement: %w", ctx.Err())
		}
		if err := r.lockStateWrite(ctx); err != nil {
			return fmt.Errorf("wait for extension state writer: %w", err)
		}
		defer r.unlockStateWrite()

		r.mu.Lock()
		if r.extConn != ext || r.closed {
			r.mu.Unlock()
			return errors.New("browser extension changed during control handshake")
		}
		if recovery && r.controlRevoked {
			r.mu.Unlock()
			return errors.New("浏览器控制权已被用户接管，拒绝自动恢复")
		}
		// Keep CDP gated (do not publish controlLeaseID yet) until takeover_state
		// and action_note replay frames have been written to the extension socket.
		var syncTakeover bool
		var syncActionNote string
		if r.takeoverCount > 0 {
			if r.extTakeoverState {
				syncTakeover = true
			}
			if r.extActionNotes && r.activeActionNote != "" {
				syncActionNote = r.activeActionNote
			}
		}
		r.mu.Unlock()

		if syncTakeover {
			if err := ext.writeTextContext(ctx, []byte(`{"type":"takeover_state","active":true}`)); err != nil {
				return fmt.Errorf("replay takeover state after control grant: %w", err)
			}
		}
		if syncActionNote != "" {
			payload, _ := json.Marshal(map[string]string{
				"type": "action_note",
				"text": syncActionNote,
			})
			if err := ext.writeTextContext(ctx, payload); err != nil {
				return fmt.Errorf("replay action note after control grant: %w", err)
			}
		}

		r.mu.Lock()
		if ctx.Err() != nil {
			r.mu.Unlock()
			return fmt.Errorf("browser control handshake expired before publish: %w", ctx.Err())
		}
		if r.extConn != ext || r.closed || (recovery && r.controlRevoked) {
			r.mu.Unlock()
			return errors.New("browser extension changed during control handshake")
		}
		r.controlRevoked = false
		r.controlReleased = false
		r.controlLeaseID = id
		r.lastControlLeaseID = id
		r.leaseRequired = true
		r.mu.Unlock()
		return nil
	case <-ctx.Done():
		return fmt.Errorf("browser control acknowledgement: %w", ctx.Err())
	}
}
