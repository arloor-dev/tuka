//! Occurrences and FIFO reservations share the writer. A late result may
//! finish its own occurrence, but cannot overwrite the latest task status.
use super::*;
use chrono::{DateTime, Datelike, Duration, LocalResult, Offset, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;

#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Draft {
    pub name: String,
    pub prompt: String,
    pub schedule_kind: String,
    pub time_of_day: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekday: Option<i32>,
    pub timezone: String,
    pub enabled: Option<bool>,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: i64,
    #[serde(flatten)]
    pub draft: Draft,
    pub schedule_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_session_id: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_occurrences: Vec<Pending>,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub occurrence_id: String,
    pub session_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pause_reason: String,
}
fn stamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Nanos, true)
}
impl Draft {
    fn hm(&self) -> Option<(u32, u32)> {
        let (h, m) = self.time_of_day.split_once(':')?;
        if !(1..=2).contains(&h.len())
            || m.len() != 2
            || !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let hm = (h.parse().ok()?, m.parse().ok()?);
        (hm.0 < 24 && hm.1 < 60).then_some(hm)
    }
    pub fn normalize(&mut self, create: bool) -> std::result::Result<(), &'static str> {
        for s in [
            &mut self.name,
            &mut self.prompt,
            &mut self.schedule_kind,
            &mut self.time_of_day,
            &mut self.timezone,
        ] {
            *s = s.trim().into();
        }
        if self.name.is_empty() {
            return Err("请填写任务名称");
        }
        if self.name.chars().count() > 40 {
            return Err("任务名称不能超过 40 个字符");
        }
        if self.prompt.is_empty() {
            return Err("请填写任务指令");
        }
        if self.prompt.chars().count() > 8000 {
            return Err("任务指令不能超过 8000 个字符");
        }
        if !matches!(self.schedule_kind.as_str(), "daily" | "weekdays" | "weekly") {
            return Err("调度类型必须是 daily、weekdays 或 weekly");
        }
        if self.hm().is_none() {
            return Err("时间必须是 HH:MM");
        }
        if self.schedule_kind == "weekly" {
            if self.weekday.is_none() {
                return Err("每周任务需要选择星期");
            }
            if !matches!(self.weekday, Some(0..=6)) {
                return Err("星期必须是 0（周日）到 6（周六）");
            }
        } else {
            self.weekday = None
        }
        if self.timezone.is_empty() {
            self.timezone = "Asia/Shanghai".into()
        }
        if self.timezone.parse::<Tz>().is_err() {
            return Err("时区无效");
        }
        self.enabled.get_or_insert(create);
        Ok(())
    }
    fn label(&self) -> String {
        let prefix = match self.schedule_kind.as_str() {
            "weekdays" => "每个工作日",
            "weekly" => [
                "每周日",
                "每周一",
                "每周二",
                "每周三",
                "每周四",
                "每周五",
                "每周六",
            ]
            .get(self.weekday.unwrap_or(-1) as usize)
            .unwrap_or(&"每周"),
            _ => "每天",
        };
        format!("{prefix} {}", self.time_of_day)
    }
    pub fn next(&self, after: DateTime<Utc>) -> Result<DateTime<Utc>> {
        let zone = self.timezone.parse::<Tz>().map_err(|_| Error::Input)?;
        let (h, m) = self.hm().ok_or(Error::Input)?;
        let mut day = after.with_timezone(&zone).date_naive();
        for _ in 0..=7 {
            let dow = day.weekday().num_days_from_sunday() as i32;
            if match self.schedule_kind.as_str() {
                "daily" => true,
                "weekdays" => (1..=5).contains(&dow),
                "weekly" => Some(dow) == self.weekday,
                _ => return Err(Error::Input),
            } {
                let civil = day.and_hms_opt(h, m, 0).ok_or(Error::Input)?;
                let instant = match zone.from_local_datetime(&civil) {
                    LocalResult::Single(t) => t.to_utc(),
                    _ => {
                        // Resolve gaps and overlaps like time.Date: first use
                        // the offset at that wall-clock reading in UTC, then
                        // use the offset in force at the resulting instant.
                        let a = zone.offset_from_utc_datetime(&civil).fix();
                        let b = zone.offset_from_utc_datetime(&(civil - a)).fix();
                        (civil - b).and_utc()
                    }
                };
                if instant > after {
                    return Ok(instant);
                }
            }
            day = day.succ_opt().ok_or(Error::Input)?;
        }
        Err(Error::Input)
    }
}
const SELECT: &str = "SELECT id,name,prompt,schedule_kind,time_of_day,weekday,timezone,enabled,last_run_at,next_run_at,last_status,last_error,last_session_id,created_at,updated_at FROM tuka_scheduled_tasks WHERE user_id=?1";
fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let draft = Draft {
        name: row.get(1)?,
        prompt: row.get(2)?,
        schedule_kind: row.get(3)?,
        time_of_day: row.get(4)?,
        weekday: row.get(5)?,
        timezone: row.get(6)?,
        enabled: row.get(7)?,
    };
    Ok(Task {
        id: row.get(0)?,
        schedule_label: draft.label(),
        draft,
        last_run_at: row.get(8)?,
        next_run_at: row.get(9)?,
        last_status: row.get(10)?,
        last_error: row.get(11)?,
        last_session_id: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        pending_occurrences: vec![],
    })
}
fn task(db: &Connection, user: &str, id: i64) -> Result<Task> {
    db.query_row(&format!("{SELECT} AND id=?2"), params![user, id], from_row)
        .optional()
        .map_err(database)?
        .ok_or(Error::Input)
}
impl Queue {
    fn occurrences(&self, db: &Connection, t: &mut Task) -> Result<()> {
        let mut query=db.prepare("SELECT occurrence,sid FROM tuka_schedule_occurrences WHERE owner=? AND task=? AND status='running' ORDER BY rowid").map_err(database)?;
        let rows = query
            .query_map(params![self.user, t.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(database)?;
        for row in rows {
            let (occurrence_id, session_id) = row.map_err(database)?;
            let Some(id) = scope_id(db, &self.scope(&session_id))? else {
                continue;
            };
            let Some(lane) = load(db, id)? else { continue };
            let state = if let Some(active) = lane.active.filter(|v| v.source() == "schedule") {
                active.phase
            } else if let Some(waiting) = lane.waiting.filter(|w| w.flight.source() == "schedule") {
                waiting.flight.item.state
            } else if let Some(item) = lane.queue.iter().find(|i| i.origin == "schedule") {
                item.state.clone()
            } else {
                continue;
            };
            t.pending_occurrences.push(Pending {
                occurrence_id,
                session_id,
                state,
                pause_reason: lane.pause,
            });
        }
        Ok(())
    }
    pub fn schedules(&self) -> Result<Vec<Task>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let mut q = conn
            .prepare(&format!("{SELECT} ORDER BY created_at DESC,id DESC"))
            .map_err(database)?;
        let mut list = q
            .query_map([&self.user], from_row)
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?;
        for t in &mut list {
            self.occurrences(&conn, t)?
        }
        Ok(list)
    }
    pub fn schedule(&self, id: i64) -> Result<Task> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        let mut t = task(&conn, &self.user, id)?;
        self.occurrences(&conn, &mut t)?;
        Ok(t)
    }
    pub fn save_schedule(&self, id: Option<i64>, mut draft: Draft) -> Result<Task> {
        draft.normalize(id.is_none()).map_err(|_| Error::Input)?;
        let now = Utc::now();
        let next = stamp(draft.next(now)?);
        let at = stamp(now);
        self.store.write(|tx|{
            let id=if let Some(id)=id {
                let n=tx.execute("UPDATE tuka_scheduled_tasks SET name=?1,prompt=?2,schedule_kind=?3,time_of_day=?4,weekday=?5,timezone=?6,enabled=?7,next_run_at=?8,updated_at=?9 WHERE user_id=?10 AND id=?11",params![draft.name,draft.prompt,draft.schedule_kind,draft.time_of_day,draft.weekday,draft.timezone,draft.enabled,next,at,self.user,id]).map_err(database)?;
                if n==0{return Err(Error::Input)}
                id
            }else{
                let n:u64=tx.query_row("SELECT count(*) FROM tuka_scheduled_tasks WHERE user_id=?",[&self.user],|r|r.get(0)).map_err(database)?;
                if n>=20{return Err(Error::Conflict)}
                tx.execute("INSERT INTO tuka_scheduled_tasks(name,prompt,schedule_kind,time_of_day,weekday,timezone,enabled,next_run_at,updated_at,user_id,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?9)",params![draft.name,draft.prompt,draft.schedule_kind,draft.time_of_day,draft.weekday,draft.timezone,draft.enabled,next,at,self.user]).map_err(database)?;
                tx.last_insert_rowid()
            };
            let mut t=task(tx,&self.user,id)?;
            self.occurrences(tx,&mut t)?;Ok(t)
        })
    }
    pub fn delete_schedule(&self, id: i64) -> Result<Vec<String>> {
        self.store.write(|tx|{
            let mut t=task(tx,&self.user,id)?;
            self.occurrences(tx,&mut t)?;
            let mut cancelled=vec![];
            for p in t.pending_occurrences{
                let Some(scope)=scope_id(tx,&self.scope(&p.session_id))?else{continue};
                let Some(mut lane)=load(tx,scope)?else{continue};
                let Some(i)=lane.queue.iter().position(|i|i.origin=="schedule"&&matches!(i.state.as_str(),"queued"|"blocked"))else{continue};
                let removed=lane.queue.remove(i);
                if lane.priority==removed.id{lane.priority.clear()}
                save(tx,scope,&mut lane)?;
                tx.execute("UPDATE tuka_schedule_occurrences SET status='skipped' WHERE occurrence=? AND owner=? AND task=? AND status='running'",params![p.occurrence_id,self.user,id]).map_err(database)?;
                cancelled.push(p.session_id);
            }
            if tx.execute("DELETE FROM tuka_scheduled_tasks WHERE user_id=? AND id=?",params![self.user,id]).map_err(database)?!=1{return Err(Error::Input)}
            Ok(cancelled)
        })
    }
    /// Manual starts ignore `enabled`. The timer advances only on automatic starts.
    pub fn claim_schedules(
        &self,
        manual: Option<i64>,
        now: DateTime<Utc>,
        model: &str,
    ) -> Result<Vec<Task>> {
        let at = stamp(now);
        let stale = stamp(now - Duration::minutes(20));
        self.store.write(|tx|{
            let mut pending=if let Some(id)=manual{
                let t=task(tx,&self.user,id)?;
                if t.last_status=="running"&&t.last_run_at.as_ref().is_some_and(|s|s>=&stale){return Err(Error::Conflict)}
                vec![t]
            }else{
                let mut q=tx.prepare(&format!("{SELECT} AND enabled=1 AND next_run_at<=?2 AND (last_status!='running' OR last_run_at IS NULL OR last_run_at<?3) ORDER BY next_run_at,id LIMIT 2")).map_err(database)?;
                q.query_map(params![self.user,at,stale],from_row).map_err(database)?.collect::<rusqlite::Result<Vec<_>>>().map_err(database)?
            };
            for t in &mut pending{
                if manual.is_none(){t.next_run_at=Some(stamp(t.draft.next(now)?));}
                let draft=&t.draft;
                let zone=draft.timezone.parse::<Tz>().map_err(|_|Error::Input)?;
                let title=format!("{} {}",draft.name,now.with_timezone(&zone).format("%m-%d %H"));
                let occurrence_id=new_id();
                // Same user-message wrapper used by the local and Feishu runners.
                let prompt=format!("这是定时任务「{}」的自动执行。请按下面的指令完成，并把结果整理成清晰易读的 Markdown。\n\n{}",draft.name,draft.prompt);
                let cmd=Command{operation_id:format!("schedule:{occurrence_id}"),..Command::fresh("submit")};
                let input=json!({"message":prompt,"model":model});
                let (receipt,new)=self.apply_in(tx,"",cmd,Some(input),None,("schedule",None))?;
                if !new{return Err(Error::Conflict)}
                let session_id=receipt.session_id;
                let scope=scope_id(tx,&self.scope(&session_id))?.ok_or(Error::Storage)?;
                tx.execute("UPDATE navigation SET title=?,renamed=1 WHERE scope=?",params![title,scope]).map_err(database)?;
                tx.execute("UPDATE tuka_scheduled_tasks SET last_run_at=?1,next_run_at=?2,last_status='running',last_error='',updated_at=?1 WHERE user_id=?3 AND id=?4",params![at,t.next_run_at,self.user,t.id]).map_err(database)?;
                tx.execute("INSERT INTO tuka_schedule_occurrences(occurrence,owner,task,at,status,sid) VALUES(?,?,?,?,'running',?)",params![occurrence_id,self.user,t.id,at,session_id]).map_err(database)?;
                t.updated_at=at.clone();t.last_run_at=Some(at.clone());t.last_error.clear();t.last_status="running".into();
                t.pending_occurrences.push(Pending{occurrence_id,session_id,state:"queued".into(),pause_reason:String::new()});
            }
            Ok(pending)
        })
    }
    pub fn scheduled(&self, sid: &str) -> Result<Option<(String, i64)>> {
        let conn = self.store.conn.lock().map_err(|_| Error::Storage)?;
        conn.query_row("SELECT occurrence,task FROM tuka_schedule_occurrences WHERE owner=? AND sid=? ORDER BY rowid DESC LIMIT 1",params![self.user,sid],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(database)
    }
}
pub(super) fn settle(
    tx: &Transaction<'_>,
    user: &str,
    sid: &str,
    status: &str,
    err: &str,
) -> Result<Option<Value>> {
    let active:Option<(String,i64,String)>=tx.query_row("SELECT o.occurrence,o.task,coalesce(t.name,'') FROM tuka_schedule_occurrences o LEFT JOIN tuka_scheduled_tasks t ON t.user_id=o.owner AND t.id=o.task WHERE o.owner=? AND o.sid=? AND o.status='running' ORDER BY o.rowid DESC LIMIT 1",params![user,sid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(database)?;
    let Some((occurrence, id, name)) = active else {
        return Ok(None);
    };
    tx.execute("UPDATE tuka_schedule_occurrences SET status=? WHERE occurrence=? AND owner=? AND status='running'",params![status,occurrence,user]).map_err(database)?;
    let err = err.chars().take(1024).collect::<String>();
    tx.execute("UPDATE tuka_scheduled_tasks SET last_status=?1,last_error=?2,last_session_id=CASE WHEN ?1='skipped' THEN last_session_id ELSE ?3 END,updated_at=?4
      WHERE user_id=?5 AND id=?6 AND ?7=(SELECT occurrence FROM tuka_schedule_occurrences WHERE owner=?5 AND task=?6 ORDER BY rowid DESC LIMIT 1)",params![status,err,sid,stamp(Utc::now()),user,id,occurrence]).map_err(database)?;
    Ok(Some(
        json!({"taskId":id,"name":name,"status":status,"sessionId":sid,"error":err}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn due_claim_is_atomic_and_late_finish_cannot_replace_newer_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("data"), None).unwrap());
        let q = Queue::new(store.clone(), "tuka", "local", "agent").unwrap();
        let t = q
            .save_schedule(
                None,
                Draft {
                    name: " morning ".into(),
                    prompt: "test".into(),
                    schedule_kind: "weekdays".into(),
                    time_of_day: "10:00".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let fri = DateTime::parse_from_rfc3339("2027-01-08T10:00:00+08:00")
            .unwrap()
            .to_utc();
        assert_eq!(t.draft.next(fri).unwrap(), fri + Duration::days(3));
        let at = DateTime::parse_from_rfc3339(t.next_run_at.as_ref().unwrap())
            .unwrap()
            .to_utc();
        let first = q.claim_schedules(None, at, "model").unwrap().pop().unwrap();
        let sid = &first.pending_occurrences[0].session_id;
        assert_eq!(q.source(sid).unwrap(), "schedule");
        assert!(q.claim_schedules(None, at, "model").unwrap().is_empty());
        assert!(matches!(
            q.claim_schedules(Some(t.id), at, "model"),
            Err(Error::Conflict)
        ));
        let lane = q.lane(sid).unwrap();
        let mut edit = Command::fresh("begin_edit");
        edit.item_id = lane.queue[0].id.clone();
        edit.item_version = 1;
        edit.expected_revision = lane.revision;
        assert!(matches!(q.act(sid, edit), Err(Error::Denied)));
        let a = q.claim(sid).unwrap().unwrap();
        let newer = q
            .claim_schedules(Some(t.id), at + Duration::minutes(21), "model")
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(first.next_run_at, newer.next_run_at);
        let session = Session::open(q.scope(sid), store).unwrap();
        q.finish(&session, &a.run, &Stop::Failed(Error::Timeout))
            .unwrap();
        assert_eq!(q.schedule(t.id).unwrap().last_status, "running");
        let newer_sid = &newer.pending_occurrences[0].session_id;
        let lane = q.lane(newer_sid).unwrap();
        let mut remove = Command::fresh("remove");
        remove.item_id = lane.queue[0].id.clone();
        remove.item_version = 1;
        remove.expected_revision = lane.revision;
        q.act(newer_sid, remove).unwrap();
        assert_eq!(q.schedule(t.id).unwrap().last_status, "skipped");
        assert!(q.schedule(t.id).unwrap().pending_occurrences.is_empty());
        assert!(q.claim(newer_sid).unwrap().is_none());
    }
}
