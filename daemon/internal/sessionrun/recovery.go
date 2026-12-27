package sessionrun

import (
	"context"
	"database/sql"
	"time"
)

// Recover is called only under .runner.lock, before opening any ingress.
func (c *Controller) Recover(ctx context.Context) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	// A parked question can reach disk before Finish. Recover its original
	// item instead of treating the accepted answer as an ambiguous new turn.
	var hitl bool
	if e = tx.QueryRow(`SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tuka_hitl_questions')`).Scan(&hitl); e != nil {
		return e
	}
	if hitl {
		if _, e = tx.Exec(`UPDATE tuka_run_items AS i SET state='waiting_for_user',payload=NULL,version=version+1 WHERE state='executing' AND event!='' AND EXISTS(SELECT 1 FROM tuka_hitl_questions q WHERE q.app=i.app AND q.user=i.user AND q.sid=i.sid AND q.phase IN ('collecting','accepted','resuming','delivered','stopping'));
 UPDATE tuka_run_sessions AS s SET gate='waiting_for_user',revision=revision+1 WHERE gate!='waiting_for_user' AND gate!='deleted' AND EXISTS(SELECT 1 FROM tuka_hitl_questions q WHERE q.app=s.app AND q.user=s.user AND q.sid=s.sid AND q.phase IN ('collecting','accepted','resuming','delivered','stopping'));
 UPDATE tuka_run_items AS i SET state='needs_review',payload=NULL,version=version+1 WHERE state IN ('executing','waiting_for_user') AND EXISTS(SELECT 1 FROM tuka_hitl_questions q WHERE q.app=i.app AND q.user=i.user AND q.sid=i.sid AND q.phase='needs_review') AND NOT EXISTS(SELECT 1 FROM tuka_hitl_questions q WHERE q.app=i.app AND q.user=i.user AND q.sid=i.sid AND q.phase IN ('collecting','accepted','resuming','delivered','stopping'));
 UPDATE tuka_run_sessions AS s SET gate='ready',revision=revision+1 WHERE gate='waiting_for_user' AND NOT EXISTS(SELECT 1 FROM tuka_hitl_questions q WHERE q.app=s.app AND q.user=s.user AND q.sid=s.sid AND q.phase IN ('collecting','accepted','resuming','delivered','stopping'));
 UPDATE tuka_run_items AS i SET state='completed',version=version+1 WHERE state='waiting_for_user' AND EXISTS(SELECT 1 FROM tuka_run_sessions s WHERE s.app=i.app AND s.user=i.user AND s.sid=i.sid AND s.gate='ready')`); e != nil {
			return e
		}
	}
	for _, q := range []string{
		`UPDATE tuka_run_sessions SET eligible=0 WHERE eligible!=0`,
		`UPDATE tuka_run_items SET state=CASE (SELECT phase FROM tuka_run_attempts WHERE item=tuka_run_items.item AND phase!='terminal') WHEN 'admitting' THEN 'queued' WHEN 'stopping' THEN CASE WHEN state='executing' OR event!='' THEN 'needs_review' ELSE 'cancelled' END ELSE 'needs_review' END,version=version+1 WHERE state IN ('claimed','executing')`,
		`UPDATE tuka_run_items SET state=CASE WHEN error='' THEN 'queued' ELSE 'blocked' END,version=version+1,editor='',expiry=0 WHERE state='editing'`,
		`UPDATE tuka_run_items SET state='needs_review',version=version+1 WHERE state='converting'`,
		`UPDATE tuka_run_items SET payload=NULL WHERE event!='' OR state='cancelled'`,
		`UPDATE tuka_run_sessions SET gate=CASE WHEN EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.app=tuka_run_sessions.app AND i.user=tuka_run_sessions.user AND i.sid=tuka_run_sessions.sid AND i.state='needs_review') THEN 'needs_review' WHEN gate='mutating' THEN 'ready' ELSE gate END,active='',priority='',revision=revision+1 WHERE active!='' OR gate='mutating' OR priority!='' OR (gate='ready' AND EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.app=tuka_run_sessions.app AND i.user=tuka_run_sessions.user AND i.sid=tuka_run_sessions.sid AND i.state='needs_review'))`,
		`UPDATE tuka_run_sessions SET pause='restart',revision=revision+1 WHERE pause!='restart' AND EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.app=tuka_run_sessions.app AND i.user=tuka_run_sessions.user AND i.sid=tuka_run_sessions.sid AND ` + pending + `)`,
		`UPDATE tuka_run_operations SET result='needs_review' WHERE result='pending'`,
		`UPDATE tuka_run_attempts SET phase='terminal',outcome='interrupted' WHERE phase!='terminal'`,
		`UPDATE tuka_run_deliveries SET state='delivery_unknown' WHERE state='sending'`,
	} {
		if _, e = tx.Exec(q); e != nil {
			return e
		}
	}
	return tx.Commit()
}
func (c *Controller) Expire(ctx context.Context) ([]Key, error) {
	now := time.Now().UnixMilli()
	cutoff := now - 30*24*60*60*1000
	var due bool
	if err := c.Reader.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM tuka_run_items WHERE state='editing' AND expiry<=?) OR EXISTS(SELECT 1 FROM tuka_run_operations WHERE namespace='client' AND issued<?)`, now, cutoff).Scan(&due); err != nil || !due {
		return nil, err
	}
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return nil, e
	}
	defer tx.Rollback()
	rows, e := tx.Query(`SELECT DISTINCT app,user,sid FROM tuka_run_items WHERE state='editing' AND expiry<=?`, now)
	if e != nil {
		return nil, e
	}
	defer rows.Close()
	var keys []Key
	for rows.Next() {
		var k Key
		if e = rows.Scan(&k.App, &k.User, &k.Session); e != nil {
			return nil, e
		}
		keys = append(keys, k)
	}
	if e = rows.Err(); e != nil {
		return nil, e
	}
	_, e = tx.Exec(`UPDATE tuka_run_sessions SET pause='edit_expired',priority='',revision=revision+1 WHERE EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.app=tuka_run_sessions.app AND i.user=tuka_run_sessions.user AND i.sid=tuka_run_sessions.sid AND i.state='editing' AND expiry<=?)`, now)
	if e != nil {
		return nil, e
	}
	_, e = tx.Exec(`UPDATE tuka_run_items SET state=CASE WHEN error='' THEN 'queued' ELSE 'blocked' END,version=version+1,editor='' WHERE state='editing' AND expiry<=?`, now)
	if e != nil {
		return nil, e
	}
	_, e = tx.Exec(`DELETE FROM tuka_run_operations WHERE namespace='client' AND issued<? AND NOT EXISTS(SELECT 1 FROM tuka_run_items i WHERE i.item=tuka_run_operations.item AND i.state NOT IN ('completed','failed','cancelled','deleted','rolled_back','steered')) AND result NOT IN ('pending','converting')`, cutoff)
	if e != nil {
		return nil, e
	}
	if e = tx.Commit(); e != nil {
		return nil, e
	}
	return keys, nil
}
func (c *Controller) Barrier(ctx context.Context, k Key, revision, epoch int64) error {
	return c.barrier(ctx, k, revision, epoch, false)
}
func (c *Controller) DeleteBarrier(ctx context.Context, k Key, revision, epoch int64) error {
	return c.barrier(ctx, k, revision, epoch, true)
}
func (c *Controller) barrier(ctx context.Context, k Key, revision, epoch int64, deleting bool) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	_, e = tx.Exec(`INSERT OR IGNORE INTO tuka_run_sessions(app,user,sid) VALUES(?,?,?)`, k.App, k.User, k.Session)
	if e != nil {
		return e
	}
	s, e := c.read(tx, k)
	if e != nil {
		return e
	}
	if deleting && s.Active != nil {
		return Conflict("session_busy")
	}
	if s.Gate == "mutating" || s.Gate == "deleted" || revision < 0 && len(s.Queue) > 0 || revision >= 0 && (revision != s.Revision || epoch != s.Epoch) {
		return Conflict("stale_revision")
	}
	_, e = tx.Exec(`UPDATE tuka_run_sessions SET gate='mutating',revision=revision+1,priority='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
	if e != nil {
		return e
	}
	return tx.Commit()
}
func (c *Controller) ReleaseBarrier(ctx context.Context, k Key, deleted bool) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	gate := "ready"
	if !deleted {
		if e = tx.QueryRow(`SELECT CASE WHEN EXISTS(SELECT 1 FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND state='needs_review') THEN 'needs_review' WHEN EXISTS(SELECT 1 FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND state='waiting_for_user') THEN 'waiting_for_user' ELSE 'ready' END`, k.App, k.User, k.Session, k.App, k.User, k.Session).Scan(&gate); e != nil {
			return e
		}
	}
	if deleted {
		gate = "deleted"
		_, e = tx.Exec(`DELETE FROM tuka_run_deliveries WHERE app=? AND user=? AND run IN (SELECT run FROM tuka_run_attempts WHERE app=? AND user=? AND sid=?)`, k.App, k.User, k.App, k.User, k.Session)
		if e != nil {
			return e
		}
		_, e = tx.Exec(`UPDATE tuka_run_items SET state='deleted',payload=NULL,authority='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
		if e != nil {
			return e
		}
	}
	res, e := tx.Exec(`UPDATE tuka_run_sessions SET gate=?,pause='mutation_failed',epoch=epoch+? WHERE app=? AND user=? AND sid=? AND gate='mutating'`, gate, deleted, k.App, k.User, k.Session)
	if e != nil {
		return e
	}
	if n, _ := res.RowsAffected(); n > 0 {
		if e = touch(tx, k); e != nil {
			return e
		}
	}
	return tx.Commit()
}
func (c *Controller) Delivery(ctx context.Context, a Attempt, dest string, part int, receipt string) error {
	if receipt == "" {
		_, e := c.DB.ExecContext(ctx, `INSERT INTO tuka_run_deliveries VALUES(?,?,?,?,?,'sending','',?)`, a.App, a.User, a.ID, dest, part, time.Now().UnixMilli())
		return e
	}
	r, e := c.DB.ExecContext(ctx, `UPDATE tuka_run_deliveries SET state='sent',receipt=?,updated=? WHERE app=? AND user=? AND run=? AND destination=? AND part=? AND state='sending'`, receipt, time.Now().UnixMilli(), a.App, a.User, a.ID, dest, part)
	if e != nil {
		return e
	}
	if n, _ := r.RowsAffected(); n != 1 {
		return sql.ErrNoRows
	}
	return nil
}
