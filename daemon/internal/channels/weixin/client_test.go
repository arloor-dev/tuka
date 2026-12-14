package weixin

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func TestQuoteLosslessIDFields(t *testing.T) {
	raw := `{"message_id":9007199254740993,"text":"message_id: 123","item_list":[{"msg_id":1234567890123456789,"ref_msg":{"svr_id":42}}]}`
	quoted := quoteLosslessIDFields([]byte(raw))
	var resp struct {
		MessageID string `json:"message_id"`
		Text      string `json:"text"`
		ItemList  []struct {
			MsgID  string `json:"msg_id"`
			RefMsg struct {
				SvrID string `json:"svr_id"`
			} `json:"ref_msg"`
		} `json:"item_list"`
	}
	if err := json.Unmarshal(quoted, &resp); err != nil {
		t.Fatalf("Unmarshal quoted JSON: %v", err)
	}
	if resp.MessageID != "9007199254740993" {
		t.Fatalf("MessageID = %q", resp.MessageID)
	}
	if resp.Text != "message_id: 123" {
		t.Fatalf("Text corrupted: %q", resp.Text)
	}
	if resp.ItemList[0].MsgID != "1234567890123456789" || resp.ItemList[0].RefMsg.SvrID != "42" {
		t.Fatalf("nested IDs = %+v", resp.ItemList[0])
	}
}

func TestClientQRAndCDNUploadDownload(t *testing.T) {
	var sawHeaders atomic.Bool
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/get_bot_qrcode":
			if r.Header.Get("iLink-App-Id") == ILinkAppID && r.Header.Get("X-WECHAT-UIN") != "" {
				sawHeaders.Store(true)
			}
			_ = json.NewEncoder(w).Encode(QRCodeResponse{
				QRCode:           "qr-123",
				QRCodeImgContent: "https://weixin.qq.com/x/qr-123",
			})
		case "/ilink/bot/getuploadurl":
			_ = json.NewEncoder(w).Encode(GetUploadUrlResp{
				UploadFullURL: srv.URL + "/cdn-upload",
			})
		case "/cdn-upload":
			w.Header().Set("x-encrypted-param", "enc-param-xyz")
			w.WriteHeader(http.StatusOK)
		case "/download":
			if r.URL.Query().Get("encrypted_query_param") != "enc-param-xyz" {
				http.Error(w, "bad param", http.StatusBadRequest)
				return
			}
			// Echo back uploaded ciphertext stored by client test? Let's test separately below.
			w.WriteHeader(http.StatusOK)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	client := NewClient(srv.Client(), "Tuka/test")
	qr, err := client.FetchQRCode(context.Background(), srv.URL, DefaultBotType, []string{"old-tok"})
	if err != nil {
		t.Fatalf("FetchQRCode: %v", err)
	}
	if qr.QRCode != "qr-123" || !sawHeaders.Load() {
		t.Fatalf("unexpected QR response or headers: %+v", qr)
	}

	uploaded, err := client.UploadMedia(context.Background(), srv.URL, srv.URL, "bot-tok", "user-1", UploadMediaTypeImage, []byte("hello image"))
	if err != nil {
		t.Fatalf("UploadMedia: %v", err)
	}
	if uploaded.DownloadParam != "enc-param-xyz" || uploaded.RawSize != len("hello image") {
		t.Fatalf("unexpected uploaded metadata: %+v", uploaded)
	}
}

func TestClientCDNDownloadDecrypt(t *testing.T) {
	plain := []byte("secret image payload")
	key := []byte("1234567890abcdef")
	cipher, err := EncryptAESECB(plain, key)
	if err != nil {
		t.Fatalf("EncryptAESECB: %v", err)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/download" || r.URL.Query().Get("encrypted_query_param") != "p1" {
			http.NotFound(w, r)
			return
		}
		_, _ = w.Write(cipher)
	}))
	defer srv.Close()

	client := NewClient(srv.Client(), "")
	got, err := client.DownloadMedia(context.Background(), srv.URL, &CDNMedia{
		EncryptQueryParam: "p1",
	}, "31323334353637383930616263646566", 1024)
	if err != nil {
		t.Fatalf("DownloadMedia: %v", err)
	}
	if string(got) != string(plain) {
		t.Fatalf("decrypted = %q, want %q", got, plain)
	}
}

func TestLoginManagerStateMachine(t *testing.T) {
	var step atomic.Int32
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/get_bot_qrcode":
			_ = json.NewEncoder(w).Encode(QRCodeResponse{
				QRCode:           "qr-step",
				QRCodeImgContent: "https://weixin.qq.com/x/qr-step",
			})
		case "/ilink/bot/get_qrcode_status":
			cur := step.Add(1)
			switch cur {
			case 1:
				_ = json.NewEncoder(w).Encode(QRStatusResponse{Status: "wait"})
			case 2:
				_ = json.NewEncoder(w).Encode(QRStatusResponse{Status: "need_verifycode"})
			default:
				if !strings.Contains(r.URL.RawQuery, "verify_code=8899") {
					_ = json.NewEncoder(w).Encode(QRStatusResponse{Status: "need_verifycode"})
					return
				}
				_ = json.NewEncoder(w).Encode(QRStatusResponse{
					Status:      "confirmed",
					BotToken:    "bot-tok-ok",
					ILinkBotID:  "bot-id@im.bot",
					BaseURL:     srv.URL,
					ILinkUserID: "wx-owner-1",
				})
			}
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	// Point DefaultBaseURL traffic? Wait: LoginManager uses DefaultBaseURL, so let's intercept via custom RoundTripper.
	client := NewClient(&http.Client{
		Transport: rewriteHostTransport{target: srv.URL, inner: srv.Client().Transport},
	}, "Tuka/test")

	doneCh := make(chan LoginResult, 1)
	mgr := NewLoginManager(client, nil, nil, func(_ context.Context, res LoginResult) error {
		doneCh <- res
		return nil
	}, nil)

	st, err := mgr.Start(context.Background())
	if err != nil {
		t.Fatalf("Start: %v", err)
	}
	defer mgr.Cancel()

	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		cur, ok := mgr.Status(st.SessionID)
		if ok && cur.Status == "need_verifycode" {
			break
		}
		time.Sleep(50 * time.Millisecond)
	}
	if _, err := mgr.SubmitVerifyCode(st.SessionID, "8899"); err != nil {
		t.Fatalf("SubmitVerifyCode: %v", err)
	}

	select {
	case res := <-doneCh:
		if res.AccountID != "bot-id@im.bot" || res.BotToken != "bot-tok-ok" || res.ILinkUserID != "wx-owner-1" {
			t.Fatalf("unexpected LoginResult: %+v", res)
		}
	case <-time.After(8 * time.Second):
		t.Fatalf("timed out waiting for login confirmation")
	}
}

func TestPollQRStatusRedactsSecretsFromErrors(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Error(w, "upstream error", http.StatusBadGateway)
	}))
	defer srv.Close()

	client := NewClient(srv.Client(), "Tuka/test")
	_, err := client.PollQRStatus(context.Background(), srv.URL, "secret-qr-token", "998877")
	if err == nil {
		t.Fatalf("expected error")
	}
	if strings.Contains(err.Error(), "secret-qr-token") || strings.Contains(err.Error(), "998877") {
		t.Fatalf("PollQRStatus error leaked secret query params: %v", err)
	}
}

func TestUploadMediaRedactsSignedURLFromTransportErrors(t *testing.T) {
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/getuploadurl":
			_ = json.NewEncoder(w).Encode(GetUploadUrlResp{
				UploadFullURL: "http://127.0.0.1:1/upload?encrypted_query_param=secret-upload-param",
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	client := NewClient(srv.Client(), "Tuka/test")
	_, err := client.UploadMedia(context.Background(), srv.URL, srv.URL, "tok", "u1", UploadMediaTypeImage, []byte("abc"))
	if err == nil {
		t.Fatalf("expected transport error")
	}
	if strings.Contains(err.Error(), "secret-upload-param") {
		t.Fatalf("UploadMedia error leaked CDN query param: %v", err)
	}
}

type rewriteHostTransport struct {
	target string
	inner  http.RoundTripper
}

func (t rewriteHostTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	cloned := req.Clone(req.Context())
	targetURL := t.target + req.URL.RequestURI()
	parsed, err := req.URL.Parse(targetURL)
	if err != nil {
		return nil, err
	}
	cloned.URL = parsed
	cloned.Host = parsed.Host
	if t.inner != nil {
		return t.inner.RoundTrip(cloned)
	}
	return http.DefaultTransport.RoundTrip(cloned)
}
