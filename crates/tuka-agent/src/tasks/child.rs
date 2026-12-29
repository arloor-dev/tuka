//! Child identity and route belong to the launching binding, never to a
//! replacement profile. A child cannot resume an unrelated old session.
use super::*;
impl Tasks {
    pub(super) async fn run_child(
        &self,
        id: &TaskId,
        task: Work,
        token: CancellationToken,
    ) -> Result<(Completed, Usage)> {
        let name = match &task {
            Work::Coding(_) => NAME,
            Work::Control(job) => job.device.agent(),
            Work::Shell(..) => unreachable!(),
        };
        let scope = Scope {
            app: name.into(),
            agent: name.into(),
            user: self.shared.scope.user.clone(),
            session: id.0.clone(),
        };
        let mut session = if let Some(j) = &self.options.sessions {
            Session::open(scope, j.clone())?
        } else {
            Session::new(scope)?
        };
        if session.revision() != 0 {
            return Err(Error::Conflict);
        }
        let result = match task {
            Work::Coding(task) => Completed::Coding(Box::new(
                self.coding
                    .run(&mut session, &task, &self.options.permissions, token)
                    .await?,
            )),
            Work::Control(job) => Completed::Control(
                self.devices
                    .as_ref()
                    .ok_or(Error::Denied)?
                    .run(
                        job,
                        &self.shared.scope,
                        &mut session,
                        self.shared.clone(),
                        token,
                    )
                    .await?,
            ),
            Work::Shell(..) => unreachable!(),
        };
        let mut usage = Usage::default();
        for entry in session.entries() {
            if let Change::Model { usage: u, .. } | Change::Summary { usage: u, .. } = entry.change
            {
                usage.add(u);
            }
        }
        Ok((result, usage))
    }
}
