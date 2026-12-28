use crate::message::{Media, Message};

/// Target-call only data. Take ownership to construct exactly one request.
#[derive(Default)]
pub struct Tail {
    pub media: Vec<Media>,
    pub search: Option<Vec<u8>>,
    pub empty: bool,
}

pub struct Request<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub messages: Vec<Message>,
    pub tail: Tail,
}
