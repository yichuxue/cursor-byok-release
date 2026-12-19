use eventsource_stream::{Event, Eventsource};
use futures_util::{stream, StreamExt};

use crate::{Error, Result};

const SSE_EVENT_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct NativeSse {
    frame: Vec<u8>,
    bytes: usize,
    pending_cr: bool,
    started: bool,
}

impl NativeSse {
    fn reserve(&mut self, length: usize) -> Result<()> {
        if length > SSE_EVENT_LIMIT - self.bytes {
            return Err(Error::Provider(
                "native upstream SSE event exceeds 8 MiB".into(),
            ));
        }
        self.bytes += length;
        Ok(())
    }

    pub(crate) async fn next(&mut self, chunk: &mut &[u8], eof: bool) -> Result<Option<Event>> {
        loop {
            if self.pending_cr {
                if chunk.is_empty() && !eof {
                    return Ok(None);
                }
                self.pending_cr = false;
                if let Some(rest) = chunk.strip_prefix(b"\n") {
                    self.reserve(1)?;
                    *chunk = rest;
                }
            } else {
                let Some(part) = chunk
                    .split_inclusive(|byte| matches!(byte, b'\n' | b'\r'))
                    .next()
                else {
                    return Ok(None);
                };
                self.reserve(part.len())?;
                *chunk = &chunk[part.len()..];
                if let Some(line) = part.strip_suffix(b"\r") {
                    self.frame.extend_from_slice(line);
                    self.pending_cr = true;
                    continue;
                }
                let Some(line) = part.strip_suffix(b"\n") else {
                    self.frame.extend_from_slice(part);
                    return Ok(None);
                };
                self.frame.extend_from_slice(line);
            }
            if let Some(event) = self.end_line().await? {
                return Ok(Some(event));
            }
        }
    }

    async fn end_line(&mut self) -> Result<Option<Event>> {
        self.frame.push(b'\n');
        if !self.started {
            self.started = true;
            if self.frame.starts_with(b"\xef\xbb\xbf") {
                self.frame.drain(..3);
            }
        }
        if self.frame != b"\n" && !self.frame.ends_with(b"\n\n") {
            return Ok(None);
        }
        let invalid = || Error::Provider("invalid native SSE framing".into());
        let frame = std::str::from_utf8(&self.frame).map_err(|_| invalid())?;
        if frame.starts_with('\u{feff}') {
            return Err(invalid());
        }
        let lines = frame.split_inclusive('\n');
        let event = stream::iter(lines.map(Ok::<_, ()>))
            .eventsource()
            .next()
            .await
            .transpose()
            .map_err(|_| invalid())?;
        self.frame.clear();
        self.bytes = 0;
        Ok(event)
    }
}
