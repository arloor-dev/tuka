package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"syscall"

	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/computerclient"
	"github.com/modelcontextprotocol/go-sdk/mcp"
)

func computerCommand(args []string) error {
	if len(args) == 0 {
		return errors.New("usage: tukad computer-use <run|mcp|status|takeover|resume> [flags]")
	}
	command := args[0]
	flags := flag.NewFlagSet("computer-use "+command, flag.ContinueOnError)
	c := &computerclient.Client{Token: os.Getenv("TUKA_DAEMON_TOKEN")}
	flags.StringVar(&c.DataDir, "data-dir", firstNonEmpty(os.Getenv("TUKA_DATA_DIR"), defaultAppDataDir()), "Daemon data directory containing private discovery file")
	flags.StringVar(&c.URL, "url", os.Getenv("TUKA_DAEMON_URL"), "Explicit loopback daemon URL (requires TUKA_DAEMON_TOKEN)")
	var input computerclient.TaskInput
	var window uint64
	var runID string
	flags.StringVar(&input.Task, "task", "", "Desktop task including completion criteria")
	flags.StringVar(&input.App, "app", "", "Target application")
	flags.StringVar(&input.Title, "title", "", "Target window title")
	flags.StringVar(&input.Model, "model", "", "Configured daemon model ID")
	flags.Uint64Var(&window, "window", 0, "Target window ID")
	flags.StringVar(&runID, "run-id", "", "Control run ID from status")
	if err := flags.Parse(args[1:]); err != nil {
		return err
	}
	if flags.NArg() != 0 {
		return fmt.Errorf("unexpected positional arguments")
	}
	if window != 0 {
		input.WindowID = &window
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	var output any
	var err error
	switch command {
	case "mcp":
		return computerclient.RunMCP(ctx, c, &mcp.StdioTransport{})
	case "run":
		if input.Task == "" {
			return errors.New("--task is required")
		}
		output, err = c.Run(ctx, input)
	case "status":
		err = c.Do(ctx, http.MethodGet, "/api/chat/control-runs", nil, &output)
	case "takeover":
		if runID == "" {
			return errors.New("--run-id is required")
		}
		err = c.Do(ctx, http.MethodPost, "/api/chat/control-runs/"+url.PathEscape(runID)+"/takeover", struct{}{}, &output)
	case "resume":
		err = c.Do(ctx, http.MethodPost, "/api/chat/control-runs/resume", struct{}{}, &output)
	default:
		return fmt.Errorf("unknown computer-use command: %s", command)
	}
	if err != nil {
		return err
	}
	if err := json.NewEncoder(os.Stdout).Encode(output); err != nil {
		return err
	}
	if result, ok := output.(computeragent.ComputerAgentOutput); ok && result.Partial {
		return errors.New("computer task incomplete; inspect partial and stop_reason")
	}
	return nil
}
