// Command compact-eval replays real stored Tuka sessions through context
// compaction across one or more configured models without mutating the live
// SQLite database or OAuth credentials.
package main

import (
	"context"
	"database/sql"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"iter"
	"log/slog"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"text/tabwriter"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/glebarez/sqlite"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type cliOptions struct {
	mode            contextcompact.Mode
	dataDir         string
	appName         string
	userID          string
	sessionID       string
	list            bool
	listLimit       int
	beforeEventID   string
	compactionIndex int
	sliceMode       string
	maxEvents       int
	models          string
	subagent        bool
	promptFile      string
	timeout         time.Duration
	outMarkdown     string
	outJSON         string
	verbose         bool
}

type evalResult struct {
	ID            string `json:"id"`
	Provider      string `json:"provider"`
	Model         string `json:"model"`
	Thinking      string `json:"thinking"`
	DurationMs    int64  `json:"duration_ms"`
	PromptTokens  int32  `json:"prompt_tokens"`
	OutputTokens  int32  `json:"output_tokens"`
	ThoughtTokens int32  `json:"thought_tokens"`
	CachedTokens  int32  `json:"cached_tokens"`
	TotalTokens   int32  `json:"total_tokens"`
	SummaryChars  int    `json:"summary_chars"`
	Error         string `json:"error,omitempty"`
	SummaryText   string `json:"summary_text"`
}

type evalReport struct {
	Mode            contextcompact.Mode `json:"mode"`
	GeneratedAt     string              `json:"generated_at"`
	SessionID       string              `json:"session_id"`
	CutoffEventID   string              `json:"cutoff_event_id,omitempty"`
	CompactionIndex int                 `json:"compaction_index,omitempty"`
	SliceMode       string              `json:"slice_mode"`
	PromptKind      string              `json:"prompt_kind"`
	InputEventCount int                 `json:"input_event_count"`
	BaselineSummary string              `json:"baseline_summary,omitempty"`
	BaselineChars   int                 `json:"baseline_chars,omitempty"`
	Results         []evalResult        `json:"results"`
}

type sliceOutcome struct {
	Events        []*session.Event
	CutoffEventID string
	BaselineText  string
}

func main() {
	if err := run(context.Background(), os.Args[1:], os.Stdout, os.Stderr); err != nil {
		fmt.Fprintf(os.Stderr, "compact-eval: %v\n", err)
		os.Exit(1)
	}
}

func run(ctx context.Context, args []string, stdout, stderr io.Writer) error {
	var opts cliOptions
	var mode string
	fs := flag.NewFlagSet("compact-eval", flag.ContinueOnError)
	fs.SetOutput(stderr)
	fs.StringVar(&opts.dataDir, "data-dir", defaultAppDataDir(), "Tuka data directory (read-only)")
	fs.StringVar(&opts.appName, "app", "tuka", "ADK app name")
	fs.StringVar(&opts.userID, "user", "local", "ADK user ID")
	fs.StringVar(&opts.sessionID, "session", "", "Session ID to inspect or compact")
	fs.BoolVar(&opts.list, "list", false, "List recent sessions (or compaction events when --session is set)")
	fs.IntVar(&opts.listLimit, "limit", 20, "Maximum number of sessions to show with --list")
	fs.StringVar(&opts.beforeEventID, "before-event", "", "Slice events strictly before this event ID")
	fs.IntVar(&opts.compactionIndex, "compaction-index", 0, "1-based compaction event index in the session to use as cutoff and baseline")
	fs.StringVar(&mode, "mode", "cache-safe-fork", "Compaction mode: experimental cache-safe-fork (default, cache_safe_fork) or legacy")
	fs.StringVar(&opts.sliceMode, "slice-mode", "effective", "Event slice mode before cutoff: effective (apply earlier compactions) or raw")
	fs.IntVar(&opts.maxEvents, "max-events", 0, "Optional cap on number of events kept in the slice (simulates mid-turn compaction)")
	fs.StringVar(&opts.models, "models", "", "Comma-separated provider IDs to run (default: all configured in config.json, e.g. openai,gemini,grok,deepseek)")
	fs.BoolVar(&opts.subagent, "subagent", false, "Use the subagent prompt for the selected mode")
	fs.StringVar(&opts.promptFile, "prompt-file", "", "Optional path to a custom prompt template file for A/B testing")
	fs.DurationVar(&opts.timeout, "timeout", contextcompact.DefaultTimeout, "Per-model compaction timeout")
	fs.StringVar(&opts.outMarkdown, "out", "", "Write Markdown report to this file (otherwise prints to stdout)")
	fs.StringVar(&opts.outJSON, "json", "", "Optional path to write structured JSON results")
	fs.BoolVar(&opts.verbose, "verbose", false, "Enable verbose daemon logs on stderr")
	if err := fs.Parse(args); err != nil {
		return err
	}

	parsedMode, ok := contextcompact.ParseMode(mode)
	if !ok {
		return fmt.Errorf("invalid --mode %q: want legacy or cache-safe-fork", mode)
	}
	opts.mode = parsedMode
	if !opts.list && strings.TrimSpace(opts.sessionID) == "" {
		return fmt.Errorf("specify --list to browse sessions or --session <id> to run compaction evaluation")
	}
	if opts.beforeEventID != "" && opts.compactionIndex > 0 {
		return fmt.Errorf("--before-event and --compaction-index are mutually exclusive")
	}
	switch strings.ToLower(strings.TrimSpace(opts.sliceMode)) {
	case "effective", "raw":
		opts.sliceMode = strings.ToLower(strings.TrimSpace(opts.sliceMode))
	default:
		return fmt.Errorf("invalid --slice-mode %q: want effective or raw", opts.sliceMode)
	}

	srcDB := filepath.Join(opts.dataDir, "sessions", "tuka.db")
	if _, err := os.Stat(srcDB); err != nil {
		return fmt.Errorf("open source database %s: %w", srcDB, err)
	}

	tmpDir, err := os.MkdirTemp("", "tuka-compact-eval-*")
	if err != nil {
		return fmt.Errorf("create temp dir: %w", err)
	}
	defer func() { _ = os.RemoveAll(tmpDir) }()

	snapshotDB := filepath.Join(tmpDir, "tuka-snapshot.db")
	if err := snapshotSQLite(ctx, srcDB, snapshotDB); err != nil {
		return fmt.Errorf("snapshot sqlite database: %w", err)
	}

	services, err := runtime.NewPersistentServices(ctx, snapshotDB)
	if err != nil {
		return fmt.Errorf("open snapshot session service: %w", err)
	}
	defer func() { _ = services.Close() }()

	if opts.list {
		if strings.TrimSpace(opts.sessionID) != "" {
			return listSessionCompactions(ctx, services.Sessions, opts, stdout)
		}
		return listRecentSessions(ctx, services.DB(), opts, stdout)
	}

	promptTemplate, promptKind, err := resolvePromptTemplate(opts)
	if err != nil {
		return err
	}

	getResp, err := services.Sessions.Get(ctx, &session.GetRequest{
		AppName:   opts.appName,
		UserID:    opts.userID,
		SessionID: opts.sessionID,
	})
	if err != nil {
		return fmt.Errorf("load session %q: %w", opts.sessionID, err)
	}

	sliced, err := buildEventSlice(getResp.Session, opts.beforeEventID, opts.compactionIndex, opts.sliceMode, opts.maxEvents)
	if err != nil {
		return err
	}
	if len(sliced.Events) == 0 {
		return fmt.Errorf("selected event slice is empty")
	}

	fileCfg, err := localsettings.LoadFile(filepath.Join(opts.dataDir, "config.json"))
	if err != nil {
		return fmt.Errorf("load config.json: %w", err)
	}

	mediaStore, err := localmedia.New(ctx, filepath.Join(opts.dataDir, "media"), services.DB())
	if err != nil {
		return fmt.Errorf("open media store: %w", err)
	}

	logger := slog.New(slog.NewTextHandler(io.Discard, nil))
	if opts.verbose {
		logger = slog.New(slog.NewTextHandler(stderr, &slog.HandlerOptions{Level: slog.LevelInfo}))
	}

	var oauthMgr *openaioauth.Manager
	if fileCfg.OpenAI.AuthMode == localsettings.OpenAIAuthModeChatGPTOAuth {
		oauthDir := filepath.Join(tmpDir, "oauth")
		if err := os.MkdirAll(oauthDir, 0o700); err != nil {
			return fmt.Errorf("create temp oauth dir: %w", err)
		}
		srcOAuth := filepath.Join(opts.dataDir, "openai-oauth.json")
		if err := copyFile(srcOAuth, filepath.Join(oauthDir, "openai-oauth.json")); err != nil {
			return fmt.Errorf("copy openai-oauth.json to temp dir: %w", err)
		}
		oauthMgr, err = openaioauth.NewManager(openaioauth.Config{
			DataDir: oauthDir,
			AppName: "Tuka",
			Logger:  logger,
		})
		if err != nil {
			return fmt.Errorf("init openai oauth manager: %w", err)
		}
		defer oauthMgr.Close()
	}

	modelCfgs, err := buildModelConfigs(fileCfg, oauthMgr, mediaStore.ReadByURI, opts.models)
	if err != nil {
		return err
	}

	_, _ = fmt.Fprintf(stderr, "Session %s: %d events in slice (slice_mode=%s, cutoff=%q, prompt=%s), running %d model(s)...\n",
		opts.sessionID, len(sliced.Events), opts.sliceMode, sliced.CutoffEventID, promptKind, len(modelCfgs))

	results := make([]evalResult, len(modelCfgs))
	var wg sync.WaitGroup
	for i, mc := range modelCfgs {
		mc.CompactionMode = opts.mode
		wg.Add(1)
		go func(idx int, cfg harness.ModelConfig) {
			defer wg.Done()
			res := evalResult{
				ID:       cfg.ID,
				Provider: cfg.Provider,
				Model:    cfg.Model,
				Thinking: string(cfg.Thinking.Level),
			}
			summarizer, sumErr := harness.NewCompactionSummarizer(ctx, cfg, promptTemplate, opts.timeout, logger)
			if sumErr != nil {
				res.Error = sumErr.Error()
				results[idx] = res
				_, _ = fmt.Fprintf(stderr, "  [%s/%s] setup error: %v\n", res.ID, res.Model, sumErr)
				return
			}
			start := time.Now()
			sumRes, runErr := summarizer.SummarizeEvents(ctx, sliced.Events)
			res.DurationMs = time.Since(start).Milliseconds()
			if sumRes.Usage != nil {
				res.PromptTokens = sumRes.Usage.PromptTokenCount
				res.OutputTokens = sumRes.Usage.CandidatesTokenCount
				res.ThoughtTokens = sumRes.Usage.ThoughtsTokenCount
				res.CachedTokens = sumRes.Usage.CachedContentTokenCount
				res.TotalTokens = sumRes.Usage.TotalTokenCount
			}
			if runErr != nil {
				res.Error = runErr.Error()
				results[idx] = res
				_, _ = fmt.Fprintf(stderr, "  [%s/%s] failed in %dms: %v\n", res.ID, res.Model, res.DurationMs, runErr)
				return
			}
			res.SummaryText = extractContentText(sumRes.Content)
			res.SummaryChars = len([]rune(res.SummaryText))
			results[idx] = res
			_, _ = fmt.Fprintf(stderr, "  [%s/%s] ok in %dms (prompt=%d out=%d thought=%d chars=%d)\n",
				res.ID, res.Model, res.DurationMs, res.PromptTokens, res.OutputTokens, res.ThoughtTokens, res.SummaryChars)
		}(i, mc)
	}
	wg.Wait()

	report := evalReport{
		Mode:            opts.mode,
		GeneratedAt:     time.Now().Format(time.RFC3339),
		SessionID:       opts.sessionID,
		CutoffEventID:   sliced.CutoffEventID,
		CompactionIndex: opts.compactionIndex,
		SliceMode:       opts.sliceMode,
		PromptKind:      promptKind,
		InputEventCount: len(sliced.Events),
		BaselineSummary: sliced.BaselineText,
		BaselineChars:   len([]rune(sliced.BaselineText)),
		Results:         results,
	}

	if opts.outJSON != "" {
		data, err := json.MarshalIndent(report, "", "  ")
		if err != nil {
			return fmt.Errorf("marshal json report: %w", err)
		}
		if err := os.WriteFile(opts.outJSON, append(data, '\n'), 0o600); err != nil {
			return fmt.Errorf("write json report: %w", err)
		}
		_, _ = fmt.Fprintf(stderr, "Wrote JSON report to %s\n", opts.outJSON)
	}

	md := renderMarkdownReport(report)
	if opts.outMarkdown != "" {
		if err := os.WriteFile(opts.outMarkdown, []byte(md), 0o600); err != nil {
			return fmt.Errorf("write markdown report: %w", err)
		}
		_, _ = fmt.Fprintf(stderr, "Wrote Markdown report to %s\n", opts.outMarkdown)
		return nil
	}
	_, err = io.WriteString(stdout, md)
	return err
}

func defaultAppDataDir() string {
	if base, err := os.UserConfigDir(); err == nil && strings.TrimSpace(base) != "" {
		return filepath.Join(base, "tuka")
	}
	if home, err := os.UserHomeDir(); err == nil && strings.TrimSpace(home) != "" {
		return filepath.Join(home, ".tuka")
	}
	return filepath.Join(".", "data")
}

// snapshotSQLite creates an atomic read-only copy of srcPath at dstPath via
// SQLite's VACUUM INTO so a live WAL database can be inspected without locking
// or mutating it.
func snapshotSQLite(ctx context.Context, srcPath, dstPath string) error {
	absSrc, err := filepath.Abs(srcPath)
	if err != nil {
		return err
	}
	absDst, err := filepath.Abs(dstPath)
	if err != nil {
		return err
	}
	dsn := "file:" + strings.ReplaceAll(filepath.ToSlash(absSrc), "?", "%3F") +
		"?mode=ro&_pragma=busy_timeout(5000)"
	db, err := sql.Open(sqlite.DriverName, dsn)
	if err != nil {
		return err
	}
	defer func() { _ = db.Close() }()
	if _, err := db.ExecContext(ctx, "VACUUM INTO ?", absDst); err != nil {
		return err
	}
	return nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer func() { _ = in.Close() }()
	out, err := os.OpenFile(dst, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if _, err := io.Copy(out, in); err != nil {
		_ = out.Close()
		return err
	}
	return out.Close()
}

func listRecentSessions(ctx context.Context, db *sql.DB, opts cliOptions, w io.Writer) error {
	limit := opts.listLimit
	if limit <= 0 {
		limit = 20
	}
	rows, err := db.QueryContext(ctx, `
		SELECT
			e.session_id,
			COUNT(*) AS total_events,
			SUM(CASE WHEN CAST(e.actions AS TEXT) LIKE '%"compaction"%' THEN 1 ELSE 0 END) AS compactions,
			MAX(e.timestamp) AS last_ts
		FROM events e
		WHERE e.app_name = ? AND e.user_id = ?
		GROUP BY e.session_id
		ORDER BY last_ts DESC
		LIMIT ?
	`, opts.appName, opts.userID, limit)
	if err != nil {
		return fmt.Errorf("query sessions: %w", err)
	}
	defer func() { _ = rows.Close() }()

	type sessionRow struct {
		sid         string
		total       int
		compactions int
		lastTS      string
	}
	var sessions []sessionRow
	for rows.Next() {
		var r sessionRow
		if err := rows.Scan(&r.sid, &r.total, &r.compactions, &r.lastTS); err != nil {
			return err
		}
		sessions = append(sessions, r)
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if err := rows.Close(); err != nil {
		return err
	}

	tw := tabwriter.NewWriter(w, 0, 2, 2, ' ', 0)
	if _, err := fmt.Fprintln(tw, "SESSION_ID\tEVENTS\tCOMPACTIONS\tLAST_ACTIVITY\tFIRST_USER_MESSAGE"); err != nil {
		return err
	}
	for _, r := range sessions {
		preview := firstUserMessagePreview(ctx, db, opts.appName, opts.userID, r.sid)
		if _, err := fmt.Fprintf(tw, "%s\t%d\t%d\t%s\t%s\n", r.sid, r.total, r.compactions, r.lastTS, preview); err != nil {
			return err
		}
	}
	return tw.Flush()
}

func firstUserMessagePreview(ctx context.Context, db *sql.DB, appName, userID, sessionID string) string {
	rows, err := db.QueryContext(ctx, `
		SELECT content FROM events
		WHERE app_name = ? AND user_id = ? AND session_id = ? AND author = 'user' AND content IS NOT NULL AND content != ''
		ORDER BY timestamp ASC
		LIMIT 5
	`, appName, userID, sessionID)
	if err != nil {
		return ""
	}
	defer func() { _ = rows.Close() }()
	for rows.Next() {
		var raw string
		if err := rows.Scan(&raw); err != nil {
			continue
		}
		var content genai.Content
		if err := json.Unmarshal([]byte(raw), &content); err != nil {
			continue
		}
		text := strings.TrimSpace(extractContentText(&content))
		if text == "" {
			continue
		}
		text = strings.Join(strings.Fields(text), " ")
		runes := []rune(text)
		if len(runes) > 64 {
			return string(runes[:64]) + "…"
		}
		return text
	}
	return ""
}

func listSessionCompactions(ctx context.Context, sessions session.Service, opts cliOptions, w io.Writer) error {
	resp, err := sessions.Get(ctx, &session.GetRequest{
		AppName:   opts.appName,
		UserID:    opts.userID,
		SessionID: opts.sessionID,
	})
	if err != nil {
		return fmt.Errorf("load session %q: %w", opts.sessionID, err)
	}
	tw := tabwriter.NewWriter(w, 0, 2, 2, ' ', 0)
	if _, err := fmt.Fprintln(tw, "COMPACTION_INDEX\tEVENT_POS\tEVENT_ID\tTIMESTAMP\tCOVERED_END\tSUMMARY_CHARS"); err != nil {
		return err
	}
	pos := 0
	compIdx := 0
	for ev := range resp.Session.Events().All() {
		if ev != nil && ev.Actions.Compaction != nil {
			compIdx++
			summary := extractContentText(ev.Actions.Compaction.CompactedContent)
			if _, err := fmt.Fprintf(tw, "%d\t%d\t%s\t%s\t%s\t%d\n",
				compIdx,
				pos,
				ev.ID,
				ev.Timestamp.Format(time.RFC3339),
				ev.Actions.Compaction.EndTimestamp.Format(time.RFC3339),
				len([]rune(summary)),
			); err != nil {
				return err
			}
		}
		pos++
	}
	if compIdx == 0 {
		_, err := fmt.Fprintf(w, "Session %s has %d events and 0 compaction events.\n", opts.sessionID, pos)
		return err
	}
	return tw.Flush()
}

func resolvePromptTemplate(opts cliOptions) (string, string, error) {
	if strings.TrimSpace(opts.promptFile) != "" {
		raw, err := os.ReadFile(opts.promptFile)
		if err != nil {
			return "", "", fmt.Errorf("read --prompt-file %s: %w", opts.promptFile, err)
		}
		text := strings.TrimSpace(string(raw))
		if text == "" {
			return "", "", fmt.Errorf("--prompt-file %s is empty", opts.promptFile)
		}
		return text, "file:" + opts.promptFile, nil
	}
	if opts.subagent {
		return contextcompact.PromptTemplateForMode(opts.mode, true), "subagent", nil
	}
	return contextcompact.PromptTemplateForMode(opts.mode, false), "default", nil
}

func buildEventSlice(sess session.Session, beforeEventID string, compactionIndex int, sliceMode string, maxEvents int) (sliceOutcome, error) {
	if sess == nil || sess.Events() == nil {
		return sliceOutcome{}, fmt.Errorf("session has no events")
	}
	var prefix []*session.Event
	var outcome sliceOutcome
	compSeen := 0
	foundCutoff := beforeEventID == "" && compactionIndex == 0

	for ev := range sess.Events().All() {
		if ev == nil {
			continue
		}
		if beforeEventID != "" && ev.ID == beforeEventID {
			foundCutoff = true
			outcome.CutoffEventID = ev.ID
			if ev.Actions.Compaction != nil {
				outcome.BaselineText = extractContentText(ev.Actions.Compaction.CompactedContent)
			}
			break
		}
		if compactionIndex > 0 && ev.Actions.Compaction != nil {
			compSeen++
			if compSeen == compactionIndex {
				foundCutoff = true
				outcome.CutoffEventID = ev.ID
				outcome.BaselineText = extractContentText(ev.Actions.Compaction.CompactedContent)
				break
			}
		}
		prefix = append(prefix, ev)
	}
	if !foundCutoff {
		if beforeEventID != "" {
			return sliceOutcome{}, fmt.Errorf("event %q not found in session %q", beforeEventID, sess.ID())
		}
		return sliceOutcome{}, fmt.Errorf("compaction index %d not found (session %q has only %d compaction events)", compactionIndex, sess.ID(), compSeen)
	}

	var selected []*session.Event
	switch sliceMode {
	case "effective":
		selected = compactionbridge.EffectiveEvents(slicedSession{Session: sess, events: prefix})
	case "raw":
		for _, ev := range prefix {
			if ev.Actions.Compaction != nil {
				continue
			}
			selected = append(selected, ev)
		}
	default:
		return sliceOutcome{}, fmt.Errorf("unsupported slice mode %q", sliceMode)
	}

	if maxEvents > 0 && len(selected) > maxEvents {
		selected = selected[:maxEvents]
	}
	outcome.Events = selected
	return outcome, nil
}

type slicedSession struct {
	session.Session
	events []*session.Event
}

func (s slicedSession) Events() session.Events { return sliceEvents(s.events) }

type sliceEvents []*session.Event

func (e sliceEvents) All() iter.Seq[*session.Event] {
	return func(yield func(*session.Event) bool) {
		for _, ev := range e {
			if !yield(ev) {
				return
			}
		}
	}
}
func (e sliceEvents) Len() int                { return len(e) }
func (e sliceEvents) At(i int) *session.Event { return e[i] }

func buildModelConfigs(
	fileCfg localsettings.FileConfig,
	oauthMgr *openaioauth.Manager,
	mediaReader func(context.Context, string) ([]byte, string, error),
	filterCSV string,
) ([]harness.ModelConfig, error) {
	var all []harness.ModelConfig

	if fileCfg.OpenAI.AuthMode == localsettings.OpenAIAuthModeChatGPTOAuth && oauthMgr != nil {
		oaModel, oaThinking := fileCfg.OpenAI.OAuthSettings()
		all = append(all, harness.ModelConfig{
			ID:                    harness.ProviderOpenAI,
			Provider:              harness.ProviderOpenAI,
			Model:                 oaModel,
			OpenAIOAuth:           true,
			BaseURL:               openairesponses.DefaultBaseURL,
			APIKeyResolver:        oauthMgr.Token,
			OnAuthRejected:        oauthMgr.ForceRefresh,
			MaxOutputTokens:       positiveOrDefault32(fileCfg.OpenAI.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:        positiveOrDefault64(fileCfg.OpenAI.MaxInputTokens, openairesponses.DefaultMaxContextTokens),
			InputLimitOverride:    fileCfg.OpenAI.MaxInputTokens,
			TriggerRatio:          0.9,
			EnableLocalCompaction: true,
			Thinking:              tukemodel.ThinkingRequest{Level: oaThinking, PreserveItems: true, Summary: true},
			MediaReader:           mediaReader,
		})
	} else if key := strings.TrimSpace(fileCfg.OpenAI.APIKey); key != "" {
		all = append(all, harness.ModelConfig{
			ID:                    harness.ProviderOpenAI,
			Provider:              harness.ProviderOpenAI,
			Model:                 firstNonEmpty(fileCfg.OpenAI.Model, openairesponses.DefaultModel),
			APIKey:                key,
			BaseURL:               firstNonEmpty(fileCfg.OpenAI.BaseURL, openairesponses.DefaultBaseURL),
			MaxOutputTokens:       positiveOrDefault32(fileCfg.OpenAI.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:        positiveOrDefault64(fileCfg.OpenAI.MaxInputTokens, openairesponses.DefaultMaxContextTokens),
			InputLimitOverride:    fileCfg.OpenAI.MaxInputTokens,
			TriggerRatio:          0.9,
			EnableLocalCompaction: true,
			Thinking:              tukemodel.ThinkingRequest{Level: fileCfg.OpenAI.MainThinking(), PreserveItems: true, Summary: true},
			MediaReader:           mediaReader,
		})
	}

	gmCfg := fileCfg.Gemini
	if fileCfg.UseGoogleAIStudio {
		gmCfg = fileCfg.GoogleAIStudio
	}
	if key := strings.TrimSpace(gmCfg.APIKey); key != "" || (!fileCfg.UseGoogleAIStudio && strings.TrimSpace(gmCfg.Project) != "") {
		baseURL, project, location, creds := gmCfg.BaseURL, gmCfg.Project, gmCfg.Location, gmCfg.CredentialsFile
		if fileCfg.UseGoogleAIStudio {
			baseURL, project, location, creds = "", "", "", ""
		}
		all = append(all, harness.ModelConfig{
			ID:                    harness.ProviderGemini,
			Provider:              harness.ProviderGemini,
			Model:                 firstNonEmpty(gmCfg.Model, gemini.DefaultModel),
			APIKey:                key,
			BaseURL:               baseURL,
			GeminiAIStudio:        fileCfg.UseGoogleAIStudio,
			Project:               project,
			Location:              location,
			CredentialsFile:       creds,
			MaxOutputTokens:       positiveOrDefault32(gmCfg.MaxOutputTokens, gemini.DefaultMaxOutputTokens),
			MaxInputTokens:        positiveOrDefault64(gmCfg.MaxInputTokens, gemini.DefaultMaxContextTokens),
			InputLimitOverride:    gmCfg.MaxInputTokens,
			TriggerRatio:          0.9,
			EnableLocalCompaction: true,
			Thinking:              tukemodel.ThinkingRequest{Level: gmCfg.MainThinking(), PreserveItems: true, Summary: true},
			MediaReader:           mediaReader,
		})
	}

	if key := strings.TrimSpace(fileCfg.Grok.APIKey); key != "" {
		all = append(all, harness.ModelConfig{
			ID:                    harness.ProviderGrok,
			Provider:              harness.ProviderGrok,
			Model:                 firstNonEmpty(fileCfg.Grok.Model, grok.DefaultModel),
			APIKey:                key,
			BaseURL:               firstNonEmpty(fileCfg.Grok.BaseURL, grok.DefaultBaseURL),
			MaxOutputTokens:       positiveOrDefault32(fileCfg.Grok.MaxOutputTokens, grok.DefaultMaxOutputTokens),
			MaxInputTokens:        positiveOrDefault64(fileCfg.Grok.MaxInputTokens, grok.DefaultMaxContextTokens),
			InputLimitOverride:    fileCfg.Grok.MaxInputTokens,
			TriggerRatio:          0.9,
			EnableLocalCompaction: true,
			Thinking:              tukemodel.ThinkingRequest{Level: fileCfg.Grok.MainThinking(), PreserveItems: true, Summary: true},
			MediaReader:           mediaReader,
		})
	}

	if key := strings.TrimSpace(fileCfg.DeepSeek.APIKey); key != "" {
		all = append(all, harness.ModelConfig{
			ID:                    harness.ProviderDeepSeek,
			Provider:              harness.ProviderDeepSeek,
			Model:                 deepseek.DefaultModel,
			APIKey:                key,
			BaseURL:               firstNonEmpty(fileCfg.DeepSeek.BaseURL, deepseek.DefaultBaseURL),
			MaxOutputTokens:       positiveOrDefault32(fileCfg.DeepSeek.MaxOutputTokens, agentapp.DefaultMaxOutputTokens),
			MaxInputTokens:        positiveOrDefault64(fileCfg.DeepSeek.MaxInputTokens, deepseek.DefaultMaxContextTokens),
			InputLimitOverride:    fileCfg.DeepSeek.MaxInputTokens,
			TriggerRatio:          0.9,
			EnableLocalCompaction: true,
			Thinking:              tukemodel.ThinkingRequest{Level: fileCfg.DeepSeek.MainThinking(), PreserveItems: true},
			MediaReader:           mediaReader,
		})
	}

	if len(all) == 0 {
		return nil, fmt.Errorf("no configured models found in config.json")
	}
	if strings.TrimSpace(filterCSV) == "" {
		return all, nil
	}

	var want []string
	for _, raw := range strings.Split(filterCSV, ",") {
		if id := strings.ToLower(strings.TrimSpace(raw)); id != "" {
			want = append(want, id)
		}
	}
	var filtered []harness.ModelConfig
	for _, id := range want {
		idx := slices.IndexFunc(all, func(mc harness.ModelConfig) bool { return mc.ID == id })
		if idx < 0 {
			return nil, fmt.Errorf("requested model provider %q is not configured in config.json", id)
		}
		filtered = append(filtered, all[idx])
	}
	return filtered, nil
}

func extractContentText(c *genai.Content) string {
	if c == nil {
		return ""
	}
	var parts []string
	for _, p := range c.Parts {
		if p != nil && !p.Thought && p.Text != "" {
			parts = append(parts, p.Text)
		}
	}
	return strings.Join(parts, "\n")
}

func renderMarkdownReport(r evalReport) string {
	var b strings.Builder
	fmt.Fprintf(&b, "# Context Compaction Evaluation Report\n\n")
	fmt.Fprintf(&b, "- Generated: `%s`\n", r.GeneratedAt)
	fmt.Fprintf(&b, "- Session: `%s`\n", r.SessionID)
	if r.CutoffEventID != "" {
		fmt.Fprintf(&b, "- Cutoff Event: `%s`", r.CutoffEventID)
		if r.CompactionIndex > 0 {
			fmt.Fprintf(&b, " (compaction #%d)", r.CompactionIndex)
		}
		b.WriteByte('\n')
	}
	fmt.Fprintf(&b, "- Compaction mode: `%s`\n", r.Mode)
	fmt.Fprintf(&b, "- Slice: `%d` events (`slice_mode=%s`, `prompt=%s`)\n\n", r.InputEventCount, r.SliceMode, r.PromptKind)

	fmt.Fprintf(&b, "## Summary\n\n")
	fmt.Fprintf(&b, "| Provider | Model | Thinking | Latency | Prompt Tokens | Output Tokens | Thought Tokens | Cached Tokens | Chars | Status |\n")
	fmt.Fprintf(&b, "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n")
	if r.BaselineSummary != "" {
		fmt.Fprintf(&b, "| baseline | stored | - | - | - | - | - | - | %d | stored |\n", r.BaselineChars)
	}
	for _, item := range r.Results {
		status := "ok"
		if item.Error != "" {
			status = "error: " + strings.ReplaceAll(item.Error, "|", "\\|")
		}
		fmt.Fprintf(&b, "| `%s` | `%s` | `%s` | %.1fs | %d | %d | %d | %d | %d | %s |\n",
			item.ID, item.Model, item.Thinking, float64(item.DurationMs)/1000.0,
			item.PromptTokens, item.OutputTokens, item.ThoughtTokens, item.CachedTokens, item.SummaryChars, status)
	}
	b.WriteByte('\n')

	for _, item := range r.Results {
		fmt.Fprintf(&b, "## %s (`%s`)\n\n", item.ID, item.Model)
		if item.Error != "" {
			fmt.Fprintf(&b, "**Error:** `%s`\n\n", item.Error)
			continue
		}
		writeFencedMarkdown(&b, item.SummaryText)
		b.WriteByte('\n')
	}

	if r.BaselineSummary != "" {
		fmt.Fprintf(&b, "## Baseline (Stored Compaction)\n\n")
		writeFencedMarkdown(&b, r.BaselineSummary)
		b.WriteByte('\n')
	}

	return b.String()
}

func writeFencedMarkdown(b *strings.Builder, text string) {
	fence := "````"
	for strings.Contains(text, fence) {
		fence += "`"
	}
	fmt.Fprintf(b, "%smarkdown\n%s\n%s\n", fence, text, fence)
}

func firstNonEmpty(values ...string) string {
	for _, v := range values {
		if trimmed := strings.TrimSpace(v); trimmed != "" {
			return trimmed
		}
	}
	return ""
}

func positiveOrDefault32(v, fallback int32) int32 {
	if v > 0 {
		return v
	}
	return fallback
}

func positiveOrDefault64(v, fallback int64) int64 {
	if v > 0 {
		return v
	}
	return fallback
}
