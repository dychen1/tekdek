//! Worker protocol.
//!
//! This module answers Relay's route requests: one JSON document a line on
//! standard input, one answer a line on standard output. While it answers a
//! request, the worker can ask Relay for edit payloads on the same pipes.
//!
//! Request: `{"id", "route", "query": [[name, value]], "session"}`.
//! Answer: `{"id", "status", "body"}`. A failed route's body is `{"error"}`.
//! Payload call: `{"id", "host": "edit_payloads", "items": [[thread, ordinal]]}`,
//! answered by `{"id", "payloads": [text or null]}` in item order.

use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    MAX_REQUEST_BYTES,
    changes::{ChangeReader, Host, RouteError, Session},
};

/// One route request from Relay.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    id: Value,
    route: String,
    #[serde(default)]
    query: Vec<(String, String)>,
    /// None when Relay knows no session for the request's key.
    #[serde(default)]
    session: Option<Session>,
}

/// Relay's answer to a payload call.
#[derive(Deserialize)]
struct PayloadReply {
    id: Value,
    payloads: Vec<Option<String>>,
}

/// Answers requests from `input` on `output` until `input` ends.
///
/// # Errors
/// Returns an error when a pipe fails or a line is longer than the request cap.
pub(super) fn serve(
    dir: &Path,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<()> {
    let mut reader = ChangeReader::new(dir);
    while let Some(line) = read_line(input)? {
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Request>(&line) {
            Ok(request) => {
                let id = request.id.clone();
                let mut host = PipeHost {
                    id: &id,
                    input: &mut *input,
                    output: &mut *output,
                };
                let (status, body) = answer(&mut reader, &mut host, request);
                json!({"id": id, "status": status, "body": body})
            }
            Err(error) => {
                json!({"id": null, "status": 400, "body": {"error": format!("bad request line: {error}")}})
            }
        };
        write_line(output, &answer)?;
    }
    Ok(())
}

/// The status and body of one request.
fn answer(reader: &mut ChangeReader, host: &mut dyn Host, request: Request) -> (u16, Value) {
    let Request {
        route,
        query,
        session,
        ..
    } = request;
    let found = match route.as_str() {
        // List the session's files, contributors, and artifacts.
        "/changes" => reader.changes(host, &query, session),
        // Page through one file's edits.
        "/change" => reader.change(host, &query, session),
        // Show one artifact as a system diff.
        "/system" => reader.system(host, &query, session),
        // Refuse a route this extension does not declare.
        _ => Ok(None),
    };
    match found {
        Ok(Some(body)) => (200, body),
        Ok(None) => (404, json!({"error": "not found"})),
        Err(RouteError::BadRequest(message)) => (400, json!({"error": message})),
        Err(RouteError::Failed(message)) => (500, json!({"error": message})),
    }
}

/// The host side of the pipes while one request is answered.
struct PipeHost<'a, R, W> {
    id: &'a Value,
    input: &'a mut R,
    output: &'a mut W,
}

impl<R: BufRead, W: Write> Host for PipeHost<'_, R, W> {
    fn edit_payloads(&mut self, items: &[(String, i64)]) -> Result<Vec<Option<String>>, String> {
        let call = json!({"id": self.id, "host": "edit_payloads", "items": items});
        write_line(self.output, &call).map_err(|error| format!("cannot ask the host: {error}"))?;
        let line = read_line(self.input)
            .map_err(|error| format!("cannot read the host's answer: {error}"))?
            .ok_or("the host closed the pipe before it answered")?;
        let reply: PayloadReply =
            serde_json::from_str(&line).map_err(|error| format!("bad host answer: {error}"))?;
        if reply.id != *self.id {
            return Err(format!(
                "the host answered request {} during request {}",
                reply.id, self.id
            ));
        }
        Ok(reply.payloads)
    }
}

/// One line without its end, or None at the end of input.
fn read_line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = String::new();
    let read = input
        .by_ref()
        .take(MAX_REQUEST_BYTES)
        .read_line(&mut line)?;
    if read == 0 {
        return Ok(None);
    }
    if !line.ends_with('\n') && u64::try_from(read).is_ok_and(|read| read >= MAX_REQUEST_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a line is longer than {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    Ok(Some(line))
}

fn write_line(output: &mut impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    output.flush()
}
