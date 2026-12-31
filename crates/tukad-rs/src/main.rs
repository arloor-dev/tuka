//! Standalone service and Desktop child process. Isolated development
//! profiles use an explicit --state-dir and never discover product data.
#![forbid(unsafe_code)]
mod client;
mod database;
mod diagnostics;
mod endpoint;
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Parser;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{BufRead, Read, Write},
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};
use tuka_agent::main_agent::{AgentRoute, Local};
use tuka_provider::preset::{Connections, Role};
use tuka_provider::{Config, Profile, Provider, Thinking};
use tuka_runtime::{Error, Permissions, Result};
use tuka_store::desktop::Credentials;
use tuka_store::{Key, Store};
use tuka_tools::{
    CommandGrant,
    skills::Sources,
    web::{Web, WebSearch},
};
use tukad_rs::Host;
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(
    about = "Local Rust Tuka Agent Runtime. Requires a dedicated state directory and TUKA_DAEMON_TOKEN or --token-stdin."
)]
struct Args {
    /// Only literal loopback addresses are accepted.
    #[arg(long, default_value = "127.0.0.1:0")]
    addr: SocketAddr,
    /// Launch this trusted development desktop binary via the external URL
    /// contract, with a separate profile and a fresh in-memory bearer.
    #[arg(long,conflicts_with_all=["token_stdin","db_key_stdin","watch_stdin"])]
    desktop_client: Option<PathBuf>,
    /// Opt into workspace Git status and diffs with this trusted Git executable.
    #[arg(long)]
    git_executable: Option<PathBuf>,
    #[arg(long)]
    token_stdin: bool,
    /// Read the v1 database key envelope after the token.
    #[arg(long, requires = "token_stdin")]
    db_key_stdin: bool,
    #[arg(long)]
    watch_stdin: bool,
    /// Private MCP configuration pinned by SHA-256. Only managed local sessions.
    #[arg(long,requires_all=["token_stdin","watch_stdin","mcp_sha256"])]
    mcp_config: Option<PathBuf>,
    #[arg(long, requires = "mcp_config")]
    mcp_sha256: Option<String>,
    /// New private directory outside any bound project.
    #[arg(long, alias = "data-dir")]
    state_dir: PathBuf,
    /// Use an encrypted OAuth credential slot for OpenAI or Vertex.
    #[arg(long)]
    oauth_slot: Option<String>,
    #[arg(long, required = true)]
    workspace: Vec<PathBuf>,
    #[arg(long)]
    home: Option<PathBuf>,
    #[arg(long)]
    builtin_skills_dir: Option<PathBuf>,
    /// Fail startup of a session if this bundled skill is absent. Repeatable.
    #[arg(long, requires = "builtin_skills_dir")]
    require_skill: Vec<String>,
    /// Dedicated allowed target root for symlinked local skill directories.
    #[arg(long)]
    skill_link_root: Vec<PathBuf>,
    /// Reviewed JSON controller manifest outside workspaces and state.
    #[arg(long,requires_all=["token_stdin","watch_stdin","controllers_sha256"])]
    controllers: Option<PathBuf>,
    #[arg(long, requires = "controllers")]
    controllers_sha256: Option<String>,
    /// chat, responses, oauth, compatible, open_code, deepseek, grok, developer or vertex.
    #[arg(long)]
    profile: Profile,
    /// API base, including /v1 for OpenAI. Secret comes from TUKA_MODEL_TOKEN.
    #[arg(long)]
    base_url: String,
    #[arg(long)]
    model: String,
    #[arg(long, default_value = "local")]
    connection: String,
    #[arg(long)]
    project: Option<String>,
    #[arg(long, default_value = "global")]
    location: String,
    #[arg(long, default_value_t = 64)]
    max_calls: u64,
    /// Local input budget. Provider defaults apply when omitted.
    #[arg(long)]
    max_input_tokens: Option<u64>,
    /// Trigger a foreground summary at this fraction of the input budget.
    #[arg(long, default_value_t = 0.95)]
    trigger_ratio: f64,
    /// Enable low priority summaries after this many idle minutes (opt in).
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..=10080))]
    idle_compaction_minutes: Option<u64>,
    /// Minimum estimated request size. Also bounded by the provider limit.
    #[arg(long,default_value_t=85_000,value_parser=clap::value_parser!(u64).range(1..))]
    idle_compaction_min_tokens: u64,
    #[arg(long, default_value_t = 32)]
    child_max_calls: u64,
    #[arg(long)]
    max_output_tokens: Option<u32>,
    #[arg(long)]
    allow_write: bool,
    /// Exact command in the first workspace. This is not a sandbox.
    #[arg(long)]
    allow_command: Vec<String>,
    /// Explicit plaintext exports of committed plans, outside state and project roots.
    #[arg(long,requires_all=["token_stdin","watch_stdin"])]
    artifacts_dir: Option<PathBuf>,
    /// Fixed reasoning level for this model connection.
    #[arg(long, default_value = "auto")]
    thinking: Thinking,
    /// Optional separate model connection for /coding. JSON, without secrets.
    #[arg(long, requires = "allow_coding")]
    coding_route: Option<String>,
    /// Optional separate model connection for the browser child.
    #[arg(long)]
    browser_route: Option<String>,
    /// Optional separate model connection for the desktop controller child.
    #[arg(long)]
    computer_route: Option<String>,
    /// Additional owner-approved main preset, selected only by name.
    #[arg(long)]
    model_route: Vec<String>,
    /// Additional approved chat model and reasoning level on a named connection.
    #[arg(long)]
    model_option: Vec<String>,
    /// Allow explicit /coding delegation to a child with the same file grants.
    #[arg(long)]
    allow_coding: bool,
    #[arg(long)]
    allow_memory_write: bool,
    /// Grant one web origin including scheme and port. Repeatable.
    #[arg(long)]
    allow_origin: Vec<String>,
    /// Configure the separate DeepSeek search tool using TUKA_SEARCH_TOKEN.
    #[arg(long)]
    search_base_url: Option<String>,
    /// Enable native Google Search grounding on Gemini models.
    #[arg(long)]
    gemini_search: bool,
    /// Enable provider-managed code execution on Gemini models.
    #[arg(long)]
    gemini_code: bool,
    /// Model supports image input.
    #[arg(long)]
    images: bool,
    /// Permit supported document uploads for Responses/OAuth or Gemini.
    #[arg(long)]
    files: bool,
}

fn directory(path: PathBuf) -> Result<PathBuf> {
    path.canonicalize()
        .ok()
        .filter(|v| v.is_dir())
        .ok_or(Error::Config)
}
fn line() -> Result<Zeroizing<String>> {
    input_line(true)
}
fn input_line(require_newline: bool) -> Result<Zeroizing<String>> {
    let mut buf = Zeroizing::new(String::new());
    std::io::stdin()
        .lock()
        .take(8193)
        .read_line(&mut buf)
        .map_err(|_| Error::Input)?;
    if buf.len() > 8192 || (require_newline && !buf.ends_with('\n')) {
        return Err(Error::Input);
    }
    while buf.ends_with(['\n', '\r']) {
        buf.pop();
    }
    Ok(buf)
}
#[derive(Deserialize)]
struct Envelope<'a> {
    version: u8,
    mode: &'a str,
    key: Option<&'a str>,
    #[serde(rename = "databaseId", default)]
    database_id: &'a str,
    #[serde(rename = "keyProvider", default)]
    key_provider: &'a str,
}
fn db_key() -> Result<(Option<Key>, String, String)> {
    let input = line()?;
    let data: Envelope = serde_json::from_str(&input).map_err(|_| Error::Input)?;
    let key = match (data.version, data.mode, data.key) {
        (1, "plain", None) => Ok(None),
        (1, "encrypted", Some(key)) => {
            let bytes = Zeroizing::new(STANDARD.decode(key).map_err(|_| Error::Input)?);
            Ok(Some(Key::new(
                bytes.as_slice().try_into().map_err(|_| Error::Input)?,
            )))
        }
        _ => Err(Error::Input),
    }?;
    Ok((
        key,
        data.database_id.to_owned(),
        data.key_provider.to_owned(),
    ))
}
async fn signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()};
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
async fn execute(args: Args) -> Result<()> {
    if !args.addr.ip().is_loopback() {
        return Err(Error::Denied);
    }
    let token = if args.desktop_client.is_some() {
        Zeroizing::new(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ))
    } else if args.token_stdin {
        line()?
    } else {
        Zeroizing::new(std::env::var("TUKA_DAEMON_TOKEN").map_err(|_| Error::Config)?)
    };
    let key = if args.db_key_stdin {
        db_key()?.0
    } else {
        Key::from_env("TUKA_RUNTIME_KEY")?
    };
    let mut config = Config::new(args.profile, args.base_url, &args.connection, args.model);
    config.project = args.project;
    config.thinking = args.thinking;
    config.max_input_tokens = args.max_input_tokens;
    config.trigger_ratio = args.trigger_ratio;
    config.location = args.location;
    config.summary = matches!(
        args.profile,
        Profile::Oauth | Profile::Responses | Profile::Grok
    );
    let sources = Sources {
        roots: args
            .workspace
            .into_iter()
            .map(directory)
            .collect::<Result<Vec<_>>>()?,
        home: args.home.map(directory).transpose()?,
        bundled: args.builtin_skills_dir.map(directory).transpose()?,
        required_builtins: args.require_skill.into_iter().collect(),
        link_roots: args
            .skill_link_root
            .into_iter()
            .map(directory)
            .collect::<Result<_>>()?,
        ..Default::default()
    };
    let mut local = Local::new(sources);
    local.codex = args.profile.codex();
    local.thinking = json!(args.thinking).as_str().ok_or(Error::Config)?.into();
    local.images = args.images;
    if args.files
        && !matches!(
            args.profile,
            Profile::Responses | Profile::Oauth | Profile::Developer | Profile::Vertex
        )
    {
        return Err(Error::Unsupported);
    }
    local.files = args.files;
    local.max_image_dimension = (args.profile == Profile::Deepseek).then_some(8192);
    local.managed = args.token_stdin && args.watch_stdin;
    local.max_calls = args.max_calls;
    local.child_max_calls = args.child_max_calls;
    local.max_output_tokens = args.max_output_tokens;
    if let (Some(path), Some(hash)) = (args.mcp_config, args.mcp_sha256) {
        let path = path.canonicalize().map_err(|_| Error::Config)?;
        if local
            .sources
            .roots
            .iter()
            .any(|root| path.starts_with(root))
        {
            return Err(Error::Denied);
        }
        local.mcp = tuka_tools::mcp::Manager::trusted(&path, &hash)?;
    }
    local.permissions = Permissions {
        mcp: local.mcp.authority().is_some(),
        interactive: true,
        write: args.allow_write,
        command: !args.allow_command.is_empty(),
        network: !args.allow_origin.is_empty() || args.search_base_url.is_some(),
        memory: args.allow_memory_write,
        delegate: args.allow_coding,
        control: false,
    };
    local.commands = args
        .allow_command
        .into_iter()
        .map(CommandGrant::at_root)
        .collect();
    local.web = Arc::new(Web::new(&args.allow_origin)?);
    if (args.gemini_code || args.gemini_search)
        && (!args.profile.gemini() || config.model.to_ascii_lowercase().contains("gemini-2.5"))
    {
        return Err(Error::Unsupported);
    }
    local.hosted = tukad_rs::hosted(args.profile, args.gemini_search, args.gemini_code);
    local.search = match args.search_base_url {
        Some(url) if local.hosted.is_empty() => Some(Arc::new(WebSearch::deepseek(
            &url,
            std::env::var("TUKA_SEARCH_TOKEN").map_err(|_| Error::Config)?,
        )?)),
        Some(_) => return Err(Error::Config),
        None if matches!(
            args.profile,
            Profile::OpenCode | Profile::Deepseek | Profile::Compatible
        ) =>
        {
            Some(Arc::default())
        }
        None => None,
    };
    let mut roots = local.sources.roots.clone();
    roots.extend(local.sources.link_roots.iter().cloned());
    if let Some(dir) = &local.sources.bundled {
        roots.push(dir.clone())
    }
    if let Some(git) = args.git_executable {
        local.git = Some(Arc::new(tuka_tools::git::Reader::new(&git, &roots)?));
    }
    let store = Arc::new(Store::isolated(&args.state_dir, &roots, key.as_ref())?);
    if let (Some(path), Some(digest)) = (args.controllers, args.controllers_sha256) {
        let mut excluded = local.sources.roots.clone();
        excluded.push(args.state_dir.clone());
        local.controllers = tuka_tools::control::Controllers::trusted(&path, &digest, &excluded)?;
        local.permissions.control = true;
    }
    if let Some(path) = args.artifacts_dir {
        local.exports = Some(Arc::new(tuka_tools::artifacts::Exports::open(
            &path,
            &args.state_dir,
            &local.sources.roots,
        )?));
    }
    let mut connections = Connections::new(&config, args.oauth_slot.as_deref(), store.clone());
    for (role, raw, slot) in [
        (Role::Coding, args.coding_route, &mut local.coding),
        (Role::Browser, args.browser_route, &mut local.browser),
        (Role::Computer, args.computer_route, &mut local.computer),
    ] {
        if let Some(raw) = raw {
            let p = connections.load(role, &raw)?;
            *slot = Some(AgentRoute {
                provider: p.provider,
                model: p.model,
                codex: p.profile.codex(),
                thinking: p.thinking,
                images: p.images,
            });
        }
    }
    let routes = args
        .model_route
        .iter()
        .map(|raw| connections.load(Role::Main, raw))
        .collect::<Result<Vec<_>>>()?;
    let model = Arc::new(Provider::from_env(
        config,
        args.oauth_slot.as_deref(),
        Some(store.clone()),
    )?);
    let choices = args
        .model_option
        .iter()
        .map(|raw| tuka_provider::preset::Choice::load(&model, &routes, raw))
        .collect::<Result<Vec<_>>>()?;
    let host = Host::with_connections(
        store,
        local,
        model,
        args.connection,
        &token,
        routes,
        choices,
    )?;
    drop(key);
    let socket = tokio::net::TcpListener::bind(args.addr)
        .await
        .map_err(|_| Error::Transport)?;
    let addr = socket.local_addr().map_err(|_| Error::Transport)?;
    let state = directory(args.state_dir)?;
    let client = args
        .desktop_client
        .as_ref()
        .map(|path| client::launch(path, &state, &roots, host.instance_id(), addr, &token))
        .transpose()?;
    drop(token);
    if let Some(minutes) = args.idle_compaction_minutes {
        host.start_idle_compaction(minutes, args.idle_compaction_min_tokens)?;
    }
    serve(host, socket, state, args.watch_stdin, client).await
}

async fn serve(
    host: Arc<Host>,
    socket: tokio::net::TcpListener,
    state: PathBuf,
    watch_stdin: bool,
    mut client: Option<tokio::process::Child>,
) -> Result<()> {
    host.start_browser().await;
    host.start_task_retention()?;
    host.start_channels()?;
    host.recover_questions().await?;
    host.start_schedules();
    let addr = socket.local_addr().map_err(|_| Error::Transport)?;
    log::info!("tuka daemon listening address={addr}");
    let ready = json!({"ready":true,"addr":addr,"dataDir":state,"pid":std::process::id(),"bootId":host.boot_id(),"instanceId":host.instance_id()});
    writeln!(std::io::stdout(), "{ready}").map_err(|_| Error::Transport)?;
    std::io::stdout().flush().map_err(|_| Error::Transport)?;
    let eof = tuka_runtime::CancellationToken::new();
    if watch_stdin {
        let done = eof.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            log::info!("stdin closed, shutting down tukad sidecar");
            done.cancel();
        });
    }
    let server = host.serve(socket);
    tokio::pin!(server);
    let wait_client = async {
        if let Some(child) = client.as_mut() {
            child.wait().await.is_ok_and(|v| v.success())
        } else {
            std::future::pending::<bool>().await
        }
    };
    let success = tokio::select! {
        _=host.stopped()=>true,
        _=eof.cancelled()=>true,
        _=signal()=>true,
        status=wait_client=>status,
        result=&mut server=>{host.shutdown().await?; return result}
    };
    host.stop();
    let result = server.await;
    host.shutdown().await?;
    result?;
    log::info!("tukad stopped");
    if !success {
        return Err(Error::Transport);
    }
    Ok(())
}
fn profile_dir(explicit: Option<PathBuf>) -> PathBuf {
    let env = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = explicit
        .filter(|v| !v.as_os_str().is_empty())
        .or_else(|| env("TUKA_DATA_DIR"))
    {
        return path;
    }
    let home = std::env::home_dir();
    #[cfg(target_os = "macos")]
    let config = home
        .as_ref()
        .map(|dir| dir.join("Library/Application Support"));
    #[cfg(windows)]
    let config = env("APPDATA");
    #[cfg(not(any(target_os = "macos", windows)))]
    let config = env("XDG_CONFIG_HOME")
        .filter(|v| v.is_absolute())
        .or_else(|| home.as_ref().map(|dir| dir.join(".config")));
    config
        .map(|dir| dir.join("tuka"))
        .or_else(|| home.map(|dir| dir.join(".tuka")))
        .unwrap_or_else(|| PathBuf::from("data"))
}
/// The original Go CLI accepts either spelling of long flags and explicit
/// strconv booleans. Keep values opaque, including paths containing dashes.
fn product_args() -> Vec<std::ffi::OsString> {
    let mut args = std::env::args_os();
    let mut output = Vec::new();
    while let Some(raw) = args.next() {
        if raw == "--" {
            output.push(raw);
            output.extend(args);
            break;
        }
        let Some(name) = raw.to_str().and_then(|v| v.strip_prefix('-')) else {
            output.push(raw);
            continue;
        };
        let name = name.strip_prefix('-').unwrap_or(name);
        let (flag, value) = name
            .split_once('=')
            .map_or((name, None), |(k, v)| (k, Some(v)));
        match flag {
            "external-managed-restart"
            | "headless"
            | "watch-stdin"
            | "token-stdin"
            | "db-key-stdin"
            | "json"
            | "require-live"
            | "close-after" => {
                let value = match value {
                    None | Some("1" | "t" | "T" | "TRUE" | "True" | "true") => "true",
                    Some("0" | "f" | "F" | "FALSE" | "False" | "false") => "false",
                    Some(v) => v,
                };
                output.push(format!("--{flag}={value}").into())
            }
            "addr" | "data-dir" | "workspace-dir" | "builtin-skills-dir" | "db-key-file"
            | "out" | "ttl" | "url" | "task" | "profile" | "browser" | "model" | "tab-group"
            | "app" | "title" | "window" => {
                let mut normalized = std::ffi::OsString::from(format!("--{name}"));
                if value.is_none()
                    && let Some(arg) = args.next()
                {
                    normalized.push("=");
                    normalized.push(arg)
                }
                output.push(normalized)
            }
            "help" => output.push("--help".into()),
            _ => output.push(raw),
        }
    }
    output
}

#[tokio::main]
async fn main() -> ExitCode {
    #[cfg(unix)]
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new("--print-host-env")])
        && std::env::var_os("TUKA_HOSTENV_PROBE").is_some_and(|v| v == "1")
    {
        return if tuka_host::print_host_env().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let explicit = std::env::args_os().skip(1).any(|v| {
        v == "--profile" || v.to_string_lossy().starts_with("--profile=") || v == "--state-dir"
    });
    let command = std::env::args().nth(1).unwrap_or_default();
    let result = if matches!(
        command.as_str(),
        "browser" | "computer-use" | "pair" | "relay" | "lan"
    ) {
        tokio::select! {v=endpoint::run(&command)=>v,_=signal()=>Err(Error::Cancelled)}
    } else if command == "db" {
        database::run()
    } else if explicit {
        diagnostics::start(None);
        execute(Args::parse()).await
    } else {
        managed(Desktop::parse_from(product_args())).await
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if log::log_enabled!(log::Level::Error) {
                log::error!("tukad: {e}");
            } else {
                eprintln!("tukad: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

#[derive(Parser)]
#[command(
    name = "tukad",
    version = env!("APP_VERSION"),
    long_version = concat!(env!("APP_VERSION"), "\ncommit ", env!("APP_GIT_SHA"),
        "\nbuilt ", env!("APP_BUILD_TIME"), "\ntarget ", env!("APP_BUILD_TARGET"),
        "\nfeatures ", env!("APP_BUILD_FEATURES")),
    about = "Tuka Agent service. Other commands: db, relay, lan, pair, browser, computer-use."
)]
struct Desktop {
    #[arg(long)]
    addr: Option<String>,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    headless: bool,
    /// An external supervisor will relaunch this headless service after a clean exit.
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    external_managed_restart: bool,
    #[arg(long)]
    db_key_file: Option<PathBuf>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    workspace_dir: Option<PathBuf>,
    #[arg(long)]
    builtin_skills_dir: Option<PathBuf>,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    token_stdin: bool,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    db_key_stdin: bool,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    watch_stdin: bool,
}

async fn managed(args: Desktop) -> Result<()> {
    let env = |name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let headless = args.headless
        || env("TUKA_HEADLESS")
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "t"));
    if args.external_managed_restart && !headless {
        return Err(Error::Input);
    }
    let sidecar = !headless && args.watch_stdin && args.token_stdin;
    let data = profile_dir(args.data_dir);
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    if headless {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.create(&data).map_err(|_| Error::Storage)?;
    let data = directory(data)?;
    #[cfg(unix)]
    if headless {
        tukad_rs::discovery::check_control_dir(&data)?;
    }
    diagnostics::start(Some(&data));
    log::info!(
        "starting tukad version={} pid={} headless={headless} sidecar={sidecar}",
        env!("APP_VERSION"),
        std::process::id()
    );
    let mut token = if args.token_stdin {
        line()?
    } else {
        Zeroizing::new(String::new())
    };
    if token.trim().len() != token.len() {
        token = Zeroizing::new(token.trim().to_owned())
    }
    if token.is_empty() {
        *token = env("TUKA_DAEMON_TOKEN").unwrap_or_default()
    }
    if token.len() < 32 {
        let mut random = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *random).map_err(|_| Error::Storage)?;
        *token = random.iter().map(|v| format!("{v:02x}")).collect();
    }
    let key_file = if args.db_key_stdin {
        None
    } else {
        args.db_key_file
            .or_else(|| env("TUKA_DB_KEY_FILE").map(PathBuf::from))
    };
    let credentials = database::credentials(args.db_key_stdin, key_file.clone())
        .inspect_err(|e| log::error!("database credentials unavailable: {e}"))?;
    let workspace = args
        .workspace_dir
        .or_else(|| env("TUKA_WORKSPACE_DIR").map(PathBuf::from));
    let builtin = args
        .builtin_skills_dir
        .or_else(|| env("TUKA_BUILTIN_SKILLS_DIR").map(PathBuf::from))
        .or_else(|| {
            let bin = std::env::current_exe().ok()?.parent()?.to_owned();
            [
                bin.join("../Resources/builtin-skills"),
                bin.join("builtin-skills"),
                PathBuf::from("builtin-skills"),
                PathBuf::from("../builtin-skills"),
            ]
            .into_iter()
            .filter(|v| v.is_dir())
            .find_map(|v| v.canonicalize().ok())
        });
    let mut settings =
        tukad_rs::settings::Settings::service(&data, workspace, builtin, headless, sidecar)?;
    settings.external_managed_restart = args.external_managed_restart;
    if let Some(path) = key_file {
        settings.exclude_key_file(path.canonicalize().map_err(|_| Error::Config)?);
    }

    let idle = settings.idle();
    // An active writer is a launch conflict. Do not trigger the Desktop
    // key-recovery flow when another instance owns the profile.
    let guard = tuka_store::desktop::Database::lock(&data)
        .inspect_err(|e| log::error!("database lock failed: {e}"))?;
    let store = match Store::desktop_locked(guard, &credentials) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            log::error!("database initialization failed: {err}");
            if args.db_key_stdin {
                println!("{}", json!({"databaseLocked":true}));
            }
            return Err(err);
        }
    };
    drop(credentials);
    if !headless {
        tuka_host::start();
        if let Some(admin) = settings.mcp_administration() {
            tokio::spawn(async move {
                tuka_host::ready().await;
                if let Some(admin) = admin.upgrade() {
                    let _ = admin.retry_unresolved();
                }
            });
        }
    }
    let host = Host::desktop(store, settings, &token)?;
    host.start_telemetry();
    host.start_account_refresh()?;
    let (minutes, minimum) = idle.unwrap_or((20, 85000));
    host.start_idle_compaction(minutes, minimum)?;
    let addr = args
        .addr
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| env("TUKA_ADDR"))
        .unwrap_or_else(|| "127.0.0.1:18789".into());
    let socket = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|_| Error::Transport)?;
    host.start_remote().await?;
    let _control = if headless {
        Some(host.start_relay_control(&data).await?)
    } else {
        None
    };
    let _endpoint = tukad_rs::discovery::Endpoint::publish(
        &data,
        socket.local_addr().map_err(|_| Error::Transport)?,
        &token,
        &host,
        false,
    )?;
    drop(token);
    serve(
        host,
        socket,
        data,
        args.watch_stdin || args.token_stdin,
        None,
    )
    .await
}
