//go:build js && wasm

// Browser-side transport. No business request is ever passed to fetch or the BFF.
package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"crypto/tls"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"syscall/js"
	"time"

	"github.com/coder/websocket"
)

var pool sync.Map

func transport(base, pin string) *http.Transport {
	if tr, ok := pool.Load(base); ok {
		return tr.(*http.Transport)
	}
	t := &http.Transport{
		ForceAttemptHTTP2: true, MaxConnsPerHost: 4, IdleConnTimeout: 60 * time.Second, TLSHandshakeTimeout: 10 * time.Second,
		TLSClientConfig: &tls.Config{
			MinVersion: tls.VersionTLS13,
			// Private PKI: authenticate the leaf SPKI from the QR instead of WebPKI.
			InsecureSkipVerify: true, VerifyConnection: func(s tls.ConnectionState) error {
				if len(s.PeerCertificates) > 0 {
					hash := sha256.Sum256(s.PeerCertificates[0].RawSubjectPublicKeyInfo)
					if hex.EncodeToString(hash[:]) == pin {
						return nil
					}
				}
				return errors.New("设备公钥不匹配")
			}},
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			ctx, cancel := context.WithTimeout(ctx, 12*time.Second)
			defer cancel()
			ws, _, err := websocket.Dial(ctx, "wss"+strings.TrimPrefix(base, "https")+"/e2e", nil)
			if err != nil {
				return nil, err
			}
			c := websocket.NetConn(context.Background(), ws, websocket.MessageBinary)
			ws.SetReadLimit(1 << 20)
			return c, nil
		},
	}
	actual, _ := pool.LoadOrStore(base, t)
	return actual.(*http.Transport)
}

func serve(ctx context.Context, data, port js.Value, credit <-chan struct{}) error {
	base := data.Get("base").String()
	u, err := url.Parse(base)
	if err != nil {
		return errors.New("加密中继地址无效")
	}
	pin := strings.TrimPrefix(u.Path, "/i/")
	_, decodeErr := hex.DecodeString(pin)
	if u.Scheme != "https" || u.Host == "" || u.User != nil || base != "https://"+u.Host+"/i/"+pin || len(pin) != 64 || decodeErr != nil {
		return errors.New("加密中继地址无效")
	}
	payload := data.Get("body")
	body := make([]byte, payload.Length())
	js.CopyBytesToGo(body, payload)
	req, err := http.NewRequestWithContext(ctx, data.Get("method").String(), "https://tuka.invalid"+data.Get("path").String(), bytes.NewReader(body))
	if err != nil {
		return err
	}
	var headers map[string]string
	if err = json.Unmarshal([]byte(data.Get("headers").String()), &headers); err != nil {
		return err
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	if !strings.HasPrefix(req.Header.Get("Authorization"), "Bearer t2."+pin+".") {
		return errors.New("配对身份不匹配")
	}
	resp, err := transport(base, pin).RoundTrip(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	h := make(map[string]any)
	for k := range resp.Header {
		h[k] = resp.Header.Get(k)
	}
	port.Call("postMessage", map[string]any{"status": resp.StatusCode, "headers": h})
	buf := make([]byte, 32768)
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-credit:
		}
		n, err := resp.Body.Read(buf)
		for n == 0 && err == nil {
			n, err = resp.Body.Read(buf)
		}
		if n > 0 {
			a := js.Global().Get("Uint8Array").New(n)
			js.CopyBytesToJS(a, buf[:n])
			port.Call("postMessage", map[string]any{"chunk": a})
		}
		if err == io.EOF {
			port.Call("postMessage", map[string]any{"done": true})
			return nil
		}
		if err != nil {
			return err
		}
	}
}

func main() {
	js.Global().Set("relayRequest", js.FuncOf(func(_ js.Value, args []js.Value) any {
		data, port := args[0], args[1]
		ctx, cancel := context.WithCancel(context.Background())
		credit := make(chan struct{}, 1)
		listener := js.FuncOf(func(_ js.Value, ev []js.Value) any {
			if ev[0].Get("data").String() == "cancel" {
				cancel()
			} else {
				select {
				case credit <- struct{}{}:
				default:
				}
			}
			return nil
		})
		port.Set("onmessage", listener)
		go func() {
			defer cancel()
			defer listener.Release()
			defer port.Call("close")
			if err := serve(ctx, data, port, credit); err != nil {
				port.Call("postMessage", map[string]any{"error": err.Error()})
			}
		}()
		return nil
	}))
	select {}
}
