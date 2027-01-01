// Standalone interoperability probe, built by scripts/test-headless-relay.py
// using relay/go.mod. No token, URL, or HTTP body is included in diagnostics.
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/mldsa"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/url"
	"os"
	"path"
	"strings"
	"time"

	"github.com/coder/websocket"
)

func check(ok bool, stage string) {
	if !ok {
		fmt.Fprintln(os.Stderr, stage)
		os.Exit(1)
	}
}
func read(p string) []byte {
	v, e := os.ReadFile(p)
	check(e == nil, "fixture input")
	return bytes.TrimSpace(v)
}
func main() {
	mode, file := os.Args[1], os.Args[2]
	u, e := url.Parse(string(read(file)))
	check(e == nil && u.Query().Get("v") == "3", "pair structure")
	base, e := url.Parse(u.Query().Get("url"))
	check(e == nil && base.Scheme == "https" && base.Hostname() == "127.0.0.1", "loopback relay required")
	pin := path.Base(base.Path)
	nonce := string(read(file + ".nonce"))
	key := "t3." + pin + "." + u.Query().Get("pair") + "." + nonce
	outerRoots := x509.NewCertPool()
	check(outerRoots.AppendCertsFromPEM(read(os.Getenv("TUKA_TEST_RELAY_CA"))), "test CA")
	outer := &http.Client{Transport: &http.Transport{TLSClientConfig: &tls.Config{RootCAs: outerRoots}}, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	// Relay identities are self signed. Use the paired SPKI as the trust
	// anchor, then perform normal name, validity and server-auth checks.
	cfg := &tls.Config{MinVersion: tls.VersionTLS13, CurvePreferences: []tls.CurveID{tls.MLKEM1024}, NextProtos: []string{"h2"}, ServerName: "tuka.invalid", InsecureSkipVerify: true, VerifyConnection: func(s tls.ConnectionState) error {
		if len(s.PeerCertificates) != 1 {
			return errors.New("chain")
		}
		leaf := s.PeerCertificates[0]
		pub, ok := leaf.PublicKey.(*mldsa.PublicKey)
		if !ok || pub.Parameters() != mldsa.MLDSA65() || s.CurveID != tls.MLKEM1024 || s.CipherSuite != tls.TLS_AES_256_GCM_SHA384 {
			return errors.New("V3 TLS profile")
		}
		hash := sha256.Sum256(leaf.RawSubjectPublicKeyInfo)
		if hex.EncodeToString(hash[:]) != pin {
			return errors.New("identity")
		}
		roots := x509.NewCertPool()
		roots.AddCert(leaf)
		_, e := leaf.Verify(x509.VerifyOptions{Roots: roots, DNSName: "tuka.invalid"})
		return e
	}}
	client := &http.Client{Timeout: 45 * time.Second, CheckRedirect: outer.CheckRedirect, Transport: &http.Transport{ForceAttemptHTTP2: true, DialTLSContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
		ws, _, e := websocket.Dial(ctx, "wss://"+base.Host+base.Path+"/e2e", &websocket.DialOptions{HTTPClient: outer})
		if e != nil {
			return nil, e
		}
		conn := tls.Client(websocket.NetConn(context.Background(), ws, websocket.MessageBinary), cfg)
		if e = conn.HandshakeContext(ctx); e != nil {
			conn.Close()
			return nil, e
		}
		return conn, nil
	}}}
	call := func(method, p, content string, data []byte, rev string, want int) *http.Response {
		req, e := http.NewRequest(method, "https://tuka.invalid/api/chat/"+p, bytes.NewReader(data))
		check(e == nil, "request")
		req.Header.Set("Authorization", "Bearer "+key)
		req.Header.Set("X-Tuka-Client", os.Getenv("TUKA_TEST_LABEL"))
		req.Header.Set("Content-Type", content)
		req.Header.Set("X-Terminal-Protocol", "2")
		if rev != "" {
			req.Header.Set("If-Match", rev)
		}
		r, e := client.Do(req)
		check(e == nil, "V3 transport: "+p)
		check(r.ProtoMajor == 2 && r.StatusCode == want, fmt.Sprintf("%s %s status %d, expected %d", method, p, r.StatusCode, want))
		return r
	}
	obj := func(r *http.Response) map[string]any {
		defer r.Body.Close()
		var m map[string]any
		check(json.NewDecoder(r.Body).Decode(&m) == nil, "JSON response")
		return m
	}
	if mode == "denied" {
		call("GET", "capabilities", "", nil, "", 401).Body.Close()
		return
	}
	caps := obj(call("GET", "capabilities", "", nil, "", 200))
	perms := caps["permissions"].(map[string]any)
	check(caps["mode"] == "headless" && perms["manageRemoteAccess"] == true && perms["rotateRemoteToken"] == false && perms["shareLan"] == false, "capabilities")
	switch mode {
	case "run-a", "run-b":
		label := strings.TrimPrefix(mode, "run-")
		data, _ := json.Marshal(map[string]any{"message": "fixture-request-" + label})
		r := call("POST", "run_sse", "application/json", data, "", 200)
		defer r.Body.Close()
		scan := bufio.NewScanner(r.Body)
		scan.Buffer(make([]byte, 65536), 4<<20)
		kind, sid := "", ""
		committed, answer, done := false, false, false
		for scan.Scan() {
			line := scan.Text()
			if strings.HasPrefix(line, "event: ") {
				kind = strings.TrimPrefix(line, "event: ")
				continue
			}
			raw, ok := strings.CutPrefix(line, "data: ")
			if !ok {
				continue
			}
			switch kind {
			case "session":
				var v struct{ SessionId string }
				check(json.Unmarshal([]byte(raw), &v) == nil && v.SessionId != "", "session frame")
				if sid == "" {
					sid = v.SessionId
					check(os.WriteFile(file+".session", []byte(sid), 0600) == nil, "session marker")
				} else {
					check(sid == v.SessionId, "session changed")
				}
			case "input_committed":
				check(sid != "", "input ordering")
				committed = true
			case "event":
				if strings.Contains(raw, "fixture-answer-b") {
					check(committed && label == "b", "answer ownership/order")
					answer = true
				}
				check(!strings.Contains(raw, "fixture-answer-a"), "cancelled result delivered")
			case "done":
				check(answer && label == "b", "completion ordering")
				done = true
			case "error":
				check(label == "a", "unexpected run error")
			}
		}
		check(scan.Err() == nil && committed && done == (label == "b"), "run stream result")
		return
	case "probe":
		return
	case "stream":
		r := call("GET", "events", "", nil, "", 200)
		scan := bufio.NewScanner(r.Body)
		var events int
		for scan.Scan() {
			switch scan.Text() {
			case "event: feishu_status":
				check(events == 0, "unexpected initial event")
				events++
				check(os.WriteFile(file+".ready", nil, 0600) == nil, "ready marker")
			case "event: instance_settings_changed":
				check(events >= 1, "event order")
				events++
				if events == 2 {
					check(os.WriteFile(file+".changed", nil, 0600) == nil, "changed marker")
				}
			}
		}
		check(scan.Err() == nil && events >= 1, "stream did not close cleanly")
		return
	case "restart":
		body, _ := json.Marshal(map[string]any{"expectedBootId": caps["bootId"], "requestId": "fixture"})
		call("POST", "instance/restart", "application/json", body, "", 202).Body.Close()
		return
	case "exercise":
	default:
		check(false, "unknown mode")
	}
	settings := obj(call("GET", "settings", "", nil, "", 200))["settings"].(map[string]any)
	rev := settings["revision"].(string)
	obj(call("PUT", "settings", "application/json", []byte(`{"memory":{"enabled":true}}`), rev, 200))
	call("PUT", "settings", "application/json", []byte(`{"memory":{"enabled":false}}`), rev, 409).Body.Close()
	call("GET", "workspace/directories", "", nil, "", 200).Body.Close()
	call("GET", "remote/devices", "", nil, "", 403).Body.Close()
	call("POST", "remote/token/reveal", "", nil, "", 403).Body.Close()
	call("POST", "remote/token/rotate", "", nil, "", 403).Body.Close()
	call("POST", "media-ticket", "", nil, "", 403).Body.Close()
	var body bytes.Buffer
	multi := multipart.NewWriter(&body)
	f, e := multi.CreateFormFile("file", "hello.txt")
	check(e == nil, "multipart")
	f.Write([]byte("synthetic relay payload"))
	multi.Close()
	info := obj(call("POST", "media", multi.FormDataContentType(), body.Bytes(), "", 201))["media"].(map[string]any)
	r := call("GET", "media/"+info["id"].(string), "", nil, "", 200)
	b, e := io.ReadAll(r.Body)
	r.Body.Close()
	check(e == nil && string(b) == "synthetic relay payload", "file contents")
	term := obj(call("POST", "terminals", "application/json", []byte(`{"rows":24,"cols":80}`), "", 201))
	id := term["id"].(string)
	check(!strings.Contains(id, "/"), "terminal id")
	call("HEAD", "terminals/"+id+"/stream", "", nil, "", 200).Body.Close()
	call("DELETE", "terminals/"+id+"?force=1", "", nil, "", 202).Body.Close()
}
