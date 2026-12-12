package runtime

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/feishuselection"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/glebarez/sqlite"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/memory"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/database"
	"gorm.io/gorm"
	gormlogger "gorm.io/gorm/logger"
)

// EventsSessionIndexName indexes ADK's events table by session and timestamp order
// so session loads (Get), deletions (Delete), and Feishu non-empty session checks
// avoid full table scans under the single SQLite connection.
const EventsSessionIndexName = "idx_events_session_lookup_v1"

// Services groups the official ADK persistence services and local SQLite stores.
type Services struct {
	Sessions         session.Service
	Catalog          *sessioncatalog.Store
	FeishuSelections *feishuselection.Store
	Artifacts        artifact.Service
	Memory           memory.Service
	db               *sql.DB
}

// DB exposes the shared WAL-mode SQLite connection for local product stores.
func (s Services) DB() *sql.DB {
	return s.db
}

// Close releases the underlying SQLite handle.
func (s Services) Close() error {
	if s.db == nil {
		return nil
	}
	return s.db.Close()
}

// NewPersistentServices opens the unified local SQLite database and migrates
// all ADK and Tuka product tables idempotently.
func NewPersistentServices(ctx context.Context, databasePath string) (Services, error) {
	if strings.TrimSpace(databasePath) == "" {
		return Services{}, fmt.Errorf("database path is required")
	}
	absolute, err := filepath.Abs(databasePath)
	if err != nil {
		return Services{}, fmt.Errorf("resolve database path: %w", err)
	}
	dsn := "file:" + strings.ReplaceAll(filepath.ToSlash(absolute), "?", "%3F") +
		"?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)&_pragma=foreign_keys(1)"
	rawDB, err := sql.Open(sqlite.DriverName, dsn)
	if err != nil {
		return Services{}, fmt.Errorf("open ADK session database: %w", err)
	}
	// Single connection eliminates SQLITE_BUSY across concurrent desktop, Feishu, and scheduler writers.
	rawDB.SetMaxOpenConns(1)
	rawDB.SetMaxIdleConns(1)

	service, err := database.NewSessionService(
		sqlite.Dialector{Conn: rawDB},
		&gorm.Config{Logger: gormlogger.Discard},
	)
	if err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("create ADK session service: %w", err)
	}
	if err := database.AutoMigrate(service); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate ADK session service: %w", err)
	}
	if _, err := rawDB.ExecContext(ctx, `CREATE INDEX IF NOT EXISTS `+EventsSessionIndexName+`
		ON events (app_name, user_id, session_id, timestamp DESC, id DESC)`); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("create events session lookup index: %w", err)
	}
	if err := sessioncatalog.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate session catalog: %w", err)
	}
	if err := feishuselection.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate Feishu session selections: %w", err)
	}
	if err := feishubind.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate Feishu bindings: %w", err)
	}
	if err := scheduletask.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate scheduled tasks: %w", err)
	}
	if err := localmedia.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate local media: %w", err)
	}
	if err := localsettings.Migrate(ctx, rawDB); err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("migrate local settings: %w", err)
	}
	catalog, err := sessioncatalog.New(rawDB)
	if err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("create session catalog: %w", err)
	}
	feishuSelections, err := feishuselection.New(rawDB)
	if err != nil {
		_ = rawDB.Close()
		return Services{}, fmt.Errorf("create Feishu session selections: %w", err)
	}
	return Services{
		Sessions:         &serializedSessionService{next: service, db: rawDB},
		Catalog:          catalog,
		FeishuSelections: feishuSelections,
		Artifacts:        artifact.InMemoryService(),
		Memory:           memory.InMemoryService(),
		db:               rawDB,
	}, nil
}

type serializedSessionService struct {
	next      session.Service
	db        *sql.DB
	runs      map[string]*sessionRun
	rollbacks map[string]bool
	bgCommits map[string]*bgCommit
	mu        sync.RWMutex
}

// SessionGetTimingKey carries optional diagnostics for a single Sessions.Get call.
type SessionGetTimingKey struct{}

type SessionGetTiming struct {
	LockWait   time.Duration
	PoolBefore sql.DBStats
	PoolAfter  sql.DBStats
}

func (s *serializedSessionService) Create(ctx context.Context, request *session.CreateRequest) (*session.CreateResponse, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.next.Create(ctx, request)
}

func (s *serializedSessionService) Get(ctx context.Context, request *session.GetRequest) (*session.GetResponse, error) {
	timing, _ := ctx.Value(SessionGetTimingKey{}).(*SessionGetTiming)
	var lockStarted time.Time
	if timing != nil {
		lockStarted = time.Now()
	}
	s.mu.RLock()
	defer s.mu.RUnlock()
	if timing != nil {
		timing.LockWait = time.Since(lockStarted)
		timing.PoolBefore = s.db.Stats()
	}
	response, err := s.next.Get(ctx, request)
	if p, _ := ctx.Value(pendingInputKey{}).(*PendingInput); err == nil && p != nil && p.current == nil && request.SessionID == p.id {
		p.current = &previewSession{response.Session, p}
		response.Session = p.current
	}
	if timing != nil {
		timing.PoolAfter = s.db.Stats()
	}
	return response, err
}

func (s *serializedSessionService) List(ctx context.Context, request *session.ListRequest) (*session.ListResponse, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.next.List(ctx, request)
}

func (s *serializedSessionService) Delete(ctx context.Context, request *session.DeleteRequest) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.next.Delete(ctx, request)
}

func (s *serializedSessionService) AppendEvent(ctx context.Context, current session.Session, event *session.Event) error {
	// When a turn is interrupted by mid-run user steering, ADK still needs to
	// persist the interrupted tool's FunctionResponse (or in-flight user event)
	// before the next steering turn starts. Detach cancellation for a bounded
	// write window so SQLite does not reject the cleanup write with context.Canceled.
	if errors.Is(context.Cause(ctx), hitl.ErrSteerInterrupted) {
		persistCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		ctx = persistCtx
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if preview, ok := current.(*previewSession); ok {
		if !preview.p.accepted && event.Author == "user" && !event.Partial && preview.p.event == nil {
			preview.p.event = event
			return nil
		}
		current = preview.Session
	}
	trackSessionActivity(current, event)
	return s.next.AppendEvent(ctx, current, event)
}

func trackSessionActivity(current session.Session, event *session.Event) {
	if current == nil || event == nil || event.Partial {
		return
	}
	if event.Actions.StateDelta == nil {
		event.Actions.StateDelta = make(map[string]any)
	}
	if strings.HasPrefix(event.InvocationID, "metadata-") || event.Actions.Compaction != nil {
		if _, err := current.State().Get(sessioncatalog.ActivityTimeStateKey); err != nil {
			event.Actions.StateDelta[sessioncatalog.ActivityTimeStateKey] = current.LastUpdateTime().UnixMilli()
		}
		return
	}
	event.Actions.StateDelta[sessioncatalog.ActivityTimeStateKey] = event.Timestamp.UnixMilli()
}
