package openaioauth

import (
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net/http"
	"net/url"
	"strings"
	"time"
)

const (
	DefaultIssuer             = "https://auth.openai.com"
	DefaultAuthorizeEndpoint  = "https://auth.openai.com/api/accounts/authorize"
	DefaultTokenEndpoint      = "https://auth.openai.com/api/accounts/oauth/token"
	DefaultRevocationEndpoint = "https://auth.openai.com/api/accounts/oauth/revoke"
	DefaultJWKSEndpoint       = "https://auth.openai.com/.well-known/jwks.json"
	DefaultUserInfoEndpoint   = "https://auth.openai.com/api/accounts/oauth/userinfo"
	DefaultResource           = "https://api.openai.com/v1"
	DynamicAgentClientID      = "dynamic_agent_client"

	maxMetadataBytes = 1 << 20
	idTokenSkew      = 2 * time.Minute
)

var defaultScopes = []string{
	"openid",
	"profile",
	"email",
	"offline_access",
	"resource.invoke",
	ScopeDirectPlanUsage,
}

type discoveryDocument struct {
	Issuer                string `json:"issuer"`
	AuthorizationEndpoint string `json:"authorization_endpoint"`
	TokenEndpoint         string `json:"token_endpoint"`
	RevocationEndpoint    string `json:"revocation_endpoint"`
	JWKSURI               string `json:"jwks_uri"`
	UserInfoEndpoint      string `json:"userinfo_endpoint"`
}

func defaultDiscovery(issuer string) discoveryDocument {
	clean := strings.TrimRight(strings.TrimSpace(issuer), "/")
	if clean == "" || clean == DefaultIssuer {
		return discoveryDocument{
			Issuer:                DefaultIssuer,
			AuthorizationEndpoint: DefaultAuthorizeEndpoint,
			TokenEndpoint:         DefaultTokenEndpoint,
			RevocationEndpoint:    DefaultRevocationEndpoint,
			JWKSURI:               DefaultJWKSEndpoint,
			UserInfoEndpoint:      DefaultUserInfoEndpoint,
		}
	}
	return discoveryDocument{
		Issuer:                clean,
		AuthorizationEndpoint: clean + "/api/accounts/authorize",
		TokenEndpoint:         clean + "/api/accounts/oauth/token",
		RevocationEndpoint:    clean + "/api/accounts/oauth/revoke",
		JWKSURI:               clean + "/.well-known/jwks.json",
		UserInfoEndpoint:      clean + "/api/accounts/oauth/userinfo",
	}
}

func fetchDiscovery(ctx context.Context, client *http.Client, issuer string) (discoveryDocument, error) {
	fallback := defaultDiscovery(issuer)
	url := strings.TrimRight(fallback.Issuer, "/") + "/.well-known/openid-configuration"
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return fallback, err
	}
	req.Header.Set("Accept", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		return fallback, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return fallback, fmt.Errorf("discovery returned status %d", resp.StatusCode)
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxMetadataBytes))
	if err != nil {
		return fallback, err
	}
	var doc discoveryDocument
	if err := json.Unmarshal(raw, &doc); err != nil {
		return fallback, err
	}
	if strings.TrimSpace(doc.Issuer) == "" {
		doc.Issuer = fallback.Issuer
	}
	if strings.TrimRight(doc.Issuer, "/") != strings.TrimRight(fallback.Issuer, "/") {
		return fallback, fmt.Errorf("discovery issuer mismatch: got %q, want %q", doc.Issuer, fallback.Issuer)
	}
	if strings.TrimSpace(doc.AuthorizationEndpoint) == "" {
		doc.AuthorizationEndpoint = fallback.AuthorizationEndpoint
	}
	if strings.TrimSpace(doc.TokenEndpoint) == "" {
		doc.TokenEndpoint = fallback.TokenEndpoint
	}
	if strings.TrimSpace(doc.RevocationEndpoint) == "" {
		doc.RevocationEndpoint = fallback.RevocationEndpoint
	}
	if strings.TrimSpace(doc.JWKSURI) == "" {
		doc.JWKSURI = fallback.JWKSURI
	}
	if strings.TrimSpace(doc.UserInfoEndpoint) == "" {
		doc.UserInfoEndpoint = fallback.UserInfoEndpoint
	}
	for _, endpoint := range []string{doc.AuthorizationEndpoint, doc.TokenEndpoint, doc.JWKSURI, doc.RevocationEndpoint} {
		if endpoint == "" {
			continue
		}
		if !sameOrigin(endpoint, doc.Issuer) {
			return fallback, fmt.Errorf("discovery endpoint %q does not match issuer origin %q", endpoint, doc.Issuer)
		}
	}
	return doc, nil
}

func sameOrigin(a, b string) bool {
	ua, errA := url.Parse(a)
	ub, errB := url.Parse(b)
	if errA != nil || errB != nil || ua.Scheme == "" || ub.Scheme == "" || ua.Host == "" || ub.Host == "" {
		return false
	}
	return strings.EqualFold(ua.Scheme, ub.Scheme) && strings.EqualFold(ua.Host, ub.Host)
}

type jwkKey struct {
	Kty string `json:"kty"`
	Kid string `json:"kid"`
	Use string `json:"use"`
	Alg string `json:"alg"`
	N   string `json:"n"`
	E   string `json:"e"`
}

type jwksDocument struct {
	Keys []jwkKey `json:"keys"`
}

func fetchJWKS(ctx context.Context, client *http.Client, jwksURI string) (map[string]*rsa.PublicKey, []*rsa.PublicKey, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, jwksURI, nil)
	if err != nil {
		return nil, nil, err
	}
	req.Header.Set("Accept", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		return nil, nil, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return nil, nil, fmt.Errorf("jwks returned status %d", resp.StatusCode)
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxMetadataBytes))
	if err != nil {
		return nil, nil, err
	}
	var doc jwksDocument
	if err := json.Unmarshal(raw, &doc); err != nil {
		return nil, nil, fmt.Errorf("parse jwks: %w", err)
	}
	byKid := make(map[string]*rsa.PublicKey, len(doc.Keys))
	all := make([]*rsa.PublicKey, 0, len(doc.Keys))
	for _, k := range doc.Keys {
		if k.Kty != "RSA" || k.N == "" || k.E == "" {
			continue
		}
		pub, parseErr := parseRSAPublicKey(k.N, k.E)
		if parseErr != nil {
			continue
		}
		all = append(all, pub)
		if k.Kid != "" {
			byKid[k.Kid] = pub
		}
	}
	if len(all) == 0 {
		return nil, nil, errors.New("jwks contains no usable RSA keys")
	}
	return byKid, all, nil
}

func parseRSAPublicKey(nB64, eB64 string) (*rsa.PublicKey, error) {
	nBytes, err := base64.RawURLEncoding.DecodeString(nB64)
	if err != nil {
		return nil, err
	}
	eBytes, err := base64.RawURLEncoding.DecodeString(eB64)
	if err != nil {
		return nil, err
	}
	n := new(big.Int).SetBytes(nBytes)
	e := 0
	for _, b := range eBytes {
		e = (e << 8) | int(b)
	}
	if e < 3 || n.BitLen() < 1024 {
		return nil, errors.New("invalid RSA public key parameters")
	}
	return &rsa.PublicKey{N: n, E: e}, nil
}

type idTokenHeader struct {
	Alg string `json:"alg"`
	Kid string `json:"kid"`
}

type idTokenClaims struct {
	Iss   string          `json:"iss"`
	Sub   string          `json:"sub"`
	Aud   json.RawMessage `json:"aud"`
	Azp   string          `json:"azp"`
	Exp   int64           `json:"exp"`
	Iat   int64           `json:"iat"`
	Nonce string          `json:"nonce"`
	Email string          `json:"email"`
	Name  string          `json:"name"`
	Auth  struct {
		ChatGPTAccountID string `json:"chatgpt_account_id"`
		ChatGPTPlanType  string `json:"chatgpt_plan_type"`
	} `json:"https://api.openai.com/auth"`
}

func verifyIDToken(
	rawToken string,
	keysByKid map[string]*rsa.PublicKey,
	allKeys []*rsa.PublicKey,
	expectedIssuer string,
	expectedClientID string,
	expectedNonce string,
	now time.Time,
) (Account, error) {
	parts := strings.Split(strings.TrimSpace(rawToken), ".")
	if len(parts) != 3 {
		return Account{}, errors.New("id_token must have 3 JWT segments")
	}
	headerBytes, err := base64.RawURLEncoding.DecodeString(parts[0])
	if err != nil {
		return Account{}, fmt.Errorf("decode id_token header: %w", err)
	}
	var hdr idTokenHeader
	if err := json.Unmarshal(headerBytes, &hdr); err != nil {
		return Account{}, fmt.Errorf("parse id_token header: %w", err)
	}
	if hdr.Alg != "RS256" {
		return Account{}, fmt.Errorf("unsupported id_token alg %q", hdr.Alg)
	}
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		return Account{}, fmt.Errorf("decode id_token signature: %w", err)
	}
	signedInput := []byte(parts[0] + "." + parts[1])
	digest := sha256.Sum256(signedInput)

	var candidates []*rsa.PublicKey
	if hdr.Kid != "" {
		if key, ok := keysByKid[hdr.Kid]; ok {
			candidates = []*rsa.PublicKey{key}
		} else {
			return Account{}, fmt.Errorf("unknown id_token kid %q", hdr.Kid)
		}
	} else {
		candidates = allKeys
	}
	verified := false
	for _, pub := range candidates {
		if rsa.VerifyPKCS1v15(pub, crypto.SHA256, digest[:], sig) == nil {
			verified = true
			break
		}
	}
	if !verified {
		return Account{}, errors.New("id_token signature verification failed")
	}

	payloadBytes, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return Account{}, fmt.Errorf("decode id_token payload: %w", err)
	}
	var claims idTokenClaims
	if err := json.Unmarshal(payloadBytes, &claims); err != nil {
		return Account{}, fmt.Errorf("parse id_token claims: %w", err)
	}
	if strings.TrimSpace(claims.Sub) == "" {
		return Account{}, errors.New("id_token missing sub claim")
	}
	if strings.TrimRight(claims.Iss, "/") != strings.TrimRight(expectedIssuer, "/") {
		return Account{}, fmt.Errorf("id_token issuer mismatch: got %q, want %q", claims.Iss, expectedIssuer)
	}
	if expectedClientID != "" {
		matched, multiAud := audienceMatches(claims.Aud, expectedClientID)
		if !matched {
			return Account{}, fmt.Errorf("id_token audience does not match client_id %q", expectedClientID)
		}
		if (claims.Azp != "" && claims.Azp != expectedClientID) || (multiAud && claims.Azp != expectedClientID) {
			return Account{}, fmt.Errorf("id_token azp does not match client_id %q", expectedClientID)
		}
	}
	if claims.Exp <= 0 || now.After(time.Unix(claims.Exp, 0).Add(idTokenSkew)) {
		return Account{}, errors.New("id_token has expired")
	}
	if expectedNonce != "" && claims.Nonce != expectedNonce {
		return Account{}, errors.New("id_token nonce mismatch")
	}
	return Account{
		Sub:              strings.TrimSpace(claims.Sub),
		ChatGPTAccountID: strings.TrimSpace(claims.Auth.ChatGPTAccountID),
		Email:            strings.TrimSpace(claims.Email),
		Name:             strings.TrimSpace(claims.Name),
		PlanType:         strings.TrimSpace(claims.Auth.ChatGPTPlanType),
	}, nil
}

func audienceMatches(raw json.RawMessage, expected string) (matched bool, multiple bool) {
	if len(raw) == 0 {
		return false, false
	}
	var single string
	if json.Unmarshal(raw, &single) == nil {
		return single == expected, false
	}
	var multi []string
	if json.Unmarshal(raw, &multi) == nil {
		for _, a := range multi {
			if a == expected {
				return true, len(multi) > 1
			}
		}
		return false, len(multi) > 1
	}
	return false, false
}

func generatePKCE() (verifier string, challenge string, err error) {
	verifier, err = randomBase64URL(32)
	if err != nil {
		return "", "", err
	}
	sum := sha256.Sum256([]byte(verifier))
	challenge = base64.RawURLEncoding.EncodeToString(sum[:])
	return verifier, challenge, nil
}

func randomBase64URL(numBytes int) (string, error) {
	buf := make([]byte, numBytes)
	if _, err := rand.Read(buf); err != nil {
		return "", err
	}
	return base64.RawURLEncoding.EncodeToString(buf), nil
}
