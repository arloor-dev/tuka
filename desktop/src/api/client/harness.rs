//! Disposable loopback servers owned by scripts/harness-clients.py.
use super::*;
use std::time::Duration;

fn fixture(key: &str) -> Result<ApiClient> {
    let port = std::env::var(key)?.parse::<u16>()?;
    Ok(ApiClient::new(DaemonEndpoint {
        base_url: format!("http://127.0.0.1:{port}"),
        token: "q".repeat(32),
        data_dir: String::new(),
        managed: false,
    }))
}

#[tokio::test]
#[ignore = "requires isolated cross-client question fixture"]
async fn start_cross_client_question_fixture() -> Result<()> {
    let api = fixture("TUKA_HITL_FIXTURE_PORT")?;
    let (tx, _rx) = async_channel::unbounded();
    api.run_sse(
        RunSSERequest {
            message: "fixture: choose storage".into(),
            project_id: None,
            session_id: None,
            mode: None,
            model: None,
            chat_model: None,
            images: vec![],
            files: vec![],
        },
        tx,
    )
    .await?;
    let questions = api.list_pending_questions().await?;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].questions[0].id, "q_db");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated cross-client async fixture"]
async fn stop_cross_client_task_fixture() -> Result<()> {
    let api = fixture("TUKA_ASYNC_FIXTURE_PORT")?;
    let before = api.async_tasks("chat").await?;
    assert_eq!(before.len(), 3);
    let active = before.iter().find(|t| t.call_id == "call-1").unwrap();
    assert_eq!(active.status, "running");
    assert!(active.finished_at.is_none());
    assert!(!active.invocation_id.is_empty());
    assert!(
        before
            .iter()
            .all(|t| t.invocation_id == active.invocation_id && t.session_id == "chat")
    );
    assert_eq!(before.iter().filter(|t| t.status == "succeeded").count(), 2);
    api.cancel_task("chat", &active.task_id).await?;
    let after = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let tasks = api.async_tasks("chat").await?;
            if tasks
                .iter()
                .any(|t| t.task_id == active.task_id && t.status == "cancelled")
            {
                break Ok::<_, anyhow::Error>(tasks);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await??;
    assert_eq!(after.len(), before.len());
    // A lost response can cause another cancel and a fresh snapshot on reconnect.
    api.cancel_task("chat", &active.task_id).await?;
    let recovered = api.async_tasks("chat").await?;
    assert_eq!(recovered.len(), after.len());
    for task in &after {
        let old = before.iter().find(|t| t.task_id == task.task_id).unwrap();
        let new = recovered
            .iter()
            .find(|t| t.task_id == task.task_id)
            .unwrap();
        assert_eq!(old.call_id, task.call_id);
        assert!(task.finished_at.is_some());
        if task.task_id == active.task_id {
            assert!(task.revision > old.revision);
        } else {
            assert_eq!(task.status, "succeeded");
            assert_eq!(task.revision, old.revision);
            assert_eq!(task.finished_at, old.finished_at);
        }
        assert_eq!(new.status, task.status);
        assert_eq!(new.revision, task.revision);
        assert_eq!(new.finished_at, task.finished_at);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated cross-client history fixture"]
async fn replay_cross_client_history_fixture() -> Result<()> {
    let api = fixture("TUKA_HISTORY_FIXTURE_PORT")?;
    let mut id = None;
    let mut original = Vec::new();
    for (step, (message, reply, model)) in [
        ("fixture first", "fixture original reply", None),
        (
            "fixture changed",
            "fixture alternate reply",
            Some(("gpt-6.2", "low")),
        ),
        ("fixture following", "fixture checkpoint reply", None),
        (
            "fixture retry",
            "fixture rollback reply",
            Some(("gpt-5.4", "high")),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let (tx, rx) = async_channel::unbounded();
        api.run_sse(
            RunSSERequest {
                message: message.into(),
                project_id: None,
                session_id: id.clone(),
                mode: None,
                model: Some("openai".into()),
                chat_model: model.map(|(id, level)| ChatModel {
                    id: id.into(),
                    thinking_level: level.into(),
                    ..Default::default()
                }),
                images: vec![],
                files: vec![],
            },
            tx,
        )
        .await?;
        let mut answer = None;
        let mut sessions = 0;
        let mut done = false;
        while let Ok(packet) = rx.try_recv() {
            assert!(!done, "trailing packet after done");
            match packet {
                RunStreamMessage::Session(session) => {
                    assert_eq!(session.is_new, id.is_none());
                    assert!(!session.session_id.is_empty());
                    assert_eq!(
                        id.get_or_insert(session.session_id.clone()),
                        &session.session_id
                    );
                    sessions += 1;
                }
                RunStreamMessage::Event(e) if !e.partial && e.author != "user" => {
                    answer = Some(e.parts.iter().map(|p| p.text.as_str()).collect::<String>());
                }
                RunStreamMessage::Error(e) => {
                    return Err(anyhow!("history fixture step {step}: {e:?}"));
                }
                RunStreamMessage::Done => done = true,
                _ => {}
            }
        }
        assert_eq!(sessions, 1);
        assert!(done);
        assert_eq!(answer.as_deref(), Some(reply));
        let sid = id.as_deref().unwrap();
        let state = api.get_session(sid, None).await?;
        if let Some((id, level)) = model {
            let actual = state.chat_model.unwrap();
            assert_eq!(actual.id, id);
            assert_eq!(actual.thinking_level, level);
        }
        match step {
            1 => {
                assert_eq!(state.events.len(), 4);
                assert_eq!(state.events[0].author, "user");
                assert_eq!(state.events[2].author, "user");
                assert_eq!(state.events[2].parts[0].text, "fixture changed");
                original = state.events.into_iter().map(|e| e.id).collect();
                let compact = api.compact_session(sid).await?;
                assert!(compact.ok);
                assert_eq!(compact.status, "compacting");
                assert_eq!(compact.event_count, 4);
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let state = api.get_session(sid, None).await?;
                        if !state.running
                            && state.events.iter().flat_map(|e| &e.parts).any(|p| {
                                p.part_type == "compaction"
                                    && p.status == "completed"
                                    && p.text == "fixture stored checkpoint"
                            })
                        {
                            break Ok::<_, anyhow::Error>(());
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await??;
            }
            2 => {
                let kept = api.rollback_session(sid, &original[2], None).await?;
                assert_eq!(
                    kept.events.iter().map(|e| &e.id).collect::<Vec<_>>(),
                    original[..2].iter().collect::<Vec<_>>()
                );
                assert_eq!(kept.events[1].parts[0].text, "fixture original reply");
                assert!(api.rollback_session(sid, &original[2], None).await.is_err());
            }
            3 => assert_eq!(
                state
                    .events
                    .iter()
                    .map(|e| e.parts[0].text.as_str())
                    .collect::<Vec<_>>(),
                [
                    "fixture first",
                    "fixture original reply",
                    "fixture retry",
                    "fixture rollback reply"
                ]
            ),
            _ => {}
        }
    }
    Ok(())
}
