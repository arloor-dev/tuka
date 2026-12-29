//! Synthetic controller profiles. No real browser, desktop or provider.
#![cfg(any(target_os = "macos", windows))]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Barrier;
use tuka_agent::main_agent::{APP, AgentRoute, Local, MainAgent, PRIMARY};
use tuka_runtime::{
    message::{Block, Call, Content},
    *,
};
use tuka_store::Store;
use tuka_tools::{
    control::{Controllers, Device},
    skills::Sources,
};

struct Probes {
    sync: Barrier,
    detached: Barrier,
    keys: Mutex<HashSet<String>>,
}
struct Driver {
    route: Route,
    calls: AtomicUsize,
    probes: Arc<Probes>,
}
fn call(id: &str, name: &str, args: Value) -> Block {
    Content::Call(Call {
        id: id.into(),
        name: name.into(),
        arguments: args.to_string(),
    })
    .into()
}
fn results(r: &Request<'_>) -> Vec<Value> {
    r.history
        .last()
        .unwrap()
        .blocks
        .iter()
        .map(|b| {
            let Content::Result(o) = &b.content else {
                panic!("expected tool output")
            };
            serde_json::from_str(&o.body).unwrap()
        })
        .collect()
}
#[async_trait]
impl Model for Driver {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let name = self.route.provider.as_str();
        // Frozen with this same synthetic manifest on the pre-refactor build.
        assert_eq!(
            r.prefix.declarations_hash()?,
            match name {
                "browser" => "2c1998fd2b30ccf5719c6a152f9be999c09869b6fe746e35bac1b59ed17eaa4f",
                "computer" => "5dfb9c33ffd1d802460e74d0bec135b890d7271fbbcb3d03d0aa2897c977ed63",
                "parent" => "756e0fd54fa855b336247fabeef8dc504be3a06c1d258c298a319c30efbc35a6",
                _ => panic!("unexpected connection"),
            }
        );
        if name != "parent" {
            assert_eq!(r.history.len(), 1);
            assert_eq!(
                r.prefix.tools[0].name,
                if name == "browser" {
                    "agent_browser"
                } else {
                    "computer_ctl"
                }
            );
            assert!(
                !serde_json::to_string(&r.history)
                    .unwrap()
                    .contains("parent only")
            );
            assert!(self.probes.keys.lock().unwrap().insert(r.cache_key.into()));
            if n == 0 {
                self.probes.sync.wait().await;
            } else {
                self.probes.detached.wait().await;
            }
            return Ok(Generation::answer(vec![
                Content::Text(format!("{name} {n}")).into(),
            ]));
        }
        let batch = |async_mode: bool| {
            ["browser", "computer"]
                .map(|name| {
                    let mut args = json!({"task":"fixture"});
                    if async_mode {
                        args["background"] = json!(true);
                    }
                    call(name, &format!("{name}_agent"), args)
                })
                .to_vec()
        };
        Ok(Generation::answer(match n {
            0 => batch(false),
            1 => {
                let rows = results(r);
                assert_eq!(rows[0]["summary"], "browser 0");
                assert_eq!(rows[1]["summary"], "computer 0");
                batch(true)
            }
            2 => {
                let rows = results(r);
                assert!(
                    rows.iter()
                        .all(|v| v["background"] == true && v["completed"] == false)
                );
                let ids = rows
                    .iter()
                    .map(|v| v["task_id"].clone())
                    .collect::<Vec<_>>();
                // Requires both detached children and the parent to be live.
                self.probes.detached.wait().await;
                vec![call(
                    "wait",
                    "await_task",
                    json!({"task_ids":ids,"wait_for":"all","timeout_seconds":3}),
                )]
            }
            3 => {
                let rows = results(r);
                for (i, expected) in ["browser 1", "computer 1"].into_iter().enumerate() {
                    let item = &rows[0]["tasks"][i];
                    assert_eq!(item["result"]["summary"], expected);
                    assert!(item["result"].get("profile").is_none());
                }
                vec![Content::Text("done".into()).into()]
            }
            4 => batch(false),
            5 => {
                assert!(results(r).iter().all(|o| o["error"] == "permission denied"));
                vec![Content::Text("revoked".into()).into()]
            }
            _ => panic!("unexpected call"),
        }))
    }
}

#[tokio::test]
async fn controllers_use_isolated_routes_and_overlap_before_and_after_detaching() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let binary = root.join("fixture");
    let data = b"inert driver";
    fs::write(&binary, data).unwrap();
    let hash = format!("{:x}", Sha256::digest(data));
    let manifest=json!({
        "browser":{"binary":binary,"sha256":hash,"browser":"edge","profile":"Default","session":"test","cdpPort":4567,"calls":[["snapshot"]]},
        "computer":{"binary":binary,"sha256":hash,"calls":[["snapshot"]]}
    }).to_string();
    let path = root.join("controllers.json");
    fs::write(&path, &manifest).unwrap();
    let mut local = Local::new(Sources {
        roots: vec![work],
        ..Default::default()
    });
    local.controllers = Controllers::trusted(
        &path,
        &format!("{:x}", Sha256::digest(&manifest)),
        &local.sources.roots,
    )
    .unwrap();
    local.permissions.control = true;
    local.images = true;
    let probes = Arc::new(Probes {
        sync: Barrier::new(2),
        detached: Barrier::new(3),
        keys: Mutex::default(),
    });
    let driver = |name: &str| {
        Arc::new(Driver {
            route: Route {
                provider: name.into(),
                model: "shared".into(),
                signed_parts: false,
            },
            probes: probes.clone(),
            calls: AtomicUsize::new(0),
        })
    };
    let child = |name: &str| AgentRoute {
        model: driver(name),
        provider: name.into(),
        codex: false,
        thinking: "auto".into(),
        images: true,
    };
    local.browser = Some(child("browser"));
    local.computer = Some(child("computer"));
    let scope = Scope {
        app: APP.into(),
        user: "local".into(),
        agent: PRIMARY.into(),
        session: "parent".into(),
    };
    let db = Arc::new(Store::open(root.join("state"), None).unwrap());
    let mut session = Session::open(scope.clone(), db.clone()).unwrap();
    let model = driver("parent");
    let main = MainAgent::open(&session, db.clone(), model.clone(), &local).unwrap();
    let mut turn = Turn::new(user_message("parent only"), &local.permissions);
    turn.origin.async_tasks = true;
    let report = tokio::time::timeout(Duration::from_secs(5), main.agent.run(&mut session, turn))
        .await
        .expect("children failed to overlap");
    assert_eq!(report.stop, Stop::Complete);
    assert_eq!(report.answer, "done");
    let mut expected = HashSet::new();
    for device in [Device::Browser, Device::Computer] {
        let name = device.agent();
        let sessions = db.scopes(name, "local", name).unwrap();
        assert_eq!(sessions.len(), 2);
        for child in sessions {
            let task = main
                .tasks
                .child(&tuka_runtime::message::TaskId(child.session.clone()))
                .unwrap();
            assert_eq!(task.tool, device.parent());
            assert_eq!(task.session_id, "parent");
            assert_eq!(task.status, "succeeded");
            expected.insert(child.cache_key("shared").unwrap());
        }
    }
    assert!(!expected.contains(&scope.cache_key("shared").unwrap()));
    assert_eq!(expected.len(), 4);
    assert_eq!(*probes.keys.lock().unwrap(), expected);
    local.permissions.control = false;
    let rebound = MainAgent::bind(&session, db, model, &local, Some(&main)).unwrap();
    assert!(Arc::ptr_eq(main.tasks.book(), rebound.tasks.book()));
    assert_eq!(
        rebound.agent.prefix().declarations_hash().unwrap(),
        main.agent.prefix().declarations_hash().unwrap()
    );
    let mut turn = Turn::new(user_message("check again"), &local.permissions);
    turn.origin.async_tasks = true;
    let report = rebound.agent.run(&mut session, turn).await;
    assert_eq!(report.stop, Stop::Complete);
    assert_eq!(report.answer, "revoked");
    assert_eq!(rebound.tasks.list().unwrap().len(), 2);
    rebound.tasks.shutdown().await.unwrap();
}
