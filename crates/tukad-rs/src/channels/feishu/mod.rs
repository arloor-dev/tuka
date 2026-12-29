use super::*;
use futures_util::{future::try_join_all, stream::FuturesUnordered};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tuka_channels::{
    feishu::{Client, Config, Inbound, Reconnect, Socket},
    field,
};
use tuka_store::queue::channels::{Platform, Route};
mod menus;
mod questions;
mod stream;
pub(super) use stream::Cards;

// Reserve the turn at receipt, before the first poll. Cards and messages
// affecting the same selection must not overtake /use, /new or /unbind.
#[derive(Default)]
struct EventLanes(HashMap<(String, String), oneshot::Receiver<()>>);
impl EventLanes {
    fn reserve(&mut self, body: &Value) -> impl Future<Output = oneshot::Sender<()>> + use<> {
        let v = &body["event"];
        let (chat, thread) = if field(&body["header"], "event_type") == "card.action.trigger" {
            let action = &v["action"]["value"];
            (
                field(&v["context"], "open_chat_id"),
                if field(action, "scope_kind") == "topic" {
                    field(action, "thread_id")
                } else {
                    ""
                },
            )
        } else {
            let msg = &v["message"];
            (
                field(msg, "chat_id"),
                if field(msg, "chat_type") == "p2p" {
                    ""
                } else {
                    field(msg, "thread_id")
                },
            )
        };
        self.0
            .retain(|_, tail| matches!(tail.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        let (done, tail) = oneshot::channel();
        let previous = self.0.insert((chat.into(), thread.into()), tail);
        async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            done
        }
    }
}

#[derive(Default)]
pub(in crate::channels) struct Link {
    current: Option<Client>,
    token: CancellationToken,
    state: Value,
}
impl Link {
    fn set(&mut self, h: &Host, state: &str, error: &str) {
        let next = json!({"state":state,"error":error});
        if self.state != next {
            self.state = next;
            h.publish("feishu_status", self.state.clone());
        }
    }
}
impl Host {
    fn feishu_config(&self) -> Config {
        self.profiles()
            .settings
            .as_ref()
            .map(|s| s.feishu())
            .unwrap_or_default()
    }
    pub(crate) fn feishu_status(&self) -> Value {
        self.channels
            .fs
            .lock()
            .ok()
            .map(|v| v.state.clone())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({"state":"disabled","error":""}))
    }
    pub(crate) fn reload_feishu(self: &Arc<Self>) -> Result<()> {
        let cfg = self.feishu_config();
        let mut link = self.channels.fs.lock().map_err(|_| Error::Storage)?;
        // Access rules are evaluated on each message, dispatch and delivery.
        if link
            .current
            .as_ref()
            .is_some_and(|c| c.config().app == cfg.app && c.config().secret == cfg.secret)
            && !link.token.is_cancelled()
        {
            return Ok(());
        }
        link.token.cancel();
        link.current = None;
        if !cfg.enabled() {
            link.set(self, "disabled", "");
            return Ok(());
        }
        let client = Client::new(cfg).map_err(|_| Error::Config)?;
        link.current = Some(client.clone());
        link.token = self.shutdown.child_token();
        link.set(self, "connecting", "");
        let stop = link.token.clone();
        let host = self.clone();
        self.workers.spawn(async move{
            let mut cfg=Reconnect::default();
            let mut failures=0;
            loop{
                let res=tokio::select!{
                    biased;
                    _=stop.cancelled()=>return,
                    r=client.connect(&mut cfg)=>r
                };
                let error=match res{
                    Err(e)=>Some(e),
                    Ok(mut socket)=>{
                        let bot=tokio::select!{_=stop.cancelled()=>return, r=client.bot_id()=>r.unwrap_or_default()};
                        failures=0;
                        host.update_feishu(&stop,"connected","");
                        let result=tokio::select!{
                            biased;
                            _=stop.cancelled()=>None,
                            r=host.feishu_events(&client,&bot,&mut socket,&mut cfg)=>Some(r)
                        };
                        let _=timeout(Duration::from_secs(2),socket.close()).await;
                        if result.is_none(){return}
                        result.and_then(|r|r.err())
                    }
                };
                let msg=error.map(|e|e.to_string()).unwrap_or_default();
                failures+=1;
                let Some(delay)=cfg.backoff(failures)else{
                    host.update_feishu(&stop,"error",&msg);
                    stop.cancel();return
                };
                host.update_feishu(&stop,"reconnecting",&msg);
                tokio::select!{_=stop.cancelled()=>return,_=sleep(delay)=>{}}
            }
        });
        Ok(())
    }
    fn update_feishu(&self, stop: &CancellationToken, state: &str, error: &str) {
        if let Ok(mut link) = self.channels.fs.lock()
            && !stop.is_cancelled()
        {
            link.set(self, state, error)
        }
    }
    async fn feishu_events(
        self: &Arc<Self>,
        client: &Client,
        bot: &str,
        socket: &mut Socket,
        cfg: &mut Reconnect,
    ) -> tuka_channels::Result<()> {
        // Dropping this connection drops all unfinished handlers. Only a
        // completed handler yields its original frame for acknowledgement.
        let mut pending = FuturesUnordered::new();
        let mut lanes = EventLanes::default();
        loop {
            let event = socket.read(cfg, &mut pending).await?;
            let turn = lanes.reserve(&event.body);
            pending.push(async move {
                let done = turn.await;
                let head = &event.body["header"];
                let v = &event.body["event"];
                let outcome = if !field(head, "app_id").is_empty()
                    && field(head, "app_id") != client.config().app
                {
                    Ok(None)
                } else {
                    match field(head, "event_type") {
                        "im.message.receive_v1" => match Inbound::parse(v, bot) {
                            Some(msg) => self.receive_feishu(client, msg).await.map(|_| None),
                            None => Ok(None),
                        },
                        "card.action.trigger" => self.card_action(client, head, v).await,
                        _ => Ok(None),
                    }
                };
                let _ = done.send(());
                (event, outcome.map_err(|_| tuka_channels::Error::Protocol))
            });
        }
    }
    fn owner_host(self: &Arc<Self>, user: &str) -> Result<Arc<Self>> {
        if user == self.queue.owner() {
            return Ok(self.clone());
        }
        if !user.starts_with("feishu:") {
            return Err(Error::Denied);
        }
        let mut actors = self.channels.owners.lock().map_err(|_| Error::Storage)?;
        if let Some(actor) = actors.get(user).and_then(|h| h.upgrade()) {
            return Ok(actor);
        }
        actors.retain(|_, h| h.strong_count() > 0);
        let queue = Queue::new(self.store.clone(), APP, user, PRIMARY)?;
        queue.recover()?;
        let h = Arc::new(Self {
            services: self.services.clone(),
            queue,
            slots: Mutex::default(),
            updates: broadcast::channel(256).0,
        });
        actors.insert(user.to_owned(), Arc::downgrade(&h));
        Ok(h)
    }
    /// Binding applies only in private chat. A topic in a group has a
    /// separate owner even if exactly the same people participate.
    fn feishu_scope(&self, r: &Route) -> Result<(String, String)> {
        let c = self.feishu_config();
        if !c.enabled() || c.app != r.account {
            return Err(Error::Denied);
        }
        if r.chat_type == "p2p" {
            let user = match self.queue.feishu_user(&r.peer)? {
                Some(user) => user,
                None if c.unbound_dm => format!("feishu:private:{}", r.peer),
                None => return Err(Error::Denied),
            };
            return Ok((user, format!("p2p:{}", r.chat)));
        }
        if !c.groups.contains(&r.chat) {
            return Err(Error::Denied);
        }
        let key = if r.thread.is_empty() {
            format!("group:{}", r.chat)
        } else {
            format!("topic:{}:{}", r.chat, r.thread)
        };
        Ok((format!("feishu:{key}"), key))
    }
    pub(in crate::channels) fn feishu_client(&self, r: &Route) -> Result<Client> {
        if self.feishu_scope(r)?.0 != self.queue.owner() {
            return Err(Error::Denied);
        }
        let link = self.channels.fs.lock().map_err(|_| Error::Storage)?;
        link.current
            .clone()
            .filter(|c| c.config().app == r.account && !link.token.is_cancelled())
            .ok_or(Error::Denied)
    }
    fn account_notice(&self, r: &Route, cmd: &str) -> Result<String> {
        if r.chat_type != "p2p" {
            return Ok(match cmd {
                "/bind" => "请私聊机器人发送 /bind，获取 Tuka 桌面端配对码。",
                "/unbind" => "请私聊机器人发送 /unbind 解除绑定。",
                _ => "请私聊机器人发送 /whoami 查看绑定状态。",
            }
            .into());
        }
        Ok(match cmd {
            "/bind" => {
                let code = self.queue.feishu_pair(&r.peer)?;
                self.publish("feishu_bind_request", json!({"openId":r.peer,"code":code}));
                format!(
                    "配对码：`{code}`（10 分钟内有效，仅可使用一次）\n\n请打开本机 Tuka 桌面端 →「设置 → 飞书」，输入该配对码确认绑定。\n绑定后，飞书私聊与桌面端共享会话列表、模型设置、本地技能与长期记忆。"
                )
            }
            "/unbind" => {
                if self.queue.feishu_unbind(Some(&r.peer))? {
                    "已解除绑定。之后飞书私聊的对话将独立保存，且只使用内置技能。".into()
                } else {
                    "当前没有绑定的网页账号。".into()
                }
            }
            _ => {
                if self.queue.feishu_user(&r.peer)?.is_some() {
                    "已绑定网页账号：当前网页账号\n发送 /unbind 可解除绑定。".into()
                } else {
                    "当前未绑定网页账号。私聊发送 /bind 开始绑定。".into()
                }
            }
        })
    }
    async fn receive_feishu(self: &Arc<Self>, client: &Client, msg: Inbound) -> Result<()> {
        let r = Route {
            platform: Platform::Feishu,
            account: client.config().app.clone(),
            chat: msg.chat,
            chat_type: msg.chat_type,
            thread: msg.thread,
            peer: msg.peer,
            source_id: msg.message,
            workspace_file: String::new(),
            file_digest: String::new(),
        };
        let mut words = msg.text.split_whitespace();
        let verb = words.next().unwrap_or_default().to_ascii_lowercase();
        let args = words.collect::<Vec<_>>();
        let verb = verb.as_str();
        if args.is_empty() && matches!(verb, "/bind" | "/unbind" | "/whoami" | "/help") {
            if !self.queue.take_channel_command(&r)? {
                return Ok(());
            }
            let notice = if verb == "/help" {
                "可用命令：/bind（获取桌面端配对码）、/unbind、/whoami、/new、/stop、/resume（恢复队列）、/queue（查看待发）、/queue clear（清空本渠道待发）、/sessions、/use、/model、/memory、/menu".into()
            } else {
                self.account_notice(&r, verb)?
            };
            return client
                .notice(&r.source_id, &notice)
                .await
                .map_err(|_| Error::Transport);
        }
        let (user, key) = match self.feishu_scope(&r) {
            Ok(s) => s,
            Err(Error::Denied) => {
                if r.chat_type == "p2p" && self.queue.take_channel_command(&r)? {
                    client.notice(&r.source_id,"本机 Tuka 尚未绑定你的飞书账号。请发送 /bind 获取 6 位配对码，并在 Tuka 桌面端「设置 → 飞书」中输入确认后即可开始对话。").await.map_err(|_|Error::Transport)?;
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let h = self.owner_host(&user)?;
        if h.queue.channel_seen(&r)? {
            return Ok(());
        }
        let sid = h.channel_current(&r, &key)?;
        let reply = if matches!(
            verb,
            "/menu" | "/sessions" | "/plan" | "/use" | "/model" | "/memory" | "/resume" | "/queue"
        ) || matches!(verb, "/new" | "/stop") && args.is_empty()
        {
            if !h.queue.take_channel_command(&r)? {
                return Ok(());
            }
            h.feishu_command(client, &r, &key, &sid, verb, &args)
                .await?
        } else if let Some(reply) = h.answer_text(&r, &sid, &msg.text).await? {
            reply
        } else {
            let reject = if msg.images.is_empty() && msg.text.is_empty() {
                Some("暂时无法识别这条消息，请发送文本、富文本或图片内容。")
            } else if msg.images.len() > 4 {
                Some("一次最多发送 4 张图片，请减少后重试。")
            } else if msg.text.len() > 64 << 10 {
                Some("消息过长，请缩短到 64 KiB 以内后重试。")
            } else {
                None
            };
            if let Some(reason) = reject {
                h.queue.take_channel_command(&r)?;
                reason.to_owned()
            } else {
                // Join in message order, not download order. Never enqueue a
                // partial message if any of the (at most four) images fails.
                let downloads = msg.images.iter().map(|image| async {
                    let data = client
                        .download(&r.source_id, image)
                        .await
                        .map_err(|_| Error::Transport)?;
                    h.channel_image("feishu-image", data).await
                });
                let Ok(images) = try_join_all(downloads).await else {
                    return client
                        .notice(&r.source_id, "图片下载失败，未发送本条消息。")
                        .await
                        .map_err(|_| Error::Transport);
                };
                h.feishu_client(&r)?;
                h.enqueue_channel(&key, &sid, &r, json!({"message":msg.text,"images":images}))?
            }
        };
        if !reply.is_empty() && h.feishu_client(&r).is_ok() {
            client
                .notice(&r.source_id, &reply)
                .await
                .map_err(|_| Error::Transport)?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn pairing_notifies_desktop_only_for_private_requests() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let store = Store::desktop(
        &root.path().canonicalize().unwrap(),
        &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
    )
    .unwrap();
    let config = settings::Settings::load(root.path(), Some(work.path().into()), None).unwrap();
    let host = Host::desktop(Arc::new(store), config, &"x".repeat(40)).unwrap();
    let mut events = host.updates.subscribe();
    let mut route = Route {
        platform: Platform::Feishu,
        chat_type: "group".into(),
        peer: "fixture_peer".into(),
        account: String::new(),
        chat: String::new(),
        thread: String::new(),
        source_id: String::new(),
        workspace_file: String::new(),
        file_digest: String::new(),
    };
    host.account_notice(&route, "/bind").unwrap();
    assert!(events.try_recv().is_err());
    route.chat_type = "p2p".into();
    let reply = host.account_notice(&route, "/bind").unwrap();
    let request = events.try_recv().unwrap();
    assert_eq!(request.kind, "feishu_bind_request");
    assert_eq!(request.value["openId"], route.peer);
    let code = request.value["code"].as_str().unwrap();
    assert!(reply.contains(code));
    assert_eq!(host.queue.feishu_code(code, false).unwrap()["valid"], true);
}

#[tokio::test]
async fn independent_topics_overlap_but_cards_wait_for_their_message() {
    use futures_util::poll;
    let mut lanes = EventLanes::default();
    let msg = json!({"event":{"message":{"chat_id":"group","thread_id":"one"}}});
    let first = lanes.reserve(&msg);
    let card = lanes.reserve(&json!({"header":{"event_type":"card.action.trigger"},
        "event":{"context":{"open_chat_id":"group"},"action":{"value":{"scope_kind":"topic","thread_id":"one"}}}}));
    let later = lanes.reserve(&msg);
    tokio::pin!(card, later);
    assert!(poll!(&mut later).is_pending());
    assert!(poll!(&mut card).is_pending());
    let other = lanes.reserve(&json!({"event":{"message":{"chat_id":"group","thread_id":"two"}}}));
    tokio::pin!(other);
    assert!(poll!(&mut other).is_ready());
    first.await.send(()).unwrap();
    assert!(poll!(&mut later).is_pending());
    card.await.send(()).unwrap();
    assert!(poll!(&mut later).is_ready());
}
