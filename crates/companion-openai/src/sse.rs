//! Responses event framing. Deltas never enter the decision or dialogue state.
use crate::{Error, MAX_ENVELOPE};
use serde_json::Value;

pub const MAX_STREAM_BYTES: usize = 1024 * 1024;
const MAX_EVENTS: usize = 4096;

#[derive(Default)]
pub struct ResponseStream {
    line: Vec<u8>,
    data: Vec<u8>,
    event: Option<String>,
    completed: Option<Vec<u8>>,
    response_id: Option<String>,
    last_sequence: Option<u64>,
    saw_output_text: bool,
    bytes: usize,
    events: usize,
    skip_lf: bool,
    started: bool,
    failure: Option<Error>,
}

impl ResponseStream {
    /// A transport timing marker. Text still stays in the decoder until the
    /// complete response is independently validated.
    pub fn saw_output_text(&self) -> bool {
        self.saw_output_text
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), Error> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        self.decode(chunk)
            .inspect_err(|e| self.failure = Some(e.clone()))
    }

    fn decode(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.bytes = self.bytes.saturating_add(chunk.len());
        if self.bytes > MAX_STREAM_BYTES {
            return Err(Error::TooLarge);
        }
        for &byte in chunk {
            if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                continue;
            }
            match byte {
                b'\r' | b'\n' => {
                    self.read_line()?;
                    self.line.clear();
                    self.skip_lf = byte == b'\r';
                }
                _ if self.line.len() >= MAX_ENVELOPE => return Err(Error::TooLarge),
                _ => self.line.push(byte),
            }
        }
        Ok(())
    }

    fn read_line(&mut self) -> Result<(), Error> {
        let line = std::str::from_utf8(&self.line).map_err(|_| Error::Malformed)?;
        // SSE permits one initial UTF-8 BOM. Resolve it only after the
        // first line is assembled so transport chunks may split its bytes.
        let line = if std::mem::replace(&mut self.started, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            return self.dispatch();
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => {
                if value.len() > 128 {
                    return Err(Error::TooLarge);
                }
                self.event = Some(value.to_owned());
            }
            "data" => {
                if self.data.len() + value.len() + 1 > MAX_ENVELOPE {
                    return Err(Error::TooLarge);
                }
                self.data.extend_from_slice(value.as_bytes());
                self.data.push(b'\n');
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self) -> Result<(), Error> {
        let name = self.event.take();
        if self.data.is_empty() {
            return Ok(());
        }
        self.events += 1;
        if self.events > MAX_EVENTS {
            return Err(Error::TooLarge);
        }
        if std::str::from_utf8(&self.data).is_ok_and(|s| s.trim() == "[DONE]") {
            self.data.clear();
            return self.completed.as_ref().map(|_| ()).ok_or(Error::Incomplete);
        }
        if self.completed.is_some() {
            return Err(Error::Malformed);
        }
        jagent::validate_no_duplicate_members(&self.data).map_err(|_| Error::Malformed)?;
        let event: Value = serde_json::from_slice(&self.data).map_err(|_| Error::Malformed)?;
        self.data.clear();
        let kind = event["type"].as_str().ok_or(Error::Malformed)?;
        if name
            .as_deref()
            .is_some_and(|name| !name.is_empty() && name != kind)
        {
            return Err(Error::Malformed);
        }
        if let Some(value) = event.get("sequence_number") {
            let sequence = value.as_u64().ok_or(Error::Malformed)?;
            if self.last_sequence.is_some_and(|last| sequence <= last) {
                return Err(Error::Malformed);
            }
            self.last_sequence = Some(sequence);
        }
        let response = &event["response"];
        for value in event
            .get("response_id")
            .into_iter()
            .chain(response.get("id"))
        {
            let id = value.as_str().ok_or(Error::Malformed)?;
            if id.is_empty()
                || id.len() > 128
                || self.response_id.as_deref().is_some_and(|known| known != id)
            {
                return Err(Error::Malformed);
            }
            self.response_id.get_or_insert_with(|| id.to_owned());
        }
        if kind == "response.output_text.delta"
            && event["delta"].as_str().is_some_and(|text| !text.is_empty())
        {
            self.saw_output_text = true;
        }
        let status = match kind {
            "response.completed" => "completed",
            "response.incomplete" => "incomplete",
            "response.failed" => "failed",
            "error" => return Err(crate::api_error(0, &event)),
            _ => return Ok(()),
        };
        if response["status"] != status
            || (self.response_id.is_some() && response["id"].as_str().is_none())
        {
            return Err(Error::Malformed);
        }
        let payload = serde_json::to_vec(response).map_err(|_| Error::Malformed)?;
        if payload.len() > MAX_ENVELOPE {
            return Err(Error::TooLarge);
        }
        self.completed = Some(payload);
        Ok(())
    }

    pub fn finish(self) -> Result<Vec<u8>, Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if !self.line.is_empty() || !self.data.is_empty() {
            return Err(Error::Incomplete);
        }
        self.completed.ok_or(Error::Incomplete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_byte_chunks_preserve_utf8_and_dispatch_only_the_final_response() {
        let fixture = concat!(
            ": heartbeat\r\n\r\n",
            "event: response.output_text.delta\r\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"草稿\",\"sequence_number\":0}\r\n\r\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\n",
            "data: \"sequence_number\":1,\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"extra\":\"回复\"}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut stream = ResponseStream::default();
        for byte in fixture.as_bytes() {
            stream.feed(std::slice::from_ref(byte)).unwrap();
        }
        assert!(stream.saw_output_text());
        let reply: Value = serde_json::from_slice(&stream.finish().unwrap()).unwrap();
        assert_eq!(reply["extra"], "回复");
    }

    #[test]
    fn rejects_oversized_partial_duplicate_and_mismatched_events() {
        let mut stream = ResponseStream::default();
        assert_eq!(
            stream.feed(&vec![b'a'; MAX_ENVELOPE + 1]),
            Err(Error::TooLarge)
        );
        let mut stream = ResponseStream::default();
        stream
            .feed(b"data: {\"type\":\"response.completed\"}")
            .unwrap();
        assert_eq!(stream.finish(), Err(Error::Incomplete));
        for malformed in [
            &b"event: response.completed\ndata: {\"type\":\"response.failed\"}\n\n"[..],
            &b"data: {\"type\":\"response.created\",\"type\":\"response.created\"}\n\n"[..],
            &b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_a\"}}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_b\",\"status\":\"completed\"}}\n\n"[..],
        ] {
            assert_eq!(ResponseStream::default().feed(malformed), Err(Error::Malformed));
        }
    }
    const TERMINAL: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\"}}\n\n";

    #[test]
    fn accepts_a_split_utf8_bom_only_on_the_first_line() {
        let text = format!("\u{feff}{TERMINAL}");
        for split in 0..=text.len() {
            let mut stream = ResponseStream::default();
            stream.feed(&text.as_bytes()[..split]).unwrap();
            stream.feed(&text.as_bytes()[split..]).unwrap();
            let value: Value = serde_json::from_slice(&stream.finish().unwrap()).unwrap();
            assert_eq!(value["id"], "resp_1");
        }
        let mut stream = ResponseStream::default();
        stream
            .feed(format!(": heartbeat\n\n{text}").as_bytes())
            .unwrap();
        assert_eq!(stream.finish(), Err(Error::Incomplete));
    }

    #[test]
    fn a_sequence_number_must_be_an_unsigned_integer_if_present() {
        for bad in ["null", "-1", "2.5", "\"2\"", "true", "[]", "{}"] {
            let event =
                format!("data: {{\"type\":\"response.created\",\"sequence_number\":{bad}}}\n\n");
            assert_eq!(
                ResponseStream::default().feed(event.as_bytes()),
                Err(Error::Malformed)
            );
        }
        let mut stream = ResponseStream::default();
        stream
            .feed(b"data: {\"type\":\"response.created\",\"sequence_number\":1}\n\n")
            .unwrap();
        assert_eq!(stream.feed(b"data: {\"type\":\"response.completed\",\"sequence_number\":1,\"response\":{\"status\":\"completed\"}}\n\n"), Err(Error::Malformed));
    }

    #[test]
    fn conflicting_response_references_cannot_finish_another_response() {
        let mut stream = ResponseStream::default();
        stream.feed(b"data: {\"type\":\"response.output_text.delta\",\"response_id\":\"resp_2\",\"delta\":\"draft\"}\n\n").unwrap();
        assert_eq!(stream.feed(TERMINAL.as_bytes()), Err(Error::Malformed));
    }

    #[test]
    fn a_failed_feed_cannot_be_recovered_by_skipping_a_frame() {
        let mut stream = ResponseStream::default();
        stream.feed(TERMINAL.as_bytes()).unwrap();
        let too_long = vec![0; MAX_STREAM_BYTES];
        assert_eq!(stream.feed(&too_long), Err(Error::TooLarge));
        assert_eq!(stream.finish(), Err(Error::TooLarge));
    }
}
