package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"syscall"

	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/computerclient"
)

func browserCommand(args []string) error {
	const usage = "usage: tukad browser run --task <task> [flags]"
	if len(args) == 0 {
		return errors.New(usage)
	}
	if args[0] == "-h" || args[0] == "--help" {
		args = []string{"run", "--help"}
	}
	if args[0] != "run" {
		return errors.New(usage)
	}
	flags := flag.NewFlagSet("tukad browser run", flag.ContinueOnError)
	client := &computerclient.Client{
		URL:   os.Getenv("TUKA_DAEMON_URL"),
		Token: os.Getenv("TUKA_DAEMON_TOKEN"),
	}
	var input struct {
		browseragent.BrowserAgentInput
		Model string `json:"model,omitempty"`
	}
	flags.StringVar(&client.DataDir, "data-dir", firstNonEmpty(os.Getenv("TUKA_DATA_DIR"), defaultAppDataDir()), "Tuka daemon data directory")
	flags.StringVar(&input.Task, "task", "", "Browser task with a clear completion condition")
	flags.StringVar(&input.URL, "url", "", "Starting page URL")
	flags.StringVar(&input.TabGroup, "tab-group", "", "Tab group name for this task and its follow-ups")
	flags.StringVar(&input.Browser, "browser", browseragent.BrowserEdge, "Browser: edge, chrome, or auto")
	flags.BoolVar(&input.RequireLive, "require-live", true, "Require attachment to the running browser's active profile")
	flags.StringVar(&input.Profile, "profile", "", "Named profile for staged fallback (requires --require-live=false)")
	flags.StringVar(&input.Model, "model", "", "Daemon model ID (defaults to the daemon's configured model)")
	flags.BoolVar(&input.CloseAfter, "close-after", false, "Release the managed browser session after the task")
	if err := flags.Parse(args[1:]); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if flags.NArg() != 0 {
		return errors.New("unexpected positional arguments")
	}
	if strings.TrimSpace(input.Task) == "" {
		return errors.New("--task is required")
	}
	if input.RequireLive && strings.TrimSpace(input.Profile) != "" {
		return errors.New("--profile requires --require-live=false; live attachment uses the active profile")
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	var output browseragent.BrowserAgentOutput
	if err := client.Do(ctx, http.MethodPost, "/api/browser/tasks", input, &output); err != nil {
		return err
	}
	if err := json.NewEncoder(os.Stdout).Encode(output); err != nil {
		return err
	}
	if output.Partial {
		return errors.New("browser task incomplete; inspect partial and stop_reason")
	}
	return nil
}
