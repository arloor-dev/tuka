//! Desktop controllers and explicit, manifest-bound standalone profiles.
mod registry;
pub use registry::{Lease, Runs};
mod browser;
mod desktop;
pub use browser::Request as BrowserRequest;
mod journal;
pub use journal::{Evidence, step_action};
mod native;
mod overlay;
mod screen;
pub(crate) use screen::BROWSER_IMAGES;
pub use screen::Selected;
mod command;
use crate::declaration;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use tuka_runtime::{
    Access, Error, Hook, Registry, Request, Result, RunContext, Scope, Tail, Tool, ToolContext,
    ToolResult, async_trait,
    message::{MessageId, Output},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Browser,
    Computer,
}
impl Device {
    pub fn parent(self) -> &'static str {
        match self {
            Self::Browser => "browser_agent",
            Self::Computer => "computer_agent",
        }
    }
    pub fn agent(self) -> &'static str {
        match self {
            Self::Browser => "tuka_browser_subagent",
            Self::Computer => "tuka_computer_subagent",
        }
    }
    pub fn cli(self) -> &'static str {
        match self {
            Self::Browser => "agent_browser",
            Self::Computer => "computer_ctl",
        }
    }
    pub fn named(parent: &str) -> Option<Self> {
        match parent {
            "browser_agent" => Some(Self::Browser),
            "computer_agent" => Some(Self::Computer),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    browser: Option<Driver>,
    computer: Option<Driver>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Driver {
    #[serde(skip)]
    managed: Option<desktop::Managed>,
    binary: PathBuf,
    sha256: String,
    calls: Vec<Vec<String>>,
    #[serde(default)]
    browser: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    session: String,
    cdp_port: Option<u16>,
}
fn regular(path: &Path, max: u64) -> Result<std::fs::File> {
    if !path.is_absolute() || !path.canonicalize().is_ok_and(|p| p == path) {
        return Err(Error::Denied);
    }
    let file = std::fs::File::open(path).map_err(|_| Error::Denied)?;
    let m = file.metadata().map_err(|_| Error::Denied)?;
    if !m.is_file() || m.len() == 0 || m.len() > max {
        return Err(Error::Denied);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.mode() & 0o022 != 0 || m.nlink() != 1 {
            return Err(Error::Denied);
        }
    }
    Ok(file)
}
impl Driver {
    pub fn browser(&self) -> &str {
        &self.browser
    }
    pub fn profile(&self) -> &str {
        &self.profile
    }
    fn verify(&self) -> Result<()> {
        let mut file = regular(&self.binary, 256 << 20)?;
        let mut hash = Sha256::new();
        let mut buf = [0u8; 64 << 10];
        loop {
            let n = file.read(&mut buf).map_err(|_| Error::Denied)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n])
        }
        if self.sha256 != format!("{:x}", hash.finalize()) {
            return Err(Error::Denied);
        }
        Ok(())
    }
    fn validate(&self, device: Device) -> Result<()> {
        if self.calls.is_empty() || self.calls.len() > 256 {
            return Err(Error::Config);
        }
        if device == Device::Browser {
            if !matches!(self.browser.as_str(), "edge" | "chrome")
                || self.profile.is_empty()
                || self.profile.len() > 100
                || self.profile.chars().any(char::is_control)
                || self.cdp_port.unwrap_or(0) == 0
                || self.session.is_empty()
                || self.session.len() > 64
                || !self
                    .session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(Error::Config);
            }
        } else if self.cdp_port.is_some()
            || !self.browser.is_empty()
            || !self.profile.is_empty()
            || !self.session.is_empty()
        {
            return Err(Error::Config);
        }
        for args in &self.calls {
            command::validate(device, args)?;
        }
        self.verify()
    }
}
#[derive(Clone, Default)]
pub struct Controllers {
    desktop: Option<Arc<desktop::Desktop>>,
    browser: Option<Arc<Driver>>,
    computer: Option<Arc<Driver>>,
    authority: Option<String>,
}
impl Controllers {
    /// The configuration and binaries are approved outside the workspace,
    /// including the exact argv of each allowed effect. A new digest denotes
    /// a new host profile and must not inherit the old queue.
    pub fn trusted(path: &Path, digest: &str, excluded: &[PathBuf]) -> Result<Self> {
        let roots = excluded
            .iter()
            .map(|p| p.canonicalize().map_err(|_| Error::Denied))
            .collect::<Result<Vec<_>>>()?;
        let outside = |p: &Path| !roots.iter().any(|r| p.starts_with(r));
        let path = path.canonicalize().map_err(|_| Error::Denied)?;
        if !outside(&path) {
            return Err(Error::Denied);
        }
        let mut raw = vec![];
        regular(&path, 256 << 10)?
            .take(256 << 10)
            .read_to_end(&mut raw)
            .map_err(|_| Error::Denied)?;
        if format!("{:x}", Sha256::digest(&raw)) != digest {
            return Err(Error::Denied);
        }
        let spec: Manifest = serde_json::from_slice(&raw).map_err(|_| Error::Config)?;
        if spec.browser.is_none() && spec.computer.is_none() {
            return Err(Error::Config);
        }
        for (device, driver) in [
            (Device::Browser, &spec.browser),
            (Device::Computer, &spec.computer),
        ] {
            if let Some(driver) = driver {
                if !outside(&driver.binary) {
                    return Err(Error::Denied);
                }
                driver.validate(device)?;
            }
        }
        Ok(Self {
            desktop: None,
            browser: spec.browser.map(Arc::new),
            computer: spec.computer.map(Arc::new),
            authority: Some(digest.into()),
        })
    }
    pub fn authority(&self) -> Option<&str> {
        self.authority.as_deref()
    }
    pub fn driver(&self, device: Device) -> Option<Arc<Driver>> {
        match device {
            Device::Browser => self.browser.clone(),
            Device::Computer => self.computer.clone(),
        }
    }
}

/// A controller exists for one isolated child session. Only receipts
/// committed to that session may supply images to a subsequent generation.
pub struct Controller {
    device: Device,
    driver: Arc<Driver>,
    scope: Scope,
    screen: screen::Screen,
}
impl Controller {
    pub fn open(
        scope: &Scope,
        device: Device,
        driver: Arc<Driver>,
        images: bool,
    ) -> Result<Arc<Self>> {
        if scope.agent != device.agent() || scope.app != scope.agent {
            return Err(Error::Denied);
        }
        Ok(Arc::new(Self {
            device,
            scope: scope.clone(),
            screen: screen::Screen::new(
                device,
                images,
                driver.managed.as_ref().map(|m| m.shots.clone()),
            )?,
            driver,
        }))
    }
    pub fn register(self: &Arc<Self>, registry: &mut Registry) -> Result<()> {
        registry.register(
            declaration(self.device.cli())?,
            Access::Control,
            false,
            self.clone(),
        )?;
        if self.screen.enabled {
            registry.register(
                declaration("crop_screenshot")?,
                Access::Read,
                false,
                self.clone(),
            )?;
        }
        Ok(())
    }
    pub fn select(&self, names: &[String]) -> Result<Vec<Selected>> {
        self.screen.select(names)
    }
}

#[async_trait]
impl Tool for Controller {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        if ctx.run.scope != &self.scope || ctx.run.origin.plan {
            return ToolResult::error("controller denied");
        }
        let result = match ctx.call.name.as_str() {
            "crop_screenshot" if self.screen.enabled => self.screen.crop(ctx),
            name if name == self.device.cli() => self.command(ctx).await,
            _ => Err(Error::Denied),
        };
        match result {
            Ok(v) => ToolResult::json(v),
            Err(Error::Unresolved) => ToolResult {
                outcome: tuka_runtime::Outcome::Interrupted,
                ..ToolResult::error("controller outcome unknown")
            },
            Err(e) => ToolResult::error(e.to_string()),
        }
    }
    fn committed(&self, ctx: &RunContext<'_>, anchor: &MessageId, output: &Output) {
        if ctx.scope == &self.scope {
            self.screen.confirm(anchor, output)
        }
    }
}
impl Hook for Controller {
    fn observe(&self, ctx: &RunContext<'_>, signal: &tuka_runtime::Signal<'_>) {
        if ctx.scope != &self.scope {
            return;
        }
        if self.browser_memory()
            && let tuka_runtime::Signal::Committed(entry) = signal
            && matches!(entry.change, tuka_runtime::Change::Model { .. })
        {
            self.screen.advance();
        }
        if let Some(m) = &self.driver.managed {
            m.journal.observe(signal);
        }
    }
    fn before_model(
        &self,
        ctx: &RunContext<'_>,
        request: &Request<'_>,
        tail: &mut Tail,
    ) -> Result<()> {
        if ctx.scope != &self.scope {
            return Err(Error::Conflict);
        }
        self.screen.inject(tail, request.temporary_images())
    }
}
