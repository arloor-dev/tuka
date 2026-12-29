//! Host for an explicit local coding task. Credentials never appear in argv.
#![forbid(unsafe_code)]
use clap::Parser;
use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};
use tuka_agent::{CodingAgent, Task, coding_scope};
use tuka_provider::{Config, Profile, Provider, Thinking};
use tuka_runtime::{
    CancellationToken, Documents, Error, Hook, Model, Permissions, Result, RunContext, Session,
    Signal,
};
use tuka_tools::{CodingTools, CommandGrant, skills::Sources};

#[derive(Parser)]
#[command(
    name = "tuka-code",
    about = "Run an explicit Tuka coding task with a Rust model and tools"
)]
struct Args {
    /// Bind a specific project directory. Repeat to add another project.
    #[arg(long, required_unless_present = "list_models")]
    workspace: Vec<PathBuf>,
    /// Dedicated private state directory. TUKA_RUNTIME_KEY enables SQLCipher.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Use an encrypted OAuth credential slot for OpenAI or Vertex.
    #[arg(long, requires = "state_dir")]
    oauth_slot: Option<String>,
    /// Select this isolated session instead of allocating a new id.
    #[arg(long, requires = "state_dir")]
    session: Option<String>,
    /// Resume the last safe model step without repeating tool calls.
    #[arg(long,requires="session",conflicts_with_all=["task","verify","compact_keep"])]
    resume: bool,
    /// Inspect unknown effects and the resume cursor offline, without a provider.
    #[arg(long, requires="session", conflicts_with_all=["task","resume","verify","compact_keep","reconcile_stdin","oauth_slot"])]
    review: bool,
    /// Record externally verified receipts from stdin, without resuming.
    #[arg(long, requires="session", conflicts_with_all=["task","resume","verify","compact_keep","oauth_slot"])]
    reconcile_stdin: bool,
    /// Compact completed history before this new task. Retain N whole turns.
    #[arg(long, requires = "session")]
    compact_keep: Option<usize>,
    /// Read the task from standard input when omitted.
    #[arg(long)]
    task: Option<String>,
    /// File named in the task. Repeat to include more paths. Does not grant access.
    #[arg(long, conflicts_with_all=["resume","review","reconcile_stdin","list_models"])]
    scope_path: Vec<String>,
    /// After a successful task, submit this review request with the scoped text
    /// diffs in a fresh read-only session. No writer conversation is shared.
    #[arg(long, requires = "scope_path")]
    review_task: Option<String>,
    /// chat, responses, oauth, compatible, open_code, deepseek, grok, developer or vertex.
    #[arg(long, required_unless_present_any=["review","reconcile_stdin"])]
    profile: Option<Profile>,
    /// Trusted API base including /v1 for OpenAI, origin for Gemini.
    /// Credentials come from TUKA_MODEL_TOKEN. HTTP requires a loopback IP.
    #[arg(long, required_unless_present_any=["review","reconcile_stdin"])]
    base_url: Option<String>,
    #[arg(long, required_unless_present_any=["list_models","review","reconcile_stdin"])]
    model: Option<String>,
    /// Print catalog metadata and exit without opening a project or session.
    #[arg(long, conflicts_with_all = ["task","resume","compact_keep","session","review","reconcile_stdin"])]
    list_models: bool,
    #[arg(long, default_value = "local")]
    connection: String,
    /// Google Cloud project for Vertex AI.
    #[arg(long)]
    project: Option<String>,
    #[arg(long, default_value = "global")]
    location: String,
    #[arg(long, default_value = "auto")]
    thinking: Thinking,
    #[arg(long, default_value_t = 32)]
    max_calls: u64,
    /// Local input budget. Provider defaults apply when omitted.
    #[arg(long)]
    max_input_tokens: Option<u64>,
    /// Trigger a foreground summary at this fraction of the input budget.
    #[arg(long, default_value_t = 0.95)]
    trigger_ratio: f64,
    /// Allow file changes through the workspace-bound tools.
    #[arg(long)]
    allow_write: bool,
    /// Grant this exact command in the first workspace. Commands are not sandboxed.
    #[arg(long)]
    allow_command: Vec<String>,
    /// Require a successful receipt for this command. Also requires --allow-command.
    #[arg(long)]
    verify: Vec<String>,
    /// Use this directory for the user guidance and local skill search.
    #[arg(long)]
    home: Option<PathBuf>,
    /// Emit tool names and model step numbers to stderr.
    #[arg(long)]
    progress: bool,
}
struct Progress;
impl Hook for Progress {
    fn observe(&self, _: &RunContext<'_>, signal: &Signal<'_>) {
        match signal {
            Signal::Generating(t) => eprintln!("model effect={} attempt={}", t.effect, t.attempt),
            Signal::ToolStarted(call) => eprintln!("tool {:?}", call.name),
            Signal::ModelError(_, e) => eprintln!("{e}"),
            _ => (),
        }
    }
}

fn directory(path: PathBuf) -> Result<PathBuf> {
    let p = path.canonicalize().map_err(|_| Error::Config)?;
    if !p.is_dir() {
        return Err(Error::Config);
    }
    Ok(p)
}

async fn execute(args: Args) -> Result<bool> {
    if args.max_calls == 0 || args.verify.iter().any(|s| !args.allow_command.contains(s)) {
        return Err(Error::Config);
    }
    if args.review || args.reconcile_stdin {
        let roots = args
            .workspace
            .into_iter()
            .map(directory)
            .collect::<Result<Vec<_>>>()?;
        let key = tuka_store::Key::from_env("TUKA_RUNTIME_KEY")?;
        let store = Arc::new(tuka_store::Store::isolated(
            args.state_dir.ok_or(Error::Config)?,
            &roots,
            key.as_ref(),
        )?);
        let mut scope = coding_scope("local");
        scope.session = args.session.ok_or(Error::Config)?;
        let mut session = Session::open(scope, store)?;
        if session.entries().is_empty() {
            return Err(Error::Input);
        }
        let value = if args.reconcile_stdin {
            let mut bytes = Vec::new();
            io::stdin()
                .take((1 << 20) + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Input)?;
            if bytes.len() > 1 << 20 {
                return Err(Error::Input);
            }
            serde_json::from_slice::<tuka_agent::review::Settlement>(&bytes)
                .map_err(|_| Error::Input)?
                .commit(&mut session)?
        } else {
            tuka_agent::review::status(&session)?
        };
        println!("{value}");
        return Ok(true);
    }
    let profile = args.profile.ok_or(Error::Config)?;
    let mut config = Config::new(
        profile,
        args.base_url.ok_or(Error::Config)?,
        args.connection.clone(),
        args.model.unwrap_or_else(|| "catalog".into()),
    );
    config.project = args.project;
    config.max_input_tokens = args.max_input_tokens;
    config.trigger_ratio = args.trigger_ratio;
    config.location = args.location;
    config.thinking = args.thinking;
    if args.list_models {
        let storage = match (args.state_dir, args.oauth_slot.as_deref()) {
            (Some(path), Some(_)) => {
                let key = tuka_store::Key::from_env("TUKA_RUNTIME_KEY")?.ok_or(Error::Config)?;
                let roots = args
                    .workspace
                    .into_iter()
                    .map(directory)
                    .collect::<Result<Vec<_>>>()?;
                Some(
                    Arc::new(tuka_store::Store::isolated(path, &roots, Some(&key))?)
                        as Arc<dyn Documents>,
                )
            }
            (None, None) => None,
            _ => return Err(Error::Config),
        };
        let provider = Provider::from_env(config, args.oauth_slot.as_deref(), storage)?;
        let models = provider.catalog().await?;
        println!(
            "{}",
            serde_json::to_string_pretty(&models).map_err(|_| Error::Protocol)?
        );
        return Ok(true);
    }
    let task = if args.resume {
        String::new()
    } else if let Some(task) = args.task {
        task
    } else {
        let mut line = String::new();
        io::stdin()
            .take((1 << 20) + 1)
            .read_to_string(&mut line)
            .map_err(|_| Error::Input)?;
        line
    };
    if (!args.resume && task.trim().is_empty()) || task.len() > 1 << 20 {
        return Err(Error::Input);
    }
    let sources = Sources {
        roots: args
            .workspace
            .into_iter()
            .map(directory)
            .collect::<Result<Vec<_>>>()?,
        home: args.home.map(directory).transpose()?,
        ..Sources::default()
    };
    let mut scope = coding_scope("local");
    if let Some(session) = args.session {
        scope.session = session;
    }
    scope.validate()?;
    let store = if let Some(state) = args.state_dir {
        let key = tuka_store::Key::from_env("TUKA_RUNTIME_KEY")?;
        let store = tuka_store::Store::isolated(&state, &sources.roots, key.as_ref())?;
        Some(Arc::new(store))
    } else {
        None
    };
    let provider = Provider::from_env(
        config,
        args.oauth_slot.as_deref(),
        store
            .as_ref()
            .map(|s| s.clone() as Arc<dyn tuka_runtime::Documents>),
    )?;
    let mut session = if let Some(s) = &store {
        Session::open(scope, s.clone())?
    } else {
        Session::new(scope)?
    };
    let snapshot = if let Some(s) = &store {
        // Never send earlier turns to another endpoint on resume. This does
        // not grant tools or persist model credentials.
        let mut binding = serde_json::json!({"sources":sources,"route":provider.route(),"connection":args.connection});
        if args.thinking != Thinking::Auto {
            binding["thinking"] = serde_json::json!(args.thinking)
        }
        let name = "binding.v1";
        if let Some(doc) = s.get(session.scope(), name)? {
            let previous: serde_json::Value =
                serde_json::from_slice(&doc.body).map_err(|_| Error::Storage)?;
            if previous != binding {
                return Err(Error::Conflict);
            }
        } else if session.entries().is_empty() && !args.resume {
            s.put(session.scope(), name, 0, binding.to_string().as_bytes())?;
        } else {
            return Err(Error::Conflict);
        }
        sources.persisted(&session, s.as_ref())?
    } else {
        sources.freeze(None, "")?
    };
    let grants = Permissions {
        write: args.allow_write,
        command: !args.allow_command.is_empty(),
        ..Permissions::default()
    };
    let provider = Arc::new(provider);
    let commands: Vec<_> = args
        .allow_command
        .into_iter()
        .map(CommandGrant::at_root)
        .collect();
    let build = |snap: &tuka_tools::skills::Snapshot| -> Result<CodingAgent> {
        let tools = CodingTools {
            desktop: false,
            roots: sources.roots.clone(),
            denied: sources.denied.clone(),
            commands: commands.clone(),
        };
        let mut agent = CodingAgent::new(
            provider.clone(),
            tools,
            snap,
            profile.codex(),
            args.max_calls,
        )?;
        if args.progress {
            agent = agent.with_hook(Arc::new(Progress));
        }
        Ok(agent)
    };
    let mut agent = build(&snapshot)?;
    let cancel = CancellationToken::new();
    let interrupt = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            interrupt.cancel();
        }
    });
    if let Some(n) = args.compact_keep
        && agent.compact(&mut session, n, cancel.clone()).await?
    {
        let snapshot = sources.persisted(&session, store.as_deref().ok_or(Error::Config)?)?;
        agent = build(&snapshot)?;
    }
    let task = Task {
        task,
        scope_paths: args.scope_path,
        verify_commands: args.verify,
        ..Task::default()
    };
    let baseline = if let Some(review_task) = args.review_task {
        Some(
            agent
                .baseline(
                    &session,
                    Task {
                        task: review_task,
                        scope_paths: task.scope_paths.clone(),
                        ..Default::default()
                    },
                )
                .await?,
        )
    } else {
        None
    };
    let report = if let Some(store) = store {
        agent
            .durable(
                &mut session,
                store.as_ref(),
                (!args.resume).then_some(&task),
                &grants,
                cancel.clone(),
            )
            .await?
    } else {
        agent
            .run(&mut session, &task, &grants, cancel.clone())
            .await?
    };
    let mut complete = !report.partial;
    let mut output = serde_json::to_value(&report).map_err(|_| Error::Storage)?;
    if let Some(baseline) = baseline
        && complete
    {
        match agent.inspect(&session, baseline, cancel).await {
            Ok(inspection) => {
                complete = inspection.complete;
                output["inspection"] =
                    serde_json::to_value(inspection).map_err(|_| Error::Storage)?;
            }
            Err(error) => {
                complete = false;
                output["inspection"] =
                    serde_json::json!({"complete":false,"error":error.to_string()});
            }
        }
        if !complete {
            output["partial"] = true.into();
            output["stop_reason"] = "inspection_incomplete".into();
        }
    }
    serde_json::to_writer(io::stdout().lock(), &output).map_err(|_| Error::Storage)?;
    println!();
    Ok(complete)
}

#[tokio::main]
async fn main() -> ExitCode {
    match execute(Args::parse()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("tuka-code: {error}");
            ExitCode::from(2)
        }
    }
}
