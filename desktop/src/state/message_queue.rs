use crate::api::types::RunSSERequest;
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub struct QueuedMessage {
    pub id: usize,
    pub request: RunSSERequest,
    pub sending: bool,
    busy_retries: u8,
}

/// Desktop outbox, independent of the currently displayed session and draft.
#[derive(Default, Clone)]
pub struct MessageQueue {
    messages: HashMap<String, Vec<QueuedMessage>>,
    active: HashMap<String, Arc<AtomicBool>>,
    paused: HashSet<String>,
    next_id: usize,
}

impl MessageQueue {
    pub fn parked(&self) -> Self {
        let mut state = self.clone();
        state.active.clear();
        for (sid, items) in &mut state.messages {
            state.paused.insert(sid.clone());
            for item in items {
                item.sending = false
            }
        }
        state
    }

    // A rollback supersedes the stream consumer. Never automatically retry
    // requests whose acceptance could no longer be observed.
    pub fn park_session(&mut self, sid: &str) {
        self.finish_run(sid);
        if let Some(items) = self.messages.get_mut(sid) {
            for item in items {
                item.sending = false;
            }
            self.pause(sid);
        } else {
            self.resume(sid);
        }
    }

    pub fn push(&mut self, request: RunSSERequest) -> Option<usize> {
        let sid = request
            .session_id
            .as_ref()
            .filter(|sid| !sid.is_empty())?
            .clone();
        self.next_id += 1;
        let id = self.next_id;
        self.messages.entry(sid).or_default().push(QueuedMessage {
            id,
            request,
            sending: false,
            busy_retries: 0,
        });
        Some(id)
    }

    pub fn messages(&self, sid: &str) -> &[QueuedMessage] {
        self.messages.get(sid).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn next(&self, sid: &str) -> Option<usize> {
        if self.active.contains_key(sid)
            || self.is_paused(sid)
            || self.messages(sid).iter().any(|m| m.sending)
        {
            return None;
        }
        self.messages(sid).first().map(|m| m.id)
    }

    pub fn begin(&mut self, sid: &str, id: usize) -> Option<RunSSERequest> {
        let msg = self
            .messages
            .get_mut(sid)?
            .iter_mut()
            .find(|m| m.id == id)?;
        if msg.sending {
            return None;
        }
        msg.sending = true;
        Some(msg.request.clone())
    }

    pub fn begin_idle(&mut self, sid: &str, id: usize) -> Option<RunSSERequest> {
        if self.active.contains_key(sid) || self.messages(sid).iter().any(|message| message.sending)
        {
            return None;
        }
        let request = self.begin(sid, id)?;
        self.start_run(sid);
        Some(request)
    }

    pub fn take_for_edit(&mut self, sid: &str, id: usize) -> Option<RunSSERequest> {
        let request = self
            .messages(sid)
            .iter()
            .find(|message| message.id == id && !message.sending)?
            .request
            .clone();
        self.remove(sid, id);
        Some(request)
    }

    pub fn start_run(&mut self, sid: &str) {
        self.active.insert(sid.to_string(), Arc::default());
    }

    pub fn is_paused(&self, sid: &str) -> bool {
        self.paused.contains(sid)
    }

    pub fn pause(&mut self, sid: &str) {
        if !self.messages(sid).is_empty() {
            self.paused.insert(sid.to_string());
        }
    }
    pub fn dispatch(&self, sid: &str) -> Arc<AtomicBool> {
        self.active[sid].clone()
    }
    pub fn owns(&self, sid: &str, token: &Arc<AtomicBool>) -> bool {
        self.active.get(sid).is_some_and(|t| Arc::ptr_eq(t, token))
    }
    pub fn stop(&mut self, sid: &str) {
        if let Some(t) = self.active.get(sid) {
            t.store(true, Ordering::Release);
        }
        self.pause(sid);
    }

    pub fn retry_busy(&mut self, sid: &str, id: usize, shared_residue: bool) -> bool {
        let Some(message) = self
            .messages
            .get_mut(sid)
            .and_then(|q| q.iter_mut().find(|m| m.id == id))
        else {
            return false;
        };
        if shared_residue || message.busy_retries >= 5 {
            self.pause(sid);
            return false;
        }
        message.busy_retries += 1;
        true
    }

    pub fn resume(&mut self, sid: &str) {
        if let Some(queue) = self.messages.get_mut(sid) {
            for message in queue {
                message.busy_retries = 0;
            }
        }
        self.paused.remove(sid);
    }

    pub fn finish_run(&mut self, sid: &str) {
        if let Some(t) = self.active.remove(sid) {
            t.store(true, Ordering::Release);
        }
    }

    pub fn retry(&mut self, sid: &str, id: usize) {
        if let Some(msg) = self
            .messages
            .get_mut(sid)
            .and_then(|q| q.iter_mut().find(|m| m.id == id))
        {
            msg.sending = false;
        }
    }

    pub fn remove(&mut self, sid: &str, id: usize) {
        if let Some(queue) = self.messages.get_mut(sid) {
            queue.retain(|m| m.id != id);
            if queue.is_empty() {
                self.messages.remove(sid);
                self.paused.remove(sid);
            }
        }
    }

    pub fn clear_session(&mut self, sid: &str) {
        self.messages.remove(sid);
        if let Some(t) = self.active.remove(sid) {
            t.store(true, Ordering::Release);
        }
        self.paused.remove(sid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::AttachmentRef;

    fn request(sid: &str, message: &str) -> RunSSERequest {
        RunSSERequest {
            session_id: Some(sid.into()),
            project_id: None,
            mode: None,
            model: None,
            chat_model: None,
            message: message.into(),
            images: vec![],
            files: vec![],
        }
    }

    #[test]
    fn busy_retries_pause_without_losing_the_draft() {
        let mut q = MessageQueue::default();
        let id = q.push(request("s", "draft")).unwrap();
        for _ in 0..5 {
            assert!(q.retry_busy("s", id, false));
        }
        assert!(!q.retry_busy("s", id, false));
        assert!(q.is_paused("s"));
        q.resume("s");
        assert!(q.retry_busy("s", id, false));
        assert!(!q.retry_busy("s", id, true));
        assert_eq!(q.take_for_edit("s", id).unwrap().message, "draft");
    }

    #[test]
    fn cancellation_and_retry_preserve_identity_and_order() {
        let mut q = MessageQueue::default();
        q.stop("s");
        let a = q.push(request("s", "a")).unwrap();
        assert_eq!(q.next("s"), Some(a));
        q.begin_idle("s", a).unwrap();
        let token = q.dispatch("s");
        q.stop("s");
        assert!(token.load(Ordering::Acquire));
        q.finish_run("s");
        q.retry("s", a);
        q.push(request("s", "b"));
        assert_eq!(q.next("s"), None);
        q.resume("s");
        assert_eq!(q.next("s"), Some(a));
        q.begin_idle("s", a).unwrap();
        assert!(!q.owns("s", &token));
    }
    #[test]
    fn failed_rollback_keeps_fifo_and_requires_explicit_resume() {
        let mut q = MessageQueue::default();
        let first = q.push(request("side", "one")).unwrap();
        let second = q.push(request("side", "two")).unwrap();
        let other = q.push(request("other", "independent")).unwrap();
        q.begin_idle("side", first).unwrap();
        q.pause("side");
        q.park_session("side");
        assert_eq!(q.next("side"), None);
        assert_eq!(q.next("other"), Some(other));
        q.resume("side");
        assert_eq!(q.next("side"), Some(first));
        q.remove("side", first);
        assert_eq!(q.next("side"), Some(second));
    }

    #[test]
    fn parked_queue_never_replays_an_unconfirmed_send() {
        let mut queue = MessageQueue::default();
        let id = queue.push(request("a", "pending")).unwrap();
        queue.push(request("b", "later"));
        queue.begin_idle("a", id).unwrap();
        let mut parked = queue.parked();
        for sid in ["a", "b"] {
            assert!(parked.is_paused(sid));
            assert_eq!(parked.next(sid), None);
            assert!(!parked.messages(sid)[0].sending);
        }
        parked.resume("a");
        assert_eq!(parked.next("a"), Some(id));
        assert!(parked.is_paused("b"));
    }

    #[test]
    fn queued_messages_keep_the_model_chosen_at_enqueue_time() {
        let mut queue = MessageQueue::default();
        let mut req = request("a", "first");
        assert!(
            serde_json::to_value(&req)
                .unwrap()
                .get("chatModel")
                .is_none()
        );
        req.chat_model = Some(crate::api::types::ChatModel {
            id: "model-a".into(),
            thinking_level: "low".into(),
            ..Default::default()
        });
        let first = queue.push(req.clone()).unwrap();
        req.chat_model.as_mut().unwrap().thinking_level = "high".into();
        let second = queue.push(req).unwrap();
        let sent = serde_json::to_value(queue.begin("a", first).unwrap()).unwrap();
        assert_eq!(sent["chatModel"]["id"], "model-a");
        assert_eq!(sent["chatModel"]["thinkingLevel"], "low");
        assert_eq!(
            queue
                .take_for_edit("a", second)
                .unwrap()
                .chat_model
                .unwrap()
                .thinking_level,
            "high"
        );
    }

    #[test]
    fn selecting_a_paused_row_sends_that_row_and_keeps_fifo_paused() {
        let mut queue = MessageQueue::default();
        let first = queue.push(request("a", "first")).unwrap();
        let second = queue.push(request("a", "second")).unwrap();
        queue.pause("a");
        assert_eq!(queue.begin_idle("a", second).unwrap().message, "second");
        assert!(queue.begin_idle("a", first).is_none());
        assert!(queue.take_for_edit("a", second).is_none());
        queue.remove("a", second);
        queue.finish_run("a");
        assert!(queue.next("a").is_none());
        queue.resume("a");
        assert_eq!(queue.next("a"), Some(first));
    }

    #[test]
    fn rejects_requests_without_a_session() {
        let mut queue = MessageQueue::default();
        let mut message = request("a", "message");
        message.session_id = None;
        assert!(queue.push(message).is_none());
    }

    #[test]
    fn fifo_is_session_scoped_and_waits_for_the_entire_run() {
        let mut q = MessageQueue::default();
        let first = q.push(request("a", "first")).unwrap();
        let second = q.push(request("a", "second")).unwrap();
        let other = q.push(request("b", "other")).unwrap();
        assert_eq!(q.next("a"), Some(first));
        q.begin("a", first).unwrap();
        assert!(q.begin("a", first).is_none());
        assert_eq!(q.next("a"), None);
        q.start_run("a");
        q.remove("a", first);
        assert_eq!(q.next("a"), None); // run_finished can precede stream completion
        assert_eq!(q.next("b"), Some(other));
        q.finish_run("a");
        assert_eq!(q.next("a"), Some(second));
    }

    #[test]
    fn steering_a_later_message_preserves_order_and_failed_payloads() {
        let mut q = MessageQueue::default();
        let mut with_file = request("a", "analyze");
        with_file.files.push(AttachmentRef {
            name: "report.txt".into(),
            mime_type: "text/plain".into(),
            url: "tuka-media://file".into(),
        });
        let first = q.push(with_file).unwrap();
        let steer = q.push(request("a", "change direction")).unwrap();
        assert_eq!(q.begin("a", steer).unwrap().message, "change direction");
        q.remove("a", steer);
        assert_eq!(q.next("a"), Some(first));
        let payload = q.begin("a", first).unwrap();
        q.retry("a", first);
        let retry = q.begin("a", first).unwrap();
        assert_eq!(retry.message, payload.message);
        assert_eq!(retry.files[0].url, payload.files[0].url);
        assert_eq!(retry.session_id.as_deref(), Some("a"));
    }

    #[test]
    fn stop_or_failure_pauses_automatic_sending_until_resumed() {
        let mut q = MessageQueue::default();
        let id = q.push(request("a", "pending")).unwrap();
        q.pause("a");
        q.finish_run("a");
        assert_eq!(q.next("a"), None);
        q.resume("a");
        assert_eq!(q.next("a"), Some(id));
    }

    #[test]
    fn clear_session_drops_queued_active_and_paused_state() {
        let mut q = MessageQueue::default();
        let other = q.push(request("b", "keep")).unwrap();
        q.push(request("a", "drop")).unwrap();
        q.start_run("a");
        q.pause("a");

        q.clear_session("a");
        assert!(q.messages("a").is_empty());
        assert!(!q.is_paused("a"));
        assert_eq!(q.next("a"), None);
        assert_eq!(q.next("b"), Some(other));
    }
}
