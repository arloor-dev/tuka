use super::*;

pub(super) struct ResumeState {
    pub engine: Engine,
    pub input: Input,
    pub user_id: MessageId,
    pub spent: u64,
    pub previous_usage: Usage,
}

/// None means a partial answer left more questions to settle.
pub(super) fn restore_driver(
    session: &Session,
    ctx: &RunContext<'_>,
    max_calls: u64,
    report: &mut Report,
) -> Result<Option<ResumeState>> {
    // Re-enter at the last acknowledged barrier. Replaying the trailing
    // no-tool completions through Engine preserves its continuation limits.
    let records = session.entries();
    let user_id = records
        .iter()
        .rev()
        .find(|e| e.is_input())
        .ok_or(Error::Conflict)?
        .id
        .clone();
    let barrier = records
        .iter()
        .rposition(|e| !matches!(e.change, Change::Model { .. }))
        .ok_or(Error::Conflict)?;
    for e in records[..=barrier]
        .iter()
        .rev()
        .take_while(|e| &e.run == ctx.run)
    {
        match &e.change {
            Change::Model { usage, .. } => {
                report.usage.add(*usage);
                report.model_calls += 1;
            }
            Change::Summary { usage, .. } => report.usage.add(*usage),
            Change::Results { outcomes, .. } => report.tool_calls += outcomes.len() as u64,
            _ => (),
        }
    }
    if matches!(session.recovery()?, Recovery::Waiting(_)) {
        return Ok(None);
    }
    let spent = report.model_calls;
    let previous_usage = report.usage;
    if max_calls != 0 && spent >= max_calls {
        return Err(tuka_harness::Error::Budget.into());
    }
    let mut engine = Engine::new(
        ctx.run.clone(),
        session.revision(),
        records[barrier].revision,
        max_calls.saturating_sub(spent),
    )?;
    let mut input = Input::Start;
    for e in &records[barrier + 1..] {
        let Change::Model { finish, usage, .. } = e.change else {
            return Err(Error::Conflict);
        };
        let decision = engine.advance(&engine.ticket().clone(), input)?;
        if let Action::Failed { error } = decision.action {
            return Err(error.into());
        }
        if decision.action != Action::Generate || e.calls().next().is_some() {
            return Err(Error::Conflict);
        }
        let write = engine.advance(
            &decision.ticket,
            Input::Model {
                completion: Completion {
                    finish,
                    usage,
                    calls: vec![],
                },
            },
        )?;
        if write.action
            != (Action::Persist {
                write: Write::Model,
            })
        {
            return Err(Error::Conflict);
        }
        input = Input::Committed {
            revision: e.revision,
        };
    }
    Ok(Some(ResumeState {
        engine,
        input,
        user_id,
        spent,
        previous_usage,
    }))
}
