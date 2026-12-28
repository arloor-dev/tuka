//! Byte offsets always refer to the original pipe. A disk log can end
//! before the retained tail or contain holes after the global budget filled.
use super::*;
use std::io::{self, Read, Seek, SeekFrom};
use tuka_store::desktop::logs::TaskLogs;
#[derive(Clone, Copy)]
pub(super) struct Span {
    pub from: u64,
    pub end: u64,
    offset: u64,
}
pub(super) struct Source {
    file: Option<std::fs::File>,
    tail: Vec<u8>,
    base: u64,
    pub spans: Vec<Span>,
    pub truncated: bool,
    pub expired: bool,
}
impl Source {
    pub fn open(out: &mut TaskOutput, logs: Option<Arc<TaskLogs>>, stderr: bool) -> Result<Self> {
        let base = out
            .total
            .checked_sub(out.bytes.len() as u64)
            .ok_or(Error::Storage)?;
        let mut this = Self {
            file: None,
            tail: std::mem::take(&mut out.bytes),
            base,
            spans: vec![],
            truncated: false,
            expired: false,
        };
        if let Some(meta) = &out.logs {
            this.truncated = meta.truncated(stderr);
            this.expired = meta.logs_expired;
            if !this.expired && !meta.path(stderr).is_empty() {
                this.file = logs.and_then(|d| {
                    d.file(&out.view.session_id, &out.view.task_id.0, stderr)
                        .ok()
                });
                if let Some(f) = &this.file {
                    let written = f.metadata().map_err(|_| Error::Storage)?.len();
                    let i = usize::from(stderr);
                    let (mut offset, mut from) = (0, meta.log_start_offset[i]);
                    for next in meta.log_resumes[i]
                        .iter()
                        .flatten()
                        .map(|r| (r.file, r.stream))
                        .chain([(written, 0)])
                    {
                        let bytes = next
                            .0
                            .min(written)
                            .checked_sub(offset)
                            .ok_or(Error::Storage)?;
                        let end = base.min(from.saturating_add(bytes));
                        if end > from {
                            this.spans.push(Span { from, end, offset })
                        }
                        if end >= base || next.0 >= written {
                            break;
                        }
                        if next.1 < end {
                            return Err(Error::Storage);
                        }
                        (offset, from) = next;
                    }
                } else {
                    this.expired = true
                }
            }
        }
        if let Some(last) = this.spans.last_mut().filter(|s| s.end == base) {
            last.end = out.total
        } else {
            this.spans.push(Span {
                from: base,
                end: out.total,
                offset: 0,
            })
        }
        Ok(this)
    }
    pub fn read(&mut self, span: Span, from: u64, len: usize) -> io::Result<Vec<u8>> {
        if from < span.from
            || len as u64
                > span
                    .end
                    .checked_sub(from)
                    .ok_or(io::ErrorKind::InvalidData)?
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut data = vec![0; len];
        let prefix = self.base.saturating_sub(from).min(len as u64) as usize;
        if prefix > 0 {
            let f = self.file.as_mut().ok_or(io::ErrorKind::NotFound)?;
            f.seek(SeekFrom::Start(span.offset + (from - span.from)))?;
            f.read_exact(&mut data[..prefix])?;
        }
        if prefix < len {
            let start = from.saturating_sub(self.base) as usize;
            data[prefix..].copy_from_slice(&self.tail[start..start + (len - prefix)]);
        }
        Ok(data)
    }
    pub fn body(mut self, strip: bool, limit: Option<usize>) -> axum::body::Body {
        let mut left = limit.unwrap_or(usize::MAX);
        axum::body::Body::from_stream(async_stream::stream! {
            for span in self.spans.clone(){
                let mut pos=span.from;
                let mut plain=anstream::adapter::StripBytes::default();
                let mut line=vec![];
                let mut cr=false;
                while left>0&&pos<span.end{
                    let n=left.min(64<<10).min((span.end-pos) as usize);
                    let bytes=match self.read(span,pos,n){
                        Ok(data)=>data,Err(e)=>{yield Err::<Vec<u8>,_>(e);return}
                    };
                    pos+=n as u64;left-=n;
                    if !strip{yield Ok(bytes);continue}
                    let mut rendered=Vec::with_capacity(n);
                    for &b in plain.strip_next(&bytes).flatten(){
                        match b{
                            b'\r'=>cr=true,
                            b'\n'=>{rendered.append(&mut line);rendered.push(b);cr=false}
                            _=>{if cr{line.clear();cr=false}line.push(b)}
                        }
                    }
                    if !rendered.is_empty(){yield Ok(rendered)}
                }
                if !line.is_empty(){yield Ok(line)}
                if left==0{break}
            }
        })
    }
}
