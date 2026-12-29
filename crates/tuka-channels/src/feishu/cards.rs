use super::*;
use uuid::Uuid;
#[derive(Clone)]
pub enum Target {
    Reply(String),
    Chat(String),
    Open(String),
}
pub struct Card {
    client: Client,
    id: String,
    sequence: u32,
    pub message: String,
    sent: String,
}
/// Persist only identifiers and the last CardKit sequence, not callback tokens or form data.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct CardReceipt {
    pub message: String,
    id: String,
    sequence: u32,
}
impl Client {
    pub async fn send(&self, target: &Target, kind: &str, body: Value) -> Result<String> {
        let mut request =
            json!({"msg_type":kind,"content":body.to_string(),"uuid":Uuid::new_v4().to_string()});
        let path = match target {
            Target::Reply(mid) => format!("im/v1/messages/{}/reply", valid(mid)?),
            Target::Chat(id) | Target::Open(id) => {
                let param = if matches!(target, Target::Open(_)) {
                    "open_id"
                } else {
                    "chat_id"
                };
                request["receive_id"] = json!(valid(id)?);
                format!("im/v1/messages?receive_id_type={param}")
            }
        };
        let response = self.call(Method::POST, &path, Some(request)).await?;
        Ok(field(&response["data"], "message_id").to_owned())
    }
    pub async fn notice(&self, message: &str, text: &str) -> Result<()> {
        let chars = text.chars().collect::<Vec<_>>();
        for chunk in chars.chunks(3500) {
            self.send(
                &Target::Reply(message.to_owned()),
                "text",
                json!({"text":chunk.iter().collect::<String>()}),
            )
            .await?;
        }
        Ok(())
    }
    pub async fn update_card(&self, mid: &str, card: Value) -> Result<()> {
        self.call(
            Method::PATCH,
            &format!("im/v1/messages/{}", valid(mid)?),
            Some(json!({"content":card.to_string()})),
        )
        .await?;
        Ok(())
    }
    pub async fn card(&self, target: &Target, title: &str) -> Result<Card> {
        let mut elements = vec![];
        if !title.trim().is_empty() {
            let line = title.trim().replace('\n', " ").replace('*', "");
            elements.push(json!({"tag":"markdown","element_id":"stream_title","content":format!("**{line}**")}));
        }
        elements.push(json!({"tag":"markdown","element_id":"stream_md","content":"*思考中…*"}));
        let payload = json!({"schema":"2.0","config":{"streaming_mode":true,"summary":{"content":title.trim()}},"body":{"elements":elements}});
        let resp = self
            .call(
                Method::POST,
                "cardkit/v1/cards",
                Some(json!({"type":"card_json","data":payload.to_string()})),
            )
            .await?;
        let id = valid(field(&resp["data"], "card_id"))?;
        let message = self
            .send(
                target,
                "interactive",
                json!({"type":"card","data":{"card_id":id}}),
            )
            .await?;
        Ok(Card {
            client: self.clone(),
            id: id.to_owned(),
            sequence: 0,
            message,
            sent: String::new(),
        })
    }
}
impl Card {
    pub async fn content(&mut self, full: &str) -> Result<()> {
        if full.is_empty() || self.sent == full {
            return Ok(());
        }
        self.sequence += 1;
        self.client.call(Method::PUT,&format!("cardkit/v1/cards/{}/elements/stream_md/content",self.id),
            Some(json!({"uuid":Uuid::new_v4().to_string(),"content":full,"sequence":self.sequence}))).await?;
        self.sent = full.to_owned();
        Ok(())
    }
    pub async fn close(&mut self, full: &str) -> Result<()> {
        let final_flush = self.content(full).await;
        self.sequence += 1;
        self.client
            .call(
                Method::PATCH,
                &format!("cardkit/v1/cards/{}/settings", self.id),
                Some(
                    json!({"uuid":Uuid::new_v4().to_string(),"sequence":self.sequence,
                "settings":json!({"config":{"streaming_mode":false}}).to_string()}),
                ),
            )
            .await?;
        final_flush
    }
    /// Replace the closed stream with a non-streaming interactive card.
    pub async fn replace(self, card: Value) -> Result<CardReceipt> {
        let sequence = self.sequence + 1;
        self.client
            .call(
                Method::PUT,
                &format!("cardkit/v1/cards/{}", self.id),
                Some(
                    json!({"uuid":Uuid::new_v4().to_string(),"sequence":sequence,
                "card":{"type":"card_json","data":card.to_string()}}),
                ),
            )
            .await?;
        Ok(CardReceipt {
            message: self.message,
            id: self.id,
            sequence,
        })
    }
}
impl Client {
    /// Replace a single component without reconstructing the rendered prose
    /// and uploaded image keys from a previous turn.
    pub async fn replace_element(
        &self,
        card: &CardReceipt,
        element_id: &str,
        element: Value,
    ) -> Result<()> {
        let path = format!(
            "cardkit/v1/cards/{}/elements/{}",
            valid(&card.id)?,
            valid(element_id)?
        );
        let payload = json!({"uuid":Uuid::new_v4().to_string(),"sequence":card.sequence + 1,
            "element":element.to_string()});
        // A click may still be awaiting its WebSocket ACK. Retry only a
        // rejected edit, never an unknown outcome, with the original UUID.
        for delay in [100, 400, 1000, 2000] {
            match self.call(Method::PUT, &path, Some(payload.clone())).await {
                Err(Error::Api(200810)) => tokio::time::sleep(Duration::from_millis(delay)).await,
                r => return r.map(|_| ()),
            }
        }
        self.call(Method::PUT, &path, Some(payload))
            .await
            .map(|_| ())
    }
    pub async fn replace(&self, message: &str, token: &str, card: Value) -> Result<()> {
        if !token.is_empty()
            && self
                .call(
                    Method::POST,
                    "interactive/v1/card/update",
                    Some(json!({"token":token,"card":card})),
                )
                .await
                .is_ok()
        {
            return Ok(());
        }
        self.update_card(message, card).await
    }
}
/// Preserve Markdown, including verbatim examples in inline and fenced code.
/// Native CardKit image keys pass through untouched. The host resolves all
/// other sources with the exact workspace and media owner of this run.
pub struct Image<'a> {
    pub range: std::ops::Range<usize>,
    pub alt: &'a str,
    pub original: &'a str,
    pub source: &'a str,
}
pub fn images(mut body: &str, complete: bool) -> (&str, Vec<Image<'_>>) {
    if !complete && let Some(i) = body.rfind("![") {
        let tail = &body[i..];
        if !tail.contains('\n')
            && !crate::TOKENS
                .captures_iter(tail)
                .any(|c| c.get(2).is_some())
        {
            body = &body[..i]
        }
    }
    (
        body,
        crate::TOKENS
            .captures_iter(body)
            .filter_map(|c| {
                let original = c.get(2)?.as_str();
                let source = original
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>');
                if source.strip_prefix("img_").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                }) {
                    return None;
                }
                Some(Image {
                    range: c.get(0)?.range(),
                    alt: c.get(1)?.as_str(),
                    source,
                    original,
                })
            })
            .collect(),
    )
}
