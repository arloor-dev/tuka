package runtime

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/sessionrun"

	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/feishuselection"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localdb"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/memory"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/database"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	gormlogger "gorm.io/gorm/logger"
)

// EventsSessionIndexName indexes ADK's events table by session and timestamp order
// so session loads (Get), deletions (Delete), and Feishu non-empty session checks
// avoid full table scans.
const EventsSessionIndexName = "idx_events_app_user_session_ts_id"

// Services groups the official ADK persistence services and local SQLite stores.
type Services struct {
	Sessions         session.Service
	Catalog          *sessioncatalog.Store
	FeishuSelections *feishuselection.Store
	WeixinState      *weixinstate.Store
	Artifacts        artifact.Service
	Memory           memory.Service
	db, readDB       *sql.DB
}

// DB exposes the shared WAL-mode SQLite connection for local product stores.
func (s Services) DB() *sql.DB {
	return s.db
}

// ReadDB exposes the query-only pool for product stores, not migrations or claims.
func (s Services) ReadDB() *sql.DB { return s.readDB }

// Close is called after stopping callers. Close readers before the WAL writer.
func (s Services) Close() error {
	if s.db == nil {
		return nil
	}
	if s.readDB != nil && s.readDB != s.db {
		return errors.Join(s.readDB.Close(), s.db.Close())
	}
	return s.db.Close()
}

// NewPersistentServices opens the unified local SQLite database and migrates
// all ADK and Tuka product tables idempotently.
func NewPersistentServices(ctx context.Context, databasePath string) (Services, error) {
	return newPersistentServices(ctx, databasePath, true)
}

func newPersistentServices(ctx context.Context, databasePath string, separateReaders bool) (Services, error) {
	if strings.TrimSpace(databasePath) == "" {
		return Services{}, fmt.Errorf("database path is required")
	}
	return OpenPersistentServices(ctx, databasePath, nil, separateReaders)
}

func OpenPersistentServices(ctx context.Context, databasePath string, key []byte, separateReaders bool) (Services, error) {
	rawDB, err := localdb.Open(ctx, localdb.Options{Path: databasePath, Key: key, WAL: true})
	if err != nil {
		return Services{}, fmt.Errorf("open ADK session database: %w", err)
	}
	// Single connection eliminates SQLITE_BUSY across concurrent desktop, Feishu, and scheduler writers.
	rawDB.SetMaxOpenConns(1)
	rawDB.SetMaxIdleConns(1)
	handles := Services{db: rawDB, readDB: rawDB}
	initialized := false
	defer func() {
		if !initialized {
			_ = handles.Close()
		}
	}()

	service, err := database.NewSessionService(
		sqlite.Dialector{Conn: rawDB},
		&gorm.Config{Logger: gormlogger.Discard},
	)
	if err != nil {
		return Services{}, fmt.Errorf("create ADK session service: %w", err)
	}
	if err := database.AutoMigrate(service); err != nil {
		return Services{}, fmt.Errorf("migrate ADK session service: %w", err)
	}
	if err := sessionrun.Migrate(ctx, rawDB); err != nil {
		return Services{}, err
	}
	if err := sessionrun.BindEvents(ctx, rawDB); err != nil {
		return Services{}, err
	}
	if err := asynctask.Migrate(ctx, rawDB); err != nil {
		return Services{}, err
	}
	if err := hitl.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate durable questions: %w", err)
	}
	if err := retireLegacyEventsIndex(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("check legacy event index: %w", err)
	}
	if err := sessioncatalog.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate session catalog: %w", err)
	}
	if err := feishuselection.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate Feishu session selections: %w", err)
	}
	if err := feishubind.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate Feishu bindings: %w", err)
	}
	if err := scheduletask.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate scheduled tasks: %w", err)
	}
	if err := localmedia.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate local media: %w", err)
	}
	if err := localsettings.Migrate(ctx, rawDB); err != nil {
		return Services{}, fmt.Errorf("migrate local settings: %w", err)
	}
	weixinState, err := weixinstate.NewStore(ctx, rawDB)
	if err != nil {
		return Services{}, fmt.Errorf("migrate weixin state: %w", err)
	}
	feishuSelections, err := feishuselection.New(rawDB)
	if err != nil {
		return Services{}, fmt.Errorf("create Feishu session selections: %w", err)
	}
	readDB := rawDB
	if separateReaders {
		var mode string
		if err := rawDB.QueryRowContext(ctx, "PRAGMA journal_mode").Scan(&mode); err != nil || mode != "wal" {
			return Services{}, fmt.Errorf("SQLite WAL unavailable (mode=%q): %v", mode, err)
		}
		readDB, err = localdb.Open(ctx, localdb.Options{Path: databasePath, Key: key, ReadOnly: true})
		if err != nil {
			return Services{}, fmt.Errorf("open SQLite reader: %w", err)
		}
		readDB.SetMaxOpenConns(4)
		readDB.SetMaxIdleConns(2)
	}
	handles.readDB = readDB
	if err := readDB.PingContext(ctx); err != nil {
		return Services{}, fmt.Errorf("ping SQLite reader: %w", err)
	}
	reader, err := gorm.Open(sqlite.Dialector{Conn: readDB}, &gorm.Config{Logger: gormlogger.Discard})
	if err != nil {
		return Services{}, fmt.Errorf("initialize SQLite reader: %w", err)
	}
	catalog, err := sessioncatalog.NewWithReader(rawDB, readDB)
	if err != nil {
		return Services{}, fmt.Errorf("create session catalog: %w", err)
	}
	handles.Sessions = &serializedSessionService{next: service, db: rawDB, reader: reader, readDB: readDB}
	handles.Catalog = catalog
	handles.FeishuSelections = feishuSelections
	handles.WeixinState = weixinState
	handles.Artifacts = artifact.InMemoryService()
	handles.Memory = memory.InMemoryService()
	initialized = true
	return handles, nil
}

type serializedSessionService struct {
	next       session.Service
	db         *sql.DB
	runs       map[string]*sessionRun
	rollbacks  map[string]bool
	bgCommits  map[string]*bgCommit
	forks      map[string]*forkReservation
	reader     *gorm.DB
	readDB     *sql.DB
	registryMu sync.RWMutex
	restarting bool
	writeMu    sync.Mutex
}

// SessionGetTimingKey carries optional diagnostics for a single Sessions.Get call.
type SessionGetTimingKey struct{}

type SessionGetTiming struct {
	Pool       string
	LockWait   time.Duration
	PoolBefore sql.DBStats
	PoolAfter  sql.DBStats
}

func (s *serializedSessionService) Create(ctx context.Context, request *session.CreateRequest) (*session.CreateResponse, error) {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	return s.next.Create(ctx, request)
}

func (s *serializedSessionService) Get(ctx context.Context, request *session.GetRequest) (*session.GetResponse, error) {
	timing, _ := ctx.Value(SessionGetTimingKey{}).(*SessionGetTiming)
	pool := "reader"
	if s.db == s.readDB {
		pool = "shared"
	}
	if timing != nil {
		timing.Pool = pool
		timing.PoolBefore = s.readDB.Stats()
	}
	started := time.Now()
	var response *session.GetResponse
	err := s.readSnapshot(ctx, func(svc session.Service) error {
		var err error
		response, err = svc.Get(ctx, request)
		return err
	})
	if timing != nil {
		timing.PoolAfter = s.readDB.Stats()
	}
	if elapsed := time.Since(started); elapsed >= 500*time.Millisecond && request != nil {
		count := 0
		if response != nil && response.Session != nil {
			count = response.Session.Events().Len()
		}
		source := sessioncatalog.ReadSource(ctx)
		slog.WarnContext(ctx, "slow_session_get", "source", source, "pool", pool, "recent", request.NumRecentEvents, "after", !request.After.IsZero(), "events", count, "elapsed_ms", elapsed.Milliseconds(), "failed", err != nil)
	}
	if err != nil {
		return nil, err
	}
	if p, _ := ctx.Value(pendingInputKey{}).(*PendingInput); p != nil && request.SessionID == p.id && !request.ExcludeEvents && request.NumRecentEvents == 0 && request.After.IsZero() && p.current == nil {
		p.current = &previewSession{response.Session, p}
		response.Session = p.current
	}
	return response, nil
}

// ADK reads session, events and shared state separately. Even the single-pool
// fallback needs one snapshot; no transaction escapes to a model or tool call.
func (s *serializedSessionService) readSnapshot(ctx context.Context, read func(session.Service) error) error {
	return s.reader.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		service, err := database.NewSessionServiceFromDB(tx)
		if err != nil {
			return err
		}
		return read(service)
	})
}

func (s *serializedSessionService) List(ctx context.Context, request *session.ListRequest) (*session.ListResponse, error) {
	var response *session.ListResponse
	err := s.readSnapshot(ctx, func(svc session.Service) error {
		var err error
		response, err = svc.List(ctx, request)
		return err
	})
	if err != nil {
		return nil, err
	}
	return response, nil
}

func (s *serializedSessionService) Delete(ctx context.Context, request *session.DeleteRequest) error {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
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
	started := time.Now()
	defer func() {
		if elapsed := time.Since(started); elapsed >= 500*time.Millisecond {
			slog.WarnContext(ctx, "slow_session_append", "pool", "writer", "elapsed_ms", elapsed.Milliseconds())
		}
	}()
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	if preview, ok := current.(*previewSession); ok {
		if !preview.p.accepted && event.Author == "user" && !event.Partial && preview.p.event == nil {
			preview.p.event = event
			return nil
		}
		current = preview.Session
	}
	if event != nil && event.Actions.Compaction != nil {
		if expected := compactionbridge.ExpectedEventIDs(ctx); expected != nil {
			if err := s.checkSummaryWindow(ctx, current, expected); err != nil {
				return err
			}
		}
	}
	if event != nil && !asynctask.Internal(event) && !hitl.IsControlInput(event.Content) {
		sessionrun.Mark(ctx, current, event)
	}
	trackSessionActivity(current, event)
	if err := s.next.AppendEvent(ctx, current, event); err != nil {
		return err
	}
	asynctask.Stored(ctx, current, event)
	return nil
}

// Called under writeMu, with no model call or user hook under the lock.
// Read just the indexed IDs, never rehydrate the media and model payloads.
func (s *serializedSessionService) checkSummaryWindow(ctx context.Context, current session.Session, expected map[string]struct{}) error {
	rows, err := s.db.QueryContext(ctx, `SELECT id FROM events WHERE app_name=? AND user_id=? AND session_id=?`, current.AppName(), current.UserID(), current.ID())
	if err != nil {
		return err
	}
	defer rows.Close()
	n := 0
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return err
		}
		if _, ok := expected[id]; !ok {
			return compactionbridge.ErrWindowChanged
		}
		n++
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if n != len(expected) {
		return compactionbridge.ErrWindowChanged
	}
	return nil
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

// Only remove the exact lookup index superseded by ADK. A custom collation,
// expression, partial or unique index can change query or write semantics.
func retireLegacyEventsIndex(ctx context.Context, db *sql.DB) error {
	const legacy = "idx_events_session_lookup_v1"
	const keys = "app_name:0:BINARY,user_id:0:BINARY,session_id:0:BINARY,timestamp:1:BINARY,id:1:BINARY"
	rows, err := db.QueryContext(ctx, `SELECT i.name,i.[unique],i.partial,
 (SELECT group_concat(coalesce(x.name,'?')||':'||x.[desc]||':'||x.coll,',' ORDER BY x.seqno)
 FROM pragma_index_xinfo(i.name) x WHERE x.[key]=1)
 FROM pragma_index_list('events') i WHERE i.name IN (?,?)`, legacy, EventsSessionIndexName)
	if err != nil {
		return err
	}
	defer rows.Close()
	found, matched := false, 0
	for rows.Next() {
		var name, columns string
		var unique, partial bool
		if err := rows.Scan(&name, &unique, &partial, &columns); err != nil {
			return err
		}
		found = found || name == legacy
		if !unique && !partial && columns == keys {
			matched++
		}
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if !found {
		return nil
	}
	if matched != 2 {
		slog.Warn("preserving non-equivalent events index", "name", legacy)
		return nil
	}
	_, err = db.ExecContext(ctx, "DROP INDEX IF EXISTS "+legacy)
	return err
}
