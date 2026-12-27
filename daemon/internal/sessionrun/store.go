// Package sessionrun owns durable foreground turns. All decisions are made on
// the single SQLite writer; never call a runner or an external service in a tx.
package sessionrun

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/google/uuid"
)

type Key struct{ App, User, Session string }
type Controller struct {
	DB, Reader *sql.DB
	Boot       string
	Wake       chan struct{}
	Changes    chan Key
	Handles    sync.Map
	Frozen     atomic.Bool
}

func New(db, reader *sql.DB, boot string) *Controller {
	if reader == nil {
		reader = db
	}
	return &Controller{DB: db, Reader: reader, Boot: boot, Wake: make(chan struct{}, 1), Changes: make(chan Key, 128)}
}
func (c *Controller) Notify() {
	select {
	case c.Wake <- struct{}{}:
	default:
	}
}

type Command struct {
	EditID    string `json:"editId,omitempty"`
	ID        string `json:"operationId"`
	Issued    int64  `json:"issuedAt"`
	Epoch     int64  `json:"historyEpoch"`
	Revision  int64  `json:"expectedRevision"`
	Action    string `json:"action"`
	Item      string `json:"itemId"`
	Version   int64  `json:"itemVersion"`
	Question  string `json:"targetQuestionId"`
	Target    string `json:"targetRunId"`
	Operation string `json:"targetOperationId"`
	Message   string `json:"message"`
	Namespace string `json:"-"`
	Authority string `json:"-"`
}
type Submission struct {
	Command
	Payload    json.RawMessage
	Origin     string
	New        bool
	MediaBytes int64 `json:"-"`
}
type Receipt struct {
	ID       string `json:"operationId"`
	Session  string `json:"sessionId"`
	Item     string `json:"itemId,omitempty"`
	Run      string `json:"runId,omitempty"`
	State    string `json:"state"`
	Revision int64  `json:"revision"`
}
type Item struct {
	Allowed       []string        `json:"allowedActions,omitempty"`
	QueuedAt      int64           `json:"-"`
	PreviousModel string          `json:"previousModel,omitempty"`
	ID            string          `json:"itemId"`
	Version       int64           `json:"itemVersion"`
	Position      int64           `json:"position"`
	State         string          `json:"state"`
	Origin        string          `json:"origin"`
	Payload       json.RawMessage `json:"input,omitempty"`
	Error         string          `json:"errorCode,omitempty"`
	Authority     string          `json:"-"`
	New           bool            `json:"-"`
	Event         string          `json:"-"`
}
type Attempt struct {
	ClaimedAt     time.Time `json:"-"`
	PreviousModel string    `json:"-"`
	Key           `json:"-"`
	ID            string `json:"runId"`
	Epoch         int64  `json:"historyEpoch"`
	Kind          string `json:"kind"`
	Phase         string `json:"phase"`
	Item          Item   `json:"-"`
	Event         string `json:"committedEventId,omitempty"`
	CanStop       bool   `json:"canStop"`
	CanSteer      bool   `json:"canSteer"`
}
type RunError struct {
	Run  string `json:"runId"`
	Code string `json:"code"`
}

type Snapshot struct {
	LastError  *RunError `json:"lastRunError,omitempty"`
	LastFinish int64     `json:"lastFinishAt,omitempty"`
	Allowed    []string  `json:"allowedActions,omitempty"`
	Session    string    `json:"sessionId"`
	Parent     string    `json:"parentSessionId,omitempty"`
	Boot       string    `json:"bootId"`
	Instance   string    `json:"instanceId"`
	Revision   int64     `json:"revision"`
	Epoch      int64     `json:"historyEpoch"`
	Gate       string    `json:"gate"`
	Pause      string    `json:"pauseReason,omitempty"`
	Active     *Attempt  `json:"active"`
	Queue      []Item    `json:"queue"`
	Question   string    `json:"questionId,omitempty"`
	Priority   string    `json:"-"`
}
type Conflict string

func (e Conflict) Error() string { return string(e) }

const Stale = Conflict("stale_run")
const pending = `state IN ('queued','editing','blocked','needs_review','converting')`

func Migrate(ctx context.Context, db *sql.DB) error {
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	_, err = tx.Exec(`
CREATE TABLE IF NOT EXISTS tuka_run_sessions(app TEXT,user TEXT,sid TEXT,revision INTEGER DEFAULT 0,epoch INTEGER DEFAULT 0,position INTEGER DEFAULT 0,gate TEXT DEFAULT 'ready',pause TEXT DEFAULT '',active TEXT DEFAULT '',priority TEXT DEFAULT '',eligible INTEGER DEFAULT 0,served INTEGER DEFAULT 0,updated INTEGER DEFAULT 0,PRIMARY KEY(app,user,sid));
CREATE TABLE IF NOT EXISTS tuka_run_operations(app TEXT,user TEXT,namespace TEXT,op TEXT,digest TEXT,sid TEXT,item TEXT,run TEXT,result TEXT,issued INTEGER,PRIMARY KEY(app,user,namespace,op));
CREATE TABLE IF NOT EXISTS tuka_run_items(app TEXT,user TEXT,sid TEXT,item TEXT PRIMARY KEY,position INTEGER,version INTEGER DEFAULT 1,state TEXT,payload BLOB,origin TEXT,authority TEXT,is_new INTEGER,media_bytes INTEGER,event TEXT DEFAULT '',error TEXT DEFAULT '',editor TEXT DEFAULT '',expiry INTEGER DEFAULT 0,UNIQUE(app,user,sid,position));
CREATE INDEX IF NOT EXISTS tuka_run_pending ON tuka_run_items(app,user,sid,position) WHERE ` + pending + `;
CREATE INDEX IF NOT EXISTS tuka_run_op_item ON tuka_run_operations(item);
CREATE INDEX IF NOT EXISTS tuka_run_ready ON tuka_run_sessions(updated,sid) WHERE active='' AND gate='ready';
CREATE TABLE IF NOT EXISTS tuka_run_attempts(app TEXT,user TEXT,sid TEXT,run TEXT PRIMARY KEY,item TEXT,epoch INTEGER,kind TEXT,phase TEXT,boot TEXT,started INTEGER,finished INTEGER,outcome TEXT,error TEXT,event TEXT DEFAULT '');
CREATE UNIQUE INDEX IF NOT EXISTS tuka_run_owner ON tuka_run_attempts(app,user,sid) WHERE phase!='terminal';
CREATE INDEX IF NOT EXISTS tuka_run_latest ON tuka_run_attempts(app,user,sid,epoch) WHERE phase='terminal';
CREATE TABLE IF NOT EXISTS tuka_run_deliveries(app TEXT,user TEXT,run TEXT,destination TEXT,part INTEGER,state TEXT,receipt TEXT,updated INTEGER,PRIMARY KEY(app,user,run,destination,part));`)
	if err != nil {
		return err
	}
	for _, col := range []struct{ table, name, definition string }{
		{"tuka_run_items", "previous_model", "TEXT NOT NULL DEFAULT ''"},
		{"tuka_run_items", "queued_at", "INTEGER DEFAULT 0"},
		{"tuka_run_attempts", "committed_at", "INTEGER DEFAULT 0"},
		{"tuka_run_sessions", "last_finish", "INTEGER DEFAULT 0"},
		{"tuka_run_sessions", "eligible", "INTEGER DEFAULT 0"},
		{"tuka_run_sessions", "served", "INTEGER DEFAULT 0"},
	} {
		var present bool
		if err = tx.QueryRow(`SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)`, col.table, col.name).Scan(&present); err != nil {
			return err
		}
		if !present {
			if _, err = tx.Exec(`ALTER TABLE ` + col.table + ` ADD COLUMN ` + col.name + ` ` + col.definition); err != nil {
				return err
			}
		}
	}
	if _, err = tx.Exec(`CREATE INDEX IF NOT EXISTS tuka_run_served ON tuka_run_sessions(served);
 CREATE INDEX IF NOT EXISTS tuka_run_expiry ON tuka_run_items(expiry) WHERE state='editing';
 CREATE INDEX IF NOT EXISTS tuka_run_op_age ON tuka_run_operations(namespace,issued);
 CREATE INDEX IF NOT EXISTS tuka_run_attempt_item ON tuka_run_attempts(item);`); err != nil {
		return err
	}
	return tx.Commit()
}
func (c *Controller) Snapshot(ctx context.Context, k Key) (Snapshot, error) {
	tx, e := c.Reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if e != nil {
		return Snapshot{}, e
	}
	defer tx.Rollback()
	s, err := c.read(tx, k)
	if err != nil || s.Active != nil || s.Revision == 0 || s.Gate == "deleted" {
		return s, err
	}
	// Select the latest attempt first, not the latest *failure*. A later
	// success or a new history epoch must clear the old error even after a
	// disconnect. Row order also distinguishes attempts in the same ms.
	var last RunError
	var outcome string
	var unknown bool
	err = tx.QueryRow(`SELECT run,coalesce(outcome,''),coalesce(error,''),
		EXISTS(SELECT 1 FROM tuka_run_deliveries d WHERE d.app=a.app AND d.user=a.user AND d.run=a.run AND d.state='delivery_unknown')
		FROM tuka_run_attempts a WHERE app=? AND user=? AND sid=? AND epoch=? AND phase='terminal'
		ORDER BY a.rowid DESC LIMIT 1`, k.App, k.User, k.Session, s.Epoch).Scan(&last.Run, &outcome, &last.Code, &unknown)
	if errors.Is(err, sql.ErrNoRows) {
		return s, nil
	}
	if err != nil {
		return Snapshot{}, err
	}
	switch {
	case unknown:
		last.Code = "delivery_unknown"
		s.LastError = &last
	case outcome == "error" || outcome == "needs_review" || outcome == "interrupted":
		if last.Code == "" {
			last.Code = outcome
		}
		s.LastError = &last
	}
	return s, nil
}

const columns = `item,version,position,state,origin,payload,error,authority,is_new,event,previous_model,queued_at`

func scanItem(row interface{ Scan(...any) error }) (i Item, e error) {
	var data []byte
	e = row.Scan(&i.ID, &i.Version, &i.Position, &i.State, &i.Origin, &data, &i.Error, &i.Authority, &i.New, &i.Event, &i.PreviousModel, &i.QueuedAt)
	i.Payload = data
	return
}
func (c *Controller) read(tx *sql.Tx, k Key) (Snapshot, error) {
	s := Snapshot{Session: k.Session, Boot: c.Boot, Gate: "ready", Queue: []Item{}}
	var id string
	err := tx.QueryRow(`SELECT revision,epoch,gate,pause,active,priority,last_finish FROM tuka_run_sessions WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session).Scan(&s.Revision, &s.Epoch, &s.Gate, &s.Pause, &id, &s.Priority, &s.LastFinish)
	if errors.Is(err, sql.ErrNoRows) {
		return s, nil
	}
	if err != nil {
		return s, err
	}
	if id != "" {
		a := &Attempt{Key: k, ID: id, Epoch: s.Epoch}
		err = tx.QueryRow(`SELECT kind,phase,item,event,coalesce((SELECT origin FROM tuka_run_items i WHERE i.item=a.item),'client'),coalesce((SELECT authority FROM tuka_run_items i WHERE i.item=a.item),'') FROM tuka_run_attempts a WHERE run=?`, id).Scan(&a.Kind, &a.Phase, &a.Item.ID, &a.Event, &a.Item.Origin, &a.Item.Authority)
		if err != nil {
			return s, err
		}
		a.CanStop = a.Phase != "stopping"
		a.CanSteer = (a.Kind == "message" || a.Kind == "legacy" || a.Kind == "resume") && a.Item.Origin == "client" && a.Phase == "running"
		s.Active = a
	}
	rows, e := tx.Query(`SELECT `+columns+` FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND `+pending+` ORDER BY position`, k.App, k.User, k.Session)
	if e != nil {
		return s, e
	}
	defer rows.Close()
	for rows.Next() {
		i, e := scanItem(rows)
		if e != nil {
			return s, e
		}
		s.Queue = append(s.Queue, i)
	}
	return s, rows.Err()
}
func touch(tx *sql.Tx, k Key) error {
	_, err := tx.Exec(`UPDATE tuka_run_sessions SET revision=revision+1,updated=?,pause=CASE WHEN EXISTS(SELECT 1 FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND `+pending+`) THEN pause ELSE '' END WHERE app=? AND user=? AND sid=?`, time.Now().UnixMilli(), k.App, k.User, k.Session, k.App, k.User, k.Session)
	return err
}
func receipt(tx *sql.Tx, k Key, ns, id string) (r Receipt, d string, e error) {
	r.ID = id
	e = tx.QueryRow(`SELECT o.digest,o.sid,o.item,o.run,CASE WHEN o.result='accepted' THEN coalesce(i.state,o.result) ELSE o.result END,coalesce(s.revision,0) FROM tuka_run_operations o LEFT JOIN tuka_run_items i ON i.item=o.item LEFT JOIN tuka_run_sessions s ON s.app=o.app AND s.user=o.user AND s.sid=o.sid WHERE o.app=? AND o.user=? AND o.namespace=? AND o.op=?`, k.App, k.User, ns, id).Scan(&d, &r.Session, &r.Item, &r.Run, &r.State, &r.Revision)
	return
}
func (c *Controller) Lookup(ctx context.Context, k Key, ns, id string) (Receipt, error) {
	tx, e := c.Reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if e != nil {
		return Receipt{}, e
	}
	defer tx.Rollback()
	r, _, e := receipt(tx, k, ns, id)
	return r, e
}
func record(tx *sql.Tx, k Key, cmd Command, d string, r Receipt) error {
	_, e := tx.Exec(`INSERT INTO tuka_run_operations VALUES(?,?,?,?,?,?,?,?,?,?)`, k.App, k.User, cmd.Namespace, cmd.ID, d, r.Session, r.Item, r.Run, r.State, cmd.Issued)
	return e
}
func (c *Controller) Submit(ctx context.Context, k Key, in Submission) (Receipt, error) {
	in.Action = "submit"
	start := time.Now()
	r, err := c.apply(ctx, k, in)
	if err == nil {
		duration(ctx, "submit_to_durable", time.Since(start))
	}
	return r, err
}
func (c *Controller) Act(ctx context.Context, k Key, cmd Command) (Receipt, error) {
	if cmd.Action == "submit" {
		return Receipt{}, Conflict("invalid_argument")
	}
	return c.apply(ctx, k, Submission{Command: cmd})
}
func (c *Controller) apply(ctx context.Context, k Key, in Submission) (Receipt, error) {
	start := time.Now()
	tx, e := c.DB.BeginTx(ctx, nil)
	wait := time.Since(start)
	defer func() { duration(ctx, "writer_wait", wait) }()
	if e != nil {
		return Receipt{}, e
	}
	defer tx.Rollback()
	r, e := c.applyTx(tx, k, in)
	if e != nil {
		return Receipt{}, e
	}
	if e = tx.Commit(); e != nil {
		return Receipt{}, e
	}
	if r.State == "stopping" {
		c.Interrupt(r.Run)
	}
	c.Notify()
	return r, nil
}

func (c *Controller) Interrupt(id string) {
	if stop, ok := c.Handles.Load(id); ok {
		stop.(context.CancelFunc)()
	}
}

// EnqueueScheduleTx binds the occurrence and its first session in the same
// transaction that advances next_run_at. The caller wakes us after commit.
func (c *Controller) EnqueueScheduleTx(tx *sql.Tx, k Key, id string, payload []byte) (Receipt, error) {
	return c.applyTx(tx, k, Submission{Command: Command{Action: "submit", Namespace: "schedule", ID: id, Issued: time.Now().UnixMilli(), Authority: "schedule"}, Origin: "schedule", New: true, Payload: payload})
}

// Replay checks an authorized client command before revisiting mutable media
// or history. applyTx repeats this check under the writer to close the race.
func (c *Controller) Replay(ctx context.Context, k Key, in Submission) (Receipt, error) {
	tx, e := c.Reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if e != nil {
		return Receipt{}, e
	}
	defer tx.Rollback()
	in.Action = "submit"
	r, _, e := checkOperation(tx, k, in)
	if e == nil {
		count(ctx, "dedup_hit", 1)
	}
	return r, e
}
func checkOperation(tx *sql.Tx, k Key, in Submission) (Receipt, string, error) {
	var zero Receipt
	age := time.Since(time.UnixMilli(in.Issued))
	if in.ID == "" || len(in.ID) > 128 || age > 7*24*time.Hour || age < -5*time.Minute || in.Namespace == "" || k.User == "" {
		return zero, "", Conflict("invalid_argument")
	}
	raw, e := json.Marshal(in)
	if e != nil {
		return zero, "", e
	}
	d := fmt.Sprintf("%x", sha256.Sum256(append([]byte(k.Session+"\x00"), raw...)))

	r, old, e := receipt(tx, k, in.Namespace, in.ID)
	if e == nil {
		if old != d && !(old == "cancelled" && in.Action == "submit") {
			return zero, "", Conflict("idempotency_conflict")
		}
		return r, d, nil
	}
	return zero, d, e
}
func (c *Controller) applyTx(tx *sql.Tx, k Key, in Submission) (Receipt, error) {
	var zero Receipt
	r, d, e := checkOperation(tx, k, in)
	if e != sql.ErrNoRows {
		return r, e
	}
	r = Receipt{ID: in.ID, State: "ok"}
	if in.Action == "cancel_operation" {
		if in.Operation == "" || len(in.Operation) > 128 || in.Operation == in.ID {
			return zero, Conflict("invalid_argument")
		}
		target, _, err := receipt(tx, k, in.Namespace, in.Operation)
		if err == sql.ErrNoRows {
			cmd := in.Command
			cmd.ID = in.Operation
			r.State = "cancelled"
			if e = record(tx, k, cmd, "cancelled", r); e != nil {
				return zero, e
			}
			if e = record(tx, k, in.Command, d, r); e != nil {
				return zero, e
			}
			return r, nil
		}
		if err != nil {
			return zero, err
		}
		if target.Session == "" || target.Item == "" {
			r.State = "already_terminal"
			return r, record(tx, k, in.Command, d, r)
		}
		k.Session = target.Session
		in.Item = target.Item
	}
	if in.New && k.Session == "" {
		k.Session = uuid.NewString()
	}
	if k.Session == "" {
		return zero, Conflict("invalid_argument")
	}
	r.Session = k.Session
	if _, e = tx.Exec(`INSERT OR IGNORE INTO tuka_run_sessions(app,user,sid) VALUES(?,?,?)`, k.App, k.User, k.Session); e != nil {
		return zero, e
	}
	s, e := c.read(tx, k)
	if e != nil {
		return zero, e
	}
	if in.Action != "cancel_operation" && in.Epoch != s.Epoch {
		return zero, Conflict("history_changed")
	}
	if s.Gate == "mutating" || s.Gate == "deleted" {
		return zero, Conflict("session_busy")
	}
	if in.Action == "submit" {
		if c.Frozen.Load() {
			return zero, Conflict("recovering")
		}
		if !json.Valid(in.Payload) || len(in.Payload) == 0 || len(in.Payload) > 128<<10 || in.MediaBytes < 0 {
			return zero, Conflict("invalid_argument")
		}
		var n int
		var size int64
		if e = tx.QueryRow(`SELECT count(*),coalesce(sum(media_bytes),0) FROM tuka_run_items WHERE app=? AND user=? AND `+pending, k.App, k.User).Scan(&n, &size); e != nil {
			return zero, e
		}
		if len(s.Queue) >= 64 || n >= 512 || size+in.MediaBytes > 1<<30 {
			return zero, Conflict("queue_full")
		}
		r.Item = uuid.NewString()
		r.State = "accepted"
		_, e = tx.Exec(`UPDATE tuka_run_sessions SET position=position+1 WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
		if e != nil {
			return zero, e
		}
		_, e = tx.Exec(`INSERT INTO tuka_run_items(app,user,sid,item,position,state,payload,origin,authority,is_new,media_bytes,queued_at) SELECT app,user,sid,?,position,'queued',?,?,?,?,?,? FROM tuka_run_sessions WHERE app=? AND user=? AND sid=?`, r.Item, []byte(in.Payload), in.Origin, in.Authority, in.New, in.MediaBytes, time.Now().UnixMilli(), k.App, k.User, k.Session)
	} else {
		e = change(tx, k, s, in.Command, &r)
	}
	if e != nil {
		return zero, e
	}
	if e = touch(tx, k); e != nil {
		return zero, e
	}
	r.Revision = s.Revision + 1
	if e = record(tx, k, in.Command, d, r); e != nil {
		return zero, e
	}

	return r, nil
}

// ReserveFork commits the child identity before copying anything. A lost
// response may look up the child, but must never fork a newer parent again.
func (c *Controller) ReserveFork(ctx context.Context, k Key, cmd Command, title string) (string, bool, error) {
	if cmd.ID == "" || len(cmd.ID) > 128 || time.Since(time.UnixMilli(cmd.Issued)) < -5*time.Minute || time.Since(time.UnixMilli(cmd.Issued)) > 7*24*time.Hour {
		return "", false, Conflict("invalid_argument")
	}
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return "", false, e
	}
	defer tx.Rollback()
	d := fmt.Sprintf("fork:%x", sha256.Sum256([]byte(k.Session+"\x00"+title)))
	r, old, e := receipt(tx, k, "client", cmd.ID)
	if e == nil {
		if old != d {
			return "", false, Conflict("idempotency_conflict")
		}
		return r.Session, false, nil
	}
	if e != sql.ErrNoRows {
		return "", false, e
	}
	s, e := c.read(tx, k)
	if e != nil {
		return "", false, e
	}
	if s.Epoch != cmd.Epoch || s.Gate == "mutating" || s.Gate == "deleted" {
		return "", false, Conflict("history_changed")
	}
	cmd.Namespace = "client"
	r = Receipt{Session: uuid.NewString(), State: "fork"}
	if e = record(tx, k, cmd, d, r); e != nil {
		return "", false, e
	}
	return r.Session, true, tx.Commit()
}

// StreamState never reads the FIFO payloads. A terminal attempt may have
// disappeared from the in-memory registry before its final commit.
type StreamState struct {
	Committed                            int64
	Revision, Epoch                      int64
	Phase, Event, Outcome, Error, Active string
}

func (c *Controller) Stream(ctx context.Context, k Key, id string) (s StreamState, e error) {
	e = c.Reader.QueryRowContext(ctx, `SELECT s.revision,s.epoch,s.active,a.phase,a.event,a.committed_at,coalesce(a.outcome,''),coalesce(a.error,'') FROM tuka_run_sessions s JOIN tuka_run_attempts a ON a.app=s.app AND a.user=s.user AND a.sid=s.sid AND a.epoch=s.epoch WHERE s.app=? AND s.user=? AND s.sid=? AND a.run=? AND a.boot=? AND s.gate!='deleted'`, k.App, k.User, k.Session, id, c.Boot).Scan(&s.Revision, &s.Epoch, &s.Active, &s.Phase, &s.Event, &s.Committed, &s.Outcome, &s.Error)
	return
}

// CancelScheduleTx is a no-op once the dispatcher owns the occurrence.
func CancelScheduleTx(tx *sql.Tx, k Key, id string) (bool, error) {
	res, e := tx.Exec(`UPDATE tuka_run_items SET state='cancelled',payload=NULL,version=version+1 WHERE app=? AND user=? AND sid=? AND origin='schedule' AND state IN ('queued','blocked') AND item=(SELECT item FROM tuka_run_operations WHERE namespace='schedule' AND app=? AND user=? AND op=?)`, k.App, k.User, k.Session, k.App, k.User, id)
	if e != nil {
		return false, e
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return false, nil
	}
	if _, e = tx.Exec(`UPDATE tuka_run_sessions SET priority='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session); e != nil {
		return false, e
	}
	return true, touch(tx, k)
}

// AddRouting reads only durable routing fields, including when a question is
// published before the originating attempt releases its session reservation.
func (c *Controller) AddRouting(k Key, payload map[string]any) {
	var parent, active, kind string
	var revision, epoch int64
	err := c.Reader.QueryRow(`SELECT coalesce(json_extract(h.state,'$.side_chat.parentSessionId'),''),coalesce(s.active,''),coalesce(a.kind,''),coalesce(s.revision,0),coalesce(s.epoch,0)
 FROM sessions h LEFT JOIN tuka_run_sessions s ON s.app=h.app_name AND s.user=h.user_id AND s.sid=h.id LEFT JOIN tuka_run_attempts a ON a.run=s.active
 WHERE h.app_name=? AND h.user_id=? AND h.id=?`, k.App, k.User, k.Session).Scan(&parent, &active, &kind, &revision, &epoch)
	if err != nil {
		return
	}
	if parent != "" {
		payload["parentSessionId"] = parent
	}
	if active != "" {
		payload["kind"] = kind
		payload["runId"] = active
	}
	payload["historyEpoch"] = epoch
	payload["revision"] = revision
	payload["bootId"] = c.Boot
}
