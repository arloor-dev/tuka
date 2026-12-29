use serde_json::{Value, json};
use std::sync::Arc;
use tuka_agent::{
    CodingAgent,
    tasks::{Options, Tasks},
};
use tuka_runtime::{
    message::{Call, Content},
    *,
};
use tuka_tools::{CodingTools, skills::Sources};

struct Local {
    route: Route,
    parent: Scope,
}
fn call(name: &str, args: Value) -> Generation {
    Generation::answer(vec![
        Content::Call(Call {
            id: "reused".into(),
            name: name.into(),
            arguments: args.to_string(),
        })
        .into(),
    ])
}
fn output(r: &Request<'_>, index: usize) -> Value {
    let Content::Result(o) = &r.history[index].blocks[0].content else {
        panic!()
    };
    serde_json::from_str(&o.body).unwrap()
}
#[async_trait]
impl Model for Local {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        // Scheduling metadata must never alter the model-visible tool list.
        assert_eq!(
            r.prefix.declarations_hash()?,
            if r.prefix.tools[0].name == "Read" {
                "6f3ba4750bdbb0cb751b48843a40c382346de7c62fff38f592d3570675e65801"
            } else {
                "406f4f277fdc0fed88e1f9143df5fc66bec8e37c1bb3b7c8ace0a7efe27d6be6"
            }
        );
        if r.prefix.tools[0].name == "Read" {
            assert_ne!(r.cache_key, self.parent.cache_key("test")?);
            assert_eq!(r.prefix.tools.len(), 6);
            if r.history.len() == 1 {
                return Ok(call("Write", json!({"path":"result","content":"ok"})));
            }
            assert_eq!(output(r, 2)["bytes_written"], 2);
            return Ok(Generation::answer(vec![
                Content::Text("child done".into()).into(),
            ]));
        }
        assert_eq!(r.cache_key, self.parent.cache_key("test")?);
        let n = r.history.len();
        if n == 1 {
            return Ok(call("coding_agent", json!({"task":"create result"})));
        }
        let initial = output(r, 2);
        if !initial["error"].is_null() {
            assert_eq!(initial["error"], "permission denied");
            return Ok(Generation::answer(vec![
                Content::Text("denied".into()).into(),
            ]));
        }
        // No background argument was supplied. The next model turn should
        // already have a receipt and be able to choose when to await it.
        assert_eq!(initial["background"], true);
        assert_eq!(initial["completed"], false);
        let id = initial["task_id"].as_str().unwrap();
        assert_eq!(initial["subagent_session_id"], id);
        let args = json!({"task_ids":[id],"timeout_seconds":3});
        if n == 3 {
            return Ok(call("await_task", args));
        }
        if n == 5 {
            assert_eq!(output(r, 4)["tasks"][0]["result"]["summary"], "child done");
            return Ok(call("await_task", args));
        }
        assert_eq!(output(r, 6)["tasks"][0]["already_delivered"], true);
        assert!(output(r, 6)["tasks"][0].get("result").is_none());
        Ok(Generation::answer(vec![
            Content::Text("finished".into()).into(),
        ]))
    }
}
#[tokio::test]
async fn authorized_child_isolated_progress_and_single_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let snap = Sources {
        roots: vec![root.clone()],
        ..Default::default()
    }
    .freeze(None, "")
    .unwrap();
    let scope = Scope {
        app: "tuka".into(),
        user: "u".into(),
        agent: "main".into(),
        session: "one".into(),
    };
    let model = Arc::new(Local {
        route: Route {
            provider: "local".into(),
            model: "test".into(),
            signed_parts: false,
        },
        parent: scope.clone(),
    });
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(tuka_store::Store::open(db.path().join("private"), None).unwrap());
    let queue = tuka_store::queue::Queue::new(store.clone(), &scope.app, &scope.user, &scope.agent)
        .unwrap();
    let mut session = Session::open(scope.clone(), store.clone()).unwrap();
    let mut registry = Registry::default();
    let child = CodingAgent::new(model.clone(), CodingTools::new(&root), &snap, false, 4).unwrap();
    let tasks = Tasks::open(
        &session,
        child,
        Options {
            records: Some(store.clone()),
            sessions: Some(store.clone()),
            permissions: Permissions {
                write: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    tasks.register_coding(&mut registry).unwrap();
    tasks.register_controls(&mut registry).unwrap();
    let agent = Agent::new(Config::new("main", vec![]), model, registry).unwrap();
    let permissions = Permissions {
        delegate: true,
        ..Default::default()
    };
    let mut turn = Turn::new(user_message("/coding create result"), &permissions);
    turn.origin.plan = true;
    turn.origin.coding_requested = true;
    turn.origin.async_tasks = true;
    let denied = agent.run(&mut Session::new(scope).unwrap(), turn).await;
    assert_eq!(denied.answer, "denied");
    assert!(tasks.list().unwrap().is_empty());
    let mut turn = Turn::new(user_message("/coding create result"), &permissions);
    turn.origin.coding_requested = true;
    turn.origin.async_tasks = true;
    let report = agent.run(&mut session, turn).await;
    assert_eq!(report.answer, "finished");
    assert_eq!(std::fs::read(root.join("result")).unwrap(), b"ok");
    tasks.shutdown().await.unwrap();
    let view = tasks.list().unwrap();
    assert_eq!(
        (view.len(), view[0].step, view[0].status.as_str()),
        (1, 1, "succeeded")
    );
    let updates = tasks
        .subagent_updates(&[
            view[0].task_id.clone(),
            tuka_runtime::message::TaskId("unknown".into()),
        ])
        .unwrap();
    assert_eq!(updates[0]["completed"], true);
    assert_eq!(updates[0]["result"]["summary"], "child done");
    assert_eq!(
        updates[0]["result"]["step_records"][0]["action"],
        "Write result"
    );
    assert_eq!(updates[1]["status"], "expired");

    // No wall-clock waiting. Eviction must never depend on a profile
    // staying loaded or delete the conversation's child session.
    let mut retention = tuka_agent::tasks::Retention::default();
    let day = 86_400_000;
    let at = view[0].finished_at.unwrap();
    let id = &view[0].task_id;
    let plan = |r: &mut tuka_agent::tasks::Retention, ts| {
        r.plan(&queue, &store, ts).unwrap().pop().unwrap()
    };
    let stale = plan(&mut retention, at + 8 * day);
    plan(&mut retention, at + day + 1)
        .apply(&*store, Some(&tasks))
        .unwrap();
    let out = tasks.output(id, "stdout").unwrap();
    assert!(out.view.output_expired && out.result.is_none());
    assert_eq!(stale.apply(&*store, Some(&tasks)), Err(Error::Conflict));
    plan(&mut retention, at + 8 * day)
        .apply(&*store, Some(&tasks))
        .unwrap();
    assert!(tasks.list().unwrap().is_empty());
    assert_eq!(&tasks.child(id).unwrap().task_id, id);
    assert_eq!(
        tasks.retirement(&[]).unwrap().unwrap().children[0].session,
        id.0
    );
    assert_eq!(
        session
            .entries()
            .iter()
            .flat_map(|entry| entry.calls())
            .count(),
        3
    );
}
