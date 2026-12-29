//! Offline operator commands for one explicitly selected conversation.
#![forbid(unsafe_code)]
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};
use tuka_agent::{
    coding_scope,
    main_agent::{APP, PRIMARY, instance_owner},
};
use tuka_runtime::{Documents, Error, Result, Route, Scope, Session};
use tuka_store::{
    Key, Store,
    legacy::{Archive, Binding},
};
use tuka_tools::skills::Sources;

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Main,
    Coding,
}

#[derive(Parser)]
#[command(about = "Inspect one closed Tuka session or write it to a new offline database")]
struct Args {
    /// Session identifier in the local runtime.
    #[arg(long)]
    session: String,
    /// Use 'coding' for standalone tuka-code sessions.
    #[arg(long, value_enum, default_value = "main")]
    kind: Kind,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Use the same TUKA_RUNTIME_KEY for input and output. Never overwrite.
    Export {
        #[arg(long)]
        state_dir: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// Original backend identifier for provider-specific signatures.
        #[arg(long)]
        backend: String,
        #[arg(long, default_value = "")]
        title: String,
    },
    /// Read only an offline copy. Print counts, never messages or credentials.
    Inspect {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        /// Enable offline projection of private continuations for an exact binding.
        #[arg(long,requires_all=["connection","model"])]
        backend: Option<String>,
        #[arg(long, requires = "backend")]
        connection: Option<String>,
        #[arg(long, requires = "backend")]
        model: Option<String>,
        #[arg(long, requires = "backend")]
        signed_parts: bool,
    },
}

fn export(
    store: Arc<Store>,
    scope: Scope,
    kind: Kind,
    title: &str,
    backend: &str,
    output: &Path,
) -> Result<Archive> {
    let (owner, doc) = match kind {
        Kind::Main => (instance_owner(), "instance.v1"),
        Kind::Coding => (scope.clone(), "binding.v1"),
    };
    let config = store.get(&owner, doc)?.ok_or(Error::Conflict)?;
    let mut binding: Value = serde_json::from_slice(&config.body).map_err(|_| Error::Storage)?;
    if matches!(kind, Kind::Main) {
        binding = binding["binding"].take()
    }
    let sources: Sources =
        serde_json::from_value(binding["sources"].take()).map_err(|_| Error::Storage)?;
    let mut context = store.archive_context(&scope)?;
    if context.roots.is_empty() {
        context.roots = sources.roots.clone()
    }
    for root in sources
        .roots
        .into_iter()
        .chain(sources.link_roots)
        .chain(sources.bundled)
    {
        if output.starts_with(&root)
            || output.starts_with(root.canonicalize().map_err(|_| Error::Denied)?)
        {
            return Err(Error::Denied);
        }
    }
    let default = binding["connection"].as_str().ok_or(Error::Storage)?;
    if context.connection.is_empty() {
        context.connection = default.into()
    }
    let selected = if context.connection == default {
        &binding
    } else {
        &binding["routes"][&context.connection]
    };
    let mut route: Route =
        serde_json::from_value(selected["route"].clone()).map_err(|_| Error::Conflict)?;
    if context.model.is_empty() {
        context.thinking = selected["thinking"].as_str().unwrap_or_default().to_owned();
    } else {
        route.model.clone_from(&context.model);
    }
    let connection = context.connection.as_str();
    let session = Session::open(scope, store)?;
    Archive::from_session(
        &session,
        &Binding {
            route: &route,
            connection,
            backend,
            title,
            context: Some(&context),
        },
    )
}

fn run(args: Args) -> Result<Value> {
    let key = Key::from_env("TUKA_RUNTIME_KEY")?;
    let mut scope = match args.kind {
        Kind::Main => Scope {
            app: APP.into(),
            agent: PRIMARY.into(),
            user: "local".into(),
            session: args.session.clone(),
        },
        Kind::Coding => coding_scope("local"),
    };
    scope.session = args.session;
    match args.action {
        Action::Export {
            state_dir,
            output,
            backend,
            title,
        } => {
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .canonicalize()
                .map_err(|_| Error::Denied)?;
            if parent.starts_with(state_dir.canonicalize().map_err(|_| Error::Denied)?) {
                return Err(Error::Denied);
            }
            let target = parent.join(output.file_name().ok_or(Error::Input)?);
            let store = Arc::new(Store::offline(&state_dir, key.as_ref())?);
            let archive = export(store.clone(), scope, args.kind, &title, &backend, &target)?;
            archive.write_new(&target, key.as_ref())?;
            Ok(json!({"events":archive.len(),"encrypted":store.encrypted()}))
        }
        Action::Inspect {
            archive,
            app,
            user,
            agent,
            backend,
            connection,
            model,
            signed_parts,
        } => {
            if let Some(s) = app {
                scope.app = s
            }
            if let Some(s) = user {
                scope.user = s
            }
            if let Some(s) = agent {
                scope.agent = s
            }
            let copy = Archive::read_copy(archive, &scope, key.as_ref())?;
            let native = match copy.restore_native() {
                Ok(session) => json!({"status":"consistent","revision":session.revision()}),
                Err(Error::Unsupported) => json!({"status":"absent"}),
                Err(e) => return Err(e),
            };
            let mut result = json!({"events":copy.len(),"native":native});
            if let Some(backend) = backend {
                let route = Route {
                    provider: "offline:inspection".into(),
                    model: model.ok_or(Error::Input)?,
                    signed_parts,
                };
                let messages = copy.project_bound(
                    &Binding {
                        route: &route,
                        connection: &connection.ok_or(Error::Input)?,
                        backend: &backend,
                        title: "",
                        context: None,
                    },
                    "",
                    "",
                )?;
                let items = messages
                    .iter()
                    .flat_map(|m| &m.blocks)
                    .filter(|b| b.replay.is_some())
                    .count();
                result["projection"] = json!({"messages":messages.len(),"privateItems":items});
            }
            Ok(result)
        }
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
