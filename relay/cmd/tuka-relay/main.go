package main

import (
	"context"
	"errors"
	"flag"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/arloor/tuka/relay/internal/relay"
)

func main() {
	checkTLS := flag.Bool("check-tls", false, "validate configuration and TLS credentials without listening")
	flag.Parse()
	logger := slog.New(slog.NewJSONHandler(os.Stdout, nil))
	cfg, err := relay.ConfigFromEnv(os.Getenv, logger)
	if err != nil {
		logger.Error("invalid relay configuration", "error", err)
		os.Exit(1)
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, syscall.SIGINT)
	defer stop()
	tlsConfig, err := relayTLS(ctx, logger, 30*time.Second)
	if err != nil {
		logger.Error("initialize relay TLS", "error", err)
		if *checkTLS && errors.Is(err, os.ErrPermission) {
			os.Exit(77) // EX_NOPERM: deploy.sh may repair file ACLs and retry.
		}
		os.Exit(1)
	}
	if *checkTLS {
		return
	}
	r, err := relay.New(ctx, cfg)
	if err != nil {
		logger.Error("initialize relay", "error", err)
		os.Exit(1)
	}
	ln, err := net.Listen("tcp", cfg.Listen)
	if err != nil {
		logger.Error("listen failed", "addr", cfg.Listen, "error", err)
		os.Exit(1)
	}
	srv := &http.Server{
		Handler:           r.Handler(),
		TLSConfig:         tlsConfig,
		ReadHeaderTimeout: cfg.HandshakeTimeout,
		IdleTimeout:       2 * time.Minute,
		MaxHeaderBytes:    1 << 20,
		ErrorLog:          slog.NewLogLogger(logger.Handler(), slog.LevelError),
	}
	serveErr := make(chan error, 1)
	go func() {
		serveErr <- srv.ServeTLS(ln, "", "")
	}()
	logger.Info("tuka-relay listening on HTTPS", "addr", ln.Addr().String(), "allow_anonymous", cfg.AllowAnonymous, "access_tokens", len(cfg.AccessTokens), "allowed_ids", len(cfg.AllowedIDs))

	exitCode := 0
	select {
	case <-ctx.Done():
	case err := <-serveErr:
		if err != nil && !errors.Is(err, http.ErrServerClosed) {
			logger.Error("relay server stopped", "error", err)
			exitCode = 1
		}
	}

	shutdownCtx, cancel := context.WithTimeout(context.Background(), cfg.ShutdownTimeout)
	defer cancel()
	done := make(chan struct{})
	go func() {
		_ = srv.Shutdown(shutdownCtx)
		close(done)
	}()
	r.Shutdown(shutdownCtx)
	select {
	case <-done:
	case <-shutdownCtx.Done():
		_ = srv.Close()
	}
	if exitCode != 0 {
		os.Exit(exitCode)
	}
}
