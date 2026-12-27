package sessionrun

import (
	"context"
	"database/sql"
	"maps"
	"strings"
	"sync/atomic"

	"google.golang.org/adk/v2/session"
)

const marker = "tuka_run_input_v1"

type fenceKey struct{}
type fence struct {
	a    Attempt
	used atomic.Bool
}

func WithInput(ctx context.Context, a Attempt) context.Context {
	return context.WithValue(ctx, fenceKey{}, &fence{a: a})
}
func Mark(ctx context.Context, s session.Session, e *session.Event) {
	f, _ := ctx.Value(fenceKey{}).(*fence)
	if f == nil || e == nil || strings.HasPrefix(e.InvocationID, "metadata-") || e.Content != nil && (len(e.Content.Parts) == 0 || e.Content.Parts[0] == nil || e.Content.Parts[0].FunctionResponse != nil) || e.Author != "user" || e.Partial || e.Content == nil || e.Actions.Compaction != nil || s.ID() != f.a.Session || s.UserID() != f.a.User || s.AppName() != f.a.App || !f.used.CompareAndSwap(false, true) {
		return
	}
	m := maps.Clone(e.CustomMetadata)
	if m == nil {
		m = map[string]any{}
	}
	m[marker] = map[string]any{"sid": s.ID(), "item": f.a.Item.ID, "run": f.a.ID, "epoch": f.a.Epoch}
	e.CustomMetadata = m
}
func Detached(e *session.Event) *session.Event {
	if e == nil || e.CustomMetadata[marker] == nil {
		return e
	}
	copy := *e
	copy.CustomMetadata = maps.Clone(e.CustomMetadata)
	delete(copy.CustomMetadata, marker)
	return &copy
}

// The ADK writer owns the transaction. A trigger on its real INSERT makes the
// evidence index atomic without a second connection, including StageInput.Commit.
func BindEvents(ctx context.Context, db *sql.DB) error {
	_, e := db.ExecContext(ctx, `CREATE TRIGGER IF NOT EXISTS tuka_input_time AFTER UPDATE OF event ON tuka_run_attempts
 WHEN OLD.event='' AND NEW.event!='' BEGIN
 UPDATE tuka_run_attempts SET committed_at=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE run=NEW.run;
 END;
 CREATE TRIGGER IF NOT EXISTS tuka_input_stored AFTER INSERT ON events
 WHEN NEW.author='user' AND NEW.custom_metadata IS NOT NULL AND instr(NEW.custom_metadata,'tuka_run_input_v1')>0 AND json_extract(NEW.custom_metadata,'$.tuka_run_input_v1.sid')=NEW.session_id
 BEGIN
 UPDATE tuka_run_attempts SET event=NEW.id WHERE app=NEW.app_name AND user=NEW.user_id AND sid=NEW.session_id AND run=json_extract(NEW.custom_metadata,'$.tuka_run_input_v1.run') AND item=json_extract(NEW.custom_metadata,'$.tuka_run_input_v1.item') AND epoch=json_extract(NEW.custom_metadata,'$.tuka_run_input_v1.epoch') AND phase IN ('running','stopping') AND event='';
 SELECT CASE WHEN changes()!=1 THEN RAISE(ABORT,'stale run input') END;
 UPDATE tuka_run_items SET event=NEW.id,state='executing' WHERE item=json_extract(NEW.custom_metadata,'$.tuka_run_input_v1.item');
 UPDATE tuka_run_sessions SET revision=revision+1 WHERE app=NEW.app_name AND user=NEW.user_id AND sid=NEW.session_id;
 END;
 CREATE TRIGGER IF NOT EXISTS tuka_run_session_deleted AFTER DELETE ON sessions
 WHEN EXISTS(SELECT 1 FROM tuka_run_sessions WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id AND gate='mutating')
 BEGIN
 DELETE FROM tuka_run_deliveries WHERE run IN (SELECT run FROM tuka_run_attempts WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id);
 UPDATE tuka_run_items SET state='deleted',payload=NULL,authority='',editor='' WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id;
 UPDATE tuka_run_sessions SET gate='deleted',epoch=epoch+1,revision=revision+1,pause='',priority='' WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id;
 UPDATE tuka_run_operations SET result='deleted' WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id AND result='pending' AND digest LIKE 'delete:%';
 END`)
	return e
}

type rollbackKey struct{}

func WithRollback(ctx context.Context, id string) context.Context {
	return context.WithValue(ctx, rollbackKey{}, id)
}
func ApplyRollbackTx(ctx context.Context, tx *sql.Tx, k Key) error {
	id, _ := ctx.Value(rollbackKey{}).(string)
	_, e := tx.Exec(`UPDATE tuka_run_attempts SET phase='terminal', outcome='rolled_back',finished=unixepoch('subsec')*1000 WHERE app=? AND user=? AND sid=? AND phase!='terminal'`, k.App, k.User, k.Session)
	if e != nil {
		return e
	}
	_, e = tx.Exec(`UPDATE tuka_run_items SET state='rolled_back' ,payload=NULL WHERE app=? AND user=? AND sid=? AND (`+pending+` OR state IN ('waiting_for_user','claimed','executing','converting') OR (event!='' AND NOT EXISTS(SELECT 1 FROM events WHERE app_name=? AND user_id=? AND session_id=? AND id=tuka_run_items.event)))`, k.App, k.User, k.Session, k.App, k.User, k.Session)
	if e != nil {
		return e
	}
	_, e = tx.Exec(`UPDATE tuka_run_operations SET result='rolled_back' WHERE app=? AND user=? AND sid=? AND result='pending' AND op=? AND namespace='client' AND digest LIKE 'rollback:%'`, k.App, k.User, k.Session, id)
	if e != nil {
		return e
	}
	_, e = tx.Exec(`UPDATE tuka_run_sessions SET revision=revision+1,epoch=epoch+1,gate='ready',active='',priority='',pause='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
	return e
}
