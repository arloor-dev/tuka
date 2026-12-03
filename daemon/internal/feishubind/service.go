package feishubind

import (
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"math/big"
	"regexp"
	"strings"
	"time"
)

const (
	// PrivateUserPrefix is the ADK user namespace used by unbound Feishu DMs.
	PrivateUserPrefix = "feishu:private:"
	// ScheduleUserPrefix is the legacy ADK user namespace for scheduled-task runs.
	ScheduleUserPrefix = "feishu:schedule:"
	tokenTTL           = 10 * time.Minute
	pairingAlphabet    = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"
	pairingCodeLength  = 6
)

var (
	// ErrNotConfigured reports that the binding service is disabled.
	ErrNotConfigured = errors.New("feishu binding service is not configured")
	// ErrTokenInvalid reports a missing or unknown pairing code.
	ErrTokenInvalid = errors.New("feishu pairing code is invalid")
	// ErrTokenExpired reports a pairing code that has expired.
	ErrTokenExpired = errors.New("feishu pairing code has expired")
	// ErrOpenIDTaken reports that the Feishu user is bound to another account.
	ErrOpenIDTaken = errors.New("feishu user is bound to another account")
	// ErrUserTaken reports that the local user is already bound to another Feishu user.
	ErrUserTaken  = errors.New("account is bound to another feishu user")
	openIDPattern = regexp.MustCompile(`^[A-Za-z0-9_-]{1,128}$`)
	tokenPattern  = regexp.MustCompile(`^[A-Za-z0-9_-]{6,64}$`)
)

type bindingStore interface {
	lookupByOpenID(ctx context.Context, openID string) (Binding, error)
	lookupByUserID(ctx context.Context, userID string) (Binding, error)
	insertBinding(ctx context.Context, binding Binding) error
	deleteByOpenID(ctx context.Context, openID string) (bool, error)
	deleteByUserID(ctx context.Context, userID string) (bool, error)
	replaceToken(ctx context.Context, token Token) error
	getToken(ctx context.Context, value string) (Token, error)
	listPendingTokens(ctx context.Context, now time.Time) ([]Token, error)
	deleteToken(ctx context.Context, value string) error
}

// Service issues one-time 6-character pairing codes for Feishu DMs, confirms
// them from the Tuka Desktop settings UI, and resolves Feishu open_ids.
type Service struct {
	store bindingStore
	now   func() time.Time
	token func() (string, error)
}

// Status is the local user's Feishu binding status.
type Status struct {
	Bound   bool      `json:"bound"`
	OpenID  string    `json:"openId,omitempty"`
	BoundAt time.Time `json:"boundAt,omitempty"`
}

// TokenInspect is the pre-confirmation inspection view of a pairing code.
type TokenInspect struct {
	Valid        bool   `json:"valid"`
	Reason       string `json:"reason,omitempty"`
	Conflict     string `json:"conflict,omitempty"`
	AlreadyBound bool   `json:"alreadyBound,omitempty"`
	OpenID       string `json:"openId,omitempty"`
}

// NewService builds the local SQLite-backed Feishu binding service.
func NewService(store *Store) (*Service, error) {
	if store == nil {
		return nil, fmt.Errorf("feishu binding store is required")
	}
	return newService(store), nil
}

func newService(store bindingStore) *Service {
	return &Service{
		store: store,
		now:   func() time.Time { return time.Now().UTC() },
		token: randomPairingCode,
	}
}

// CreatePairingCode issues a one-time 6-character pairing code for this Feishu open_id.
func (s *Service) CreatePairingCode(ctx context.Context, openID string) (string, time.Time, error) {
	if s == nil {
		return "", time.Time{}, ErrNotConfigured
	}
	openID = strings.TrimSpace(openID)
	if !openIDPattern.MatchString(openID) {
		return "", time.Time{}, fmt.Errorf("invalid feishu open id")
	}
	value, err := s.token()
	if err != nil {
		return "", time.Time{}, err
	}
	now := s.now()
	expiresAt := now.Add(tokenTTL)
	if err := s.store.replaceToken(ctx, Token{
		Value:     strings.ToUpper(strings.TrimSpace(value)),
		OpenID:    openID,
		ExpiresAt: expiresAt,
		CreatedAt: now,
	}); err != nil {
		return "", time.Time{}, err
	}
	return strings.ToUpper(strings.TrimSpace(value)), expiresAt, nil
}

// ListPending returns currently unexpired pairing requests for display in the desktop UI.
func (s *Service) ListPending(ctx context.Context) ([]Token, error) {
	if s == nil {
		return nil, nil
	}
	return s.store.listPendingTokens(ctx, s.now())
}

// BoundUserID returns the local product user bound to this Feishu open_id.
func (s *Service) BoundUserID(ctx context.Context, openID string) (string, bool, error) {
	if s == nil {
		return "", false, nil
	}
	binding, err := s.store.lookupByOpenID(ctx, strings.TrimSpace(openID))
	if errors.Is(err, ErrNotFound) {
		return "", false, nil
	}
	if err != nil {
		return "", false, err
	}
	return binding.UserID, true, nil
}

// UnbindOpenID removes the binding for this Feishu user.
func (s *Service) UnbindOpenID(ctx context.Context, openID string) (bool, error) {
	if s == nil {
		return false, nil
	}
	return s.store.deleteByOpenID(ctx, strings.TrimSpace(openID))
}

// UnbindUser removes the binding for this local product user.
func (s *Service) UnbindUser(ctx context.Context, userID string) (bool, error) {
	if s == nil {
		return false, nil
	}
	return s.store.deleteByUserID(ctx, strings.TrimSpace(userID))
}

// Status reports whether the local product user currently has a Feishu binding.
func (s *Service) Status(ctx context.Context, userID string) (Status, error) {
	if s == nil {
		return Status{}, nil
	}
	binding, err := s.store.lookupByUserID(ctx, strings.TrimSpace(userID))
	if errors.Is(err, ErrNotFound) {
		return Status{}, nil
	}
	if err != nil {
		return Status{}, err
	}
	return Status{Bound: true, OpenID: binding.OpenID, BoundAt: binding.BoundAt}, nil
}

// InspectToken inspects a pairing code before confirmation.
func (s *Service) InspectToken(ctx context.Context, token, userID string) (TokenInspect, error) {
	if s == nil {
		return TokenInspect{Reason: "not_found"}, nil
	}
	issued, err := s.loadToken(ctx, token)
	if errors.Is(err, ErrTokenInvalid) {
		return TokenInspect{Reason: "not_found"}, nil
	}
	if errors.Is(err, ErrTokenExpired) {
		return TokenInspect{Reason: "expired"}, nil
	}
	if err != nil {
		return TokenInspect{}, err
	}
	inspect := TokenInspect{Valid: true, OpenID: issued.OpenID}
	openBinding, openErr := s.store.lookupByOpenID(ctx, issued.OpenID)
	if openErr != nil && !errors.Is(openErr, ErrNotFound) {
		return TokenInspect{}, openErr
	}
	_, userErr := s.store.lookupByUserID(ctx, strings.TrimSpace(userID))
	if userErr != nil && !errors.Is(userErr, ErrNotFound) {
		return TokenInspect{}, userErr
	}
	switch {
	case openErr == nil && openBinding.UserID == strings.TrimSpace(userID):
		inspect.AlreadyBound = true
	case openErr == nil:
		inspect.Conflict = "open_id_taken"
	case userErr == nil:
		inspect.Conflict = "user_taken"
	}
	return inspect, nil
}

// Confirm consumes a pairing code and binds the Feishu open_id to the local product user.
func (s *Service) Confirm(ctx context.Context, token, userID string) (Binding, error) {
	if s == nil {
		return Binding{}, ErrNotConfigured
	}
	userID = strings.TrimSpace(userID)
	if userID == "" {
		return Binding{}, fmt.Errorf("user id is required")
	}
	normalized := normalizeCode(token)
	issued, err := s.loadToken(ctx, normalized)
	if errors.Is(err, ErrTokenExpired) {
		_ = s.store.deleteToken(ctx, normalized)
		return Binding{}, err
	}
	if err != nil {
		return Binding{}, err
	}
	openBinding, openErr := s.store.lookupByOpenID(ctx, issued.OpenID)
	if openErr != nil && !errors.Is(openErr, ErrNotFound) {
		return Binding{}, openErr
	}
	_, userErr := s.store.lookupByUserID(ctx, userID)
	if userErr != nil && !errors.Is(userErr, ErrNotFound) {
		return Binding{}, userErr
	}
	if openErr == nil && openBinding.UserID == userID {
		_ = s.store.deleteToken(ctx, issued.Value)
		return openBinding, nil
	}
	if openErr == nil {
		return Binding{}, ErrOpenIDTaken
	}
	if userErr == nil {
		return Binding{}, ErrUserTaken
	}
	binding := Binding{OpenID: issued.OpenID, UserID: userID, BoundAt: s.now()}
	if err := s.store.insertBinding(ctx, binding); err != nil {
		if errors.Is(err, ErrAlreadyExists) {
			return s.confirmAfterCollision(ctx, issued.OpenID, userID)
		}
		return Binding{}, err
	}
	_ = s.store.deleteToken(ctx, issued.Value)
	return binding, nil
}

func (s *Service) confirmAfterCollision(ctx context.Context, openID, userID string) (Binding, error) {
	openBinding, openErr := s.store.lookupByOpenID(ctx, openID)
	if openErr == nil && openBinding.UserID == userID {
		return openBinding, nil
	}
	if openErr == nil {
		return Binding{}, ErrOpenIDTaken
	}
	userBinding, userErr := s.store.lookupByUserID(ctx, userID)
	if userErr == nil && userBinding.OpenID != openID {
		return Binding{}, ErrUserTaken
	}
	if userErr == nil {
		return userBinding, nil
	}
	return Binding{}, ErrAlreadyExists
}

// ResolveSkillUserID maps a Feishu private or scheduled-task session identity
// to the bound local product user.
func (s *Service) ResolveSkillUserID(ctx context.Context, sessionUserID string) string {
	sessionUserID = strings.TrimSpace(sessionUserID)
	if s == nil {
		return sessionUserID
	}
	openID, ok := boundOpenID(sessionUserID)
	if !ok {
		return sessionUserID
	}
	binding, err := s.store.lookupByOpenID(ctx, openID)
	if err != nil {
		return sessionUserID
	}
	return binding.UserID
}

func (s *Service) loadToken(ctx context.Context, value string) (Token, error) {
	normalized := normalizeCode(value)
	if !tokenPattern.MatchString(normalized) {
		return Token{}, ErrTokenInvalid
	}
	token, err := s.store.getToken(ctx, normalized)
	if errors.Is(err, ErrNotFound) {
		return Token{}, ErrTokenInvalid
	}
	if err != nil {
		return Token{}, err
	}
	if !s.now().Before(token.ExpiresAt) {
		return Token{}, ErrTokenExpired
	}
	return token, nil
}

func normalizeCode(raw string) string {
	return strings.ToUpper(strings.ReplaceAll(strings.TrimSpace(raw), "-", ""))
}

func boundOpenID(sessionUserID string) (string, bool) {
	if openID, ok := openIDWithPrefix(sessionUserID, PrivateUserPrefix); ok {
		return openID, true
	}
	return openIDWithPrefix(sessionUserID, ScheduleUserPrefix)
}

func openIDWithPrefix(sessionUserID, prefix string) (string, bool) {
	if !strings.HasPrefix(sessionUserID, prefix) {
		return "", false
	}
	openID := strings.TrimSpace(strings.TrimPrefix(sessionUserID, prefix))
	if !openIDPattern.MatchString(openID) {
		return "", false
	}
	return openID, true
}

func randomPairingCode() (string, error) {
	var out strings.Builder
	out.Grow(pairingCodeLength)
	maxIdx := big.NewInt(int64(len(pairingAlphabet)))
	for i := 0; i < pairingCodeLength; i++ {
		n, err := rand.Int(rand.Reader, maxIdx)
		if err != nil {
			return "", fmt.Errorf("generate pairing code: %w", err)
		}
		out.WriteByte(pairingAlphabet[n.Int64()])
	}
	return out.String(), nil
}
