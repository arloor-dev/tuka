//! The desktop's plan version namespace is shared with the existing database.
//! Tombstones and abandoned reservations continue to occupy their numbers.
use super::*;

impl Store {
    pub fn init_artifacts(&self) -> Result<()> {
        self.conn.lock().map_err(|_|Error::Storage)?.execute_batch(
        "CREATE TABLE IF NOT EXISTS tuka_artifact_versions (
           app_name TEXT NOT NULL, user_id TEXT NOT NULL, session_id TEXT NOT NULL, file_name TEXT NOT NULL,
           version INTEGER NOT NULL CHECK(version BETWEEN 0 AND 2147483647),
           status TEXT NOT NULL CHECK(status IN ('reserved','stored','deleted')),
           metadata TEXT, created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
           PRIMARY KEY(app_name,user_id,session_id,file_name,version)
         ) WITHOUT ROWID").map_err(database)
    }

    pub fn reserve_artifact(&self, scope: &Scope, id: &str, floor: i64) -> Result<i64> {
        scope.validate()?;
        let name = format!("tuka-plan-{id}.md");
        self.conn.lock().map_err(|_|Error::Storage)?.query_row(
          "INSERT INTO tuka_artifact_versions(app_name,user_id,session_id,file_name,version,status)
           SELECT ?1,?2,?3,?4,previous+1,'reserved' FROM (
               SELECT max(?5,coalesce(max(version),-1)) AS previous FROM tuka_artifact_versions
               WHERE app_name=?1 AND user_id=?2 AND session_id=?3 AND file_name=?4
           ) WHERE previous < 2147483647 RETURNING version",
            params![scope.app,scope.user,scope.session,name,floor],|r|r.get(0)).map_err(database)
    }

    pub fn store_artifact(
        &self,
        scope: &Scope,
        id: &str,
        revision: i64,
        metadata: &str,
    ) -> Result<()> {
        let name = format!("tuka-plan-{id}.md");
        let n=self.conn.lock().map_err(|_|Error::Storage)?.execute(
            "UPDATE tuka_artifact_versions SET status='stored',metadata=?6
             WHERE app_name=?1 AND user_id=?2 AND session_id=?3 AND file_name=?4 AND version=?5 AND status='reserved'",
            params![scope.app,scope.user,scope.session,name,revision,metadata]).map_err(database)?;
        if n != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub fn artifact_metadata(
        &self,
        scope: &Scope,
        id: &str,
        revision: i64,
    ) -> Result<Option<String>> {
        self.conn.lock().map_err(|_|Error::Storage)?.query_row(
            "SELECT metadata FROM tuka_artifact_versions
             WHERE app_name=?1 AND user_id=?2 AND session_id=?3 AND file_name=?4 AND version=?5 AND status='stored'",
            params![scope.app,scope.user,scope.session,format!("tuka-plan-{id}.md"),revision],|r|r.get(0)).optional().map_err(database)
    }
}
impl Store {
    /// An uncommitted version may exist on disk and in the versions table.
    /// Only a committed result event can link it to an imported session.
    pub fn artifact_event(
        &self,
        scope: &Scope,
        event: &str,
    ) -> Result<Option<(serde_json::Value, chrono::DateTime<chrono::Utc>)>> {
        if self.files.is_none() {
            return Ok(None);
        }
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let row = conn
            .query_row(
                "SELECT CAST(actions AS TEXT),timestamp FROM events
            WHERE app_name=? AND user_id=? AND session_id=? AND author=? AND id=?
            AND IFNULL(partial,0)=0 AND IFNULL(branch,'')='' AND IFNULL(isolation_scope,'')=''
            AND IFNULL(error_code,'')='' AND IFNULL(error_message,'')=''",
                params![scope.app, scope.user, scope.session, scope.agent, event],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(database)?;
        let Some((Some(actions), at)) = row else {
            return Ok(None);
        };
        Ok(Some((
            serde_json::from_str(&actions).map_err(|_| Error::Storage)?,
            crate::legacy::timestamp(&at)?,
        )))
    }
}
