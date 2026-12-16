package main

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"slices"
	"sync/atomic"
	"time"
)

// Watch the paths, not the original inodes. ACME may replace either file by rename.
// No disk access or locks are needed in the handshake path.
func relayTLS(ctx context.Context, logger *slog.Logger, interval time.Duration) (*tls.Config, error) {
	certFile := os.Getenv("TUKA_RELAY_TLS_CERT_FILE")
	keyFile := os.Getenv("TUKA_RELAY_TLS_KEY_FILE")
	name := os.Getenv("TUKA_RELAY_TLS_SERVER_NAME")
	if certFile == "" || keyFile == "" || name == "" {
		return nil, errors.New("TUKA_RELAY_TLS_CERT_FILE, TUKA_RELAY_TLS_KEY_FILE and TUKA_RELAY_TLS_SERVER_NAME are required")
	}

	var current atomic.Pointer[tls.Certificate]
	reload := func() error {
		pair, err := tls.LoadX509KeyPair(certFile, keyFile)
		if err != nil {
			return err
		}
		leaf, err := x509.ParseCertificate(pair.Certificate[0])
		if err != nil {
			return err
		}
		if err := leaf.VerifyHostname(name); err != nil {
			return err
		}
		if now := time.Now(); now.Before(leaf.NotBefore) || now.After(leaf.NotAfter) {
			return fmt.Errorf("certificate outside validity period %s to %s", leaf.NotBefore, leaf.NotAfter)
		}
		if prev := current.Load(); prev != nil && slices.EqualFunc(prev.Certificate, pair.Certificate, bytes.Equal) {
			return nil
		}
		current.Store(&pair)
		logger.Info("loaded relay TLS certificate", "server_name", name, "expires", leaf.NotAfter)
		return nil
	}
	if err := reload(); err != nil {
		return nil, err
	}
	go func() {
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				if err := reload(); err != nil {
					logger.Warn("relay TLS reload failed, retaining previous certificate", "error", err)
				}
			}
		}
	}()
	return &tls.Config{
		MinVersion: tls.VersionTLS12,
		GetCertificate: func(*tls.ClientHelloInfo) (*tls.Certificate, error) {
			return current.Load(), nil
		},
	}, nil
}
