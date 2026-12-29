use tuka_harness::{Error, event::Record, message::*, usage::Usage};

#[test]
fn durable_record_and_visibility() {
    let args = r#"{"value":12345678901234567890123456789012345678, "exact":1.500}"#;
    let private = Replay {
        version: 1,
        provider: "fixture".into(),
        bytes: vec![0, 255, 34, 13, 10],
    };
    let media = |uri: &str| Media {
        name: "doc".into(),
        mime: "image/png".into(),
        uri: uri.into(),
        bytes: vec![],
        processing: None,
    };
    let mut record = Record {
        version: 1,
        run: "run".into(),
        id: "message".into(),
        epoch: 7,
        usage: Some(Usage {
            input: Some(0),
            ..Usage::default()
        }),
        message: Message {
            role: Role::Assistant,
            blocks: vec![
                Block {
                    citations: vec![],
                    content: Content::Reasoning("display".into()),
                    replay: Some(private.clone()),
                },
                Content::Text("message-canary".into()).into(),
                Content::Call(Call {
                    id: "a".into(),
                    name: "inspect".into(),
                    arguments: args.into(),
                })
                .into(),
                Block {
                    citations: vec![],
                    content: Content::Private,
                    replay: Some(private.clone()),
                },
                Content::Call(Call {
                    id: "b".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                })
                .into(),
                Content::Hosted {
                    id: "c".into(),
                    name: "search".into(),
                    status: "done".into(),
                }
                .into(),
                Content::SourceNote("note".into()).into(),
            ],
        },
    };
    let bytes = record.encode().unwrap();
    assert_eq!(record, Record::decode(&bytes).unwrap());
    assert!(!format!("{record:?}").contains("canary"));
    assert!(!format!("{record:?}").contains("fixture"));
    let ui = record.message.for_ui();
    assert_eq!(ui.blocks.len(), 6);
    assert!(ui.blocks.iter().all(|b| b.replay.is_none()));
    let owner = record.message.for_model("fixture").unwrap();
    assert!(matches!(owner.blocks[0].content, Content::Private));
    assert!(owner.blocks[3].replay.as_ref() == Some(&private));
    let other = record.message.for_model("other").unwrap();
    assert_eq!(other.blocks.len(), 5);
    assert!(other.blocks.iter().all(|b| b.replay.is_none()));
    record.message = Message {
        role: Role::Tool,
        blocks: vec![
            Content::Result(Output {
                id: "a".into(),
                name: "inspect".into(),
                body: "{}".into(),
                media: vec![media("2"), media("1")],
                aborted: false,
            })
            .into(),
        ],
    };
    assert_eq!(record, Record::decode(&record.encode().unwrap()).unwrap());
    record.version = 2;
    assert_eq!(record.encode(), Err(Error::Version));
    record.version = 1;
    record.id = "".into();
    assert_eq!(record.encode(), Err(Error::InvalidId));
    assert_eq!(Record::decode(b"canary"), Err(Error::Malformed));
}

#[test]
fn raw_fields_and_unknowns() {
    for args in ["[1]", "null", "{", r#"{"key": 1} trailing"#] {
        assert_eq!(
            Call {
                id: "x".into(),
                name: "y".into(),
                arguments: args.into()
            }
            .validate(),
            Err(Error::InvalidArguments)
        )
    }
    let mut u = Usage::default();
    u.add(Usage {
        input: Some(3),
        output: Some(4),
        reasoning: Some(1),
        cache_write: Some(0),
        ..Default::default()
    });
    assert_eq!(
        (u.total, u.cache_write, u.cache_read),
        (Some(7), Some(0), None)
    );
    let m = Message {
        role: Role::Assistant,
        blocks: vec![Block {
            citations: vec![],
            content: Content::Private,
            replay: Some(Replay {
                version: 8,
                provider: "x".into(),
                bytes: vec![],
            }),
        }],
    };
    assert_eq!(m.for_model("x"), Err(Error::Version));
}
