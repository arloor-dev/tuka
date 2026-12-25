package api

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
)

// A QR code admits a single client-chosen random credential. Store only
// digests. Concurrent probes from the same client are idempotent, including
// when the first response is lost. Rotating the local remote key revokes all.
type pairings struct {
	mu      sync.Mutex
	pending string
	expires time.Time
	grants  map[string]localsettings.PairedDevice
	active  map[*context.CancelFunc]string
	// Device lifetime is independent of individual HTTP connections. The
	// random reference, not the device digest, can be saved on a parked question.
	leases map[string]asyncLease
}

const (
	DefaultCLIPairingTTL = 4 * time.Hour
	DefaultPairingTTL    = 5 * time.Minute
	MinPairingTTL        = time.Minute
	MaxPairingTTL        = 30 * 24 * time.Hour
)

// ParsePairingTTL validates a pairing link lifetime such as 5m or 24h.
func ParsePairingTTL(raw string) (time.Duration, error) {
	ttl, err := time.ParseDuration(raw)
	if err != nil {
		return 0, errors.New("配对码有效期格式无效，请使用如 30m、24h 的时长")
	}
	if ttl < MinPairingTTL || ttl > MaxPairingTTL {
		return 0, errors.New("配对码有效期需在 1 分钟到 30 天之间")
	}
	return ttl, nil
}

func (s *Server) pairingPayload(cfg localsettings.RemoteAccessConfig, ttl time.Duration) map[string]string {
	out := buildRemoteTokenRevealPayload(cfg, s.cfg.Remote)
	if !cfg.Tunnel.Enabled || out["relayBaseUrl"] == "" {
		return out
	}
	nonce := make([]byte, 32)
	rand.Read(nonce)
	pair := hex.EncodeToString(nonce)
	p := &s.paired
	p.mu.Lock()
	p.pending = cfg.Tunnel.InstanceID + "." + pair
	p.expires = time.Now().Add(ttl)
	p.mu.Unlock()
	host, _ := os.Hostname()
	q := url.Values{"url": {out["relayBaseUrl"]}, "v": {"2"}, "name": {host}, "pair": {pair}}
	out["relayConnectUrl"] = "tuka://connect?" + q.Encode()
	out["connectUrl"] = out["relayConnectUrl"]
	return out
}

func (s *Server) grantFile() string { return filepath.Join(s.cfg.WorkDataDir, "relay-devices.json") }

func (s *Server) loadGrants() error {
	if s.paired.grants == nil {
		var grants map[string]localsettings.PairedDevice
		data, err := os.ReadFile(s.grantFile())
		if os.IsNotExist(err) {
			grants = make(map[string]localsettings.PairedDevice)
		} else if err != nil {
			return err
		} else if err = json.Unmarshal(data, &grants); err != nil {
			return err
		}
		if grants == nil {
			grants = make(map[string]localsettings.PairedDevice)
		}
		s.paired.grants = grants
	}
	return nil
}

func (s *Server) saveGrants() error {
	data, err := json.Marshal(s.paired.grants)
	if err != nil {
		return err
	}
	tmp, err := os.CreateTemp(s.cfg.WorkDataDir, ".relay-devices-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	_, err = tmp.Write(data)
	closeErr := tmp.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	return os.Rename(tmp.Name(), s.grantFile())
}

// Pairing grants management. X-Tuka-Client is only a label for the device list.
func (s *Server) authorizeDevice(r *http.Request, root [32]byte, pin string, cancel *context.CancelFunc) bool {
	if s.cfg.WorkDataDir == "" || !s.validManagementRequest(r) {
		return false
	}
	value, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer t2.")
	if !ok || len(value) != 3*64+2 {
		return false
	}
	fields := strings.Split(value, ".")
	if len(fields) != 3 || fields[0] != pin {
		return false
	}
	for _, field := range fields {
		if !localsettings.IsValidHex64(field) {
			return false
		}
	}
	hash := sha256.Sum256(append(root[:], value...))
	id := hex.EncodeToString(hash[:])
	p := &s.paired
	p.mu.Lock()
	defer p.mu.Unlock()
	if s.loadGrants() != nil {
		return false
	}
	if _, ok := p.grants[id]; !ok {
		if p.pending != fields[0]+"."+fields[1] || !time.Now().Before(p.expires) || len(p.grants) >= 128 {
			return false
		}
		client := r.Header.Get("X-Tuka-Client")
		switch client {
		case "Android", "Web", "Desktop":
		default:
			client = "Tuka"
		}
		p.grants[id] = localsettings.PairedDevice{Client: client, Created: time.Now().Format("2006-01-02 15:04:05")}
		if s.saveGrants() != nil {
			delete(p.grants, id)
			return false
		}
		p.pending = ""
	}
	if p.active == nil {
		p.active = make(map[*context.CancelFunc]string)
	}
	p.active[cancel] = id
	return true
}

func (s *Server) relayDevices(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	if _, ok := s.userID(w, r); !ok {
		return
	}
	p := &s.paired
	p.mu.Lock()
	defer p.mu.Unlock()
	if err := s.loadGrants(); err != nil {
		s.internalError(w, "load devices", err)
		return
	}
	if r.Method == "DELETE" {
		id := r.PathValue("id")
		delete(p.grants, id)
		if lease, ok := p.leases[id]; ok {
			close(lease.done)
			delete(p.leases, id)
		}
		for c, device := range p.active {
			if device == id {
				(*c)()
			}
		}
		if err := s.saveGrants(); err != nil {
			p.grants = nil
			s.internalError(w, "revoke device", err)
			return
		}
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, 200, p.grants)
}
