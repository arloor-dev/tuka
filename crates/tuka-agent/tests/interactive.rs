use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tuka_agent::{
    main_agent::{APP, Local, MainAgent, PRIMARY},
    steering::Steering,
};
use tuka_runtime::{
    message::{Call, Content},
    *,
};
use tuka_store::Store;
use tuka_tools::skills::Sources;

struct Script {
    route: Route,
    index: AtomicUsize,
}
struct Guide(Arc<Steering>);
impl Hook for Guide {
    fn observe(&self, ctx: &RunContext<'_>, signal: &Signal<'_>) {
        if let Signal::ToolStarted(c) = signal
            && c.name == "inspect_image"
        {
            self.0.enqueue(ctx.run, "fixture steer").unwrap();
        }
    }
}
#[async_trait]
impl Model for Script {
    fn route(&self) -> &Route {
        &self.route
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        // Scheduling metadata must never alter the model-visible tool list.
        assert_eq!(
            r.prefix.declarations_hash()?,
            "e9d71d80667d83a69371c372931d41ec89c157f0b4a6babe8848010789a1f9f7"
        );
        let n = self.index.fetch_add(1, Ordering::Relaxed);
        let media = r
            .messages()
            .flat_map(|m| &m.blocks)
            .filter(|b| matches!(b.content, Content::Media(_)))
            .count();
        assert_eq!(media, usize::from(n == 1));
        let mut text = String::new();
        for block in r.messages().flat_map(|m| &m.blocks) {
            match &block.content {
                Content::Text(t) => text += t,
                Content::Result(o) => assert!(
                    serde_json::from_str::<Value>(&o.body)
                        .unwrap()
                        .get("error")
                        .is_none(),
                    "{}",
                    o.body
                ),
                _ => (),
            }
        }
        assert_eq!(text.contains("fixture steer"), (1..=4).contains(&n));
        assert!(!text.contains("记忆样本"));
        assert!(r.prefix.instruction[0].contains("<available_skills>"));
        assert!(r.prefix.instruction[1].contains("frozen rules"));
        assert_eq!(r.prefix.tools.last().unwrap().name, "coding_agent");
        let (name, args) = match n {
            0 => (
                "inspect_image",
                json!({"source":"pixel.gif","question":"color"}),
            ),
            1 => (
                "memory_write",
                json!({"path":"notes/project.md","expected_revision":"","content":"---\nname: 示例\nsummary: 记忆样本\nscope: demo\ncategory: project\n---\n\n正文\n"}),
            ),
            2 => (
                "write_artifact",
                json!({"title":"test plan","content":"step one"}),
            ),
            3 => ("load_skill", json!({"name":"demo"})),
            4 | 5 => {
                return Ok(Generation::answer(vec![
                    Content::Text("done".into()).into(),
                ]));
            }
            _ => panic!(),
        };
        Ok(Generation::answer(vec![
            Content::Call(Call {
                id: "cid".into(),
                name: name.into(),
                arguments: args.to_string(),
            })
            .into(),
        ]))
    }
}
#[tokio::test]
async fn scoped_profile_reopens_without_updating_prior_context() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("project");
    let skill = root.join(".tuka/skills/demo");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: for testing\n---\nInstructions",
    )
    .unwrap();
    fs::write(root.join("AGENTS.md"), "frozen rules").unwrap();
    fs::write(
        root.join("pixel.gif"),
        STANDARD
            .decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
            .unwrap(),
    )
    .unwrap();
    let mut cfg = Local::new(Sources {
        roots: vec![root.clone()],
        ..Default::default()
    });
    cfg.images = true;
    cfg.permissions.memory = true;
    let scope = Scope {
        app: APP.into(),
        user: "local".into(),
        agent: PRIMARY.into(),
        session: "demo".into(),
    };
    let model = Arc::new(Script {
        route: Route {
            provider: "mock".into(),
            model: "m".into(),
            signed_parts: false,
        },
        index: AtomicUsize::new(0),
    });
    let store = Arc::new(Store::open(temp.path().join("state"), None).unwrap());
    let exports = temp.path().join("exports");
    fs::create_dir(&exports).unwrap();
    cfg.exports = Some(Arc::new(
        tuka_tools::artifacts::Exports::open(
            &exports,
            &temp.path().join("state"),
            &cfg.sources.roots,
        )
        .unwrap(),
    ));
    let mut session = Session::open(scope.clone(), store.clone()).unwrap();
    let main = MainAgent::open(&session, store.clone(), model.clone(), &cfg).unwrap();
    let guide = Arc::new(Guide(main.steering.clone()));
    let main = main.with_hook(guide);
    let mut first = Turn::new(user_message("/plan test"), &cfg.permissions);
    first.origin.plan = true;
    let report = main.agent.run(&mut session, first).await;
    assert_eq!(report.stop, Stop::Complete);
    assert_eq!(report.tool_calls, 4);
    assert!(
        !serde_json::to_string(session.entries())
            .unwrap()
            .contains("fixture steer")
    );
    for m in session.history(model.route()).unwrap() {
        assert!(
            !m.blocks
                .iter()
                .any(|b| matches!(b.content, Content::Media(_)))
        );
    }
    let before = main.agent.prefix().fingerprint().unwrap();
    let plan = main.work.plans().unwrap().pop().unwrap();
    let file = exports.join(&plan.artifact_id).join(&plan.file);
    assert_eq!(fs::read_to_string(&file).unwrap(), plan.markdown());
    assert!(
        main.work
            .restore_copy(&plan.artifact_id, &plan.file, &plan.content)
            .is_err()
    );
    fs::write(&file, "external edit").unwrap();
    let id = plan.artifact_id.clone();
    drop(main);
    fs::write(root.join("AGENTS.md"), "replaced").unwrap();
    cfg.permissions.memory = false;
    let mut restored = Session::open(scope, store.clone()).unwrap();
    let main = MainAgent::open(&restored, store, model.clone(), &cfg).unwrap();
    assert_eq!(main.agent.prefix().fingerprint().unwrap(), before);
    assert_eq!(main.work.plan(&id, Some(0)).unwrap().content, "step one");
    assert!(
        main.work
            .restore_copy(&id, &plan.file, "other content")
            .is_err()
    );
    let copy = main
        .work
        .restore_copy(&id, &plan.file, &plan.content)
        .unwrap();
    assert_eq!(fs::read_to_string(copy).unwrap(), plan.markdown());
    assert_eq!(fs::read_to_string(file).unwrap(), "external edit");
    assert_eq!(
        main.memory.search("记忆样本").unwrap()[0]["summary"],
        "记忆样本"
    );
    let note = main.memory.list().unwrap()["notes"][0].clone();
    let path = note["path"].as_str().unwrap();
    assert!(matches!(
        main.memory.edit(path, "stale", None),
        Err(Error::Conflict)
    ));
    assert_eq!(
        main.memory.page("", 10).unwrap()["notes"][0]["summary"],
        "记忆样本"
    );
    assert_eq!(
        main.agent
            .run(
                &mut restored,
                Turn::new(user_message("continue"), &cfg.permissions)
            )
            .await
            .stop,
        Stop::Complete
    );
    assert_eq!(model.index.load(Ordering::Relaxed), 6);
}
