//! Port of `org.eclipse.jdt.ls.core.internal.ConnectionStreamFactoryTest`.
//!
//! `ConnectionStreamFactory` picks the transport of the Java server: stdio
//! (`StdIOStreamProvider`), or a socket (`SocketStreamProvider`) when the
//! `CLIENT_PORT` property or environment variable is set.  The Rust server
//! is a binary, so the selection is observed on the process: the transport
//! the client gets answers over, and the connection it opens.
//!
//! * `testStdIOSelection`: with no `CLIENT_PORT` the server talks over
//!   stdio (the harness client does exactly that).
//! * `testSocketSelection`: with `CLIENT_PORT` set the server connects to
//!   that port of the client (the harness listens on a free port instead of
//!   10001).
//! * `testStdInOut`: the streams the server talks on are not the ones the
//!   rest of the program prints to, so stdout carries nothing but LSP
//!   messages.

mod common;
use common::jdtls::*;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn server() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jdtls-rust"));
    cmd.env_remove("CLIENT_PORT").stderr(Stdio::null());
    cmd
}

fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
}

#[test]
fn test_std_io_selection() {
    // No CLIENT_PORT: the StdIOStreamProvider is selected, so the server
    // answers `initialize` on its standard output.
    let mut ws = Workspace::new();
    ws.client();
    assert!(ws.initialize_result.get("capabilities").is_some(), "{}", ws.initialize_result);
}

#[test]
fn test_socket_selection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    // System.setProperty("CLIENT_PORT", "10001")
    let mut child = server().env("CLIENT_PORT", port.to_string()).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let connected = loop {
        match listener.accept() {
            Ok(_) => break true,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break false,
        }
    };
    // System.clearProperty("CLIENT_PORT")
    let _ = child.kill();
    let _ = child.wait();
    assert!(connected, "the SocketStreamProvider was not selected: no connection to CLIENT_PORT {port}");
}

#[test]
fn test_std_in_out() {
    let mut child = server().stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).unwrap();
        out
    });

    for message in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "processId": null, "rootUri": null, "capabilities": {} } }),
        json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": null }),
        json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
    ] {
        stdin.write_all(&frame(&message)).unwrap();
    }
    stdin.flush().unwrap();
    // End of the client's output stream (tower-lsp serves until its input ends).
    drop(stdin);

    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the server did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = reader.join().unwrap();

    // The server's output stream carries LSP messages only: every byte of
    // it belongs to a `Content-Length` framed JSON-RPC message.
    let mut rest = &output[..];
    let mut messages = 0;
    while !rest.is_empty() {
        let header_end = rest.windows(4).position(|w| w == b"\r\n\r\n").expect("a message header");
        let header = std::str::from_utf8(&rest[..header_end]).unwrap();
        let length: usize = header.strip_prefix("Content-Length: ").expect(header).trim().parse().unwrap();
        let body = &rest[header_end + 4..header_end + 4 + length];
        let message: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(Some("2.0"), message["jsonrpc"].as_str());
        rest = &rest[header_end + 4 + length..];
        messages += 1;
    }
    assert!(messages >= 2, "initialize and shutdown answers expected, got {messages} messages");
}
