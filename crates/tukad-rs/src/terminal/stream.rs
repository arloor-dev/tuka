use super::*;
use ring::Boundary;

pub struct Attachment {
    term: Arc<Terminal>,
    id: Uuid,
    seq: u64,
    pub end: u64,
    pub generation: u64,
    pub replay: Option<&'static str>,
    skip: Option<Boundary>,
    state: Option<(&'static str, bool)>,
    changes: watch::Receiver<()>,
}

pub struct Frame(pub u8, pub u64, pub Vec<u8>);
impl Frame {
    pub fn encode(self) -> Vec<u8> {
        let mut b = Vec::with_capacity(13 + self.2.len());
        b.push(self.0);
        b.extend_from_slice(&self.1.to_be_bytes());
        b.extend_from_slice(&(self.2.len() as u32).to_be_bytes());
        b.extend_from_slice(&self.2);
        b
    }
}
enum Next {
    Send(Frame),
    Reset,
    Wait,
    End,
}

impl Terminal {
    pub fn attach(self: &Arc<Self>, after: u64) -> Result<Attachment> {
        let mut s = self.state.lock().unwrap();
        let end = s.output.end;
        if after > end {
            return Err(Error::Conflict);
        }
        let id = Uuid::new_v4();
        let replay = if s.reason.is_some() {
            Some("exit")
        } else if after < end {
            Some("output")
        } else {
            None
        };
        s.attached = Some(id);
        s.orphan = None;
        self.notify();
        Ok(Attachment {
            term: self.clone(),
            id,
            seq: after,
            end,
            generation: s.generation,
            replay,
            skip: None,
            state: None,
            changes: self.wake.subscribe(),
        })
    }
}
impl Drop for Attachment {
    fn drop(&mut self) {
        let mut s = self.term.state.lock().unwrap();
        if s.attached == Some(self.id) {
            s.attached = None;
            if s.reason.is_none() {
                s.orphan = Some(Instant::now() + DETACH)
            }
        }
    }
}
impl Attachment {
    fn drain(&mut self) -> Next {
        let s = self.term.state.lock().unwrap();
        if s.attached != Some(self.id) {
            return Next::End;
        }
        let state = (
            if s.reason.is_some() {
                "closing"
            } else {
                "running"
            },
            s.info["busy"] == true,
        );
        if s.exit.is_none() && self.state != Some(state) {
            self.state = Some(state);
            let payload = json!({"status":state.0,"shell":s.info["shell"],"cwd":s.info["cwd"],"platform":s.info["platform"],"busy":state.1});
            return Next::Send(Frame(2, self.seq, payload.to_string().into_bytes()));
        }
        if self.seq < s.output.base() {
            return Next::Reset;
        }
        let bytes = s.output.chunk(self.seq);
        if let Some(scan) = self.skip.as_mut() {
            let start = self.seq;
            for &b in bytes {
                if scan.safe() {
                    break;
                }
                scan.push(b);
                self.seq += 1;
            }
            if scan.safe() {
                self.skip = None
            }
            if self.seq != start {
                return Next::Send(Frame(
                    4,
                    self.seq,
                    if self.skip.is_none() { vec![1] } else { vec![] },
                ));
            }
        }
        if !bytes.is_empty() {
            let n = if self.seq < self.end {
                bytes.len().min((self.end - self.seq) as usize)
            } else {
                bytes.len()
            };
            self.seq += n as u64;
            return Next::Send(Frame(1, self.seq, bytes[..n].to_vec()));
        }
        if let Some(exit) = &s.exit {
            return Next::Send(Frame(5, self.seq, exit.to_string().into_bytes()));
        }
        Next::Wait
    }
    pub async fn next(&mut self) -> Option<Frame> {
        loop {
            match self.drain() {
                Next::Send(frame) => return Some(frame),
                Next::End => return None,
                Next::Reset => {
                    // Serialize generation changes with admitted writes, never with the PTY reader.
                    let _guard = self.term.writer.lock().await;
                    let mut s = self.term.state.lock().unwrap();
                    if s.attached != Some(self.id) {
                        return None;
                    }
                    s.generation += 1;
                    self.generation = s.generation;
                    self.seq = s.output.base();
                    self.end = s.output.end;
                    self.skip = Some(s.output.start.clone());
                    let mut data = self.generation.to_be_bytes().to_vec();
                    data.extend_from_slice(&self.end.to_be_bytes());
                    return Some(Frame(4, self.seq, data));
                }
                Next::Wait => {
                    match tokio::time::timeout(Duration::from_secs(20), self.changes.changed())
                        .await
                    {
                        Err(_) => return Some(Frame(3, self.seq, vec![])),
                        Ok(Err(_)) => return None,
                        _ => (),
                    }
                }
            }
        }
    }
}
