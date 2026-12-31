use super::*;
use tuka_channels::weixin::Service;
mod commands;
mod delivery;
mod feishu;
mod input;
mod login;
mod weixin;

pub(super) struct Channels {
    fs: Mutex<feishu::Link>,
    owners: Mutex<HashMap<String, std::sync::Weak<Host>>>,
    wx_client: Service,
    recent: Mutex<HashMap<String, Vec<String>>>,
    quotes: Mutex<std::collections::VecDeque<(String, String)>>,
    wx: Mutex<weixin::Link>,
    wx_login: Mutex<Option<login::Login>>,
    wx_serial: tokio::sync::Mutex<()>,
    wx_monitor: tokio::sync::Mutex<()>,
}
impl Channels {
    pub fn new() -> Result<Self> {
        let http = tuka_host::proxy::Pool::new(false, || {
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
        });
        Ok(Self {
            fs: Mutex::default(),
            owners: Mutex::default(),
            recent: Mutex::default(),
            quotes: Mutex::default(),
            wx_client: Service::new(http, concat!("Tuka/", env!("CARGO_PKG_VERSION"))),
            wx: Mutex::default(),
            wx_login: Mutex::default(),
            wx_serial: tokio::sync::Mutex::new(()),
            wx_monitor: tokio::sync::Mutex::new(()),
        })
    }
}
impl Host {
    pub fn start_channels(self: &Arc<Self>) -> Result<()> {
        self.reload_feishu()?;
        if self.local.managed || self.headless() {
            self.reload_weixin()?;
        }
        Ok(())
    }
}
