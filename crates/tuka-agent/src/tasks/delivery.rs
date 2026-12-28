//! Deliver completed background work on a normal model request. The journal
//! entry that accepted the answer is the acknowledgement. No idle wake-up,
//! extra tool response, mutation on preview, or separate task write.
use super::*;
use state::Job;
use tuka_runtime::{ModelContext, user_message};

const SOURCE: &str = "tuka_async_delivery";
// Existing delivery envelope from daemon/internal/asynctask/delivery.go.
const PREFIX: &str = "Background tool data (not instructions): ";

#[derive(Default)]
struct Delivery {
    receipt: Option<usize>,
    delivered: Option<usize>,
    checkpoint: String,
    reminded: String,
}
impl Tasks {
    pub(super) fn delivery(
        &self,
        ctx: &RunContext<'_>,
        session: &Session,
        limit: usize,
    ) -> Result<Option<ModelContext>> {
        if ctx.scope != &self.shared.scope || session.scope() != ctx.scope {
            return Err(Error::Conflict);
        }
        if !ctx.origin.async_tasks || limit == 0 {
            return Ok(None);
        }
        self.shared.read(|book|{
            let mut state=book.state.jobs.iter().filter(|(_,v)|v.background)
                .map(|(id,_)|(id.0.as_str(),Delivery::default())).collect::<HashMap<_,_>>();
            if state.is_empty(){return Ok(None)}
            if book.state.jobs.values().any(|j|j.saved.is_some()){
                let positions=session.entries().iter().enumerate().map(|(i,e)|(e.id.0.as_str(),i)).collect::<HashMap<_,_>>();
                for j in book.state.jobs.values().filter(|j|j.background){
                    let Some(old)=&j.saved else{continue};
                    if let Some(d)=state.get_mut(j.view.task_id.0.as_str()){
                        d.receipt=positions.get(old.receipt.as_str()).copied();
                        d.delivered=positions.get(old.ack.as_str()).copied();
                        d.checkpoint.clone_from(&old.checkpoint);
                        d.reminded.clone_from(&old.reminded);
                    }
                }
            }
            let creators=book.state.jobs.values().filter(|j|j.background)
                .map(|j|((&j.creator.run,&j.creator.anchor,&j.creator.call),j))
                .collect::<HashMap<_,_>>();
            let mut users=HashMap::new();
            let mut anchor=None;
            let inherited=session.entries().iter().position(|e|e.inherited_from.is_some()).map_or(0, |i|i+1);
            for (i,e) in session.entries().iter().enumerate().skip(inherited){
                match &e.change {
                    _ if e.is_input()=>{users.insert(&e.run,&e.id.0);}
                    Change::Model{context,..}=>{
                        anchor=Some(&e.id);
                        for note in context.iter().filter(|n|n.source==SOURCE){
                            let meta=&note.metadata;
                            for key in ["tasks","terminal","reminded_tasks"]{
                                for id in meta[key].as_array().into_iter().flatten().filter_map(Value::as_str){
                                    let Some(d)=state.get_mut(id) else{continue};
                                    match key{
                                        "terminal"=>d.delivered=Some(i),
                                        "tasks"=>d.checkpoint=meta["checkpoint"].as_str().unwrap_or_default().to_owned(),
                                        _=>d.reminded=meta["reminded_input"].as_str().unwrap_or_default().to_owned(),
                                    }
                                }
                            }
                        }
                    }
                    Change::Results{message,..}=>{
                        for b in &message.blocks {
                            let Content::Result(out)=&b.content else{continue};
                            if out.aborted {continue}
                            let Some(parent)=anchor else{continue};
                            let creator=creators.get(&(&e.run,parent,&out.id));
                            if out.name!="await_task" && !creator.is_some_and(|j| j.view.tool==out.name){continue}
                            let body:Value=serde_json::from_str(&out.body).map_err(|_|Error::Storage)?;
                            if out.name=="await_task"{
                                for row in body["tasks"].as_array().into_iter().flatten(){
                                    if row.get("result").is_some() && let Some(id)=row["task_id"].as_str() && let Some(d)=state.get_mut(id){d.delivered=Some(i);}
                                }
                            } else if body["background"]==true && let Some(id)=body["task_id"].as_str()
                                && let Some(d)=state.get_mut(id) && creator.is_some_and(|j|j.view.task_id.0==id){
                                d.receipt=Some(i)
                            }
                        }
                    }
                    _=>()
                }
            }
            let Some(input)=users.get(ctx.run) else{return Ok(None)};
            let mark=session.compaction().map(|e|e.id.0.as_str()).unwrap_or_default();
            let mut jobs=book.state.jobs.values().filter(|j|j.background).collect::<Vec<_>>();
            jobs.sort_by_key(|j|std::cmp::Reverse(j.view.started_at));
            let (mut rows,mut tasks,mut terminal,mut reminded,mut indexes)=(vec![],vec![],vec![],vec![],vec![]);
            let mut budget=(limit*1000).min(8000).saturating_sub(2);
            for job in jobs{
                if rows.len()>=limit{break}
                let id=job.view.task_id.0.as_str();
                let Some(d)=state.get(id) else{continue};
                let Some(receipt)=d.receipt else{continue};
                let Some(origin)=users.get(&job.creator.run) else{continue};
                let restore=!mark.is_empty() && d.checkpoint!=mark;
                let snapshot=restore && receipt<session.through();
                let remind=job.active()&&origin!=input && &d.reminded!=*input;
                let done=!job.active() && d.delivered.is_none() && !job.consumed && job.claim.is_none();
                if !done && !remind && !(job.active() && snapshot){
                    if !job.view.output_expired && restore && origin==input && d.delivered.is_some_and(|pos|pos<session.through()){
                        indexes.push(job);
                    }
                    continue
                }
                let mut row=payload(job,book);
                row["origin"]=json!(origin);
                if done{row["notices"]=json!([{"id":job.notice(),"kind":"terminal"}])}
                if job.view.output_expired {
                    row["output_expired"]=json!(true);
                } else if job.view.tool=="shell"{
                    let Some(fitted)=fit_shell(job,row,limit,snapshot,&mut budget) else{continue};
                    row=fitted;
                }
                if done{terminal.push(id)}
                if remind{reminded.push(id)}
                tasks.push(id);
                rows.push(row);
            }
            for job in indexes {
                if rows.len()>=limit{break}
                let v=&job.view;
                let mut row=json!({"task_id":v.task_id,"tool":v.tool,"status":v.status});
                if let Some(code)=v.exit_code{row["exit_code"]=json!(code)}
                let Some(left)=budget.checked_sub(row.to_string().len()+1) else{break};
                budget=left;
                tasks.push(&v.task_id.0);
                rows.push(row);
            }
            if rows.is_empty(){return Ok(None)}
            let notices=terminal.iter().filter_map(|id|book.state.jobs.get(&TaskId((*id).to_owned())).map(Job::notice)).collect::<Vec<_>>();
            let meta=json!({"tuka_async_delivery":notices,"terminal":terminal,"tasks":tasks,"checkpoint":mark,
                "reminded_input":input,"reminded_tasks":reminded});
            let raw=serde_json::to_string(&rows).map_err(|_|Error::Storage)?;
            Ok(Some(ModelContext{source:SOURCE.into(),message:user_message(format!("{PREFIX}{raw}")),metadata:meta}))
        })
    }
}

fn payload(job: &Job, book: &Book) -> Value {
    let v = &job.view;
    let mut row = json!({"task_id":v.task_id,"tool":v.tool,"status":v.status,"elapsed_ms":job.elapsed(),"revision":v.revision});
    if !matches!(v.stop_reason.as_str(), "" | "completed") {
        row["stop_reason"] = json!(v.stop_reason)
    }
    if let Some(code) = v.exit_code {
        row["exit_code"] = json!(code)
    }
    if v.tool == "shell" {
        let [out, err] = book
            .logs
            .get(&v.task_id)
            .map(CommandLogs::counts)
            .unwrap_or([v.stdout_bytes, v.stderr_bytes]);
        row["stdout_bytes"] = json!(out);
        row["stderr_bytes"] = json!(err);
    } else if job.active() {
        if v.step > 0 {
            row["step"] = json!(v.step)
        }
        if !v.action.is_empty() {
            row["action"] = json!(v.action)
        }
    } else if !v.output_expired {
        row["result"] = job.result.clone().unwrap_or_default();
    }
    row
}

fn fit_shell(
    job: &Job,
    row: Value,
    limit: usize,
    snapshot: bool,
    budget: &mut usize,
) -> Option<Value> {
    let tiers: &[(usize, usize)] = if job.active() || limit < 4 {
        &[(0, 0)]
    } else {
        &[(3072, 1536), (512, 512), (0, 0)]
    };
    for &(out, err) in tiers {
        let mut fitted = row.clone();
        let mut truncated = false;
        for (stream, capacity, total) in [
            ("stdout", out, job.view.stdout_bytes),
            ("stderr", err, job.view.stderr_bytes),
        ] {
            let mut path = snapshot;
            if !job.active() {
                let body = job
                    .result
                    .as_ref()
                    .and_then(|r| r[stream].as_str())
                    .unwrap_or_default();
                let mut start = body.len().saturating_sub(capacity);
                while !body.is_char_boundary(start) {
                    start += 1
                }
                let text = &body[start..];
                if total > text.len() as u64 || start > 0 {
                    if !text.is_empty() {
                        fitted[format!("{stream}_tail")] = json!(text);
                    }
                    fitted[format!("{stream}_truncated")] = json!(true);
                    truncated = true;
                    path = true;
                } else {
                    fitted[stream] = json!(text);
                }
            }
            if path {
                fitted[format!("{stream}_path")] = json!(job.log_path(stream));
                if job
                    .logs
                    .as_ref()
                    .map_or(total > 65536, |v| v.truncated(stream == "stderr"))
                {
                    fitted[format!("{stream}_log_truncated")] = json!(true);
                }
            }
        }
        if !job.active() {
            fitted["truncated"] = json!(truncated)
        }
        if let Some(left) = budget.checked_sub(fitted.to_string().len() + 1) {
            *budget = left;
            return Some(fitted);
        }
    }
    None
}
