package weixin

import (
	"bytes"
	"context"
	"crypto/md5"
	"crypto/rand"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

const (
	defaultChannelVersion = "2.4.10"
	defaultBotAgent       = "Tuka/0.2.0"

	defaultLongPollTimeout = 35 * time.Second
	defaultAPITimeout      = 15 * time.Second
	defaultConfigTimeout   = 10 * time.Second
	defaultCDNTimeout      = 60 * time.Second
	cdnUploadMaxRetries    = 3
	maxAPIResponseBytes    = 8 << 20
	maxCDNDownloadBytes    = 25 << 20
)

// APIError represents a non-zero ret/errcode returned by the iLink Bot API.
type APIError struct {
	Endpoint string
	Ret      int
	Errcode  int
	Errmsg   string
}

func (e *APIError) Error() string {
	return fmt.Sprintf("%s: ret=%d errcode=%d errmsg=%s", e.Endpoint, e.Ret, e.Errcode, e.Errmsg)
}

func (e *APIError) IsStaleToken() bool {
	return e != nil && (e.Ret == StaleTokenErrCode || e.Errcode == StaleTokenErrCode)
}

// UploadedMedia holds metadata returned after encrypting and uploading media to Weixin CDN.
type UploadedMedia struct {
	Filekey       string
	DownloadParam string
	AESKeyHex     string
	AESKeyBase64  string
	RawSize       int
	CipherSize    int
}

// Client implements the Tencent iLink Bot HTTP/JSON API and CDN media transport.
type Client struct {
	httpClient     *http.Client
	channelVersion string
	botAgent       string
	clientVersion  uint32
}

// NewClient constructs an iLink Bot API client.
func NewClient(httpClient *http.Client, botAgent string) *Client {
	if httpClient == nil {
		httpClient = &http.Client{}
	}
	botAgent = strings.TrimSpace(botAgent)
	if botAgent == "" {
		botAgent = defaultBotAgent
	}
	return &Client{
		httpClient:     httpClient,
		channelVersion: defaultChannelVersion,
		botAgent:       botAgent,
		clientVersion:  buildClientVersion(defaultChannelVersion),
	}
}

func (c *Client) baseInfo() *BaseInfo {
	return &BaseInfo{
		ChannelVersion: c.channelVersion,
		BotAgent:       c.botAgent,
	}
}

func randomWechatUIN() string {
	var buf [4]byte
	_, _ = rand.Read(buf[:])
	val := binary.BigEndian.Uint32(buf[:])
	return base64.StdEncoding.EncodeToString([]byte(strconv.FormatUint(uint64(val), 10)))
}

func (c *Client) applyCommonHeaders(h http.Header) {
	h.Set("iLink-App-Id", ILinkAppID)
	h.Set("iLink-App-ClientVersion", strconv.FormatUint(uint64(c.clientVersion), 10))
}

func (c *Client) applyPostHeaders(h http.Header, token string) {
	c.applyCommonHeaders(h)
	h.Set("Content-Type", "application/json")
	h.Set("AuthorizationType", "ilink_bot_token")
	h.Set("X-WECHAT-UIN", randomWechatUIN())
	if trimmed := strings.TrimSpace(token); trimmed != "" {
		h.Set("Authorization", "Bearer "+trimmed)
	}
}

func resolveEndpointURL(baseURL, endpoint string) (string, error) {
	base := strings.TrimSpace(baseURL)
	if base == "" {
		base = DefaultBaseURL
	}
	if !strings.HasSuffix(base, "/") {
		base += "/"
	}
	u, err := url.Parse(base)
	if err != nil {
		return "", fmt.Errorf("parse base url %q: %w", base, err)
	}
	rel, err := url.Parse(strings.TrimPrefix(endpoint, "/"))
	if err != nil {
		return "", fmt.Errorf("parse endpoint %q: %w", endpoint, err)
	}
	return u.ResolveReference(rel).String(), nil
}

func sanitizeHTTPClientError(err error, op string) error {
	if err == nil {
		return nil
	}
	var urlErr *url.Error
	if errors.As(err, &urlErr) {
		return fmt.Errorf("%s: %w", op, urlErr.Err)
	}
	return fmt.Errorf("%s: %w", op, err)
}

func endpointLabel(endpoint string) string {
	pathOnly, _, _ := strings.Cut(endpoint, "?")
	return pathOnly
}

func (c *Client) doGet(ctx context.Context, baseURL, endpoint string, timeout time.Duration) ([]byte, int, error) {
	label := endpointLabel(endpoint)
	fullURL, err := resolveEndpointURL(baseURL, endpoint)
	if err != nil {
		return nil, 0, fmt.Errorf("GET %s: invalid url", label)
	}
	reqCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, fullURL, nil)
	if err != nil {
		return nil, 0, sanitizeHTTPClientError(err, "GET "+label)
	}
	c.applyCommonHeaders(req.Header)
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, 0, sanitizeHTTPClientError(err, "GET "+label)
	}
	defer func() { _ = resp.Body.Close() }()
	body, readErr := io.ReadAll(io.LimitReader(resp.Body, maxAPIResponseBytes))
	if readErr != nil {
		return nil, resp.StatusCode, readErr
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return body, resp.StatusCode, fmt.Errorf("GET %s status %d: %s", label, resp.StatusCode, strings.TrimSpace(string(body)))
	}
	return body, resp.StatusCode, nil
}

func (c *Client) doPostJSON(ctx context.Context, baseURL, endpoint, token string, payload any, timeout time.Duration) ([]byte, error) {
	label := endpointLabel(endpoint)
	fullURL, err := resolveEndpointURL(baseURL, endpoint)
	if err != nil {
		return nil, fmt.Errorf("POST %s: invalid url", label)
	}
	rawBody, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	reqCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodPost, fullURL, bytes.NewReader(rawBody))
	if err != nil {
		return nil, sanitizeHTTPClientError(err, "POST "+label)
	}
	c.applyPostHeaders(req.Header, token)
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, sanitizeHTTPClientError(err, "POST "+label)
	}
	defer func() { _ = resp.Body.Close() }()
	body, readErr := io.ReadAll(io.LimitReader(resp.Body, maxAPIResponseBytes))
	if readErr != nil {
		return nil, readErr
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("POST %s status %d: %s", label, resp.StatusCode, strings.TrimSpace(string(body)))
	}
	return body, nil
}

// FetchQRCode requests a fresh Weixin ClawBot login QR code.
func (c *Client) FetchQRCode(ctx context.Context, baseURL, botType string, localTokens []string) (QRCodeResponse, error) {
	if strings.TrimSpace(botType) == "" {
		botType = DefaultBotType
	}
	if localTokens == nil {
		localTokens = []string{}
	}
	endpoint := "ilink/bot/get_bot_qrcode?bot_type=" + url.QueryEscape(botType)
	raw, err := c.doPostJSON(ctx, baseURL, endpoint, "", map[string]any{
		"local_token_list": localTokens,
	}, defaultAPITimeout)
	if err != nil {
		return QRCodeResponse{}, err
	}
	var out QRCodeResponse
	if err := json.Unmarshal(raw, &out); err != nil {
		return QRCodeResponse{}, fmt.Errorf("decode get_bot_qrcode: %w", err)
	}
	return out, nil
}

// PollQRStatus long-polls QR code authorization status. Per-request timeouts and
// gateway 524 timeouts degrade gracefully to status="wait" unless ctx was canceled.
func (c *Client) PollQRStatus(ctx context.Context, baseURL, qrcode, verifyCode string) (QRStatusResponse, error) {
	endpoint := "ilink/bot/get_qrcode_status?qrcode=" + url.QueryEscape(qrcode)
	if strings.TrimSpace(verifyCode) != "" {
		endpoint += "&verify_code=" + url.QueryEscape(strings.TrimSpace(verifyCode))
	}
	raw, statusCode, err := c.doGet(ctx, baseURL, endpoint, defaultLongPollTimeout)
	if err != nil {
		if ctx.Err() != nil {
			return QRStatusResponse{}, ctx.Err()
		}
		if errors.Is(err, context.DeadlineExceeded) || statusCode == 524 || statusCode == 504 {
			return QRStatusResponse{Status: "wait"}, nil
		}
		return QRStatusResponse{}, err
	}
	var out QRStatusResponse
	if err := json.Unmarshal(raw, &out); err != nil {
		return QRStatusResponse{}, fmt.Errorf("decode get_qrcode_status: %w", err)
	}
	return out, nil
}

// GetUpdates long-polls inbound Weixin messages. Per-request timeout returns an
// empty response with the existing syncBuf so the caller can immediately re-poll.
func (c *Client) GetUpdates(ctx context.Context, baseURL, token, syncBuf string, timeout time.Duration) (GetUpdatesResp, error) {
	if timeout <= 0 {
		timeout = defaultLongPollTimeout
	}
	raw, err := c.doPostJSON(ctx, baseURL, "ilink/bot/getupdates", token, GetUpdatesReq{
		GetUpdatesBuf: syncBuf,
		BaseInfo:      c.baseInfo(),
	}, timeout)
	if err != nil {
		if ctx.Err() != nil {
			return GetUpdatesResp{}, ctx.Err()
		}
		if errors.Is(err, context.DeadlineExceeded) {
			zero := 0
			return GetUpdatesResp{Ret: &zero, GetUpdatesBuf: syncBuf}, nil
		}
		return GetUpdatesResp{}, err
	}
	var out GetUpdatesResp
	if err := json.Unmarshal(quoteLosslessIDFields(raw), &out); err != nil {
		return GetUpdatesResp{}, fmt.Errorf("decode getupdates: %w", err)
	}
	return out, nil
}

// SendMessage sends one outbound bot message (must carry context_token).
func (c *Client) SendMessage(ctx context.Context, baseURL, token string, msg WeixinMessage) (SendMessageResp, error) {
	raw, err := c.doPostJSON(ctx, baseURL, "ilink/bot/sendmessage", token, SendMessageReq{
		Msg:      &msg,
		BaseInfo: c.baseInfo(),
	}, defaultAPITimeout)
	if err != nil {
		return SendMessageResp{}, err
	}
	var out SendMessageResp
	if err := json.Unmarshal(quoteLosslessIDFields(raw), &out); err != nil {
		return SendMessageResp{}, fmt.Errorf("decode sendmessage: %w", err)
	}
	if out.Ret != nil && *out.Ret != 0 {
		return out, &APIError{Endpoint: "sendmessage", Ret: *out.Ret, Errmsg: out.Errmsg}
	}
	return out, nil
}

// GetConfig fetches user-scoped bot config (including typing_ticket).
func (c *Client) GetConfig(ctx context.Context, baseURL, token, ilinkUserID, contextToken string) (GetConfigResp, error) {
	raw, err := c.doPostJSON(ctx, baseURL, "ilink/bot/getconfig", token, GetConfigReq{
		ILinkUserID:  ilinkUserID,
		ContextToken: contextToken,
		BaseInfo:     c.baseInfo(),
	}, defaultConfigTimeout)
	if err != nil {
		return GetConfigResp{}, err
	}
	var out GetConfigResp
	if err := json.Unmarshal(raw, &out); err != nil {
		return GetConfigResp{}, fmt.Errorf("decode getconfig: %w", err)
	}
	return out, nil
}

// SendTyping reports typing or cancel-typing status to a Weixin user.
func (c *Client) SendTyping(ctx context.Context, baseURL, token string, req SendTypingReq) error {
	req.BaseInfo = c.baseInfo()
	_, err := c.doPostJSON(ctx, baseURL, "ilink/bot/sendtyping", token, req, defaultConfigTimeout)
	return err
}

// NotifyStart notifies the iLink server that the channel monitor is starting.
func (c *Client) NotifyStart(ctx context.Context, baseURL, token string) error {
	_, err := c.doPostJSON(ctx, baseURL, "ilink/bot/msg/notifystart", token, map[string]any{
		"base_info": c.baseInfo(),
	}, defaultConfigTimeout)
	return err
}

// NotifyStop notifies the iLink server that the channel monitor is stopping.
func (c *Client) NotifyStop(ctx context.Context, baseURL, token string) error {
	_, err := c.doPostJSON(ctx, baseURL, "ilink/bot/msg/notifystop", token, map[string]any{
		"base_info": c.baseInfo(),
	}, defaultConfigTimeout)
	return err
}

// GetUploadURL requests a pre-signed Weixin CDN upload parameter/URL.
func (c *Client) GetUploadURL(ctx context.Context, baseURL, token string, req GetUploadUrlReq) (GetUploadUrlResp, error) {
	req.BaseInfo = c.baseInfo()
	raw, err := c.doPostJSON(ctx, baseURL, "ilink/bot/getuploadurl", token, req, defaultAPITimeout)
	if err != nil {
		return GetUploadUrlResp{}, err
	}
	var out GetUploadUrlResp
	if err := json.Unmarshal(raw, &out); err != nil {
		return GetUploadUrlResp{}, fmt.Errorf("decode getuploadurl: %w", err)
	}
	return out, nil
}

// UploadMedia encrypts plaintext with a fresh AES-128-ECB key and uploads it to the Weixin CDN.
func (c *Client) UploadMedia(ctx context.Context, baseURL, cdnBaseURL, token, toUserID string, mediaType int, plaintext []byte) (UploadedMedia, error) {
	if len(plaintext) == 0 {
		return UploadedMedia{}, fmt.Errorf("upload media: empty payload")
	}
	var keyBytes [16]byte
	if _, err := rand.Read(keyBytes[:]); err != nil {
		return UploadedMedia{}, fmt.Errorf("generate aes key: %w", err)
	}
	var fileKeyBytes [16]byte
	if _, err := rand.Read(fileKeyBytes[:]); err != nil {
		return UploadedMedia{}, fmt.Errorf("generate filekey: %w", err)
	}
	filekey := hex.EncodeToString(fileKeyBytes[:])
	aesKeyHex := hex.EncodeToString(keyBytes[:])
	sum := md5.Sum(plaintext)
	rawMD5 := hex.EncodeToString(sum[:])
	cipherSize := AESECBPaddedSize(len(plaintext))

	uploadResp, err := c.GetUploadURL(ctx, baseURL, token, GetUploadUrlReq{
		Filekey:     filekey,
		MediaType:   mediaType,
		ToUserID:    toUserID,
		RawSize:     len(plaintext),
		RawFileMD5:  rawMD5,
		FileSize:    cipherSize,
		NoNeedThumb: true,
		AESKey:      aesKeyHex,
	})
	if err != nil {
		return UploadedMedia{}, fmt.Errorf("getuploadurl: %w", err)
	}
	cdnURL := strings.TrimSpace(uploadResp.UploadFullURL)
	if cdnURL == "" {
		param := strings.TrimSpace(uploadResp.UploadParam)
		if param == "" {
			return UploadedMedia{}, fmt.Errorf("getuploadurl returned empty upload_full_url and upload_param")
		}
		cdnBase := strings.TrimRight(strings.TrimSpace(cdnBaseURL), "/")
		if cdnBase == "" {
			cdnBase = DefaultCDNBaseURL
		}
		cdnURL = fmt.Sprintf("%s/upload?encrypted_query_param=%s&filekey=%s",
			cdnBase, url.QueryEscape(param), url.QueryEscape(filekey))
	}

	ciphertext, err := EncryptAESECB(plaintext, keyBytes[:])
	if err != nil {
		return UploadedMedia{}, err
	}

	var downloadParam string
	var lastErr error
	for attempt := 1; attempt <= cdnUploadMaxRetries; attempt++ {
		reqCtx, cancel := context.WithTimeout(ctx, defaultCDNTimeout)
		req, reqErr := http.NewRequestWithContext(reqCtx, http.MethodPost, cdnURL, bytes.NewReader(ciphertext))
		if reqErr != nil {
			cancel()
			return UploadedMedia{}, sanitizeHTTPClientError(reqErr, "cdn upload")
		}
		req.Header.Set("Content-Type", "application/octet-stream")
		resp, doErr := c.httpClient.Do(req)
		if doErr != nil {
			cancel()
			lastErr = sanitizeHTTPClientError(doErr, "cdn upload")
			if ctx.Err() != nil {
				return UploadedMedia{}, ctx.Err()
			}
			continue
		}
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		_ = resp.Body.Close()
		cancel()

		if resp.StatusCode >= 400 && resp.StatusCode < 500 {
			errMsg := resp.Header.Get("x-error-message")
			if errMsg == "" {
				errMsg = strings.TrimSpace(string(body))
			}
			return UploadedMedia{}, fmt.Errorf("cdn upload client error %d: %s", resp.StatusCode, errMsg)
		}
		if resp.StatusCode != http.StatusOK {
			errMsg := resp.Header.Get("x-error-message")
			if errMsg == "" {
				errMsg = fmt.Sprintf("status %d", resp.StatusCode)
			}
			lastErr = fmt.Errorf("cdn upload server error: %s", errMsg)
			continue
		}
		downloadParam = strings.TrimSpace(resp.Header.Get("x-encrypted-param"))
		if downloadParam == "" {
			lastErr = fmt.Errorf("cdn upload response missing x-encrypted-param header")
			continue
		}
		break
	}
	if downloadParam == "" {
		if lastErr == nil {
			lastErr = fmt.Errorf("cdn upload failed")
		}
		return UploadedMedia{}, lastErr
	}
	return UploadedMedia{
		Filekey:       filekey,
		DownloadParam: downloadParam,
		AESKeyHex:     aesKeyHex,
		AESKeyBase64:  base64.StdEncoding.EncodeToString([]byte(aesKeyHex)),
		RawSize:       len(plaintext),
		CipherSize:    len(ciphertext),
	}, nil
}

// DownloadMedia downloads and optionally AES-128-ECB decrypts a CDN media item.
func (c *Client) DownloadMedia(ctx context.Context, cdnBaseURL string, media *CDNMedia, overrideAESKeyHex string, maxBytes int64) ([]byte, error) {
	if media == nil {
		return nil, fmt.Errorf("missing cdn media descriptor")
	}
	downloadURL := strings.TrimSpace(media.FullURL)
	if downloadURL == "" {
		param := strings.TrimSpace(media.EncryptQueryParam)
		if param == "" {
			return nil, fmt.Errorf("missing media full_url and encrypt_query_param")
		}
		cdnBase := strings.TrimRight(strings.TrimSpace(cdnBaseURL), "/")
		if cdnBase == "" {
			cdnBase = DefaultCDNBaseURL
		}
		downloadURL = fmt.Sprintf("%s/download?encrypted_query_param=%s", cdnBase, url.QueryEscape(param))
	}
	if maxBytes <= 0 {
		maxBytes = maxCDNDownloadBytes
	}

	reqCtx, cancel := context.WithTimeout(ctx, defaultCDNTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, downloadURL, nil)
	if err != nil {
		return nil, sanitizeHTTPClientError(err, "cdn download")
	}
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, sanitizeHTTPClientError(err, "cdn download")
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		errBody, _ := io.ReadAll(io.LimitReader(resp.Body, 2048))
		return nil, fmt.Errorf("cdn download %d: %s", resp.StatusCode, strings.TrimSpace(string(errBody)))
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxBytes+1))
	if err != nil {
		return nil, err
	}
	if int64(len(raw)) > maxBytes {
		return nil, fmt.Errorf("cdn media exceeds maximum size (%d bytes)", maxBytes)
	}

	var key []byte
	if hexKey := strings.TrimSpace(overrideAESKeyHex); hexKey != "" {
		decoded, hexErr := hex.DecodeString(hexKey)
		if hexErr != nil || len(decoded) != 16 {
			return nil, fmt.Errorf("invalid override hex aeskey")
		}
		key = decoded
	} else if strings.TrimSpace(media.AESKey) != "" {
		parsed, parseErr := ParseAESKeyBase64(media.AESKey)
		if parseErr != nil {
			return nil, parseErr
		}
		key = parsed
	}
	if len(key) == 0 {
		return raw, nil
	}
	return DecryptAESECB(raw, key)
}
