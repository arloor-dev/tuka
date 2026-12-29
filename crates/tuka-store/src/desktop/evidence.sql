-- Shared invariants for event receipts and session deletion.
CREATE TRIGGER IF NOT EXISTS tuka_input_time AFTER UPDATE OF event ON tuka_run_attempts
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
 END
