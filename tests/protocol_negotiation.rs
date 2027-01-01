use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcp_discovery::error::DiscoveryError;
use mcp_discovery::{DiscoveryCommand, McpDiscovery, PrintOptions};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
struct RecordedRequest {
    headers: HashMap<String, String>,
    body: Value,
}

impl RecordedRequest {
    fn method(&self) -> &str {
        self.body
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn protocol_version(&self) -> Option<&str> {
        self.headers.get("mcp-protocol-version").map(String::as_str)
    }
}

struct MockResponse {
    status: u16,
    body: String,
    content_type: Option<&'static str>,
}

impl MockResponse {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: body.to_string(),
            content_type: Some("application/json"),
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            body: String::new(),
            content_type: None,
        }
    }
}

struct MockServer {
    url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(
        handler: impl Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_handle = Arc::clone(&requests);
        let handler = Arc::new(handler);

        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let requests = Arc::clone(&requests_handle);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let Some((headers, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let request = RecordedRequest { headers, body };
                    let response = handler(&request);
                    requests.lock().unwrap().push(request);
                    let _ = write_response(&mut stream, &response).await;
                });
            }
        });

        Self {
            url: format!("http://{addr}/mcp"),
            requests,
            task,
        }
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<(HashMap<String, String>, Value)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;
    let mut headers = HashMap::new();

    loop {
        if header_end.is_none() {
            if let Some(pos) = find_subsequence(&buffer, b"\r\n\r\n") {
                header_end = Some(pos);
                let header_text = String::from_utf8_lossy(&buffer[..pos]);
                for line in header_text.lines().skip(1) {
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim().to_ascii_lowercase();
                        let value = value.trim().to_string();
                        if name == "content-length" {
                            content_length = value.parse().unwrap_or(0);
                        }
                        headers.insert(name, value);
                    }
                }
            }
        }

        if let Some(pos) = header_end {
            if buffer.len() >= pos + 4 + content_length {
                let body_start = pos + 4;
                let body = &buffer[body_start..body_start + content_length];
                let body = serde_json::from_slice(body).unwrap_or(Value::Null);
                return Some((headers, body));
            }
        }

        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn write_response(stream: &mut TcpStream, response: &MockResponse) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status,
        reason,
        response.body.len()
    );
    if let Some(content_type) = response.content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str("\r\n");

    stream.write_all(head.as_bytes()).await?;
    stream.write_all(response.body.as_bytes()).await?;
    stream.flush().await
}

fn rpc_result(request: &RecordedRequest, result: Value) -> MockResponse {
    let id = request.body.get("id").cloned().unwrap_or(Value::Null);
    MockResponse::json(200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn rpc_error(
    request: &RecordedRequest,
    status: u16,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> MockResponse {
    let id = request.body.get("id").cloned().unwrap_or(Value::Null);
    let mut error = json!({"code": code, "message": message});
    if let Some(data) = data {
        error["data"] = data;
    }
    MockResponse::json(status, json!({"jsonrpc": "2.0", "id": id, "error": error}))
}

fn unexpected_method(method: &str) -> MockResponse {
    MockResponse::json(
        500,
        json!({"error": format!("unexpected method: {method}")}),
    )
}

fn modern_handler(request: &RecordedRequest) -> MockResponse {
    match request.method() {
        "server/discover" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "prompts": {},
                    "resources": {}
                },
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": {
                        "name": "modern-server",
                        "version": "1.2.3",
                        "title": "Modern Server",
                        "description": "Modern server description",
                        "websiteUrl": "https://modern.example.test"
                    }
                }
            }),
        ),
        "tools/list" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "tools": [
                    {
                        "name": "zeta",
                        "title": "Zeta",
                        "description": "Zeta tool",
                        "icons": [{
                            "src": "https://example.test/icon.png",
                            "mimeType": "image/png",
                            "sizes": ["48x48"],
                            "theme": "light"
                        }],
                        "inputSchema": {
                            "$schema": "https://json-schema.org/draft/2020-12/schema",
                            "type": "object",
                            "properties": {
                                "message": {"$ref": "#/$defs/Greeting"}
                            },
                            "required": ["message"],
                            "$defs": {
                                "Greeting": {"type": "string", "description": "greeting text"}
                            }
                        },
                        "annotations": {
                            "readOnlyHint": true,
                            "title": "Zeta"
                        },
                        "_meta": {"source": "modern"}
                    },
                    {
                        "name": "alpha",
                        "description": "Alpha tool",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "count": {"type": "integer"}
                            },
                            "required": ["count"]
                        }
                    }
                ]
            }),
        ),
        "prompts/list" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "prompts": [{
                    "name": "greet",
                    "title": "Greet",
                    "description": "Greeting prompt",
                    "arguments": [{
                        "name": "who",
                        "description": "Who to greet",
                        "required": true
                    }],
                    "icons": [{
                        "src": "https://example.test/prompt.png",
                        "mimeType": "image/png",
                        "sizes": ["48x48"]
                    }],
                    "_meta": {"source": "modern"}
                }]
            }),
        ),
        "resources/list" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "resources": [{
                    "name": "readme",
                    "title": "Readme",
                    "description": "Readme resource",
                    "uri": "file:///readme.md",
                    "mimeType": "text/markdown",
                    "size": 12,
                    "annotations": {
                        "audience": ["user"],
                        "lastModified": "2026-01-01T00:00:00Z",
                        "priority": 0.5
                    },
                    "_meta": {"source": "modern"}
                }]
            }),
        ),
        "resources/templates/list" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "resourceTemplates": [{
                    "name": "file",
                    "title": "File",
                    "description": "File template",
                    "uriTemplate": "file:///{path}",
                    "mimeType": "text/plain",
                    "annotations": {"priority": 0.5},
                    "_meta": {"source": "modern"}
                }]
            }),
        ),
        method => unexpected_method(method),
    }
}

fn legacy_handler(request: &RecordedRequest) -> MockResponse {
    match request.method() {
        "server/discover" => rpc_error(
            request,
            400,
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported": ["2025-11-25"]})),
        ),
        "initialize" => {
            if request.body["params"]["protocolVersion"] != "2025-11-25" {
                return MockResponse::json(500, json!({"error": "unexpected protocol version"}));
            }
            rpc_result(
                request,
                json!({
                    "protocolVersion": "2025-11-25",
                    "serverInfo": {
                        "name": "legacy-server",
                        "version": "0.9.0",
                        "title": "Legacy Server",
                        "description": "Legacy server description",
                        "websiteUrl": "https://legacy.example.test"
                    },
                    "capabilities": {
                        "tools": {},
                        "prompts": {},
                        "resources": {}
                    }
                }),
            )
        }
        "notifications/initialized" => MockResponse::empty(202),
        "tools/list" => rpc_result(
            request,
            json!({
                "tools": [{
                    "name": "legacy_tool",
                    "title": "Legacy Tool",
                    "description": "Legacy tool",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "description": "Name"}
                        },
                        "required": ["name"]
                    },
                    "icons": [{
                        "src": "https://example.test/legacy.png",
                        "mimeType": "image/png"
                    }],
                    "annotations": {"readOnlyHint": true},
                    "execution": {"taskSupport": "optional"},
                    "_meta": {"source": "legacy"}
                }]
            }),
        ),
        "prompts/list" => rpc_result(
            request,
            json!({
                "prompts": [{
                    "name": "legacy_prompt",
                    "description": "Legacy prompt"
                }]
            }),
        ),
        "resources/list" => rpc_result(
            request,
            json!({
                "resources": [{
                    "name": "legacy_resource",
                    "uri": "legacy://resource",
                    "mimeType": "text/plain"
                }]
            }),
        ),
        "resources/templates/list" => rpc_result(request, json!({"resourceTemplates": []})),
        method => unexpected_method(method),
    }
}

fn discovery_for(url: &str) -> McpDiscovery {
    McpDiscovery::new(DiscoveryCommand::Print(PrintOptions {
        template: None,
        template_file: None,
        template_string: None,
        template_url: None,
        cache_dir: None,
        log_level: None,
        mcp_server_cmd: Vec::new(),
        url: Some(url.to_string()),
        auth: Default::default(),
    }))
}

fn discovery_for_command(mcp_server_cmd: Vec<String>) -> McpDiscovery {
    McpDiscovery::new(DiscoveryCommand::Print(PrintOptions {
        template: None,
        template_file: None,
        template_string: None,
        template_url: None,
        cache_dir: None,
        log_level: None,
        mcp_server_cmd,
        url: None,
        auth: Default::default(),
    }))
}

async fn run_discovery(
    server: &MockServer,
) -> Result<mcp_discovery::McpServerInfo, DiscoveryError> {
    let mut discovery = discovery_for(&server.url);
    tokio::time::timeout(Duration::from_secs(5), discovery.discover())
        .await
        .expect("discovery timed out")
        .cloned()
}

#[tokio::test]
async fn discovers_server_using_modern_protocol() {
    let server = MockServer::start(modern_handler).await;

    let info = run_discovery(&server)
        .await
        .expect("modern discovery failed");

    assert_eq!(info.name, "modern-server");
    assert_eq!(info.version, "1.2.3");
    assert_eq!(info.title.as_deref(), Some("Modern Server"));
    assert_eq!(
        info.description.as_deref(),
        Some("Modern server description")
    );
    assert_eq!(
        info.website_url.as_deref(),
        Some("https://modern.example.test")
    );
    assert!(info.capabilities.tools);
    assert!(info.capabilities.prompts);
    assert!(info.capabilities.resources);
    assert!(!info.capabilities.logging);
    assert!(!info.capabilities.completions);
    assert!(!info.capabilities.experimental);
    assert!(!info.capabilities.task.supports_tasks());

    let tools = info.tools.as_ref().expect("missing tools");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "alpha");
    assert_eq!(tools[0].params.len(), 1);
    assert_eq!(tools[0].params[0].param_type.to_string(), "integer");

    let zeta = &tools[1];
    assert_eq!(zeta.name, "zeta");
    assert_eq!(zeta.title.as_deref(), Some("Zeta"));
    assert_eq!(zeta.icons.len(), 1);
    assert_eq!(zeta.icons[0].src, "https://example.test/icon.png");
    assert_eq!(
        zeta.annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint),
        Some(true)
    );
    assert_eq!(zeta.meta.as_ref().unwrap()["source"], "modern");
    assert!(zeta.execution.is_none());
    assert_eq!(zeta.params.len(), 1);
    assert_eq!(zeta.params[0].param_name, "message");
    assert_eq!(zeta.params[0].param_type.to_string(), "string");

    let prompts = info.prompts.as_ref().expect("missing prompts");
    assert_eq!(prompts[0].name, "greet");
    assert_eq!(prompts[0].title.as_deref(), Some("Greet"));
    assert_eq!(prompts[0].arguments[0].name, "who");
    assert_eq!(prompts[0].meta.as_ref().unwrap()["source"], "modern");

    let resources = info.resources.as_ref().expect("missing resources");
    assert_eq!(resources[0].name, "readme");
    assert_eq!(resources[0].uri, "file:///readme.md");
    assert_eq!(
        resources[0]
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.last_modified.as_deref()),
        Some("2026-01-01T00:00:00Z")
    );

    let templates = info
        .resource_templates
        .as_ref()
        .expect("missing resource templates");
    assert_eq!(templates[0].name, "file");
    assert_eq!(templates[0].uri_template, "file:///{path}");

    let requests = server.recorded();
    let methods: Vec<_> = requests.iter().map(RecordedRequest::method).collect();
    assert_eq!(
        methods,
        [
            "server/discover",
            "tools/list",
            "prompts/list",
            "resources/list",
            "resources/templates/list"
        ]
    );

    for request in &requests {
        assert_eq!(request.protocol_version(), Some("2026-07-28"));
        assert_eq!(
            request.headers.get("mcp-method").map(String::as_str),
            Some(request.method())
        );
    }
    let discover_meta = &requests[0].body["params"]["_meta"];
    assert_eq!(
        discover_meta["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(
        discover_meta["io.modelcontextprotocol/clientInfo"]["name"],
        env!("CARGO_PKG_NAME")
    );
    assert_eq!(
        discover_meta["io.modelcontextprotocol/clientCapabilities"]["roots"],
        json!({})
    );
    assert!(
        discover_meta["io.modelcontextprotocol/clientCapabilities"]["elicitation"].is_object(),
        "client capabilities should advertise elicitation support"
    );
    assert!(
        discover_meta["io.modelcontextprotocol/clientCapabilities"]["sampling"].is_object(),
        "client capabilities should advertise sampling support"
    );
    assert_eq!(
        discover_meta["io.modelcontextprotocol/clientCapabilities"]["extensions"]
            ["io.modelcontextprotocol/tasks"],
        json!({})
    );
}

#[tokio::test]
async fn falls_back_to_legacy_protocol_when_modern_is_rejected() {
    let server = MockServer::start(legacy_handler).await;

    let info = run_discovery(&server)
        .await
        .expect("legacy fallback failed");

    assert_eq!(info.name, "legacy-server");
    assert_eq!(info.version, "0.9.0");
    assert_eq!(info.title.as_deref(), Some("Legacy Server"));
    assert!(info.capabilities.tools);
    assert!(info.capabilities.prompts);
    assert!(info.capabilities.resources);

    let tools = info.tools.as_ref().expect("missing tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "legacy_tool");
    assert_eq!(
        tools[0]
            .execution
            .as_ref()
            .and_then(|execution| execution.task_support),
        Some(rust_mcp_sdk::schema::ToolExecutionTaskSupport::Optional)
    );
    assert_eq!(tools[0].meta.as_ref().unwrap()["source"], "legacy");

    assert_eq!(
        info.prompts.as_ref().expect("missing prompts")[0].name,
        "legacy_prompt"
    );
    assert_eq!(
        info.resources.as_ref().expect("missing resources")[0].uri,
        "legacy://resource"
    );

    let requests = server.recorded();
    assert_eq!(requests[0].method(), "server/discover");
    assert_eq!(requests[0].protocol_version(), Some("2026-07-28"));

    let initialize = requests
        .iter()
        .find(|request| request.method() == "initialize")
        .expect("legacy initialize request was not sent");
    assert_eq!(initialize.body["params"]["protocolVersion"], "2025-11-25");
    assert!(requests
        .iter()
        .any(|request| request.method() == "tools/list"));
}

#[tokio::test]
async fn falls_back_when_modern_discover_does_not_offer_modern_version() {
    let server = MockServer::start(|request| {
        if request.method() == "server/discover" {
            return rpc_result(
                request,
                json!({
                    "cacheScope": "public",
                    "resultType": "complete",
                    "ttlMs": 0,
                    "supportedVersions": ["2025-11-25"],
                    "capabilities": {"tools": {}},
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "misleading-modern-server",
                            "version": "0.0.1"
                        }
                    }
                }),
            );
        }
        legacy_handler(request)
    })
    .await;

    let info = run_discovery(&server)
        .await
        .expect("legacy fallback failed");

    assert_eq!(info.name, "legacy-server");
    let requests = server.recorded();
    assert_eq!(requests[0].method(), "server/discover");
    assert!(!requests
        .iter()
        .any(|request| request.method() == "tools/list"
            && request.protocol_version() == Some("2026-07-28")));
    assert!(requests
        .iter()
        .any(|request| request.method() == "initialize"));
}

#[tokio::test]
async fn rejects_legacy_server_negotiating_unsupported_version() {
    let server = MockServer::start(|request| match request.method() {
        "server/discover" => rpc_error(
            request,
            400,
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported": ["2025-06-18"]})),
        ),
        "initialize" => rpc_result(
            request,
            json!({
                "protocolVersion": "2025-06-18",
                "serverInfo": {
                    "name": "old-server",
                    "version": "0.1.0"
                },
                "capabilities": {"tools": {}}
            }),
        ),
        "notifications/initialized" => MockResponse::empty(202),
        method => unexpected_method(method),
    })
    .await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolNegotiationFailed { attempts } => {
            assert!(attempts.contains("2026-07-28"));
            assert!(attempts.contains("2025-11-25"));
            assert!(attempts.contains("2025-06-18"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.recorded();
    assert!(requests
        .iter()
        .any(|request| request.method() == "initialize"));
    assert!(!requests
        .iter()
        .any(|request| request.method() == "tools/list"));
}

#[tokio::test]
async fn reports_negotiation_failure_when_no_supported_protocol_is_available() {
    let server = MockServer::start(|request| {
        rpc_error(
            request,
            400,
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported": []})),
        )
    })
    .await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolNegotiationFailed { attempts } => {
            assert!(attempts.contains("2026-07-28"));
            assert!(attempts.contains("2025-11-25"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.recorded();
    let methods: Vec<_> = requests.iter().map(RecordedRequest::method).collect();
    assert!(methods.contains(&"server/discover"));
    assert!(methods.contains(&"initialize"));
}

#[tokio::test]
async fn does_not_fall_back_on_not_found_response() {
    let server = MockServer::start(|_| MockResponse::empty(404)).await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolAttemptFailed { protocol, error } => {
            assert_eq!(protocol, "2026-07-28");
            assert!(error.contains("404"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.recorded();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), "server/discover");
}

#[tokio::test]
async fn does_not_fall_back_on_unauthorized_response() {
    let server = MockServer::start(|_| MockResponse::empty(401)).await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolAttemptFailed { protocol, error } => {
            assert_eq!(protocol, "2026-07-28");
            assert!(error.contains("401"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.recorded();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), "server/discover");
}

#[tokio::test]
async fn maps_modern_tasks_extension_capability() {
    let server = MockServer::start(|request| match request.method() {
        "server/discover" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "extensions": {
                        "io.modelcontextprotocol/tasks": {}
                    }
                },
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": {
                        "name": "tasks-server",
                        "version": "1.0.0"
                    }
                }
            }),
        ),
        method => unexpected_method(method),
    })
    .await;

    let info = run_discovery(&server)
        .await
        .expect("modern discovery failed");

    assert!(info.capabilities.task.supports_tasks());
    assert!(info.capabilities.task.tool_call_task);
    assert!(info.capabilities.task.cancel_task);
    assert!(!info.capabilities.task.list_task);
}

#[tokio::test]
async fn does_not_fall_back_when_modern_list_fails_after_negotiation() {
    let server = MockServer::start(|request| match request.method() {
        "server/discover" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}},
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": {
                        "name": "broken-modern-server",
                        "version": "1.0.0"
                    }
                }
            }),
        ),
        "tools/list" => rpc_error(request, 500, -32603, "list failed", None),
        method => unexpected_method(method),
    })
    .await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolAttemptFailed { protocol, error } => {
            assert_eq!(protocol, "2026-07-28");
            assert!(error.contains("list failed"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.recorded();
    assert!(requests
        .iter()
        .all(|request| request.method() != "initialize"));
}

#[tokio::test]
async fn falls_back_when_modern_discover_method_is_not_found() {
    let server = MockServer::start(|request| {
        if request.method() == "server/discover" {
            return rpc_error(request, 400, -32601, "Method not found", None);
        }
        legacy_handler(request)
    })
    .await;

    let info = run_discovery(&server)
        .await
        .expect("legacy fallback failed");

    assert_eq!(info.name, "legacy-server");
    assert!(server
        .recorded()
        .iter()
        .any(|request| request.method() == "initialize"));
}

#[tokio::test]
async fn paginates_modern_lists() {
    let server = MockServer::start(|request| {
        let cursor = request.body["params"]["cursor"].as_str();
        match request.method() {
            "server/discover" => rpc_result(
                request,
                json!({
                    "cacheScope": "public",
                    "resultType": "complete",
                    "ttlMs": 0,
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {
                        "tools": {},
                        "prompts": {},
                        "resources": {}
                    },
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "paginated-modern-server",
                            "version": "1.0.0"
                        }
                    }
                }),
            ),
            "tools/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "tools": [{"name": "tool-1", "inputSchema": {"type": "object"}}],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "tools": [{"name": "tool-2", "inputSchema": {"type": "object"}}]
                    }),
                ),
                _ => unexpected_method("tools/list with invalid cursor"),
            },
            "prompts/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "prompts": [{"name": "prompt-1"}],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "prompts": [{"name": "prompt-2"}]
                    }),
                ),
                _ => unexpected_method("prompts/list with invalid cursor"),
            },
            "resources/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "resources": [{"name": "resource-1", "uri": "test://1"}],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "resources": [{"name": "resource-2", "uri": "test://2"}]
                    }),
                ),
                _ => unexpected_method("resources/list with invalid cursor"),
            },
            "resources/templates/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "resourceTemplates": [{
                            "name": "template-1",
                            "uriTemplate": "test://{id}"
                        }],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "cacheScope": "public",
                        "resultType": "complete",
                        "ttlMs": 0,
                        "resourceTemplates": [{
                            "name": "template-2",
                            "uriTemplate": "test://{id}/extra"
                        }]
                    }),
                ),
                _ => unexpected_method("resources/templates/list with invalid cursor"),
            },
            method => unexpected_method(method),
        }
    })
    .await;

    let info = run_discovery(&server)
        .await
        .expect("paginated modern discovery failed");

    let tool_names: Vec<_> = info
        .tools
        .as_ref()
        .unwrap()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(tool_names, ["tool-1", "tool-2"]);
    let prompt_names: Vec<_> = info
        .prompts
        .as_ref()
        .unwrap()
        .iter()
        .map(|prompt| prompt.name.as_str())
        .collect();
    assert_eq!(prompt_names, ["prompt-1", "prompt-2"]);
    let resource_names: Vec<_> = info
        .resources
        .as_ref()
        .unwrap()
        .iter()
        .map(|resource| resource.name.as_str())
        .collect();
    assert_eq!(resource_names, ["resource-1", "resource-2"]);
    let template_names: Vec<_> = info
        .resource_templates
        .as_ref()
        .unwrap()
        .iter()
        .map(|template| template.name.as_str())
        .collect();
    assert_eq!(template_names, ["template-1", "template-2"]);

    let requests = server.recorded();
    for method in [
        "tools/list",
        "prompts/list",
        "resources/list",
        "resources/templates/list",
    ] {
        let cursors: Vec<_> = requests
            .iter()
            .filter(|request| request.method() == method)
            .map(|request| request.body["params"]["cursor"].as_str())
            .collect();
        assert_eq!(cursors, [None, Some("page-2")], "method {method}");
    }
}

#[tokio::test]
async fn rejects_repeated_pagination_cursor() {
    let server = MockServer::start(|request| match request.method() {
        "server/discover" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}},
                "_meta": {
                    "io.modelcontextprotocol/serverInfo": {
                        "name": "looping-modern-server",
                        "version": "1.0.0"
                    }
                }
            }),
        ),
        "tools/list" => rpc_result(
            request,
            json!({
                "cacheScope": "public",
                "resultType": "complete",
                "ttlMs": 0,
                "tools": [],
                "nextCursor": "same-cursor"
            }),
        ),
        method => unexpected_method(method),
    })
    .await;

    let error = run_discovery(&server)
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolAttemptFailed { protocol, error } => {
            assert_eq!(protocol, "2026-07-28");
            assert!(error.contains("repeated a pagination cursor"));
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn paginates_legacy_lists() {
    let server = MockServer::start(|request| {
        let cursor = request.body["params"]["cursor"].as_str();
        match request.method() {
            "server/discover" => rpc_error(
                request,
                400,
                -32022,
                "Unsupported protocol version",
                Some(json!({"supported": ["2025-11-25"]})),
            ),
            "initialize" => rpc_result(
                request,
                json!({
                    "protocolVersion": "2025-11-25",
                    "serverInfo": {
                        "name": "paginated-legacy-server",
                        "version": "1.0.0"
                    },
                    "capabilities": {
                        "tools": {},
                        "prompts": {},
                        "resources": {}
                    }
                }),
            ),
            "notifications/initialized" => MockResponse::empty(202),
            "tools/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "tools": [{
                            "name": "tool-1",
                            "inputSchema": {"type": "object"}
                        }],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "tools": [{
                            "name": "tool-2",
                            "inputSchema": {"type": "object"}
                        }]
                    }),
                ),
                _ => unexpected_method("tools/list with invalid cursor"),
            },
            "prompts/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "prompts": [{"name": "prompt-1"}],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(request, json!({"prompts": [{"name": "prompt-2"}]})),
                _ => unexpected_method("prompts/list with invalid cursor"),
            },
            "resources/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "resources": [{"name": "resource-1", "uri": "test://1"}],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "resources": [{"name": "resource-2", "uri": "test://2"}]
                    }),
                ),
                _ => unexpected_method("resources/list with invalid cursor"),
            },
            "resources/templates/list" => match cursor {
                None => rpc_result(
                    request,
                    json!({
                        "resourceTemplates": [{
                            "name": "template-1",
                            "uriTemplate": "test://{id}"
                        }],
                        "nextCursor": "page-2"
                    }),
                ),
                Some("page-2") => rpc_result(
                    request,
                    json!({
                        "resourceTemplates": [{
                            "name": "template-2",
                            "uriTemplate": "test://{id}/extra"
                        }]
                    }),
                ),
                _ => unexpected_method("resources/templates/list with invalid cursor"),
            },
            method => unexpected_method(method),
        }
    })
    .await;

    let info = run_discovery(&server)
        .await
        .expect("paginated legacy discovery failed");

    let tool_names: Vec<_> = info
        .tools
        .as_ref()
        .unwrap()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(tool_names, ["tool-1", "tool-2"]);
    assert_eq!(
        info.prompts
            .as_ref()
            .unwrap()
            .iter()
            .map(|prompt| prompt.name.as_str())
            .collect::<Vec<_>>(),
        ["prompt-1", "prompt-2"]
    );
    assert_eq!(
        info.resources
            .as_ref()
            .unwrap()
            .iter()
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>(),
        ["resource-1", "resource-2"]
    );
    assert_eq!(
        info.resource_templates
            .as_ref()
            .unwrap()
            .iter()
            .map(|template| template.name.as_str())
            .collect::<Vec<_>>(),
        ["template-1", "template-2"]
    );

    let requests = server.recorded();
    for method in [
        "tools/list",
        "prompts/list",
        "resources/list",
        "resources/templates/list",
    ] {
        let cursors: Vec<_> = requests
            .iter()
            .filter(|request| request.method() == method)
            .map(|request| request.body["params"]["cursor"].as_str())
            .collect();
        assert_eq!(cursors, [None, Some("page-2")], "method {method}");
    }
}

#[tokio::test]
async fn failed_repeat_discovery_clears_previous_server_info() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_for_handler = Arc::clone(&fail);
    let server = MockServer::start(move |request| match request.method() {
        "server/discover" if !fail_for_handler.load(std::sync::atomic::Ordering::SeqCst) => {
            rpc_result(
                request,
                json!({
                    "cacheScope": "public",
                    "resultType": "complete",
                    "ttlMs": 0,
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {},
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "temporary-modern-server",
                            "version": "1.0.0"
                        }
                    }
                }),
            )
        }
        _ => rpc_error(request, 500, -32603, "server unavailable", None),
    })
    .await;

    let mut discovery = discovery_for(&server.url);
    let first = tokio::time::timeout(Duration::from_secs(5), discovery.discover())
        .await
        .expect("discovery timed out")
        .expect("first discovery failed")
        .clone();
    assert_eq!(first.name, "temporary-modern-server");

    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let error = tokio::time::timeout(Duration::from_secs(5), discovery.discover())
        .await
        .expect("discovery timed out")
        .expect_err("second discovery should fail");
    assert!(matches!(
        error,
        DiscoveryError::ProtocolAttemptFailed { .. }
    ));
    assert!(discovery.server_info.is_none());
}

#[tokio::test]
async fn reports_fatal_error_without_launch_command() {
    let mut discovery = discovery_for_command(Vec::new());
    let error = discovery
        .discover()
        .await
        .expect_err("discovery should fail");

    match error {
        DiscoveryError::ProtocolAttemptFailed { protocol, error } => {
            assert_eq!(protocol, "2026-07-28");
            assert!(error.contains("No MCP server command was provided"));
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[cfg(unix)]
fn write_mock_script(dir: &tempfile::TempDir, name: &str, content: &str) -> String {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
    path.to_string_lossy().into_owned()
}

#[cfg(unix)]
#[tokio::test]
async fn discovers_modern_server_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_mock_script(
        &dir,
        "mock-modern.sh",
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *"\"method\":\"server/discover\""*)
      id=$(printf "%s" "$line" | sed -n "s/.*\"id\":\([0-9][0-9]*\).*/\1/p")
      printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"cacheScope\":\"public\",\"resultType\":\"complete\",\"ttlMs\":0,\"supportedVersions\":[\"2026-07-28\"],\"capabilities\":{},\"_meta\":{\"io.modelcontextprotocol/serverInfo\":{\"name\":\"stdio-modern-server\",\"version\":\"1.0.0\"}}}}\n" "$id"
      ;;
  esac
done
"#,
    );
    let mut discovery = discovery_for_command(vec![script]);

    let info = tokio::time::timeout(Duration::from_secs(5), discovery.discover())
        .await
        .expect("discovery timed out")
        .expect("modern stdio discovery failed");

    assert_eq!(info.name, "stdio-modern-server");
    assert_eq!(info.version, "1.0.0");
}

#[cfg(unix)]
#[tokio::test]
async fn falls_back_to_legacy_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_mock_script(
        &dir,
        "mock-legacy.sh",
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *server/discover*)
      id=$(printf "%s" "$line" | sed -n "s/.*\"id\":\([0-9][0-9]*\).*/\1/p")
      printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32022,\"message\":\"Unsupported protocol version\"}}\n" "$id"
      ;;
    *\"initialize\"*)
      id=$(printf "%s" "$line" | sed -n "s/.*\"id\":\([0-9][0-9]*\).*/\1/p")
      printf "{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":\"2025-11-25\",\"serverInfo\":{\"name\":\"stdio-legacy-server\",\"version\":\"1.0.0\"},\"capabilities\":{}}}\n" "$id"
      ;;
  esac
done
"#,
    );
    let mut discovery = discovery_for_command(vec![script]);

    let info = tokio::time::timeout(Duration::from_secs(5), discovery.discover())
        .await
        .expect("discovery timed out")
        .expect("legacy stdio fallback failed");

    assert_eq!(info.name, "stdio-legacy-server");
    assert_eq!(info.version, "1.0.0");
}
