//! Mutable project catalog and immutable session binding. Updating or
//! removing a project never retargets queued work or an existing session.
use super::*;
use std::path::PathBuf;

pub struct Project {
    pub id: String,
    pub name: String,
    pub roots: Vec<PathBuf>,
    pub updated: u64,
}

pub struct Workspace {
    pub project: String,
    pub roots: Vec<PathBuf>,
}

fn project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let raw: Vec<u8> = row.get(2)?;
    let roots = serde_json::from_slice(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Blob, Box::new(e))
    })?;
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        roots,
        updated: match row.get_ref(3)? {
            rusqlite::types::ValueRef::Text(_) => {
                let ts: String = row.get(3)?;
                chrono::DateTime::parse_from_rfc3339(&ts)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .timestamp_millis()
                    .max(0) as u64
            }
            _ => row.get(3)?,
        },
    })
}

impl Queue {
    pub fn projects(&self) -> Result<Vec<Project>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        if self.store.desktop_projects {
            let mut stmt=conn.prepare("SELECT id,name,CAST(roots AS BLOB),updated_at FROM projects WHERE user_id=? ORDER BY name,id").map_err(database)?;
            return stmt
                .query_map([&self.user], project)
                .map_err(database)?
                .collect::<rusqlite::Result<_>>()
                .map_err(database);
        }
        let mut stmt=conn.prepare("SELECT id,name,roots,updated FROM projects WHERE app=? AND user=? AND agent=? ORDER BY name,id").map_err(database)?;
        stmt.query_map(params![self.app, self.user, self.agent], project)
            .map_err(database)?
            .collect::<rusqlite::Result<_>>()
            .map_err(database)
    }
    pub fn project(&self, id: &str) -> Result<Option<Project>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        if self.store.desktop_projects {
            return conn.query_row("SELECT id,name,CAST(roots AS BLOB),updated_at FROM projects WHERE user_id=? AND id=?",params![self.user,id],project).optional().map_err(database);
        }
        conn.query_row("SELECT id,name,roots,updated FROM projects WHERE app=? AND user=? AND agent=? AND id=?",
            params![self.app,self.user,self.agent,id],project).optional().map_err(database)
    }
    /// The host validates the roots under its file capabilities. The queue
    /// deliberately never opens paths and checks the binding again at claim.
    pub fn save_project(
        &self,
        id: Option<&str>,
        name: &str,
        roots: Vec<PathBuf>,
    ) -> Result<Project> {
        if !(1..=32).contains(&roots.len())
            || roots
                .iter()
                .any(|r| !r.is_absolute() || r.to_str().is_none())
        {
            return Err(Error::Input);
        }
        let name = if name.trim().is_empty() {
            roots[0]
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("workspace")
                .chars()
                .take(100)
                .collect()
        } else {
            name.trim().to_owned()
        };
        if name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(Error::Input);
        }
        let encoded = serde_json::to_vec(&roots).map_err(|_| Error::Input)?;
        if encoded.len() > 65536 {
            return Err(Error::Input);
        }
        let p = Project {
            id: id.map(str::to_owned).unwrap_or_else(new_id),
            name,
            roots,
            updated: now_ms(),
        };
        self.store.write(|tx|{
            let n=if self.store.desktop_projects{
                let stamp=chrono::DateTime::from_timestamp_millis(p.updated as i64).ok_or(Error::Storage)?.to_rfc3339_opts(chrono::SecondsFormat::Millis,true);
                let sql=if id.is_some(){
                    "UPDATE projects SET name=?3,roots=CAST(?4 AS TEXT),updated_at=?5 WHERE id=?1 AND user_id=?2"
                }else{
                    "INSERT INTO projects(id,user_id,name,roots,updated_at) VALUES(?,?,?,CAST(? AS TEXT),?)"
                };
                tx.execute(sql,params![p.id,self.user,p.name,encoded,stamp])
            }else if id.is_some(){
                tx.execute("UPDATE projects SET name=?5,roots=?6,updated=?7 WHERE app=?1 AND user=?2 AND agent=?3 AND id=?4",
                    params![self.app,self.user,self.agent,p.id,p.name,encoded,p.updated])
            }else{
                tx.execute("INSERT INTO projects(app,user,agent,id,name,roots,updated) VALUES(?,?,?,?,?,?,?)",
                    params![self.app,self.user,self.agent,p.id,p.name,encoded,p.updated])
            }.map_err(database)?;
            if n!=1{return Err(Error::Input)}
            Ok(p)
        })
    }
    pub fn delete_project(&self, id: &str) -> Result<bool> {
        self.store.write(|tx| {
            if self.store.desktop_projects {
                return Ok(tx
                    .execute(
                        "DELETE FROM projects WHERE user_id=? AND id=?",
                        params![self.user, id],
                    )
                    .map_err(database)?
                    == 1);
            }
            Ok(tx
                .execute(
                    "DELETE FROM projects WHERE app=? AND user=? AND agent=? AND id=?",
                    params![self.app, self.user, self.agent, id],
                )
                .map_err(database)?
                == 1)
        })
    }

    pub fn workspace(&self, sid: &str) -> Result<Option<Workspace>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let scope = scope_id(&conn, &self.scope(sid))?.ok_or(Error::Input)?;
        let row: Option<(String, Vec<u8>)> = conn
            .query_row(
                "SELECT project,roots FROM workspace_bindings WHERE scope=?",
                [scope],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(database)?;
        row.map(|(project, data)| {
            Ok(Workspace {
                project,
                roots: serde_json::from_slice(&data).map_err(|_| Error::Storage)?,
            })
        })
        .transpose()
    }
    pub(super) fn bind_project(
        &self,
        tx: &Transaction<'_>,
        scope: i64,
        new: bool,
        input: &Value,
    ) -> Result<()> {
        let id = input
            .get("projectId")
            .map(|v| v.as_str().ok_or(Error::Input))
            .transpose()?
            .unwrap_or_default()
            .trim();
        if id.is_empty() {
            if new && !self.fallback_roots.is_empty() {
                let data = serde_json::to_vec(&self.fallback_roots).map_err(|_| Error::Input)?;
                tx.execute(
                    "INSERT INTO workspace_bindings(scope,project,roots) VALUES(?,'',?)",
                    params![scope, data],
                )
                .map_err(database)?;
            }
            return Ok(());
        }
        if new && self.store.desktop_projects {
            let count=tx.execute("INSERT INTO workspace_bindings(scope,project,roots) SELECT ?,id,CAST(roots AS BLOB) FROM projects WHERE user_id=? AND id=?",params![scope,self.user,id]).map_err(database)?;
            if count != 1 {
                return Err(Error::Input);
            }
        } else if new {
            if tx
                .execute(
                    "INSERT INTO workspace_bindings(scope,project,roots)
                SELECT ?,id,roots FROM projects WHERE app=? AND user=? AND agent=? AND id=?",
                    params![scope, self.app, self.user, self.agent, id],
                )
                .map_err(database)?
                != 1
            {
                return Err(Error::Input);
            }
        } else {
            let matches: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workspace_bindings WHERE scope=? AND project=?)",
                    params![scope, id],
                    |r| r.get(0),
                )
                .map_err(database)?;
            if !matches {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
}
