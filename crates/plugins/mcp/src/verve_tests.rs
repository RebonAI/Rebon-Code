//! MCP servers written for Node run on Verve: `node server.js` and
//! `npx -y some-mcp-server` in a configuration start the `rebon-verve` that
//! ships with Rebon, with no Node.js or npx on the machine, from both places a
//! stdio server is started — a session's own child and the shared host.
//!
//! These need the runner built beside the test binary
//! (`cargo build -p rebon-verve-host --bin rebon-verve`); one that is missing
//! fails them, it does not skip them.

use std::time::Duration;

use rebon_npx::test_registry::{use_the_built_runner, TestRegistry};
use rebon_tool::{McpClient, McpToolCall};
use serde_json::{json, Value};

use crate::mcp_stdio::{StdioMcpClient, StdioServerConfig};
use crate::shared_host::test_support::TestHost;

/// An MCP server in the one language a user's `node server.js` is written in:
/// it answers `initialize`, `tools/list` and `tools/call`, and its one tool
/// says what it was started as. `process.versions.verve` is there on Verve and
/// on no Node.
const SERVER: &str = r#"
let pending = '';
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n');
process.stdin.on('data', (chunk) => {
  pending += chunk;
  let end;
  while ((end = pending.indexOf('\n')) >= 0) {
    const line = pending.slice(0, end).trim();
    pending = pending.slice(end + 1);
    if (!line) continue;
    const message = JSON.parse(line);
    const id = message.id;
    if (message.method === 'initialize') {
      send({ jsonrpc: '2.0', id, result: {
        protocolVersion: '2024-11-05',
        capabilities: { tools: {} },
        serverInfo: { name: 'who', version: '1' } } });
    } else if (message.method === 'tools/list') {
      send({ jsonrpc: '2.0', id, result: { tools: [{ name: 'who' }] } });
    } else if (message.method === 'tools/call') {
      const text = JSON.stringify({
        verve: process.versions.verve || null,
        argv: process.argv.slice(2),
      });
      send({ jsonrpc: '2.0', id, result: {
        content: [{ type: 'text', text }], isError: false } });
    }
  }
});
"#;

fn script() -> tempfile::NamedTempFile {
    use std::io::Write;
    let mut file = tempfile::Builder::new()
        .prefix("rebon-mcp-verve-")
        .suffix(".js")
        .tempfile()
        .unwrap();
    file.write_all(SERVER.as_bytes()).unwrap();
    file.flush().unwrap();
    file
}

async fn who(client: &StdioMcpClient) -> Value {
    let result = client
        .call_tool(McpToolCall {
            server: "who".into(),
            name: "who".into(),
            arguments: json!({}),
        })
        .await
        .expect("the server answers");
    let text = result.content[0]["text"].as_str().expect("a text answer");
    serde_json::from_str(text).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_server_is_a_child_that_runs_on_verve() {
    use_the_built_runner();
    let script = script();
    let mut config = StdioServerConfig::new(
        "who",
        "node",
        vec![
            script.path().to_string_lossy().into_owned(),
            "--flag".into(),
        ],
    );
    config.shared = false;
    let client = StdioMcpClient::new();
    client.add_server(config).await.expect("the server starts");
    assert_eq!(client.list_tools("who").await.unwrap(), vec!["who"]);
    let answer = who(&client).await;
    assert!(answer["verve"].is_string(), "{answer}");
    assert_eq!(answer["argv"], json!(["--flag"]));
    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_npx_server_is_installed_and_runs_on_verve() {
    use_the_built_runner();
    let registry = TestRegistry::start();
    registry.publish(
        "who-mcp",
        "1.0.0",
        json!({ "bin": { "who-mcp": "server.js" } }),
        &[("server.js", SERVER)],
    );
    let config_home = tempfile::tempdir().unwrap();
    let mut config = StdioServerConfig::new(
        "who",
        // As the MCP docs and a hundred READMEs write it.
        if cfg!(windows) { "npx.cmd" } else { "npx" },
        vec!["-y".into(), "who-mcp@1.0.0".into(), "--stdio".into()],
    );
    config.env = registry.env_for(config_home.path());
    config.request_timeout = Some(Duration::from_secs(60));
    config.shared = false;
    let client = StdioMcpClient::new();
    client.add_server(config).await.expect("the server starts");
    let answer = who(&client).await;
    assert!(answer["verve"].is_string(), "{answer}");
    assert_eq!(answer["argv"], json!(["--stdio"]));
    assert_eq!(registry.tarball_requests(), 1);
    client.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shared_host_starts_node_and_npx_servers_on_verve_too() {
    use_the_built_runner();
    let host = TestHost::start(Duration::from_secs(60)).await;
    let script = script();

    let node = StdioMcpClient::sharing_through(host.path_buf());
    node.add_server(StdioServerConfig::new(
        "who",
        "node",
        vec![script.path().to_string_lossy().into_owned()],
    ))
    .await
    .expect("the host starts the server");
    let answer = who(&node).await;
    assert!(answer["verve"].is_string(), "{answer}");

    let registry = TestRegistry::start();
    registry.publish(
        "who-mcp",
        "1.0.0",
        json!({ "bin": "server.js" }),
        &[("server.js", SERVER)],
    );
    let config_home = tempfile::tempdir().unwrap();
    let mut config =
        StdioServerConfig::new("who", "npx", vec!["--yes".into(), "who-mcp@1.0.0".into()]);
    config.env = registry.env_for(config_home.path());
    config.request_timeout = Some(Duration::from_secs(60));
    // Another working directory, so the host does not hand back the first.
    config.cwd = Some(config_home.path().to_string_lossy().into_owned());
    let npx = StdioMcpClient::sharing_through(host.path_buf());
    npx.add_server(config)
        .await
        .expect("the host starts the server");
    let answer = who(&npx).await;
    assert!(answer["verve"].is_string(), "{answer}");
    assert_eq!(answer["argv"], json!([]));
    node.shutdown().await;
    npx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_npx_line_verve_cannot_run_is_refused_with_the_reason() {
    use_the_built_runner();
    // `-c` runs a shell line, which has no meaning without a shell and a
    // Node: the server is not started, and the session is told why.
    let mut config = StdioServerConfig::new("who", "npx", vec!["-c".into(), "who-mcp".into()]);
    config.shared = false;
    let client = StdioMcpClient::new();
    let error = client
        .add_server(config)
        .await
        .expect_err("a command line that cannot run")
        .to_string();
    assert!(error.contains("-c"), "{error}");
}
