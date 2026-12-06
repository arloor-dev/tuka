package api

import (
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"net/http"
	"strconv"
	"strings"
	"time"
)

const mediaTicketTTL = 15 * time.Minute

func newTicketSalt() [32]byte {
	var salt [32]byte
	_, _ = rand.Read(salt[:])
	return salt
}

func (s *Server) signMediaTicket(keyHash [sha256.Size]byte, exp time.Time) string {
	expStr := strconv.FormatInt(exp.Unix(), 10)
	mac := hmac.New(sha256.New, append(keyHash[:], s.ticketSalt[:]...))
	_, _ = mac.Write([]byte("tuka-media-ticket:v1:" + expStr))
	sig := base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
	return expStr + "." + sig
}

func (s *Server) verifyMediaTicket(ticket string, keyHash [sha256.Size]byte) bool {
	parts := strings.Split(ticket, ".")
	if len(parts) != 2 {
		return false
	}
	expUnix, err := strconv.ParseInt(parts[0], 10, 64)
	if err != nil {
		return false
	}
	if time.Now().Unix() > expUnix {
		return false
	}
	expected := s.signMediaTicket(keyHash, time.Unix(expUnix, 0))
	return hmac.Equal([]byte(ticket), []byte(expected))
}

func (s *Server) issueMediaTicket(w http.ResponseWriter, r *http.Request) {
	if _, ok := s.userID(w, r); !ok {
		return
	}
	var keyHash [sha256.Size]byte
	if AuthScopeFromContext(r.Context()) == ScopeRemoteClient {
		remoteHash, ok := s.currentRemoteKeyHash()
		if !ok {
			writeError(w, http.StatusUnauthorized, "unauthorized", "远程访问凭据未配置")
			return
		}
		keyHash = remoteHash
	} else {
		keyHash = s.internalAPIKeyHash
	}
	expiresAt := time.Now().UTC().Add(mediaTicketTTL)
	ticket := s.signMediaTicket(keyHash, expiresAt)
	writeJSON(w, http.StatusOK, map[string]any{
		"ticket":    ticket,
		"expiresAt": expiresAt.Format(time.RFC3339),
	})
}
