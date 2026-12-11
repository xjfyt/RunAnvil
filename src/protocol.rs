use crate::runtime::{RunRequest, RunResult, Runtime};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT: usize = 4;
const MAX_PENDING_RESPONSES: usize = 16;
const MCP_VERSION: &str = "2025-11-25";
const MCP_PREVIOUS_VERSION: &str = "2025-06-18";
const EXECUTION_DISABLED: &str =
    "execution requires the server's explicit --allow-execution opt-in";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    JsonRpc,
    Mcp,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
enum RequestId {
    String(String),
    Number(serde_json::Number),
}

impl RequestId {
    fn parse(value: &Value) -> Option<Self> {
        match value {
            Value::String(value) => Some(Self::String(value.clone())),
            Value::Number(value) if value.is_i64() || value.is_u64() => {
                Some(Self::Number(value.clone()))
            }
            _ => None,
        }
    }
}

struct Job {
    cancel: Arc<AtomicBool>,
    suppress_result: bool,
}

#[derive(Default)]
struct Jobs {
    active: HashMap<RequestId, Job>,
    closed: bool,
}

impl Jobs {
    fn cancel(&mut self, id: &RequestId, suppress_result: bool) -> bool {
        let Some(job) = self.active.get_mut(id) else {
            return false;
        };
        job.suppress_result |= suppress_result;
        job.cancel.store(true, Ordering::Release);
        true
    }

    fn close(&mut self) {
        self.closed = true;
        for job in self.active.values() {
            job.cancel.store(true, Ordering::Release);
        }
    }
}

struct Connection {
    runtime: Arc<Runtime>,
    protocol: Protocol,
    allow_execution: bool,
    jobs: Arc<Mutex<Jobs>>,
    output: SyncSender<Value>,
}

impl Connection {
    fn send(&self, response: Value) -> io::Result<()> {
        self.output.try_send(response).map_err(|error| {
            self.jobs.lock().unwrap().close();
            io::Error::new(io::ErrorKind::BrokenPipe, error.to_string())
        })
    }

    fn capabilities(&self) -> Value {
        json!({
            "runtime": self.runtime.capabilities(),
            "executionEnabled": self.allow_execution,
            "maxConcurrentRequests": MAX_CONCURRENT,
            "maxRequestBytes": MAX_REQUEST_BYTES
        })
    }

    fn start(
        &self,
        id: RequestId,
        request: RunRequest,
        workers: &mut Vec<JoinHandle<()>>,
    ) -> io::Result<()> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut jobs = self.jobs.lock().unwrap();
            if jobs.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "connection closed",
                ));
            }
            if jobs.active.len() >= MAX_CONCURRENT {
                drop(jobs);
                let message = "concurrent execution limit reached";
                let value = match self.protocol {
                    Protocol::Mcp => response(&id, tool_error("EXECUTION_BUSY", message)),
                    Protocol::JsonRpc => error(Some(&id), -32004, message, None),
                };
                return self.send(value);
            }
            jobs.active.insert(
                id.clone(),
                Job {
                    cancel: Arc::clone(&cancel),
                    suppress_result: false,
                },
            );
        }

        let runtime = Arc::clone(&self.runtime);
        let jobs = Arc::clone(&self.jobs);
        let output = self.output.clone();
        let protocol = self.protocol;
        let job_id = id.clone();
        let spawned = thread::Builder::new()
            .name("runanvil-execute".into())
            .spawn(move || {
                let result = runtime.execute(request, &cancel);
                let message = match (protocol, result) {
                    (Protocol::JsonRpc, Ok(result)) => response(&job_id, json!(result)),
                    (Protocol::Mcp, Ok(result)) => response(&job_id, tool_execution(&result)),
                    (Protocol::JsonRpc, Err(failure)) => error(
                        Some(&job_id),
                        -32010,
                        &failure.message,
                        Some(json!({"code":failure.code})),
                    ),
                    (Protocol::Mcp, Err(failure)) => {
                        response(&job_id, tool_error(failure.code, &failure.message))
                    }
                };

                let mut jobs = jobs.lock().unwrap();
                let job = jobs.active.remove(&job_id).unwrap();
                if !jobs.closed && !job.suppress_result && output.try_send(message).is_err() {
                    jobs.close();
                }
            });

        match spawned {
            Ok(worker) => {
                workers.push(worker);
                Ok(())
            }
            Err(_) => {
                self.jobs.lock().unwrap().active.remove(&id);
                self.send(error(
                    Some(&id),
                    -32603,
                    "could not start an execution worker",
                    None,
                ))
            }
        }
    }
}

fn response(id: &RequestId, result: Value) -> Value {
    json!({"jsonrpc":"2.0", "id": id, "result": result})
}

fn error(id: Option<&RequestId>, code: i32, message: &str, data: Option<Value>) -> Value {
    let mut body = json!({"code": code, "message": message});
    if let Some(data) = data {
        body["data"] = data;
    }
    json!({"jsonrpc":"2.0", "id": id, "error": body})
}

fn tool_text(text: String, is_error: bool) -> Value {
    json!({"content":[{"type":"text", "text": text}], "isError": is_error})
}

fn tool_error(code: &str, message: &str) -> Value {
    tool_text(json!({"code":code, "message":message}).to_string(), true)
}

fn tool_execution(result: &RunResult) -> Value {
    let mut visible = json!({
        "exitCode": result.exit_code,
        "exitCodeScope": result.exit_code_scope,
        "termination": result.termination,
        "backend": result.backend,
        "stdoutTruncated": result.stdout_truncated,
        "stderrTruncated": result.stderr_truncated,
        "captureComplete": result.capture_complete
    });
    for (stream, text, base64) in [
        ("stdout", &result.stdout_text, &result.stdout_base64),
        ("stderr", &result.stderr_text, &result.stderr_base64),
    ] {
        match text {
            Some(text) => visible[stream] = json!(text),
            None => visible[format!("{stream}Base64")] = json!(base64),
        }
    }
    tool_text(visible.to_string(), result.termination != "exited")
}

fn tool_list(allow_execution: bool) -> Value {
    let mut tools = vec![json!({
        "name":"runanvil_capabilities",
        "description":"Report command backend availability and protocol limits.",
        "inputSchema":{"type":"object","additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    })];
    if allow_execution {
        tools.push(json!({
            "name":"runanvil_run",
            "description":"Run one command via argv or one POSIX subset script. It executes with local user permissions.",
            "inputSchema":{
                "type":"object",
                "additionalProperties":false,
                "properties":{
                    "argv":{"type":"array","minItems":1,"items":{"type":"string"}},
                    "script":{"type":"string","minLength":1},
                    "cwd":{"type":"string"},
                    "timeoutMs":{"type":"integer","minimum":1,"maximum":300000},
                    "maxOutputBytes":{"type":"integer","minimum":0,"maximum":1048576}
                },
                "oneOf":[{"required":["argv"]},{"required":["script"]}]
            }
        }));
    }
    json!({"tools":tools})
}

#[derive(Default)]
struct Handshake {
    initialized: bool,
    ready: bool,
}

fn server_info() -> Value {
    json!({"name":"RunAnvil", "version":env!("CARGO_PKG_VERSION")})
}

fn initialize(protocol: Protocol, params: &Value, capabilities: Value) -> Option<Value> {
    match protocol {
        Protocol::JsonRpc => {
            if params
                .get("protocolVersion")
                .is_some_and(|version| version.as_u64() != Some(1))
            {
                return None;
            }
            Some(json!({
                "protocolVersion":1,
                "serverInfo":server_info(),
                "capabilities":capabilities
            }))
        }
        Protocol::Mcp => {
            let requested = params.get("protocolVersion")?.as_str()?;
            params.get("capabilities")?.as_object()?;
            let client = params.get("clientInfo")?;
            client.get("name")?.as_str()?;
            client.get("version")?.as_str()?;
            let negotiated = match requested {
                MCP_PREVIOUS_VERSION => MCP_PREVIOUS_VERSION,
                _ => MCP_VERSION,
            };
            Some(json!({
                "protocolVersion":negotiated,
                "serverInfo":server_info(),
                "capabilities":{"tools":{"listChanged":false}}
            }))
        }
    }
}

fn handle_notification(
    connection: &Connection,
    method: &str,
    params: &Value,
    handshake: &mut Handshake,
) {
    if connection.protocol != Protocol::Mcp {
        return;
    }
    match method {
        "notifications/initialized" if handshake.initialized => handshake.ready = true,
        "notifications/cancelled" if handshake.ready => {
            if let Some(id) = params.get("requestId").and_then(RequestId::parse) {
                connection.jobs.lock().unwrap().cancel(&id, true);
            }
        }
        _ => {}
    }
}

fn execute_request(
    connection: &Connection,
    id: RequestId,
    arguments: Value,
    workers: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    if !connection.allow_execution {
        return match connection.protocol {
            Protocol::JsonRpc => {
                connection.send(error(Some(&id), -32003, EXECUTION_DISABLED, None))
            }
            Protocol::Mcp => connection.send(response(
                &id,
                tool_error("EXECUTION_DISABLED", EXECUTION_DISABLED),
            )),
        };
    }
    let parsed = serde_json::from_value::<RunRequest>(arguments);
    match parsed {
        Ok(request) if request.argv.is_some() != request.script.is_some() => {
            connection.start(id, request, workers)
        }
        _ => connection.send(error(
            Some(&id),
            -32602,
            "expected exactly one of argv or script and valid options",
            None,
        )),
    }
}

fn handle_request(
    connection: &Connection,
    request: Value,
    handshake: &mut Handshake,
    workers: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    let id = request.get("id").and_then(RequestId::parse);
    let method = request.get("method").and_then(Value::as_str);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || method.is_none_or(str::is_empty)
        || (request.get("id").is_some() && id.is_none())
    {
        return connection.send(error(None, -32600, "invalid request", None));
    }
    let method = method.unwrap();
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let Some(id) = id else {
        if params.is_object() {
            handle_notification(connection, method, &params, handshake);
        }
        return Ok(());
    };
    if connection.jobs.lock().unwrap().active.contains_key(&id) {
        return connection.send(error(None, -32600, "request ID is already in use", None));
    }
    if !params.is_object() {
        return connection.send(error(Some(&id), -32602, "params must be an object", None));
    }

    if method == "initialize" {
        if handshake.initialized {
            return connection.send(error(Some(&id), -32600, "already initialized", None));
        }
        return match initialize(connection.protocol, &params, connection.capabilities()) {
            Some(reply) => {
                handshake.initialized = true;
                connection.send(response(&id, reply))
            }
            None => connection.send(error(
                Some(&id),
                -32602,
                "invalid initialization parameters",
                None,
            )),
        };
    }

    if method == "ping" {
        return connection.send(response(&id, json!({})));
    }
    if connection.protocol == Protocol::Mcp && !handshake.ready {
        return connection.send(error(
            Some(&id),
            -32001,
            "MCP session is not initialized",
            None,
        ));
    }

    match (connection.protocol, method) {
        (Protocol::JsonRpc, "capabilities") => {
            connection.send(response(&id, connection.capabilities()))
        }
        (Protocol::JsonRpc, "execute") => execute_request(connection, id, params, workers),
        (Protocol::JsonRpc, "cancel") => {
            let Some(target) = params.get("requestId").and_then(RequestId::parse) else {
                return connection.send(error(
                    Some(&id),
                    -32602,
                    "missing or invalid requestId",
                    None,
                ));
            };
            let cancelled = connection.jobs.lock().unwrap().cancel(&target, false);
            connection.send(response(&id, json!({"cancelled":cancelled})))
        }
        (Protocol::Mcp, "tools/list") => {
            connection.send(response(&id, tool_list(connection.allow_execution)))
        }
        (Protocol::Mcp, "tools/call") => {
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match params.get("name").and_then(Value::as_str) {
                Some("runanvil_capabilities")
                    if arguments.as_object().is_some_and(|args| args.is_empty()) =>
                {
                    connection.send(response(
                        &id,
                        tool_text(connection.capabilities().to_string(), false),
                    ))
                }
                Some("runanvil_run") => execute_request(connection, id, arguments, workers),
                _ => connection.send(error(
                    Some(&id),
                    -32602,
                    "invalid tool name or arguments",
                    None,
                )),
            }
        }
        _ => connection.send(error(Some(&id), -32601, "method not found", None)),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Frame {
    End,
    Data,
    TooLarge,
}

fn read_frame(reader: &mut impl BufRead, buffer: &mut Vec<u8>) -> io::Result<Frame> {
    buffer.clear();
    let mut overflow = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if overflow {
                Frame::TooLarge
            } else if buffer.is_empty() {
                Frame::End
            } else {
                Frame::Data
            });
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let bytes = newline.unwrap_or(available.len());
        overflow |= buffer.len() + bytes > MAX_REQUEST_BYTES;
        if !overflow {
            buffer.extend_from_slice(&available[..bytes]);
        }
        reader.consume(bytes + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(if overflow {
                Frame::TooLarge
            } else {
                Frame::Data
            });
        }
    }
}

fn read_requests(
    reader: &mut impl BufRead,
    connection: &Connection,
    workers: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    let mut buffer = Vec::new();
    let mut handshake = Handshake::default();
    while !connection.jobs.lock().unwrap().closed {
        workers.retain(|worker| !worker.is_finished());
        match read_frame(reader, &mut buffer)? {
            Frame::End => break,
            Frame::TooLarge => {
                connection.send(error(None, -32600, "request exceeds 64 KiB", None))?
            }
            Frame::Data if buffer.iter().all(u8::is_ascii_whitespace) => {}
            Frame::Data => match serde_json::from_slice(&buffer) {
                Ok(request) => handle_request(connection, request, &mut handshake, workers)?,
                Err(_) => connection.send(error(None, -32700, "invalid JSON", None))?,
            },
        }
    }
    Ok(())
}

fn serve_with(
    mut input: impl BufRead,
    mut output: impl Write + Send + 'static,
    runtime: Arc<Runtime>,
    protocol: Protocol,
    allow_execution: bool,
) -> io::Result<()> {
    let (sender, receiver) = mpsc::sync_channel::<Value>(MAX_PENDING_RESPONSES);
    let jobs = Arc::new(Mutex::new(Jobs::default()));
    let writer_jobs = Arc::clone(&jobs);
    let writer = thread::Builder::new()
        .name("runanvil-stdout".into())
        .spawn(move || -> io::Result<()> {
            let result = (|| {
                for response in receiver {
                    serde_json::to_writer(&mut output, &response)?;
                    output.write_all(b"\n")?;
                    output.flush()?;
                }
                Ok(())
            })();
            if result.is_err() {
                writer_jobs.lock().unwrap().close();
            }
            result
        })?;
    let connection = Connection {
        runtime,
        protocol,
        allow_execution,
        jobs,
        output: sender,
    };
    let mut workers = Vec::new();
    let read = read_requests(&mut input, &connection, &mut workers);
    connection.jobs.lock().unwrap().close();
    drop(connection);
    for worker in workers {
        worker
            .join()
            .map_err(|_| io::Error::other("execution worker panicked"))?;
    }
    let write = writer
        .join()
        .map_err(|_| io::Error::other("stdout writer panicked"))?;
    read.and(write)
}

pub fn serve(runtime: Arc<Runtime>, protocol: Protocol, allow_execution: bool) -> io::Result<()> {
    serve_with(
        io::stdin().lock(),
        io::stdout(),
        runtime,
        protocol,
        allow_execution,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[derive(Clone, Default)]
    struct CapturedOutput(Arc<Mutex<Vec<u8>>>);

    impl Write for CapturedOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn reader_recovers_from_oversized_frame_without_growing_beyond_limit() {
        let mut input = vec![b'x'; MAX_REQUEST_BYTES + 1024];
        input.extend_from_slice(b"\n{}\r\n{\"last\":true}");
        let mut reader = BufReader::with_capacity(7, Cursor::new(input));
        let mut buffer = Vec::new();
        assert_eq!(
            read_frame(&mut reader, &mut buffer).unwrap(),
            Frame::TooLarge
        );
        assert!(buffer.len() <= MAX_REQUEST_BYTES);
        assert_eq!(read_frame(&mut reader, &mut buffer).unwrap(), Frame::Data);
        assert_eq!(buffer, b"{}\r");
        assert_eq!(read_frame(&mut reader, &mut buffer).unwrap(), Frame::Data);
        assert_eq!(buffer, br#"{"last":true}"#);
        assert_eq!(read_frame(&mut reader, &mut buffer).unwrap(), Frame::End);
    }

    #[test]
    fn mcp_negotiates_known_versions_without_adding_execution_by_default() {
        for (requested, expected) in [
            (MCP_PREVIOUS_VERSION, MCP_PREVIOUS_VERSION),
            ("unknown-version", MCP_VERSION),
        ] {
            let init = initialize(
                Protocol::Mcp,
                &json!({
                    "protocolVersion":requested,
                    "clientInfo":{"name":"test","version":"1"},
                    "capabilities":{}
                }),
                json!({}),
            )
            .unwrap();
            assert_eq!(init["protocolVersion"], expected);
            assert_eq!(init["capabilities"]["tools"]["listChanged"], false);
        }
        assert!(initialize(Protocol::Mcp, &json!({}), json!({})).is_none());
        let tools = tool_list(false);
        assert_eq!(tools["tools"].as_array().unwrap().len(), 1);
        assert_eq!(tools["tools"][0]["name"], "runanvil_capabilities");
        assert_eq!(tool_list(true)["tools"][1]["name"], "runanvil_run");
    }

    #[test]
    fn stdio_recovers_from_bad_frames_and_rejects_execution_without_opt_in() {
        let mut input = b"incorrect JSON\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_REQUEST_BYTES + 1));
        input.push(b'\n');
        for request in [
            json!({"jsonrpc":"2.0","id":1,"method":"capabilities"}),
            json!({"jsonrpc":"2.0","id":2,"method":"execute","params":{"argv":["echo","blocked"]}}),
        ] {
            serde_json::to_writer(&mut input, &request).unwrap();
            input.push(b'\n');
        }

        let runtime = Arc::new(Runtime::open(None, None).unwrap());
        let output = CapturedOutput::default();
        serve_with(
            Cursor::new(input),
            output.clone(),
            runtime,
            Protocol::JsonRpc,
            false,
        )
        .unwrap();

        let lines = output.0.lock().unwrap();
        let replies: Vec<Value> = lines
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["error"]["code"], -32700);
        assert_eq!(replies[1]["error"]["code"], -32600);
        assert_eq!(replies[2]["result"]["executionEnabled"], false);
        assert_eq!(replies[3]["error"]["code"], -32003);
    }

    #[test]
    fn cancellation_matches_typed_id_and_can_suppress_the_mcp_response() {
        let mut jobs = Jobs::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let id = RequestId::parse(&json!(123)).unwrap();
        jobs.active.insert(
            id.clone(),
            Job {
                cancel: Arc::clone(&cancel),
                suppress_result: false,
            },
        );
        assert!(!jobs.cancel(&RequestId::parse(&json!("123")).unwrap(), true));
        assert!(!cancel.load(Ordering::Acquire));
        assert!(jobs.cancel(&id, true));
        assert!(cancel.load(Ordering::Acquire));
        assert!(jobs.active.get(&id).unwrap().suppress_result);
    }
}
