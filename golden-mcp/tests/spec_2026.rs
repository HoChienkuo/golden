//! Adapted from https://modelcontextprotocol.io/specification/2026-07-28/server/tools
//! and https://modelcontextprotocol.io/specification/2026-07-28/basic/lifecycle.
//! Keep the peer independent of Golden's protocol types and constants.
#![cfg(all(feature = "client", feature = "server"))]

use golden_mcp::{client::Client, server::Server, tool::Tool, transport::Connection};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
use tokio::time::timeout;

#[tokio::test]
async fn client_consumes_discovery_paginated_listing_and_call_examples() {
    let (local, remote) = duplex(8192);
    let (read, write) = split(local);
    let client = Arc::new(Client::new(Connection::client(read, write)));
    let peer = async {
        let (read, mut write) = split(remote);
        let mut lines = BufReader::new(read).lines();
        let mut ids = Vec::new();
        for (method, result) in [
            (
                "server/discover",
                json!({
                    "resultType":"complete","supportedVersions":["2026-07-28"],
                    "capabilities":{"tools":{"listChanged":true}},"ttlMs":300000,"cacheScope":"public"
                }),
            ),
            (
                "tools/list",
                json!({
                    "resultType":"complete","tools":[{
                        "name":"get_weather","title":"Weather","description":"Look up weather",
                        "inputSchema":{"type":"object","properties":{"location":{"type":"string"}},"required":["location"]},
                        "icons":[{"src":"https://example.com/weather.png","mimeType":"image/png","sizes":["48x48"]}]
                    }],"nextCursor":"next-page-cursor","ttlMs":300000,"cacheScope":"public"
                }),
            ),
            (
                "tools/list",
                json!({"resultType":"complete","tools":[],"ttlMs":300000,"cacheScope":"public"}),
            ),
            (
                "tools/call",
                json!({"resultType":"complete","content":[{"type":"text","text":"New York\n72°F"}],"isError":false}),
            ),
        ] {
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["jsonrpc"], "2.0");
            assert_eq!(request["method"], method);
            let id = &request["id"];
            assert!(id.is_i64() || id.is_string());
            assert!(!ids.contains(id));
            let params = &request["params"];
            let meta = &params["_meta"];
            assert_eq!(
                meta["io.modelcontextprotocol/protocolVersion"],
                "2026-07-28"
            );
            assert!(meta["io.modelcontextprotocol/clientCapabilities"].is_object());
            match ids.len() {
                1 => assert!(params.get("cursor").is_none()),
                2 => assert_eq!(params["cursor"], "next-page-cursor"),
                3 => {
                    assert_eq!(params["name"], "get_weather");
                    assert_eq!(params["arguments"], json!({"location":"New York"}));
                }
                _ => {}
            }
            ids.push(id.clone());
            let response = json!({"jsonrpc":"2.0","id":id,"result":result});
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    };
    let run = async {
        let info = client.discover().await.unwrap();
        assert_eq!(info.fields.supported_versions, ["2026-07-28"]);
        assert_eq!(
            info.fields.capabilities.tools.unwrap().list_changed,
            Some(true)
        );
        let tools = client.tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(
            tools[0].spec().input_schema["required"],
            json!(["location"])
        );
        let answer = tools[0].call(json!({"location":"New York"})).await.unwrap();
        assert_eq!(answer, "New York\n72°F");
    };
    timeout(Duration::from_secs(5), async { tokio::join!(run, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn server_rejects_an_unknown_version_then_accepts_a_supported_one() {
    let (local, remote) = duplex(8192);
    let (read, write) = split(local);
    let server = Server::new(vec![]).unwrap();
    let serve = server.run(Connection::server(read, write));
    let peer = async move {
        let (read, mut write) = split(remote);
        let mut lines = BufReader::new(read).lines();
        for version in ["1900-01-01", "2026-07-28"] {
            let request = json!({"jsonrpc":"2.0","id":version,"method":"server/discover","params":{
                "_meta":{"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{}}
            }});
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let reply: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(reply["jsonrpc"], "2.0");
            assert_eq!(reply["id"], version);
            if version == "1900-01-01" {
                assert!(reply.get("result").is_none());
                assert_eq!(reply["error"]["code"], -32022);
                assert_eq!(reply["error"]["data"]["requested"], version);
                assert_eq!(reply["error"]["data"]["supported"], json!(["2026-07-28"]));
            } else {
                assert!(reply.get("error").is_none());
                let result = &reply["result"];
                assert_eq!(result["resultType"], "complete");
                assert_eq!(result["supportedVersions"], json!([version]));
                assert!(result["capabilities"]["tools"].is_object());
                assert!(result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"].is_string());
            }
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(serve, peer).0.unwrap()
    })
    .await
    .unwrap();
}
