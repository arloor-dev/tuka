package weixin

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
)

const (
	qrLoginTimeout    = 8 * time.Minute
	maxQRRefreshCount = 3
)

// LoginState is the public snapshot returned to the desktop UI during QR login.
type LoginState struct {
	SessionID        string `json:"sessionId"`
	Status           string `json:"status"` // "wait" | "scaned" | "need_verifycode" | "confirmed" | "already_connected" | "expired" | "error"
	QRCodeURL        string `json:"qrcodeUrl,omitempty"`
	AccountID        string `json:"accountId,omitempty"`
	ILinkUserID      string `json:"ilinkUserId,omitempty"`
	Message          string `json:"message,omitempty"`
	RefreshCount     int    `json:"refreshCount,omitempty"`
	NeedVerifyCode   bool   `json:"needVerifyCode,omitempty"`
	VerifyCodeFailed bool   `json:"verifyCodeFailed,omitempty"`
}

// LoginResult is emitted when QR authorization completes cleanly.
type LoginResult struct {
	AccountID   string
	BotToken    string
	BaseURL     string
	ILinkUserID string
	AlreadyDone bool
}

type loginSession struct {
	id                string
	qrcode            string
	qrcodeURL         string
	status            string
	baseURL           string
	pendingVerifyCode string
	verifyCodeFailed  bool
	refreshCount      int
	accountID         string
	ilinkUserID       string
	message           string
	cancel            context.CancelFunc
}

// LoginManager coordinates QR-code login sessions for Weixin ClawBot.
type LoginManager struct {
	client     *Client
	logger     *slog.Logger
	listTokens func(context.Context) []string
	onComplete func(context.Context, LoginResult) error
	onUpdate   func(LoginState)

	mu      sync.Mutex
	current *loginSession
}

func NewLoginManager(
	client *Client,
	logger *slog.Logger,
	listTokens func(context.Context) []string,
	onComplete func(context.Context, LoginResult) error,
	onUpdate func(LoginState),
) *LoginManager {
	if logger == nil {
		logger = slog.Default()
	}
	return &LoginManager{
		client:     client,
		logger:     logger,
		listTokens: listTokens,
		onComplete: onComplete,
		onUpdate:   onUpdate,
	}
}

// Start creates a new QR code login session (canceling any previous active attempt)
// and begins background long-polling until confirmation, expiry, or cancellation.
func (m *LoginManager) Start(ctx context.Context) (LoginState, error) {
	var localTokens []string
	if m.listTokens != nil {
		localTokens = m.listTokens(ctx)
	}
	qr, err := m.client.FetchQRCode(ctx, DefaultBaseURL, DefaultBotType, localTokens)
	if err != nil {
		return LoginState{}, fmt.Errorf("fetch weixin login qr code: %w", err)
	}
	if strings.TrimSpace(qr.QRCode) == "" || strings.TrimSpace(qr.QRCodeImgContent) == "" {
		return LoginState{}, fmt.Errorf("weixin server returned an empty qr code")
	}

	pollCtx, cancel := context.WithTimeout(context.Background(), qrLoginTimeout)
	sess := &loginSession{
		id:           uuid.NewString(),
		qrcode:       qr.QRCode,
		qrcodeURL:    qr.QRCodeImgContent,
		status:       "wait",
		baseURL:      DefaultBaseURL,
		refreshCount: 1,
		message:      "请使用手机微信扫描二维码",
		cancel:       cancel,
	}

	m.mu.Lock()
	if m.current != nil && m.current.cancel != nil {
		m.current.cancel()
	}
	m.current = sess
	snap := sess.snapshotLocked()
	m.mu.Unlock()

	m.emit(snap)
	go m.pollLoop(pollCtx, sess)
	return snap, nil
}

// Status returns the current or most recent QR login session state.
func (m *LoginManager) Status(sessionID string) (LoginState, bool) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.current == nil {
		return LoginState{}, false
	}
	if strings.TrimSpace(sessionID) != "" && m.current.id != strings.TrimSpace(sessionID) {
		return LoginState{}, false
	}
	return m.current.snapshotLocked(), true
}

// SubmitVerifyCode supplies the numeric verification code shown on the user's phone
// when Weixin returns status="need_verifycode".
func (m *LoginManager) SubmitVerifyCode(sessionID, code string) (LoginState, error) {
	code = strings.TrimSpace(code)
	if code == "" {
		return LoginState{}, fmt.Errorf("验证码不能为空")
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.current == nil {
		return LoginState{}, fmt.Errorf("当前没有进行中的微信扫码登录")
	}
	if strings.TrimSpace(sessionID) != "" && m.current.id != strings.TrimSpace(sessionID) {
		return LoginState{}, fmt.Errorf("登录会话已过期，请重新生成二维码")
	}
	m.current.pendingVerifyCode = code
	m.current.verifyCodeFailed = false
	m.current.message = "正在提交验证码…"
	return m.current.snapshotLocked(), nil
}

// Cancel stops any active QR login polling session.
func (m *LoginManager) Cancel() {
	m.mu.Lock()
	if m.current != nil && m.current.cancel != nil {
		m.current.cancel()
	}
	m.current = nil
	m.mu.Unlock()
}

func (m *LoginManager) pollLoop(ctx context.Context, sess *loginSession) {
	defer sess.cancel()
	for {
		if ctx.Err() != nil {
			m.finishSession(sess, "expired", "登录超时，请重新生成二维码")
			return
		}

		m.mu.Lock()
		isCurrent := m.current == sess
		baseURL := sess.baseURL
		qrcode := sess.qrcode
		verifyCode := sess.pendingVerifyCode
		curStatus := sess.status
		m.mu.Unlock()
		if !isCurrent {
			return
		}

		if curStatus == "need_verifycode" && verifyCode == "" {
			select {
			case <-ctx.Done():
				continue
			case <-time.After(300 * time.Millisecond):
				continue
			}
		}

		resp, err := m.client.PollQRStatus(ctx, baseURL, qrcode, verifyCode)
		if err != nil {
			if ctx.Err() != nil {
				m.finishSession(sess, "expired", "登录已取消或超时")
				return
			}
			m.logger.Warn("poll weixin qr status failed", "error", err)
			m.finishSession(sess, "error", "查询扫码状态失败，请检查网络连接后重试")
			return
		}

		switch resp.Status {
		case "wait", "":
			m.updateSession(sess, func(s *loginSession) bool {
				changed := s.status != "wait"
				s.status = "wait"
				s.message = "等待手机微信扫码"
				return changed
			})
		case "scaned":
			m.updateSession(sess, func(s *loginSession) bool {
				changed := s.status != "scaned" || s.pendingVerifyCode != ""
				s.pendingVerifyCode = ""
				s.verifyCodeFailed = false
				s.status = "scaned"
				s.message = "已扫码，请在手机微信上确认连接"
				return changed
			})
		case "need_verifycode":
			m.updateSession(sess, func(s *loginSession) bool {
				hadAttempt := s.pendingVerifyCode != ""
				s.pendingVerifyCode = ""
				s.verifyCodeFailed = hadAttempt
				changed := s.status != "need_verifycode" || hadAttempt
				s.status = "need_verifycode"
				if hadAttempt {
					s.message = "输入的数字不匹配，请重新输入手机微信上显示的数字"
				} else {
					s.message = "请输入手机微信上显示的数字以继续连接"
				}
				return changed
			})
		case "scaned_but_redirect":
			if host := strings.TrimSpace(resp.RedirectHost); host != "" {
				m.updateSession(sess, func(s *loginSession) bool {
					s.baseURL = "https://" + host
					s.status = "scaned"
					s.message = "已扫码，正在完成区域验证…"
					return true
				})
			}
		case "verify_code_blocked", "expired":
			m.mu.Lock()
			nextRefresh := sess.refreshCount + 1
			m.mu.Unlock()
			if nextRefresh > maxQRRefreshCount {
				msg := "二维码多次过期，请重新获取"
				if resp.Status == "verify_code_blocked" {
					msg = "多次输入验证码错误，请稍后重试"
				}
				m.finishSession(sess, "expired", msg)
				return
			}
			var localTokens []string
			if m.listTokens != nil {
				localTokens = m.listTokens(ctx)
			}
			newQR, qrErr := m.client.FetchQRCode(ctx, DefaultBaseURL, DefaultBotType, localTokens)
			if qrErr != nil || strings.TrimSpace(newQR.QRCode) == "" || strings.TrimSpace(newQR.QRCodeImgContent) == "" {
				m.finishSession(sess, "error", "刷新微信登录二维码失败，请重试")
				return
			}
			m.updateSession(sess, func(s *loginSession) bool {
				s.qrcode = newQR.QRCode
				s.qrcodeURL = newQR.QRCodeImgContent
				s.baseURL = DefaultBaseURL
				s.pendingVerifyCode = ""
				s.verifyCodeFailed = false
				s.refreshCount = nextRefresh
				s.status = "wait"
				if resp.Status == "verify_code_blocked" {
					s.message = "验证码多次错误，已自动刷新二维码，请重新扫码"
				} else {
					s.message = "二维码已过期，已自动刷新，请重新扫码"
				}
				return true
			})
		case "binded_redirect":
			if m.onComplete != nil {
				if err := m.onComplete(ctx, LoginResult{AlreadyDone: true}); err != nil {
					m.finishSession(sess, "error", fmt.Sprintf("恢复已绑定微信连接失败：%v", err))
					return
				}
			}
			m.finishSession(sess, "already_connected", "该微信已连接过当前 Tuka，已恢复连接")
			return
		case "confirmed":
			botID := strings.TrimSpace(resp.ILinkBotID)
			token := strings.TrimSpace(resp.BotToken)
			if botID == "" || token == "" {
				m.finishSession(sess, "error", "微信确认成功但未返回完整的机器人凭据")
				return
			}
			finalBase := strings.TrimSpace(resp.BaseURL)
			if finalBase == "" {
				finalBase = DefaultBaseURL
			}
			if m.onComplete != nil {
				if err := m.onComplete(ctx, LoginResult{
					AccountID:   botID,
					BotToken:    token,
					BaseURL:     finalBase,
					ILinkUserID: strings.TrimSpace(resp.ILinkUserID),
				}); err != nil {
					m.finishSession(sess, "error", fmt.Sprintf("保存微信登录凭据失败：%v", err))
					return
				}
			}
			m.updateSession(sess, func(s *loginSession) bool {
				s.status = "confirmed"
				s.accountID = botID
				s.ilinkUserID = strings.TrimSpace(resp.ILinkUserID)
				s.message = "微信连接成功"
				return true
			})
			return
		}

		select {
		case <-ctx.Done():
			continue
		case <-time.After(1 * time.Second):
		}
	}
}

func (m *LoginManager) updateSession(sess *loginSession, fn func(*loginSession) bool) {
	m.mu.Lock()
	if m.current != sess {
		m.mu.Unlock()
		return
	}
	changed := fn(sess)
	snap := sess.snapshotLocked()
	m.mu.Unlock()
	if changed {
		m.emit(snap)
	}
}

func (m *LoginManager) finishSession(sess *loginSession, status, msg string) {
	m.updateSession(sess, func(s *loginSession) bool {
		s.status = status
		s.pendingVerifyCode = ""
		s.message = msg
		return true
	})
}

func (m *LoginManager) emit(state LoginState) {
	if m.onUpdate != nil {
		m.onUpdate(state)
	}
}

func (s *loginSession) snapshotLocked() LoginState {
	return LoginState{
		SessionID:        s.id,
		Status:           s.status,
		QRCodeURL:        s.qrcodeURL,
		AccountID:        s.accountID,
		ILinkUserID:      s.ilinkUserID,
		Message:          s.message,
		RefreshCount:     s.refreshCount,
		NeedVerifyCode:   s.status == "need_verifycode",
		VerifyCodeFailed: s.verifyCodeFailed,
	}
}
