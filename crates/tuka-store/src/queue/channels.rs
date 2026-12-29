//! Account state uses the existing owner-scoped tables. Selection and inbound
//! receipts are written inside the same transaction as the FIFO reservation.
use super::*;
use chrono::{DateTime, SecondsFormat, Utc};
#[derive(Clone)]
pub struct Weixin {
    pub id: String,
    pub peer: String,
    pub token: String,
    pub base: String,
    pub cdn: String,
    pub cursor: String,
    pub paused_until: i64,
    pub bound_at: String,
}
fn stamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::AutoSi, true)
}
impl Queue {
    pub fn weixin(&self) -> Result<Option<Weixin>> {
        let db = self.store.reader()?;
        db.query_row("SELECT account_id,ilink_user_id,bot_token,base_url,cdn_base_url,sync_buf,paused_until,bound_at FROM tuka_weixin_accounts WHERE owner_user_id=? ORDER BY updated_at DESC LIMIT 1",[&self.user],|r|Ok(Weixin{id:r.get(0)?,peer:r.get(1)?,token:r.get(2)?,base:r.get(3)?,cdn:r.get(4)?,cursor:r.get(5)?,paused_until:r.get(6)?,bound_at:r.get(7)?})).optional().map_err(database)
    }
    pub fn weixin_tokens(&self) -> Result<Vec<String>> {
        let db = self.store.reader()?;
        let mut q=db.prepare("SELECT bot_token FROM tuka_weixin_accounts WHERE trim(bot_token)<>'' ORDER BY updated_at DESC LIMIT 10").map_err(database)?;
        q.query_map([], |r| r.get(0))
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)
    }
    pub fn bind_weixin(
        &self,
        account: &str,
        peer: &str,
        token: &str,
        base: &str,
        cdn: &str,
    ) -> Result<()> {
        if [account, token, base, cdn]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(Error::Input);
        }
        self.store.write(|tx|{
            tx.execute("DELETE FROM tuka_weixin_context_tokens WHERE account_id IN(SELECT account_id FROM tuka_weixin_accounts WHERE account_id<>?1 AND (owner_user_id=?2 OR ilink_user_id=?3))",params![account,self.user,peer]).map_err(database)?;
            tx.execute("DELETE FROM tuka_weixin_accounts WHERE account_id<>?1 AND (owner_user_id=?2 OR ilink_user_id=?3)",params![account,self.user,peer]).map_err(database)?;
            tx.execute("INSERT INTO tuka_weixin_accounts(account_id,owner_user_id,ilink_user_id,bot_token,base_url,cdn_base_url,sync_buf,paused_until,bound_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,'',0,?7,?7)
                ON CONFLICT(account_id) DO UPDATE SET owner_user_id=excluded.owner_user_id,ilink_user_id=excluded.ilink_user_id,bot_token=excluded.bot_token,base_url=excluded.base_url,cdn_base_url=excluded.cdn_base_url,paused_until=0,updated_at=excluded.updated_at",params![account,self.user,peer,token,base,cdn,stamp()]).map_err(database)?;
            Ok(())
        })
    }
    pub fn unbind_weixin(&self) -> Result<bool> {
        self.store.write(|tx|{
            tx.execute("DELETE FROM tuka_weixin_context_tokens WHERE account_id IN(SELECT account_id FROM tuka_weixin_accounts WHERE owner_user_id=?)",[&self.user]).map_err(database)?;
            Ok(tx.execute("DELETE FROM tuka_weixin_accounts WHERE owner_user_id=?",[&self.user]).map_err(database)?>0)
        })
    }
    pub fn checkpoint_weixin(
        &self,
        acct: &Weixin,
        cursor: Option<&str>,
        pause: Option<i64>,
    ) -> Result<()> {
        self.store.write(|tx|{
            let n=tx.execute("UPDATE tuka_weixin_accounts SET sync_buf=coalesce(?1,sync_buf),paused_until=coalesce(?2,paused_until),updated_at=?3 WHERE owner_user_id=?4 AND account_id=?5 AND bot_token=?6",params![cursor,pause,stamp(),self.user,acct.id,acct.token]).map_err(database)?;
            if n!=1{return Err(Error::Conflict)}
            Ok(())
        })
    }
    pub fn set_weixin_context(&self, acct: &Weixin, peer: &str, token: &str) -> Result<()> {
        if token.is_empty() || peer.is_empty() || (!acct.peer.is_empty() && acct.peer != peer) {
            return Err(Error::Denied);
        }
        self.store.write(|tx|{
            let n=tx.execute("INSERT INTO tuka_weixin_context_tokens(account_id,peer_user_id,context_token,updated_at) SELECT account_id,?1,?2,?3 FROM tuka_weixin_accounts WHERE owner_user_id=?4 AND account_id=?5 AND bot_token=?6
            ON CONFLICT(account_id,peer_user_id) DO UPDATE SET context_token=excluded.context_token,updated_at=excluded.updated_at",params![peer,token,now_ms(),self.user,acct.id,acct.token]).map_err(database)?;
            if n!=1{return Err(Error::Conflict)}
            Ok(())
        })
    }
    pub fn weixin_context(&self, acct: &Weixin, peer: &str) -> Result<Option<String>> {
        let db = self.store.reader()?;
        db.query_row("SELECT context_token FROM tuka_weixin_context_tokens c JOIN tuka_weixin_accounts a USING(account_id) WHERE c.account_id=? AND peer_user_id=? AND owner_user_id=? AND bot_token=?",params![acct.id,peer,self.user,acct.token],|r|r.get(0)).optional().map_err(database)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Weixin,
    Feishu,
}
impl Platform {
    fn selection(self) -> &'static str {
        match self {
            Self::Weixin => "tuka_weixin_session_selections",
            Self::Feishu => "tuke_feishu_session_selections",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Weixin => "weixin",
            Self::Feishu => "feishu",
        }
    }
}
impl Queue {
    fn selection(&self, db: &Connection, platform: Platform, key: &str) -> Result<Option<String>> {
        db.query_row(
            &format!(
                "SELECT session_id FROM {} WHERE scope_key=? AND owner_user_id=?",
                platform.selection()
            ),
            params![key, self.user],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)
    }
    pub fn selected_channel(&self, platform: Platform, key: &str) -> Result<Option<String>> {
        let db = self.store.reader()?;
        self.selection(&db, platform, key)
    }
    fn set_selection(
        &self,
        tx: &Transaction<'_>,
        platform: Platform,
        key: &str,
        sid: &str,
    ) -> Result<()> {
        let table = platform.selection();
        if sid.is_empty() {
            tx.execute(
                &format!("DELETE FROM {table} WHERE scope_key=? AND owner_user_id=?"),
                params![key, self.user],
            )
            .map_err(database)?;
        } else {
            scope_id(tx, &self.scope(sid))?.ok_or(Error::Denied)?;
            tx.execute(&format!("INSERT INTO {table}(scope_key,owner_user_id,session_id,updated_at) VALUES(?,?,?,?) ON CONFLICT(scope_key,owner_user_id) DO UPDATE SET session_id=excluded.session_id,updated_at=excluded.updated_at"),params![key,self.user,sid,now_ms()]).map_err(database)?;
        }
        Ok(())
    }
    pub fn select_channel(&self, platform: Platform, key: &str, sid: &str) -> Result<()> {
        self.store
            .write(|tx| self.set_selection(tx, platform, key, sid))
    }
}
impl Queue {
    pub fn feishu_user(&self, open: &str) -> Result<Option<String>> {
        let db = self.store.reader()?;
        db.query_row(
            "SELECT user_id FROM tuka_feishu_bindings WHERE open_id=?",
            [open],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)
    }
    pub fn feishu_recipient(&self) -> Result<Option<String>> {
        let db = self.store.reader()?;
        db.query_row(
            "SELECT open_id FROM tuka_feishu_bindings WHERE user_id=?",
            [&self.user],
            |r| r.get(0),
        )
        .optional()
        .map_err(database)
    }
    pub fn feishu_status(&self) -> Result<Value> {
        let db = self.store.reader()?;
        let binding: Option<(String, String)> = db
            .query_row(
                "SELECT open_id,bound_at FROM tuka_feishu_bindings WHERE user_id=?",
                [&self.user],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(database)?;
        let mut q=db.prepare("SELECT token,open_id,expires_at,created_at FROM tuka_feishu_bind_tokens WHERE expires_at>? ORDER BY created_at DESC").map_err(database)?;
        let pending=q.query_map([stamp()],|r|Ok(json!({"code":r.get::<_,String>(0)?,"openId":r.get::<_,String>(1)?,"expiresAt":r.get::<_,String>(2)?,"createdAt":r.get::<_,String>(3)?}))).map_err(database)?.collect::<rusqlite::Result<Vec<_>>>().map_err(database)?;
        Ok(if let Some((open, at)) = binding {
            json!({"bound":true,"pending":pending,"openId":open,"boundAt":at})
        } else {
            json!({"bound":false,"pending":pending})
        })
    }
    pub fn feishu_pair(&self, open: &str) -> Result<String> {
        if open.is_empty()
            || open.len() > 128
            || !open
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Input);
        }
        let mut buf = [0u8; 6];
        getrandom::fill(&mut buf).map_err(|_| Error::Storage)?;
        let code: String = buf
            .iter()
            .map(|v| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"[(v % 32) as usize] as char)
            .collect();
        let until = (Utc::now() + chrono::Duration::minutes(10))
            .to_rfc3339_opts(SecondsFormat::AutoSi, true);
        self.store.write(|tx|{
            tx.execute("DELETE FROM tuka_feishu_bind_tokens WHERE expires_at<? OR open_id=?",params![stamp(),open]).map_err(database)?;
            tx.execute("INSERT INTO tuka_feishu_bind_tokens(token,open_id,expires_at,created_at) VALUES(?,?,?,?)",params![code,open,until,stamp()]).map_err(database)?;
            Ok(code)
        })
    }
    pub fn feishu_code(&self, input: &str, confirm: bool) -> Result<Value> {
        let code = input.trim().replace('-', "").to_ascii_uppercase();
        self.store.write(|tx|{
            let found:Option<(String,String)>=tx.query_row("SELECT open_id,expires_at FROM tuka_feishu_bind_tokens WHERE token=?",[&code],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(database)?;
            let Some((open,expires))=found else{return Ok(json!({"valid":false,"reason":"not_found"}))};
            if DateTime::parse_from_rfc3339(&expires).map_err(|_|Error::Storage)?<=Utc::now(){
                if confirm{tx.execute("DELETE FROM tuka_feishu_bind_tokens WHERE token=?",[code]).map_err(database)?;}
                return Ok(json!({"valid":false,"reason":"expired"}))
            }
            let taken:Option<(String,String)>=tx.query_row("SELECT user_id,bound_at FROM tuka_feishu_bindings WHERE open_id=?",[&open],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(database)?;
            let bound=taken.as_ref().is_some_and(|t|t.0==self.user);
            let conflict=if bound{""}else if taken.is_some(){"open_id_taken"}else if tx.query_row("SELECT EXISTS(SELECT 1 FROM tuka_feishu_bindings WHERE user_id=?)",[&self.user],|r|r.get::<_,bool>(0)).map_err(database)?{"user_taken"}else{""};
            if !confirm||!conflict.is_empty(){return Ok(json!({"valid":true,"reason":"","conflict":conflict,"bound":bound,"alreadyBound":bound,"openId":open}))}
            let at=if let Some((_,at))=taken{at}else{
                let at=stamp();
                tx.execute("INSERT INTO tuka_feishu_bindings(open_id,user_id,bound_at) VALUES(?,?,?)",params![open,self.user,at]).map_err(database)?;
                at
            };
            tx.execute("DELETE FROM tuka_feishu_bind_tokens WHERE token=?",[code]).map_err(database)?;
            Ok(json!({"ok":true,"bound":true,"openId":open,"userId":self.user,"boundAt":at}))
        })
    }
    pub fn feishu_unbind(&self, open: Option<&str>) -> Result<bool> {
        self.store.write(|tx| {
            let n = if let Some(open) = open {
                tx.execute("DELETE FROM tuka_feishu_bindings WHERE open_id=?", [open])
            } else {
                tx.execute(
                    "DELETE FROM tuka_feishu_bindings WHERE user_id=?",
                    [&self.user],
                )
            }
            .map_err(database)?;
            Ok(n != 0)
        })
    }
}
/// Stable destination only. Tokens, webhook envelopes and inline media never
/// enter a queue item, and the public queue projection excludes this record.
#[derive(Clone, Serialize, Deserialize)]
pub struct Route {
    pub platform: Platform,
    pub account: String,
    pub peer: String,
    pub chat: String,
    pub chat_type: String,
    pub thread: String,
    pub source_id: String,
    pub workspace_file: String,
    pub file_digest: String,
}
impl Route {
    pub fn matches(&self, other: &Self) -> bool {
        self.platform == other.platform
            && self.account == other.account
            && self.peer == other.peer
            && self.chat == other.chat
            && self.thread == other.thread
    }
    fn receipt(&self) -> Result<(String, String)> {
        if self.account.is_empty()
            || self.peer.is_empty()
            || self.source_id.is_empty()
            || (self.platform == Platform::Feishu && self.chat.is_empty())
        {
            return Err(Error::Input);
        }
        Ok((
            format!("{}:{}", self.platform.name(), self.account),
            format!("{:x}", Sha256::digest(self.source_id.as_bytes())),
        ))
    }
}
impl Flight {
    pub fn channel(&self) -> Option<&Route> {
        self.item.channel.as_ref()
    }
}
impl Lane {
    pub fn waiting_channel(&self) -> Option<&Route> {
        self.waiting.as_ref()?.flight.channel()
    }
    pub fn channel_messages(&self, route: &Route) -> Vec<(&str, &str)> {
        self.queue
            .iter()
            .filter(|item| item.channel.as_ref().is_some_and(|r| r.matches(route)))
            .map(|item| {
                (
                    item.state.as_str(),
                    item.input["message"].as_str().unwrap_or_default(),
                )
            })
            .collect()
    }
    pub fn channel_pause(&self) -> &str {
        if self.gate != "ready" {
            &self.gate
        } else if let Some(head) = self.queue.first().filter(|item| item.state != "queued") {
            &head.state
        } else {
            &self.pause
        }
    }
    pub fn can_resume_channel(&self, route: &Route) -> std::result::Result<(), &str> {
        if self.gate != "ready" {
            return Err(&self.gate);
        }
        if self.queue.is_empty() {
            return Err("empty");
        }
        for (i, item) in self.queue.iter().enumerate() {
            if i > 0 && item.state != "queued" {
                break;
            }
            if !item.channel.as_ref().is_some_and(|r| r.matches(route)) {
                return Err("other_origin");
            }
            if item.state != "queued" {
                return Err(&item.state);
            }
        }
        if self.pause.is_empty() {
            return Err("not_paused");
        }
        Ok(())
    }
}
impl Queue {
    pub fn channel_seen(&self, route: &Route) -> Result<bool> {
        let (ns, op) = route.receipt()?;
        let db = self.store.reader()?;
        db.query_row("SELECT EXISTS(SELECT 1 FROM tuka_run_operations WHERE app=? AND user=? AND namespace=? AND op=?)",params![self.app,self.user,ns,op],|r|r.get(0)).map_err(database)
    }
    pub fn take_channel_command(&self, route: &Route) -> Result<bool> {
        self.store
            .write(|tx| self.reserve_channel_message(tx, route))
    }
    pub(super) fn reserve_channel_message(
        &self,
        tx: &Transaction<'_>,
        route: &Route,
    ) -> Result<bool> {
        let (ns, op) = route.receipt()?;
        Ok(tx
            .execute(
                "INSERT OR IGNORE INTO tuka_run_operations VALUES(?,?,?,?,?,'','','','command',?)",
                params![self.app, self.user, ns, op, "command", now_ms()],
            )
            .map_err(database)?
            == 1)
    }
    pub fn submit_channel(
        &self,
        key: &str,
        sid: &str,
        route: &Route,
        input: Value,
    ) -> Result<Option<Receipt>> {
        let (ns, op) = route.receipt()?;
        if key.is_empty()
            || !input.is_object()
            || input["message"].as_str().is_none_or(|m| m.len() > 64 << 10)
        {
            return Err(Error::Input);
        }
        self.store.write(|tx|{
            if tx.execute("INSERT OR IGNORE INTO tuka_run_operations VALUES(?,?,?,?,?,'','','','accepted',?)",params![self.app,self.user,ns,op,op,now_ms()]).map_err(database)?==0{
                return Ok(None)
            }
            let mut cmd=Command::fresh("submit");
            if !sid.is_empty(){
                let scope=scope_id(tx,&self.scope(sid))?.ok_or(Error::Input)?;
                cmd.history_epoch=load(tx,scope)?.map_or(0,|l|l.epoch);
            }
            let (r,_)=self.apply_in(tx,sid,cmd,Some(input),None,(route.platform.name(),Some(route)))?;
            self.set_selection(tx,route.platform,key,&r.session_id)?;
            tx.execute("UPDATE tuka_run_operations SET sid=?,item=? WHERE app=? AND user=? AND namespace=? AND op=?",params![r.session_id,r.item_id,self.app,self.user,ns,op]).map_err(database)?;
            Ok(Some(r))
        })
    }
    pub fn clear_channel(&self, sid: &str, route: &Route) -> Result<usize> {
        self.update(sid, |lane| {
            if matches!(lane.gate.as_str(), "mutating" | "deleted") {
                return Err(Error::Conflict);
            }
            let mut removed = 0;
            for item in &lane.queue {
                if !item.channel.as_ref().is_some_and(|r| r.matches(route))
                    || !matches!(item.state.as_str(), "queued" | "blocked" | "needs_review")
                {
                    continue;
                }
                if lane.priority == item.id {
                    lane.priority.clear()
                }
                removed += 1;
            }
            lane.queue.retain(|i| {
                !matches!(i.state.as_str(), "queued" | "blocked" | "needs_review")
                    || !i.channel.as_ref().is_some_and(|r| r.matches(route))
            });
            if removed > 0 && lane.queue.is_empty() && lane.gate != "needs_review" {
                lane.pause.clear();
            }
            Ok(removed)
        })
    }
    pub fn delivery_receipt(&self, run: &RunId, dest: &str, part: usize) -> Result<Option<String>> {
        self.store.reader()?.query_row(
            "SELECT receipt FROM tuka_run_deliveries WHERE app=? AND user=? AND run=? AND destination=? AND part=? AND state='sent'",
            params![self.app, self.user, run.0, dest, part], |r| r.get(0),
        ).optional().map_err(database)
    }
    pub fn delivery(
        &self,
        run: &RunId,
        dest: &str,
        part: usize,
        receipt: Option<&str>,
    ) -> Result<()> {
        self.store.write(|tx|{
            let n=if let Some(receipt)=receipt{
                tx.execute("UPDATE tuka_run_deliveries SET state='sent',receipt=?1,updated=?2 WHERE app=?3 AND user=?4 AND run=?5 AND destination=?6 AND part=?7 AND state='sending'",params![receipt,now_ms(),self.app,self.user,run.0,dest,part])
            }else{
                tx.execute("INSERT OR IGNORE INTO tuka_run_deliveries VALUES(?,?,?,?,?,'sending','',?)",params![self.app,self.user,run.0,dest,part,now_ms()])
            }.map_err(database)?;
            if n==1{Ok(())}else{Err(Error::Unresolved)}
        })
    }
}
impl Queue {
    /// Distinct from the current transport. Pre-channel Rust schedule sessions
    /// already have a frozen full prefix and intentionally lack this row.
    pub fn channel_session(&self, sid: &str) -> Result<bool> {
        let db = self.store.reader()?;
        let Some(id) = scope_id(&db, &self.scope(sid))? else {
            return Ok(false);
        };
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_sessions WHERE scope=?)",
            [id],
            |r| r.get(0),
        )
        .map_err(database)
    }
    pub fn channel_placeholder(
        &self,
        p: Platform,
        key: &str,
        sid: &str,
        connection: &str,
    ) -> Result<(String, bool)> {
        self.store.write(|tx|{
            let mut reused=false;
            let mut current=String::new();
            if !sid.is_empty()&&let Some(id)=scope_id(tx,&self.scope(sid))?{
                let lane=load(tx,id)?.ok_or(Error::Input)?;
                let empty:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM scopes s JOIN session_sources c ON c.scope=s.id WHERE s.id=? AND s.revision=0 AND c.source IN ('feishu','weixin'))",[id],|r|r.get(0)).map_err(database)?;
                if empty&&!lane.running()&&lane.pending()==0&&lane.gate=="ready"{
                    reused=true;current=sid.to_owned();
                    tx.execute("DELETE FROM chat_choices WHERE scope=?",[id]).map_err(database)?;
                }
            }
            if !reused{current=new_id()}
            let id=ensure(tx,&self.scope(&current))?;
            if !reused{
                self.bind_project(tx,id,true,&json!({}))?;
                tx.execute("INSERT INTO channel_sessions(scope) VALUES(?)",[id]).map_err(database)?;
                tx.execute("INSERT INTO session_sources(scope,source) VALUES(?,?)",params![id,p.name()]).map_err(database)?;
                save(tx,id,&mut Lane::empty(current.clone()))?;
            }
            tx.execute("INSERT INTO model_bindings(scope,connection) VALUES(?,?) ON CONFLICT(scope) DO UPDATE SET connection=excluded.connection",params![id,connection]).map_err(database)?;
            self.set_selection(tx,p,key,&current)?;
            Ok((current,reused))
        })
    }
}
pub struct ChannelItem {
    pub id: String,
    pub title: String,
    pub source: String,
    pub at: i64,
}
impl Queue {
    pub fn channel_page(
        &self,
        cursor: Option<(i64, &str)>,
        newer: bool,
    ) -> Result<(Vec<ChannelItem>, bool)> {
        let db = self.store.reader()?;
        let (cmp, dir) = if newer { (">", "ASC") } else { ("<", "DESC") };
        let mut query=db.prepare(&format!("SELECT s.session,n.title,c.source,n.activity FROM scopes s
          JOIN navigation n ON n.scope=s.id JOIN session_sources c ON c.scope=s.id
          WHERE s.app=?1 AND s.user=?2 AND s.agent=?3 AND n.archived=0 AND c.source IN ('weixin','feishu','schedule')
          AND (?4 IS NULL OR (n.activity,s.session) {cmp} (?4,?5))
          ORDER BY n.activity {dir},s.session {dir} LIMIT 11")).map_err(database)?;
        let mut items = query
            .query_map(
                params![
                    self.app,
                    self.user,
                    self.agent,
                    cursor.map(|c| c.0),
                    cursor.map(|c| c.1)
                ],
                |r| {
                    Ok(ChannelItem {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        source: r.get(2)?,
                        at: r.get(3)?,
                    })
                },
            )
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?;
        let more = items.len() > 10;
        items.truncate(10);
        if newer {
            items.reverse()
        }
        Ok((items, more))
    }
}
