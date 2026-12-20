//! End-to-end integration tests spawning the real compiled `rstrans-daemon` binary.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use rstrans_protocol::error::{
    INVALID_CONFIG, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
    REQUEST_CANCELLED,
};
use serde_json::{Value, json};

struct DaemonClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    temp_dir: PathBuf,
}

impl DaemonClient {
    fn spawn(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temp_dir = std::env::temp_dir().join(format!(
            "rstrans-daemon-rpc-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let bin = env!("CARGO_BIN_EXE_rstrans-daemon");
        let mut child = Command::new(bin)
            .args(["--cache-dir"])
            .arg(&temp_dir)
            .args(["--log-level", "info"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn rstrans-daemon");

        let stdin = child.stdin.take().expect("daemon stdin");
        let stdout = BufReader::new(child.stdout.take().expect("daemon stdout"));

        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            temp_dir,
        }
    }

    fn send_notification(&mut self, method: &str, params: &Value) {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&msg).expect("serialize notification");
        writeln!(self.stdin, "{line}").expect("write notification");
        self.stdin.flush().expect("flush notification");
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&msg).expect("serialize request");
        writeln!(self.stdin, "{line}").expect("write request");
        self.stdin.flush().expect("flush request");

        let mut buf = String::new();
        loop {
            buf.clear();
            let n = self.stdout.read_line(&mut buf).expect("read stdout line");
            assert!(n > 0, "daemon closed stdout before responding to {method}");
            let parsed: Value = serde_json::from_str(buf.trim()).expect("valid NDJSON line");
            if parsed.get("method").is_some() && parsed.get("id").is_none() {
                continue;
            }
            if parsed.get("id").and_then(Value::as_i64) == Some(id) {
                return parsed;
            }
        }
    }

    fn wait_exit_code(&mut self) -> Option<i32> {
        self.child.wait().expect("wait for daemon").code()
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

fn configure_offline_provider(client: &mut DaemonClient, base_url: &str) -> Value {
    let ws_root = client.temp_dir.to_string_lossy().to_string();
    client.request(
        "config/update",
        &json!({
            "workspaceRoots": [ws_root],
            "config": {
                "providers": [{
                    "id": "offline-test",
                    "type": "openaiCompatible",
                    "enabled": true,
                    "baseUrl": base_url,
                    "model": "test-model",
                    "apiKey": "sk-secret-do-not-leak",
                    "timeoutMs": 500
                }],
                "languages": {
                    "source": "auto",
                    "target": "zh-CN",
                    "secondary": "en",
                    "skipIfTargetLang": true
                }
            }
        }),
    )
}

#[test]
fn daemon_ping_config_glossary_and_shutdown() {
    let mut client = DaemonClient::spawn("config-flow");
    let vscode_dir = client.temp_dir.join(".vscode");
    std::fs::create_dir_all(&vscode_dir).expect("create .vscode dir");
    let glossary_path = vscode_dir.join(".rstrans-glossary.json");
    std::fs::write(
        &glossary_path,
        r#"{"doNotTranslate":["RsTrans"],"terms":{"daemon":"守护进程"}}"#,
    )
    .expect("write glossary");

    let ping = client.request("system/ping", &json!({}));
    assert!(ping.get("error").is_none(), "ping must succeed: {ping}");
    assert_eq!(
        ping["result"]["version"],
        env!("CARGO_PKG_VERSION"),
        "version matches"
    );

    let initial_status = client.request("provider/status", &json!({}));
    let providers = initial_status["result"]["providers"]
        .as_array()
        .expect("providers array");
    assert_eq!(providers.len(), 1, "default runtime has single google");
    assert_eq!(providers[0]["id"], "google", "default provider id");

    let cfg1 = configure_offline_provider(&mut client, "http://127.0.0.1:1/v1");
    assert!(cfg1.get("error").is_none(), "config/update ok: {cfg1}");
    assert_eq!(
        cfg1["result"]["activeProviders"],
        json!(["offline-test"]),
        "active provider updated"
    );

    let cfg2 = configure_offline_provider(&mut client, "http://127.0.0.1:2/v1");
    assert!(cfg2.get("error").is_none(), "second config/update ok");
    assert_eq!(
        cfg2["result"]["resetBreakers"],
        json!(["offline-test"]),
        "changing baseUrl resets breaker"
    );

    std::fs::write(&glossary_path, "{ not valid json").expect("write bad glossary");
    let cfg3 = configure_offline_provider(&mut client, "http://127.0.0.1:2/v1");
    assert!(cfg3.get("error").is_none(), "malformed glossary ignored");

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok: {shutdown}");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

#[test]
fn daemon_docs_hover_skip_markdown_cache_history_and_errors() {
    let mut client = DaemonClient::spawn("docs-flow");
    let cfg = configure_offline_provider(&mut client, "http://127.0.0.1:1/v1");
    assert!(cfg.get("error").is_none(), "config/update ok");

    // Hover on Chinese comment with skipIfTargetLang skips locally with zero network.
    let rs_uri = "file:///tmp/daemon_test.rs";
    client.send_notification(
        "doc/sync",
        &json!({
            "uri": rs_uri,
            "version": 1,
            "languageId": "rust",
            "text": "// 这是一段中文注释，应当被本地跳过\nfn main() {}\n"
        }),
    );
    let hover = client.request(
        "translate/hover",
        &json!({
            "uri": rs_uri,
            "version": 1,
            "position": { "line": 0, "character": 5 }
        }),
    );
    assert!(hover.get("error").is_none(), "hover skips cleanly: {hover}");
    assert_eq!(hover["result"]["skipped"], true, "target-lang skipped");
    assert_eq!(hover["result"]["providerId"], "skip", "zero network used");

    // Pure code + LaTeX markdown renders offline with incremental hash reuse.
    let md_uri = "file:///tmp/pure_code.md";
    client.send_notification(
        "doc/sync",
        &json!({
            "uri": md_uri,
            "version": 1,
            "languageId": "markdown",
            "text": "```rust\nfn main() {}\n```\n\n$$\nE = mc^2\n$$\n"
        }),
    );
    let md1 = client.request(
        "markdown/render",
        &json!({
            "uri": md_uri,
            "version": 1,
            "viewMode": "bilingual",
            "knownBlockHashes": []
        }),
    );
    assert!(md1.get("error").is_none(), "markdown/render ok: {md1}");
    assert_eq!(md1["result"]["networkTranslated"], 0, "no network calls");
    let block_order = md1["result"]["blockOrder"]
        .as_array()
        .expect("blockOrder array");
    assert!(block_order.len() >= 2, "code and math blocks present");

    let md2 = client.request(
        "markdown/render",
        &json!({
            "uri": md_uri,
            "version": 1,
            "viewMode": "bilingual",
            "knownBlockHashes": block_order
        }),
    );
    assert!(md2.get("error").is_none(), "incremental markdown ok");
    let patches2 = md2["result"]["patches"].as_array().expect("patches array");
    assert!(
        patches2.iter().all(|p| p["unchanged"] == true),
        "all known blocks marked unchanged"
    );

    // Closed/unsynced document with no LSP/diagnostics returns skipped: true cleanly.
    client.send_notification("doc/close", &json!({ "uri": rs_uri }));
    let closed = client.request(
        "translate/hover",
        &json!({
            "uri": rs_uri,
            "position": { "line": 0, "character": 0 }
        }),
    );
    assert!(
        closed.get("error").is_none(),
        "unsynced hover should not error: {closed}"
    );
    assert_eq!(
        closed["result"]["skipped"], true,
        "unsynced hover skips cleanly"
    );

    // Cache, history, breakers, cancelRequest, unknown method.
    verify_admin_and_error_rpcs(&mut client);

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

fn spawn_mock_openai_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::io::Read as _;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_text = String::from_utf8_lossy(&buf[..n]);
            let body = if req_text.contains("mismatched types") {
                r#"{"choices":[{"message":{"content":"{\"translations\":[\"函数说明\",\"类型错误诊断\"]}"}}]}"#
            } else {
                r#"{"choices":[{"message":{"content":"{\"translations\":[\"注释译文\"]}"}}]}"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, handle)
}

#[test]
fn daemon_unsynced_hover_combines_lsp_and_diagnostics_and_reextracts_merge_setting() {
    let (addr, server) = spawn_mock_openai_server();

    let mut client = DaemonClient::spawn("lsp-diag-merge");
    let base_url = format!("http://{addr}/v1");
    let cfg = configure_offline_provider(&mut client, &base_url);
    assert!(cfg.get("error").is_none(), "config/update ok: {cfg}");

    // Unsynced URI with both LSP markdown and diagnostics translates both in one batch.
    let hover = client.request(
        "translate/hover",
        &json!({
            "uri": "file:///tmp/too_large_unsynced.rs",
            "position": { "line": 10, "character": 4 },
            "lspMarkdown": "Returns the parsed value.",
            "diagnostics": ["mismatched types"]
        }),
    );
    assert!(hover.get("error").is_none(), "combined hover ok: {hover}");
    let translated = hover["result"]["translatedText"]
        .as_str()
        .expect("translatedText string");
    assert!(
        translated.contains("函数说明") && translated.contains("类型错误诊断"),
        "expected both LSP and diagnostics translations, got: {translated}"
    );
    assert_eq!(
        hover["result"]["displayMode"], "appendBelow",
        "combined LSP+diagnostics always uses appendBelow"
    );

    // Changing extract.mergeAdjacentLineComments dynamically re-extracts open docs.
    let merge_uri = "file:///tmp/merge_toggle.rs";
    client.send_notification(
        "doc/sync",
        &json!({
            "uri": merge_uri,
            "version": 1,
            "languageId": "rust",
            "text": "// first line comment\n// second line comment\nfn main() {}\n"
        }),
    );
    let hover_merged = client.request(
        "translate/hover",
        &json!({
            "uri": merge_uri,
            "version": 1,
            "position": { "line": 0, "character": 5 }
        }),
    );
    assert_eq!(
        hover_merged["result"]["originalText"], "first line comment second line comment",
        "adjacent comments merged by default"
    );

    let ws_root = client.temp_dir.to_string_lossy().to_string();
    let cfg2 = client.request(
        "config/update",
        &json!({
            "workspaceRoots": [ws_root],
            "config": {
                "providers": [{
                    "id": "offline-test",
                    "type": "openaiCompatible",
                    "enabled": true,
                    "baseUrl": base_url,
                    "model": "test-model",
                    "apiKey": "sk-secret-do-not-leak"
                }],
                "extract": { "mergeAdjacentLineComments": false },
                "logging": { "level": "debug" }
            }
        }),
    );
    assert!(
        cfg2.get("error").is_none(),
        "config/update merge=false ok: {cfg2}"
    );

    let hover_split = client.request(
        "translate/hover",
        &json!({
            "uri": merge_uri,
            "version": 1,
            "position": { "line": 0, "character": 5 }
        }),
    );
    assert_eq!(
        hover_split["result"]["originalText"], "first line comment",
        "reextract_all must split adjacent comments after config/update"
    );

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
    drop(server);
}

fn verify_admin_and_error_rpcs(client: &mut DaemonClient) {
    assert!(
        client
            .request("cache/stats", &json!({}))
            .get("error")
            .is_none(),
        "cache/stats ok"
    );
    assert!(
        client
            .request("cache/clear", &json!({}))
            .get("error")
            .is_none(),
        "cache/clear ok"
    );
    assert!(
        client.request("history/list", &json!({ "limit": 5 }))["result"]["entries"].is_array(),
        "history/list ok"
    );
    assert!(
        client
            .request("history/clear", &json!({}))
            .get("error")
            .is_none(),
        "history/clear ok"
    );
    assert!(
        client
            .request("provider/resetBreakers", &json!({}))
            .get("error")
            .is_none(),
        "provider/resetBreakers ok"
    );
    client.send_notification("$/cancelRequest", &json!({ "id": 9999 }));
    let unknown = client.request("does/notExist", &json!({}));
    assert_eq!(
        unknown["error"]["code"], METHOD_NOT_FOUND,
        "unknown method returns -32601"
    );
}

fn send_raw_bytes(client: &mut DaemonClient, bytes: &[u8]) {
    client.stdin.write_all(bytes).expect("write raw bytes");
    client.stdin.flush().expect("flush raw bytes");
}

fn read_until_error_or_id(client: &mut DaemonClient, target_id: Option<i64>) -> Value {
    let mut buf = String::new();
    loop {
        buf.clear();
        let n = client.stdout.read_line(&mut buf).expect("read stdout line");
        assert!(n > 0, "daemon closed stdout before responding");
        let parsed: Value = serde_json::from_str(buf.trim()).expect("valid NDJSON line");
        if parsed.get("method").is_some() && parsed.get("id").is_none() {
            continue;
        }
        match target_id {
            Some(id) => {
                if parsed.get("id").and_then(Value::as_i64) == Some(id) {
                    return parsed;
                }
            }
            None => {
                if parsed.get("id").is_some_and(Value::is_null) {
                    return parsed;
                }
            }
        }
    }
}

fn read_responses_by_ids(
    client: &mut DaemonClient,
    target_ids: &[i64],
) -> std::collections::HashMap<i64, Value> {
    let mut pending: std::collections::HashSet<i64> = target_ids.iter().copied().collect();
    let mut responses = std::collections::HashMap::with_capacity(target_ids.len());
    let mut buf = String::new();
    while !pending.is_empty() {
        buf.clear();
        let n = client.stdout.read_line(&mut buf).expect("read stdout line");
        assert!(n > 0, "daemon closed stdout before responding");
        let parsed: Value = serde_json::from_str(buf.trim()).expect("valid NDJSON line");
        if parsed.get("method").is_some() && parsed.get("id").is_none() {
            continue;
        }
        if let Some(id) = parsed.get("id").and_then(Value::as_i64)
            && pending.remove(&id)
        {
            responses.insert(id, parsed);
        }
    }
    responses
}

fn spawn_slow_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind slow server");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else {
                break;
            };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                std::thread::sleep(Duration::from_secs(2));
                let body =
                    r#"{"choices":[{"message":{"content":"{\"translations\":[\"慢响应\"]}"}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    (addr, handle)
}

#[test]
fn daemon_cancel_race_duplicate_id_and_provider_test_cancel() {
    let (addr, _server) = spawn_slow_server();
    let mut client = DaemonClient::spawn("cancel-dup");
    let base_url = format!("http://{addr}/v1");
    let cfg = configure_offline_provider(&mut client, &base_url);
    assert!(cfg.get("error").is_none(), "config/update ok: {cfg}");

    // Increase timeout so slow server stays in-flight long enough for cancel & duplicate ID tests.
    let ws_root = client.temp_dir.to_string_lossy().to_string();
    let cfg_slow = client.request(
        "config/update",
        &json!({
            "workspaceRoots": [ws_root],
            "config": {
                "providers": [{
                    "id": "offline-test",
                    "type": "openaiCompatible",
                    "enabled": true,
                    "baseUrl": base_url,
                    "model": "test-model",
                    "apiKey": "sk-secret",
                    "timeoutMs": 5000
                }]
            }
        }),
    );
    assert!(
        cfg_slow.get("error").is_none(),
        "slow config ok: {cfg_slow}"
    );

    // 1. Cancel-before-poll: pipeline request + immediate $/cancelRequest in a single write.
    let pipelined = format!(
        "{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1001,
            "method": "translate/text",
            "params": { "text": "slow cancellation test one" }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": { "id": 1001 }
        })
    );
    send_raw_bytes(&mut client, pipelined.as_bytes());
    let cancelled = read_until_error_or_id(&mut client, Some(1001));
    assert_eq!(
        cancelled["error"]["code"], REQUEST_CANCELLED,
        "pipelined cancel must return -32800: {cancelled}"
    );

    // 2. Duplicate active request ID returns INVALID_REQUEST without clobbering original token.
    let dup_batch = format!(
        "{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1002,
            "method": "translate/text",
            "params": { "text": "slow duplicate id test two" }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 1002,
            "method": "translate/text",
            "params": { "text": "duplicate id rejected" }
        })
    );
    send_raw_bytes(&mut client, dup_batch.as_bytes());
    let dup_resp = read_until_error_or_id(&mut client, Some(1002));
    assert_eq!(
        dup_resp["error"]["code"], INVALID_REQUEST,
        "duplicate active ID must return -32600: {dup_resp}"
    );
    client.send_notification("$/cancelRequest", &json!({ "id": 1002 }));
    let first_cancelled = read_until_error_or_id(&mut client, Some(1002));
    assert_eq!(
        first_cancelled["error"]["code"], REQUEST_CANCELLED,
        "original request must remain cancellable after duplicate rejection: {first_cancelled}"
    );

    // 3. provider/test cancellation returns REQUEST_CANCELLED (-32800).
    let probe_cancel = format!(
        "{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1003,
            "method": "provider/test",
            "params": {}
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": { "id": 1003 }
        })
    );
    send_raw_bytes(&mut client, probe_cancel.as_bytes());
    let probe_resp = read_until_error_or_id(&mut client, Some(1003));
    assert_eq!(
        probe_resp["error"]["code"], REQUEST_CANCELLED,
        "cancelled provider/test must return -32800: {probe_resp}"
    );

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

#[test]
fn daemon_invalid_utf8_bad_ids_and_invalid_config() {
    let mut client = DaemonClient::spawn("framing-validation");

    // 1. Invalid UTF-8 line returns PARSE_ERROR and daemon stays alive.
    send_raw_bytes(&mut client, b"\xff\xfe\n");
    let utf8_err = read_until_error_or_id(&mut client, None);
    assert_eq!(
        utf8_err["error"]["code"], PARSE_ERROR,
        "invalid UTF-8 returns -32700: {utf8_err}"
    );

    // 2. id:null and id:1.5 return INVALID_REQUEST (-32600).
    send_raw_bytes(
        &mut client,
        br#"{"jsonrpc":"2.0","id":null,"method":"system/ping"}"#.as_slice(),
    );
    send_raw_bytes(&mut client, b"\n");
    let null_id_err = read_until_error_or_id(&mut client, None);
    assert_eq!(
        null_id_err["error"]["code"], INVALID_REQUEST,
        "id:null returns -32600: {null_id_err}"
    );

    send_raw_bytes(
        &mut client,
        br#"{"jsonrpc":"2.0","id":1.5,"method":"system/ping"}"#.as_slice(),
    );
    send_raw_bytes(&mut client, b"\n");
    let float_id_err = read_until_error_or_id(&mut client, None);
    assert_eq!(
        float_id_err["error"]["code"], INVALID_REQUEST,
        "id:1.5 returns -32600: {float_id_err}"
    );

    // Daemon is still alive after framing errors.
    let ping = client.request("system/ping", &json!({}));
    assert!(ping.get("error").is_none(), "ping succeeds after errors");

    // 3. Invalid config returns INVALID_CONFIG (-32004).
    let bad_cfg = client.request(
        "config/update",
        &json!({
            "workspaceRoots": [],
            "config": {
                "providers": [{ "id": "p1", "type": "google" }],
                "circuitBreaker": { "jitterRatio": 2.5 }
            }
        }),
    );
    assert_eq!(
        bad_cfg["error"]["code"], INVALID_CONFIG,
        "invalid config returns -32004: {bad_cfg}"
    );

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

#[test]
fn daemon_version_mismatch_and_concurrent_config_updates() {
    let mut client = DaemonClient::spawn("version-config");

    // Version mismatch on all four doc RPCs returns INVALID_PARAMS (-32602).
    let uri = "file:///tmp/version_check.rs";
    client.send_notification(
        "doc/sync",
        &json!({
            "uri": uri,
            "version": 2,
            "languageId": "rust",
            "text": "// hello world comment\nfn main() {}\n"
        }),
    );
    let hover = client.request(
        "translate/hover",
        &json!({
            "uri": uri,
            "version": 1,
            "position": { "line": 0, "character": 5 }
        }),
    );
    assert_eq!(
        hover["error"]["code"], INVALID_PARAMS,
        "hover version mismatch returns -32602: {hover}"
    );
    let replace = client.request(
        "translate/replace",
        &json!({
            "uri": uri,
            "version": 1,
            "position": { "line": 0, "character": 5 }
        }),
    );
    assert_eq!(
        replace["error"]["code"], INVALID_PARAMS,
        "replace version mismatch returns -32602: {replace}"
    );
    let vp = client.request(
        "translate/viewport",
        &json!({
            "uri": uri,
            "version": 1,
            "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } }]
        }),
    );
    assert_eq!(
        vp["error"]["code"], INVALID_PARAMS,
        "viewport version mismatch returns -32602: {vp}"
    );
    let md = client.request(
        "markdown/render",
        &json!({
            "uri": uri,
            "version": 1,
            "knownBlockHashes": []
        }),
    );
    assert_eq!(
        md["error"]["code"], INVALID_PARAMS,
        "markdown version mismatch returns -32602: {md}"
    );

    // Concurrent config/update calls complete cleanly with consistent state.
    let c1 = json!({
        "jsonrpc": "2.0",
        "id": 2001,
        "method": "config/update",
        "params": {
            "workspaceRoots": [],
            "config": {
                "providers": [{ "id": "p-a", "type": "google" }],
                "cache": { "maxMemoryEntries": 200 }
            }
        }
    });
    let c2 = json!({
        "jsonrpc": "2.0",
        "id": 2002,
        "method": "config/update",
        "params": {
            "workspaceRoots": [],
            "config": {
                "providers": [{ "id": "p-b", "type": "bing" }],
                "cache": { "maxMemoryEntries": 300 }
            }
        }
    });
    send_raw_bytes(&mut client, format!("{c1}\n{c2}\n").as_bytes());
    let responses = read_responses_by_ids(&mut client, &[2001, 2002]);
    let r1 = &responses[&2001];
    let r2 = &responses[&2002];
    assert!(r1.get("error").is_none(), "concurrent config 1 ok: {r1}");
    assert!(r2.get("error").is_none(), "concurrent config 2 ok: {r2}");

    let shutdown = client.request("system/shutdown", &json!({}));
    assert!(shutdown.get("error").is_none(), "shutdown ok");
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

#[test]
fn daemon_exits_promptly_on_stdout_broken_pipe() {
    use std::time::{Duration, Instant};

    let bin = env!("CARGO_BIN_EXE_rstrans-daemon");
    let mut child = Command::new(bin)
        .args(["--log-level", "info"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn rstrans-daemon");

    let _stdin = child.stdin.take().expect("keep stdin open");
    // Drop stdout immediately to trigger EPIPE when daemon emits initial status notification.
    drop(child.stdout.take());

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(_status) = child.try_wait().expect("poll child") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not exit after stdout closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn daemon_doc_sync_burst_coalesces_without_dropping_close() {
    let mut client = DaemonClient::spawn("doc-burst");
    let uri = "file:///burst.rs";
    for version in 1..=320_i32 {
        client.send_notification(
            "doc/sync",
            &json!({
                "uri": uri,
                "version": version,
                "languageId": "rust",
                "text": format!("// version {version}\nfn main() {{}}\n"),
            }),
        );
    }
    let hover = client.request(
        "translate/viewport",
        &json!({
            "uri": uri,
            "version": 320,
            "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } }]
        }),
    );
    assert!(
        hover.get("error").is_none(),
        "latest doc/sync in burst must not be dropped: {hover}"
    );

    client.send_notification("doc/close", &json!({ "uri": uri }));
    let after_close = client.request(
        "translate/viewport",
        &json!({
            "uri": uri,
            "version": 320,
            "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } }]
        }),
    );
    assert_eq!(
        after_close["error"]["code"], -32001,
        "doc/close after burst must not be dropped: {after_close}"
    );
    let _ = client.request("system/shutdown", &json!({}));
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
}

fn spawn_sequence_mock_server(
    responses: Vec<(u16, String)>,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::Read;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let handle = std::thread::spawn(move || {
        for (status, body) in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let reason = if status == 200 {
                "OK"
            } else {
                "Too Many Requests"
            };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), handle)
}

#[test]
fn daemon_cooling_viewport_returns_partial_cache_without_double_counting() {
    let (base_url, server) = spawn_sequence_mock_server(vec![
        (
            200,
            r#"{"choices":[{"message":{"content":"{\"translations\":[\"已缓存\"]}"}}]}"#.to_owned(),
        ),
        (429, r#"{"error":"rate limited"}"#.to_owned()),
    ]);
    let mut client = DaemonClient::spawn("cooling-viewport");
    let ws_root = client.temp_dir.to_string_lossy().to_string();
    let cfg = client.request(
        "config/update",
        &json!({
            "workspaceRoots": [ws_root],
            "config": {
                "providers": [{
                    "id": "mock-oa",
                    "type": "openaiCompatible",
                    "enabled": true,
                    "baseUrl": base_url,
                    "model": "test-model",
                    "apiKey": "sk-test"
                }],
                "languages": {
                    "source": "auto",
                    "target": "zh-CN",
                    "secondary": "en",
                    "skipIfTargetLang": true
                }
            }
        }),
    );
    assert!(cfg.get("error").is_none(), "config/update ok: {cfg}");

    let uri = "file:///cooldown.rs";
    client.send_notification(
        "doc/sync",
        &json!({
            "uri": uri,
            "version": 1,
            "languageId": "rust",
            "text": "// cached comment\nfn a() {}\n// uncached comment\nfn b() {}\n",
        }),
    );
    let warm = client.request(
        "translate/viewport",
        &json!({
            "uri": uri,
            "version": 1,
            "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } }],
            "bufferLines": 0
        }),
    );
    assert!(warm.get("error").is_none(), "warm viewport ok: {warm}");
    assert_eq!(
        warm["result"]["networkTranslated"], 1,
        "warm viewport must translate cached comment via mock server: {warm}"
    );

    let stats_before = client.request("cache/stats", &json!({}));
    let hits_before = stats_before["result"]["hits"].as_u64().unwrap_or(0);

    // Second viewport hits cached comment (line 0) and misses uncached (line 2 -> 429).
    let cooled = client.request(
        "translate/viewport",
        &json!({
            "uri": uri,
            "version": 1,
            "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 3, "character": 0 } }],
            "bufferLines": 0
        }),
    );
    assert_eq!(
        cooled["result"]["allProvidersCooling"], true,
        "viewport must report cooling: {cooled}"
    );
    assert_eq!(
        cooled["result"]["cacheHits"], 1,
        "cached comment must still be returned: {cooled}"
    );
    assert_eq!(
        cooled["result"]["comments"][0]["fullTranslation"], "已缓存",
        "cached translation text preserved: {cooled}"
    );

    let stats_after = client.request("cache/stats", &json!({}));
    let hits_after = stats_after["result"]["hits"].as_u64().unwrap_or(0);
    assert_eq!(
        hits_after - hits_before,
        1,
        "cache hits must increment by 1 (no double lookup during cooldown)"
    );

    let _ = client.request("system/shutdown", &json!({}));
    assert_eq!(client.wait_exit_code(), Some(0), "daemon exits 0");
    let _ = server.join();
}
