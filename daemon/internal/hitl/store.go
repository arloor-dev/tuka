package hitl

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

// Origin identifies the initiating turn, not the device that submitted its answer.
// Never persist credentials, raw inbound messages, or request headers here.
type Origin struct {
	Async, Remote                                  bool   `json:",omitempty"`
	AsyncLease                                     string `json:",omitempty"`
	Channel, Provider, Model, Thinking             string
	Plan, LocalAdmin, LocalMCP                     bool
	Account, Peer, Chat, ChatType, Thread, Message string
}
type originKey struct{}

func WithOrigin(ctx context.Context, o Origin) context.Context {
	return context.WithValue(ctx, originKey{}, o)
}
func TurnOrigin(ctx context.Context) (Origin, bool) {
	v, ok := ctx.Value(originKey{}).(Origin)
	return v, ok
}

const (
	Stopping    = "stopping"
	Collecting  = "collecting"
	Accepted    = "accepted"
	Resuming    = "resuming"
	Delivered   = "delivered"
	Closed      = "closed"
	NeedsReview = "needs_review"
)

var ErrAnswerConflict = errors.New("another answer was already accepted")

type Record struct {
	PendingQuestion
	Origin                                                          Origin
	Resolution                                                      Resolution
	Phase, Reason, OriginalEvent, ConfirmationID, ConfirmationEvent string
	Ready, Visible                                                  bool
}
type Store struct {
	db, reader *sql.DB
	sessions   session.Service
	app        string
}

func Migrate(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS tuka_hitl_questions (
 app TEXT NOT NULL,user TEXT NOT NULL,sid TEXT NOT NULL,id TEXT NOT NULL,orig_event TEXT NOT NULL,call_id TEXT NOT NULL,inv TEXT NOT NULL,
 question TEXT NOT NULL,origin TEXT NOT NULL,answer TEXT NOT NULL DEFAULT '',phase TEXT NOT NULL DEFAULT 'collecting',reason TEXT NOT NULL DEFAULT '',
 confirm_id TEXT NOT NULL DEFAULT '',confirm_event TEXT NOT NULL DEFAULT '',ready INTEGER NOT NULL DEFAULT 0,visible INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(app,user,sid,id), UNIQUE(app,user,sid,orig_event,call_id));
 CREATE UNIQUE INDEX IF NOT EXISTS tuka_hitl_open ON tuka_hitl_questions(app,user,sid) WHERE phase IN ('collecting','accepted','resuming');
 CREATE INDEX IF NOT EXISTS tuka_hitl_work ON tuka_hitl_questions(app,phase,user,sid);
 CREATE TABLE IF NOT EXISTS tuka_hitl_messages(app TEXT NOT NULL,source TEXT NOT NULL,message TEXT NOT NULL,user TEXT NOT NULL,sid TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(app,source,message),FOREIGN KEY(app,user,sid,id) REFERENCES tuka_hitl_questions(app,user,sid,id) ON DELETE CASCADE);
 CREATE TRIGGER IF NOT EXISTS tuka_hitl_manual_continue AFTER INSERT ON events WHEN NEW.author='user' AND NEW.invocation_id NOT LIKE 'metadata-%' AND NEW.content IS NOT NULL AND json_type(NEW.content,'$.parts[0].functionResponse') IS NULL AND json_array_length(NEW.content,'$.parts')>0 BEGIN
 UPDATE tuka_hitl_questions SET phase='closed',reason='manual_continuation' WHERE app=NEW.app_name AND user=NEW.user_id AND sid=NEW.session_id AND phase='needs_review'; END;
 CREATE TRIGGER IF NOT EXISTS tuka_hitl_delete_event AFTER DELETE ON events BEGIN DELETE FROM tuka_hitl_questions WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.session_id AND orig_event=OLD.id; END;
 CREATE TRIGGER IF NOT EXISTS tuka_hitl_delete_session AFTER DELETE ON sessions BEGIN DELETE FROM tuka_hitl_questions WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id; END;`)
	return err
}
func NewStore(db, reader *sql.DB, app string, sessions session.Service) *Store {
	return &Store{db: db, reader: reader, app: app, sessions: sessions}
}

const selectRecord = `SELECT question,origin,answer,phase,reason,orig_event,confirm_id,confirm_event,ready,visible FROM tuka_hitl_questions WHERE app=?`

func scanRecord(row interface{ Scan(...any) error }) (r Record, err error) {
	var q, o, a string
	err = row.Scan(&q, &o, &a, &r.Phase, &r.Reason, &r.OriginalEvent, &r.ConfirmationID, &r.ConfirmationEvent, &r.Ready, &r.Visible)
	if err == nil {
		err = json.Unmarshal([]byte(q), &r.PendingQuestion)
	}
	if err == nil {
		err = json.Unmarshal([]byte(o), &r.Origin)
	}
	if err == nil && a != "" {
		err = json.Unmarshal([]byte(a), &r.Resolution)
	}
	return
}
func (s *Store) Lookup(ctx context.Context, user, sid, id string) (Record, error) {
	return scanRecord(s.reader.QueryRowContext(ctx, selectRecord+` AND user=? AND sid=? AND id=?`, s.app, user, sid, id))
}
func (s *Store) Records(ctx context.Context, user, sid string) ([]Record, error) {
	query := selectRecord + ` AND phase IN ('collecting','accepted','resuming','delivered','needs_review','stopping')`
	args := []any{s.app}
	if user != "" {
		query += ` AND user=?`
		args = append(args, user)
	}
	if sid != "" {
		query += ` AND sid=?`
		args = append(args, sid)
	}
	rows, err := s.reader.QueryContext(ctx, query+` ORDER BY rowid`, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Record
	for rows.Next() {
		r, err := scanRecord(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}
func (s *Store) Create(ctx context.Context, q PendingQuestion, origin Origin, anchor string, early bool) (Record, error) {
	if anchor == "" || q.CallID == "" || q.SessionID == "" || q.UserID == "" {
		return Record{}, errors.New("missing durable question identity")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return Record{}, err
	}
	defer tx.Rollback()
	var used, open bool
	err = tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND id=?),EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND phase IN ('collecting','accepted','resuming'))`, s.app, q.UserID, q.SessionID, q.CallID, s.app, q.UserID, q.SessionID).Scan(&used, &open)
	if err != nil {
		return Record{}, err
	}
	if open {
		return Record{}, ErrAlreadyPending
	}
	q.RequestID = q.CallID
	if used {
		q.RequestID = uuid.NewString()
	}
	q.CreatedAt = time.Now().UTC().Format(time.RFC3339Nano)
	raw, err := json.Marshal(q)
	if err != nil {
		return Record{}, err
	}
	o, err := json.Marshal(origin)
	if err != nil {
		return Record{}, err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO tuka_hitl_questions(app,user,sid,id,orig_event,call_id,inv,question,origin,visible) VALUES(?,?,?,?,?,?,?,?,?,?)`, s.app, q.UserID, q.SessionID, q.RequestID, anchor, q.CallID, q.InvocationID, string(raw), string(o), early)
	if err != nil {
		return Record{}, err
	}
	return Record{PendingQuestion: q, Origin: origin, OriginalEvent: anchor, Phase: Collecting, Visible: early}, tx.Commit()
}
func (s *Store) accept(ctx context.Context, user, sid, id string, res Resolution, source, msg string) (Record, bool, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return Record{}, false, err
	}
	defer tx.Rollback()
	r, err := scanRecord(tx.QueryRowContext(ctx, selectRecord+` AND user=? AND sid=? AND id=?`, s.app, user, sid, id))
	if errors.Is(err, sql.ErrNoRows) {
		err = ErrNotFound
	}
	if err != nil {
		return r, false, err
	}
	res, err = normalizeResolution(r.PendingQuestion, res)
	if err != nil {
		return r, false, err
	}
	a, _ := json.Marshal(res)
	if r.Resolution.Status != "" {
		previous, _ := json.Marshal(r.Resolution)
		if string(previous) != string(a) {
			return r, false, ErrAnswerConflict
		}
		return r, false, nil
	}
	if !r.Visible || r.Phase != Collecting {
		return r, false, ErrNotFound
	}
	if msg != "" {
		if _, err = tx.ExecContext(ctx, `INSERT INTO tuka_hitl_messages VALUES(?,?,?,?,?,?)`, s.app, source, msg, user, sid, id); err != nil {
			return r, false, err
		}
	}
	_, err = tx.ExecContext(ctx, `UPDATE tuka_hitl_questions SET phase='accepted',answer=? WHERE app=? AND user=? AND sid=? AND id=?`, string(a), s.app, user, sid, id)
	if err != nil {
		return r, false, err
	}
	r.Resolution = res
	r.Phase = Accepted
	return r, true, tx.Commit()
}
func (s *Store) SeenMessage(ctx context.Context, source, msg string) (bool, error) {
	var ok bool
	err := s.reader.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM tuka_hitl_messages WHERE app=? AND source=? AND message=?)`, s.app, source, msg).Scan(&ok)
	return ok, err
}
func (s *Store) Checkpoint(ctx context.Context, r Record, id, event string) (bool, error) {
	rs, err := s.db.ExecContext(ctx, `UPDATE tuka_hitl_questions SET ready=1,visible=1,confirm_id=?,confirm_event=? WHERE app=? AND user=? AND sid=? AND id=? AND ready=0 AND phase IN ('collecting','accepted')`, id, event, s.app, r.UserID, r.SessionID, r.RequestID)
	if err != nil {
		return false, err
	}
	n, err := rs.RowsAffected()
	return n == 1, err
}
func (s *Store) Transition(ctx context.Context, r Record, to, reason string) error {
	rs, err := s.db.ExecContext(ctx, `UPDATE tuka_hitl_questions SET phase=?,reason=? WHERE app=? AND user=? AND sid=? AND id=? AND phase=?`, to, reason, s.app, r.UserID, r.SessionID, r.RequestID, r.Phase)
	if err != nil {
		return err
	}
	if n, _ := rs.RowsAffected(); n != 1 {
		return fmt.Errorf("question state changed: %w", ErrAnswerConflict)
	}
	return nil
}

func (s *Store) Anchor(ctx context.Context, q PendingQuestion) (string, bool, error) {
	resp, err := s.sessions.Get(ctx, &session.GetRequest{AppName: s.app, UserID: q.UserID, SessionID: q.SessionID, NumRecentEvents: 8})
	if err != nil {
		return "", false, err
	}
	id, early := CallAnchor(resp.Session.Events(), q.InvocationID, q.CallID)
	if id == "" && resp.Session.Events().Len() >= 8 {
		resp, err = s.sessions.Get(ctx, &session.GetRequest{AppName: s.app, UserID: q.UserID, SessionID: q.SessionID})
		if err != nil {
			return "", false, err
		}
		id, early = CallAnchor(resp.Session.Events(), q.InvocationID, q.CallID)
	}
	if id == "" {
		return "", false, errors.New("missing persisted ask_user call")
	}
	return id, early, nil
}
