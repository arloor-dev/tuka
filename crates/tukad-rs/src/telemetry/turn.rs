use super::*;
use tuka_runtime::message::Role;

struct Active {
    span: opentelemetry_sdk::trace::Span,
    start: Instant,
    bytes: usize,
}
pub(super) struct Turn {
    export: Arc<Telemetry>,
    attrs: Vec<K>,
    labels: Vec<K>,
    model: String,
    root: Context,
    agent: Context,
    call: Option<Active>,
    tools: HashMap<String, Active>,
    // Retain fingerprints, never replay bytes or signed provider state.
    last: Vec<[u8; 32]>,
    base: String,
    prompt: Vec<K>,
}
fn visible_tool(name: &str) -> bool {
    !matches!(name, "mcp_search" | "mcp_call")
}
impl Turn {
    pub(super) fn start(
        export: Arc<Telemetry>,
        scope: &Scope,
        route: &tuka_runtime::Route,
        address: String,
        input: &str,
    ) -> Self {
        let attrs = vec![
            K::new("gen_ai.app.name", scope.app.clone()),
            K::new("gen_ai.session.id", scope.session.clone()),
            K::new("gen_ai.user.id", scope.user.clone()),
            K::new("gen_ai.agent.name", scope.agent.clone()),
            K::new("gen_ai.system", route.provider.clone()),
        ];
        let labels = vec![
            K::new("gen_ai_system", route.provider.clone()),
            K::new("gen_ai_response_model", route.model.clone()),
            K::new("gen_ai_operation_name", "chat"),
            K::new("gen_ai_operation_type", "llm"),
            K::new("stream", true),
            K::new("server_address", address),
        ];
        let mut root = export
            .tracer
            .start_with_context("tuka.turn", &Context::new());
        root.set_attributes(attrs.clone());
        if export.content && !input.is_empty() {
            root.set_attribute(K::new(
                "gen_ai.input",
                json!({"role":"user","parts":[{"text":input}]}).to_string(),
            ));
            root.add_event(
                "gen_ai.user.message",
                vec![
                    K::new("parts.0.type", "text"),
                    K::new("parts.0.content", input.to_owned()),
                ],
            );
        }
        let root = Context::new().with_span(root);
        let mut agent = export
            .tracer
            .start_with_context(format!("invoke_agent {}", scope.agent), &root);
        agent.set_attributes(attrs.clone());
        agent.set_attributes([
            K::new("gen_ai.operation.name", "agent"),
            K::new("gen_ai.span.kind", "agent"),
        ]);
        let agent = root.with_span(agent);
        Self {
            export,
            attrs,
            labels,
            model: route.model.clone(),
            root,
            agent,
            call: None,
            tools: HashMap::new(),
            last: vec![],
            base: String::new(),
            prompt: vec![],
        }
    }
    fn request(&mut self, r: &Request<'_>) {
        self.prompt.clear();
        if let Some(max) = r.max_output_tokens {
            self.prompt
                .push(K::new("gen_ai.request.max_tokens", i64::from(max)));
        }
        if !self.export.content {
            return;
        }
        let mut fingerprints = vec![];
        let mut items = vec![];
        for message in r.messages() {
            let role = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "model",
                Role::Tool => "tool",
            };
            for block in &message.blocks {
                let text = match &block.content {
                    Content::Text(v) => v,
                    Content::Call(c) if visible_tool(&c.name) => &c.arguments,
                    Content::Result(o) if visible_tool(&o.name) => &o.body,
                    _ => continue,
                };
                fingerprints.push(
                    Sha256::new()
                        .chain_update(role)
                        .chain_update([0])
                        .chain_update(text)
                        .finalize()
                        .into(),
                );
                items.push((role, text));
            }
        }
        let start = if !self.base.is_empty() && fingerprints.starts_with(&self.last) {
            self.last.len()
        } else {
            0
        };
        self.prompt.extend([
            K::new("gen_ai.prompt.is_delta", start > 0),
            K::new("gen_ai.prompt.delta_start_index", start as i64),
        ]);
        if start > 0 {
            self.prompt
                .push(K::new("gen_ai.prompt.base_span_id", self.base.clone()));
        } else if !r.prefix.instruction.is_empty() {
            self.prompt.push(K::new(
                "gen_ai.system_instructions",
                r.prefix.instruction.join("\n"),
            ));
        }
        for (i, (role, value)) in items.iter().skip(start).enumerate() {
            self.prompt
                .push(K::new(format!("gen_ai.prompt.{i}.role"), *role));
            self.prompt.push(K::new(
                format!("gen_ai.prompt.{i}.content"),
                (*value).clone(),
            ));
        }
        self.last = fingerprints;
    }
    fn child(&self, name: String, kind: &'static str, op: &str) -> Active {
        let mut span = self.export.tracer.start_with_context(name, &self.agent);
        span.set_attributes(self.attrs.clone());
        span.set_attributes([
            K::new("gen_ai.span.kind", kind),
            K::new("gen_ai.operation.name", op.to_owned()),
        ]);
        Active {
            span,
            start: Instant::now(),
            bytes: 0,
        }
    }
    fn finish_call(&mut self, usage: Usage, error: Option<Error>) {
        let Some(mut call) = self.call.take() else {
            return;
        };
        let elapsed = call.start.elapsed().as_secs_f64();
        if let Some(err) = error {
            call.span.set_status(Status::error(code(err)));
            self.labels.push(K::new("error_type", code(err)));
            self.export.failed.add(1, &self.labels);
            self.labels.pop();
        }
        for (metric, name, n) in [
            ("input", "input_tokens", usage.input),
            ("output", "output_tokens", usage.output),
            ("uncached_input", "uncached_input_tokens", usage.uncached),
            (
                "cache_read_input",
                "cache_read_input_tokens",
                usage.cache_read,
            ),
            (
                "cache_write_input",
                "cache_write_input_tokens",
                usage.cache_write,
            ),
            ("", "total_tokens", usage.total),
            ("", "reasoning_tokens", usage.reasoning),
        ] {
            if let Some(n) = n.filter(|n| *n > 0) {
                call.span.set_attribute(K::new(
                    format!("gen_ai.usage.{name}"),
                    i64::try_from(n).unwrap_or(i64::MAX),
                ));
                if !metric.is_empty() {
                    self.labels.push(K::new("gen_ai_token_type", metric));
                    self.export.tokens.record(n, &self.labels);
                    self.labels.pop();
                }
            }
        }
        if [usage.input, usage.output, usage.total]
            .into_iter()
            .flatten()
            .any(|n| n > 0)
        {
            self.export.count.add(1, &self.labels);
            self.export.duration.record(elapsed, &self.labels);
            self.export.latency.record(elapsed, &self.labels);
        }
        call.span.end()
    }
    fn observe(&mut self, event: &Signal<'_>) {
        let capture = self.export.content;
        match event {
            Signal::Generating(_) => {
                let mut call =
                    self.child(format!("generate_content {}", self.model), "llm", "chat");
                call.span.set_attributes([
                    K::new("gen_ai.request.model", self.model.clone()),
                    K::new("gen_ai.response.model", self.model.clone()),
                    K::new("gen_ai.is_streaming", true),
                    K::new("gen_ai.request.type", "chat"),
                ]);
                call.span.set_attributes(self.prompt.clone());
                self.base = call.span.span_context().span_id().to_string();
                self.call = Some(call)
            }
            Signal::Generated(g) => {
                if capture && let Some(call) = &mut self.call {
                    for (i, text) in g
                        .blocks
                        .iter()
                        .filter_map(|b| match &b.content {
                            Content::Text(v) => Some(v),
                            _ => None,
                        })
                        .enumerate()
                    {
                        call.span.set_attributes([
                            K::new(format!("gen_ai.completion.{i}.role"), "model"),
                            K::new(format!("gen_ai.completion.{i}.content"), text.clone()),
                        ]);
                    }
                }
                self.finish_call(g.usage, None)
            }
            Signal::ModelError(_, e) => self.finish_call(Usage::default(), Some(*e)),
            Signal::ToolStarted(c) => {
                let mut tool = self.child(format!("execute_tool {}", c.name), "tool", &c.name);
                tool.bytes = c.arguments.len();
                tool.span
                    .set_attribute(K::new("gen_ai.tool.name", c.name.clone()));
                if capture && visible_tool(&c.name) {
                    tool.span.set_attributes([
                        K::new("gen_ai.tool.input", c.arguments.clone()),
                        K::new("gen_ai.input", c.arguments.clone()),
                    ]);
                }
                self.tools.insert(c.id.0.clone(), tool);
            }
            Signal::ToolFinished(result, _) => {
                let Some(mut tool) = self.tools.remove(&result.id.0) else {
                    return;
                };
                let labels = [
                    K::new("gen_ai_operation_name", result.name.clone()),
                    K::new("gen_ai_operation_type", "tool"),
                    K::new("gen_ai_operation_backend", ""),
                ];
                self.export
                    .latency
                    .record(tool.start.elapsed().as_secs_f64(), &labels);
                for (kind, size) in [("input", tool.bytes), ("output", result.body.len())] {
                    if size > 0 {
                        let mut attrs = labels.to_vec();
                        attrs.push(K::new("token_type", kind));
                        self.export.tool_tokens.record(size as f64 / 4., &attrs)
                    }
                }
                if capture && visible_tool(&result.name) {
                    tool.span.set_attributes([
                        K::new("gen_ai.tool.output", result.body.clone()),
                        K::new("gen_ai.output", result.body.clone()),
                    ]);
                }
                tool.span.end()
            }
            Signal::Stopped(report) => {
                if let Stop::Failed(e) = report.stop {
                    self.finish_call(Usage::default(), Some(e));
                    self.agent.span().set_status(Status::error(code(e)));
                    self.root.span().set_status(Status::error(code(e)));
                }
                self.tools.clear();
                if let Some(n) = report.usage.total {
                    self.root.span().set_attribute(K::new(
                        "gen_ai.usage.total_tokens",
                        i64::try_from(n).unwrap_or(i64::MAX),
                    ))
                }
                if capture && !report.answer.is_empty() {
                    self.root.span().set_attribute(K::new("gen_ai.output",json!({"messages":[{"role":"model","parts":[{"type":"text","content":report.answer}]}]}).to_string()));
                    self.root.span().add_event(
                        "gen_ai.choice",
                        vec![
                            K::new("message.parts.0.type", "text"),
                            K::new("message.parts.0.text", report.answer.clone()),
                        ],
                    );
                }
                self.agent.span().end();
                self.root.span().end();
            }
            _ => {}
        }
    }
}
impl Hook for Observer {
    fn before_model(&self, _: &RunContext<'_>, r: &Request<'_>, _: &mut Tail) -> Result<()> {
        if let Ok(mut turn) = self.0.lock() {
            turn.request(r)
        }
        Ok(())
    }
    fn observe(&self, _: &RunContext<'_>, event: &Signal<'_>) {
        if !matches!(event, Signal::Preview(..))
            && let Ok(mut turn) = self.0.lock()
        {
            turn.observe(event)
        }
    }
}
