use super::*;

impl TukaApp {
    pub(super) fn reset_connections(&mut self) {
        for c in &self.settings.third_party_responses {
            self.chat_models.invalidate(&c.id)
        }
        self.settings_inputs
            .pickers
            .retain(|id, _| !id.starts_with("responses-") && !id.starts_with("draft-"));
        self.settings_inputs.connections = Default::default();
    }
    pub(super) fn connection_event(
        &mut self,
        event: ConnectionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_saving {
            return;
        }
        let inputs = &mut self.settings_inputs;
        let editor = &mut inputs.connections;
        let confirmed = editor.confirm.take();
        match event {
            ConnectionAction::Edit(id) => {
                if editor.active == id {
                    editor.active.clear();
                    if let Some(pos) = editor.drafts.iter().position(|d| d.id == id) {
                        let keep = editor.drafts[pos].is_dirty(cx);
                        if !keep {
                            editor.drafts.remove(pos);
                        }
                    }
                } else {
                    if editor.draft(&id).is_none() {
                        let Some(c) = self
                            .settings
                            .third_party_responses
                            .iter()
                            .find(|c| c.id == id)
                        else {
                            return;
                        };
                        editor
                            .drafts
                            .push(ConnectionDraft::new(id.clone(), c.clone(), window, cx))
                    }
                    editor.active = id;
                }
            }
            ConnectionAction::Add => {
                inputs.catalog_generation += 1;
                let id = format!("draft-{}", inputs.catalog_generation);
                editor.drafts.push(ConnectionDraft::new(
                    id.clone(),
                    ResponsesConnection {
                        thinking_level: "auto".into(),
                        ..Default::default()
                    },
                    window,
                    cx,
                ));
                editor.active = id;
            }
            ConnectionAction::Cancel(id) => {
                editor.drafts.retain(|d| d.id != id);
                if let Some(p) = inputs.pickers.get_mut(&id) {
                    p.preview = None;
                    p.pending = None;
                    p.error = None;
                }
                if editor.active == id {
                    editor.active.clear()
                }
            }
            ConnectionAction::CancelConfirm => {}
            ConnectionAction::Disable(id, remove) => {
                if confirmed
                    .as_ref()
                    .is_some_and(|(key, kind)| *key == id && *kind == remove)
                {
                    if let Some(d) = editor.drafts.iter_mut().find(|d| d.id == id) {
                        d.remove = remove;
                        d.clear = !remove;
                        editor.active.clear()
                    }
                } else {
                    editor.confirm = Some((id, remove))
                }
            }
            ConnectionAction::Default(id) => self.save_default_model_fast(id, window, cx),
            ConnectionAction::Level(id, level) => {
                if let Some(d) = editor.drafts.iter_mut().find(|d| d.id == id) {
                    d.set_effort(level, cx)
                }
            }
            ConnectionAction::ToggleLimits(id) => {
                if let Some(d) = editor.drafts.iter_mut().find(|d| d.id == id) {
                    d.toggle_limits(window, cx)
                }
            }
            ConnectionAction::ToggleHostedTool(id, tool) => {
                if let Some(d) = editor.drafts.iter_mut().find(|d| d.id == id) {
                    d.toggle_hosted_tool(&tool)
                }
            }
            ConnectionAction::Search(sources) => {
                editor.search = (!self.settings.web_search.unified
                    || sources != self.settings.web_search.sources)
                    .then_some(sources)
            }
            ConnectionAction::ResetSearch => {
                editor.search = None;
            }
            ConnectionAction::SubagentModel(role, spec) => {
                let mut next = editor
                    .subagent_models
                    .clone()
                    .unwrap_or_else(|| self.settings.subagent_models.clone());
                match role {
                    SubagentRole::Coding => next.coding = spec,
                    SubagentRole::Browser => next.browser = spec,
                    SubagentRole::Computer => next.computer = spec,
                }
                editor.subagent_models =
                    (next != self.settings.subagent_models).then_some(next);
            }
            ConnectionAction::Fetch(id) => {
                let Some(d) = editor.draft(&id) else { return };
                let fingerprint = d.fingerprint(cx);
                let (provider, key, base) = d.probe(cx);
                let picker = inputs.pickers.entry(id.clone()).or_default();
                if picker.pending.is_some() {
                    return;
                }
                if base
                    .as_ref()
                    .is_some_and(|url| url.is_empty() || key.is_empty())
                {
                    picker.error = Some("请先填写根地址和密钥".into());
                    cx.notify();
                    return;
                }
                inputs.catalog_generation += 1;
                let generation = inputs.catalog_generation;
                picker.pending = Some(generation);
                picker.error = None;
                let api = self.api.clone();
                let task = self.rt.spawn(async move {
                    api.discover_models(&provider, &key, base.as_deref(), false)
                        .await
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| {
                        let inputs = &mut this.settings_inputs;
                        let Some(picker) = inputs.pickers.get_mut(&id) else {
                            return;
                        };
                        if picker.pending != Some(generation) {
                            return;
                        }
                        picker.pending = None;
                        if inputs
                            .connections
                            .draft(&id)
                            .is_some_and(|d| d.fingerprint(cx) == fingerprint)
                        {
                            match result {
                                Ok(Ok(catalog)) => {
                                    let cat = Arc::new(catalog);
                                    if let Some(hash) = fingerprint {
                                        picker.preview = Some((hash, cat))
                                    } else {
                                        picker.catalog = Some(cat.clone());
                                        this.chat_models.catalogs.insert(id.clone(), cat);
                                        this.chat_models.failed.remove(&id);
                                    }
                                }
                                Ok(Err(e)) => picker.error = Some(e.to_string()),
                                Err(_) => picker.error = Some("模型列表请求已中止".into()),
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }
}
