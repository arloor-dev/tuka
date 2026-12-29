//! Convert a trusted flight into a turn. Authorization comes from the
//! admitted flight or its committed origin, never from model arguments.
use crate::{
    RunCoordinator, Slot,
    connections::{Profiles, Selection},
};
use serde_json::json;
use tuka_agent::steering::Steering;
use tuka_runtime::{
    Agent, CancellationToken, Error, Origin, Policy, Recovery, Report, Result, Session, Stop, Turn,
    message::{Content, Media, Output},
    user_message,
};
use tuka_store::queue::{Flight, catalog::SessionModel};

pub(crate) enum Action {
    Input,
    Answer(Output),
    Resume(tuka_runtime::Cursor),
    Compact(Box<tuka_runtime::SummaryPlan<'static>>),
}

impl Action {
    pub(crate) fn admit<'a>(
        self,
        flight: &Flight,
        session: &Session,
        permissions: &'a dyn Policy,
        cancel: CancellationToken,
        attachments: Vec<Media>,
        channel: bool,
    ) -> Result<Turn<'a>> {
        let mut turn = match self {
            Action::Input => {
                let input = flight.input();
                let text = input["message"].as_str().ok_or(Error::Input)?.trim();
                let command = text.split_whitespace().next();
                let plan = input["mode"] == "plan" || command == Some("/plan");
                let channel_text = flight.channel().and_then(|r| {
                    tuka_channels::feishu::member_text(&r.chat_type, &r.thread, &r.peer, text)
                });
                let mut message = user_message(channel_text.as_deref().unwrap_or(text));
                if plan && command != Some("/plan") {
                    message
                        .blocks
                        .insert(0, Content::Text("/plan\n".into()).into())
                }
                for media in attachments {
                    message.blocks.push(Content::Media(media).into());
                }
                let mut turn = Turn::new(message, permissions);
                turn.run = flight.run.clone();
                turn.origin = Origin {
                    steered: false,
                    plan,
                    coding_requested: command == Some("/coding") && !plan,
                    async_tasks: input["asyncTasksV1"] == true && !channel,
                    non_interactive: flight.source() == "schedule",
                    mcp_authority: if channel {
                        None
                    } else {
                        flight.mcp_authority()
                    },
                    remote_lease: flight.remote_lease(),
                };
                turn
            }
            Action::Compact(_) => unreachable!(),
            Action::Resume(cursor) => {
                if cursor.run != flight.run
                    || !matches!(session.recovery()?, Recovery::Generate(tip) if &cursor==tip)
                {
                    return Err(Error::Conflict);
                }
                Turn::resume(&cursor, permissions)
            }
            Action::Answer(output) => {
                let Recovery::Waiting(p) = session.recovery()? else {
                    return Err(Error::Conflict);
                };
                if p.cursor.run != flight.run {
                    return Err(Error::Conflict);
                }
                Turn::answer(p, vec![output], permissions)
            }
        };
        turn.cancel = cancel;
        Ok(turn)
    }
}
pub(crate) fn model_switch(
    turn: &mut Turn<'_>,
    mut prior: SessionModel,
    selected: &Selection,
    profiles: &Profiles,
) -> Result<Option<SessionModel>> {
    let default = profiles.select(&selected.name)?;
    if prior.model.is_empty() {
        prior.model = default.model.route().model.clone();
    }
    if prior.thinking.is_empty() {
        prior.thinking = default.local.thinking;
    }
    if prior.model != selected.model.route().model {
        let limit = profiles
            .choose(&selected.name, &prior.model, &prior.thinking)
            .ok()
            .and_then(|old| old.model.input_limit());
        turn.model_switch = Some(tuka_runtime::ModelSwitch {
            previous_limit: limit,
            text_only: !selected.local.images,
        });
        return Ok(Some(prior));
    }

    Ok(None)
}
impl RunCoordinator {
    pub(crate) async fn drive_turn(
        &self,
        session: &mut Session,
        mut turn: Turn<'_>,
        agent: &Agent,
        steering: &Steering,
        flight: &Flight,
        slot: &Slot,
    ) -> Result<Report> {
        let sid = session.scope().session.clone();
        let sid = sid.as_str();
        let permissions = turn.policy;
        let cancel = turn.cancel.clone();
        let report = loop {
            turn.live_steer = flight.source() == "client";
            let report = agent.run(session, turn).await;
            if report.stop == Stop::Waiting
                && !cancel.is_cancelled()
                && let Recovery::Waiting(p) = session.recovery()?
                && self.queue.lane(sid)?.early.is_some()
                && let Some(output) = self.queue.close_question(sid, p)?
            {
                turn = Turn::answer(p, vec![output], permissions);
                turn.cancel = cancel.clone();
                continue;
            }
            if cancel.is_cancelled()
                || !matches!(report.stop, Stop::Complete | Stop::Failed(Error::Cancelled))
                || session.unresolved()
            {
                break report;
            }
            let Some(messages) = steering.take_interrupt(&flight.run)? else {
                break report;
            };
            let mut origin = session.origin(&flight.run).ok_or(Error::Conflict)?;
            origin.steered = true;
            let ids = messages.iter().map(|m| &m.id).collect::<Vec<_>>();
            self.publish(
                "run_steer_delivered",
                json!({"sessionId":sid,"target":"main","ids":ids,"messages":messages}),
            );
            slot.tape.changed();
            // Keep each attachment next to its own guidance in a drained batch.
            let mut message = user_message("");
            for steer in messages {
                if !steer.text.is_empty() {
                    if let Some(Content::Text(text)) =
                        message.blocks.last_mut().map(|b| &mut b.content)
                    {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&steer.text);
                    } else {
                        message.blocks.push(Content::Text(steer.text).into());
                    }
                }
                for media in steer.media {
                    message.blocks.push(Content::Media(media).into());
                }
            }
            if origin.plan {
                message
                    .blocks
                    .insert(0, Content::Text("/plan\n".into()).into())
            }
            turn = Turn::new(message, permissions);
            turn.run = flight.run.clone();
            turn.origin = origin;
            turn.cancel = cancel.clone();
        };

        Ok(report)
    }
}
