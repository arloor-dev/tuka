mod common;
use common::observe;
use serde_json::json;
use tuka_harness::{context::cache::*, message::*, model::Tail};
fn text(v: &str) -> Message {
    Message {
        role: Role::User,
        blocks: vec![Content::Text(v.into()).into()],
    }
}
#[test]
fn prefix_fork() {
    let key = |sid, agent| cache_key("app", "user", sid, "fixture", agent).unwrap();
    let prefix = Prefix {
        tools: vec![b"read".to_vec()],
        hosted: vec![b"search".to_vec()],
        instruction: b"fixed".to_vec(),
        cache_key: key("parent", "main"),
    };
    let history = [text("old"), text("live")];
    let main = prefix.assemble(
        &history,
        vec![text("steer")],
        Tail {
            search: Some(vec![1]),
            ..Default::default()
        },
    );
    let fork = prefix.summary(&history, text("summary instruction"));
    assert!(std::ptr::eq(main.prefix, fork.prefix));
    assert!(fork.transient.search.is_none());
    assert!(main.allow_tools);
    observe(
        "CTX-002",
        "fork",
        json!({"tools":fork.prefix.tools.len(),"hosted":fork.prefix.hosted.len(),"same_key":main.prefix.cache_key==fork.prefix.cache_key,"live":fork.history.contains(&text("live")),"disabled":!fork.allow_tools}),
    );
    let compacted = [text("summary"), text("live")];
    let resumed = prefix.assemble(&compacted, vec![], Tail::default());
    observe(
        "CTX-002",
        "resume",
        json!({"summary":resumed.history.contains(&text("summary")),"live":resumed.history.contains(&text("live")),"old":resumed.history.contains(&text("old"))}),
    );
    observe(
        "CTX-002",
        "identity",
        json!({"shared_session":prefix.cache_key==key("child","main"),"shared_agent":prefix.cache_key==key("parent","worker")}),
    );
    assert_ne!(prefix.cache_key, key("child", "worker"));
    assert_eq!(history, [text("old"), text("live")]);
}
