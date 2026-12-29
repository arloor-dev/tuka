mod common;
use common::observe;
use serde_json::json;
use tuka_harness::message::*;

fn call(id: &str) -> Block {
    Content::Call(Call {
        id: id.into(),
        name: "lookup".into(),
        arguments: "{}".into(),
    })
    .into()
}
fn output(id: &str) -> Block {
    Content::Result(Output {
        id: id.into(),
        name: "lookup".into(),
        body: "{}".into(),
        media: vec![],
        aborted: false,
    })
    .into()
}
fn assistant(blocks: Vec<Block>) -> Message {
    Message {
        role: Role::Assistant,
        blocks,
    }
}
fn user(blocks: Vec<Block>) -> Message {
    Message {
        role: Role::User,
        blocks,
    }
}

#[test]
fn mixed_blocks() {
    for studio in [true, false] {
        let owner = if studio { "studio" } else { "vertex" };
        let signed = |s: &str| {
            Some(Replay {
                provider: owner.into(),
                version: 1,
                bytes: s.as_bytes().to_vec(),
            })
        };
        let mut parts = vec![];
        for (text, sig, thought) in [
            ("hello", "", false),
            ("world", "a", false),
            ("", "b", false),
            ("last", "", false),
            ("", "c", true),
            ("", "d", false),
        ] {
            parts.push(Block {
                citations: vec![],
                content: if thought {
                    Content::Reasoning(text.into())
                } else {
                    Content::Text(text.into())
                },
                replay: if sig.is_empty() { None } else { signed(sig) },
            })
        }
        let history = vec![assistant(parts)];
        let projected = replay(&history, owner, true).unwrap();
        for (i, b) in projected[0].blocks.iter().enumerate() {
            let signature = b
                .replay
                .as_ref()
                .map(|r| std::str::from_utf8(&r.bytes).unwrap())
                .unwrap_or("");
            let thought = matches!(b.content, Content::Private);
            let empty = thought || matches!(&b.content,Content::Text(s) if s.is_empty());
            observe(
                "MSG-001",
                "part",
                json!({"index":i,"studio":studio,"thought":thought,"empty":empty,"signature":signature}),
            );
        }
        let mut patch = call("patch");
        patch.replay = signed("xyz");
        let h = vec![
            assistant(vec![patch, call("read")]),
            user(vec![output("read"), output("patch")]),
        ];
        let got = replay(&h, owner, true).unwrap();
        assert_eq!(got[0], h[0]);
        assert!(got[1].blocks == [output("patch"), output("read")]);
        assert_eq!(got, replay(&got, owner, true).unwrap());
    }
}

#[test]
fn invalid_history() {
    let h = vec![
        assistant(vec![call("a"), call("b"), call("c")]),
        user(vec![output("b"), Content::Text("steer".into()).into()]),
        user(vec![
            output("a"),
            output("a"),
            Content::Media(Media {
                name: "".into(),
                mime: "image/png".into(),
                uri: "".into(),
                bytes: vec![1],
                processing: None,
            })
            .into(),
        ]),
        assistant(vec![call("a")]),
        user(vec![output("a")]),
    ];
    let before = serde_json::to_vec(&h).unwrap();
    let got = replay(&h, "chat", false).unwrap();
    assert!(got[1].blocks[..2] == [output("a"), output("b")]);
    assert_eq!(got, replay(&got, "chat", false).unwrap());
    let Content::Result(o) = &got[1].blocks[2].content else {
        panic!()
    };
    observe(
        "MSG-002",
        "repair",
        json!({"same":before==serde_json::to_vec(&h).unwrap(),"events":got.len(),"missing":o.id,"aborted":o.aborted}),
    );
    for native in [false, true] {
        let late = vec![
            assistant(vec![call("a")]),
            user(vec![output("a"), output("late"), output("late")]),
        ];
        let got = replay(&late, "owner", native).unwrap();
        observe(
            "MSG-002",
            "orphan",
            json!({"native":native,"events":got.len(),"label":matches!(got[2].blocks[0].content,Content::HistoricalResult(_))}),
        );
        assert_eq!(got, replay(&got, "owner", native).unwrap());
    }
}

#[test]
fn late_real_result_replaces_only_an_abort() {
    let h = vec![assistant(vec![call("a"), call("a")])];
    let mut repaired = replay(&h, "fixture", false).unwrap();
    assert_eq!(repaired[0].blocks.len(), 1);
    repaired.push(user(vec![output("a"), output("a")]));
    let got = replay(&repaired, "fixture", false).unwrap();
    assert_eq!(got.len(), 2);
    assert!(got[1].blocks == [output("a")]);
}

#[test]
fn explicit_policy_only_changes_orphan_repair_and_preserves_ownership() {
    let mut signed = call("reused");
    signed.replay = Some(Replay {
        version: 1,
        provider: "first".into(),
        bytes: vec![41],
    });
    let mut hidden = Block::from(Content::Reasoning("display".into()));
    hidden.replay = signed.replay.clone();
    let input = vec![
        assistant(vec![hidden, signed]),
        user(vec![output("reused")]),
        assistant(vec![call("reused")]),
        user(vec![output("reused")]),
        user(vec![output("unknown")]),
    ];
    let bytes = serde_json::to_vec(&input).unwrap();
    for owner in ["first", "second"] {
        for policy in [ReplayPolicy::Standard, ReplayPolicy::RequireSignedCalls] {
            let signed = policy == ReplayPolicy::RequireSignedCalls;
            let got = replay_with_policy(&input, owner, policy).unwrap();
            assert_eq!(got, replay(&input, owner, signed).unwrap());
            assert_eq!(replay_with_policy(&got, owner, policy).unwrap(), got);
            let parts = got.iter().flat_map(|m| &m.blocks);
            assert_eq!(
                parts.clone().filter(|b| b.replay.is_some()).count(),
                if owner == "first" { 2 } else { 0 }
            );
            assert_eq!(
                parts
                    .clone()
                    .filter(|b| matches!(b.content, Content::Call(_)))
                    .count(),
                if signed { 2 } else { 3 }
            );
            assert_eq!(
                parts
                    .clone()
                    .filter(|b| matches!(b.content, Content::HistoricalResult(_)))
                    .count(),
                usize::from(signed)
            );
            assert_eq!(parts.filter(|b|matches!(&b.content,Content::Result(o) if o.id.0=="reused" && !o.aborted)).count(),2);
            assert_eq!(bytes, serde_json::to_vec(&input).unwrap());
        }
    }
}

#[test]
fn arguments_only_default_on_absence_or_null() {
    assert_eq!(args_or_empty(None), json!({}));
    assert_eq!(args_or_empty(Some(&json!(null))), json!({}));
    for v in [
        json!(false),
        json!("bad"),
        json!([1]),
        json!({"n":9007199254740993_u64}),
    ] {
        assert_eq!(args_or_empty(Some(&v)), v);
    }
}

#[test]
fn untouched_history_reuses_storage_after_private_filtering() {
    let mut private = Block::from(Content::Private);
    private.replay = Some(Replay {
        provider: "other".into(),
        version: 1,
        bytes: vec![1],
    });
    let input = vec![
        assistant(vec![private.clone()]),
        assistant(vec![]),
        assistant(vec![call("id")]),
        user(vec![output("id")]),
    ];
    let ptr = input.as_ptr();
    let blocks = input[2].blocks.as_ptr();
    let view = replay_owned(input, "here", ReplayPolicy::Standard).unwrap();
    assert_eq!(view.len(), 2);
    assert_eq!(ptr, view.as_ptr());
    assert_eq!(blocks, view[0].blocks.as_ptr());
    private.replay.as_mut().unwrap().version = 2;
    let invalid = vec![assistant(vec![private])];
    assert!(matches!(
        replay_owned(invalid, "here", ReplayPolicy::RequireSignedCalls),
        Err(tuka_harness::Error::Version)
    ));
}
