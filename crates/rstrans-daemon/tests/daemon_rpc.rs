//! End-to-end integration tests spawning the real compiled `rstrans-daemon` binary.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use rstrans_protocol::error::METHOD_NOT_FOUND;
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
            .stderr(Stdio::piped())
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
    let glossary_path = client.temp_dir.join(".rstrans-glossary.json");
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
    assert_eq!(providers.len(), 1, "default runtime has single google2");
    assert_eq!(providers[0]["id"], "google2", "default provider id");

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
