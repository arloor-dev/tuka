-- Existing queue and pending answer tables shared with Desktop.
CREATE TABLE IF NOT EXISTS tuka_hitl_questions (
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
 CREATE TRIGGER IF NOT EXISTS tuka_hitl_delete_session AFTER DELETE ON sessions BEGIN DELETE FROM tuka_hitl_questions WHERE app=OLD.app_name AND user=OLD.user_id AND sid=OLD.id; END;
CREATE TABLE IF NOT EXISTS tuka_run_sessions(app TEXT,user TEXT,sid TEXT,revision INTEGER DEFAULT 0,epoch INTEGER DEFAULT 0,position INTEGER DEFAULT 0,gate TEXT DEFAULT 'ready',pause TEXT DEFAULT '',active TEXT DEFAULT '',priority TEXT DEFAULT '',eligible INTEGER DEFAULT 0,served INTEGER DEFAULT 0,updated INTEGER DEFAULT 0,last_finish INTEGER DEFAULT 0,PRIMARY KEY(app,user,sid));
CREATE TABLE IF NOT EXISTS tuka_run_operations(app TEXT,user TEXT,namespace TEXT,op TEXT,digest TEXT,sid TEXT,item TEXT,run TEXT,result TEXT,issued INTEGER,PRIMARY KEY(app,user,namespace,op));
CREATE TABLE IF NOT EXISTS tuka_run_items(app TEXT,user TEXT,sid TEXT,item TEXT PRIMARY KEY,position INTEGER,version INTEGER DEFAULT 1,state TEXT,payload BLOB,origin TEXT,authority TEXT,is_new INTEGER,media_bytes INTEGER,event TEXT DEFAULT '',error TEXT DEFAULT '',editor TEXT DEFAULT '',expiry INTEGER DEFAULT 0,previous_model TEXT NOT NULL DEFAULT '',queued_at INTEGER DEFAULT 0,UNIQUE(app,user,sid,position));
CREATE INDEX IF NOT EXISTS tuka_run_pending ON tuka_run_items(app,user,sid,position) WHERE state IN ('queued','editing','blocked','needs_review','converting');
CREATE INDEX IF NOT EXISTS tuka_run_op_item ON tuka_run_operations(item);
CREATE INDEX IF NOT EXISTS tuka_run_ready ON tuka_run_sessions(updated,sid) WHERE active='' AND gate='ready';
CREATE TABLE IF NOT EXISTS tuka_run_attempts(app TEXT,user TEXT,sid TEXT,run TEXT PRIMARY KEY,item TEXT,epoch INTEGER,kind TEXT,phase TEXT,boot TEXT,started INTEGER,finished INTEGER,outcome TEXT,error TEXT,event TEXT DEFAULT '',committed_at INTEGER DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS tuka_run_owner ON tuka_run_attempts(app,user,sid) WHERE phase!='terminal';
CREATE INDEX IF NOT EXISTS tuka_run_latest ON tuka_run_attempts(app,user,sid,epoch) WHERE phase='terminal';
CREATE TABLE IF NOT EXISTS tuka_run_deliveries(app TEXT,user TEXT,run TEXT,destination TEXT,part INTEGER,state TEXT,receipt TEXT,updated INTEGER,PRIMARY KEY(app,user,run,destination,part));
