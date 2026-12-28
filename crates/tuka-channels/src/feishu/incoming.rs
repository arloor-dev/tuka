use super::*;
use sha2::{Digest, Sha256};
use std::fmt::Write;

pub struct Inbound {
    pub message: String,
    pub peer: String,
    pub chat: String,
    pub chat_type: String,
    pub thread: String,
    pub text: String,
    pub images: Vec<String>,
}
pub fn member_text(chat_type: &str, thread: &str, peer: &str, body: &str) -> Option<String> {
    if chat_type.is_empty() || chat_type == "p2p" {
        return None;
    }
    let kind = if thread.is_empty() {
        "飞书群聊成员"
    } else {
        "飞书群话题成员"
    };
    let digest = format!("{:x}", Sha256::digest(peer.as_bytes()));
    Some(format!("{kind} member-{} 说：\n\n{body}", &digest[..32]))
}
fn raw<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn escape(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn content(kind: &str, body: &Value, images: &mut Vec<String>) -> String {
    let mut image = |key: &str| {
        if !key.is_empty() && !images.iter().any(|s| s == key) {
            images.push(key.into())
        }
    };
    match kind {
        "image" => {
            image(field(body, "image_key"));
            String::new()
        }
        "text" => raw(body, "text").to_owned(),
        "post" => {
            let post = if body["content"].is_array() {
                body
            } else {
                body.get("zh_cn")
                    .or_else(|| body.get("en_us"))
                    .or_else(|| body.as_object()?.values().find(|v| v["content"].is_array()))
                    .unwrap_or(body)
            };
            let Some(rows) = post["content"].as_array() else {
                return "[rich text message]".into();
            };
            let mut lines = vec![];
            if let title = field(post, "title")
                && !title.is_empty()
            {
                lines.push(format!("**{title}**"));
                lines.push(String::new())
            }
            for row in rows {
                let mut line = String::new();
                for el in row.as_array().into_iter().flatten() {
                    let text = raw(el, "text");
                    match field(el, "tag") {
                        "md" => {
                            line.push_str(el["text"].as_str().unwrap_or_else(|| raw(el, "content")))
                        }
                        "a" => {
                            let url = field(el, "href");
                            let label = if text.is_empty() { url } else { text };
                            if url.is_empty() {
                                line += label
                            } else {
                                let _ = write!(line, "[{label}]({url})");
                            }
                        }
                        "at" => {
                            let _ = write!(
                                line,
                                "@{}",
                                el["user_name"]
                                    .as_str()
                                    .unwrap_or_else(|| raw(el, "user_id"))
                            );
                        }
                        "img" => image(field(el, "image_key")),
                        "media" | "file" => {
                            let _ = write!(line, "<file key=\"{}\"/>", field(el, "file_key"));
                        }
                        "code_block" => {
                            let _ = write!(line, "\n```{}\n{text}\n```\n", field(el, "language"));
                        }
                        "hr" => line += "\n---\n",
                        _ => line += text,
                    }
                }
                lines.push(line);
            }
            lines.join("\n")
        }
        "file" | "folder" | "audio" | "media" | "video" | "sticker" => {
            let tag = if kind == "media" { "video" } else { kind };
            let key = field(body, "file_key");
            if key.is_empty() {
                return format!("[{tag}]");
            }
            let mut attrs = String::new();
            if let name = field(body, "file_name")
                && !name.is_empty()
            {
                let _ = write!(attrs, " name=\"{}\"", escape(name));
            }
            if let Some(n) = body["duration"].as_i64() {
                let _ = write!(attrs, " duration=\"{n}\"");
            }
            format!("<{tag} key=\"{key}\"{attrs}/>")
        }
        "share_chat" => format!("<group_card id=\"{}\"/>", field(body, "chat_id")),
        "share_user" => format!("<person_card id=\"{}\"/>", field(body, "user_id")),
        "interactive" => "[interactive card]".into(),
        _ => "[unsupported message]".into(),
    }
}
impl Inbound {
    pub fn parse(event: &Value, bot: &str) -> Option<Self> {
        let msg = &event["message"];
        let sender = &event["sender"];
        let message = field(msg, "message_id");
        let chat = field(msg, "chat_id");
        let peer = match field(&sender["sender_id"], "open_id") {
            "" => field(&sender["sender_id"], "user_id"),
            v => v,
        };
        let chat_type = field(msg, "chat_type");
        if message.is_empty()
            || chat.is_empty()
            || peer.is_empty()
            || peer == bot
            || field(sender, "sender_type") == "app"
        {
            return None;
        }
        if let Ok(at) = id(msg, "create_time").parse::<i64>()
            && at > 0
            && chrono::Utc::now().timestamp_millis().saturating_sub(at) > 30 * 60 * 1000
        {
            return None;
        }
        let kind = field(msg, "message_type");
        let mut images = vec![];
        let raw = raw(msg, "content");
        let mut text = if kind == "merge_forward" {
            raw.into()
        } else if let Ok(body) = serde_json::from_str::<Value>(raw) {
            content(kind, &body, &mut images)
        } else {
            "[unsupported message]".into()
        };
        let mut mentioned = false;
        for mention in msg["mentions"].as_array().into_iter().flatten() {
            let who = field(&mention["id"], "open_id");
            let key = field(mention, "key");
            if who == "all" || key == "@_all" {
                return None;
            }
            if !bot.is_empty() && who == bot {
                mentioned = true;
                if !key.is_empty() {
                    text = text.replace(key, "")
                }
            }
        }
        if chat_type != "p2p" && (!mentioned || text.contains("@_all")) {
            return None;
        }
        Some(Self {
            message: message.into(),
            chat: chat.into(),
            chat_type: chat_type.into(),
            thread: if chat_type == "p2p" {
                String::new()
            } else {
                field(msg, "thread_id").into()
            },
            peer: peer.into(),
            text: text.trim().to_owned(),
            images,
        })
    }
}
