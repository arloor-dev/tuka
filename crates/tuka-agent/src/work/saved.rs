//! Only a committed receipt makes a version available. Work can survive a
//! checkpoint whose model projection no longer includes the original call.
use super::*;
use std::collections::HashMap;
use tuka_runtime::Entry;

impl Catalog {
    pub(super) fn saved_work(&mut self, session: &Session) -> Result<()> {
        let mut calls = HashMap::new();
        for entry in session.entries() {
            let Change::Saved(saved) = &entry.change else {
                break;
            };
            if !saved.visible || saved.author != session.scope().agent {
                continue;
            }
            let Some(message) = &saved.message else {
                continue;
            };
            for b in &message.blocks {
                match &b.content {
                    Content::Call(c)
                        if matches!(c.name.as_str(), "write_artifact" | "update_todos") =>
                    {
                        calls.insert((&entry.run, &c.id, c.name.as_str()), c.arguments.as_str());
                    }
                    Content::Result(r)
                        if !r.aborted
                            && matches!(r.name.as_str(), "write_artifact" | "update_todos") =>
                    {
                        let args = calls.remove(&(&entry.run, &r.id, r.name.as_str()));
                        let Ok(body) = serde_json::from_str::<Value>(&r.body) else {
                            continue;
                        };
                        if !body["error"].is_null() {
                            continue;
                        }
                        if r.name == "update_todos" {
                            if let Some(List { todos }) =
                                args.and_then(|s| serde_json::from_str::<List>(s).ok())
                                && Self::todos(&todos).as_ref() == Ok(&body)
                            {
                                self.todos = todos
                            }
                            continue;
                        }
                        let Some(d) = &self.desktop else { continue };
                        let input = args.and_then(|s| serde_json::from_str::<Document>(s).ok());
                        if let Some(plan) = d.saved_plan(entry, &r.id, &body, input)? {
                            self.saved
                                .insert((entry.id.0.clone(), r.id.0.clone()), self.plans.len());
                            self.plans.push(plan);
                        }
                    }
                    _ => (),
                }
            }
        }
        Ok(())
    }
}
impl Desktop {
    fn saved_plan(
        &self,
        entry: &Entry,
        call: &CallId,
        receipt: &Value,
        doc: Option<Document>,
    ) -> Result<Option<Plan>> {
        let Some((actions, when)) = self.store.artifact_event(&self.owner, &entry.id.0)? else {
            return Ok(None);
        };
        let Some(rev) = receipt["revision"]
            .as_i64()
            .filter(|n| *n >= 0 && *n <= i32::MAX as i64)
        else {
            return Ok(None);
        };
        let delta = &actions["stateDelta"];
        let version = if let Some(id) = receipt["artifact_id"].as_str() {
            if receipt["type"] != PLAN
                || actions["artifactDelta"][format!("tuka-plan-{id}.md")] != rev
            {
                return Ok(None);
            }
            let Some(raw) = self.store.artifact_metadata(&self.owner, id, rev)? else {
                return Ok(None);
            };
            let Ok(v) = serde_json::from_str::<Version>(&raw) else {
                return Ok(None);
            };
            if v.artifact_id != id
                || v.revision != rev
                || v.kind != PLAN
                || v.file != receipt["file"]
                || v.sha256 != receipt["sha256"]
                || v.source != receipt["source"].as_str().unwrap_or_default()
            {
                return Ok(None);
            }
            v
        } else if let Some(raw) = delta["workArtifactVersionV1"].as_str() {
            let Ok(v) = serde_json::from_str::<Version>(raw) else {
                return Ok(None);
            };
            if v.revision < 1 || v.revision != rev || v.kind != PLAN {
                return Ok(None);
            }
            v
        } else {
            // Historic activeWorkV1 stored its plan in a session-state delta.
            // Use the original deterministic identities. Never restore approvals.
            let Some(raw) = delta["activeWorkV1"].as_str() else {
                return Ok(None);
            };
            let Ok(snapshot) = serde_json::from_str::<Value>(raw) else {
                return Ok(None);
            };
            let Some(work) = receipt["work_id"].as_str().filter(|id| !id.is_empty()) else {
                return Ok(None);
            };
            let Some(doc) = doc else { return Ok(None) };
            if rev < 1
                || snapshot["work_id"] != work
                || snapshot["plan_revision"] != rev
                || !matches!(doc.kind.trim(), "" | PLAN)
                || snapshot["plan"]["title"] != doc.title
                || snapshot["plan"]["content"] != doc.content
                || doc.content.is_empty()
                || doc.content.len() > 65536
                || doc.title.len() > 512
            {
                return Ok(None);
            }
            let id = Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("{}\0{work}\0{PLAN}", self.owner.session).as_bytes(),
            );
            let key = Uuid::new_v5(&id, format!("{}\0{}", entry.id.0, call.0).as_bytes());
            let mut plan = Plan {
                artifact_id: id.to_string(),
                revision: rev,
                kind: PLAN.into(),
                file: format!("{PLAN}-v{rev:04}-{key}.md"),
                title: doc.title,
                content: doc.content,
                summary: doc.summary,
                source: doc.source_path,
                version: None,
            };
            let mut v = plan.version(plan.file.clone(), plan.source.clone());
            v.created = when.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
            if self.files.read(&v).is_err() {
                let _ = self.files.stage(&v, &plan.markdown());
            }
            if self.files.commit(&v).is_err() {
                return Ok(None);
            }
            plan.version = Some(v);
            return Ok(Some(plan));
        };
        if self.files.path(&version).is_err() {
            return Ok(None);
        }
        let _ = self.files.commit(&version);
        let mut plan = Plan {
            artifact_id: version.artifact_id.clone(),
            revision: rev,
            kind: PLAN.into(),
            title: version.title.clone(),
            file: version.file.clone(),
            summary: version.summary.clone(),
            source: version.source.clone(),
            content: doc.map(|d| d.content).unwrap_or_default(),
            version: None,
        };
        if plan.digest() != version.sha256 {
            // Never publish a missing or externally edited file as the original.
            plan.content = match self.files.read(&version) {
                Ok((body, false)) => body,
                _ => String::new(),
            };
        }
        plan.version = Some(version);
        Ok(Some(plan))
    }
}
impl Work {
    pub fn project_saved(&self, event: &str, call: &str, body: &mut Value) {
        if let Some(m) = body.as_object_mut() {
            m.remove("approval");
            m.remove("file_path");
        }
        if !body["error"].is_null() {
            return;
        }
        let Ok(book) = self.book.lock() else { return };
        let Some(plan) = book
            .saved
            .get(&(event.to_owned(), call.to_owned()))
            .and_then(|i| book.plans.get(*i))
        else {
            if !body["artifact_id"].is_null() {
                *body = json!({"error":"工作产物文件不可用，请核对目标和版本"})
            }
            return;
        };
        if body["artifact_id"].is_null() && !body["work_id"].is_null() {
            body["artifact_id"] = json!(plan.artifact_id);
            body["file"] = json!(plan.file);
            if let Some(v) = &plan.version {
                body["sha256"] = json!(v.sha256)
            }
        }
        if let (Some(files), Some(v)) = (&self.exports, &plan.version)
            && let Ok((_, changed)) = files.read(v)
            && let Ok(path) = files.path(v)
            && path.to_str().and_then(|s| files.resolve(s).ok()).as_ref() == Some(v)
        {
            body["file_path"] = json!(path);
            if !changed {
                return;
            }
        }
        body["file_unavailable"] = json!(true)
    }
}
