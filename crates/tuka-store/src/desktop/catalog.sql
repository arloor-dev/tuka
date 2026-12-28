-- Rebuildable indexes for the conventional sessions / events tables.
-- No change to the application's user_version or to the original rows.
CREATE TABLE IF NOT EXISTS tuka_history(
 scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
 imported INTEGER NOT NULL DEFAULT 0,
 total INTEGER NOT NULL DEFAULT 0,
 updated TEXT NOT NULL DEFAULT '',
 tail TEXT NOT NULL DEFAULT '',
 provider TEXT NOT NULL DEFAULT '',
 signed INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS tuka_event_links(
 scope INTEGER NOT NULL,revision INTEGER NOT NULL,
 event TEXT NOT NULL,stamp TEXT NOT NULL,
 PRIMARY KEY(scope,event),
 FOREIGN KEY(scope,revision) REFERENCES journal(scope,revision) ON DELETE CASCADE
) STRICT,WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tuka_event_boundary ON tuka_event_links(scope,revision,stamp);
-- Keep the imported checkpoint addressable after the public question closes.
CREATE TABLE IF NOT EXISTS tuka_prior_wait(
 scope INTEGER PRIMARY KEY,revision INTEGER NOT NULL,request TEXT NOT NULL,
 original TEXT NOT NULL,call_id TEXT NOT NULL,origin TEXT NOT NULL,
 FOREIGN KEY(scope,revision) REFERENCES journal(scope,revision) ON DELETE CASCADE
) STRICT;
CREATE TABLE IF NOT EXISTS tuka_run_sync(
 scope INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
 revision INTEGER NOT NULL
) STRICT;
-- Same owner / anchor uniqueness as the prior desktop task manager.
CREATE TABLE IF NOT EXISTS tuka_async_tasks(
 id TEXT PRIMARY KEY, owner TEXT NOT NULL, anchor TEXT NOT NULL, call_id TEXT NOT NULL,
 finished INTEGER NOT NULL, body BLOB NOT NULL, UNIQUE(owner,anchor,call_id));
CREATE INDEX IF NOT EXISTS async_finished ON tuka_async_tasks(finished);
CREATE TABLE IF NOT EXISTS tuka_children(
 child INTEGER PRIMARY KEY REFERENCES scopes(id) ON DELETE CASCADE,
 parent INTEGER NOT NULL REFERENCES scopes(id) ON DELETE CASCADE,
 inv TEXT NOT NULL, call_id TEXT NOT NULL, tool TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS children_by_owner ON tuka_children(parent);
CREATE TABLE IF NOT EXISTS tuka_task_links(
 scope INTEGER NOT NULL REFERENCES scopes(id) ON DELETE CASCADE,
 task TEXT PRIMARY KEY, digest BLOB NOT NULL, native BLOB NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS task_links_by_owner ON tuka_task_links(scope);
-- Only enqueue file retirement inside the owning SQL transaction. An
-- aborted rollback keeps both task details and files.
CREATE TABLE IF NOT EXISTS tuka_log_gc(
 sid TEXT NOT NULL,task TEXT NOT NULL,PRIMARY KEY(sid,task)
) STRICT,WITHOUT ROWID;
