use std::{sync::Arc, time::Duration};
use tuka_runtime::{
    message::{Call, Content, Output, Role},
    *,
};
use tuka_tools::questions::{Answer, AskUser, Resolution, questions, resolve};

struct Interactive(Route);
#[async_trait]
impl Model for Interactive {
    fn route(&self) -> &Route {
        &self.0
    }
    async fn generate(&self, r: &Request<'_>, _: &mut Stream<'_>) -> Result<Generation> {
        let mut response = if r.purpose == Purpose::Summarize {
            assert_eq!(r.messages().count(), 5);
            assert_eq!(r.prefix.tools[0].name, "ask_user");
            Generation::answer(vec![Content::Text("checkpoint".into()).into()])
        } else if r.history.len() == 1 {
            Generation::answer(["a","b"].into_iter().map(|id| Content::Call(Call{
                id:id.into(),name:"ask_user".into(),arguments:r#"{"questions":[{"question":" Language? ","options":[{"label":"Rust"},{"label":"rust"}]}]}"#.into()
            }).into()).collect())
        } else {
            if r.history.len() == 3 {
                assert_eq!(r.history[2].role, Role::Tool);
                assert_eq!(r.history[2].blocks.len(), 2);
                for (b, id) in r.history[2].blocks.iter().zip(["a", "b"]) {
                    let Content::Result(o) = &b.content else {
                        panic!()
                    };
                    assert_eq!(o.id.0, id);
                    assert!(!o.body.contains("waiting"));
                }
            }
            Generation::answer(vec![Content::Text("ok".into()).into()])
        };
        response.usage.total = Some(2);
        Ok(response)
    }
}
fn host() -> (Agent, Session, Permissions, Arc<Interactive>) {
    let mut registry = Registry::default();
    AskUser { interactive: true }
        .register(&mut registry)
        .unwrap();
    let model = Arc::new(Interactive(Route {
        provider: "local".into(),
        model: "test".into(),
        signed_parts: false,
    }));
    let agent = Agent::new(Config::new("agent", vec![]), model.clone(), registry).unwrap();
    let session = Session::new(Scope {
        app: "app".into(),
        agent: "agent".into(),
        session: "session".into(),
        user: "user".into(),
    })
    .unwrap();
    (
        agent,
        session,
        Permissions {
            interactive: true,
            ..Default::default()
        },
        model,
    )
}
#[tokio::test]
async fn restore_answer_then_compact_behind_revision_fence() {
    let (agent, mut session, policy, model) = host();
    let first = agent
        .run(&mut session, Turn::new(user_message("begin"), &policy))
        .await;
    assert_eq!(first.stop, Stop::Waiting);
    let log = serde_json::to_vec(session.entries()).unwrap();
    let mut s = Session::restore(
        session.scope().clone(),
        serde_json::from_slice(&log).unwrap(),
    )
    .unwrap();
    let Recovery::Waiting(p) = s.recovery().unwrap().clone() else {
        panic!()
    };
    assert_eq!(questions(&p.calls[1]).unwrap()[0].options.len(), 1);
    let b = resolve(
        &p.calls[1],
        Resolution {
            status: "dismissed".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        agent
            .run(&mut s, Turn::answer(&p, vec![b.clone()], &policy))
            .await
            .stop,
        Stop::Waiting
    );
    assert_eq!(
        agent
            .run(&mut s, Turn::answer(&p, vec![b], &policy))
            .await
            .stop,
        Stop::Failed(Error::Conflict)
    );
    let Recovery::Waiting(p) = s.recovery().unwrap().clone() else {
        panic!()
    };
    let a = resolve(
        &p.calls[0],
        Resolution {
            answers: vec![Answer {
                selected: vec!["Rust".into()],
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let end = agent.run(&mut s, Turn::answer(&p, vec![a], &policy)).await;
    assert_eq!(
        (end.stop, end.model_calls, end.tool_calls, end.usage.total),
        (Stop::Complete, 2, 2, Some(4))
    );
    let mut opts = SummaryPolicy {
        directive: "fixture",
        header: "head ",
        retain_turns: 0,
        timeout: Duration::from_secs(2),
    };
    let draft = agent
        .prepare_summary(&s, opts)
        .unwrap()
        .unwrap()
        .generate(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        agent
            .run(&mut s, Turn::new(user_message("next"), &policy))
            .await
            .stop,
        Stop::Complete
    );
    assert_eq!(draft.commit(&mut s), Err(Error::Conflict));
    opts.retain_turns = 1;
    agent
        .compact(&mut s, opts, CancellationToken::new())
        .await
        .unwrap();
    let history = s.history(model.route()).unwrap();
    assert_eq!(history.len(), 3);
    assert!(history[0] == user_message("head checkpoint"));
    assert!(history[1] == user_message("next"));
}
#[tokio::test]
async fn interrupted_execution_requires_scoped_receipts_and_never_redispatches() {
    let (agent, mut session, policy, _) = host();
    agent
        .run(&mut session, Turn::new(user_message("begin"), &policy))
        .await;
    let records = session.entries()[..2].to_vec();
    let mut other = session.scope().clone();
    other.user = "other".into();
    assert!(matches!(
        Session::restore(other, records.clone()),
        Err(Error::Conflict)
    ));
    let mut s = Session::restore(session.scope().clone(), records).unwrap();
    let Recovery::Review(p) = s.recovery().unwrap().clone() else {
        panic!()
    };
    assert_eq!(
        agent
            .run(&mut s, Turn::new(user_message("resume"), &policy))
            .await
            .stop,
        Stop::Failed(Error::Unresolved)
    );
    let mut receipts: Vec<_> = p
        .calls
        .iter()
        .map(|c| Output {
            id: c.id.clone(),
            name: c.name.clone(),
            body: r#"{"status":"cancelled"}"#.into(),
            media: vec![],
            aborted: false,
        })
        .collect();
    receipts.reverse();
    assert!(s.reconcile(&p.cursor, receipts.clone()).is_err());
    receipts.reverse();
    let cursor = s.reconcile(&p.cursor, receipts).unwrap().cursor();
    let result = agent.run(&mut s, Turn::resume(&cursor, &policy)).await;
    assert_eq!((result.stop, result.tool_calls), (Stop::Complete, 0));
}
